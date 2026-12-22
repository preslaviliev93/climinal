//! Where climinal keeps its files, and the user-editable config formats.

pub mod bookmark_sync;
pub mod bookmarks;
pub mod import;
pub mod recent;
pub mod settings;
pub mod snippets;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Name of the marker file that switches climinal into portable mode.
pub const PORTABLE_MARKER: &str = "climinal.portable";

/// Resolved locations for everything climinal stores on disk.
#[derive(Debug, Clone)]
pub struct Paths {
    /// Root of all user data (settings, bookmarks, vault, …).
    pub config_dir: PathBuf,
    /// Rolling log files.
    pub logs_dir: PathBuf,
    /// True when running in portable mode (data stored beside the exe).
    pub portable: bool,
    /// True when running from a Store (MSIX) package: data in the package's own folder.
    pub packaged: bool,
}

impl Paths {
    /// Resolves the paths for the running executable and creates the directories.
    pub fn resolve() -> Result<Self> {
        let exe = std::env::current_exe().context("cannot locate the climinal executable")?;
        let exe_dir = exe.parent().context("executable has no parent directory")?;
        // %APPDATA%\climinal on Windows (ProjectDirs would add an extra "config" level).
        let normal_dir = directories::BaseDirs::new().map(|d| d.config_dir().join("climinal"));
        let paths = Self::from_parts(exe_dir, normal_dir, package_data_dir())?;
        paths.ensure_dirs()?;
        Ok(paths)
    }

    /// Pure path logic, separated for tests. A Store package keeps its data in the package's
    /// folder; otherwise portable if the marker sits next to the exe, else AppData.
    pub fn from_parts(
        exe_dir: &Path,
        normal_config_dir: Option<PathBuf>,
        package_dir: Option<PathBuf>,
    ) -> Result<Self> {
        let packaged = package_dir.is_some();
        let portable = !packaged && exe_dir.join(PORTABLE_MARKER).is_file();
        let config_dir = if let Some(dir) = package_dir {
            dir
        } else if portable {
            exe_dir.join("data")
        } else {
            normal_config_dir.context("cannot determine the user's AppData directory")?
        };
        Ok(Self {
            logs_dir: config_dir.join("logs"),
            config_dir,
            portable,
            packaged,
        })
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        for dir in [&self.config_dir, &self.logs_dir] {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create directory {}", dir.display()))?;
        }
        Ok(())
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.toml")
    }

    pub fn bookmarks_file(&self) -> PathBuf {
        self.config_dir.join("bookmarks.toml")
    }

    /// The tabs and panes of the last run (T7.1).
    pub fn workspace_file(&self) -> PathBuf {
        self.config_dir.join("workspace.toml")
    }

    /// The recent connections, for the start page.
    pub fn recent_file(&self) -> PathBuf {
        self.config_dir.join("recent.toml")
    }

    /// Command snippets (T11.3).
    pub fn snippets_file(&self) -> PathBuf {
        self.config_dir.join("snippets.toml")
    }

    /// What the last update check found (T11.6).
    pub fn update_file(&self) -> PathBuf {
        self.config_dir.join("update.toml")
    }

    /// SSH host keys the user trusted (OpenSSH format), unless `known_hosts_file` is set.
    pub fn known_hosts_file(&self) -> PathBuf {
        self.config_dir.join("known_hosts")
    }

    /// The encrypted secrets vault (created when the first secret is saved).
    #[allow(dead_code)] // the vault dialogs use it (T3.8)
    pub fn vault_file(&self) -> PathBuf {
        self.config_dir.join("vault.bin")
    }

    /// busybox applets for other shells' PATH (`busybox_in_path`). Created on demand.
    pub fn applets_dir(&self) -> PathBuf {
        self.config_dir.join("applets")
    }

    /// Custom bookmark icons (64 px PNG copies). Created on the first import.
    pub fn icons_dir(&self) -> PathBuf {
        self.config_dir.join("icons")
    }

    /// User terminal colour schemes (`*.toml`). Not created automatically.
    pub fn schemes_dir(&self) -> PathBuf {
        self.config_dir.join("schemes")
    }

    /// User themes (`*.toml`). Not created automatically.
    pub fn themes_dir(&self) -> PathBuf {
        self.config_dir.join("themes")
    }
}

/// Writes `contents` to `path` atomically: temp file in the same directory, then rename.
/// A crash mid-write never leaves a half-written config behind.
pub fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().context("path has no parent directory")?;
    let mut tmp = tempfile_in(dir)?;
    tmp.1
        .write_all(contents)
        .and_then(|_| tmp.1.sync_all())
        .with_context(|| format!("cannot write {}", tmp.0.display()))?;
    drop(tmp.1);
    std::fs::rename(&tmp.0, path).with_context(|| format!("cannot replace {}", path.display()))?;
    Ok(())
}

fn tempfile_in(dir: &Path) -> Result<(PathBuf, std::fs::File)> {
    let name = format!(".tmp-{}-{}", std::process::id(), nanos());
    let p = dir.join(name);
    let f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)
        .with_context(|| format!("cannot create {}", p.display()))?;
    Ok((p, f))
}

/// Where a Store (MSIX) copy keeps its data: `%LOCALAPPDATA%\Packages\<family>\LocalState`, the
/// package's own folder, which Windows removes with the app. None outside a package.
///
/// Inside a package Windows redirects new files under `%APPDATA%` to a hidden per-package copy
/// while edits to files that already exist go to the real ones, so a Store copy beside a setup
/// copy would half-share `%APPDATA%\climinal`. Its own folder avoids that.
fn package_data_dir() -> Option<PathBuf> {
    let family = package_family_name()?;
    let local = directories::BaseDirs::new()?.data_local_dir().to_path_buf();
    Some(local.join("Packages").join(family).join("LocalState"))
}

/// The package family name of the running process, or None when it isn't packaged.
#[allow(unsafe_code)]
fn package_family_name() -> Option<String> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
    use windows_sys::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;
    let mut len: u32 = 0;
    // SAFETY: a null buffer of length 0 only asks for the length; an unpackaged process gets
    // APPMODEL_ERROR_NO_PACKAGE instead.
    let rc = unsafe { GetCurrentPackageFamilyName(&mut len, std::ptr::null_mut()) };
    if rc != ERROR_INSUFFICIENT_BUFFER || len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` holds `len` UTF-16 units, as the call asked for.
    let rc = unsafe { GetCurrentPackageFamilyName(&mut len, buf.as_mut_ptr()) };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..end]))
}

fn nanos() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_mode_uses_appdata() {
        let exe = tempfile::tempdir().unwrap();
        let appdata = exe.path().join("appdata");
        let p = Paths::from_parts(exe.path(), Some(appdata.clone()), None).unwrap();
        assert!(!p.portable && !p.packaged);
        assert_eq!(p.config_dir, appdata);
        assert_eq!(p.logs_dir, appdata.join("logs"));
    }

    #[test]
    fn marker_switches_to_portable_mode() {
        let exe = tempfile::tempdir().unwrap();
        std::fs::write(exe.path().join(PORTABLE_MARKER), "").unwrap();
        let p = Paths::from_parts(exe.path(), Some("C:/ignored".into()), None).unwrap();
        assert!(p.portable);
        assert_eq!(p.config_dir, exe.path().join("data"));
    }

    #[test]
    fn a_store_package_keeps_data_in_its_own_folder() {
        let exe = tempfile::tempdir().unwrap();
        // Even a stray portable marker can't send it beside the (read-only) package files.
        std::fs::write(exe.path().join(PORTABLE_MARKER), "").unwrap();
        let state = exe.path().join("LocalState");
        let p =
            Paths::from_parts(exe.path(), Some("C:/ignored".into()), Some(state.clone())).unwrap();
        assert!(p.packaged && !p.portable);
        assert_eq!(p.config_dir, state);
        assert_eq!(p.logs_dir, state.join("logs"));
        // The test runner itself isn't packaged.
        assert_eq!(package_family_name(), None);
    }

    #[test]
    fn atomic_write_replaces_content() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("x.toml");
        write_atomic(&f, b"one").unwrap();
        write_atomic(&f, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "two");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "no temp files left"
        );
    }
}
