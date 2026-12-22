//! Update check (T11.6). Opt-in and off until the user says yes: once a day, ask GitHub where
//! its "latest release" link points and show a notice when that version is newer than this
//! build. Nothing but the request leaves the computer, and the outcome is kept in `update.toml`
//! so a second start the same day costs no request. The Store copy never checks: the Store
//! updates it.
//!
//! The request is made with WinHTTP (the system's TLS and proxy settings, nothing to ship) and
//! follows no redirect: the `Location` header of the 302 answer names the newest tag.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Where the releases are.
pub const RELEASES_URL: &str = "https://github.com/preslaviliev93/climinal/releases";
const HOST: &str = "github.com";
const LATEST_PATH: &str = "/preslaviliev93/climinal/releases/latest";
/// How long a check is good for.
pub const EVERY_SECS: u64 = 24 * 60 * 60;
/// How long the request may take, all in (DNS, connect, send, receive).
const TIMEOUT_MS: i32 = 10_000;

/// What the last check found, kept in `update.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cache {
    /// When the last check finished (Unix seconds), whether or not it succeeded.
    pub checked: u64,
    /// The newest version seen, e.g. `1.2.0`; empty when nothing was found yet.
    pub latest: String,
    /// The release page of `latest`.
    pub url: String,
    /// A version the user chose not to hear about again.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dismissed: String,
}

impl Cache {
    /// Reads the file; missing or unreadable means "never checked".
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                tracing::debug!("update.toml unreadable, starting over: {e}");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string(self).map_err(std::io::Error::other)?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)
    }

    /// The release to tell the user about: newer than `current` and not dismissed.
    pub fn notice(&self, current: &str) -> Option<Release> {
        if self.latest.is_empty() || self.latest == self.dismissed || !newer(&self.latest, current)
        {
            return None;
        }
        Some(Release {
            version: self.latest.clone(),
            url: if self.url.is_empty() {
                RELEASES_URL.to_owned()
            } else {
                self.url.clone()
            },
        })
    }
}

/// A published version and where to read about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Without the `v`: `1.2.0`.
    pub version: String,
    pub url: String,
}

/// What the check should do right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// The option is off (or was never answered), or this is the Store copy: no request, ever.
    Off,
    /// Checked recently enough: use what `Cache` holds.
    Cached,
    /// Time for a request.
    Fetch,
}

/// `enabled` is the setting (`None` = not asked yet); `packaged` = the Store copy.
pub fn plan(enabled: Option<bool>, packaged: bool, cache: &Cache, now: u64) -> Plan {
    if enabled != Some(true) || packaged {
        Plan::Off
    } else if now.saturating_sub(cache.checked) < EVERY_SECS {
        Plan::Cached
    } else {
        Plan::Fetch
    }
}

/// `…/releases/tag/v1.2.0` → the release. Anything else (another redirect target, a page without
/// a tag) is `None`.
pub fn parse_location(location: &str) -> Option<Release> {
    let location = location.trim();
    let (_, tag) = location.rsplit_once("/releases/tag/")?;
    let tag = tag.split(['?', '#']).next()?.trim_end_matches('/');
    let version = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
    parse_version(version)?;
    Some(Release {
        version: version.to_owned(),
        url: location.to_owned(),
    })
}

/// `1.2.0`, `v1.2`, `1.2.0-rc1` → (major, minor, patch, is a pre-release).
pub fn parse_version(text: &str) -> Option<(u64, u64, u64, bool)> {
    let text = text.trim().strip_prefix(['v', 'V']).unwrap_or(text.trim());
    // Build metadata (`+…`) does not count; a `-…` before it marks a pre-release.
    let core = text.split('+').next().unwrap_or(text);
    let (numbers, pre) = match core.split_once('-') {
        Some((n, p)) => (n, !p.is_empty()),
        None => (core, false),
    };
    let mut parts = numbers.split('.');
    let mut next = |required: bool| -> Option<u64> {
        match parts.next() {
            Some(p) => p.parse().ok(),
            None if required => None,
            None => Some(0),
        }
    };
    let major = next(true)?;
    let minor = next(false)?;
    let patch = next(false)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, pre))
}

/// Is `found` a newer version than `current`? A release counts as newer than a pre-release of
/// the same number. Unparsable versions are never newer.
pub fn newer(found: &str, current: &str) -> bool {
    match (parse_version(found), parse_version(current)) {
        (Some(f), Some(c)) => {
            let (fv, fpre) = ((f.0, f.1, f.2), f.3);
            let (cv, cpre) = ((c.0, c.1, c.2), c.3);
            fv > cv || (fv == cv && cpre && !fpre)
        }
        _ => false,
    }
}

/// Asks GitHub for the newest release. Blocks for up to a few times `TIMEOUT_MS`: call it from
/// a thread of its own. `Ok(None)`: the answer had no tag in it (nothing published yet).
pub fn fetch_latest() -> Result<Option<Release>, String> {
    let (status, location) = winhttp::head_redirect(HOST, LATEST_PATH)?;
    match status {
        301..=308 => Ok(location.as_deref().and_then(parse_location)),
        200 => Ok(None),
        other => Err(format!("GitHub answered HTTP {other}")),
    }
}

#[cfg(windows)]
mod winhttp {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::Networking::WinHttp::{
        INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    };

    /// A WinHTTP handle, closed when dropped.
    struct Handle(*mut c_void);

    impl Handle {
        fn new(raw: *mut c_void, what: &str) -> Result<Self, String> {
            if raw.is_null() {
                Err(failed(what))
            } else {
                Ok(Self(raw))
            }
        }
    }

    impl Drop for Handle {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            // SAFETY: the handle came from WinHTTP and is closed once, here.
            unsafe {
                WinHttpCloseHandle(self.0);
            }
        }
    }

    fn failed(what: &str) -> String {
        format!("{what} failed: {}", std::io::Error::last_os_error())
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// A GET over HTTPS that follows no redirect; returns the status and the `Location` header.
    #[allow(unsafe_code)]
    pub fn head_redirect(host: &str, path: &str) -> Result<(u32, Option<String>), String> {
        let agent = wide(&format!("climinal/{}", crate::version::VERSION));
        let host_w = wide(host);
        let path_w = wide(path);
        let verb = wide("GET");
        // SAFETY: every pointer handed to WinHTTP outlives the call (the wide strings live to
        // the end of this function, the handles are closed in order by `Handle`), buffers are
        // as long as the lengths given, and every handle is checked before use.
        unsafe {
            let session = Handle::new(
                WinHttpOpen(
                    agent.as_ptr(),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    null(),
                    null(),
                    0,
                ),
                "WinHttpOpen",
            )?;
            WinHttpSetTimeouts(
                session.0,
                super::TIMEOUT_MS,
                super::TIMEOUT_MS,
                super::TIMEOUT_MS,
                super::TIMEOUT_MS,
            );
            let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
            if WinHttpSetOption(
                session.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&raw const policy).cast(),
                std::mem::size_of::<u32>() as u32,
            ) == 0
            {
                return Err(failed("WinHttpSetOption(redirects)"));
            }
            let connect = Handle::new(
                WinHttpConnect(session.0, host_w.as_ptr(), INTERNET_DEFAULT_HTTPS_PORT, 0),
                "WinHttpConnect",
            )?;
            let request = Handle::new(
                WinHttpOpenRequest(
                    connect.0,
                    verb.as_ptr(),
                    path_w.as_ptr(),
                    null(),
                    null(),
                    null(),
                    WINHTTP_FLAG_SECURE,
                ),
                "WinHttpOpenRequest",
            )?;
            if WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) == 0 {
                return Err(failed("WinHttpSendRequest"));
            }
            if WinHttpReceiveResponse(request.0, null_mut()) == 0 {
                return Err(failed("WinHttpReceiveResponse"));
            }
            let mut status: u32 = 0;
            let mut len = std::mem::size_of::<u32>() as u32;
            if WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut status).cast(),
                &raw mut len,
                null_mut(),
            ) == 0
            {
                return Err(failed("WinHttpQueryHeaders(status)"));
            }
            // The Location header: ask for its length first.
            let mut len: u32 = 0;
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_LOCATION,
                null(),
                null_mut(),
                &raw mut len,
                null_mut(),
            );
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err != ERROR_INSUFFICIENT_BUFFER as i32 || len == 0 {
                return Ok((status, None));
            }
            let mut buf = vec![0u16; (len as usize).div_ceil(2)];
            if WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_LOCATION,
                null(),
                buf.as_mut_ptr().cast(),
                &raw mut len,
                null_mut(),
            ) == 0
            {
                return Err(failed("WinHttpQueryHeaders(location)"));
            }
            let units = (len as usize) / 2;
            let location = String::from_utf16_lossy(&buf[..units.min(buf.len())]);
            Ok((status, Some(location)))
        }
    }
}

#[cfg(not(windows))]
mod winhttp {
    pub fn head_redirect(_host: &str, _path: &str) -> Result<(u32, Option<String>), String> {
        Err("update check needs Windows".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_like_semver() {
        assert!(newer("1.2.0", "1.1.0"));
        assert!(newer("v2.0.0", "1.9.9"));
        assert!(newer("1.1.1", "1.1.0"));
        assert!(newer("1.1.0", "1.1.0-rc1"));
        assert!(!newer("1.1.0", "1.1.0"));
        assert!(!newer("1.0.9", "1.1.0"));
        assert!(!newer("1.1.0-rc1", "1.1.0"));
        assert!(!newer("1.1", "1.1.0"));
        assert!(!newer("latest", "1.1.0"));
        assert!(!newer("1.2.0", "garbage"));
        assert_eq!(parse_version("v1.2"), Some((1, 2, 0, false)));
        assert_eq!(parse_version("1.2.0-beta.1"), Some((1, 2, 0, true)));
        assert_eq!(parse_version("1.2.0+build5"), Some((1, 2, 0, false)));
        assert_eq!(parse_version("1.2.0.1"), None);
    }

    #[test]
    fn the_redirect_names_the_release() {
        let r = parse_location("https://github.com/preslaviliev93/climinal/releases/tag/v1.2.0")
            .unwrap();
        assert_eq!(r.version, "1.2.0");
        assert!(r.url.ends_with("/releases/tag/v1.2.0"));
        assert_eq!(
            parse_location("https://github.com/x/y/releases/tag/1.3.1?x=1")
                .unwrap()
                .version,
            "1.3.1"
        );
        // No release published yet: GitHub sends the releases page instead.
        assert_eq!(parse_location("https://github.com/x/y/releases"), None);
        assert_eq!(
            parse_location("https://github.com/x/y/releases/tag/nightly"),
            None
        );
    }

    #[test]
    fn a_newer_release_is_noticed_the_same_or_older_is_not() {
        let mut cache = Cache {
            checked: 1,
            latest: "1.2.0".into(),
            url: "https://example.com/r/v1.2.0".into(),
            dismissed: String::new(),
        };
        let notice = cache.notice("1.1.0").unwrap();
        assert_eq!(notice.version, "1.2.0");
        assert_eq!(notice.url, "https://example.com/r/v1.2.0");
        assert_eq!(cache.notice("1.2.0"), None);
        assert_eq!(cache.notice("1.3.0"), None);
        cache.dismissed = "1.2.0".into();
        assert_eq!(cache.notice("1.1.0"), None);
        cache.latest.clear();
        assert_eq!(cache.notice("0.1.0"), None);
    }

    #[test]
    fn the_plan_makes_no_request_when_off_or_packaged_or_recent() {
        let fresh = Cache::default();
        let now = 1_800_000_000;
        assert_eq!(plan(None, false, &fresh, now), Plan::Off);
        assert_eq!(plan(Some(false), false, &fresh, now), Plan::Off);
        assert_eq!(plan(Some(true), true, &fresh, now), Plan::Off);
        assert_eq!(plan(Some(true), false, &fresh, now), Plan::Fetch);
        let recent = Cache {
            checked: now - EVERY_SECS + 60,
            ..Cache::default()
        };
        assert_eq!(plan(Some(true), false, &recent, now), Plan::Cached);
        let stale = Cache {
            checked: now - EVERY_SECS,
            ..Cache::default()
        };
        assert_eq!(plan(Some(true), false, &stale, now), Plan::Fetch);
    }

    #[test]
    fn the_cache_round_trips_and_survives_a_bad_file() {
        let dir = std::env::temp_dir().join(format!("climinal-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("update.toml");
        assert_eq!(Cache::load(&path), Cache::default());
        let cache = Cache {
            checked: 1_700_000_000,
            latest: "1.2.0".into(),
            url: "https://example.com/v1.2.0".into(),
            dismissed: String::new(),
        };
        cache.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("dismissed"), "{text}");
        assert_eq!(Cache::load(&path), cache);
        std::fs::write(&path, "checked = \"yesterday\"").unwrap();
        assert_eq!(Cache::load(&path), Cache::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Needs the network: `cargo test --release -- --ignored fetch_latest`.
    #[test]
    #[ignore]
    fn fetch_latest_reaches_github() {
        let release = fetch_latest().expect("request").expect("a release");
        assert!(parse_version(&release.version).is_some(), "{release:?}");
        assert!(release.url.contains("/releases/tag/"), "{release:?}");
        eprintln!("latest: {release:?}");
    }
}
