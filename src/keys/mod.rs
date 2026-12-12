//! SSH keys: private key files (OpenSSH, PEM/PKCS#1, PKCS#8 and PuTTY `.ppk`, with or
//! without a passphrase), the default keys in `~/.ssh`, and SSH agents (the Windows OpenSSH
//! agent's named pipe and Pageant).
//!
//! Key files are read as they are. [`catalog`] lists the keys climinal knows (`~/.ssh` and
//! the vault), [`generate`] makes new ones.

pub mod catalog;
pub mod generate;

use std::path::{Path, PathBuf};

use russh::keys::agent::client::{AgentClient, AgentStream};
use russh::keys::{HashAlg, PrivateKey, PublicKey};
use zeroize::Zeroizing;

/// The files OpenSSH tries when none is given, in its order (DSA keys are no longer accepted
/// by current servers).
const DEFAULT_KEY_NAMES: [&str; 3] = ["id_ed25519", "id_ecdsa", "id_rsa"];

/// The Windows OpenSSH agent (the `ssh-agent` service).
pub const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// `~/.ssh`, if there is a home folder.
pub fn ssh_dir() -> Option<PathBuf> {
    directories::UserDirs::new().map(|d| d.home_dir().join(".ssh"))
}

/// The default keys that exist in `~/.ssh`.
pub fn default_key_files() -> Vec<PathBuf> {
    let Some(dir) = ssh_dir() else {
        return Vec::new();
    };
    DEFAULT_KEY_NAMES
        .iter()
        .map(|name| dir.join(name))
        .filter(|p| p.is_file())
        .collect()
}

/// `SHA256:…` plus the key type, as shown to people.
pub fn describe(key: &PublicKey) -> String {
    format!(
        "{} {}",
        key.algorithm().as_str(),
        key.fingerprint(HashAlg::Sha256)
    )
}

/// Why a key file couldn't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// The passphrase is missing or wrong.
    WrongPassphrase,
    /// Not a private key we can read (or an I/O error); the text is for the user.
    Unreadable(String),
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongPassphrase => f.write_str("wrong passphrase"),
            Self::Unreadable(why) => f.write_str(why),
        }
    }
}

/// A private key file, read but not yet decrypted.
pub struct KeyFile {
    pub path: PathBuf,
    text: Zeroizing<String>,
    /// Whether a passphrase is needed.
    pub encrypted: bool,
    /// The public half when it is known without the passphrase (always for OpenSSH and
    /// `.ppk` files; for PEM files only with a `.pub` file beside them).
    pub public: Option<PublicKey>,
}

impl std::fmt::Debug for KeyFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyFile")
            .field("path", &self.path)
            .field("encrypted", &self.encrypted)
            .field("public", &self.public.as_ref().map(describe))
            .finish_non_exhaustive()
    }
}

impl KeyFile {
    /// Reads `path` and finds out whether it needs a passphrase.
    pub fn read(path: &Path) -> Result<Self, KeyError> {
        let text = std::fs::read_to_string(path)
            .map(Zeroizing::new)
            .map_err(|e| KeyError::Unreadable(format!("cannot read {}: {e}", path.display())))?;
        Self::parse(path, text, true)
    }

    /// A key kept somewhere else (the vault); `label` names it in prompts and messages.
    pub fn from_text(label: &str, text: Zeroizing<String>) -> Result<Self, KeyError> {
        Self::parse(Path::new(label), text, false)
    }

    /// `beside`: look for a `.pub` file next to `path` for encrypted PEM keys.
    fn parse(path: &Path, text: Zeroizing<String>, beside: bool) -> Result<Self, KeyError> {
        let trimmed = text.trim_start();
        let (encrypted, mut public) = if trimmed.starts_with("PuTTY-User-Key-File-") {
            ppk_header(trimmed)?
        } else if trimmed.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----") {
            let key = PrivateKey::from_openssh(trimmed.as_bytes()).map_err(|e| {
                KeyError::Unreadable(format!("{} is not a valid key: {e}", path.display()))
            })?;
            (key.is_encrypted(), Some(key.public_key().clone()))
        } else if trimmed.starts_with("-----BEGIN ") && trimmed.contains("PRIVATE KEY-----") {
            let encrypted = trimmed.contains("Proc-Type: 4,ENCRYPTED")
                || trimmed.starts_with("-----BEGIN ENCRYPTED PRIVATE KEY-----");
            (encrypted, None)
        } else {
            return Err(KeyError::Unreadable(format!(
                "{} is not a private key (OpenSSH, PEM or PuTTY .ppk)",
                path.display()
            )));
        };
        let mut file = Self {
            path: path.to_path_buf(),
            text,
            encrypted,
            public: None,
        };
        if !encrypted {
            // Checks the file now, and gives the public half of PEM keys.
            public = Some(file.unlock(None)?.public_key().clone());
        } else if public.is_none() && beside {
            let mut pub_path = path.as_os_str().to_owned();
            pub_path.push(".pub");
            public = PublicKey::read_openssh_file(Path::new(&pub_path)).ok();
        }
        file.public = public;
        Ok(file)
    }

    /// The file name, for prompts and messages.
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }

    /// Decrypts the key. Slow on purpose for encrypted keys (bcrypt or Argon2): call it off
    /// the async workers.
    pub fn unlock(&self, passphrase: Option<&str>) -> Result<PrivateKey, KeyError> {
        if self.encrypted && passphrase.is_none_or(str::is_empty) {
            return Err(KeyError::WrongPassphrase);
        }
        let passphrase = if self.encrypted { passphrase } else { None };
        russh::keys::decode_secret_key(&self.text, passphrase).map_err(|e| {
            if self.encrypted {
                // A wrong passphrase shows up as padding, MAC or decoding errors.
                tracing::debug!(key = %self.path.display(), error = %e, "cannot decrypt key");
                KeyError::WrongPassphrase
            } else {
                KeyError::Unreadable(format!("{} is not a valid key: {e}", self.path.display()))
            }
        })
    }
}

/// From a `.ppk` header: whether it's encrypted, and the public key (stored in clear).
fn ppk_header(text: &str) -> Result<(bool, Option<PublicKey>), KeyError> {
    let mut lines = text.lines();
    let mut encrypted = None;
    let mut public: Option<PublicKey> = None;
    let mut comment = None;
    while let Some(line) = lines.next() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim() {
            "Encryption" => encrypted = Some(value != "none"),
            "Comment" => comment = Some(value.to_owned()),
            "Public-Lines" => {
                let count: usize = value.parse().unwrap_or(0);
                let base64: String = lines.by_ref().take(count).map(str::trim).collect();
                public = data_encoding::BASE64
                    .decode(base64.as_bytes())
                    .ok()
                    .and_then(|blob| PublicKey::from_bytes(&blob).ok());
            }
            _ => {}
        }
    }
    if let (Some(public), Some(comment)) = (public.as_mut(), comment) {
        public.set_comment(comment);
    }
    match encrypted {
        Some(encrypted) => Ok((encrypted, public)),
        None => Err(KeyError::Unreadable(
            "the PuTTY key file has no Encryption line".into(),
        )),
    }
}

/// Where to find an SSH agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSource {
    /// An agent listening on a named pipe (the Windows OpenSSH agent, or `SSH_AUTH_SOCK`).
    Pipe(String),
    /// PuTTY's Pageant.
    Pageant,
}

/// An agent connection, whatever its transport.
pub type Agent = AgentClient<Box<dyn AgentStream + Send + Unpin + 'static>>;

impl AgentSource {
    /// `SSH_AUTH_SOCK` when it names a pipe, else the Windows OpenSSH agent; then Pageant.
    pub fn defaults() -> Vec<Self> {
        let pipe = std::env::var("SSH_AUTH_SOCK")
            .ok()
            .filter(|s| s.starts_with(r"\\.\pipe\") || s.starts_with(r"//./pipe/"))
            .unwrap_or_else(|| OPENSSH_AGENT_PIPE.to_owned());
        vec![Self::Pipe(pipe), Self::Pageant]
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Pipe(p) if p == OPENSSH_AGENT_PIPE => "OpenSSH agent",
            Self::Pipe(_) => "SSH agent",
            Self::Pageant => "Pageant",
        }
    }

    /// Connects; fails at once when the agent isn't running.
    pub async fn connect(&self) -> Result<Agent, russh::keys::Error> {
        Ok(match self {
            Self::Pipe(path) => AgentClient::connect_named_pipe(path).await?.dynamic(),
            Self::Pageant => {
                // Connecting to Pageant always succeeds; only the first request finds out
                // whether it runs. Look for its window first, as PuTTY does.
                if !pageant_running() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "Pageant isn't running",
                    )
                    .into());
                }
                AgentClient::connect_pageant().await?.dynamic()
            }
        })
    }
}

/// Pageant's hidden window (class and title "Pageant") exists.
#[allow(unsafe_code)]
fn pageant_running() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
    let name: Vec<u16> = "Pageant\0".encode_utf16().collect();
    // SAFETY: both arguments are valid NUL-terminated UTF-16 strings that outlive the call.
    let window = unsafe { FindWindowW(name.as_ptr(), name.as_ptr()) };
    !window.is_null()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Keys for tests: `ssh-keygen` output (OpenSSH and PEM, passphrase `hunter2` for the
    /// encrypted ones) and PuTTY files from the ssh-key crate's examples (passphrase `123`).
    pub fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("keys")
            .join(name)
    }

    #[test]
    fn reads_every_format() {
        let cases = [
            // (file, encrypted, public known before unlocking)
            ("ed25519", false, true),
            ("ed25519_enc", true, true),
            ("ecdsa_pkcs8_enc", true, false),
            ("rsa_pem_enc", true, true), // thanks to rsa_pem_enc.pub
            ("ed25519.ppk", false, true),
            ("ed25519_enc.ppk", true, true),
            ("rsa_enc.ppk2", true, true),
        ];
        for (name, encrypted, has_public) in cases {
            let file = KeyFile::read(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(file.encrypted, encrypted, "{name}");
            assert_eq!(file.public.is_some(), has_public, "{name}");
            let pass = if name.contains(".ppk") {
                "123"
            } else {
                "hunter2"
            };
            if encrypted {
                assert_eq!(
                    file.unlock(None).unwrap_err(),
                    KeyError::WrongPassphrase,
                    "{name}"
                );
                assert_eq!(
                    file.unlock(Some("nope")).unwrap_err(),
                    KeyError::WrongPassphrase,
                    "{name}"
                );
            }
            let key = file
                .unlock(Some(pass))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            if let Some(public) = &file.public {
                assert_eq!(key.public_key().key_data(), public.key_data(), "{name}");
            }
        }
    }

    #[test]
    fn rejects_other_files() {
        let dir = std::env::temp_dir().join(format!("climinal-keys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let not_key = dir.join("notes.txt");
        std::fs::write(&not_key, "hello").unwrap();
        assert!(matches!(
            KeyFile::read(&not_key),
            Err(KeyError::Unreadable(_))
        ));
        assert!(matches!(
            KeyFile::read(&dir.join("missing")),
            Err(KeyError::Unreadable(_))
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
