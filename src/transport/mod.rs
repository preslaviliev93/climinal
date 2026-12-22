//! Byte pipes between a terminal and whatever runs behind it (local PTY, SSH, Telnet).
//! The UI never knows which one it talks to. See docs/ARCHITECTURE.md → "Core abstraction".

pub mod forward;
pub mod known_hosts;
pub mod local;
pub mod probe;
pub mod shells;
pub mod ssh;
pub mod ssh_auth;
pub mod telnet;
pub mod telnet_proto;

use std::sync::{Arc, Mutex};

use anyhow::Result;
use zeroize::Zeroizing;

/// Terminal size in cells, plus the cell size in pixels (some programs use it for images/mouse).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermSize {
    pub cols: u16,
    pub rows: u16,
    pub cell_width: u16,
    pub cell_height: u16,
}

impl TermSize {
    pub const fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols,
            rows,
            cell_width: 0,
            cell_height: 0,
        }
    }
}

impl Default for TermSize {
    fn default() -> Self {
        Self::new(80, 24)
    }
}

/// Splits `host`, `host:port`, `[v6]:port` or a bare IPv6 address; `default_port` when none.
pub fn parse_host_port(text: &str, default_port: u16) -> Result<(String, u16), String> {
    let (host, port) = if let Some(inner) = text.strip_prefix('[') {
        let (host, after) = inner
            .split_once(']')
            .ok_or("Missing ']' after an IPv6 address")?;
        match after {
            "" => (host, None),
            p => (
                host,
                Some(p.strip_prefix(':').ok_or("Expected :port after ']'")?),
            ),
        }
    } else if text.matches(':').count() > 1 {
        (text, None) // a bare IPv6 address
    } else {
        match text.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (text, None),
        }
    };
    if host.is_empty() {
        return Err("The host name is empty".into());
    }
    let port = match port {
        None => default_port,
        Some(p) => p
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| format!("\"{p}\" isn't a port number (1-65535)"))?,
    };
    Ok((host.to_owned(), port))
}

/// `host`, `[v6]`, plus `:port` when it isn't `default_port`.
pub fn host_label(host: &str, port: u16, default_port: u16) -> String {
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    if port == default_port {
        host
    } else {
        format!("{host}:{port}")
    }
}

/// How a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEnd {
    /// The process exited (local) or the remote shell closed, with its exit code if known.
    Exited(Option<u32>),
    /// The connection or PTY failed.
    Error(String),
}

/// Receives everything a transport produces. Called from background threads, never the UI thread.
pub trait Sink: Send + Sync + 'static {
    /// Output bytes, in order.
    fn feed(&self, data: &[u8]);
    /// Called exactly once, after the last `feed`.
    fn closed(&self, end: SessionEnd);
    /// A remote transport finished connecting and logging in (local ones start connected).
    /// Comes again after each successful reconnect.
    fn connected(&self) {}
    /// A remote transport lost its connection and waits to reconnect: by itself at
    /// `retry_at`, or when asked ([`Transport::reconnect`]). Followed by [`Sink::reconnecting`],
    /// or by [`Sink::closed`] if the session is closed meanwhile.
    fn disconnected(&self, _why: String, _retry_at: Option<std::time::Instant>) {}
    /// A reconnect attempt started.
    fn reconnecting(&self) {}
    /// The transport needs the user to decide or answer something (host key, password).
    fn prompt(&self, _prompt: Prompt) {}
}

/// A question for the user from a transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompt {
    Login(Arc<AuthPrompt>),
    HostKey(Arc<HostKeyPrompt>),
}

/// The answer channel of a prompt: the first answer counts; dropping it unanswered is a "no".
struct Reply<T>(Mutex<Option<tokio::sync::oneshot::Sender<T>>>);

impl<T> Reply<T> {
    fn new() -> (Self, tokio::sync::oneshot::Receiver<T>) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        (Self(Mutex::new(Some(tx))), rx)
    }

    fn send(&self, value: T) {
        let tx = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tx) = tx {
            let _ = tx.send(value);
        }
    }
}

/// An SSH server key that isn't saved, or differs from the saved one.
pub struct HostKeyPrompt {
    /// `host` or `host:port`.
    pub host: String,
    /// e.g. `ssh-ed25519`.
    pub key_type: String,
    /// `SHA256:…`, as `ssh-keygen -l` shows it.
    pub fingerprint: String,
    /// Set when a different key is saved for the host: where.
    pub changed: Option<SavedKey>,
    /// Key types saved for this host, when only other types are (the server may have
    /// switched key type).
    pub other_types: Vec<String>,
    reply: Reply<HostKeyDecision>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedKey {
    pub file: std::path::PathBuf,
    pub line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyDecision {
    Reject,
    AcceptOnce,
    /// Trust and save it (replacing the old key if it changed).
    AcceptAndSave,
}

impl HostKeyPrompt {
    pub fn new(
        host: String,
        key_type: String,
        fingerprint: String,
        changed: Option<SavedKey>,
        other_types: Vec<String>,
    ) -> (Arc<Self>, tokio::sync::oneshot::Receiver<HostKeyDecision>) {
        let (reply, rx) = Reply::new();
        let prompt = Self {
            host,
            key_type,
            fingerprint,
            changed,
            other_types,
            reply,
        };
        (Arc::new(prompt), rx)
    }

    pub fn answer(&self, decision: HostKeyDecision) {
        self.reply.send(decision);
    }
}

impl std::fmt::Debug for HostKeyPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostKeyPrompt")
            .field("host", &self.host)
            .field("fingerprint", &self.fingerprint)
            .field("changed", &self.changed)
            .finish_non_exhaustive()
    }
}

impl PartialEq for HostKeyPrompt {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for HostKeyPrompt {}

/// The user's answers to a prompt (one per field), or `None` if they cancelled.
pub type Answers = Option<Vec<Zeroizing<String>>>;

/// Questions a transport asks the user while logging in. The UI shows them in a dialog and
/// calls [`AuthPrompt::answer`] once; dropping the prompt unanswered counts as cancel.
pub struct AuthPrompt {
    /// Dialog title, e.g. "Password for root@server".
    pub title: String,
    /// Extra text from the server (keyboard-interactive), may be empty.
    pub instructions: String,
    pub fields: Vec<PromptField>,
    /// Why we ask again ("Wrong password"), if this is a retry.
    pub error: Option<String>,
    /// The labels of the OK and cancel buttons.
    pub buttons: [&'static str; 2],
    reply: Reply<Answers>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptField {
    pub label: String,
    /// Show what is typed (a user name), or mask it (a password).
    pub echo: bool,
}

impl AuthPrompt {
    /// A prompt and the receiver its answer arrives on (`None` inside: cancelled).
    pub fn new(
        title: String,
        instructions: String,
        fields: Vec<PromptField>,
        error: Option<String>,
        buttons: [&'static str; 2],
    ) -> (Arc<Self>, tokio::sync::oneshot::Receiver<Answers>) {
        let (reply, rx) = Reply::new();
        let prompt = Self {
            title,
            instructions,
            fields,
            error,
            buttons,
            reply,
        };
        (Arc::new(prompt), rx)
    }

    /// One answer per field, or `None` to cancel. Only the first call counts.
    pub fn answer(&self, answers: Answers) {
        self.reply.send(answers);
    }
}

impl std::fmt::Debug for AuthPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthPrompt")
            .field("title", &self.title)
            .field("fields", &self.fields)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// Prompts are compared by identity (each one is a separate question).
impl PartialEq for AuthPrompt {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for AuthPrompt {}

/// A running connection. All methods return quickly: none of them blocks on I/O.
pub trait Transport: Send + Sync {
    /// Sends user input (already encoded as terminal bytes).
    fn write(&self, data: &[u8]) -> Result<()>;
    /// Tells the PTY/remote side the new size.
    fn resize(&self, size: TermSize) -> Result<()>;
    /// Closes the connection / kills the process. Idempotent.
    fn shutdown(&self);
    /// True if the other side repaints its whole screen from the top after every resize, keeping
    /// its content at the top when rows are added (ConPTY does). The emulator then must not pull
    /// scrollback into the new rows, or the repaint overwrites those lines (T1.5).
    fn repaints_on_resize(&self) -> bool {
        false
    }
    /// Programs running in the session besides the shell itself (local: the shell's child
    /// processes), for the "close a running session?" confirmation. Empty if idle or unknown.
    fn running_programs(&self) -> Vec<String> {
        Vec::new()
    }
    /// Reconnects now, if the transport is waiting to (see [`Sink::disconnected`]).
    fn reconnect(&self) {}
    /// SSH: the logged-in connection, for more channels (SFTP). `None` otherwise, or while
    /// connecting or disconnected.
    fn ssh_connection(&self) -> Option<ssh::Connection> {
        None
    }
    /// SSH: the session's port forwards (T11.1). `None` for other transports.
    fn tunnels(&self) -> Option<forward::Tunnels> {
        None
    }
    /// SSH: switches, adds or removes a forward.
    fn tunnel(&self, _cmd: forward::TunnelCommand) {}
}

#[cfg(test)]
pub mod test_sink {
    //! A sink that records everything, for tests.

    use std::sync::{Arc, Condvar, Mutex};
    use std::time::Duration;

    use super::{SessionEnd, Sink};

    #[derive(Default)]
    pub struct Recorded {
        pub output: Vec<u8>,
        pub end: Option<SessionEnd>,
        pub connected: bool,
        /// How many times the transport connected (1 + successful reconnects).
        pub connects: usize,
        /// Every lost connection: why, and whether a retry was scheduled.
        pub disconnects: Vec<(String, bool)>,
        pub reconnects: usize,
        /// Prompts not yet taken by the test.
        pub prompts: Vec<super::Prompt>,
    }

    #[derive(Default, Clone)]
    pub struct RecordingSink(Arc<(Mutex<Recorded>, Condvar)>);

    impl RecordingSink {
        pub fn output_text(&self) -> String {
            String::from_utf8_lossy(&self.0.0.lock().unwrap().output).into_owned()
        }

        /// Waits until `pred` holds or the timeout passes; returns whether it held.
        pub fn wait_for(&self, timeout: Duration, pred: impl Fn(&Recorded) -> bool) -> bool {
            let (lock, cv) = &*self.0;
            let guard = lock.lock().unwrap();
            let (guard, _) = cv.wait_timeout_while(guard, timeout, |r| !pred(r)).unwrap();
            pred(&guard)
        }

        pub fn end(&self) -> Option<SessionEnd> {
            self.0.0.lock().unwrap().end.clone()
        }

        /// Looks at what was recorded so far.
        pub fn with<T>(&self, f: impl FnOnce(&Recorded) -> T) -> T {
            f(&self.0.0.lock().unwrap())
        }

        /// Waits for the next prompt.
        pub fn next_prompt(&self, timeout: Duration) -> Option<super::Prompt> {
            self.wait_for(timeout, |r| !r.prompts.is_empty() || r.end.is_some());
            let mut r = self.0.0.lock().unwrap();
            (!r.prompts.is_empty()).then(|| r.prompts.remove(0))
        }
    }

    /// A transport that records what is written to it.
    #[derive(Default)]
    pub struct RecordingTransport {
        pub written: Mutex<Vec<u8>>,
    }

    impl RecordingTransport {
        /// Everything written so far, cleared.
        pub fn take(&self) -> Vec<u8> {
            std::mem::take(&mut *self.written.lock().unwrap())
        }
    }

    impl super::Transport for RecordingTransport {
        fn write(&self, data: &[u8]) -> anyhow::Result<()> {
            self.written.lock().unwrap().extend_from_slice(data);
            Ok(())
        }
        fn resize(&self, _: super::TermSize) -> anyhow::Result<()> {
            Ok(())
        }
        fn shutdown(&self) {}
    }

    impl Sink for RecordingSink {
        fn feed(&self, data: &[u8]) {
            self.0.0.lock().unwrap().output.extend_from_slice(data);
            self.0.1.notify_all();
        }
        fn closed(&self, end: SessionEnd) {
            self.0.0.lock().unwrap().end = Some(end);
            self.0.1.notify_all();
        }
        fn connected(&self) {
            let mut r = self.0.0.lock().unwrap();
            r.connected = true;
            r.connects += 1;
            self.0.1.notify_all();
        }
        fn disconnected(&self, why: String, retry_at: Option<std::time::Instant>) {
            let mut r = self.0.0.lock().unwrap();
            r.connected = false;
            r.disconnects.push((why, retry_at.is_some()));
            self.0.1.notify_all();
        }
        fn reconnecting(&self) {
            self.0.0.lock().unwrap().reconnects += 1;
            self.0.1.notify_all();
        }
        fn prompt(&self, prompt: super::Prompt) {
            self.0.0.lock().unwrap().prompts.push(prompt);
            self.0.1.notify_all();
        }
    }
}
