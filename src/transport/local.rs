//! Local shells through a pseudo-terminal (ConPTY on Windows) via `portable-pty`.
//!
//! Threads per session:
//! - **reader**: blocking reads of PTY output → `Sink::feed`.
//! - **writer**: drains a channel of input chunks into the PTY, so `write` never blocks the UI.
//! - **waiter**: waits for the child to exit, then closes the PTY (on Windows the reader only sees
//!   EOF once the pseudoconsole is closed), joins the reader and reports `Sink::closed`.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};

use super::{SessionEnd, Sink, TermSize, Transport};

/// Read buffer size: big chunks keep throughput high during output floods.
const READ_CHUNK: usize = 64 * 1024;

/// What to run in the PTY.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShellCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: HashMap<String, String>,
}

impl ShellCommand {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            ..Self::default()
        }
    }

    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }

    #[allow(dead_code)] // bookmarks (M5)
    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }
}

/// Finds an executable on `PATH`.
pub fn find_on_path(exe: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(exe))
        .find(|p| p.is_file())
}

pub struct LocalTransport {
    /// `None` once the child has exited and the PTY was closed.
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    input: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    pid: Option<u32>,
}

impl LocalTransport {
    pub fn spawn(cmd: &ShellCommand, size: TermSize, sink: Arc<dyn Sink>) -> Result<Self> {
        restore_ctrl_c_for_children();
        let pty = native_pty_system();
        let pair = pty
            .openpty(pty_size(size))
            .context("cannot create a pseudo-terminal")?;

        let mut builder = CommandBuilder::new(&cmd.program);
        builder.args(&cmd.args);
        if let Some(cwd) = &cmd.cwd {
            builder.cwd(cwd);
        }
        builder.env("TERM", "xterm-256color");
        builder.env("COLORTERM", "truecolor");
        builder.env("TERM_PROGRAM", "climinal");
        builder.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
        for (k, v) in &cmd.env {
            builder.env(k, v);
        }

        let mut child = pair
            .slave
            .spawn_command(builder)
            .with_context(|| format!("cannot start {}", cmd.program.display()))?;
        // The child holds its own handle to the slave side; ours must go so EOF can propagate.
        drop(pair.slave);
        let pid = child.process_id();
        let killer = child.clone_killer();

        let mut reader = pair
            .master
            .try_clone_reader()
            .context("cannot read from the PTY")?;
        let mut writer = pair
            .master
            .take_writer()
            .context("cannot write to the PTY")?;
        let master = Arc::new(Mutex::new(Some(pair.master)));

        let reader_sink = Arc::clone(&sink);
        let reader_thread = std::thread::Builder::new()
            .name(format!("pty-read-{}", pid.unwrap_or(0)))
            .spawn(move || {
                let mut buf = vec![0u8; READ_CHUNK];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => reader_sink.feed(&buf[..n]),
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            tracing::debug!(error = %e, "pty read ended");
                            break;
                        }
                    }
                }
            })
            .context("cannot start the PTY reader thread")?;

        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        std::thread::Builder::new()
            .name(format!("pty-write-{}", pid.unwrap_or(0)))
            .spawn(move || {
                for chunk in rx {
                    if writer
                        .write_all(&chunk)
                        .and_then(|_| writer.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .context("cannot start the PTY writer thread")?;

        let waiter_master = Arc::clone(&master);
        std::thread::Builder::new()
            .name(format!("pty-wait-{}", pid.unwrap_or(0)))
            .spawn(move || {
                let end = match child.wait() {
                    Ok(status) => SessionEnd::Exited(Some(status.exit_code())),
                    Err(e) => SessionEnd::Error(format!("cannot wait for the process: {e}")),
                };
                // Closing the pseudoconsole lets the reader drain the remaining output and hit EOF.
                waiter_master
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                let _ = reader_thread.join();
                tracing::info!(?pid, ?end, "local session ended");
                sink.closed(end);
            })
            .context("cannot start the PTY waiter thread")?;

        tracing::info!(program = %cmd.program.display(), ?pid, "local session started");
        Ok(Self {
            master,
            input: Mutex::new(Some(tx)),
            killer: Mutex::new(killer),
            pid,
        })
    }
}

fn pty_size(s: TermSize) -> PtySize {
    PtySize {
        rows: s.rows.max(1),
        cols: s.cols.max(1),
        pixel_width: s.cols.saturating_mul(s.cell_width),
        pixel_height: s.rows.saturating_mul(s.cell_height),
    }
}

impl Transport for LocalTransport {
    fn repaints_on_resize(&self) -> bool {
        cfg!(windows)
    }

    fn write(&self, data: &[u8]) -> Result<()> {
        let guard = self.input.lock().unwrap_or_else(|e| e.into_inner());
        let tx = guard.as_ref().ok_or_else(|| anyhow!("session is closed"))?;
        tx.send(data.to_vec())
            .map_err(|_| anyhow!("session is closed"))
    }

    fn resize(&self, size: TermSize) -> Result<()> {
        let guard = self.master.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(m) => m.resize(pty_size(size)).context("cannot resize the PTY"),
            None => Ok(()), // already exited; nothing to resize
        }
    }

    fn running_programs(&self) -> Vec<String> {
        match self.pid {
            Some(pid)
                if self
                    .master
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some() =>
            {
                child_processes(pid)
            }
            _ => Vec::new(),
        }
    }

    fn shutdown(&self) {
        self.input.lock().unwrap_or_else(|e| e.into_inner()).take();
        let _ = self.killer.lock().unwrap_or_else(|e| e.into_inner()).kill();
    }
}

impl Drop for LocalTransport {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Executable names of the direct child processes of `pid` (what is running in a shell).
#[cfg(windows)]
#[allow(unsafe_code)]
fn child_processes(pid: u32) -> Vec<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut names = Vec::new();
    // SAFETY: the snapshot handle is checked and closed; the entry is a plain C struct whose
    // dwSize is set as the API requires, and szExeFile is NUL-terminated within its array.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return names;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            if entry.th32ParentProcessID == pid && entry.th32ProcessID != pid {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                names.push(String::from_utf16_lossy(&entry.szExeFile[..len]));
            }
            ok = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
    }
    names
}

#[cfg(not(windows))]
fn child_processes(_pid: u32) -> Vec<String> {
    Vec::new()
}

/// Clears the process's "ignore Ctrl+C" attribute before the first shell starts. Children inherit
/// it, and if climinal was launched with it set (by some launchers, shells or IDEs), Ctrl+C (0x03)
/// would never interrupt anything running in the shells.
#[cfg(windows)]
#[allow(unsafe_code)]
fn restore_ctrl_c_for_children() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: with a NULL handler and FALSE this only resets the inherited ignore attribute;
        // it installs no callback and touches no memory of ours.
        let ok = unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0) };
        if ok == 0 {
            tracing::warn!("cannot restore Ctrl+C processing for child processes");
        }
    });
}

#[cfg(not(windows))]
fn restore_ctrl_c_for_children() {}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::transport::test_sink::RecordingSink;

    const TIMEOUT: Duration = Duration::from_secs(20);

    /// ConPTY starts by asking for the cursor position (`ESC[6n`) and holds back all output until
    /// the terminal answers. In the app the emulator answers (T1.2); here the test does.
    fn spawn_answering(cmd: &ShellCommand, size: TermSize, sink: &RecordingSink) -> LocalTransport {
        let t = LocalTransport::spawn(cmd, size, Arc::new(sink.clone())).unwrap();
        if cfg!(windows) {
            assert!(
                sink.wait_for(TIMEOUT, |r| r.output.windows(4).any(|w| w == b"\x1b[6n")),
                "no cursor-position query from ConPTY"
            );
            t.write(b"\x1b[1;1R").unwrap();
        }
        t
    }

    #[test]
    fn runs_a_command_and_reports_exit() {
        let sink = RecordingSink::default();
        let cmd = ShellCommand::new("cmd.exe").arg("/c").arg("echo hello");
        let t = spawn_answering(&cmd, TermSize::new(80, 24), &sink);
        assert!(
            sink.wait_for(TIMEOUT, |r| r.end.is_some()),
            "session did not end"
        );
        assert!(
            sink.output_text().contains("hello"),
            "output: {:?}",
            sink.output_text()
        );
        assert_eq!(sink.end(), Some(SessionEnd::Exited(Some(0))));
        // After exit, resize is a harmless no-op and write reports the closed session eventually.
        t.resize(TermSize::new(100, 30)).unwrap();
    }

    #[test]
    fn reports_non_zero_exit_code() {
        let sink = RecordingSink::default();
        let cmd = ShellCommand::new("cmd.exe").arg("/c").arg("exit 3");
        let _t = spawn_answering(&cmd, TermSize::default(), &sink);
        assert!(sink.wait_for(TIMEOUT, |r| r.end.is_some()));
        assert_eq!(sink.end(), Some(SessionEnd::Exited(Some(3))));
    }

    #[test]
    fn interactive_shell_echoes_input_and_survives_resizes() {
        let sink = RecordingSink::default();
        let cmd = ShellCommand::new("powershell.exe")
            .arg("-NoLogo")
            .arg("-NoProfile");
        let t = spawn_answering(&cmd, TermSize::new(80, 24), &sink);
        assert!(
            sink.wait_for(TIMEOUT, |r| String::from_utf8_lossy(&r.output)
                .contains("PS ")),
            "no prompt"
        );
        for (c, r) in [(120, 40), (60, 20), (200, 50), (80, 24)] {
            t.resize(TermSize::new(c, r)).unwrap();
        }
        t.write(b"Write-Output ('cli'+'minal')\r").unwrap();
        assert!(
            sink.wait_for(TIMEOUT, |r| String::from_utf8_lossy(&r.output)
                .contains("climinal")),
            "output: {:?}",
            sink.output_text()
        );
        t.write(b"exit 7\r").unwrap();
        assert!(
            sink.wait_for(TIMEOUT, |r| r.end.is_some()),
            "shell did not exit"
        );
        assert_eq!(sink.end(), Some(SessionEnd::Exited(Some(7))));
    }

    #[test]
    fn shutdown_kills_a_running_shell() {
        let sink = RecordingSink::default();
        let cmd = ShellCommand::new("cmd.exe");
        let t = LocalTransport::spawn(&cmd, TermSize::default(), Arc::new(sink.clone())).unwrap();
        t.shutdown();
        assert!(
            sink.wait_for(TIMEOUT, |r| r.end.is_some()),
            "killed shell did not report closed"
        );
        assert!(t.write(b"dir\r").is_err());
    }
}
