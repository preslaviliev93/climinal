//! The emulator side of a session: alacritty's `Term` + VT parser, fed by a transport.
//! See docs/ARCHITECTURE.md → "EventProxy" and "Core abstraction".

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use alacritty_terminal::Term;
use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Osc52};
use alacritty_terminal::vte::ansi::{CursorStyle, Processor};
use eframe::egui;

use crate::transport::{Prompt, SessionEnd, Sink, TermSize, Transport};

pub type SharedTerm = Arc<FairMutex<Term<EventProxy>>>;

/// Events for the UI thread, drained once per frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEvent {
    Title(String),
    ResetTitle,
    Bell,
    /// OSC 52 clipboard write from the program (only delivered if enabled in settings).
    ClipboardStore(String),
    /// A remote transport finished logging in.
    Connected,
    /// The connection dropped; a retry is due at the instant, if automatic.
    Disconnected(String, Option<std::time::Instant>),
    Reconnecting,
    /// The transport asks the user something (host key, password).
    Prompt(Prompt),
    /// The shell reported its folder (OSC 7).
    Cwd(String),
    Closed(SessionEnd),
}

/// Grid dimensions for `Term::new` / `Term::resize`.
#[derive(Debug, Clone, Copy)]
pub struct GridSize {
    pub cols: usize,
    pub lines: usize,
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.lines
    }
    fn screen_lines(&self) -> usize {
        self.lines
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

impl From<TermSize> for GridSize {
    fn from(s: TermSize) -> Self {
        Self {
            cols: usize::from(s.cols.max(1)),
            lines: usize::from(s.rows.max(1)),
        }
    }
}

/// Bytes the *terminal* must send back to the program (answers to queries like "where is the
/// cursor?"). The transport doesn't exist yet when the terminal is created, and ConPTY's very first
/// output is such a query, so replies are buffered until [`Responder::attach`].
#[derive(Default)]
pub struct Responder {
    inner: Mutex<ResponderState>,
}

#[derive(Default)]
struct ResponderState {
    transport: Option<Arc<dyn Transport>>,
    pending: Vec<u8>,
}

impl Responder {
    pub fn send(&self, bytes: &[u8]) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match &s.transport {
            Some(t) => {
                if let Err(e) = t.write(bytes) {
                    tracing::debug!("cannot send terminal reply: {e:#}");
                }
            }
            None => s.pending.extend_from_slice(bytes),
        }
    }

    pub fn attach(&self, transport: Arc<dyn Transport>) {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !s.pending.is_empty() {
            let _ = transport.write(&std::mem::take(&mut s.pending));
        }
        s.transport = Some(transport);
    }

    pub fn detach(&self) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .transport = None;
    }
}

/// Receives alacritty's events while the parser runs (on the reader thread).
pub struct EventProxy {
    responder: Arc<Responder>,
    events: mpsc::Sender<TermEvent>,
    /// OSC 52 writes reach the UI (the setting can change while the session runs).
    osc52: Arc<AtomicBool>,
}

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        let ui = match event {
            // Must go back to the program right away, or apps like vim/ConPTY wait forever.
            Event::PtyWrite(text) => {
                self.responder.send(text.as_bytes());
                return;
            }
            Event::Title(t) => TermEvent::Title(t),
            Event::ResetTitle => TermEvent::ResetTitle,
            Event::Bell => TermEvent::Bell,
            Event::ClipboardStore(_, text) if self.osc52.load(Ordering::Relaxed) => {
                TermEvent::ClipboardStore(text)
            }
            // Colour queries (OSC 10/11/4) and size queries get answered once rendering knows the
            // palette/cell size (T1.3); clipboard reads are never allowed (security).
            _ => return,
        };
        let _ = self.events.send(ui);
    }
}

/// Feeds transport output into the terminal. This is the transport's [`Sink`].
pub struct OutputSink {
    term: SharedTerm,
    parser: Mutex<Processor>,
    events: mpsc::Sender<TermEvent>,
    responder: Arc<Responder>,
    repaint: Option<egui::Context>,
    osc7: Mutex<super::osc7::Osc7Scanner>,
    /// When output last arrived.
    last_output: Mutex<Option<Instant>>,
    /// Goes up with every piece of output: the UI tells new output from old by it.
    output_seq: AtomicU64,
    /// The session log, while one is on (T11.4): every chunk is copied to its thread.
    log: Mutex<Option<Arc<super::log::LogWriter>>>,
}

impl Sink for OutputSink {
    fn feed(&self, data: &[u8]) {
        *self.last_output.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.output_seq.fetch_add(1, Ordering::Relaxed);
        if let Some(log) = self.log.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            log.feed(data);
        }
        let cwd = self
            .osc7
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .scan(data);
        if let Some(cwd) = cwd {
            let _ = self.events.send(TermEvent::Cwd(cwd));
        }
        {
            let mut parser = self.parser.lock().unwrap_or_else(|e| e.into_inner());
            let mut term = self.term.lock();
            parser.advance(&mut *term, data);
        }
        if let Some(ctx) = &self.repaint {
            ctx.request_repaint();
        }
    }

    fn closed(&self, end: SessionEnd) {
        self.responder.detach();
        self.send(TermEvent::Closed(end));
    }

    fn connected(&self) {
        self.send(TermEvent::Connected);
    }

    fn disconnected(&self, why: String, retry_at: Option<std::time::Instant>) {
        self.send(TermEvent::Disconnected(why, retry_at));
    }

    fn reconnecting(&self) {
        self.send(TermEvent::Reconnecting);
    }

    fn prompt(&self, prompt: Prompt) {
        self.send(TermEvent::Prompt(prompt));
    }
}

impl OutputSink {
    /// When output last arrived (`None`: never).
    pub fn last_output(&self) -> Option<Instant> {
        *self.last_output.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many pieces of output arrived so far.
    pub fn output_seq(&self) -> u64 {
        self.output_seq.load(Ordering::Relaxed)
    }

    /// Starts or ends the session log (dropping the old writer closes its file).
    pub fn set_log(&self, log: Option<Arc<super::log::LogWriter>>) {
        *self.log.lock().unwrap_or_else(|e| e.into_inner()) = log;
    }

    pub fn log_path(&self) -> Option<std::path::PathBuf> {
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|l| l.path().to_path_buf())
    }

    /// Queues an event for the UI thread and wakes it.
    fn send(&self, event: TermEvent) {
        let _ = self.events.send(event);
        if let Some(ctx) = &self.repaint {
            ctx.request_repaint();
        }
    }
}

/// Everything needed to start a session: the terminal, its sink (give it to the transport), the
/// responder (attach the transport once it exists) and the UI event receiver.
pub struct Emulator {
    pub term: SharedTerm,
    pub sink: Arc<OutputSink>,
    pub responder: Arc<Responder>,
    pub events: mpsc::Receiver<TermEvent>,
    /// Whether OSC 52 writes reach the UI; see [`TermConfig`].
    pub osc52: Arc<AtomicBool>,
}

/// The settings a running terminal follows, changeable at any time (see
/// `Session::configure`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermConfig {
    pub scrollback: usize,
    /// The cursor unless the program asks for another shape (DECSCUSR).
    pub cursor: CursorStyle,
    pub osc52_clipboard: bool,
}

/// alacritty's configuration for these settings.
pub fn alacritty_config(scrollback: usize, cursor: CursorStyle) -> Config {
    Config {
        scrolling_history: scrollback,
        default_cursor_style: cursor,
        // We never let programs read the clipboard; writing is opt-in and handled by the UI.
        osc52: Osc52::OnlyCopy,
        ..Config::default()
    }
}

/// Applies `config` to a running terminal.
pub fn configure(term: &SharedTerm, osc52: &AtomicBool, config: &TermConfig) {
    term.lock()
        .set_options(alacritty_config(config.scrollback, config.cursor));
    osc52.store(config.osc52_clipboard, Ordering::Relaxed);
}

pub struct EmulatorOptions {
    pub size: TermSize,
    pub scrollback: usize,
    pub osc52_clipboard: bool,
    pub repaint: Option<egui::Context>,
}

impl Emulator {
    pub fn new(opts: EmulatorOptions) -> Self {
        let (tx, rx) = mpsc::channel();
        let responder = Arc::new(Responder::default());
        let config = alacritty_config(opts.scrollback, CursorStyle::default());
        let osc52 = Arc::new(AtomicBool::new(opts.osc52_clipboard));
        let proxy = EventProxy {
            responder: Arc::clone(&responder),
            events: tx.clone(),
            osc52: Arc::clone(&osc52),
        };
        let term = Arc::new(FairMutex::new(Term::new(
            config,
            &GridSize::from(opts.size),
            proxy,
        )));
        let sink = Arc::new(OutputSink {
            term: Arc::clone(&term),
            parser: Mutex::new(Processor::new()),
            events: tx,
            responder: Arc::clone(&responder),
            repaint: opts.repaint,
            osc7: Mutex::default(),
            last_output: Mutex::default(),
            output_seq: AtomicU64::new(0),
            log: Mutex::default(),
        });
        Self {
            term,
            sink,
            responder,
            events: rx,
            osc52,
        }
    }
}

#[cfg(test)]
mod tests {
    use alacritty_terminal::index::{Column, Line, Point};
    use alacritty_terminal::vte::ansi::{Color, NamedColor};

    use super::*;

    /// Records everything written to it.
    #[derive(Default)]
    pub struct MockTransport(pub Mutex<Vec<u8>>);

    impl Transport for MockTransport {
        fn write(&self, data: &[u8]) -> anyhow::Result<()> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(())
        }
        fn resize(&self, _: TermSize) -> anyhow::Result<()> {
            Ok(())
        }
        fn shutdown(&self) {}
    }

    fn emulator() -> Emulator {
        Emulator::new(EmulatorOptions {
            size: TermSize::new(80, 24),
            scrollback: 1000,
            osc52_clipboard: false,
            repaint: None,
        })
    }

    #[test]
    fn colours_land_in_the_grid() {
        let emu = emulator();
        emu.sink.feed(b"\x1b[31mred\x1b[0m plain");
        let term = emu.term.lock();
        let grid = term.grid();
        let cell = &grid[Point::new(Line(0), Column(0))];
        assert_eq!(cell.c, 'r');
        assert_eq!(cell.fg, Color::Named(NamedColor::Red));
        let plain = &grid[Point::new(Line(0), Column(4))];
        assert_eq!(plain.c, 'p');
        assert_eq!(plain.fg, Color::Named(NamedColor::Foreground));
    }

    #[test]
    fn cursor_position_query_is_answered_through_the_transport() {
        let emu = emulator();
        let mock = Arc::new(MockTransport::default());
        emu.responder.attach(mock.clone());
        emu.sink.feed(b"ab\x1b[6n");
        assert_eq!(&*mock.0.lock().unwrap(), b"\x1b[1;3R");
    }

    #[test]
    fn replies_before_the_transport_exists_are_buffered() {
        let emu = emulator();
        emu.sink.feed(b"\x1b[6n"); // ConPTY's first output arrives before attach
        let mock = Arc::new(MockTransport::default());
        emu.responder.attach(mock.clone());
        assert_eq!(&*mock.0.lock().unwrap(), b"\x1b[1;1R");
    }

    #[test]
    fn title_and_bell_reach_the_ui() {
        let emu = emulator();
        emu.sink.feed(b"\x1b]0;my title\x07\x07");
        let events: Vec<_> = emu.events.try_iter().collect();
        assert!(
            events.contains(&TermEvent::Title("my title".into())),
            "{events:?}"
        );
        assert!(events.contains(&TermEvent::Bell), "{events:?}");
    }

    #[test]
    fn osc52_is_ignored_unless_enabled() {
        let emu = emulator();
        emu.sink.feed(b"\x1b]52;c;aGVsbG8=\x07");
        assert!(
            emu.events
                .try_iter()
                .all(|e| !matches!(e, TermEvent::ClipboardStore(_)))
        );

        let emu = Emulator::new(EmulatorOptions {
            osc52_clipboard: true,
            ..EmulatorOptions {
                size: TermSize::default(),
                scrollback: 0,
                osc52_clipboard: false,
                repaint: None,
            }
        });
        emu.sink.feed(b"\x1b]52;c;aGVsbG8=\x07");
        let events: Vec<_> = emu.events.try_iter().collect();
        assert!(
            events.contains(&TermEvent::ClipboardStore("hello".into())),
            "{events:?}"
        );

        // Turned off while running: ignored again.
        let off = TermConfig {
            scrollback: 0,
            cursor: CursorStyle::default(),
            osc52_clipboard: false,
        };
        configure(&emu.term, &emu.osc52, &off);
        emu.sink.feed(b"\x1b]52;c;aGVsbG8=\x07");
        assert!(
            emu.events
                .try_iter()
                .all(|e| !matches!(e, TermEvent::ClipboardStore(_)))
        );
    }

    #[test]
    fn a_running_terminal_takes_new_scrollback_and_cursor() {
        use alacritty_terminal::vte::ansi::CursorShape;
        let emu = emulator();
        for i in 0..200 {
            emu.sink.feed(format!("line {i}\r\n").as_bytes());
        }
        assert!(emu.term.lock().grid().history_size() > 100);
        let beam = CursorStyle {
            shape: CursorShape::Beam,
            blinking: true,
        };
        let config = TermConfig {
            scrollback: 50,
            cursor: beam,
            osc52_clipboard: false,
        };
        configure(&emu.term, &emu.osc52, &config);
        let term = emu.term.lock();
        assert_eq!(term.grid().history_size(), 50);
        assert_eq!(term.cursor_style(), beam);
        drop(term);
        // A program's own choice still wins.
        emu.sink.feed(b"\x1b[2 q");
        assert_eq!(emu.term.lock().cursor_style().shape, CursorShape::Block);
    }
}
