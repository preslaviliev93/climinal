//! A terminal session: emulator + transport + UI-facing state.

pub mod colors;
pub mod emulator;
pub mod input;
pub mod log;
pub mod osc7;
pub mod pointer;
pub mod selection;
pub mod widget;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;

use crate::transport::local::{LocalTransport, ShellCommand};
use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::vte::ansi::Handler;

use crate::runtime::TaskScope;
use crate::transport::ssh::{SshOptions, SshTarget, SshTransport};
use crate::transport::telnet::{TelnetOptions, TelnetTarget, TelnetTransport};
use crate::transport::{Prompt, SessionEnd, Sink, TermSize, Transport};
use emulator::{Emulator, EmulatorOptions, GridSize, SharedTerm, TermEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub u64);

impl SessionId {
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    Connecting,
    Running,
    /// The connection dropped; the transport reconnects by itself at `retry_at` (if set) or
    /// when asked ([`Session::reconnect`]).
    Disconnected {
        reason: String,
        retry_at: Option<Instant>,
    },
    Exited(Option<u32>),
    Error(String),
}

/// Settings that shape a new session's emulator.
#[derive(Clone)]
pub struct SessionOptions {
    pub size: TermSize,
    pub scrollback: usize,
    pub osc52_clipboard: bool,
    /// Context to wake the UI when output arrives (None in headless tests).
    pub repaint: Option<egui::Context>,
}

pub struct Session {
    pub id: SessionId,
    pub term: SharedTerm,
    transport: Arc<dyn Transport>,
    /// Feeds the terminal; kept so another transport can take over (see [`Session::continue_local`]).
    sink: Arc<emulator::OutputSink>,
    responder: Arc<emulator::Responder>,
    events: std::sync::mpsc::Receiver<TermEvent>,
    /// Title set by the program (OSC 0/2), if any.
    program_title: Option<String>,
    default_title: String,
    pub state: SessionState,
    /// Set when the program rings the bell; the tab clears it when shown.
    pub bell: bool,
    /// OSC 52 text waiting to be copied by the UI.
    pub clipboard_request: Option<String>,
    /// A question from the transport (host key, login), waiting for the UI to show it.
    pub prompt: Option<Prompt>,
    /// Why the connection last dropped, while it is down or being re-established.
    pub dropped: Option<String>,
    /// The folder the shell last reported (OSC 7), if it does.
    pub cwd: Option<String>,
    /// How many times the transport logged in: a new remote shell each time (reconnects).
    pub connects: u32,
    size: TermSize,
    /// When the grid/PTY were last resized (see [`Session::resize`]).
    last_resize: Option<Instant>,
    /// Background work for this session (SSH connection, file listings, …): cancelled when
    /// the session is dropped, i.e. when its tab closes.
    pub tasks: TaskScope,
    osc52: Arc<std::sync::atomic::AtomicBool>,
    /// Which version of the app's terminal settings this session last took (see
    /// [`Session::configure`]); 0 = none yet.
    pub configured: u64,
}

/// The transport of [`Session::idle`].
struct IdleTransport;

impl Transport for IdleTransport {
    fn write(&self, _: &[u8]) -> Result<()> {
        Ok(())
    }
    fn resize(&self, _: TermSize) -> Result<()> {
        Ok(())
    }
    fn shutdown(&self) {}
}

/// Resets the modes a remote program can leave behind (SGR, alternate screen, application
/// cursor keys and keypad, bracketed paste, mouse reporting, focus events, hidden cursor,
/// scroll region, wrap), then clears the screen into the scrollback and homes the cursor.
const LEAVE_REMOTE_MODES: &[u8] = b"\x1b[0m\x1b[?1049l\x1b[?1l\x1b>\x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1004l\x1b[?25h\x1b7\x1b[r\x1b8\x1b[?7h\x1b[2J\x1b[H";

/// Minimum time between two resizes while the size keeps changing (window drag). Every PTY resize
/// makes ConPTY / the remote program reflow and repaint everything, so a drag would otherwise send
/// dozens of full repaints per second, each for a size that is already stale.
pub const RESIZE_INTERVAL: Duration = Duration::from_millis(60);

impl Session {
    pub fn spawn_local(cmd: &ShellCommand, title: &str, opts: SessionOptions) -> Result<Self> {
        let emu = Emulator::new(EmulatorOptions {
            size: opts.size,
            scrollback: opts.scrollback,
            osc52_clipboard: opts.osc52_clipboard,
            repaint: opts.repaint,
        });
        let transport: Arc<dyn Transport> =
            Arc::new(LocalTransport::spawn(cmd, opts.size, emu.sink.clone())?);
        let id = SessionId::next();
        let tasks = TaskScope::new(format!("session {} ({title})", id.0));
        Ok(Self::assemble(emu, transport, id, tasks, title, opts.size))
    }

    /// Starts an SSH session: it shows its progress in the terminal, asks for passwords
    /// through [`Session::auth_prompt`], and is `Connecting` until logged in.
    pub fn spawn_ssh(target: &SshTarget, ssh: SshOptions, opts: SessionOptions) -> Self {
        let emu = Emulator::new(EmulatorOptions {
            size: opts.size,
            scrollback: opts.scrollback,
            osc52_clipboard: opts.osc52_clipboard,
            repaint: opts.repaint,
        });
        let id = SessionId::next();
        let title = target.label();
        let tasks = TaskScope::new(format!("session {} (ssh {title})", id.0));
        let transport: Arc<dyn Transport> = Arc::new(SshTransport::start(
            target.clone(),
            ssh,
            opts.size,
            emu.sink.clone(),
            &tasks,
        ));
        let mut session = Self::assemble(emu, transport, id, tasks, &title, opts.size);
        session.state = SessionState::Connecting;
        session
    }

    /// Starts a Telnet session; `Connecting` until the TCP connection is up.
    pub fn spawn_telnet(
        target: &TelnetTarget,
        telnet: TelnetOptions,
        opts: SessionOptions,
    ) -> Self {
        let emu = Emulator::new(EmulatorOptions {
            size: opts.size,
            scrollback: opts.scrollback,
            osc52_clipboard: opts.osc52_clipboard,
            repaint: opts.repaint,
        });
        let id = SessionId::next();
        let title = target.label();
        let tasks = TaskScope::new(format!("session {} (telnet {title})", id.0));
        let transport: Arc<dyn Transport> = Arc::new(TelnetTransport::start(
            target.clone(),
            telnet,
            opts.size,
            emu.sink.clone(),
            &tasks,
        ));
        let mut session = Self::assemble(emu, transport, id, tasks, &title, opts.size);
        session.state = SessionState::Connecting;
        session
    }

    /// A session with nothing behind it: the stand-in for a pane that waits to be connected
    /// (restored workspace, "Click to connect"). Input goes nowhere.
    pub fn idle(title: &str, opts: SessionOptions) -> Self {
        let emu = Emulator::new(EmulatorOptions {
            size: opts.size,
            scrollback: opts.scrollback,
            osc52_clipboard: opts.osc52_clipboard,
            repaint: opts.repaint,
        });
        let id = SessionId::next();
        let tasks = TaskScope::new(format!("session {} (idle)", id.0));
        Self::assemble(emu, Arc::new(IdleTransport), id, tasks, title, opts.size)
    }

    fn assemble(
        emu: Emulator,
        transport: Arc<dyn Transport>,
        id: SessionId,
        tasks: TaskScope,
        title: &str,
        size: TermSize,
    ) -> Self {
        emu.responder.attach(Arc::clone(&transport));
        Self {
            id,
            tasks,
            term: emu.term,
            transport,
            sink: emu.sink,
            responder: emu.responder,
            events: emu.events,
            program_title: None,
            default_title: title.to_owned(),
            state: SessionState::Running,
            bell: false,
            clipboard_request: None,
            prompt: None,
            dropped: None,
            cwd: None,
            connects: 0,
            size,
            last_resize: None,
            osc52: emu.osc52,
            configured: 0,
        }
    }

    /// Applies the app's terminal settings (scrollback, cursor, OSC 52) to the running session.
    pub fn configure(&mut self, config: &emulator::TermConfig, version: u64) {
        emulator::configure(&self.term, &self.osc52, config);
        self.configured = version;
    }

    /// A session on a recording transport, for widget tests: feed "program output" into the
    /// returned sink, read what the session wrote from the transport.
    #[cfg(test)]
    pub fn for_test(
        size: TermSize,
    ) -> (
        Self,
        Arc<emulator::OutputSink>,
        Arc<crate::transport::test_sink::RecordingTransport>,
    ) {
        let emu = Emulator::new(EmulatorOptions {
            size,
            scrollback: 1000,
            osc52_clipboard: false,
            repaint: None,
        });
        let sink = emu.sink.clone();
        let transport = Arc::new(crate::transport::test_sink::RecordingTransport::default());
        let id = SessionId::next();
        let tasks = TaskScope::new(format!("session {} (test)", id.0));
        let session = Self::assemble(emu, transport.clone(), id, tasks, "test", size);
        (session, sink, transport)
    }

    /// The program's title (OSC 0/2), or the session's default title. Console programs start
    /// with their exe path as the title (e.g. `C:\\WINDOWS\\system32\\cmd.exe`), which says less
    /// than the shell's name, so a bare exe path counts as no title; cmd's "<exe path> - <command>"
    /// while a command runs shows just the command.
    pub fn title(&self) -> &str {
        let title = self
            .program_title
            .as_deref()
            .map(|t| match t.split_once(" - ") {
                Some((head, rest)) if is_exe_path(head) => rest,
                _ => t,
            });
        title
            .filter(|t| !t.trim().is_empty() && !is_exe_path(t))
            .unwrap_or(&self.default_title)
    }

    /// Keyboard/paste input from the user. The single entry point, so MultiExec (T6.4) can fan out.
    pub fn send_input(&self, bytes: &[u8]) {
        if !matches!(self.state, SessionState::Running) {
            return;
        }
        // Typing while scrolled back jumps to the newest output, like every terminal.
        {
            let mut term = self.term.lock();
            if term.grid().display_offset() != 0 {
                term.scroll_display(alacritty_terminal::grid::Scroll::Bottom);
            }
        }
        if let Err(e) = self.transport.write(bytes) {
            tracing::debug!(id = self.id.0, "input dropped: {e:#}");
        }
    }

    /// Resizes the grid and the PTY/remote to `size` if it changed. The first change applies at
    /// once (maximize feels instant); while the size keeps changing, at most one resize per
    /// [`RESIZE_INTERVAL`] is applied. Returns how long to wait before calling again when a resize
    /// was held back, so the caller can schedule a repaint and the final size always lands.
    pub fn resize(&mut self, size: TermSize) -> Option<Duration> {
        if size == self.size {
            return None;
        }
        if let Some(last) = self.last_resize {
            let since = last.elapsed();
            if since < RESIZE_INTERVAL {
                return Some(RESIZE_INTERVAL - since);
            }
        }
        self.last_resize = Some(Instant::now());
        self.size = size;
        resize_grid(
            &mut self.term.lock(),
            GridSize::from(size),
            self.transport.repaints_on_resize(),
        );
        if let Err(e) = self.transport.resize(size) {
            tracing::debug!(id = self.id.0, "resize failed: {e:#}");
        }
        None
    }

    pub fn size(&self) -> TermSize {
        self.size
    }

    /// Applies events from the emulator. Call once per frame on the UI thread.
    pub fn poll_events(&mut self) {
        while let Ok(ev) = self.events.try_recv() {
            match ev {
                TermEvent::Title(t) => self.program_title = Some(t),
                TermEvent::ResetTitle => self.program_title = None,
                TermEvent::Bell => self.bell = true,
                TermEvent::ClipboardStore(text) => self.clipboard_request = Some(text),
                TermEvent::Connected => {
                    if self.state == SessionState::Connecting {
                        self.state = SessionState::Running;
                    }
                    self.dropped = None;
                    self.connects += 1;
                    // A new shell: it has to report its folder again.
                    self.cwd = None;
                }
                TermEvent::Cwd(path) => self.cwd = Some(path),
                TermEvent::Disconnected(reason, retry_at) => {
                    self.dropped = Some(reason.clone());
                    self.state = SessionState::Disconnected { reason, retry_at };
                }
                TermEvent::Reconnecting => self.state = SessionState::Connecting,
                TermEvent::Prompt(prompt) => self.prompt = Some(prompt),
                TermEvent::Closed(SessionEnd::Exited(code)) => {
                    self.state = SessionState::Exited(code)
                }
                TermEvent::Closed(SessionEnd::Error(e)) => self.state = SessionState::Error(e),
            }
        }
    }

    /// Carries on in a local shell after an SSH or Telnet session has ended, like a terminal
    /// after `ssh` returns: the same terminal and scrollback, the shell's prompt below them.
    pub fn continue_local(&mut self, cmd: &ShellCommand, title: &str) -> Result<()> {
        // Undo what the remote program may have left on, then move the screen into the
        // scrollback: a new ConPTY assumes an empty screen with the cursor at the top.
        self.sink.feed(LEAVE_REMOTE_MODES);
        self.cwd = None;
        let transport: Arc<dyn Transport> =
            Arc::new(LocalTransport::spawn(cmd, self.size, self.sink.clone())?);
        self.tasks.cancel();
        self.transport.shutdown();
        self.responder.attach(Arc::clone(&transport));
        self.transport = transport;
        self.tasks = TaskScope::new(format!("session {} ({title})", self.id.0));
        self.default_title = title.to_owned();
        self.program_title = None;
        self.state = SessionState::Running;
        self.prompt = None;
        self.dropped = None;
        Ok(())
    }

    /// Reconnects a disconnected session now (the "press R" of the overlay).
    pub fn reconnect(&self) {
        if matches!(self.state, SessionState::Disconnected { .. }) {
            self.transport.reconnect();
        }
    }

    #[allow(dead_code)] // closing tabs (T2.1)
    pub fn shutdown(&self) {
        self.transport.shutdown();
    }
}

/// Resizes the emulator grid.
///
/// With `keep_top` (ConPTY) no scrollback line may move into the screen. ConPTY repaints every
/// screen row from the top right after a resize, so whatever alacritty pulls down from the
/// scrollback (it does when rows are added, and when lines above the cursor unwrap on widening)
/// would be overwritten and lost. ConPTY itself keeps its text at the top and has no scrollback.
fn resize_grid(term: &mut Term<emulator::EventProxy>, size: GridSize, keep_top: bool) {
    if !keep_top || term.mode().contains(TermMode::ALT_SCREEN) {
        term.resize(size);
        return;
    }
    // Follow the old top-left screen cell through the reflow with a marker no real cell has (the
    // underline styles are mutually exclusive), then put back its own flags.
    let top_left = Point::new(Line(0), Column(0));
    let original = term.grid()[top_left].flags;
    term.grid_mut()[top_left].flags = original | RESIZE_MARKER;
    let search_rows = 8 * term.screen_lines().max(size.lines) as i32;
    term.resize(size);

    let grid = term.grid_mut();
    let first = (-(grid.history_size() as i32)).max(-search_rows);
    let found = (first..grid.screen_lines() as i32).find_map(|line| {
        (0..grid.columns())
            .map(|col| Point::new(Line(line), Column(col)))
            .find(|&p| grid[p].flags.contains(RESIZE_MARKER))
    });
    let Some(marker) = found else {
        return;
    };
    grid[marker].flags = original;
    // Rows above the old top line that are now on screen came from the scrollback. If the old top
    // row was the tail of a longer line, its row now also holds scrollback text: push it too.
    let pulled = marker.line.0 + i32::from(marker.column.0 > 0);
    if pulled > 0 {
        let cursor = term.grid().cursor.point;
        term.scroll_up(pulled as usize);
        term.goto((cursor.line.0 - pulled).max(0), cursor.column.0);
    }
}

/// See [`resize_grid`].
const RESIZE_MARKER: Flags = Flags::UNDERCURL
    .union(Flags::DOTTED_UNDERLINE)
    .union(Flags::DASHED_UNDERLINE);

impl Session {
    /// How long the program has been quiet (no output); `None` if it never wrote anything.
    pub fn quiet_for(&self) -> Option<Duration> {
        self.sink.last_output().map(|t| t.elapsed())
    }

    /// How many pieces of output arrived so far (see [`OutputSink::output_seq`]).
    pub fn output_seq(&self) -> u64 {
        self.sink.output_seq()
    }

    /// Starts logging the output to `path` (T11.4); a log already running is ended first.
    pub fn start_log(&self, path: &std::path::Path) -> std::io::Result<()> {
        let writer = log::LogWriter::start(path, self.title())?;
        self.sink.set_log(Some(Arc::new(writer)));
        Ok(())
    }

    /// Ends the log, if one is running (the file gets its closing line).
    pub fn stop_log(&self) {
        self.sink.set_log(None);
    }

    /// The file being logged to, while logging.
    pub fn log_path(&self) -> Option<std::path::PathBuf> {
        self.sink.log_path()
    }

    /// SSH: the logged-in connection (for the file panel's SFTP channel).
    pub fn ssh_connection(&self) -> Option<crate::transport::ssh::Connection> {
        self.transport.ssh_connection()
    }

    /// SSH: the session's port forwards (T11.1); `None` for other transports.
    pub fn tunnels(&self) -> Option<crate::transport::forward::Tunnels> {
        self.transport.tunnels()
    }

    /// SSH: switches, adds or removes a forward.
    pub fn tunnel(&self, cmd: crate::transport::forward::TunnelCommand) {
        self.transport.tunnel(cmd);
    }

    /// Programs running in this session besides its shell (see [`Transport::running_programs`]).
    pub fn running_programs(&self) -> Vec<String> {
        if matches!(self.state, SessionState::Running) {
            self.transport.running_programs()
        } else {
            Vec::new()
        }
    }
}

fn is_exe_path(title: &str) -> bool {
    let p = std::path::Path::new(title.trim());
    p.is_absolute() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

impl Drop for Session {
    fn drop(&mut self) {
        self.tasks.cancel();
        self.transport.shutdown();
    }
}

#[cfg(test)]
mod tests {

    use alacritty_terminal::grid::Dimensions;
    use alacritty_terminal::index::{Column, Line, Point};

    use super::*;

    fn screen_text(s: &Session) -> String {
        let term = s.term.lock();
        let grid = term.grid();
        let mut out = String::new();
        for line in 0..grid.screen_lines() {
            for col in 0..grid.columns() {
                out.push(grid[Point::new(Line(line as i32), Column(col))].c);
            }
            out.push('\n');
        }
        out
    }

    fn wait_until(s: &mut Session, pred: impl Fn(&Session) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            s.poll_events();
            if pred(s) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    }

    fn opts() -> SessionOptions {
        SessionOptions {
            size: TermSize::new(80, 24),
            scrollback: 1000,
            osc52_clipboard: false,
            repaint: None,
        }
    }

    /// End to end: ConPTY's cursor query is answered by the emulator itself (no help from the
    /// test), output lands in the grid, and the exit is reported.
    #[test]
    fn local_session_runs_end_to_end() {
        let cmd = ShellCommand::new("cmd.exe")
            .arg("/c")
            .arg("echo hello from climinal");
        let mut s = Session::spawn_local(&cmd, "cmd", opts()).unwrap();
        assert!(
            wait_until(&mut s, |s| s.state == SessionState::Exited(Some(0))),
            "state {:?}, screen:\n{}",
            s.state,
            screen_text(&s)
        );
        assert!(
            screen_text(&s).contains("hello from climinal"),
            "{}",
            screen_text(&s)
        );
    }

    /// T11.4: the session log holds what the program printed, as plain stamped text, and is
    /// closed with the session.
    #[test]
    fn a_session_log_holds_the_output_as_plain_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(log::file_name("cmd test"));
        let cmd = ShellCommand::new("cmd.exe")
            .arg("/c")
            .arg("echo hello-log-42 & echo second-line");
        let mut s = Session::spawn_local(&cmd, "cmd", opts()).unwrap();
        s.start_log(&path).unwrap();
        assert_eq!(s.log_path().as_deref(), Some(path.as_path()));
        assert!(
            wait_until(&mut s, |s| s.state == SessionState::Exited(Some(0))),
            "state {:?}, screen:\n{}",
            s.state,
            screen_text(&s)
        );
        s.stop_log();
        assert!(s.log_path().is_none());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut text = String::new();
        while Instant::now() < deadline {
            text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.contains("log ended") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(text.contains("] hello-log-42"), "{text}");
        assert!(text.contains("] second-line"), "{text}");
        assert!(!text.contains('\x1b'), "escape sequences left in: {text:?}");
        assert!(text.contains("log started"), "{text}");
    }

    /// After a remote session ends, a local shell takes over the same terminal: the remote
    /// output moves into the scrollback, the modes it left on are off, the shell's output shows.
    #[test]
    fn a_finished_session_continues_in_a_local_shell() {
        use crate::transport::Sink;
        let (mut s, sink, _remote) = Session::for_test(TermSize::new(80, 24));
        sink.feed(b"remote line 1\r\nremote line 2\r\n");
        // A program that quit without cleaning up: alternate screen, bracketed paste, mouse.
        sink.feed(b"\x1b[?1049h\x1b[?2004h\x1b[?1000h\x1b[?1h");
        s.state = SessionState::Exited(Some(0));
        let cmd = ShellCommand::new("cmd.exe")
            .arg("/c")
            .arg("echo back in the local shell");
        s.continue_local(&cmd, "Command Prompt").unwrap();
        assert_eq!(s.state, SessionState::Running);
        assert_eq!(s.title(), "Command Prompt");
        {
            let term = s.term.lock();
            let mode = *term.mode();
            for left_on in [
                TermMode::ALT_SCREEN,
                TermMode::BRACKETED_PASTE,
                TermMode::MOUSE_REPORT_CLICK,
                TermMode::APP_CURSOR,
            ] {
                assert!(!mode.contains(left_on), "{left_on:?} still on");
            }
            assert!(term.grid().history_size() >= 2, "remote lines not kept");
            let top = term.grid().history_size() as i32;
            let first: String = (0..13)
                .map(|c| term.grid()[Point::new(Line(-top), Column(c))].c)
                .collect();
            assert_eq!(first, "remote line 1");
        }
        assert!(
            wait_until(&mut s, |s| screen_text(s)
                .contains("back in the local shell")),
            "{}",
            screen_text(&s)
        );
    }

    /// ConPTY-style growth: the text stays at the top, the new rows are blank, and no scrollback
    /// line is pulled into the screen (where ConPTY's repaint would overwrite it).
    #[test]
    fn growing_rows_keeps_the_top_for_conpty() {
        use crate::transport::Sink;
        let rows_text = |term: &Term<emulator::EventProxy>| -> Vec<String> {
            (0..term.screen_lines() as i32)
                .map(|l| {
                    (0..term.columns())
                        .map(|c| term.grid()[Point::new(Line(l), Column(c))].c)
                        .collect::<String>()
                        .trim_end()
                        .to_owned()
                })
                .collect()
        };
        for keep_top in [true, false] {
            let emu = Emulator::new(EmulatorOptions {
                size: TermSize::new(20, 5),
                scrollback: 100,
                osc52_clipboard: false,
                repaint: None,
            });
            for i in 1..=12 {
                emu.sink.feed(format!("line {i}\r\n").as_bytes());
            }
            emu.sink.feed(b"$ ");
            let mut term = emu.term.lock();
            let history = term.grid().history_size();
            resize_grid(&mut term, GridSize { cols: 20, lines: 8 }, keep_top);
            let rows = rows_text(&term);
            if keep_top {
                assert_eq!(term.grid().history_size(), history);
                assert_eq!(rows[..5], ["line 9", "line 10", "line 11", "line 12", "$"]);
                assert!(rows[5..].iter().all(|r| r.is_empty()), "{rows:?}");
                assert_eq!(term.grid().cursor.point, Point::new(Line(4), Column(2)));
            } else {
                // alacritty's own behaviour (fine for SSH): scrollback slides into view.
                assert_eq!(term.grid().history_size(), history - 3);
                assert_eq!(rows[0], "line 6");
            }
        }
    }

    /// T1.5: a drag down to a narrow window and then maximize/restore keeps every scrollback line,
    /// once and in order (ConPTY repaints the screen after each resize; see `resize_grid`).
    #[test]
    fn resizing_a_conpty_session_keeps_the_scrollback() {
        let cmd = ShellCommand::new("cmd.exe").arg("/k").arg(
            "for /l %i in (1,1,60) do @echo line %i of the reflow test, padded with some extra words",
        );
        let mut s = Session::spawn_local(
            &cmd,
            "cmd",
            SessionOptions {
                size: TermSize::new(97, 33),
                ..opts()
            },
        )
        .unwrap();
        assert!(wait_until(&mut s, |s| screen_text(s).contains("line 60 of")));
        let sizes = [
            (200, 55),
            (97, 33),
            (48, 20),
            (70, 25),
            (86, 29),
            (200, 55),
            (94, 31),
        ];
        for (cols, rows) in sizes {
            std::thread::sleep(RESIZE_INTERVAL);
            assert_eq!(s.resize(TermSize::new(cols, rows)), None);
            // Let ConPTY's repaint for this size arrive.
            std::thread::sleep(Duration::from_millis(300));
        }
        let term = s.term.lock();
        let g = term.grid();
        let numbers: Vec<u32> = (-(g.history_size() as i32)..g.screen_lines() as i32)
            .filter_map(|l| {
                let row: String = (0..g.columns())
                    .map(|c| g[Point::new(Line(l), Column(c))].c)
                    .collect();
                row.strip_prefix("line ")?.split(' ').next()?.parse().ok()
            })
            .collect();
        assert_eq!(numbers, (1..=60).collect::<Vec<_>>());
    }

    /// T3.1: closing a tab drops its session, which cancels the session's background tasks
    /// and says so in the log.
    #[test]
    fn dropping_a_session_cancels_its_tasks() {
        use std::sync::Mutex;
        #[derive(Clone, Default)]
        struct Log(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Log {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();

        let (session, _sink, _written) = Session::for_test(TermSize::new(80, 24));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        session.tasks.spawn("keepalive", async move {
            // Dropping `tx` (when the task is stopped) disconnects `rx`.
            let _tx = tx;
            std::future::pending::<()>().await;
        });
        let end = Instant::now() + Duration::from_secs(5);
        while session.tasks.running() == 0 {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
        tracing::subscriber::with_default(subscriber, || drop(session));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(
            log.contains("cancelling tasks") && log.contains("(test)") && log.contains("tasks=1"),
            "{log}"
        );
    }

    #[test]
    fn exe_path_titles_fall_back_to_the_shell_name() {
        assert!(is_exe_path(r"C:\WINDOWS\system32\cmd.exe"));
        assert!(is_exe_path(r"C:\Program Files\PowerShell\7\pwsh.EXE"));
        assert!(!is_exe_path(r"C:\WINDOWS\system32\cmd.exe - vim"));
        assert!(!is_exe_path("user@host: ~"));
        assert!(!is_exe_path("setup.exe"));

        use crate::transport::Sink;
        let (mut s, sink, _) = Session::for_test(TermSize::new(80, 24));
        let mut titled = |osc: &str| {
            sink.feed(format!("\x1b]0;{osc}\x07").as_bytes());
            s.poll_events();
            s.title().to_owned()
        };
        assert_eq!(titled(r"C:\WINDOWS\system32\cmd.exe"), "test");
        assert_eq!(
            titled(r"C:\WINDOWS\system32\cmd.exe - ping -n 3 x"),
            "ping -n 3 x"
        );
        assert_eq!(titled("vim - notes.txt"), "vim - notes.txt");
    }

    /// Ctrl+C (0x03) must interrupt console programs, even when climinal itself was started with
    /// Ctrl+C ignored (that attribute is inherited by child processes).
    #[test]
    fn ctrl_c_interrupts_console_programs() {
        let cmd = ShellCommand::new("cmd.exe").arg("/k").arg("prompt $G");
        let mut s = Session::spawn_local(&cmd, "cmd", opts()).unwrap();
        assert!(wait_until(&mut s, |s| screen_text(s).contains('>')));
        // T2.1: an idle shell has nothing running (no close confirmation)...
        assert_eq!(s.running_programs(), Vec::<String>::new());
        s.send_input(b"ping -n 30 127.0.0.1\r");
        assert!(
            wait_until(&mut s, |s| screen_text(s).contains("Reply from")),
            "{}",
            screen_text(&s)
        );
        // ...a program started from it is reported...
        let running = s.running_programs();
        assert!(
            running.iter().any(|p| p.eq_ignore_ascii_case("ping.exe")),
            "{running:?}"
        );
        s.send_input(&[0x03]);
        s.send_input(b"echo after-%COMPUTERNAME:~0,0%int\r");
        assert!(
            wait_until(&mut s, |s| screen_text(s).contains("after-int")),
            "{}",
            screen_text(&s)
        );
        // ...and gone once it ends.
        assert!(wait_until(&mut s, |s| s.running_programs().is_empty()));
    }

    #[test]
    fn interactive_input_resize_and_title() {
        let cmd = ShellCommand::new("cmd.exe").arg("/k").arg("title my-shell");
        let mut s = Session::spawn_local(&cmd, "cmd", opts()).unwrap();
        // An elevated cmd.exe (as on CI machines) shows "Administrator:  my-shell".
        assert!(
            wait_until(&mut s, |s| s.title() == "my-shell"
                || s.title() == "Administrator:  my-shell"),
            "title {:?}",
            s.title()
        );
        assert_eq!(
            s.resize(TermSize::new(100, 30)),
            None,
            "first resize applies at once"
        );
        assert_eq!(s.term.lock().grid().columns(), 100);
        // A second change right after is held back, then applied once the interval has passed.
        let wait = s.resize(TermSize::new(90, 30)).expect("held back");
        assert!(wait <= RESIZE_INTERVAL);
        assert_eq!(s.term.lock().grid().columns(), 100);
        std::thread::sleep(wait);
        assert_eq!(s.resize(TermSize::new(90, 30)), None);
        assert_eq!(s.term.lock().grid().columns(), 90);
        s.send_input(b"echo typed-%COMPUTERNAME:~0,0%ok\r");
        assert!(
            wait_until(&mut s, |s| screen_text(s).contains("typed-ok")),
            "{}",
            screen_text(&s)
        );
        s.send_input(b"exit 5\r");
        assert!(
            wait_until(&mut s, |s| s.state == SessionState::Exited(Some(5))),
            "{:?}",
            s.state
        );
        // Input after exit is ignored, not an error.
        s.send_input(b"dir\r");
    }

    /// T1.4 acceptance with real programs: the bytes from `input.rs` drive bash, vim, less and
    /// htop in WSL. Run with `cargo test -- --ignored` (needs WSL with vim, less and htop).
    #[test]
    #[ignore = "needs WSL Ubuntu-24.04 with vim, less and htop"]
    fn wsl_programs_understand_encoded_keys() {
        use eframe::egui::{Key, Modifiers};
        const CTRL: Modifiers = Modifiers::CTRL;
        const NONE: Modifiers = Modifiers::NONE;

        let cmd = ShellCommand::new("wsl.exe")
            .arg("-d")
            .arg("Ubuntu-24.04")
            .arg("--cd")
            .arg("~")
            .arg("--")
            .arg("bash")
            .arg("--norc")
            .arg("--noprofile");
        let mut s = Session::spawn_local(&cmd, "wsl", opts()).unwrap();
        let key = |s: &Session, k: Key, m: Modifiers| {
            let mode = *s.term.lock().mode();
            s.send_input(&input::key_bytes(k, m, mode).unwrap());
        };
        let has = |s: &mut Session, text: &str| {
            let text = text.to_owned();
            let ok = wait_until(s, |s| screen_text(s).contains(&text));
            assert!(ok, "waiting for {text:?}:\n{}", screen_text(s));
        };
        let clear = |s: &mut Session| {
            s.send_input(b"clear\r");
            std::thread::sleep(Duration::from_millis(300));
        };

        s.send_input(b"export PS1='$ ' HISTFILE=/dev/null; echo ready-$((40+2))\r");
        has(&mut s, "ready-42");

        // bash: Ctrl+C interrupts, Ctrl+R searches history.
        clear(&mut s);
        s.send_input(b"sleep 60\r");
        std::thread::sleep(Duration::from_millis(500));
        key(&s, Key::C, CTRL);
        s.send_input(b"echo after-$((1+1))\r");
        has(&mut s, "after-2");
        key(&s, Key::R, CTRL);
        s.send_input(b"after");
        has(&mut s, "(reverse-i-search)`after': echo after-");
        key(&s, Key::C, CTRL);

        // vim: insert, arrows (application cursor mode), Esc, :wq.
        clear(&mut s);
        s.send_input(
            b"rm -f /tmp/climinal-t14.txt; vim -u DEFAULTS -i NONE /tmp/climinal-t14.txt\r",
        );
        has(&mut s, "climinal-t14.txt");
        s.send_input(b"ihello");
        key(&s, Key::ArrowLeft, NONE);
        key(&s, Key::ArrowLeft, NONE);
        s.send_input(b"X");
        key(&s, Key::Escape, NONE);
        s.send_input(b":wq");
        key(&s, Key::Enter, NONE);
        clear(&mut s);
        s.send_input(b"echo file=$(cat /tmp/climinal-t14.txt)\r");
        has(&mut s, "file=helXlo");

        // less: PageDown, End, q.
        clear(&mut s);
        s.send_input(b"seq 1 500 | less\r");
        has(&mut s, "\n23 ");
        key(&s, Key::PageDown, NONE);
        has(&mut s, "\n40 ");
        key(&s, Key::End, NONE);
        has(&mut s, "(END)");
        s.send_input(b"q");
        clear(&mut s);

        // htop: F1 opens help, any key returns, F10 quits.
        s.send_input(b"htop\r");
        has(&mut s, "F10Quit");
        key(&s, Key::F1, NONE);
        has(&mut s, "CPU usage bar:");
        s.send_input(b" ");
        has(&mut s, "F10Quit");
        key(&s, Key::F10, NONE);
        s.send_input(b"echo htop-$((2+3))\r");
        has(&mut s, "htop-5");

        // Ctrl+D at an empty prompt ends the shell.
        key(&s, Key::D, CTRL);
        assert!(
            wait_until(&mut s, |s| matches!(s.state, SessionState::Exited(_))),
            "{:?}\n{}",
            s.state,
            screen_text(&s)
        );
    }

    /// T1.8: raw parser throughput, without the PTY: 50 MB of 120-column lines (plain and
    /// coloured) fed through the session's sink in 64 KiB chunks, the reader thread's size.
    /// `cargo test --release parse_throughput -- --ignored --nocapture`
    #[test]
    #[ignore = "timing test, run in release"]
    fn parse_throughput() {
        use crate::transport::Sink;
        let (s, sink, _) = Session::for_test(TermSize::new(120, 40));
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut line = |colour: bool| {
            let mut l = String::with_capacity(160);
            if colour {
                l.push_str("\x1b[1;32m");
            }
            for _ in 0..119 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                l.push(char::from(b'!' + (seed % 94) as u8));
            }
            if colour {
                l.push_str("\x1b[0m");
            }
            l.push_str("\r\n");
            l
        };
        for colour in [false, true] {
            let chunk: String = (0..2000).map(|_| line(colour)).collect();
            let data = chunk.repeat(50_000_000 / chunk.len() + 1);
            let data = &data.as_bytes()[..50_000_000];
            let t = Instant::now();
            for part in data.chunks(64 * 1024) {
                sink.feed(part);
            }
            let took = t.elapsed();
            println!(
                "{} 50 MB: {took:?} ({:.0} MB/s)",
                if colour { "coloured" } else { "plain" },
                50.0 / took.as_secs_f64()
            );
        }
        assert!(s.term.lock().grid().history_size() > 0);
    }

    /// T1.8: the same 50 MB `cat` as the GUI benchmark, through ConPTY + parser but without the
    /// UI, to tell ConPTY's ceiling apart from ours. Needs `/tmp/climinal-50mb.txt` in WSL
    /// (`head -c 37500000 /dev/urandom | base64 -w 119`). Grid size: `CLIMINAL_FLOOD_SIZE=96x37`.
    #[test]
    #[ignore = "timing test, needs WSL and the 50 MB file"]
    fn wsl_flood_headless() {
        let cmd = ShellCommand::new("wsl.exe")
            .arg("-d")
            .arg("Ubuntu-24.04")
            .arg("--")
            .arg("bash")
            .arg("-c")
            .arg("sleep 2; cat /tmp/climinal-50mb.txt; echo flood-42");
        let mut options = opts();
        let (cols, rows) = std::env::var("CLIMINAL_FLOOD_SIZE")
            .ok()
            .and_then(|v| {
                v.split_once('x')
                    .map(|(c, r)| (c.parse().unwrap(), r.parse().unwrap()))
            })
            .unwrap_or((160, 45));
        options.size = TermSize::new(cols, rows);
        let mut s = Session::spawn_local(&cmd, "wsl", options).unwrap();
        // T11.4: with CLIMINAL_FLOOD_LOG=<file>, the flood is logged as well.
        let logging = std::env::var("CLIMINAL_FLOOD_LOG").ok();
        if let Some(path) = &logging {
            s.start_log(std::path::Path::new(path)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(1500));
        let t = Instant::now();
        let deadline = t + Duration::from_secs(300);
        while !screen_text(&s).contains("flood-42") && Instant::now() < deadline {
            s.poll_events();
            std::thread::sleep(Duration::from_millis(5));
        }
        let took = t.elapsed().saturating_sub(Duration::from_millis(500));
        println!(
            "headless 50 MB through ConPTY at {cols}x{rows}{}: ~{took:?} ({:.1} MB/s)",
            if logging.is_some() { ", logged" } else { "" },
            50.4 / took.as_secs_f64()
        );
        if let Some(path) = &logging {
            s.stop_log();
            std::thread::sleep(Duration::from_millis(1500));
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            println!("log file: {size} bytes");
        }
    }

    /// T1.7 acceptance: pasting indented code into vim with `autoindent` keeps the indentation
    /// as-is, because the paste is bracketed. The same paste without brackets (what a terminal
    /// without bracketed paste would send) shows vim's staircase indentation, so the check can fail.
    /// Run with `cargo test -- --ignored` (needs WSL with vim).
    #[test]
    #[ignore = "needs WSL Ubuntu-24.04 with vim"]
    fn wsl_vim_bracketed_paste_keeps_indentation() {
        let cmd = ShellCommand::new("wsl.exe")
            .arg("-d")
            .arg("Ubuntu-24.04")
            .arg("--cd")
            .arg("~")
            .arg("--")
            .arg("bash")
            .arg("--norc")
            .arg("--noprofile");
        let mut s = Session::spawn_local(&cmd, "wsl", opts()).unwrap();
        let has = |s: &mut Session, text: &str| {
            let text = text.to_owned();
            let ok = wait_until(s, |s| screen_text(s).contains(&text));
            assert!(ok, "waiting for {text:?}:\n{}", screen_text(s));
        };
        let code = "if x:\n    a\n    b\nend";
        s.send_input(b"export PS1='$ ' HISTFILE=/dev/null; printf 'if x:\\n    a\\n    b\\nend\\n' > /tmp/climinal-t17.exp; echo ready-42\r");
        has(&mut s, "ready-42");

        // (bracketed, expected result)
        for (bracketed, same) in [(false, false), (true, true)] {
            s.send_input(b"clear; rm -f /tmp/climinal-t17.txt; vim -u DEFAULTS -i NONE -c 'set autoindent' /tmp/climinal-t17.txt\r");
            assert!(wait_until(&mut s, |s| s
                .term
                .lock()
                .mode()
                .contains(TermMode::ALT_SCREEN)));
            if bracketed {
                assert!(
                    wait_until(&mut s, |s| s
                        .term
                        .lock()
                        .mode()
                        .contains(TermMode::BRACKETED_PASTE)),
                    "vim didn't turn on bracketed paste"
                );
            }
            std::thread::sleep(Duration::from_millis(300));
            s.send_input(b"i");
            let mut mode = *s.term.lock().mode();
            mode.set(TermMode::BRACKETED_PASTE, bracketed);
            s.send_input(&input::paste_bytes(code, mode));
            std::thread::sleep(Duration::from_millis(300));
            s.send_input(b"\x1b:wq\r");
            assert!(wait_until(&mut s, |s| !s
                .term
                .lock()
                .mode()
                .contains(TermMode::ALT_SCREEN)));
            s.send_input(b"clear; cmp -s /tmp/climinal-t17.exp /tmp/climinal-t17.txt && echo SAME-2 || echo DIFF-4\r");
            has(&mut s, if same { "SAME-2" } else { "DIFF-4" });
        }
        s.send_input(b"exit\r");
    }

    /// T1.6 acceptance with real programs: htop and tmux react to the encoder's mouse reports.
    /// Run with `cargo test -- --ignored` (needs WSL with htop and tmux).
    #[test]
    #[ignore = "needs WSL Ubuntu-24.04 with htop and tmux"]
    fn wsl_programs_understand_mouse_reports() {
        use crate::terminal::input::{MouseAction, MouseButton, mouse_report};
        use alacritty_terminal::term::TermMode;
        use eframe::egui::Modifiers;

        let wsl = |args: &[&str]| {
            let mut cmd = ShellCommand::new("wsl.exe")
                .arg("-d")
                .arg("Ubuntu-24.04")
                .arg("--");
            for a in args {
                cmd = cmd.arg(*a);
            }
            cmd
        };
        let click = |s: &Session, col: usize, row: usize| {
            let mode = *s.term.lock().mode();
            for action in [MouseAction::Press, MouseAction::Release] {
                let bytes =
                    mouse_report(MouseButton::Left, action, col, row, Modifiers::NONE, mode);
                s.send_input(&bytes.expect("program has mouse reporting on"));
            }
        };
        let mouse_on = |s: &Session| s.term.lock().mode().intersects(TermMode::MOUSE_MODE);

        // htop: clicking "Setup" in the function-key bar opens the setup screen.
        let mut s = Session::spawn_local(&wsl(&["htop"]), "htop", opts()).unwrap();
        assert!(wait_until(&mut s, |s| screen_text(s).contains("F2Setup")
            && mouse_on(s)));
        let bar = screen_text(&s).lines().last().unwrap().to_owned();
        let col = bar.find("Setup").unwrap() + 1;
        click(&s, col, 23);
        assert!(
            wait_until(&mut s, |s| screen_text(s).contains("Categories")),
            "{}",
            screen_text(&s)
        );
        s.shutdown();

        // tmux with mouse on: clicking the left pane makes it active, so typing lands there.
        let tmux = [
            "tmux",
            "-L",
            "climinal-test",
            "-f",
            "/dev/null",
            "new-session",
            "\\;",
            "set",
            "-g",
            "mouse",
            "on",
            "\\;",
            "split-window",
            "-h",
        ];
        let mut s = Session::spawn_local(&wsl(&tmux), "tmux", opts()).unwrap();
        assert!(wait_until(&mut s, |s| screen_text(s).contains('│') && mouse_on(s)));
        std::thread::sleep(Duration::from_millis(500));
        click(&s, 10, 5);
        std::thread::sleep(Duration::from_millis(300));
        s.send_input(b"echo left-2\r");
        let in_left_pane = |s: &Session| {
            screen_text(s)
                .lines()
                .any(|l| l.find("left-2").is_some_and(|c| c < 39) && !l.starts_with("echo"))
        };
        let ok = wait_until(&mut s, in_left_pane);
        let _ = std::process::Command::new("wsl.exe")
            .args([
                "-d",
                "Ubuntu-24.04",
                "--",
                "tmux",
                "-L",
                "climinal-test",
                "kill-server",
            ])
            .status();
        assert!(ok, "{}", screen_text(&s));
    }
}
