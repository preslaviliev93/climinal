//! Build script: embeds version metadata (git commit, build date) as env vars for the binary, and
//! on Windows the app icon + VERSIONINFO resource (what Explorer shows under Properties → Details).

use std::process::Command;

fn main() {
    let commit = git(&["rev-parse", "--short=8", "HEAD"]).unwrap_or_else(|| "unknown".into());
    let dirty =
        git(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| !s.is_empty());
    let commit = if dirty {
        format!("{commit}-dirty")
    } else {
        commit
    };
    println!("cargo:rustc-env=CLIMINAL_COMMIT={commit}");
    println!("cargo:rustc-env=CLIMINAL_BUILD_DATE={}", today_utc());

    // Re-run when the checked-out commit or the index changes.
    for path in [".git/HEAD", ".git/index", ".git/refs/heads"] {
        if std::path::Path::new(path).exists() {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_windows_resources();
    }
    copy_tools();
}

/// Copies the downloaded tools (`scripts\\fetch-tools.ps1`) and the Linux shell's startup file
/// next to the built exe, where the app looks for them (`target\\<profile>\\tools\\`), as the
/// installer and portable zip will. Windows Terminal's ConPTY (`conpty.dll`, `OpenConsole.exe`) goes
/// beside the exe itself: portable-pty loads `conpty.dll` from there when it exists.
fn copy_tools() {
    use std::path::Path;
    println!("cargo:rerun-if-changed=tools");
    let tools = Path::new("tools");
    if !tools.join("busybox.exe").is_file() {
        println!(
            "cargo:warning=tools\\busybox.exe is missing; run scripts\\fetch-tools.ps1 for the Linux shell"
        );
        return;
    }
    // OUT_DIR is target\\<profile>\\build\\<pkg>-<hash>\\out (or build\\<pkg>\\<hash>\\out with
    // newer cargo): the exe lives in the parent of `build`.
    let Some(profile_dir) = std::env::var_os("OUT_DIR")
        .map(std::path::PathBuf::from)
        .and_then(|out| {
            out.ancestors()
                .find(|p| p.file_name().is_some_and(|n| n == "build"))
                .and_then(Path::parent)
                .map(Path::to_path_buf)
        })
    else {
        println!("cargo:warning=could not find the target folder to copy tools into");
        return;
    };
    let tools_dir = profile_dir.join("tools");
    let files = [
        ("busybox.exe", &tools_dir),
        ("climinal-profile.sh", &tools_dir),
        ("conpty.dll", &profile_dir),
        ("OpenConsole.exe", &profile_dir),
    ];
    for (name, dest_dir) in files {
        let (src, dest) = (tools.join(name), dest_dir.join(name));
        if !src.is_file() {
            println!("cargo:warning=tools\\{name} is missing; run scripts\\fetch-tools.ps1");
            continue;
        }
        let unchanged = match (std::fs::metadata(&src), std::fs::metadata(&dest)) {
            (Ok(a), Ok(b)) => a.len() == b.len() && b.modified().ok() >= a.modified().ok(),
            _ => false,
        };
        if unchanged {
            continue;
        }
        let copied = std::fs::create_dir_all(dest_dir).and_then(|_| std::fs::copy(&src, &dest));
        if let Err(e) = copied {
            println!(
                "cargo:warning=could not copy {name} to {}: {e}",
                dest.display()
            );
        }
    }
}

/// Icon (resource ID 1, also used at runtime for crisp taskbar icons) and version info.
/// FileVersion/ProductVersion come from Cargo.toml automatically.
fn embed_windows_resources() {
    println!("cargo:rerun-if-changed=assets/icon/climinal.ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon/climinal.ico")
        .set("ProductName", "climinal")
        .set("FileDescription", "climinal terminal")
        .set("InternalName", "climinal")
        .set("OriginalFilename", "climinal.exe")
        .set(
            "LegalCopyright",
            "Copyright (c) 2026 climinal contributors. MIT license.",
        );
    if let Err(e) = res.compile() {
        // Don't break the build over metadata; the app still works without it.
        println!("cargo:warning=could not embed Windows resources: {e}");
    }
}

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// `YYYY-MM-DD` in UTC without pulling in a date crate (Howard Hinnant's civil-from-days).
fn today_utc() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}
