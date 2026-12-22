//! Windows Hello unlock (T11.7). The vault's data key (DEK) is wrapped under a key that only
//! Windows Hello can produce, and the wrapped copy sits beside the vault as `vault.hello`.
//!
//! ```text
//! enrol:  random challenge ──Hello key signs──► signature (the same every time, it's RSA PKCS#1)
//!         K_hello = HKDF-SHA256(ikm = signature, salt = challenge, info)
//!         DEK ──AES-256-GCM(K_hello, nonce, aad = challenge)──► wrapped DEK
//!         vault.hello = DPAPI( "CLMH" v1 | challenge | nonce | wrapped DEK )
//! unlock: DPAPI opens the file (same Windows account), Hello signs the challenge again
//!         (face, fingerprint or PIN), K_hello unwraps the DEK, the DEK opens vault.bin.
//! ```
//!
//! The Hello key lives in the TPM (or the account's key store) of this PC and this user:
//! `vault.hello` copied anywhere else is useless, and so is `vault.bin` on its own. The master
//! password keeps working as before, and is what the vault's own settings still ask for.
//! Cancelling the Hello prompt is reported as [`HelloError::Cancelled`] so the dialog can fall
//! back to the password.

use std::path::{Path, PathBuf};

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{AeadInOut, KeyInit};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use super::{KEY_LEN, dpapi};

const MAGIC: &[u8; 4] = b"CLMH";
const VERSION: u16 = 1;
const CHALLENGE_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const BLOB_LEN: usize = 6 + CHALLENGE_LEN + NONCE_LEN + KEY_LEN + TAG_LEN;
const INFO: &[u8] = b"climinal/vault/hello/aes-256-gcm/v1";
/// The Hello key's name, shown by Windows in the sign-in prompt.
const CREDENTIAL: &str = "climinal vault";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HelloError {
    #[error("Windows Hello is not set up on this PC (no PIN, face or fingerprint)")]
    NotAvailable,
    #[error("Windows Hello was cancelled")]
    Cancelled,
    /// There is no `vault.hello` for this vault.
    #[error("Windows Hello is not set up for the vault")]
    NotEnrolled,
    /// The file is there but does not open: another account or PC, or a Hello key that was
    /// made anew since.
    #[error("Windows Hello cannot open the vault on this PC; use the master password")]
    CannotOpen,
    #[error("Windows Hello failed: {0}")]
    Failed(String),
}

/// Signs a challenge with a key that only this user on this PC can use. The real one is
/// Windows Hello; tests use a stand-in.
pub trait Signer: Send + Sync {
    /// Whether signing can work at all here (Hello is set up).
    fn available(&self) -> bool;
    /// The signature over `challenge`, the same for the same challenge every time; creates the
    /// key when `create` and there is none yet.
    fn sign(&self, challenge: &[u8], create: bool) -> Result<Vec<u8>, HelloError>;
}

/// `vault.bin` → `vault.hello`.
pub fn path_for(vault: &Path) -> PathBuf {
    vault.with_extension("hello")
}

/// Wraps `dek` under a fresh Hello-derived key and writes `vault.hello`.
pub fn enrol(file: &Path, dek: &[u8; KEY_LEN], signer: &dyn Signer) -> Result<(), HelloError> {
    if !signer.available() {
        return Err(HelloError::NotAvailable);
    }
    let mut challenge = [0u8; CHALLENGE_LEN];
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut challenge).map_err(|e| HelloError::Failed(e.to_string()))?;
    getrandom::fill(&mut nonce).map_err(|e| HelloError::Failed(e.to_string()))?;
    let signature = Zeroizing::new(signer.sign(&challenge, true)?);
    let key = wrapping_key(&signature, &challenge);
    let cipher =
        Aes256Gcm::new_from_slice(&key[..]).map_err(|e| HelloError::Failed(e.to_string()))?;
    let mut wrapped = dek.to_vec();
    cipher
        .encrypt_in_place(&nonce.into(), &challenge, &mut wrapped)
        .map_err(|_| HelloError::Failed("cannot wrap the key".into()))?;
    let mut blob = Vec::with_capacity(BLOB_LEN);
    blob.extend_from_slice(MAGIC);
    blob.extend_from_slice(&VERSION.to_le_bytes());
    blob.extend_from_slice(&challenge);
    blob.extend_from_slice(&nonce);
    blob.extend_from_slice(&wrapped);
    let sealed = dpapi::protect(&blob).map_err(|e| HelloError::Failed(e.to_string()))?;
    std::fs::write(file, sealed).map_err(|e| HelloError::Failed(e.to_string()))
}

/// Asks Hello to sign and unwraps the DEK from `vault.hello`.
pub fn unwrap(file: &Path, signer: &dyn Signer) -> Result<Zeroizing<[u8; KEY_LEN]>, HelloError> {
    let sealed = match std::fs::read(file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(HelloError::NotEnrolled),
        Err(e) => return Err(HelloError::Failed(e.to_string())),
    };
    let blob = dpapi::unprotect(&sealed).map_err(|e| {
        tracing::debug!("vault.hello seal didn't open: {e}");
        HelloError::CannotOpen
    })?;
    let (challenge, nonce, wrapped) = parse(&blob).ok_or(HelloError::CannotOpen)?;
    if !signer.available() {
        return Err(HelloError::NotAvailable);
    }
    let signature = Zeroizing::new(signer.sign(challenge, false)?);
    let key = wrapping_key(&signature, challenge);
    let cipher = Aes256Gcm::new_from_slice(&key[..]).map_err(|_| HelloError::CannotOpen)?;
    let mut buf = Zeroizing::new(wrapped.to_vec());
    cipher
        .decrypt_in_place(nonce.into(), challenge, &mut *buf)
        .map_err(|_| HelloError::CannotOpen)?;
    let mut dek = Zeroizing::new([0u8; KEY_LEN]);
    dek.copy_from_slice(&buf);
    Ok(dek)
}

/// Removes `vault.hello`; fine when there is none.
pub fn forget(file: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn parse(blob: &[u8]) -> Option<(&[u8], &[u8; NONCE_LEN], &[u8])> {
    if blob.len() != BLOB_LEN || &blob[..4] != MAGIC || blob[4..6] != VERSION.to_le_bytes() {
        return None;
    }
    let challenge = &blob[6..6 + CHALLENGE_LEN];
    let nonce = blob[6 + CHALLENGE_LEN..6 + CHALLENGE_LEN + NONCE_LEN]
        .try_into()
        .ok()?;
    let wrapped = &blob[6 + CHALLENGE_LEN + NONCE_LEN..];
    Some((challenge, nonce, wrapped))
}

fn wrapping_key(signature: &[u8], challenge: &[u8]) -> Zeroizing<[u8; KEY_LEN]> {
    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    Hkdf::<Sha256>::new(Some(challenge), signature)
        .expand(INFO, &mut key[..])
        .expect("32 bytes is a valid HKDF output length");
    key
}

/// Windows Hello through `KeyCredentialManager`: an RSA key in the TPM, used only after the
/// user proves who they are. Call from a thread that is not the UI's: the prompt blocks.
pub struct WindowsHello;

#[cfg(windows)]
impl Signer for WindowsHello {
    fn available(&self) -> bool {
        winrt::available().unwrap_or_else(|e| {
            tracing::debug!("Windows Hello availability unknown: {e}");
            false
        })
    }

    fn sign(&self, challenge: &[u8], create: bool) -> Result<Vec<u8>, HelloError> {
        winrt::sign(challenge, create)
    }
}

#[cfg(not(windows))]
impl Signer for WindowsHello {
    fn available(&self) -> bool {
        false
    }

    fn sign(&self, _challenge: &[u8], _create: bool) -> Result<Vec<u8>, HelloError> {
        Err(HelloError::NotAvailable)
    }
}

#[cfg(windows)]
mod winrt {
    use windows::Security::Credentials::{
        KeyCredentialCreationOption, KeyCredentialManager, KeyCredentialStatus,
    };
    use windows::Security::Cryptography::CryptographicBuffer;
    use windows::core::HSTRING;

    use super::{CREDENTIAL, HelloError};

    // No CoInitialize here: the `windows` crate joins the process-wide MTA by itself
    // (CoIncrementMTAUsage) when a thread has no apartment, and caches activation factories
    // for the life of the process. A CoInitialize/CoUninitialize pair per call would tear that
    // apartment down under the cache and crash the next call.

    pub fn available() -> windows::core::Result<bool> {
        KeyCredentialManager::IsSupportedAsync()?.join()
    }

    pub fn sign(challenge: &[u8], create: bool) -> Result<Vec<u8>, HelloError> {
        let failed = |e: windows::core::Error| HelloError::Failed(e.message());
        let name = HSTRING::from(CREDENTIAL);
        let opened = KeyCredentialManager::OpenAsync(&name)
            .and_then(|op| op.join())
            .map_err(failed)?;
        let credential = match opened.Status().map_err(failed)? {
            KeyCredentialStatus::Success => opened.Credential().map_err(failed)?,
            KeyCredentialStatus::NotFound if create => {
                let made = KeyCredentialManager::RequestCreateAsync(
                    &name,
                    KeyCredentialCreationOption::ReplaceExisting,
                )
                .and_then(|op| op.join())
                .map_err(failed)?;
                let status = made.Status().map_err(failed)?;
                if status != KeyCredentialStatus::Success {
                    return Err(status_error(status));
                }
                made.Credential().map_err(failed)?
            }
            KeyCredentialStatus::NotFound => return Err(HelloError::CannotOpen),
            other => return Err(status_error(other)),
        };
        let data = CryptographicBuffer::CreateFromByteArray(challenge).map_err(failed)?;
        let signed = credential
            .RequestSignAsync(&data)
            .and_then(|op| op.join())
            .map_err(failed)?;
        let status = signed.Status().map_err(failed)?;
        if status != KeyCredentialStatus::Success {
            return Err(status_error(status));
        }
        let buffer = signed.Result().map_err(failed)?;
        let mut out = windows::core::Array::<u8>::new();
        CryptographicBuffer::CopyToByteArray(&buffer, &mut out).map_err(failed)?;
        Ok(out.to_vec())
    }

    fn status_error(status: KeyCredentialStatus) -> HelloError {
        match status {
            KeyCredentialStatus::UserCanceled | KeyCredentialStatus::UserPrefersPassword => {
                HelloError::Cancelled
            }
            KeyCredentialStatus::NotFound => HelloError::NotAvailable,
            KeyCredentialStatus::SecurityDeviceLocked => {
                HelloError::Failed("the security device is locked; try again later".into())
            }
            other => HelloError::Failed(format!("status {}", other.0)),
        }
    }
}

#[cfg(test)]
pub mod testing {
    use super::{HelloError, Signer};
    use aes_gcm::aead::KeyInit;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    use std::sync::Mutex;

    /// Stands in for Hello: HMAC of the challenge under a per-"device" key, so two PCs give
    /// different signatures; can be told to cancel or be unavailable.
    pub struct FakeHello {
        pub device: [u8; 32],
        pub available: bool,
        pub cancel: Mutex<bool>,
        pub signatures: Mutex<u32>,
    }

    impl FakeHello {
        pub fn device(seed: u8) -> Self {
            Self {
                device: [seed; 32],
                available: true,
                cancel: Mutex::new(false),
                signatures: Mutex::new(0),
            }
        }
    }

    impl Signer for FakeHello {
        fn available(&self) -> bool {
            self.available
        }

        fn sign(&self, challenge: &[u8], _create: bool) -> Result<Vec<u8>, HelloError> {
            if *self.cancel.lock().unwrap() {
                return Err(HelloError::Cancelled);
            }
            *self.signatures.lock().unwrap() += 1;
            let mut mac = Hmac::<Sha256>::new_from_slice(&self.device).unwrap();
            mac.update(challenge);
            Ok(mac.finalize().into_bytes().to_vec())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::FakeHello;
    use super::*;

    #[test]
    fn the_same_device_unwraps_another_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let file = path_for(&dir.path().join("vault.bin"));
        assert_eq!(file.file_name().unwrap(), "vault.hello");
        let dek = [7u8; KEY_LEN];
        let here = FakeHello::device(1);
        assert_eq!(unwrap(&file, &here), Err(HelloError::NotEnrolled));
        enrol(&file, &dek, &here).unwrap();
        assert_eq!(*unwrap(&file, &here).unwrap(), dek);
        assert_eq!(*here.signatures.lock().unwrap(), 2);
        // Another PC (another Hello key) gets nothing out of the file.
        let elsewhere = FakeHello::device(2);
        assert_eq!(unwrap(&file, &elsewhere), Err(HelloError::CannotOpen));
        // The blob without its DPAPI layer is not accepted either.
        let sealed = std::fs::read(&file).unwrap();
        assert!(
            !sealed.windows(4).any(|w| w == MAGIC),
            "the magic is inside the seal"
        );
        assert!(!sealed.windows(KEY_LEN).any(|w| w == dek));
        std::fs::write(&file, b"CLMH\x01\x00garbage").unwrap();
        assert_eq!(unwrap(&file, &here), Err(HelloError::CannotOpen));
        // Cancelling the prompt is its own answer.
        enrol(&file, &dek, &here).unwrap();
        *here.cancel.lock().unwrap() = true;
        assert_eq!(unwrap(&file, &here), Err(HelloError::Cancelled));
        *here.cancel.lock().unwrap() = false;
        forget(&file).unwrap();
        forget(&file).unwrap();
        assert_eq!(unwrap(&file, &here), Err(HelloError::NotEnrolled));
        let mut off = FakeHello::device(1);
        off.available = false;
        assert_eq!(enrol(&file, &dek, &off), Err(HelloError::NotAvailable));
    }

    /// Only asks Windows whether Hello is set up (no prompt); run by hand.
    #[test]
    #[ignore]
    fn windows_hello_answers_whether_it_is_available() {
        let available = std::thread::spawn(|| WindowsHello.available())
            .join()
            .unwrap();
        eprintln!("Windows Hello available: {available}");
    }
}
