//! Version information baked in at build time (see build.rs and Cargo.toml).

/// SemVer version from Cargo.toml, the single source of truth.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Short git commit hash, with `-dirty` if the working tree had changes.
pub const COMMIT: &str = env!("CLIMINAL_COMMIT");
/// UTC build date, `YYYY-MM-DD`.
pub const BUILD_DATE: &str = env!("CLIMINAL_BUILD_DATE");

/// `climinal 0.1.0 (1a2b3c4d, 2026-12-10)`
pub fn long() -> String {
    format!("climinal {VERSION} ({COMMIT}, {BUILD_DATE})")
}

/// Prints to the terminal that started us. Release builds are GUI-subsystem apps with no console
/// of their own, so attach to the parent's console first (a no-op when there is none).
pub fn print_to_parent_console(text: &str) {
    #[cfg(windows)]
    #[allow(unsafe_code)]
    // SAFETY: AttachConsole has no memory-safety preconditions; failure just means no console.
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(
            windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS,
        );
    }
    println!("{text}");
}

pub const HELP: &str = "\
Usage: climinal [OPTIONS] [ssh://USER@HOST[:PORT] [-i <KEY>] | telnet://HOST[:PORT] | -b <BOOKMARK>] [-e <PROGRAM> [ARGS...]]

Options:
  -V, --version   Print version information and exit
  -h, --help      Print this help and exit
      --gallery   Open the theme gallery (developer tool)
      --settings  Open the settings window (optionally at a page: appearance, terminal, …)
  -i, --identity  Private key file to try first for the ssh:// session
  -b, --bookmark  Open the saved bookmark with this name (or id)
  -d, --dir       Start the shell in this folder (Explorer's Open climinal here)
  -e, --exec      Run PROGRAM with ARGS instead of the default shell
      --upload    Upload this file or folder into the SSH session's folder (repeatable)

An ssh:// or telnet:// address or a bookmark opens that session in the first tab.";

#[cfg(test)]
mod tests {
    #[test]
    fn version_is_semver() {
        let core = super::VERSION.split(['-', '+']).next().unwrap();
        let parts: Vec<_> = core.split('.').collect();
        assert_eq!(parts.len(), 3, "{}", super::VERSION);
        assert!(parts.iter().all(|p| p.parse::<u64>().is_ok()));
    }

    #[test]
    fn build_metadata_present() {
        assert!(!super::COMMIT.is_empty());
        assert_eq!(super::BUILD_DATE.len(), 10);
        assert!(super::long().starts_with("climinal "));
    }
}
