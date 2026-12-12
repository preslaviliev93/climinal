//! Telnet sessions: a TCP connection with the Telnet protocol's in-band commands (RFC 854)
//! parsed out of the byte stream, and a few options negotiated: ECHO and SGA (character at a
//! time, the server echoes), TTYPE (`xterm-256color`), NAWS (the window size, sent again on
//! every resize) and BINARY when the server offers it. Everything else is refused.
//!
//! Telnet is unencrypted: passwords typed into it cross the network in clear text.
//!
//! [`TelnetTransport`] keeps the [`Transport`] contract like the SSH one: input, resizes and
//! shutdown are queued to a task on the shared runtime, which owns the socket.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::ssh::reconnect_delay;
use super::{SessionEnd, Sink, TermSize, Transport};
use crate::runtime::TaskScope;

/// How long to wait for the TCP connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The protocol itself lives in `telnet_proto` (shared with the `telnet` console command).
use super::telnet_proto::{Encoder, Negotiation, Parser};
#[cfg(test)]
use super::telnet_proto::{Event, MAX_SUB, TTYPE_IS, TTYPE_SEND, cmd, opt};

/// Where to connect: `host:port`, and a user name for later auto-login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelnetTarget {
    pub host: String,
    pub port: u16,
}

impl TelnetTarget {
    /// Parses `telnet://host[:port][/]`, `host`, `host:port`, `[v6]:port`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let text = text.strip_prefix("telnet://").unwrap_or(text);
        let text = text.strip_suffix('/').unwrap_or(text);
        if text.is_empty() {
            return Err("Enter a host, e.g. telnet://router or telnet://router:2323".into());
        }
        if text.chars().any(char::is_whitespace) {
            return Err("A host can't contain spaces".into());
        }
        // A user name in the address is accepted and ignored (servers ask for it).
        let rest = text.rsplit_once('@').map_or(text, |(_, r)| r);
        let (host, port) = super::parse_host_port(rest, 23)?;
        Ok(Self { host, port })
    }

    /// `host`, plus `:port` when it isn't 23.
    pub fn label(&self) -> String {
        super::host_label(&self.host, self.port, 23)
    }
}

enum Command {
    Input(Vec<u8>),
    Resize(TermSize),
    Reconnect,
    Close,
}

/// How Telnet sessions behave (from the settings).
#[derive(Debug, Clone)]
pub struct TelnetOptions {
    /// Reconnect by itself, with growing delays, after the connection drops.
    pub auto_reconnect: bool,
    /// Answer the device's login prompts (a bookmark's user name and saved password).
    pub login: TelnetLogin,
}

/// What to type at a device's `login:` and `Password:` prompts. Empty = type nothing.
#[derive(Clone, Default)]
pub struct TelnetLogin {
    pub user: String,
    pub password: Option<Arc<Zeroizing<String>>>,
    /// How the login prompt ends (lowercase); empty = the usual ones.
    pub user_prompts: Vec<String>,
    /// How the password prompt ends (lowercase); empty = the usual ones.
    pub password_prompts: Vec<String>,
}

/// `"Login: | User :"` → `["login:", "user:"]`: the prompt endings a bookmark gives.
pub fn prompt_list(text: Option<&str>) -> Vec<String> {
    text.unwrap_or_default()
        .split('|')
        .map(|p| normalize_prompt(&p.to_lowercase()))
        .filter(|p| !p.is_empty())
        .collect()
}

/// Lowercase text, trimmed, with no space before a colon (`User Name :` → `user name:`).
fn normalize_prompt(text: &str) -> String {
    let mut s = text.trim().to_owned();
    while s.contains(" :") {
        s = s.replace(" :", ":");
    }
    s
}

impl std::fmt::Debug for TelnetLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelnetLogin")
            .field("user", &self.user)
            .field("password", &self.password.is_some())
            .field("user_prompts", &self.user_prompts)
            .field("password_prompts", &self.password_prompts)
            .finish()
    }
}

/// How long after connecting the login prompts are answered.
const AUTO_LOGIN_FOR: Duration = Duration::from_secs(60);

/// Watches what the device sends for its login prompts and answers each once per connection.
/// A rejected password is not sent again: the user types it.
struct AutoLogin<'a> {
    login: &'a TelnetLogin,
    /// The end of what arrived since the last answer, lowercased.
    tail: String,
    user_sent: bool,
    password_sent: bool,
    until: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum Typed {
    User,
    Password,
}

impl<'a> AutoLogin<'a> {
    fn new(login: &'a TelnetLogin) -> Self {
        Self {
            login,
            tail: String::new(),
            user_sent: false,
            password_sent: false,
            until: Instant::now() + AUTO_LOGIN_FOR,
        }
    }

    fn waiting(&self) -> bool {
        // After the password, a shell may print "Last login:": nothing more is typed then.
        let user = !self.login.user.is_empty() && !self.user_sent;
        !self.password_sent
            && (user || self.login.password.is_some())
            && Instant::now() < self.until
    }

    /// What to type (with Enter) after `data` arrived, if it ended with a login prompt.
    fn answer(&mut self, data: &[u8]) -> Option<(Typed, Zeroizing<Vec<u8>>)> {
        if !self.waiting() {
            return None;
        }
        self.tail
            .push_str(&String::from_utf8_lossy(data).to_lowercase());
        if self.tail.len() > 256 {
            let cut = self.tail.ceil_char_boundary(self.tail.len() - 128);
            self.tail.drain(..cut);
        }
        let prompt = normalize_prompt(&self.tail);
        let asks = |custom: &[String], usual: &[&str]| match custom.is_empty() {
            true => usual.iter().any(|w| prompt.ends_with(w)),
            false => custom.iter().any(|w| prompt.ends_with(w.as_str())),
        };
        let typed = if !self.user_sent
            && !self.login.user.is_empty()
            && asks(
                &self.login.user_prompts,
                &["login:", "username:", "user name:", "user:"],
            ) {
            self.user_sent = true;
            (Typed::User, self.login.user.as_bytes().to_vec())
        } else {
            let password = self
                .login
                .password
                .as_ref()
                .filter(|_| asks(&self.login.password_prompts, &["password:", "passcode:"]))?;
            self.password_sent = true;
            (Typed::Password, password.as_bytes().to_vec())
        };
        self.tail.clear();
        let mut bytes = Zeroizing::new(typed.1);
        // Enter, like the keyboard sends it (the encoder makes it CR LF).
        bytes.push(b'\r');
        Some((typed.0, bytes))
    }
}

pub struct TelnetTransport {
    commands: mpsc::UnboundedSender<Command>,
}

impl TelnetTransport {
    /// Starts connecting in `scope` (the session's tasks) and returns at once.
    pub fn start(
        target: TelnetTarget,
        options: TelnetOptions,
        size: TermSize,
        sink: Arc<dyn Sink>,
        scope: &TaskScope,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        scope.spawn("telnet", async move {
            let end = run(&target, &options, size, &sink, rx).await;
            match &end {
                SessionEnd::Error(e) => {
                    tracing::info!(target = %target.label(), error = %e, "telnet session failed");
                    sink.feed(format!("\r\n\x1b[31m{e}\x1b[0m\r\n").as_bytes());
                }
                SessionEnd::Exited(_) => {
                    tracing::info!(target = %target.label(), "telnet session ended");
                }
            }
            sink.closed(end);
        });
        Self { commands: tx }
    }
}

impl Transport for TelnetTransport {
    fn write(&self, data: &[u8]) -> Result<()> {
        self.commands
            .send(Command::Input(data.to_vec()))
            .map_err(|_| anyhow::anyhow!("the connection is closed"))
    }

    fn resize(&self, size: TermSize) -> Result<()> {
        self.commands
            .send(Command::Resize(size))
            .map_err(|_| anyhow::anyhow!("the connection is closed"))
    }

    fn shutdown(&self) {
        let _ = self.commands.send(Command::Close);
    }

    fn reconnect(&self) {
        let _ = self.commands.send(Command::Reconnect);
    }
}

fn info(sink: &Arc<dyn Sink>, text: &str) {
    sink.feed(format!("\x1b[2m{text}\x1b[0m\r\n").as_bytes());
}

/// How one connection ended.
enum Outcome {
    /// The session is over: the server closed the connection, or the tab was closed.
    End(SessionEnd),
    /// The network failed (refused, unreachable, timed out, reset): worth reconnecting.
    Lost(String),
}

/// The whole life of a session, reconnecting as needed; returns how it ended.
async fn run(
    target: &TelnetTarget,
    options: &TelnetOptions,
    size: TermSize,
    sink: &Arc<dyn Sink>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) -> SessionEnd {
    let label = target.label();
    info(
        sink,
        &format!("Connecting to {label} (Telnet, unencrypted)…"),
    );
    let mut size = size;
    let mut ever_connected = false;
    let mut attempt = 0;
    loop {
        let mut connected = false;
        let outcome = connect_once(
            target,
            &options.login,
            &mut size,
            sink,
            &mut commands,
            &mut connected,
        )
        .await;
        ever_connected |= connected;
        let why = match outcome {
            Outcome::End(end) => return end,
            Outcome::Lost(why) if !ever_connected => return SessionEnd::Error(why),
            Outcome::Lost(why) => why,
        };
        if connected {
            attempt = 0;
        }
        attempt += 1;
        let retry_at = options
            .auto_reconnect
            .then(|| Instant::now() + reconnect_delay(attempt));
        tracing::info!(target = %label, reason = %why, attempt, auto = options.auto_reconnect, "telnet connection lost");
        sink.feed(format!("\r\n\x1b[31m{why}\x1b[0m\r\n").as_bytes());
        sink.disconnected(why, retry_at);
        if !wait_to_reconnect(retry_at, &mut commands, &mut size).await {
            return SessionEnd::Exited(None);
        }
        sink.reconnecting();
        info(sink, &format!("Reconnecting to {label}…"));
    }
}

/// Waits until `retry_at` or a reconnect request; `false` when the session is closed.
async fn wait_to_reconnect(
    retry_at: Option<Instant>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    size: &mut TermSize,
) -> bool {
    let timer = async {
        match retry_at {
            Some(at) => tokio::time::sleep_until(at.into()).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(timer);
    loop {
        tokio::select! {
            () = &mut timer => return true,
            command = commands.recv() => match command {
                Some(Command::Reconnect) => return true,
                Some(Command::Resize(s)) => *size = s,
                Some(Command::Input(_)) => {}
                Some(Command::Close) | None => return false,
            },
        }
    }
}

/// Why a connection that closed before the server sent a byte failed.
fn silent_close(label: &str) -> String {
    format!(
        "Connection closed by {label} before it sent anything. \
         Is this a Telnet port? (Telnet is usually port 23.)"
    )
}

fn lost(label: &str, e: &std::io::Error) -> String {
    format!("Connection to {label} lost: {e}")
}

/// Connects and passes bytes both ways until something ends it.
async fn connect_once(
    target: &TelnetTarget,
    login: &TelnetLogin,
    size: &mut TermSize,
    sink: &Arc<dyn Sink>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    connected: &mut bool,
) -> Outcome {
    let label = target.label();
    let address = (target.host.as_str(), target.port);
    let stream = tokio::select! {
        result = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)) => match result {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => return Outcome::Lost(format!("Cannot connect to {label}: {e}")),
            Err(_) => return Outcome::Lost(format!("Timed out connecting to {label}")),
        },
        // Closing the tab while connecting.
        () = closed(commands) => return Outcome::End(SessionEnd::Exited(None)),
    };
    let _ = stream.set_nodelay(true);
    *connected = true;
    tracing::info!(target = %label, "telnet connected");
    sink.connected();
    let (mut reader, mut writer) = stream.into_split();
    let mut negotiation = Negotiation::new(size.cols, size.rows);
    let mut encoder = Encoder::default();
    let mut parser = Parser::default();
    let mut out = Vec::new();
    negotiation.start(&mut out);
    if let Err(e) = writer.write_all(&out).await {
        return Outcome::Lost(lost(&label, &e));
    }
    let mut buf = vec![0u8; 16 * 1024];
    let mut data = Vec::new();
    let mut events = Vec::new();
    // Whether the server sent anything: one that closes without a byte is rarely Telnet.
    let mut heard = false;
    let mut auto_login = AutoLogin::new(login);
    loop {
        out.clear();
        tokio::select! {
            read = reader.read(&mut buf) => match read {
                Ok(0) if heard => {
                    info(sink, &format!("\r\nConnection closed by {label}."));
                    return Outcome::End(SessionEnd::Exited(None));
                }
                // Nothing ever came: rarely a Telnet server (an HTTPS port waits for a TLS
                // handshake, then hangs up). An error, so the tab keeps saying so.
                Ok(0) => return Outcome::End(SessionEnd::Error(silent_close(&label))),
                Ok(n) => {
                    heard = true;
                    parser.feed(&buf[..n], &mut data, &mut events);
                    for event in events.drain(..) {
                        tracing::trace!(?event, "telnet option");
                        negotiation.handle(event, &mut out);
                    }
                    if !data.is_empty() {
                        sink.feed(&data);
                        if let Some((typed, bytes)) = auto_login.answer(&data) {
                            // Never the password itself.
                            tracing::info!(target = %label, ?typed, "telnet auto-login");
                            encoder.encode(&bytes, negotiation.binary_out(), &mut out);
                        }
                        data.clear();
                    }
                }
                Err(e) => return Outcome::Lost(lost(&label, &e)),
            },
            command = commands.recv() => match command {
                Some(Command::Input(bytes)) => {
                    encoder.encode(&bytes, negotiation.binary_out(), &mut out);
                }
                Some(Command::Resize(s)) => {
                    *size = s;
                    negotiation.resize(s.cols, s.rows, &mut out);
                }
                Some(Command::Reconnect) => {}
                Some(Command::Close) | None => {
                    let _ = writer.shutdown().await;
                    return Outcome::End(SessionEnd::Exited(None));
                }
            },
        }
        if !out.is_empty()
            && let Err(e) = writer.write_all(&out).await
        {
            return Outcome::Lost(lost(&label, &e));
        }
    }
}

/// Resolves when the session is closed (other commands are dropped: nothing is connected yet).
async fn closed(commands: &mut mpsc::UnboundedReceiver<Command>) {
    loop {
        match commands.recv().await {
            Some(Command::Close) | None => return,
            Some(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::cmd::*;
    use super::opt::*;
    use super::*;
    use crate::transport::test_sink::RecordingSink;

    fn parse_all(input: &[u8]) -> (Vec<u8>, Vec<Event>) {
        let mut p = Parser::default();
        let (mut data, mut events) = (Vec::new(), Vec::new());
        p.feed(input, &mut data, &mut events);
        (data, events)
    }

    /// A stream with data, every kind of command, an escaped 0xFF, CR NUL, and a
    /// subnegotiation with an escaped IAC.
    const STREAM: &[u8] = &[
        b'h', b'i', IAC, WILL, ECHO, IAC, IAC, b'\r', 0, b'x', IAC, DO, NAWS, IAC, 241, // NOP
        IAC, SB, TTYPE, TTYPE_SEND, IAC, SE, b'\r', b'\n', IAC, SB, 99, 1, IAC, IAC, 2, IAC, SE,
        IAC, WONT, 7, IAC, DONT, 8, b'!',
    ];

    #[test]
    fn parses_data_and_commands() {
        let (data, events) = parse_all(STREAM);
        assert_eq!(data, b"hi\xff\rx\r\n!");
        assert_eq!(
            events,
            [
                Event::Will(ECHO),
                Event::Do(NAWS),
                Event::Sub(TTYPE, vec![TTYPE_SEND]),
                Event::Sub(99, vec![1, IAC, 2]),
                Event::Wont(7),
                Event::Dont(8),
            ]
        );
    }

    #[test]
    fn sequences_split_across_reads() {
        let whole = parse_all(STREAM);
        // Every split point, and one byte at a time.
        for cut in 0..=STREAM.len() {
            let mut p = Parser::default();
            let (mut data, mut events) = (Vec::new(), Vec::new());
            p.feed(&STREAM[..cut], &mut data, &mut events);
            p.feed(&STREAM[cut..], &mut data, &mut events);
            assert_eq!((data, events), whole, "cut at {cut}");
        }
        let mut p = Parser::default();
        let (mut data, mut events) = (Vec::new(), Vec::new());
        for b in STREAM {
            p.feed(std::slice::from_ref(b), &mut data, &mut events);
        }
        assert_eq!((data, events), whole);
    }

    #[test]
    fn malformed_and_oversized_subnegotiations() {
        // A subnegotiation the server never ends with IAC SE: the next command ends it.
        let (data, events) = parse_all(&[IAC, SB, TTYPE, 1, IAC, WILL, ECHO, b'a']);
        assert_eq!(data, b"a");
        assert_eq!(events, [Event::Will(ECHO)]);
        // A huge one is cut, not stored whole.
        let mut big = vec![IAC, SB, 42];
        big.extend(std::iter::repeat_n(7, 100_000));
        big.extend([IAC, SE, b'z']);
        let (data, events) = parse_all(&big);
        assert_eq!(data, b"z");
        match &events[..] {
            [Event::Sub(42, d)] => assert_eq!(d.len(), MAX_SUB),
            other => panic!("{other:?}"),
        }
    }

    fn replies(n: &mut Negotiation, events: &[Event]) -> Vec<u8> {
        let mut out = Vec::new();
        for e in events {
            n.handle(e.clone(), &mut out);
        }
        out
    }

    #[test]
    fn negotiates_like_a_terminal() {
        let mut n = Negotiation::new(80, 24);
        let mut out = Vec::new();
        n.start(&mut out);
        assert_eq!(
            out,
            [
                IAC, WILL, NAWS, IAC, WILL, TTYPE, IAC, WILL, SGA, IAC, DO, ECHO, IAC, DO, SGA
            ]
        );
        // Answers to our requests need no reply, except the window size once NAWS is on.
        let out = replies(
            &mut n,
            &[
                Event::Will(ECHO),
                Event::Will(SGA),
                Event::Do(SGA),
                Event::Do(NAWS),
            ],
        );
        assert_eq!(out, [IAC, SB, NAWS, 0, 80, 0, 24, IAC, SE]);
        assert!(n.remote_echo());
        // Repeats change nothing and get no reply (no negotiation loops).
        assert!(replies(&mut n, &[Event::Will(ECHO), Event::Do(SGA)]).is_empty());
        // Terminal type.
        let out = replies(
            &mut n,
            &[Event::Do(TTYPE), Event::Sub(TTYPE, vec![TTYPE_SEND])],
        );
        let mut want = vec![IAC, SB, TTYPE, TTYPE_IS];
        want.extend_from_slice(b"xterm-256color");
        want.extend([IAC, SE]);
        assert_eq!(out, want);
        // Unsupported options are refused; the server asking us to echo too.
        let out = replies(&mut n, &[Event::Will(42), Event::Do(ECHO), Event::Do(39)]);
        assert_eq!(out, [IAC, DONT, 42, IAC, WONT, ECHO, IAC, WONT, 39]);
        // Binary when offered; then Enter is sent as is.
        assert!(!n.binary_out());
        let out = replies(&mut n, &[Event::Do(BINARY), Event::Will(BINARY)]);
        assert_eq!(out, [IAC, WILL, BINARY, IAC, DO, BINARY]);
        assert!(n.binary_out());
        // The server turns echo off (password prompt on some devices) and on again.
        let out = replies(&mut n, &[Event::Wont(ECHO)]);
        assert_eq!(out, [IAC, DONT, ECHO]);
        assert!(!n.remote_echo());
        let out = replies(&mut n, &[Event::Will(ECHO)]);
        assert_eq!(out, [IAC, DO, ECHO]);
        // Resizes are sent while NAWS is on; 255 is escaped; not after DONT NAWS.
        let mut out = Vec::new();
        n.resize(255, 300, &mut out);
        assert_eq!(out, [IAC, SB, NAWS, 0, IAC, IAC, 1, 44, IAC, SE]);
        let out = replies(&mut n, &[Event::Dont(NAWS)]);
        assert_eq!(out, [IAC, WONT, NAWS]);
        let mut out = Vec::new();
        n.resize(100, 40, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn a_server_refusing_everything() {
        let mut n = Negotiation::new(80, 24);
        n.start(&mut Vec::new());
        let out = replies(
            &mut n,
            &[
                Event::Dont(NAWS),
                Event::Dont(TTYPE),
                Event::Dont(SGA),
                Event::Wont(ECHO),
                Event::Wont(SGA),
            ],
        );
        assert!(out.is_empty(), "refusals of our requests need no reply");
        assert!(!n.remote_echo());
        let mut out = Vec::new();
        n.resize(100, 40, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn encodes_input() {
        let mut e = Encoder::default();
        let mut out = Vec::new();
        e.encode(b"ls\r", false, &mut out);
        e.encode(b"\xff\r\n", false, &mut out);
        assert_eq!(out, b"ls\r\n\xff\xff\r\n");
        // CR and LF arriving separately: still one newline.
        let mut out = Vec::new();
        e.encode(b"a\r", false, &mut out);
        e.encode(b"\nb\n", false, &mut out);
        assert_eq!(out, b"a\r\nb\n");
        // Binary: as typed (0xFF still escaped).
        let mut out = Vec::new();
        e.encode(b"x\r\xff", true, &mut out);
        assert_eq!(out, b"x\r\xff\xff");
    }

    #[test]
    fn parses_targets() {
        let t = TelnetTarget::parse("telnet://router").unwrap();
        assert_eq!(
            (t.host.as_str(), t.port, t.label()),
            ("router", 23, "router".to_owned())
        );
        let t = TelnetTarget::parse(" admin@10.0.0.1:2323/ ").unwrap();
        assert_eq!((t.host.as_str(), t.port), ("10.0.0.1", 2323));
        assert_eq!(t.label(), "10.0.0.1:2323");
        let t = TelnetTarget::parse("telnet://[::1]:2323").unwrap();
        assert_eq!(t.label(), "[::1]:2323");
        for bad in ["", "telnet://", "a b", "host:0", "host:x", "[::1"] {
            assert!(TelnetTarget::parse(bad).is_err(), "{bad}");
        }
    }

    /// A Telnet server for the tests: negotiates like busybox telnetd, sends a prompt, and
    /// reports everything the client sends.
    fn start_server() -> (
        u16,
        std::sync::mpsc::Receiver<Vec<u8>>,
        tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    ) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        crate::runtime::handle().spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (mut socket, _) = listener.accept().await.unwrap();
            socket
                .write_all(&[
                    IAC, DO, TTYPE, IAC, DO, NAWS, IAC, WILL, ECHO, IAC, WILL, SGA,
                ])
                .await
                .unwrap();
            socket
                .write_all(&[IAC, SB, TTYPE, TTYPE_SEND, IAC, SE])
                .await
                .unwrap();
            socket.write_all(b"\r\nlogin: ").await.unwrap();
            let mut buf = [0u8; 4096];
            loop {
                tokio::select! {
                    n = socket.read(&mut buf) => match n {
                        Ok(0) | Err(_) => break,
                        Ok(n) => { let _ = seen_tx.send(buf[..n].to_vec()); }
                    },
                    send = send_rx.recv() => match send {
                        Some(bytes) if bytes.is_empty() => break, // close
                        Some(bytes) => socket.write_all(&bytes).await.unwrap(),
                        None => break,
                    },
                }
            }
        });
        (port, seen_rx, send_tx)
    }

    /// Collects what the server received until `want` is in it.
    fn received_until(seen: &std::sync::mpsc::Receiver<Vec<u8>>, all: &mut Vec<u8>, want: &[u8]) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !all.windows(want.len()).any(|w| w == want) {
            let left = deadline.saturating_duration_since(Instant::now());
            match seen.recv_timeout(left) {
                Ok(bytes) => all.extend(bytes),
                Err(_) => panic!("never received {want:?}; got {all:?}"),
            }
        }
    }

    #[test]
    fn session_against_a_server() {
        let (port, seen, server) = start_server();
        let sink = RecordingSink::default();
        let scope = TaskScope::new("telnet test");
        let target = TelnetTarget {
            host: "127.0.0.1".into(),
            port,
        };
        let t = TelnetTransport::start(
            target,
            TelnetOptions {
                auto_reconnect: false,
                login: TelnetLogin::default(),
            },
            TermSize::new(100, 30),
            Arc::new(sink.clone()),
            &scope,
        );
        assert!(sink.wait_for(Duration::from_secs(10), |r| r.connected));
        assert!(sink.wait_for(Duration::from_secs(10), |r| {
            String::from_utf8_lossy(&r.output).contains("login: ")
        }));
        let mut all = Vec::new();
        // Our requests, the window size, and the terminal type.
        received_until(&seen, &mut all, &[IAC, SB, NAWS, 0, 100, 0, 30, IAC, SE]);
        let mut ttype = vec![IAC, SB, TTYPE, TTYPE_IS];
        ttype.extend_from_slice(b"xterm-256color");
        ttype.extend([IAC, SE]);
        received_until(&seen, &mut all, &ttype);
        // Typing: Enter is CR LF, 0xFF escaped.
        t.write(b"root\r").unwrap();
        received_until(&seen, &mut all, b"root\r\n");
        t.write(&[0xFF]).unwrap();
        received_until(&seen, &mut all, &[IAC, IAC]);
        // Resizing sends the new size.
        t.resize(TermSize::new(120, 40)).unwrap();
        received_until(&seen, &mut all, &[IAC, SB, NAWS, 0, 120, 0, 40, IAC, SE]);
        // Output with commands in it reaches the terminal without them.
        server
            .send([b"ab".as_slice(), &[IAC, 241], b"cd\r\0e"].concat())
            .unwrap();
        assert!(sink.wait_for(Duration::from_secs(10), |r| {
            String::from_utf8_lossy(&r.output).contains("abcd\re")
        }));
        // The server closing the connection ends the session.
        server.send(Vec::new()).unwrap();
        assert!(sink.wait_for(Duration::from_secs(10), |r| r.end.is_some()));
        assert_eq!(sink.end(), Some(SessionEnd::Exited(None)));
        assert!(
            sink.output_text()
                .contains("Connection closed by 127.0.0.1:")
        );
    }

    #[test]
    fn auto_login_answers_prompts_once() {
        let login = TelnetLogin {
            user: "admin".into(),
            password: Some(Arc::new(Zeroizing::new("pw".into()))),
            ..Default::default()
        };
        let mut auto = AutoLogin::new(&login);
        assert_eq!(auto.answer(b"Welcome to the switch\r\n"), None);
        // A prompt split across reads, in any case.
        assert_eq!(auto.answer(b"\r\nUser"), None);
        let (typed, bytes) = auto.answer(b"name: ").unwrap();
        assert_eq!(
            (typed, bytes.as_slice()),
            (Typed::User, b"admin\r".as_slice())
        );
        let (typed, bytes) = auto.answer(b"\r\nPassword:").unwrap();
        assert_eq!(
            (typed, bytes.as_slice()),
            (Typed::Password, b"pw\r".as_slice())
        );
        // Wrong password, asked again: the user types it now.
        assert_eq!(auto.answer(b"\r\nLogin incorrect\r\nlogin: "), None);
        assert_eq!(auto.answer(b"Password: "), None);

        // Only a user name: typed once, and "Last login:" later is left alone.
        let user_only = TelnetLogin {
            user: "root".into(),
            password: None,
            ..Default::default()
        };
        let mut auto = AutoLogin::new(&user_only);
        assert!(auto.answer(b"pve login: ").is_some());
        assert_eq!(auto.answer(b"Last login:"), None);
        // Nothing to type: never answers.
        let none = TelnetLogin::default();
        assert_eq!(AutoLogin::new(&none).answer(b"login: "), None);
    }

    #[test]
    fn prompt_lists_are_normalised() {
        assert_eq!(
            prompt_list(Some(" Login: | User Name : |  | Operator>")),
            ["login:", "user name:", "operator>"]
        );
        assert!(prompt_list(None).is_empty());
        assert!(prompt_list(Some(" | ")).is_empty());
    }

    #[test]
    fn auto_login_understands_other_prompts() {
        let login = TelnetLogin {
            user: "admin".into(),
            password: Some(Arc::new(Zeroizing::new("pw".into()))),
            ..Default::default()
        };
        // A switch that writes "User Name :" and "Password :" with spaces.
        let mut auto = AutoLogin::new(&login);
        assert_eq!(auto.answer(b"User Name : ").unwrap().0, Typed::User);
        assert_eq!(auto.answer(b"Password : ").unwrap().0, Typed::Password);

        // A bookmark's own prompts replace the usual ones.
        let custom = TelnetLogin {
            user_prompts: prompt_list(Some("Operator>")),
            password_prompts: prompt_list(Some("Secret ?")),
            ..login.clone()
        };
        let mut auto = AutoLogin::new(&custom);
        assert_eq!(auto.answer(b"login: "), None);
        assert_eq!(auto.answer(b"\r\nOPERATOR> ").unwrap().0, Typed::User);
        assert_eq!(auto.answer(b"Password: "), None);
        let (typed, bytes) = auto.answer(b"\r\nSecret ?").unwrap();
        assert_eq!(
            (typed, bytes.as_slice()),
            (Typed::Password, b"pw\r".as_slice())
        );
    }

    #[test]
    fn session_logs_in_by_itself() {
        let (port, seen, server) = start_server();
        let sink = RecordingSink::default();
        let scope = TaskScope::new("telnet test");
        let target = TelnetTarget {
            host: "127.0.0.1".into(),
            port,
        };
        let _t = TelnetTransport::start(
            target,
            TelnetOptions {
                auto_reconnect: false,
                login: TelnetLogin {
                    user: "root".into(),
                    password: Some(Arc::new(Zeroizing::new("s3cret".into()))),
                    ..Default::default()
                },
            },
            TermSize::new(80, 24),
            Arc::new(sink.clone()),
            &scope,
        );
        let mut all = Vec::new();
        received_until(&seen, &mut all, b"root\r\n");
        server.send(b"\r\nPassword: ".to_vec()).unwrap();
        received_until(&seen, &mut all, b"s3cret\r\n");
        server.send(b"\r\n# ".to_vec()).unwrap();
        assert!(sink.wait_for(Duration::from_secs(10), |r| {
            String::from_utf8_lossy(&r.output).contains("# ")
        }));
        // The password reaches the server, never the screen.
        assert!(!sink.output_text().contains("s3cret"));
    }

    #[test]
    fn silent_server_gets_a_hint() {
        // Like a web server's TLS port: accepts, sends nothing, closes.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            // Read our option requests first: closing with unread data is a reset, not a close.
            socket
                .set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            let mut buf = [0u8; 256];
            let _ = std::io::Read::read(&mut socket, &mut buf);
            drop(socket);
        });
        let sink = RecordingSink::default();
        let scope = TaskScope::new("telnet test");
        let _t = TelnetTransport::start(
            TelnetTarget {
                host: "127.0.0.1".into(),
                port,
            },
            TelnetOptions {
                auto_reconnect: true,
                login: TelnetLogin::default(),
            },
            TermSize::new(80, 24),
            Arc::new(sink.clone()),
            &scope,
        );
        assert!(sink.wait_for(Duration::from_secs(10), |r| r.end.is_some()));
        // A failed session (it keeps its message), not a lost connection: no reconnecting to
        // a port that isn't Telnet.
        match sink.end() {
            Some(SessionEnd::Error(e)) => assert!(e.contains("before it sent anything"), "{e}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn connection_refused_is_an_error() {
        // A port nothing listens on.
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let sink = RecordingSink::default();
        let scope = TaskScope::new("telnet test");
        let _t = TelnetTransport::start(
            TelnetTarget {
                host: "127.0.0.1".into(),
                port,
            },
            TelnetOptions {
                auto_reconnect: true,
                login: TelnetLogin::default(),
            },
            TermSize::new(80, 24),
            Arc::new(sink.clone()),
            &scope,
        );
        assert!(sink.wait_for(Duration::from_secs(20), |r| r.end.is_some()));
        match sink.end() {
            Some(SessionEnd::Error(e)) => {
                assert!(e.starts_with("Cannot connect to 127.0.0.1:"), "{e}")
            }
            other => panic!("{other:?}"),
        }
    }

    /// A server whose first `resets` connections fail like a network does (TCP reset, not a
    /// clean close). Each connection says which it is and asks to log in; what the client sends on
    /// each comes back (as one buffer per connection).
    fn flaky_server(resets: usize) -> (u16, std::sync::mpsc::Receiver<Vec<u8>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen_tx, seen_rx) = std::sync::mpsc::channel();
        crate::runtime::handle().spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            for n in 0.. {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let greeting = format!("connection {n}\r\nlogin: ");
                socket.write_all(greeting.as_bytes()).await.unwrap();
                // Whatever arrives in the next moment (negotiation, then the user name).
                let mut got = Vec::new();
                let mut buf = [0u8; 512];
                let until = tokio::time::Instant::now() + Duration::from_millis(800);
                while let Ok(Ok(k)) = tokio::time::timeout_at(until, socket.read(&mut buf)).await {
                    if k == 0 {
                        break;
                    }
                    got.extend_from_slice(&buf[..k]);
                }
                let _ = seen_tx.send(got);
                if n < resets {
                    #[allow(deprecated)] // blocking on drop doesn't matter with a zero linger
                    socket.set_linger(Some(Duration::ZERO)).unwrap();
                    drop(socket);
                } else {
                    // Stays up until the client goes.
                    while matches!(socket.read(&mut buf).await, Ok(k) if k > 0) {}
                    return;
                }
            }
        });
        (port, seen_rx)
    }

    fn admin_login() -> TelnetLogin {
        TelnetLogin {
            user: "admin".into(),
            password: None,
            ..Default::default()
        }
    }

    #[test]
    fn reconnects_after_a_dropped_connection() {
        let (port, seen) = flaky_server(2);
        let sink = RecordingSink::default();
        let scope = TaskScope::new("telnet test");
        let _t = TelnetTransport::start(
            TelnetTarget {
                host: "127.0.0.1".into(),
                port,
            },
            TelnetOptions {
                auto_reconnect: true,
                login: admin_login(),
            },
            TermSize::new(80, 24),
            Arc::new(sink.clone()),
            &scope,
        );
        // Two resets, each followed by an automatic reconnect (1 s apart), like SSH.
        assert!(
            sink.wait_for(Duration::from_secs(20), |r| r.connects == 3),
            "{}",
            sink.output_text()
        );
        sink.with(|r| {
            assert_eq!(r.disconnects.len(), 2, "{:?}", r.disconnects);
            assert!(r.disconnects.iter().all(|(_, retry)| *retry));
            assert_eq!(r.reconnects, 2);
            assert!(r.end.is_none());
        });
        // (Connected is reported before the server's greeting arrives.)
        assert!(sink.wait_for(Duration::from_secs(10), |r| {
            String::from_utf8_lossy(&r.output).contains("connection 2")
        }));
        assert!(sink.output_text().contains("Reconnecting to"));
        // The user name is typed again on each new connection.
        for n in 0..3 {
            let got = seen.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(
                got.windows(7).any(|w| w == b"admin\r\n"),
                "connection {n}: {got:?}"
            );
        }
    }

    #[test]
    fn reconnect_by_hand_when_automatic_is_off() {
        let (port, _seen) = flaky_server(1);
        let sink = RecordingSink::default();
        let scope = TaskScope::new("telnet test");
        let t = TelnetTransport::start(
            TelnetTarget {
                host: "127.0.0.1".into(),
                port,
            },
            TelnetOptions {
                auto_reconnect: false,
                login: TelnetLogin::default(),
            },
            TermSize::new(80, 24),
            Arc::new(sink.clone()),
            &scope,
        );
        assert!(sink.wait_for(Duration::from_secs(10), |r| !r.disconnects.is_empty()));
        // No retry is scheduled: the tab waits (R reconnects).
        sink.with(|r| assert!(!r.disconnects[0].1));
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(sink.with(|r| r.connects), 1);
        t.reconnect();
        assert!(sink.wait_for(Duration::from_secs(10), |r| {
            r.connects == 2 && String::from_utf8_lossy(&r.output).contains("connection 1")
        }));
    }
}
