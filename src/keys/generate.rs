//! New key pairs: Ed25519 (the default) or RSA 4096, in OpenSSH format, optionally with a
//! passphrase (bcrypt-pbkdf + AES-256-CTR, as `ssh-keygen` does).
//!
//! RSA generation takes seconds: call [`generate`] off the UI thread.

use std::path::{Path, PathBuf};

use getrandom::SysRng;
use getrandom::rand_core::UnwrapErr;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyKind {
    #[default]
    Ed25519,
    Rsa4096,
}

impl KeyKind {
    pub const ALL: [Self; 2] = [Self::Ed25519, Self::Rsa4096];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ed25519 => "Ed25519 (recommended)",
            Self::Rsa4096 => "RSA 4096 (for old servers)",
        }
    }

    /// The usual file name (`ssh-keygen`'s default).
    pub fn default_name(self) -> &'static str {
        match self {
            Self::Ed25519 => "id_ed25519",
            Self::Rsa4096 => "id_rsa",
        }
    }
}

/// A new key pair.
pub struct Generated {
    /// The private key in OpenSSH format (encrypted when a passphrase was given).
    pub private: Zeroizing<String>,
    /// The `authorized_keys` line.
    pub public: String,
}

/// Makes a key pair. An empty passphrase leaves the private key unencrypted (fine for keys
/// kept in the vault, which is encrypted itself).
pub fn generate(kind: KeyKind, comment: &str, passphrase: &str) -> Result<Generated, String> {
    let algorithm = match kind {
        KeyKind::Ed25519 => Algorithm::Ed25519,
        // 4096 bits (ssh-key's default size); signatures use SHA-2.
        KeyKind::Rsa4096 => Algorithm::Rsa { hash: None },
    };
    let mut key = PrivateKey::random(&mut UnwrapErr(SysRng), algorithm)
        .map_err(|e| format!("Cannot generate the key: {e}"))?;
    key.set_comment(comment);
    let public = key
        .public_key()
        .to_openssh()
        .map_err(|e| format!("Cannot encode the public key: {e}"))?;
    if !passphrase.is_empty() {
        key = key
            .encrypt(&mut SysRng, passphrase)
            .map_err(|e| format!("Cannot encrypt the key: {e}"))?;
    }
    let private = key
        .to_openssh(LineEnding::LF)
        .map_err(|e| format!("Cannot encode the key: {e}"))?;
    Ok(Generated { private, public })
}

/// Writes `<dir>/<name>` and `<dir>/<name>.pub`; never replaces existing files.
pub fn write_files(dir: &Path, name: &str, key: &Generated) -> Result<PathBuf, String> {
    use std::io::Write;
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    let path = dir.join(name);
    let pub_path = dir.join(format!("{name}.pub"));
    for p in [&path, &pub_path] {
        if p.exists() {
            return Err(format!("{} already exists.", p.display()));
        }
    }
    let write = |p: &Path, bytes: &[u8]| -> Result<(), String> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(p)
            .map_err(|e| format!("Cannot create {}: {e}", p.display()))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("Cannot write {}: {e}", p.display()))
    };
    write(&path, key.private.as_bytes())?;
    if let Err(e) = write(&pub_path, format!("{}\n", key.public).as_bytes()) {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KeyFile;
    use crate::keys::catalog::read_file;

    #[test]
    fn ed25519_with_and_without_passphrase() {
        let plain = generate(KeyKind::Ed25519, "me@pc", "").unwrap();
        assert!(plain.public.starts_with("ssh-ed25519 AAAA"));
        assert!(plain.public.ends_with(" me@pc"));
        let file = KeyFile::from_text("plain", plain.private.clone()).unwrap();
        assert!(!file.encrypted);
        assert_eq!(file.public.unwrap().to_openssh().unwrap(), plain.public);

        let enc = generate(KeyKind::Ed25519, "me@pc", "correct horse").unwrap();
        let file = KeyFile::from_text("enc", enc.private.clone()).unwrap();
        assert!(file.encrypted);
        assert!(file.unlock(Some("wrong")).is_err());
        let key = file.unlock(Some("correct horse")).unwrap();
        assert_eq!(key.public_key().to_openssh().unwrap(), enc.public);
        // Fresh randomness every time.
        assert_ne!(plain.public, enc.public);
    }

    #[test]
    fn rsa_4096() {
        let key = generate(KeyKind::Rsa4096, "rsa@pc", "").unwrap();
        assert!(key.public.starts_with("ssh-rsa AAAA"));
        let file = KeyFile::from_text("rsa", key.private.clone()).unwrap();
        let info = crate::keys::catalog::KeyInfo::new(
            crate::keys::catalog::KeySource::Vault("rsa".into()),
            &file,
        );
        assert_eq!(info.kind(), "RSA 4096");
    }

    #[test]
    fn writes_files_without_replacing() {
        let dir = tempfile::tempdir().unwrap();
        let key = generate(KeyKind::Ed25519, "t", "").unwrap();
        let path = write_files(dir.path(), "id_test", &key).unwrap();
        let (info, _) = read_file(&path).unwrap();
        assert_eq!(info.comment, "t");
        let pub_text = std::fs::read_to_string(dir.path().join("id_test.pub")).unwrap();
        assert_eq!(pub_text.trim_end(), key.public);
        let err = write_files(dir.path(), "id_test", &key).unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        // A .pub left alone also blocks it, and nothing half-written is left.
        std::fs::write(dir.path().join("other.pub"), "x").unwrap();
        assert!(write_files(dir.path(), "other", &key).is_err());
        assert!(!dir.path().join("other").exists());
    }
}
