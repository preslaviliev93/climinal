//! An OpenSSH-format `known_hosts` file: which host keys the user has accepted.
//!
//! Supports what OpenSSH writes and users edit by hand: several hosts per line, `[host]:port`,
//! hashed hosts (`|1|salt|hash`, HMAC-SHA1), `*`/`?` patterns, `!negation`, comments, CRLF line
//! ends and the `@revoked` marker (`@cert-authority` lines are skipped: no certificates yet).
//! Lines it can't read are skipped, never fatal.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use data_encoding::BASE64;
use hmac::{KeyInit, Mac};
use russh::keys::PublicKey;

type HmacSha1 = hmac::Hmac<sha1::Sha1>;

/// What the file says about a server's key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    /// This exact key is saved for the host.
    Known,
    /// Nothing saved for this key type. `other_types` lists key types saved for the host.
    Unknown { other_types: Vec<String> },
    /// A different key of the same type is saved (line number, 1-based): possible attack.
    Changed { line: usize },
    /// The key is marked `@revoked`.
    Revoked { line: usize },
}

pub struct KnownHosts {
    path: PathBuf,
}

/// One usable line of the file.
struct Entry<'a> {
    line: usize,
    revoked: bool,
    hosts: &'a str,
    key: PublicKey,
}

impl KnownHosts {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The name a host has in the file: `host`, or `[host]:port` when the port isn't 22.
    fn host_port(host: &str, port: u16) -> String {
        if port == 22 {
            host.to_owned()
        } else {
            format!("[{host}]:{port}")
        }
    }

    fn read(&self) -> Result<String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => Ok(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", self.path.display())),
        }
    }

    fn entries(text: &str) -> impl Iterator<Item = Entry<'_>> {
        text.lines().enumerate().filter_map(|(i, raw)| {
            let mut words = raw.split_whitespace();
            let mut first = words.next()?;
            if first.starts_with('#') {
                return None;
            }
            let mut revoked = false;
            if let Some(marker) = first.strip_prefix('@') {
                match marker {
                    "revoked" => revoked = true,
                    _ => return None, // @cert-authority: certificates aren't supported yet
                }
                first = words.next()?;
            }
            let (algorithm, data) = (words.next()?, words.next()?);
            let key = PublicKey::from_openssh(&format!("{algorithm} {data}")).ok()?;
            Some(Entry {
                line: i + 1,
                revoked,
                hosts: first,
                key,
            })
        })
    }

    /// Looks the server's key up. A missing file means nothing is known yet.
    pub fn check(&self, host: &str, port: u16, key: &PublicKey) -> Result<HostKeyStatus> {
        let text = self.read()?;
        let name = Self::host_port(host, port);
        let mut changed = None;
        let mut other_types = Vec::new();
        let mut known = false;
        for entry in Self::entries(&text).filter(|e| hosts_match(e.hosts, &name)) {
            let same_key = entry.key.key_data() == key.key_data();
            if entry.revoked {
                if same_key {
                    return Ok(HostKeyStatus::Revoked { line: entry.line });
                }
                continue;
            }
            if same_key {
                known = true;
            } else if entry.key.algorithm() == key.algorithm() {
                changed.get_or_insert(entry.line);
            } else {
                let name = entry.key.algorithm().to_string();
                if !other_types.contains(&name) {
                    other_types.push(name);
                }
            }
        }
        Ok(if known {
            HostKeyStatus::Known
        } else if let Some(line) = changed {
            HostKeyStatus::Changed { line }
        } else {
            HostKeyStatus::Unknown { other_types }
        })
    }

    /// Saves the key for the host. With `replace`, the host's saved keys of the same type are
    /// removed first (the user accepted a changed key). Written atomically.
    pub fn save(&self, host: &str, port: u16, key: &PublicKey, replace: bool) -> Result<()> {
        let text = self.read()?;
        let name = Self::host_port(host, port);
        let drop: Vec<usize> = if replace {
            Self::entries(&text)
                .filter(|e| {
                    !e.revoked
                        && e.key.algorithm() == key.algorithm()
                        && hosts_match(e.hosts, &name)
                })
                .map(|e| e.line)
                .collect()
        } else {
            Vec::new()
        };
        let mut out = String::with_capacity(text.len() + 128);
        for (i, line) in text.lines().enumerate() {
            if !drop.contains(&(i + 1)) {
                out.push_str(line);
                out.push('\n');
            }
        }
        let openssh = key.to_openssh().context("cannot encode the host key")?;
        // Our own comment-free form: "<host> <type> <base64>".
        let mut parts = openssh.split_whitespace();
        let (algorithm, data) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        );
        out.push_str(&format!("{name} {algorithm} {data}\n"));
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
        }
        crate::config::write_atomic(&self.path, out.as_bytes())
    }
}

/// Whether a comma-separated host list matches `name`: a negated pattern that matches wins.
fn hosts_match(list: &str, name: &str) -> bool {
    let mut matched = false;
    for pattern in list.split(',') {
        if let Some(negated) = pattern.strip_prefix('!') {
            if glob(negated, name) {
                return false;
            }
        } else if let Some(hashed) = pattern.strip_prefix("|1|") {
            matched |= hashed_match(hashed, name);
        } else {
            matched |= glob(pattern, name);
        }
    }
    matched
}

/// `|1|<salt>|<hash>`: HMAC-SHA1 of the host name keyed with the salt (base64 both).
fn hashed_match(hashed: &str, name: &str) -> bool {
    let Some((salt, hash)) = hashed.split_once('|') else {
        return false;
    };
    let (Ok(salt), Ok(hash)) = (
        BASE64.decode(salt.as_bytes()),
        BASE64.decode(hash.as_bytes()),
    ) else {
        return false;
    };
    let Ok(mac) = HmacSha1::new_from_slice(&salt) else {
        return false;
    };
    mac.chain_update(name.as_bytes())
        .verify_slice(&hash)
        .is_ok()
}

/// Case-insensitive `*` / `?` matching, as in OpenSSH host patterns.
fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED_A: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ";
    const ED_B: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA6rWI3G1sz07DnfFlrouTcysQlj2P+jpNSOEWD9OJ3X";
    const ED_C: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILIG2T/B0l0gaqj3puu510tu9N1OkQ4znY3LYuEm5zCF";

    fn key(text: &str) -> PublicKey {
        PublicKey::from_openssh(text).unwrap()
    }

    fn file(content: &str) -> (tempfile::TempDir, KnownHosts) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known_hosts");
        std::fs::write(&path, content).unwrap();
        (dir, KnownHosts::new(path))
    }

    #[test]
    fn finds_known_changed_and_unknown_keys() {
        let rsa = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAgQDSbX7N/sb3WPJxJwjIoRFhs//UDrNshYK/dpp/OSOHgeEsMqawyGHwIge5GCdqG/uIWAcNkl6OK36n07oCqo9wBPbI3hGNuL8vlYs41utgb0QwY1UlLkjFaHWiQxCtOWT+56B/7nBvEC3nq7fXWg7QHGE0FkjZJFSi+0lztVBh6Q==";
        let content = format!(
            "# comment line\r\n\
             server,10.0.0.5 {ED_A} root@server\r\n\
             [server]:2222 {ED_B}\n\
             |1|O33ESRMWPVkMYIwJ1Uw+n877jTo=|nuuC5vEqXlEZ/8BXQR7m619W6Ak= {ED_C}\n\
             *.lab,!secret.lab {ED_B}\n\
             legacy {rsa}\n\
             garbage line that is not a key\n\
             @cert-authority *.corp {ED_A}\n\
             @revoked * {ED_C}\n"
        );
        let (_dir, kh) = file(&content);
        let check = |host: &str, port: u16, k: &str| kh.check(host, port, &key(k)).unwrap();
        assert_eq!(check("server", 22, ED_A), HostKeyStatus::Known);
        assert_eq!(check("10.0.0.5", 22, ED_A), HostKeyStatus::Known);
        assert_eq!(check("SERVER", 22, ED_A), HostKeyStatus::Known);
        assert_eq!(check("server", 2222, ED_B), HostKeyStatus::Known);
        // Another key of the same type for a known host: changed (line numbers are 1-based).
        assert_eq!(
            check("server", 22, ED_B),
            HostKeyStatus::Changed { line: 2 }
        );
        assert_eq!(
            check("server", 2222, ED_A),
            HostKeyStatus::Changed { line: 3 }
        );
        // Hashed entry (OpenSSH's HashKnownHosts) for example.com.
        assert_eq!(
            check("example.com", 22, ED_C),
            HostKeyStatus::Revoked { line: 9 }
        );
        assert_eq!(
            check("example.com", 22, ED_A),
            HostKeyStatus::Changed { line: 4 }
        );
        // Patterns and negation.
        assert_eq!(check("web1.lab", 22, ED_B), HostKeyStatus::Known);
        assert_eq!(
            check("secret.lab", 22, ED_B),
            HostKeyStatus::Unknown {
                other_types: vec![]
            }
        );
        // Only an RSA key is saved: unknown, but say which types are known.
        assert_eq!(
            check("legacy", 22, ED_A),
            HostKeyStatus::Unknown {
                other_types: vec!["ssh-rsa".into()]
            }
        );
        assert_eq!(
            check("nowhere", 22, ED_A),
            HostKeyStatus::Unknown {
                other_types: vec![]
            }
        );
        // No file yet: nothing known.
        let missing = KnownHosts::new(_dir.path().join("none"));
        assert_eq!(
            missing.check("server", 22, &key(ED_A)).unwrap(),
            HostKeyStatus::Unknown {
                other_types: vec![]
            }
        );
    }

    #[test]
    fn saves_and_replaces_keys() {
        let (dir, kh) = file(&format!("# mine\nother {ED_C}\nserver {ED_A}\n"));
        kh.save("new", 2200, &key(ED_B), false).unwrap();
        assert_eq!(
            kh.check("new", 2200, &key(ED_B)).unwrap(),
            HostKeyStatus::Known
        );
        // Accepting a changed key replaces the old one; other hosts and comments stay.
        kh.save("server", 22, &key(ED_B), true).unwrap();
        assert_eq!(
            kh.check("server", 22, &key(ED_B)).unwrap(),
            HostKeyStatus::Known
        );
        assert_eq!(
            kh.check("server", 22, &key(ED_A)).unwrap(),
            HostKeyStatus::Changed { line: 4 }
        );
        let text = std::fs::read_to_string(kh.path()).unwrap();
        assert_eq!(
            text,
            format!("# mine\nother {ED_C}\n[new]:2200 {ED_B}\nserver {ED_B}\n")
        );
        // Creating the file (and its folder) on first save.
        let fresh = KnownHosts::new(dir.path().join("sub").join("known_hosts"));
        fresh.save("h", 22, &key(ED_A), false).unwrap();
        assert_eq!(
            fresh.check("h", 22, &key(ED_A)).unwrap(),
            HostKeyStatus::Known
        );
    }

    #[test]
    fn host_patterns() {
        assert!(glob("*.example.com", "a.example.com"));
        assert!(glob("web?", "web1"));
        assert!(!glob("web?", "web10"));
        assert!(glob("*", "anything"));
        assert!(glob("[h]:22*", "[h]:2222"));
        assert!(hosts_match("a,b,c", "b"));
        assert!(!hosts_match("*.lab,!x.lab", "x.lab"));
        assert!(hashed_match(
            "O33ESRMWPVkMYIwJ1Uw+n877jTo=|nuuC5vEqXlEZ/8BXQR7m619W6Ak=",
            "example.com"
        ));
        assert!(!hashed_match(
            "O33ESRMWPVkMYIwJ1Uw+n877jTo=|nuuC5vEqXlEZ/8BXQR7m619W6Ak=",
            "example.org"
        ));
    }
}
