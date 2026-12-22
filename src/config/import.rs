//! Importing bookmarks from other tools: OpenSSH's `~/.ssh/config`, PuTTY's saved sessions
//! (registry) and a MobaXterm sessions export (`.mxtsessions`). Everything here only reads;
//! the app shows what was found and adds the chosen ones.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use super::bookmarks::{Bookmark, BookmarkKind};

/// Where the imported bookmarks go (sources with their own folders keep them below it).
pub const DEFAULT_FOLDER: &str = "Imported";

/// One bookmark found by an import, with what climinal can't take over from it.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub bookmark: Bookmark,
    /// E.g. "uses ProxyCommand (not supported yet)".
    pub note: Option<String>,
}

/// What a source held: bookmarks, and how many entries were left out (and why).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scan {
    pub found: Vec<Found>,
    pub skipped: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// OpenSSH config

/// Reads `path` (normally `~/.ssh/config`) with its `Include`s.
pub fn ssh_config(path: &Path) -> Result<Scan, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
    let base = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    Ok(parse_ssh_config(&text, &base, &|p| {
        std::fs::read_to_string(p).ok()
    }))
}

/// `~/.ssh/config`, if there is a home folder.
pub fn default_ssh_config() -> Option<PathBuf> {
    crate::keys::ssh_dir().map(|d| d.join("config"))
}

/// A `Host` or `Match` block and its options (lowercase keyword, value), in file order.
struct Block {
    /// Host patterns; empty for the options before the first `Host` (they apply to all).
    patterns: Vec<String>,
    /// A `Match` block: its conditions aren't evaluated, so it applies to nothing.
    is_match: bool,
    options: Vec<(String, String)>,
}

/// Includes nested deeper than this are ignored (OpenSSH stops at 16).
const MAX_INCLUDE_DEPTH: usize = 16;

/// Parses an ssh_config the way OpenSSH resolves it for each concrete host alias: the first value
/// of each option wins, from every block whose patterns match the alias (`Host *` defaults
/// included). Wildcard and negated patterns don't become bookmarks; `Match` blocks are skipped.
/// `read` reads included files (relative paths are relative to `base`, as for `~/.ssh`).
pub fn parse_ssh_config(text: &str, base: &Path, read: &dyn Fn(&Path) -> Option<String>) -> Scan {
    let mut blocks = vec![Block {
        patterns: Vec::new(),
        is_match: false,
        options: Vec::new(),
    }];
    collect_blocks(text, base, read, 0, &mut blocks);

    let mut scan = Scan::default();
    let mut aliases: Vec<&str> = Vec::new();
    for block in &blocks {
        for p in &block.patterns {
            if p.contains(['*', '?', '!']) {
                continue;
            }
            if !aliases.iter().any(|a| a.eq_ignore_ascii_case(p)) {
                aliases.push(p);
            }
        }
    }
    let wildcards = blocks
        .iter()
        .flat_map(|b| &b.patterns)
        .filter(|p| p.contains(['*', '?']) && !p.starts_with('!'))
        .count();
    if wildcards > 0 {
        scan.skipped.push(format!(
            "{wildcards} wildcard host pattern{} (their settings are applied to the hosts \
             they match)",
            if wildcards == 1 { "" } else { "s" }
        ));
    }
    if blocks.iter().any(|b| b.is_match) {
        scan.skipped
            .push("Match blocks (their conditions can't be checked here)".to_owned());
    }

    for alias in aliases {
        let get = |key: &str| -> Option<String> {
            blocks
                .iter()
                .filter(|b| {
                    !b.is_match && (b.patterns.is_empty() || host_matches(&b.patterns, alias))
                })
                .flat_map(|b| &b.options)
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        let mut b = Bookmark::new(BookmarkKind::Ssh, alias);
        b.host = get("hostname").map_or_else(|| alias.to_owned(), |h| tokens(&h, alias));
        b.user = get("user").unwrap_or_default();
        b.port = get("port")
            .and_then(|p| p.parse::<u16>().ok())
            .filter(|&p| p != 22 && p != 0);
        b.key = get("identityfile").map(|k| tokens(&k, alias));
        b.folder = DEFAULT_FOLDER.to_owned();
        // Forwards add up over every matching block, like OpenSSH's; `port host:hostport`
        // becomes our `L port:host:hostport` line (T11.1).
        for (key, letter) in [
            ("localforward", 'L'),
            ("remoteforward", 'R'),
            ("dynamicforward", 'D'),
        ] {
            let lines = blocks
                .iter()
                .filter(|b| {
                    !b.is_match && (b.patterns.is_empty() || host_matches(&b.patterns, alias))
                })
                .flat_map(|b| &b.options)
                .filter(|(k, _)| k == key)
                .map(|(_, v)| {
                    let spec: Vec<&str> = v.split_whitespace().collect();
                    format!("{letter} {}", spec.join(":"))
                });
            b.forwards.extend(lines);
        }
        // ProxyJump: `[user@]host[:port]`, comma-separated hops; aliases become bookmark names,
        // which is how our `jump` names a bookmark (T11.2).
        b.jump = get("proxyjump")
            .filter(|v| !v.eq_ignore_ascii_case("none"))
            .map(|v| v.trim().to_owned());
        let mut notes = Vec::new();
        if get("proxycommand").is_some_and(|v| !v.eq_ignore_ascii_case("none")) {
            notes.push("ProxyCommand");
        }
        let note =
            (!notes.is_empty()).then(|| format!("uses {} (not supported yet)", notes.join(", ")));
        scan.found.push(Found { bookmark: b, note });
    }
    scan
}

fn collect_blocks(
    text: &str,
    base: &Path,
    read: &dyn Fn(&Path) -> Option<String>,
    depth: usize,
    blocks: &mut Vec<Block>,
) {
    for line in text.lines() {
        let Some((key, args)) = split_line(line) else {
            continue;
        };
        match key.as_str() {
            "host" => blocks.push(Block {
                patterns: args,
                is_match: false,
                options: Vec::new(),
            }),
            "match" => blocks.push(Block {
                patterns: Vec::new(),
                is_match: true,
                options: Vec::new(),
            }),
            "include" if depth < MAX_INCLUDE_DEPTH => {
                for pattern in args {
                    for file in include_files(&pattern, base) {
                        if let Some(text) = read(&file) {
                            collect_blocks(&text, base, read, depth + 1, blocks);
                        }
                    }
                }
            }
            "include" => {}
            _ => {
                if let Some(block) = blocks.last_mut()
                    && !args.is_empty()
                {
                    // Forwards are two words (`port host:hostport`); every other option is
                    // its first word.
                    let value = if key.ends_with("forward") {
                        args.join(" ")
                    } else {
                        args.into_iter().next().unwrap_or_default()
                    };
                    block.options.push((key, value));
                }
            }
        }
    }
}

/// `keyword args…` or `keyword=args…`, lowercased keyword; arguments split on whitespace, with
/// "double quotes" keeping spaces. None for blank lines and comments.
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line
        .find(|c: char| c.is_whitespace() || c == '=')
        .unwrap_or(line.len());
    let key = line[..end].to_ascii_lowercase();
    let mut rest = line[end..].trim_start();
    if let Some(r) = rest.strip_prefix('=') {
        rest = r.trim_start();
    }
    let mut args = Vec::new();
    let mut current = String::new();
    let (mut quoted, mut any) = (false, false);
    for c in rest.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    args.push(std::mem::take(&mut current));
                    any = false;
                }
            }
            c => {
                current.push(c);
                any = true;
            }
        }
    }
    if any {
        args.push(current);
    }
    Some((key, args))
}

/// The files an `Include` names: `~/` is home, a relative path is under `base`, and `*` / `?`
/// in the file name are matched against that folder (sorted, as OpenSSH does).
fn include_files(pattern: &str, base: &Path) -> Vec<PathBuf> {
    let path = match pattern.strip_prefix("~/").or(pattern.strip_prefix("~\\")) {
        Some(rest) => match std::env::var_os("USERPROFILE") {
            Some(home) => PathBuf::from(home).join(rest),
            None => return Vec::new(),
        },
        None if Path::new(pattern).is_absolute() => PathBuf::from(pattern),
        None => base.join(pattern),
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !name.contains(['*', '?']) {
        return vec![path];
    }
    let Some(dir) = path.parent() else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| glob(&name, &e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files
}

/// OpenSSH host matching: any pattern matches and no negated one does (ignoring case).
fn host_matches(patterns: &[String], host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let mut matched = false;
    for p in patterns {
        let p = p.to_ascii_lowercase();
        match p.strip_prefix('!') {
            Some(neg) if glob(neg, &host) => return false,
            Some(_) => {}
            None if glob(&p, &host) => matched = true,
            None => {}
        }
    }
    matched
}

/// `*` and `?` wildcards.
fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// `%h` (the alias), `%d` (home, kept as `~`) and `%%` in HostName and IdentityFile.
fn tokens(value: &str, alias: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('h') => out.push_str(alias),
            Some('d') => out.push('~'),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// MobaXterm

/// Parses a MobaXterm sessions export (`.mxtsessions`, also the `[Bookmarks…]` sections of
/// `MobaXterm.ini`). SSH and Telnet sessions become bookmarks in their MobaXterm folders under
/// "Imported"; other kinds (RDP, VNC, serial, …) are counted as skipped.
pub fn parse_mobaxterm(text: &str) -> Scan {
    let mut scan = Scan::default();
    let mut in_bookmarks = false;
    let mut folder = String::new();
    let mut other_kinds = 0;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let trimmed = line.trim();
        if let Some(section) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_bookmarks = section.starts_with("Bookmarks");
            folder.clear();
            continue;
        }
        if !in_bookmarks {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        match name.trim() {
            "SubRep" => {
                folder = value.trim().replace('\\', "/");
                continue;
            }
            "ImgNum" | "" => continue,
            _ => {}
        }
        // "#<icon>#<type>%<host>%<port>%<user>%…#<terminal settings>#…"
        let mut parts = value.trim().trim_start_matches('#').split('#');
        let _icon = parts.next();
        let Some(settings) = parts.next() else {
            continue;
        };
        let fields: Vec<&str> = settings.split('%').collect();
        let kind = match fields.first().copied() {
            Some("0") => BookmarkKind::Ssh,
            Some("1") => BookmarkKind::Telnet,
            _ => {
                other_kinds += 1;
                continue;
            }
        };
        let host = fields.get(1).map_or("", |h| h.trim());
        if host.is_empty() {
            scan.skipped
                .push(format!("\"{}\" has no host", name.trim()));
            continue;
        }
        let mut b = Bookmark::new(kind, name.trim());
        b.host = host.to_owned();
        b.port = fields
            .get(2)
            .and_then(|p| p.trim().parse::<u16>().ok())
            .filter(|&p| p != 0 && Some(p) != kind.default_port());
        if kind == BookmarkKind::Ssh {
            b.user = fields.get(3).map_or("", |u| u.trim()).to_owned();
        }
        b.folder = match folder.trim_matches('/') {
            "" => DEFAULT_FOLDER.to_owned(),
            sub => format!("{DEFAULT_FOLDER}/{sub}"),
        };
        scan.found.push(Found {
            bookmark: b,
            note: None,
        });
    }
    if other_kinds > 0 {
        scan.skipped.push(format!(
            "{other_kinds} session{} of other kinds (RDP, VNC, serial, …)",
            if other_kinds == 1 { "" } else { "s" }
        ));
    }
    scan
}

// ---------------------------------------------------------------------------------------------
// PuTTY

/// One saved PuTTY session as the registry holds it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PuttySession {
    /// The registry key name (URL-encoded: `my%20server`).
    pub key: String,
    pub host: String,
    pub port: Option<u32>,
    pub protocol: String,
    pub user: String,
    pub key_file: String,
}

/// PuTTY sessions to bookmarks: SSH and Telnet ones; "Default Settings" and other protocols are
/// skipped.
pub fn from_putty(sessions: &[PuttySession]) -> Scan {
    let mut scan = Scan::default();
    let mut other = 0;
    for s in sessions {
        let name = url_decode(&s.key);
        if name == "Default Settings" {
            continue;
        }
        let kind = match s.protocol.to_ascii_lowercase().as_str() {
            "ssh" => BookmarkKind::Ssh,
            "telnet" => BookmarkKind::Telnet,
            _ => {
                other += 1;
                continue;
            }
        };
        // PuTTY accepts "user@host" in the host field.
        let (user, host) = match s.host.trim().rsplit_once('@') {
            Some((u, h)) => (u.to_owned(), h.to_owned()),
            None => (s.user.trim().to_owned(), s.host.trim().to_owned()),
        };
        if host.is_empty() {
            scan.skipped.push(format!("\"{name}\" has no host"));
            continue;
        }
        let mut b = Bookmark::new(kind, name);
        b.host = host;
        b.port = s
            .port
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p != 0 && Some(p) != kind.default_port());
        if kind == BookmarkKind::Ssh {
            b.user = user;
            b.key = Some(s.key_file.trim().to_owned()).filter(|k| !k.is_empty());
        }
        b.folder = DEFAULT_FOLDER.to_owned();
        scan.found.push(Found {
            bookmark: b,
            note: None,
        });
    }
    if other > 0 {
        scan.skipped.push(format!(
            "{other} session{} of other kinds (raw, serial, …)",
            if other == 1 { "" } else { "s" }
        ));
    }
    scan
}

/// PuTTY's saved sessions (`HKCU\Software\SimonTatham\PuTTY\Sessions`); empty without PuTTY.
pub fn putty_sessions() -> Vec<PuttySession> {
    #[cfg(windows)]
    {
        registry::putty_sessions()
    }
    #[cfg(not(windows))]
    Vec::new()
}

/// `%XX` escapes, as PuTTY writes session names.
fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// Win32 FFI needs `unsafe`; it is confined to this module, and each block has a SAFETY note.
#[cfg(windows)]
#[allow(unsafe_code)]
mod registry {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey,
        RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    };

    use super::PuttySession;

    const SESSIONS: &str = r"Software\SimonTatham\PuTTY\Sessions";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The names of `root\path`'s subkeys (read-only).
    pub fn subkeys(root: HKEY, path: &str) -> Vec<String> {
        let path = wide(path);
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: a valid null-terminated path and an out pointer for the handle.
        if unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut key) } != 0 {
            return Vec::new();
        }
        let mut names = Vec::new();
        for index in 0.. {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            // SAFETY: `key` is open; `buf` holds `len` UTF-16 units; the other outputs are
            // optional and null.
            let rc = unsafe {
                RegEnumKeyExW(
                    key,
                    index,
                    buf.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc != 0 {
                break; // ERROR_NO_MORE_ITEMS (or a name too long for PuTTY to have written)
            }
            names.push(String::from_utf16_lossy(&buf[..len as usize]));
        }
        // SAFETY: `key` was opened above and is closed once.
        unsafe { RegCloseKey(key) };
        names
    }

    fn string(root: HKEY, path: &str, value: &str) -> Option<String> {
        let (path, value) = (wide(path), wide(value));
        let mut size: u32 = 0;
        // SAFETY: valid strings; a null buffer asks for the size in bytes.
        let rc = unsafe {
            RegGetValueW(
                root,
                path.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if rc != 0 || size > 64 * 1024 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize).div_ceil(2).max(1)];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: `buf` is `size` bytes long.
        let rc = unsafe {
            RegGetValueW(
                root,
                path.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if rc != 0 {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }

    fn dword(root: HKEY, path: &str, value: &str) -> Option<u32> {
        let (path, value) = (wide(path), wide(value));
        let mut data: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: valid strings and a correctly sized output buffer.
        let rc = unsafe {
            RegGetValueW(
                root,
                path.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&mut data as *mut u32).cast(),
                &mut size,
            )
        };
        (rc == 0).then_some(data)
    }

    pub fn putty_sessions() -> Vec<PuttySession> {
        subkeys(HKEY_CURRENT_USER, SESSIONS)
            .into_iter()
            .map(|key| {
                let path = format!(r"{SESSIONS}\{key}");
                let get = |v: &str| string(HKEY_CURRENT_USER, &path, v).unwrap_or_default();
                PuttySession {
                    host: get("HostName"),
                    port: dword(HKEY_CURRENT_USER, &path, "PortNumber"),
                    protocol: get("Protocol"),
                    user: get("UserName"),
                    key_file: get("PublicKeyFile"),
                    key,
                }
            })
            .collect()
    }

    #[cfg(test)]
    #[test]
    fn reads_subkeys() {
        // Every user has these; nothing is written.
        let names = subkeys(HKEY_CURRENT_USER, "Software");
        assert!(
            names.iter().any(|n| n.eq_ignore_ascii_case("Microsoft")),
            "{names:?}"
        );
        assert!(subkeys(HKEY_CURRENT_USER, r"Software\climinal-no-such-key").is_empty());
    }
}

// ---------------------------------------------------------------------------------------------
// Duplicates

/// What makes two bookmarks the same connection: kind, host, port and user (ignoring case).
fn identity(b: &Bookmark) -> (BookmarkKind, String, u16, String) {
    (
        b.kind,
        b.host.trim().to_ascii_lowercase(),
        b.port().or(b.kind.default_port()).unwrap_or(0),
        b.user.trim().to_ascii_lowercase(),
    )
}

/// Marks which found bookmarks are already among `existing` (or earlier in `found`): true =
/// duplicate. Importing again therefore adds nothing.
pub fn duplicates(found: &[Found], existing: &[Bookmark]) -> Vec<bool> {
    let mut seen: HashSet<_> = existing.iter().map(identity).collect();
    found
        .iter()
        .map(|f| !seen.insert(identity(&f.bookmark)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_includes(_: &Path) -> Option<String> {
        None
    }

    #[test]
    fn ssh_config_basics() {
        let text = r#"
# comment
User fallback
Host web web.alias
    HostName 10.0.0.5
    Port 2222
Host db
  hostname=db.example.com
  IdentityFile "~/.ssh/my key"
  IdentityFile ~/.ssh/second
  LocalForward 5432 localhost:5432
  LocalForward 127.0.0.2:8080 web:80
  RemoteForward 2222 localhost:22
  DynamicForward 1080
Host *.internal !secret.internal
  User ops
Host a.internal secret.internal
  ProxyJump bastion
Host gateway
  HostName %h.example.org
Match user nobody
  HostName never
Host *
  User everyone
  Port 2200
"#;
        let scan = parse_ssh_config(text, Path::new("."), &no_includes);
        let names: Vec<_> = scan
            .found
            .iter()
            .map(|f| f.bookmark.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "web",
                "web.alias",
                "db",
                "a.internal",
                "secret.internal",
                "gateway"
            ]
        );
        let by = |n: &str| {
            &scan
                .found
                .iter()
                .find(|f| f.bookmark.name == n)
                .unwrap()
                .bookmark
        };
        // Options before the first Host apply to all, and come first.
        assert_eq!(
            (
                by("web").host.as_str(),
                by("web").port,
                by("web").user.as_str()
            ),
            ("10.0.0.5", Some(2222), "fallback")
        );
        assert_eq!(by("db").host, "db.example.com");
        assert_eq!(by("db").key.as_deref(), Some("~/.ssh/my key"));
        assert_eq!(by("db").port, Some(2200));
        assert_eq!(by("a.internal").user, "fallback");
        assert_eq!(by("gateway").host, "gateway.example.org");
        assert!(by("gateway").folder == DEFAULT_FOLDER);
        let note = scan
            .found
            .iter()
            .find(|f| f.bookmark.name == "a.internal")
            .unwrap();
        assert_eq!(note.note, None, "ProxyJump is taken over as the jump host");
        assert_eq!(note.bookmark.jump.as_deref(), Some("bastion"));
        assert_eq!(by("db").jump, None);
        assert_eq!(
            by("db").forwards,
            [
                "L 5432:localhost:5432",
                "L 127.0.0.2:8080:web:80",
                "R 2222:localhost:22",
                "D 1080"
            ]
        );
        for line in &by("db").forwards {
            crate::transport::forward::Forward::parse(line).unwrap();
        }
        assert!(by("gateway").forwards.is_empty());
        assert!(scan.skipped.iter().any(|s| s.contains("wildcard")));
        assert!(scan.skipped.iter().any(|s| s.contains("Match")));
    }

    #[test]
    fn negation_and_globs() {
        let pats = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(host_matches(
            &pats(&["*.internal", "!secret.internal"]),
            "a.INTERNAL"
        ));
        assert!(!host_matches(
            &pats(&["*.internal", "!secret.internal"]),
            "secret.internal"
        ));
        assert!(host_matches(&pats(&["web?"]), "web1"));
        assert!(!host_matches(&pats(&["web?"]), "web12"));
        assert!(glob("*", ""));
        assert!(glob("a*b*c", "aXXbYc"));
        assert!(!glob("a*b", "ac"));
    }

    #[test]
    fn includes_are_followed() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("conf.d")).unwrap();
        std::fs::write(
            dir.path().join("conf.d/10-work"),
            "Host work1\n HostName w1\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("conf.d/20-home"), "Host home1\n").unwrap();
        std::fs::write(dir.path().join("extra"), "Host extra1\n").unwrap();
        let config = dir.path().join("config");
        std::fs::write(
            &config,
            "Include conf.d/*\nInclude extra missing\nHost main\n",
        )
        .unwrap();
        let scan = ssh_config(&config).unwrap();
        let names: Vec<_> = scan
            .found
            .iter()
            .map(|f| f.bookmark.name.as_str())
            .collect();
        assert_eq!(names, ["work1", "home1", "extra1", "main"]);
        // An include that includes itself stops.
        std::fs::write(&config, "Include config\nHost loop\n").unwrap();
        assert_eq!(ssh_config(&config).unwrap().found.len(), 1);
    }

    #[test]
    fn mobaxterm_sessions() {
        let text = "[Bookmarks]\r\nSubRep=\r\nImgNum=42\r\n\
            web1= #109#0%10.0.0.5%22%root%%-1%-1%%%22%%0%0%0%%%-1%0%0%0%%1080%%0%0%1#MobaFont%10%0#0# #-1\r\n\
            [Bookmarks_1]\r\nSubRep=Datacenter\\Rack 1\r\nImgNum=41\r\n\
            switch= #98#1%192.168.1.2%2323%%%2%%%%%0%0%%1080%#MobaFont%10#0# #-1\r\n\
            desktop= #91#4%10.0.0.9%3389%admin%0%0#MobaFont#0# #-1\r\n\
            ssh8022= #109#0%host8%8022%deploy%%-1%-1%%%22%%0%0%0%%%-1%0#MobaFont#0# #-1\r\n\
            [Misc]\r\nfoo= #109#0%ignored%22%x\r\n";
        let scan = parse_mobaxterm(text);
        let got: Vec<_> = scan
            .found
            .iter()
            .map(|f| {
                let b = &f.bookmark;
                (
                    b.name.as_str(),
                    b.kind,
                    b.host.as_str(),
                    b.port,
                    b.user.as_str(),
                    b.folder.as_str(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (
                    "web1",
                    BookmarkKind::Ssh,
                    "10.0.0.5",
                    None,
                    "root",
                    "Imported"
                ),
                (
                    "switch",
                    BookmarkKind::Telnet,
                    "192.168.1.2",
                    Some(2323),
                    "",
                    "Imported/Datacenter/Rack 1"
                ),
                (
                    "ssh8022",
                    BookmarkKind::Ssh,
                    "host8",
                    Some(8022),
                    "deploy",
                    "Imported/Datacenter/Rack 1"
                ),
            ]
        );
        assert!(
            scan.skipped
                .iter()
                .any(|s| s.contains("1 session of other kinds"))
        );
    }

    #[test]
    fn putty_sessions_convert() {
        let s = |key: &str, host: &str, port: u32, proto: &str, user: &str| PuttySession {
            key: key.into(),
            host: host.into(),
            port: Some(port),
            protocol: proto.into(),
            user: user.into(),
            key_file: if proto == "ssh" {
                r"C:\keys\a.ppk".into()
            } else {
                String::new()
            },
        };
        let scan = from_putty(&[
            s("Default%20Settings", "", 22, "ssh", ""),
            s("my%20server", "admin@10.0.0.1", 22, "ssh", "ignored"),
            s("router", "192.0.2.1", 2333, "ssh", "root"),
            s("switch", "10.1.1.1", 23, "telnet", "x"),
            s("serial", "COM1", 0, "serial", ""),
            s("empty", "", 22, "ssh", ""),
        ]);
        let got: Vec<_> = scan
            .found
            .iter()
            .map(|f| {
                let b = &f.bookmark;
                (
                    b.name.as_str(),
                    b.kind,
                    b.host.as_str(),
                    b.port,
                    b.user.as_str(),
                    b.key.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (
                    "my server",
                    BookmarkKind::Ssh,
                    "10.0.0.1",
                    None,
                    "admin",
                    Some(r"C:\keys\a.ppk")
                ),
                (
                    "router",
                    BookmarkKind::Ssh,
                    "192.0.2.1",
                    Some(2333),
                    "root",
                    Some(r"C:\keys\a.ppk")
                ),
                ("switch", BookmarkKind::Telnet, "10.1.1.1", None, "", None),
            ]
        );
        assert_eq!(scan.skipped.len(), 2, "{:?}", scan.skipped);
        assert_eq!(url_decode("a%20b%2Fc%zz%"), "a b/c%zz%");
    }

    #[test]
    fn duplicates_are_found() {
        let mut have = Bookmark::new(BookmarkKind::Ssh, "mine");
        have.host = "Web.Example".into();
        have.user = "Root".into();
        let found = |name: &str, host: &str, port: Option<u16>, user: &str| {
            let mut b = Bookmark::new(BookmarkKind::Ssh, name);
            b.host = host.into();
            b.port = port;
            b.user = user.into();
            Found {
                bookmark: b,
                note: None,
            }
        };
        let list = [
            found("a", "web.example", Some(22), "root"),
            found("b", "web.example", Some(2222), "root"),
            found("c", "web.example", None, "other"),
            found("d", "web.example", Some(2222), "root"),
        ];
        assert_eq!(duplicates(&list, &[have]), [true, false, false, true]);
    }

    /// A realistic config: 15 concrete hosts, aliases, %h, '=' syntax, quotes, an Include with a
    /// glob, ProxyJump, negation, a Match block and Host * defaults.
    /// `home` stands for the home folder: the config is `home/.ssh/config`.
    fn realistic_config(home: &Path) -> PathBuf {
        let dir = home.join(".ssh");
        std::fs::create_dir_all(dir.join("config.d")).unwrap();
        std::fs::write(
            dir.join("config.d/50-personal"),
            "Host vps\n    HostName 203.0.113.7\n    User root\n",
        )
        .unwrap();
        let text = r#"# Work and home machines
Include config.d/*

Host bastion
    HostName bastion.corp.example.com
    User jdoe
    Port 2222
    IdentityFile ~/.ssh/id_ed25519_work

Host web-1 web-2 web-3
    HostName %h.prod.example.com
    User deploy

Host db-primary
    HostName 10.20.0.10
    ProxyJump bastion

Host db-replica
    HostName=10.20.0.11
    ProxyJump=bastion

Host pi
    HostName 192.168.1.50
    User pi
    IdentityFile "~/.ssh/pi key"

Host router
    HostName 192.0.2.1
    Port 2333
    User admin

Host nas
    HostName nas.local

Host *.prod.example.com
    User not-applied-to-aliases

Host github.com
    User git
    IdentityFile ~/.ssh/github

Host gitlab gitlab.com
    HostName gitlab.com
    User git

Host *.internal !jenkins.internal
    User internal

Host jenkins.internal build.internal
    Port 8022

Match host nosuchhost
    User never

Host *
    ServerAliveInterval 30
    User everyone
"#;
        let config = dir.join("config");
        std::fs::write(&config, text).unwrap();
        config
    }

    #[test]
    fn realistic_config_imports() {
        let dir = tempfile::tempdir().unwrap();
        let scan = ssh_config(&realistic_config(dir.path())).unwrap();
        let names: Vec<_> = scan
            .found
            .iter()
            .map(|f| f.bookmark.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "vps",
                "bastion",
                "web-1",
                "web-2",
                "web-3",
                "db-primary",
                "db-replica",
                "pi",
                "router",
                "nas",
                "github.com",
                "gitlab",
                "gitlab.com",
                "jenkins.internal",
                "build.internal",
            ]
        );
        let by = |n: &str| {
            &scan
                .found
                .iter()
                .find(|f| f.bookmark.name == n)
                .unwrap()
                .bookmark
        };
        assert_eq!(by("web-2").host, "web-2.prod.example.com");
        assert_eq!(by("web-2").user, "deploy");
        assert_eq!(by("nas").user, "everyone");
        assert_eq!(by("build.internal").user, "internal");
        assert_eq!(by("jenkins.internal").user, "everyone");
        assert_eq!(by("jenkins.internal").port, Some(8022));
        assert_eq!(by("pi").key.as_deref(), Some("~/.ssh/pi key"));
        // Re-importing finds every one already there.
        let imported: Vec<Bookmark> = scan.found.iter().map(|f| f.bookmark.clone()).collect();
        assert!(duplicates(&scan.found, &imported).iter().all(|&d| d));
    }

    /// Checks the importer against OpenSSH itself: \`ssh -G\` prints how it resolves each host
    /// (without connecting). Needs ssh.exe: \`cargo test -- --ignored matches_openssh\`.
    #[test]
    #[ignore = "runs ssh -G"]
    fn matches_openssh() {
        let dir = tempfile::tempdir().unwrap();
        let config = realistic_config(dir.path());
        let scan = ssh_config(&config).unwrap();
        // ssh takes its home folder (for ~ and relative Includes) from USERPROFILE.
        let home = dir.path().display().to_string().replace('\\', "/");
        let norm = |p: &str| p.trim_matches('"').replace('\\', "/").replace(&home, "~");
        for f in &scan.found {
            let b = &f.bookmark;
            let out = std::process::Command::new("ssh")
                .env("USERPROFILE", dir.path())
                .env("HOME", dir.path())
                .arg("-G")
                .arg("-F")
                .arg(&config)
                .arg(&b.name)
                .output()
                .expect("ssh -G");
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let text = String::from_utf8_lossy(&out.stdout);
            let first = |key: &str| {
                text.lines()
                    .find_map(|l| l.strip_prefix(&format!("{key} ")))
                    .unwrap_or_default()
                    .to_owned()
            };
            assert!(
                first("hostname").eq_ignore_ascii_case(&b.host),
                "{}: {}",
                b.name,
                first("hostname")
            );
            assert_eq!(
                first("port"),
                b.port.unwrap_or(22).to_string(),
                "{}",
                b.name
            );
            assert_eq!(first("user"), b.user, "{}", b.name);
            if let Some(key) = &b.key {
                assert_eq!(norm(&first("identityfile")), *key, "{}", b.name);
            }
            println!(
                "{} ok: {}@{}:{}",
                b.name,
                b.user,
                b.host,
                b.port.unwrap_or(22)
            );
        }
    }
}
