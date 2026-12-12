//! Finds the local shells installed on this machine: PowerShell 7, Windows PowerShell, cmd,
//! Git Bash, the bundled busybox and every WSL distro. Missing ones are left out.
//!
//! [`detect`] runs `wsl.exe -l -q`, which can take a moment (and longer when WSL is broken), so
//! call it off the UI thread. [`for_setting`] only checks files, for the default shell at
//! start-up.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::local::{ShellCommand, find_on_path};

/// How long `wsl.exe -l -q` may take before WSL is treated as unavailable.
const WSL_LIST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellKind {
    Pwsh,
    WindowsPowerShell,
    Cmd,
    GitBash,
    Busybox,
    Wsl,
    /// A program given by path (`default_shell = 'C:\…'`, `climinal -e …`).
    Custom,
}

/// A shell the user can open.
#[derive(Debug, Clone, PartialEq)]
pub struct ShellProfile {
    /// The `default_shell` setting value that selects it: `pwsh`, `powershell`, `cmd`,
    /// `gitbash`, `busybox`, `wsl:<distro>`, or a path.
    pub id: String,
    /// Shown in the "+" menu.
    pub name: String,
    /// The tab title until the program sets its own.
    pub title: String,
    pub kind: ShellKind,
    pub cmd: ShellCommand,
}

/// The busybox shell's startup file in `tools`: sets the prompt (green user@host, blue folder)
/// unless `~/.profile` already set one.
const PROFILE_SCRIPT: &str = "climinal-profile.sh";

/// User settings that shape how shells start.
#[derive(Debug, Clone, Default)]
pub struct ShellPrefs {
    /// `start_directory`; `None` = the user's home.
    pub start_dir: Option<PathBuf>,
    /// Put first on `PATH` in PowerShell and cmd: the busybox applets folder when
    /// `busybox_in_path` is on (see [`install_applets`]).
    pub extra_path: Option<PathBuf>,
}

impl ShellPrefs {
    pub fn new(start_directory: &str, extra_path: Option<PathBuf>) -> Self {
        let s = start_directory.trim();
        Self {
            start_dir: (!s.is_empty()).then(|| PathBuf::from(s)),
            extra_path,
        }
    }

    fn windows_start(&self) -> Option<PathBuf> {
        self.start_dir.clone().or_else(home_dir)
    }
}

/// `dir` followed by the current `PATH`.
fn path_with_first(dir: &Path) -> String {
    path_with_first_all(&[dir])
}

/// `dirs` in order, followed by the current `PATH`.
fn path_with_first_all(dirs: &[&Path]) -> String {
    let mut parts: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    if let Ok(path) = std::env::var("PATH")
        && !path.is_empty()
    {
        parts.push(path);
    }
    parts.join(";")
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

/// Every installed shell, in menu order. Slow (runs `wsl.exe`): not on the UI thread.
pub fn detect(start: &ShellPrefs) -> Vec<ShellProfile> {
    let mut found: Vec<ShellProfile> = [
        pwsh(start),
        windows_powershell(start),
        cmd(start),
        git_bash(start),
        busybox(start),
    ]
    .into_iter()
    .flatten()
    .collect();
    found.extend(wsl_distros().into_iter().map(|d| wsl_profile(&d, start)));
    found
}

/// The shell for the `default_shell` setting, checking only files (fast, UI-thread safe).
/// Falls back to Windows PowerShell, then cmd, when the wanted shell isn't there.
pub fn for_setting(setting: &str, start: &ShellPrefs) -> ShellProfile {
    let s = setting.trim();
    let lower = s.to_ascii_lowercase();
    let wanted = match lower.as_str() {
        "pwsh" => pwsh(start),
        "powershell" => windows_powershell(start),
        "cmd" => cmd(start),
        "gitbash" => git_bash(start),
        "busybox" => busybox(start),
        _ if lower.starts_with("wsl:") && s.len() > 4 => {
            wsl_exe().map(|_| wsl_profile(&s[4..], start))
        }
        _ if Path::new(s).is_file() => Some(custom(ShellCommand::new(s), start)),
        _ => None,
    };
    wanted
        .or_else(|| windows_powershell(start))
        .or_else(|| cmd(start))
        .unwrap_or_else(|| custom(ShellCommand::new("cmd.exe"), start))
}

/// What kind of shell a `default_shell`-style setting names, without looking at the disk (for
/// icons). None when it is empty.
pub fn kind_of_setting(setting: &str) -> Option<ShellKind> {
    let lower = setting.trim().to_ascii_lowercase();
    let file = lower.rsplit(['\\', '/']).next().unwrap_or(&lower);
    Some(match lower.as_str() {
        "" => return None,
        "pwsh" => ShellKind::Pwsh,
        "powershell" => ShellKind::WindowsPowerShell,
        "cmd" => ShellKind::Cmd,
        "gitbash" => ShellKind::GitBash,
        "busybox" => ShellKind::Busybox,
        _ if lower.starts_with("wsl:") => ShellKind::Wsl,
        _ => match file {
            "pwsh.exe" => ShellKind::Pwsh,
            "powershell.exe" => ShellKind::WindowsPowerShell,
            "cmd.exe" => ShellKind::Cmd,
            "bash.exe" | "git-bash.exe" => ShellKind::GitBash,
            "wsl.exe" => ShellKind::Wsl,
            "busybox.exe" => ShellKind::Busybox,
            _ => ShellKind::Custom,
        },
    })
}

/// A program run by path (`climinal -e`, custom `default_shell`), started in `start`.
pub fn custom(mut cmd: ShellCommand, start: &ShellPrefs) -> ShellProfile {
    let title = cmd
        .program
        .file_stem()
        .map_or_else(|| "shell".to_owned(), |s| s.to_string_lossy().into_owned());
    if cmd.cwd.is_none() {
        cmd.cwd = start.windows_start();
    }
    ShellProfile {
        id: cmd.program.display().to_string(),
        name: title.clone(),
        title,
        kind: ShellKind::Custom,
        cmd,
    }
}

fn profile(
    id: &str,
    name: &str,
    title: &str,
    kind: ShellKind,
    cmd: ShellCommand,
    start: &ShellPrefs,
) -> ShellProfile {
    let mut cmd = cmd;
    cmd.cwd = start.windows_start();
    if let (ShellKind::Pwsh | ShellKind::WindowsPowerShell | ShellKind::Cmd, Some(extra)) =
        (kind, &start.extra_path)
    {
        cmd.env.insert("PATH".into(), path_with_first(extra));
    }
    ShellProfile {
        id: id.to_owned(),
        name: name.to_owned(),
        title: title.to_owned(),
        kind,
        cmd,
    }
}

fn first_file(candidates: impl IntoIterator<Item = Option<PathBuf>>) -> Option<PathBuf> {
    candidates.into_iter().flatten().find(|p| p.is_file())
}

fn env_path(var: &str, rest: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(|v| PathBuf::from(v).join(rest))
}

fn system32(exe: &str) -> Option<PathBuf> {
    env_path("SystemRoot", &format!(r"System32\{exe}"))
}

fn pwsh(start: &ShellPrefs) -> Option<ShellProfile> {
    let exe = first_file([
        find_on_path("pwsh.exe"),
        env_path("ProgramFiles", r"PowerShell\7\pwsh.exe"),
        env_path("ProgramFiles", r"PowerShell\7-preview\pwsh.exe"),
        env_path("LOCALAPPDATA", r"Microsoft\WindowsApps\pwsh.exe"),
    ])?;
    Some(profile(
        "pwsh",
        "PowerShell 7",
        "pwsh",
        ShellKind::Pwsh,
        ShellCommand::new(exe),
        start,
    ))
}

fn windows_powershell(start: &ShellPrefs) -> Option<ShellProfile> {
    let exe = first_file([
        system32(r"WindowsPowerShell\v1.0\powershell.exe"),
        find_on_path("powershell.exe"),
    ])?;
    Some(profile(
        "powershell",
        "Windows PowerShell",
        "PowerShell",
        ShellKind::WindowsPowerShell,
        ShellCommand::new(exe),
        start,
    ))
}

fn cmd(start: &ShellPrefs) -> Option<ShellProfile> {
    let exe = first_file([
        std::env::var_os("ComSpec").map(PathBuf::from),
        system32("cmd.exe"),
    ])?;
    Some(profile(
        "cmd",
        "Command Prompt",
        "cmd",
        ShellKind::Cmd,
        ShellCommand::new(exe),
        start,
    ))
}

fn git_bash(start: &ShellPrefs) -> Option<ShellProfile> {
    // git.exe lives in <Git>\cmd\git.exe; bash in <Git>\bin\bash.exe (the launcher that sets up
    // the MSYS environment, unlike <Git>\usr\bin\bash.exe).
    let from_git = find_on_path("git.exe")
        .and_then(|git| git.parent()?.parent().map(|d| d.join(r"bin\bash.exe")));
    let exe = first_file([
        from_git,
        env_path("ProgramFiles", r"Git\bin\bash.exe"),
        env_path("ProgramFiles(x86)", r"Git\bin\bash.exe"),
        env_path("LOCALAPPDATA", r"Programs\Git\bin\bash.exe"),
    ])?;
    Some(profile(
        "gitbash",
        "Git Bash",
        "Git Bash",
        ShellKind::GitBash,
        ShellCommand::new(exe).arg("--login").arg("-i"),
        start,
    ))
}

/// The bundled busybox-w32: `tools\busybox.exe` next to the app (`scripts\fetch-tools.ps1`,
/// copied there by the build and by the installer).
pub fn busybox_exe() -> Option<PathBuf> {
    bundled_tool("busybox.exe")
}

/// A file from the app's `tools` folder.
fn bundled_tool(name: &str) -> Option<PathBuf> {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|e| Some(e.parent()?.join("tools").join(name)));
    // Test binaries live in target\<profile>\deps, away from the copied tools.
    #[cfg(test)]
    let dev = Some(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tools")
            .join(name),
    );
    #[cfg(not(test))]
    let dev = None;
    first_file([beside, dev])
}

/// `busybox sh -l` with its folder first on PATH (so programs it starts find the applets too),
/// HOME = the user's profile folder and a coloured prompt.
fn busybox(start: &ShellPrefs) -> Option<ShellProfile> {
    let exe = busybox_exe()?;
    let mut cmd = ShellCommand::new(&exe).arg("sh").arg("-l");
    if let Some(dir) = exe.parent() {
        // Then the app's own folder, for the commands climinal ships itself (`telnet`).
        let first: Vec<&Path> = std::iter::once(dir).chain(dir.parent()).collect();
        cmd.env.insert("PATH".into(), path_with_first_all(&first));
    }
    if let Some(home) = home_dir() {
        cmd.env
            .insert("HOME".into(), home.display().to_string().replace('\\', "/"));
    }
    // busybox-w32 turns `\` into `/` in imported variables, which would break a PS1 passed in,
    // so the prompt comes from a startup file (interactive shells run `$ENV`).
    if let Some(rc) = bundled_tool(PROFILE_SCRIPT) {
        cmd.env.insert("ENV".into(), rc.display().to_string());
    }
    Some(profile(
        "busybox",
        "Linux shell (busybox)",
        "Linux shell",
        ShellKind::Busybox,
        cmd,
        start,
    ))
}

/// Puts busybox's applets in `dir` as `ls.exe`, `grep.exe`, … (hard links to a copy of
/// busybox.exe in the same folder, so they work whatever drive the app is on), for the
/// `busybox_in_path` setting. Does nothing if they're already there for this busybox.
pub fn install_applets(dir: &Path) -> anyhow::Result<()> {
    use anyhow::Context;
    let src = busybox_exe().context("busybox.exe isn't installed")?;
    let local = dir.join("busybox.exe");
    let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).ok();
    if size(&local).is_some() && size(&local) == size(&src) && dir.join("ls.exe").is_file() {
        return Ok(());
    }
    std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    // Our own folder: clear the old links before installing the new busybox.
    for entry in std::fs::read_dir(dir)?.flatten() {
        let p = entry.path();
        if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) {
            std::fs::remove_file(&p).with_context(|| format!("cannot remove {}", p.display()))?;
        }
    }
    std::fs::copy(&src, &local).context("cannot copy busybox.exe")?;
    let dir_arg = dir.display().to_string();
    run_hidden(&local, &["--install", &dir_arg], Duration::from_secs(30))
        .context("busybox --install failed")?;
    anyhow::ensure!(
        dir.join("ls.exe").is_file(),
        "busybox --install created no applets"
    );
    Ok(())
}

fn wsl_exe() -> Option<PathBuf> {
    first_file([system32("wsl.exe")])
}

fn wsl_profile(distro: &str, start: &ShellPrefs) -> ShellProfile {
    // `--cd ~` starts in the Linux home; an explicit start directory (a Windows path) is passed
    // as-is, wsl.exe translates it.
    let dir = start
        .start_dir
        .as_ref()
        .map_or_else(|| "~".to_owned(), |d| d.display().to_string());
    let cmd = ShellCommand::new(wsl_exe().unwrap_or_else(|| PathBuf::from("wsl.exe")))
        .arg("-d")
        .arg(distro)
        .arg("--cd")
        .arg(dir);
    ShellProfile {
        id: format!("wsl:{distro}"),
        name: format!("{distro} (WSL)"),
        title: distro.to_owned(),
        kind: ShellKind::Wsl,
        cmd,
    }
}

/// Installed WSL distros (`wsl.exe -l -q`), without Docker Desktop's internal ones.
fn wsl_distros() -> Vec<String> {
    let Some(exe) = wsl_exe() else {
        return Vec::new();
    };
    match run_hidden(&exe, &["-l", "-q"], WSL_LIST_TIMEOUT) {
        Some(out) => parse_wsl_list(&out),
        None => Vec::new(),
    }
}

/// `wsl.exe -l -q` writes UTF-16LE (with NULs that a byte-oriented reader would keep).
fn parse_wsl_list(bytes: &[u8]) -> Vec<String> {
    let utf16 = bytes.len() >= 2
        && bytes.len().is_multiple_of(2)
        && (bytes[1] == 0 || bytes.starts_with(&[0xFF, 0xFE]));
    let text = if utf16 {
        let (pairs, _) = bytes.as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|c| u16::from_le_bytes(*c)).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}' || c == '\0'))
        .filter(|l| !l.is_empty() && !l.to_ascii_lowercase().starts_with("docker-desktop"))
        .map(str::to_owned)
        .collect()
}

/// Runs a console program without flashing a console window; its stdout if it succeeded in time.
fn run_hidden(exe: &Path, args: &[&str], timeout: Duration) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut command = Command::new(exe);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                tracing::warn!(exe = %exe.display(), "timed out or failed; ignoring it");
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let out = reader.join().ok()?;
    status.success().then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_of_settings() {
        assert_eq!(kind_of_setting(""), None);
        assert_eq!(kind_of_setting(" PWSH "), Some(ShellKind::Pwsh));
        assert_eq!(kind_of_setting("wsl:Ubuntu"), Some(ShellKind::Wsl));
        assert_eq!(kind_of_setting("busybox"), Some(ShellKind::Busybox));
        assert_eq!(
            kind_of_setting(r"C:\Program Files\Git\bin\bash.exe"),
            Some(ShellKind::GitBash)
        );
        assert_eq!(
            kind_of_setting(r"C:\Windows\System32\cmd.exe"),
            Some(ShellKind::Cmd)
        );
        assert_eq!(kind_of_setting(r"D:\tools\nu.exe"), Some(ShellKind::Custom));
    }

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    use crate::terminal::{Session, SessionOptions};
    use crate::transport::TermSize;

    /// Scrollback + screen as text, one line per row (trailing spaces trimmed).
    fn screen(s: &Session) -> String {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        let term = s.term.lock();
        let g = term.grid();
        let mut out = String::new();
        for l in -(g.history_size() as i32)..g.screen_lines() as i32 {
            let row: String = (0..g.columns()).map(|c| g[Line(l)][Column(c)].c).collect();
            out.push_str(row.trim_end());
            out.push('\n');
        }
        out
    }

    fn spawn(cmd: &ShellCommand, title: &str) -> Session {
        let opts = SessionOptions {
            size: TermSize::new(120, 30),
            scrollback: 1000,
            osc52_clipboard: false,
            repaint: None,
        };
        Session::spawn_local(cmd, title, opts).unwrap()
    }

    /// Polls the session until `pred` holds on its text (or 30 s pass).
    fn wait_for(s: &mut Session, pred: impl Fn(&str) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            s.poll_events();
            if pred(&screen(s)) {
                return true;
            }
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn parses_the_wsl_distro_list() {
        let out = utf16("Ubuntu-24.04\r\nDebian\r\ndocker-desktop\r\ndocker-desktop-data\r\n\r\n");
        assert_eq!(parse_wsl_list(&out), ["Ubuntu-24.04", "Debian"]);
        assert_eq!(parse_wsl_list(&utf16("\u{feff}Alpine\r\n")), ["Alpine"]);
        assert_eq!(parse_wsl_list(b"kali-linux\n"), ["kali-linux"]);
        assert!(parse_wsl_list(&[]).is_empty());
    }

    #[test]
    fn settings_pick_a_shell_or_fall_back() {
        let start = ShellPrefs::default();
        assert_eq!(for_setting("cmd", &start).kind, ShellKind::Cmd);
        assert_eq!(for_setting("CMD", &start).kind, ShellKind::Cmd);
        let wsl = for_setting("wsl:Some-Distro", &start);
        if wsl_exe().is_some() {
            assert_eq!(wsl.id, "wsl:Some-Distro");
            assert_eq!(wsl.cmd.args, ["-d", "Some-Distro", "--cd", "~"]);
        }
        // Unknown or missing shells fall back to Windows PowerShell.
        assert_eq!(
            for_setting("no-such-shell", &start).kind,
            ShellKind::WindowsPowerShell
        );
        let custom = for_setting(&system32("cmd.exe").unwrap().display().to_string(), &start);
        assert_eq!(custom.kind, ShellKind::Custom);
        // Windows shells start in the home directory unless a start directory is set.
        assert_eq!(for_setting("cmd", &start).cmd.cwd, home_dir());
        let tmp = ShellPrefs::new(r"C:\Windows", None);
        assert_eq!(
            for_setting("cmd", &tmp).cmd.cwd,
            Some(PathBuf::from(r"C:\Windows"))
        );
    }

    /// T2.2 acceptance: every shell found on this machine starts, runs a command and starts in
    /// the home folder (WSL: the Linux home). `cargo test every_detected_shell -- --ignored`
    #[test]
    #[ignore = "launches every installed shell, including WSL"]
    fn every_detected_shell_launches() {
        let start = ShellPrefs::default();
        let found = detect(&start);
        println!(
            "detected: {:?}",
            found.iter().map(|p| &p.id).collect::<Vec<_>>()
        );
        assert!(found.iter().any(|p| p.kind == ShellKind::Cmd));
        let home = home_dir().unwrap().display().to_string();
        let user = home.rsplit('\\').next().unwrap().to_owned();
        for p in &found {
            // Each command prints a marker that differs from the typed text, then the folder.
            let (input, marker, dir): (&[u8], &str, String) = match p.kind {
                ShellKind::Cmd => (b"echo ok-%OS:~0,0%cmd & cd\r", "ok-cmd", home.clone()),
                ShellKind::Pwsh | ShellKind::WindowsPowerShell => (
                    b"echo ('ok-' + 'ps'); (Get-Location).Path\r",
                    "ok-ps",
                    home.clone(),
                ),
                ShellKind::GitBash | ShellKind::Busybox => {
                    (b"echo ok-$((1+1)); pwd\r", "ok-2", format!("/{user}"))
                }
                ShellKind::Wsl => (b"echo ok-$((1+1)); pwd\r", "ok-2", "/home/".to_owned()),
                ShellKind::Custom => continue,
            };
            let mut s = spawn(&p.cmd, &p.title);
            // Wait for the first output (the prompt), then run the command.
            wait_for(&mut s, |t| !t.trim().is_empty());
            std::thread::sleep(Duration::from_millis(500));
            s.send_input(input);
            let dir = dir.to_lowercase();
            let ok = wait_for(&mut s, |t| {
                let t = t.to_lowercase();
                t.contains(marker) && t.contains(&dir)
            });
            assert!(ok, "{}: no {marker:?} / {dir:?} in:\n{}", p.id, screen(&s));
            println!("{}: ok", p.id);
        }
    }

    /// `busybox_in_path`: the applets folder is built once and its tools work in cmd.
    #[test]
    #[ignore = "needs tools\\busybox.exe"]
    fn busybox_applets_in_cmd() {
        let dir = tempfile::tempdir().unwrap();
        let applets = dir.path().join("applets");
        install_applets(&applets).unwrap();
        assert!(applets.join("grep.exe").is_file() && applets.join("ls.exe").is_file());
        // Already there: left alone.
        let stamp = std::fs::metadata(applets.join("ls.exe"))
            .unwrap()
            .modified()
            .unwrap();
        install_applets(&applets).unwrap();
        let again = std::fs::metadata(applets.join("ls.exe"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(stamp, again);

        let p = for_setting("cmd", &ShellPrefs::new("", Some(applets.clone())));
        let mut s = spawn(&p.cmd, &p.title);
        assert!(wait_for(&mut s, |t| t.contains('>')));
        s.send_input(b"echo applet | tr a-z A-Z\r");
        assert!(wait_for(&mut s, |t| t.contains("APPLET")), "{}", screen(&s));
    }

    /// T2.3 acceptance: the Linux shell (busybox sh) with PATH cut down to Windows' own folders,
    /// as on a machine without WSL or Git Bash. Common tools, pipes, vi, wget over HTTPS, tab
    /// completion and history all work. Needs `tools\busybox.exe` (`scripts\fetch-tools.ps1`)
    /// and internet access for wget.
    #[test]
    #[ignore = "needs tools\\busybox.exe and internet access"]
    fn busybox_linux_shell_works() {
        let mut p = busybox(&ShellPrefs::default()).expect("run scripts\\fetch-tools.ps1 first");
        let tools = busybox_exe()
            .unwrap()
            .parent()
            .unwrap()
            .display()
            .to_string();
        let windows = std::env::var("SystemRoot").unwrap();
        p.cmd.env.insert(
            "PATH".into(),
            format!("{tools};{windows}\\System32;{windows}"),
        );
        let work = tempfile::tempdir().unwrap();
        let mut s = spawn(&p.cmd, &p.title);
        // The coloured prompt shows user@host and ~ (it starts in the home folder).
        let user = std::env::var("USERNAME").unwrap().to_lowercase();
        assert!(
            wait_for(&mut s, |t| t.to_lowercase().contains(&format!("{user}@"))
                && t.contains(":~$")),
            "{}",
            screen(&s)
        );
        let lines = |s: &Session| -> Vec<String> { screen(s).lines().map(str::to_owned).collect() };
        let run = |s: &mut Session, cmd: &str, want: &str| {
            s.send_input(format!("{cmd}\r").as_bytes());
            let ok = wait_for(s, |t| t.lines().any(|l| l.trim() == want));
            assert!(ok, "{cmd:?}: no line {want:?} in:\n{}", screen(s));
        };

        let dir = work.path().display().to_string().replace('\\', "/");
        run(&mut s, &format!("cd '{dir}' && echo IN-$((1))"), "IN-1");
        run(
            &mut s,
            "printf 'alpha\\nbeta\\ngamma\\n' > a.txt; mkdir -p sub; echo needle > sub/b.txt; echo MADE-$((2))",
            "MADE-2",
        );
        run(&mut s, "echo LS=$(ls -la | grep -c a.txt)", "LS=1");
        run(&mut s, "echo GREP=$(grep -r needle . | wc -l)", "GREP=1");
        run(&mut s, "echo SED=$(sed -n 2p a.txt)", "SED=beta");
        run(
            &mut s,
            "echo AWK=$(awk 'NR==3 { print toupper($0) }' a.txt)",
            "AWK=GAMMA",
        );
        run(
            &mut s,
            "echo FIND=$(find . -name b.txt)",
            "FIND=./sub/b.txt",
        );
        run(
            &mut s,
            "tar -cf t.tar a.txt sub && echo TAR=$(tar -tf t.tar | wc -l)",
            "TAR=3",
        );
        run(
            &mut s,
            "wget -q -O - https://example.com | grep -q 'Example Domain' && echo WGET=OK",
            "WGET=OK",
        );

        // vi: insert, Esc, :wq.
        s.send_input(b"vi v.txt\r");
        assert!(wait_for(&mut s, |t| t.contains("v.txt")));
        std::thread::sleep(Duration::from_millis(500));
        s.send_input(b"ihello from vi\x1b");
        std::thread::sleep(Duration::from_millis(300));
        s.send_input(b":wq\r");
        std::thread::sleep(Duration::from_millis(500));
        run(
            &mut s,
            "echo VI=$(cat v.txt | tr ' ' _)",
            "VI=hello_from_vi",
        );

        // Tab completes the file name: only then does cat find it.
        run(
            &mut s,
            "echo striped > zebra-file.txt; echo Z-$((3))",
            "Z-3",
        );
        s.send_input(b"cat zeb\t");
        std::thread::sleep(Duration::from_millis(500));
        s.send_input(b"\r");
        assert!(
            wait_for(&mut s, |t| t.lines().any(|l| l.trim() == "striped")),
            "{}",
            screen(&s)
        );

        // History: arrow up repeats the last command.
        run(&mut s, "echo HIST-$((20+1))", "HIST-21");
        s.send_input(b"\x1b[A");
        std::thread::sleep(Duration::from_millis(300));
        s.send_input(b"\r");
        let twice = wait_for(&mut s, |t| {
            t.lines().filter(|l| l.trim() == "HIST-21").count() == 2
        });
        assert!(twice, "{:?}", lines(&s));
        s.send_input(b"exit\r");
    }
}
