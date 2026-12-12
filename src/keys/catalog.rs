//! The keys climinal knows: private keys found in `~/.ssh` (used where they are) and keys
//! kept in the vault (imported or generated there), with what people need to tell them apart.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use russh::keys::ssh_key::public::KeyData;
use russh::keys::{HashAlg, PublicKey};
use zeroize::Zeroizing;

use super::{KeyError, KeyFile};
use crate::vault::Vault;

/// Vault entries holding private keys are named `ssh-key/<name>`.
pub const VAULT_PREFIX: &str = "ssh-key/";

/// Files bigger than this are not keys (a 16384-bit RSA key in PEM is about 13 KiB).
const MAX_KEY_FILE: u64 = 64 * 1024;

/// Names in `~/.ssh` that are never private keys.
const NOT_KEYS: [&str; 5] = [
    "config",
    "known_hosts",
    "authorized_keys",
    "authorized_keys2",
    "environment",
];

/// Where a key lives.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum KeySource {
    /// A file, used where it is (`~/.ssh`, or picked with "Browse…").
    File(PathBuf),
    /// In the vault, under [`vault_id`]`(name)`.
    Vault(String),
}

impl KeySource {
    pub fn name(&self) -> String {
        match self {
            Self::File(path) => path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
            Self::Vault(name) => name.clone(),
        }
    }

    /// Where it is, for people: the folder, or "vault".
    pub fn place(&self) -> String {
        match self {
            Self::File(path) => path
                .parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            Self::Vault(_) => "vault".to_owned(),
        }
    }
}

/// A key, as listed in the key manager and the key picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInfo {
    pub source: KeySource,
    /// `ED25519`, `RSA`, `ECDSA` … (`PEM` when the type is unknown until it is unlocked).
    pub algorithm: String,
    pub bits: Option<u32>,
    /// `SHA256:…`, when the public half is known.
    pub fingerprint: Option<String>,
    /// Protected by a passphrase.
    pub encrypted: bool,
    pub comment: String,
    /// The public key as an `authorized_keys` line.
    pub public_openssh: Option<String>,
}

impl KeyInfo {
    pub fn new(source: KeySource, file: &KeyFile) -> Self {
        let public = file.public.as_ref();
        Self {
            source,
            algorithm: public.map_or_else(|| "PEM".to_owned(), |p| algorithm(p).to_owned()),
            bits: public.and_then(bits),
            fingerprint: public.map(|p| p.fingerprint(HashAlg::Sha256).to_string()),
            encrypted: file.encrypted,
            comment: public
                .map(|p| p.comment().as_str_lossy().to_owned())
                .unwrap_or_default(),
            public_openssh: public.and_then(|p| p.to_openssh().ok()),
        }
    }

    pub fn name(&self) -> String {
        self.source.name()
    }

    /// `ED25519 256` / `RSA 4096`.
    pub fn kind(&self) -> String {
        match self.bits {
            Some(bits) => format!("{} {bits}", self.algorithm),
            None => self.algorithm.clone(),
        }
    }

    /// The fingerprint shortened for a dropdown: `SHA256:AbCdEfGh…`.
    pub fn short_fingerprint(&self) -> String {
        match &self.fingerprint {
            Some(fp) => {
                let cut = fp.char_indices().nth(19).map_or(fp.len(), |(i, _)| i);
                if cut < fp.len() {
                    format!("{}…", &fp[..cut])
                } else {
                    fp.clone()
                }
            }
            None => "fingerprint after unlocking".to_owned(),
        }
    }
}

fn algorithm(key: &PublicKey) -> &'static str {
    match key.key_data() {
        KeyData::Ed25519(_) => "ED25519",
        KeyData::Rsa(_) => "RSA",
        KeyData::Ecdsa(_) => "ECDSA",
        KeyData::SkEd25519(_) => "ED25519-SK",
        KeyData::SkEcdsaSha2NistP256(_) => "ECDSA-SK",
        _ => "OTHER",
    }
}

fn bits(key: &PublicKey) -> Option<u32> {
    match key.key_data() {
        KeyData::Ed25519(_) | KeyData::SkEd25519(_) | KeyData::SkEcdsaSha2NistP256(_) => Some(256),
        KeyData::Rsa(rsa) => Some(rsa.key_size()),
        KeyData::Ecdsa(ec) => Some(match ec.curve() {
            russh::keys::EcdsaCurve::NistP256 => 256,
            russh::keys::EcdsaCurve::NistP384 => 384,
            russh::keys::EcdsaCurve::NistP521 => 521,
        }),
        _ => None,
    }
}

/// The private keys in `dir` (not `.pub` files, `known_hosts` and the like), by name.
pub fn scan_dir(dir: &Path) -> Vec<KeyInfo> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut keys: Vec<KeyInfo> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            !name.ends_with(".pub")
                && !name.starts_with('.')
                && !NOT_KEYS.iter().any(|n| name.starts_with(n))
                && e.metadata()
                    .is_ok_and(|m| m.is_file() && m.len() <= MAX_KEY_FILE)
        })
        .filter_map(|e| {
            let path = e.path();
            KeyFile::read(&path)
                .ok()
                .map(|file| KeyInfo::new(KeySource::File(path), &file))
        })
        .collect();
    keys.sort_by_key(|k| k.name().to_lowercase());
    keys
}

/// Reads one key file (picked with "Browse…" or for importing).
pub fn read_file(path: &Path) -> Result<(KeyInfo, Zeroizing<String>), KeyError> {
    let size = std::fs::metadata(path)
        .map_err(|e| KeyError::Unreadable(format!("cannot read {}: {e}", path.display())))?
        .len();
    if size > MAX_KEY_FILE {
        return Err(KeyError::Unreadable(format!(
            "{} is too big to be a key",
            path.display()
        )));
    }
    let text = std::fs::read_to_string(path)
        .map(Zeroizing::new)
        .map_err(|e| KeyError::Unreadable(format!("cannot read {}: {e}", path.display())))?;
    let file = KeyFile::parse(path, text.clone(), true)?;
    Ok((
        KeyInfo::new(KeySource::File(path.to_path_buf()), &file),
        text,
    ))
}

pub fn vault_id(name: &str) -> String {
    format!("{VAULT_PREFIX}{name}")
}

/// How a vault key is named in prompts and messages.
pub fn vault_label(name: &str) -> String {
    format!("{name} (vault)")
}

/// The keys in the vault, by name. Entries that don't parse are listed with what is known.
pub fn vault_keys(vault: &Vault) -> Vec<KeyInfo> {
    vault
        .ids()
        .filter_map(|id| id.strip_prefix(VAULT_PREFIX))
        .filter_map(|name| {
            let text = Zeroizing::new(vault.get(&vault_id(name))?.to_owned());
            match KeyFile::from_text(&vault_label(name), text) {
                Ok(file) => Some(KeyInfo::new(KeySource::Vault(name.to_owned()), &file)),
                Err(e) => {
                    tracing::warn!(key = name, "unreadable key in the vault: {e}");
                    None
                }
            }
        })
        .collect()
}

/// Key names: 1–64 letters, digits, `.`, `_` or `-` (they become file names too).
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Give the key a name.".into());
    }
    if name.len() > 64 {
        return Err("The name is too long (64 characters at most).".into());
    }
    if name.starts_with('.')
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err("Use letters, digits, '.', '_' and '-' only.".into());
    }
    Ok(())
}

/// `base`, or `base-2`, `base-3` … whichever isn't `taken`.
pub fn unique_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|name| !taken(name))
        .unwrap_or_else(|| base.to_owned())
}

/// A file name turned into a key name ("my key.ppk" → "my_key").
pub fn name_from_file(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    let name = name.trim_start_matches('.').to_owned();
    if name.is_empty() {
        "key".to_owned()
    } else {
        name
    }
}

enum Found {
    Dir(Vec<KeyInfo>),
    File(Result<KeyInfo, KeyError>),
    /// A key file a bookmark names: listed when it is a key, otherwise ignored.
    Known(Option<KeyInfo>),
}

/// The known keys: `~/.ssh` (scanned in the background), keys picked with "Browse…", and the
/// vault's keys while it is unlocked.
#[derive(Default)]
pub struct KeyCatalog {
    files: Vec<KeyInfo>,
    browsed: Vec<KeyInfo>,
    vault: Vec<KeyInfo>,
    /// The vault ids the vault list was made from (`None`: make it again).
    vault_ids: Option<Vec<String>>,
    scanned: bool,
    jobs: Vec<mpsc::Receiver<Found>>,
    /// A browsed file that isn't a key, for the picker to show.
    pub browse_error: Option<String>,
}

impl KeyCatalog {
    /// Scans `~/.ssh` unless that was done already.
    pub fn ensure_scanned(&mut self, ctx: &eframe::egui::Context) {
        if !self.scanned {
            self.rescan(ctx);
        }
    }

    /// Scans `~/.ssh` again, in the background.
    pub fn rescan(&mut self, ctx: &eframe::egui::Context) {
        self.scanned = true;
        let Some(dir) = super::ssh_dir() else {
            return;
        };
        self.spawn(ctx, move || Found::Dir(scan_dir(&dir)));
    }

    /// Reads a file picked with "Browse…" in the background; it is listed when it is a key.
    pub fn add_file(&mut self, ctx: &eframe::egui::Context, path: PathBuf) {
        self.browse_error = None;
        self.spawn(ctx, move || {
            Found::File(read_file(&path).map(|(info, _)| info))
        });
    }

    /// Lists a key file a bookmark names (outside `~/.ssh`), in the background, so the picker
    /// shows it as a key. Unlike [`Self::add_file`] a missing or unreadable file is no error.
    pub fn learn_file(&mut self, ctx: &eframe::egui::Context, path: PathBuf) {
        if self.contains(&KeySource::File(path.clone())) {
            return;
        }
        self.spawn(ctx, move || {
            Found::Known(read_file(&path).ok().map(|(info, _)| info))
        });
    }

    fn spawn(
        &mut self,
        ctx: &eframe::egui::Context,
        work: impl FnOnce() -> Found + Send + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("key scan".into())
            .spawn(move || {
                let _ = tx.send(work());
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => self.jobs.push(rx),
            Err(e) => tracing::warn!("cannot scan keys: {e}"),
        }
    }

    pub fn scanning(&self) -> bool {
        !self.jobs.is_empty()
    }

    /// Collects background results. Call every frame.
    pub fn poll(&mut self) {
        let mut found = Vec::new();
        self.jobs.retain(|rx| match rx.try_recv() {
            Ok(f) => {
                found.push(f);
                false
            }
            Err(mpsc::TryRecvError::Empty) => true,
            Err(mpsc::TryRecvError::Disconnected) => false,
        });
        for f in found {
            match f {
                Found::Dir(keys) => {
                    tracing::debug!(keys = keys.len(), "scanned ~/.ssh");
                    self.files = keys;
                }
                Found::File(Ok(info)) | Found::Known(Some(info)) => {
                    if !self.contains(&info.source) {
                        self.browsed.push(info);
                    }
                }
                Found::File(Err(e)) => self.browse_error = Some(e.to_string()),
                Found::Known(None) => {}
            }
        }
    }

    /// Keeps the vault's keys in step with the vault. `unlocked` without a vault means it is
    /// busy saving: the last list stays.
    pub fn sync_vault(&mut self, vault: Option<&Vault>, unlocked: bool) {
        match vault {
            Some(vault) => {
                let ids: Vec<String> = vault
                    .ids()
                    .filter(|id| id.starts_with(VAULT_PREFIX))
                    .map(str::to_owned)
                    .collect();
                if self.vault_ids.as_ref() != Some(&ids) {
                    self.vault = vault_keys(vault);
                    self.vault_ids = Some(ids);
                }
            }
            None if unlocked => {}
            None => {
                self.vault.clear();
                self.vault_ids = None;
            }
        }
    }

    /// The vault's contents changed under the same names (a backup was imported).
    pub fn vault_changed(&mut self) {
        self.vault_ids = None;
    }

    /// Every known key: vault keys, then `~/.ssh`, then browsed files.
    pub fn keys(&self) -> impl Iterator<Item = &KeyInfo> {
        self.vault.iter().chain(&self.files).chain(
            self.browsed
                .iter()
                .filter(|b| !self.files.iter().any(|f| f.source == b.source)),
        )
    }

    pub fn find(&self, source: &KeySource) -> Option<&KeyInfo> {
        self.keys().find(|k| k.source == *source)
    }

    pub fn contains(&self, source: &KeySource) -> bool {
        self.find(source).is_some()
    }

    /// Is `name` used by a vault key?
    pub fn vault_has(&self, name: &str) -> bool {
        self.vault
            .iter()
            .any(|k| k.source == KeySource::Vault(name.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::tests::fixture;

    #[test]
    fn describes_keys() {
        let (info, _) = read_file(&fixture("ed25519")).unwrap();
        assert_eq!(info.algorithm, "ED25519");
        assert_eq!(info.bits, Some(256));
        assert!(!info.encrypted);
        let fp = info.fingerprint.clone().unwrap();
        assert!(fp.starts_with("SHA256:"), "{fp}");
        assert!(info.short_fingerprint().ends_with('…'));
        assert!(
            info.public_openssh
                .as_deref()
                .unwrap()
                .starts_with("ssh-ed25519 AAAA")
        );

        // PuTTY keys carry their comment in the header.
        let (ppk, _) = read_file(&fixture("rsa_enc.ppk2")).unwrap();
        assert_eq!(ppk.algorithm, "RSA");
        assert!(ppk.bits.unwrap() >= 1024);
        assert!(ppk.encrypted);
        assert!(!ppk.comment.is_empty());

        // An encrypted PKCS#8 key without a .pub: known to be a key, nothing more.
        let (pem, _) = read_file(&fixture("ecdsa_pkcs8_enc")).unwrap();
        assert_eq!(pem.algorithm, "PEM");
        assert_eq!(pem.fingerprint, None);
        assert_eq!(pem.short_fingerprint(), "fingerprint after unlocking");
    }

    #[test]
    fn scans_only_private_keys() {
        let dir = tempfile::tempdir().unwrap();
        for (from, to) in [
            ("ed25519", "id_ed25519"),
            ("ed25519.pub", "id_ed25519.pub"),
            ("ed25519_enc", "ed25519_enc"),
        ] {
            std::fs::copy(fixture(from), dir.path().join(to)).unwrap();
        }
        std::fs::write(
            dir.path().join("known_hosts"),
            "github.com ssh-ed25519 AAAA\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("config"), "Host *\n").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "hello").unwrap();
        std::fs::write(dir.path().join("big"), vec![b'-'; 70_000]).unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let names: Vec<String> = scan_dir(dir.path()).iter().map(KeyInfo::name).collect();
        assert_eq!(names, ["ed25519_enc", "id_ed25519"]);
    }

    #[test]
    fn names() {
        assert!(check_name("id_ed25519").is_ok());
        assert!(check_name("work-2026.key").is_ok());
        for bad in ["", ".hidden", "a/b", "a b", "ключ", &"x".repeat(65)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        let taken = ["k", "k-2"];
        assert_eq!(unique_name("k", |n| taken.contains(&n)), "k-3");
        assert_eq!(unique_name("new", |n| taken.contains(&n)), "new");
        assert_eq!(name_from_file(Path::new(r"C:\x\my key.ppk")), "my_key");
        assert_eq!(name_from_file(Path::new(r"C:\x\.ssh")), "ssh");
        assert!(check_name(&name_from_file(Path::new("é é.pem"))).is_ok());
    }
}
