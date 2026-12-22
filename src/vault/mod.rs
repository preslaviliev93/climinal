//! The encrypted secrets vault (ARCHITECTURE → "Secrets vault").
//!
//! ```text
//! master password ──Argon2id(salt, m, t, p)──► KEK
//! random DEK ──XChaCha20-Poly1305(KEK, aad = magic..salt)──► wrapped DEK in the header
//! DEK ──HKDF-SHA256──► K_aes, K_xchacha
//! body ──AES-256-GCM(K_aes)──► ──XChaCha20-Poly1305(K_xchacha)──► ciphertext   (aad = whole header)
//! vault.bin = "CLMS" v1 | DPAPI(header | ciphertext) | HMAC-SHA256(HKDF(DEK), all before it)
//! backups and portable mode: header | ciphertext (no DPAPI)
//! ```
//!
//! Every way an open can fail after the file was read (wrong password, another Windows
//! account, a changed or cut file) gives the same [`VaultError::CouldNotUnlock`].
//! Secrets are `Zeroizing` and wiped when the vault is dropped (locked). No type here that
//! holds a secret implements `Debug` or `Display`.

#![allow(dead_code)] // the app starts using the vault with the master-password dialogs (T3.8)

mod dpapi;
pub mod hello;
pub mod manager;
#[cfg(test)]
mod memscan;
pub mod strength;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{AeadInOut, KeyInit};
use argon2::{Algorithm, Argon2, Version};
use chacha20poly1305::XChaCha20Poly1305;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use zeroize::Zeroizing;

/// The record inside the seal (and the whole file of a backup or portable vault).
const MAGIC: &[u8; 4] = b"CLMV";
/// A DPAPI-sealed vault file.
const SEALED_MAGIC: &[u8; 4] = b"CLMS";
const FORMAT_VERSION: u16 = 1;
const SEAL_VERSION: u16 = 1;
const KDF_ARGON2ID_13: u8 = 1;

const SALT_LEN: usize = 32;
const KEY_LEN: usize = 32;
const TAG_LEN: usize = 16;
const XNONCE_LEN: usize = 24;
const GCM_NONCE_LEN: usize = 12;
const WRAPPED_DEK_LEN: usize = KEY_LEN + TAG_LEN;

// Header layout (little-endian).
const OFF_SALT: usize = 20;
const OFF_DEK_NONCE: usize = OFF_SALT + SALT_LEN; // 52: the DEK wrap authenticates [0, 52)
const OFF_WRAPPED_DEK: usize = OFF_DEK_NONCE + XNONCE_LEN;
const OFF_GCM_NONCE: usize = OFF_WRAPPED_DEK + WRAPPED_DEK_LEN;
const OFF_XNONCE: usize = OFF_GCM_NONCE + GCM_NONCE_LEN;
const HEADER_LEN: usize = OFF_XNONCE + XNONCE_LEN; // 160: the body authenticates all of it

const INFO_AES: &[u8] = b"climinal/vault/aes-256-gcm/v1";
const INFO_XCHACHA: &[u8] = b"climinal/vault/xchacha20poly1305/v1";
const INFO_SEAL_MAC: &[u8] = b"climinal/vault/seal-hmac-sha256/v1";
/// HMAC-SHA256 over the sealed file, appended after the DPAPI blob.
const SEAL_TAG_LEN: usize = 32;

/// The plaintext body is padded to a multiple of this, so the file size says little about
/// how many secrets it holds.
const BODY_PAD: usize = 256;
/// Files larger than this are not read at all.
const MAX_FILE: u64 = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    /// Deliberately one error for every reason (no oracle).
    #[error(
        "Could not unlock the vault: the master password is wrong, or the file is damaged or belongs to another Windows account"
    )]
    CouldNotUnlock,
    #[error("There is no vault at {0}")]
    NotFound(PathBuf),
    #[error("A vault already exists at {0}")]
    AlreadyExists(PathBuf),
    #[error("Key derivation settings are too weak: {0:?}")]
    WeakKdf(KdfParams),
    #[error("{0}")]
    Io(String),
    #[error("{0}")]
    Hello(#[from] hello::HelloError),
}

/// Argon2id cost: memory in KiB, passes, lanes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    pub m_kib: u32,
    pub t: u32,
    pub p: u32,
}

impl KdfParams {
    /// Where calibration starts: 256 MiB, 3 passes.
    pub const START: Self = Self {
        m_kib: 256 * 1024,
        t: 3,
        p: 1,
    };
    /// Never less than this for a new or re-keyed vault: 64 MiB, 3 passes.
    pub const FLOOR: Self = Self {
        m_kib: 64 * 1024,
        t: 3,
        p: 1,
    };
    /// Upper bounds for values read from a file, so a damaged header can't make us allocate
    /// or spin for ages before failing.
    const MAX_M_KIB: u32 = 4 * 1024 * 1024;
    const MAX_T: u32 = 64;
    const MAX_P: u32 = 16;
    /// Calibration doesn't go past this many passes.
    const MAX_CALIBRATED_T: u32 = 12;

    fn readable(&self) -> bool {
        (8..=Self::MAX_M_KIB).contains(&self.m_kib)
            && (1..=Self::MAX_T).contains(&self.t)
            && (1..=Self::MAX_P).contains(&self.p)
            && self.m_kib >= 8 * self.p
    }

    fn meets_floor(&self) -> bool {
        self.m_kib >= Self::FLOOR.m_kib && self.t >= Self::FLOOR.t
    }

    /// Strong enough for a new vault (tests may use cheap settings).
    fn strong_enough(&self) -> bool {
        self.readable() && (cfg!(test) || self.meets_floor())
    }

    fn argon2(&self) -> Option<Argon2<'static>> {
        let params = argon2::Params::new(self.m_kib, self.t, self.p, Some(KEY_LEN)).ok()?;
        Some(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
    }
}

/// Picks Argon2id settings so one unlock takes about `target` on this PC: 256 MiB / 3 passes
/// to start, less memory (down to 64 MiB) on a slow PC, more passes on a fast one.
/// Takes a few seconds; run it off the UI thread.
pub fn calibrate(target: Duration) -> (KdfParams, Duration) {
    let mut kdf = KdfParams::START;
    let mut took = time_kdf(&kdf);
    while took > target.mul_f64(1.3) && kdf.m_kib > KdfParams::FLOOR.m_kib {
        kdf.m_kib = (kdf.m_kib / 2).max(KdfParams::FLOOR.m_kib);
        took = time_kdf(&kdf);
    }
    if took < target.mul_f64(0.7) {
        // The time grows linearly with the passes.
        let per_pass = took.as_secs_f64() / f64::from(kdf.t);
        let t = (target.as_secs_f64() / per_pass).round() as u32;
        kdf.t = t.clamp(kdf.t, KdfParams::MAX_CALIBRATED_T);
        took = time_kdf(&kdf);
    }
    (kdf, took)
}

/// How long one key derivation with `kdf` takes here.
pub fn time_kdf(kdf: &KdfParams) -> Duration {
    let start = Instant::now();
    let _ = derive_kek(b"calibration", &[0; SALT_LEN], kdf);
    start.elapsed()
}

/// Whether the file gets the DPAPI layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seal {
    /// Sealed to the Windows account (the default).
    Dpapi,
    /// Portable mode and exported backups: password layers only.
    None,
}

impl Seal {
    pub fn for_mode(portable: bool) -> Self {
        if portable { Self::None } else { Self::Dpapi }
    }
}

/// The non-secret part of the header that survives between saves.
#[derive(Clone)]
struct KeyHeader {
    kdf: KdfParams,
    salt: [u8; SALT_LEN],
    dek_nonce: [u8; XNONCE_LEN],
    wrapped_dek: [u8; WRAPPED_DEK_LEN],
}

/// An unlocked vault. Dropping it locks it: the key and every secret are wiped.
pub struct Vault {
    path: PathBuf,
    seal: Seal,
    header: KeyHeader,
    dek: Zeroizing<[u8; KEY_LEN]>,
    secrets: BTreeMap<String, Zeroizing<String>>,
}

impl Vault {
    /// Creates an empty vault at `path` and saves it.
    pub fn create(
        path: &Path,
        seal: Seal,
        password: &str,
        kdf: KdfParams,
    ) -> Result<Self, VaultError> {
        if path.exists() {
            return Err(VaultError::AlreadyExists(path.to_path_buf()));
        }
        let mut dek = Zeroizing::new([0u8; KEY_LEN]);
        random(&mut dek[..])?;
        let header = wrap_dek(&dek, password, kdf)?;
        let vault = Self {
            path: path.to_path_buf(),
            seal,
            header,
            dek,
            secrets: BTreeMap::new(),
        };
        vault.save()?;
        Ok(vault)
    }

    /// Unlocks the vault at `path`.
    pub fn open(path: &Path, seal: Seal, password: &str) -> Result<Self, VaultError> {
        Self::open_with(path, seal, Unlock::Password(password))
    }

    /// Unlocks the vault at `path` with its data key, as Windows Hello hands it back
    /// ([`hello`]). A wrong key fails like a wrong password.
    pub fn open_with_dek(path: &Path, seal: Seal, dek: &[u8; KEY_LEN]) -> Result<Self, VaultError> {
        Self::open_with(path, seal, Unlock::Dek(dek))
    }

    /// The data key, for Windows Hello to wrap.
    pub(crate) fn dek(&self) -> &[u8; KEY_LEN] {
        &self.dek
    }

    fn open_with(path: &Path, seal: Seal, unlock: Unlock<'_>) -> Result<Self, VaultError> {
        let file = read_file(path)?;
        let (header, dek, secrets) = match seal {
            Seal::Dpapi => {
                let (sealed, tag) = file
                    .split_last_chunk::<SEAL_TAG_LEN>()
                    .ok_or(VaultError::CouldNotUnlock)?;
                let blob = sealed
                    .strip_prefix(&SEALED_MAGIC[..])
                    .and_then(|rest| rest.strip_prefix(&SEAL_VERSION.to_le_bytes()[..]))
                    .ok_or(VaultError::CouldNotUnlock)?;
                let record = dpapi::unprotect(blob).map_err(|e| {
                    tracing::debug!("vault seal didn't open: {e}");
                    VaultError::CouldNotUnlock
                })?;
                let opened = decrypt(&record, unlock)?;
                // DPAPI leaves parts of its blob unauthenticated; the tag covers every byte.
                seal_mac(&opened.1, sealed)
                    .verify_slice(tag)
                    .map_err(|_| VaultError::CouldNotUnlock)?;
                opened
            }
            Seal::None => decrypt(&file, unlock)?,
        };
        Ok(Self {
            path: path.to_path_buf(),
            seal,
            header,
            dek,
            secrets,
        })
    }

    /// Opens an exported backup and saves it as the vault at `dest`, sealed as `seal`.
    pub fn import_backup(
        backup: &Path,
        password: &str,
        dest: &Path,
        seal: Seal,
    ) -> Result<Self, VaultError> {
        let mut vault = Self::open_with(backup, Seal::None, Unlock::Password(password))?;
        vault.path = dest.to_path_buf();
        vault.seal = seal;
        vault.save()?;
        Ok(vault)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn kdf(&self) -> KdfParams {
        self.header.kdf
    }

    pub fn get(&self, id: &str) -> Option<&str> {
        self.secrets.get(id).map(|s| s.as_str())
    }

    /// Adds or replaces a secret (in memory; [`Vault::save`] writes it).
    pub fn put(&mut self, id: &str, secret: Zeroizing<String>) {
        self.secrets.insert(id.to_owned(), secret);
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.secrets.remove(id).is_some()
    }

    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.secrets.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.secrets.len()
    }

    /// Writes the vault with fresh nonces: temp file, fsync, rename. The previous file is
    /// kept as `<name>.bak`.
    pub fn save(&self) -> Result<(), VaultError> {
        write_sealed(&self.path, &self.sealed()?)
    }

    /// The file's bytes, ready for [`write_sealed`] (fresh nonces every time).
    pub fn sealed(&self) -> Result<Vec<u8>, VaultError> {
        let record = self.encrypt()?;
        Ok(match self.seal {
            Seal::Dpapi => {
                let blob = dpapi::protect(&record)
                    .map_err(|e| VaultError::Io(format!("Cannot seal the vault: {e}")))?;
                let mut out = Vec::with_capacity(6 + blob.len() + SEAL_TAG_LEN);
                out.extend_from_slice(SEALED_MAGIC);
                out.extend_from_slice(&SEAL_VERSION.to_le_bytes());
                out.extend_from_slice(&blob);
                let tag = seal_mac(&self.dek, &out).finalize().into_bytes();
                out.extend_from_slice(&tag);
                out
            }
            Seal::None => record,
        })
    }

    /// Re-wraps the key under a new master password (the secrets stay as they are) and saves.
    /// The `.bak` is replaced too, so no copy that opens with the old password is left behind.
    pub fn change_password(
        &mut self,
        new_password: &str,
        kdf: KdfParams,
    ) -> Result<(), VaultError> {
        let new_header = wrap_dek(&self.dek, new_password, kdf)?;
        self.replace_header(new_header)
    }

    /// Whether `password` is the current master password (one key derivation, ~1 s).
    pub fn check_password(&self, password: &str) -> bool {
        unwrap_dek(&self.header, password).is_some_and(|dek| *dek == *self.dek)
    }

    /// [`Vault::change_password`] after checking the current password. Both key derivations
    /// run at the same time, so this takes about as long as one.
    pub fn change_password_checked(
        &mut self,
        current: &str,
        new_password: &str,
        kdf: KdfParams,
    ) -> Result<(), VaultError> {
        let (ok, new_header) = std::thread::scope(|s| {
            let check = s.spawn(|| self.check_password(current));
            let new_header = wrap_dek(&self.dek, new_password, kdf);
            (check.join().unwrap_or(false), new_header)
        });
        if !ok {
            return Err(VaultError::CouldNotUnlock);
        }
        self.replace_header(new_header?)
    }

    /// Saves under a new key header and refreshes the `.bak`, so no copy that opens with the
    /// old password is left behind. On failure the old header stays.
    fn replace_header(&mut self, new_header: KeyHeader) -> Result<(), VaultError> {
        let old_header = std::mem::replace(&mut self.header, new_header);
        if let Err(e) = self.save() {
            self.header = old_header;
            return Err(e);
        }
        std::fs::copy(&self.path, backup_path(&self.path))
            .map(|_| ())
            .map_err(|e| VaultError::Io(format!("Cannot refresh the vault backup: {e}")))
    }

    /// Writes a backup without the DPAPI layer, to open on another PC or account with the
    /// master password ([`Vault::import_backup`]).
    pub fn export_backup(&self, dest: &Path) -> Result<(), VaultError> {
        let record = self.encrypt()?;
        crate::config::write_atomic(dest, &record).map_err(|e| VaultError::Io(format!("{e:#}")))
    }

    /// Header + doubly encrypted body.
    fn encrypt(&self) -> Result<Vec<u8>, VaultError> {
        let mut gcm_nonce = [0u8; GCM_NONCE_LEN];
        let mut xnonce = [0u8; XNONCE_LEN];
        random(&mut gcm_nonce)?;
        random(&mut xnonce)?;
        let header = encode_header(&self.header, &gcm_nonce, &xnonce);
        let (aes, xchacha) = body_ciphers(&self.dek);

        let mut body = encode_body(&self.secrets, 2 * TAG_LEN);
        let sealed = aes
            .encrypt_in_place(&gcm_nonce.into(), &header, &mut *body)
            .and_then(|()| xchacha.encrypt_in_place(&xnonce.into(), &header, &mut *body));
        sealed.map_err(|_| VaultError::Io("Cannot encrypt the vault".into()))?;

        let mut out = Vec::with_capacity(HEADER_LEN + body.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(&body);
        Ok(out)
    }
}

/// Writes a vault file: temp file, fsync, rename; the previous file is kept as `<name>.bak`.
pub fn write_sealed(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    if path.exists() {
        std::fs::copy(path, backup_path(path))
            .map_err(|e| VaultError::Io(format!("Cannot back up the vault: {e}")))?;
    }
    crate::config::write_atomic(path, bytes).map_err(|e| VaultError::Io(format!("{e:#}")))
}

pub fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bak");
    path.with_file_name(name)
}

fn read_file(path: &Path) -> Result<Vec<u8>, VaultError> {
    let meta = std::fs::metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => VaultError::NotFound(path.to_path_buf()),
        _ => VaultError::Io(format!("Cannot read {}: {e}", path.display())),
    })?;
    if meta.len() > MAX_FILE {
        return Err(VaultError::CouldNotUnlock);
    }
    std::fs::read(path).map_err(|e| VaultError::Io(format!("Cannot read {}: {e}", path.display())))
}

fn random(buf: &mut [u8]) -> Result<(), VaultError> {
    getrandom::fill(buf).map_err(|e| VaultError::Io(format!("No system randomness: {e}")))
}

fn derive_kek(
    password: &[u8],
    salt: &[u8; SALT_LEN],
    kdf: &KdfParams,
) -> Option<Zeroizing<[u8; KEY_LEN]>> {
    let mut kek = Zeroizing::new([0u8; KEY_LEN]);
    kdf.argon2()?
        .hash_password_into(password, salt, &mut kek[..])
        .ok()?;
    Some(kek)
}

/// The bytes the DEK wrap authenticates: magic, version, KDF id and parameters, salt.
fn key_aad(kdf: &KdfParams, salt: &[u8; SALT_LEN]) -> [u8; OFF_DEK_NONCE] {
    let mut aad = [0u8; OFF_DEK_NONCE];
    aad[0..4].copy_from_slice(MAGIC);
    aad[4..6].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    aad[6] = KDF_ARGON2ID_13;
    aad[7] = 0;
    aad[8..12].copy_from_slice(&kdf.m_kib.to_le_bytes());
    aad[12..16].copy_from_slice(&kdf.t.to_le_bytes());
    aad[16..20].copy_from_slice(&kdf.p.to_le_bytes());
    aad[OFF_SALT..OFF_DEK_NONCE].copy_from_slice(salt);
    aad
}

/// Wraps `dek` under a key derived from `password` with a fresh salt and nonce.
fn wrap_dek(dek: &[u8; KEY_LEN], password: &str, kdf: KdfParams) -> Result<KeyHeader, VaultError> {
    if !kdf.strong_enough() {
        return Err(VaultError::WeakKdf(kdf));
    }
    let mut salt = [0u8; SALT_LEN];
    let mut dek_nonce = [0u8; XNONCE_LEN];
    random(&mut salt)?;
    random(&mut dek_nonce)?;
    let kek = derive_kek(password.as_bytes(), &salt, &kdf)
        .ok_or_else(|| VaultError::Io("Key derivation failed".into()))?;
    let cipher = XChaCha20Poly1305::new_from_slice(&kek[..])
        .map_err(|_| VaultError::Io("Bad key length".into()))?;
    let mut buf: Vec<u8> = Vec::with_capacity(WRAPPED_DEK_LEN);
    buf.extend_from_slice(dek);
    let mut buf = Zeroizing::new(buf);
    cipher
        .encrypt_in_place(&dek_nonce.into(), &key_aad(&kdf, &salt), &mut *buf)
        .map_err(|_| VaultError::Io("Cannot wrap the vault key".into()))?;
    let mut wrapped_dek = [0u8; WRAPPED_DEK_LEN];
    wrapped_dek.copy_from_slice(&buf);
    Ok(KeyHeader {
        kdf,
        salt,
        dek_nonce,
        wrapped_dek,
    })
}

fn encode_header(
    key: &KeyHeader,
    gcm_nonce: &[u8; GCM_NONCE_LEN],
    xnonce: &[u8; XNONCE_LEN],
) -> [u8; HEADER_LEN] {
    let mut h = [0u8; HEADER_LEN];
    h[..OFF_DEK_NONCE].copy_from_slice(&key_aad(&key.kdf, &key.salt));
    h[OFF_DEK_NONCE..OFF_WRAPPED_DEK].copy_from_slice(&key.dek_nonce);
    h[OFF_WRAPPED_DEK..OFF_GCM_NONCE].copy_from_slice(&key.wrapped_dek);
    h[OFF_GCM_NONCE..OFF_XNONCE].copy_from_slice(gcm_nonce);
    h[OFF_XNONCE..HEADER_LEN].copy_from_slice(xnonce);
    h
}

fn body_ciphers(dek: &[u8; KEY_LEN]) -> (Aes256Gcm, XChaCha20Poly1305) {
    let hk = Hkdf::<Sha256>::new(None, dek);
    let mut k_aes = Zeroizing::new([0u8; KEY_LEN]);
    let mut k_xchacha = Zeroizing::new([0u8; KEY_LEN]);
    // 32 bytes is far below HKDF-SHA256's 8160-byte limit.
    hk.expand(INFO_AES, &mut k_aes[..]).expect("hkdf length");
    hk.expand(INFO_XCHACHA, &mut k_xchacha[..])
        .expect("hkdf length");
    (
        Aes256Gcm::new_from_slice(&k_aes[..]).expect("32-byte key"),
        XChaCha20Poly1305::new_from_slice(&k_xchacha[..]).expect("32-byte key"),
    )
}

/// HMAC over everything before the tag of a sealed file, keyed from the DEK.
fn seal_mac(dek: &[u8; KEY_LEN], sealed: &[u8]) -> Hmac<Sha256> {
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    Hkdf::<Sha256>::new(None, dek)
        .expand(INFO_SEAL_MAC, &mut key[..])
        .expect("hkdf length");
    let mut mac =
        <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(&key[..]).expect("any key length");
    mac.update(sealed);
    mac
}

type Opened = (
    KeyHeader,
    Zeroizing<[u8; KEY_LEN]>,
    BTreeMap<String, Zeroizing<String>>,
);

/// What opens the data key: the master password (layer 1) or the key itself (Windows Hello).
#[derive(Clone, Copy)]
enum Unlock<'a> {
    Password(&'a str),
    Dek(&'a [u8; KEY_LEN]),
}

/// Checks and decrypts a record. Every failure is [`VaultError::CouldNotUnlock`].
fn decrypt(record: &[u8], unlock: Unlock<'_>) -> Result<Opened, VaultError> {
    const FAIL: VaultError = VaultError::CouldNotUnlock;
    if record.len() < HEADER_LEN + 2 * TAG_LEN || &record[0..4] != MAGIC {
        return Err(FAIL);
    }
    let header: &[u8; HEADER_LEN] = record[..HEADER_LEN].try_into().map_err(|_| FAIL)?;
    let u32_at = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap_or_default());
    if u16::from_le_bytes([header[4], header[5]]) != FORMAT_VERSION
        || header[6] != KDF_ARGON2ID_13
        || header[7] != 0
    {
        return Err(FAIL);
    }
    let kdf = KdfParams {
        m_kib: u32_at(8),
        t: u32_at(12),
        p: u32_at(16),
    };
    if !kdf.readable() {
        return Err(FAIL);
    }
    let key = KeyHeader {
        kdf,
        salt: header[OFF_SALT..OFF_DEK_NONCE]
            .try_into()
            .map_err(|_| FAIL)?,
        dek_nonce: header[OFF_DEK_NONCE..OFF_WRAPPED_DEK]
            .try_into()
            .map_err(|_| FAIL)?,
        wrapped_dek: header[OFF_WRAPPED_DEK..OFF_GCM_NONCE]
            .try_into()
            .map_err(|_| FAIL)?,
    };
    let gcm_nonce: [u8; GCM_NONCE_LEN] = header[OFF_GCM_NONCE..OFF_XNONCE]
        .try_into()
        .map_err(|_| FAIL)?;
    let xnonce: [u8; XNONCE_LEN] = header[OFF_XNONCE..HEADER_LEN]
        .try_into()
        .map_err(|_| FAIL)?;

    // Layer 1: the password unwraps the DEK (Hello brings the DEK itself; the body's
    // authentication tags are what prove it right).
    let dek = match unlock {
        Unlock::Password(password) => unwrap_dek(&key, password).ok_or(FAIL)?,
        Unlock::Dek(dek) => Zeroizing::new(*dek),
    };

    // Layer 2: the cascade, outer layer first.
    let (aes, xchacha) = body_ciphers(&dek);
    let mut body = Zeroizing::new(record[HEADER_LEN..].to_vec());
    xchacha
        .decrypt_in_place(&xnonce.into(), header, &mut *body)
        .and_then(|()| aes.decrypt_in_place(&gcm_nonce.into(), header, &mut *body))
        .map_err(|_| FAIL)?;
    let secrets = decode_body(&body).ok_or(FAIL)?;
    Ok((key, dek, secrets))
}

/// The DEK, if `password` is the one it was wrapped with.
fn unwrap_dek(key: &KeyHeader, password: &str) -> Option<Zeroizing<[u8; KEY_LEN]>> {
    let kek = derive_kek(password.as_bytes(), &key.salt, &key.kdf)?;
    let wrap = XChaCha20Poly1305::new_from_slice(&kek[..]).ok()?;
    let mut buf = Zeroizing::new(key.wrapped_dek.to_vec());
    wrap.decrypt_in_place(
        &key.dek_nonce.into(),
        &key_aad(&key.kdf, &key.salt),
        &mut *buf,
    )
    .ok()?;
    let mut dek = Zeroizing::new([0u8; KEY_LEN]);
    dek.copy_from_slice(&buf);
    Some(dek)
}

/// `count u32 | (id_len u16, id, len u32, secret)*`, zero-padded to [`BODY_PAD`]. The buffer
/// is allocated once with `spare` extra bytes, so encrypting in place never reallocates
/// (which would leave a plaintext copy behind in freed memory).
fn encode_body(secrets: &BTreeMap<String, Zeroizing<String>>, spare: usize) -> Zeroizing<Vec<u8>> {
    let raw: usize = 4 + secrets
        .iter()
        .map(|(id, s)| 2 + id.len() + 4 + s.len())
        .sum::<usize>();
    let padded = raw.div_ceil(BODY_PAD).max(1) * BODY_PAD;
    let mut out = Zeroizing::new(Vec::with_capacity(padded + spare));
    out.extend_from_slice(&(secrets.len() as u32).to_le_bytes());
    for (id, secret) in secrets {
        let id = &id.as_bytes()[..id.len().min(usize::from(u16::MAX))];
        out.extend_from_slice(&(id.len() as u16).to_le_bytes());
        out.extend_from_slice(id);
        out.extend_from_slice(&(secret.len() as u32).to_le_bytes());
        out.extend_from_slice(secret.as_bytes());
    }
    out.resize(padded, 0);
    out
}

fn decode_body(body: &[u8]) -> Option<BTreeMap<String, Zeroizing<String>>> {
    let rest = &mut &body[..];
    let count = u32::from_le_bytes(take(rest, 4)?.try_into().ok()?);
    let mut secrets = BTreeMap::new();
    for _ in 0..count {
        let id_len = u16::from_le_bytes(take(rest, 2)?.try_into().ok()?);
        let id = std::str::from_utf8(take(rest, usize::from(id_len))?)
            .ok()?
            .to_owned();
        let len = u32::from_le_bytes(take(rest, 4)?.try_into().ok()?) as usize;
        let secret = std::str::from_utf8(take(rest, len)?).ok()?;
        secrets.insert(id, Zeroizing::new(secret.to_owned()));
    }
    Some(secrets)
}

fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, tail) = rest.split_at_checked(n)?;
    *rest = tail;
    Some(head)
}
