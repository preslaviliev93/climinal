//! SSH sessions (russh): connect, check the host key, log in (see [`ssh_auth`]), open a PTY
//! and a shell, then pass bytes both ways.
//!
//! [`SshTransport`] keeps the [`Transport`] contract (nothing blocks): input, resizes and
//! shutdown are queued to a task on the shared runtime, which owns the connection. Progress
//! and errors are written into the terminal, as other SSH clients do.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use russh::client;
use russh::keys::{HashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect, Pty};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::forward::{self, RemoteTargets, SshOpener, TunnelCommand, Tunnels};
use super::known_hosts::{HostKeyStatus, KnownHosts};
use super::ssh_auth::{self, AuthOptions};
use super::{
    HostKeyDecision, HostKeyPrompt, Prompt, SavedKey, SessionEnd, Sink, TermSize, Transport,
};
use crate::runtime::TaskScope;

/// How long to wait for the TCP connection and the SSH handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Where to connect: `user@host:port`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    pub user: String,
    pub host: String,
    pub port: u16,
}

impl SshTarget {
    /// Parses `user@host`, `user@host:port`, `host`, `ssh://user@host:port/`, and IPv6 hosts
    /// as `[::1]:22` or a bare `::1`. Without a user, `default_user` is used.
    pub fn parse(text: &str, default_user: &str) -> Result<Self, String> {
        let text = text.trim();
        let text = text.strip_prefix("ssh://").unwrap_or(text);
        let text = text.strip_suffix('/').unwrap_or(text);
        if text.is_empty() {
            return Err("Enter a host, e.g. user@server or user@server:2222".into());
        }
        if text.chars().any(char::is_whitespace) {
            return Err("A host can't contain spaces".into());
        }
        // The user may itself contain '@' (user@domain@host): the host follows the last one.
        let (user, rest) = match text.rsplit_once('@') {
            Some((u, r)) => (u.to_owned(), r),
            None => (default_user.to_owned(), text),
        };
        if user.is_empty() {
            return Err("The user name is empty".into());
        }
        let (host, port) = super::parse_host_port(rest, 22)?;
        Ok(Self { user, host, port })
    }

    /// `user@host`, plus `:port` when it isn't 22.
    pub fn label(&self) -> String {
        format!(
            "{}@{}",
            self.user,
            super::host_label(&self.host, self.port, 22)
        )
    }
}

/// The user name to use when none is given: the Windows account name, like OpenSSH does.
pub fn default_user() -> String {
    std::env::var("USERNAME")
        .ok()
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| "root".into())
}

enum Command {
    Input(Vec<u8>),
    Resize(TermSize),
    /// Reconnect now (when disconnected).
    Reconnect,
    /// Switch, add or remove a port forward (T11.1).
    Tunnel(TunnelCommand),
    Close,
}

/// How SSH sessions behave (from the settings).
#[derive(Debug, Clone)]
pub struct SshOptions {
    /// The `known_hosts` file host keys are checked against and saved to.
    pub known_hosts: PathBuf,
    /// How to log in.
    pub auth: AuthOptions,
    /// Once logged in, ping the server after this long without traffic; a ping unanswered for
    /// [`KEEPALIVE_MAX`] intervals means the connection is lost. `None`: never ping.
    pub keepalive: Option<Duration>,
    /// Reconnect by itself, with growing delays, after the connection drops.
    pub auto_reconnect: bool,
    /// Run the shell inside this tmux (or screen) session, created or attached on every
    /// login, so it outlives a dropped connection (T7.2). See [`persistent_shell_command`].
    pub remote_session: Option<String>,
    /// Port forwards started with every login (T11.1).
    pub forwards: Vec<forward::Forward>,
    /// Jump hosts on the way to the target, in order (ProxyJump, T11.2): the first is reached
    /// over TCP, each next one through a `direct-tcpip` channel of the one before, and the
    /// target through the last. Each logs in with its own options.
    pub jumps: Vec<Hop>,
}

/// One jump host (T11.2): its address and how to log in there.
#[derive(Debug, Clone)]
pub struct Hop {
    pub target: SshTarget,
    pub auth: AuthOptions,
}

/// A tmux/screen session name made safe for the server's shell: letters, digits, `-` and `_`.
pub fn remote_session_name(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// What a persistent shell runs: attach to (or create) tmux session `name`, else screen's,
/// else a plain login shell after a notice. Wrapped in `sh -c` so it works whatever the
/// user's login shell is (fish, csh, …). `name` must come from [`remote_session_name`].
pub fn persistent_shell_command(name: &str) -> String {
    format!(
        "exec sh -c 'if command -v tmux >/dev/null 2>&1; then exec tmux new -A -s {name}; \
         elif command -v screen >/dev/null 2>&1; then exec screen -xRR -S {name}; \
         else printf \"\\033[33mcliminal: neither tmux nor screen is installed here, so this \
         shell ends with the connection.\\033[0m\\n\"; exec \"${{SHELL:-/bin/sh}}\" -l; fi'"
    )
}

/// Keepalive intervals without an answer before the connection counts as lost (as OpenSSH's
/// `ServerAliveCountMax`).
pub const KEEPALIVE_MAX: usize = 3;

/// The wait before automatic reconnect attempt `attempt` (1, 2, …): 1 s, 2 s, 5 s, 10 s, 20 s,
/// then every 30 s.
pub fn reconnect_delay(attempt: u32) -> Duration {
    const STEPS: [u64; 6] = [1, 2, 5, 10, 20, 30];
    let i = usize::try_from(attempt.saturating_sub(1)).unwrap_or(usize::MAX);
    Duration::from_secs(STEPS[i.min(STEPS.len() - 1)])
}

/// The connection, once logged in: other channels (SFTP, SCP in M8) open on it.
pub type Connection = Arc<client::Handle<Client>>;

pub struct SshTransport {
    commands: mpsc::UnboundedSender<Command>,
    connection: Arc<Mutex<Option<Connection>>>,
    /// The port forwards and their state (shared with the tunnel manager).
    tunnels: Tunnels,
}

impl SshTransport {
    /// Starts connecting in `scope` (the session's tasks) and returns at once.
    pub fn start(
        target: SshTarget,
        options: SshOptions,
        size: TermSize,
        sink: Arc<dyn Sink>,
        scope: &TaskScope,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let connection = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&connection);
        let tunnels = Tunnels::new(options.forwards.clone());
        let forwards = tunnels.clone();
        scope.spawn("ssh", async move {
            let end = run(&target, &options, size, &sink, rx, &slot, &forwards).await;
            match &end {
                SessionEnd::Error(e) => {
                    tracing::info!(target = %target.label(), error = %e, "ssh session failed");
                    sink.feed(format!("\r\n\x1b[31m{e}\x1b[0m\r\n").as_bytes());
                }
                SessionEnd::Exited(code) => {
                    tracing::info!(target = %target.label(), ?code, "ssh session ended");
                }
            }
            sink.closed(end);
        });
        Self {
            commands: tx,
            connection,
            tunnels,
        }
    }

    /// The logged-in connection, for extra channels (SFTP/SCP). `None` while connecting or
    /// disconnected.
    pub fn connection(&self) -> Option<Connection> {
        self.connection
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Transport for SshTransport {
    fn ssh_connection(&self) -> Option<Connection> {
        self.connection()
    }
    fn tunnels(&self) -> Option<Tunnels> {
        Some(self.tunnels.clone())
    }
    fn tunnel(&self, cmd: TunnelCommand) {
        let _ = self.commands.send(Command::Tunnel(cmd));
    }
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

/// russh callbacks for one connection.
pub struct Client {
    sink: Arc<dyn Sink>,
    label: String,
    host: String,
    port: u16,
    known_hosts: KnownHosts,
    /// Why the server's key wasn't trusted, for the error message.
    rejected: Arc<Mutex<Option<String>>>,
    /// Set while the user is deciding about the host key (pauses the handshake timeout).
    asking: Arc<AtomicBool>,
    /// The remote forwards of this connection: where a `forwarded-tcpip` channel goes.
    remotes: RemoteTargets,
}

impl Client {
    fn reject(&self, why: String) -> bool {
        *self.rejected.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
        false
    }

    /// Checks the server's key against known_hosts, asking the user when it's new or changed.
    async fn trust(&self, key: &russh::keys::PublicKey) -> bool {
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let shown = if self.port == 22 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        };
        let status = match self.known_hosts.check(&self.host, self.port, key) {
            Ok(status) => status,
            Err(e) => {
                tracing::warn!("{e:#}");
                info(
                    &self.sink,
                    &format!("Cannot read the known hosts file: {e:#}"),
                );
                HostKeyStatus::Unknown {
                    other_types: Vec::new(),
                }
            }
        };
        let file = self.known_hosts.path().to_path_buf();
        let (changed, other_types) = match status {
            HostKeyStatus::Known => {
                tracing::info!(target = %self.label, %fingerprint, "host key matches known_hosts");
                return true;
            }
            HostKeyStatus::Revoked { line } => {
                return self.reject(format!(
                    "The host key of {shown} is marked revoked in {} (line {line}): not connecting",
                    file.display()
                ));
            }
            HostKeyStatus::Changed { line } => (Some(SavedKey { file, line }), Vec::new()),
            HostKeyStatus::Unknown { other_types } => (None, other_types),
        };
        tracing::info!(target = %self.label, %fingerprint, changed = changed.is_some(), "asking about the host key");
        let key_type = key.algorithm().to_string();
        let was_changed = changed.is_some();
        let (prompt, decision) = HostKeyPrompt::new(
            shown.clone(),
            key_type,
            fingerprint.clone(),
            changed,
            other_types,
        );
        self.sink.prompt(Prompt::HostKey(prompt));
        self.asking.store(true, Ordering::SeqCst);
        let decision = decision.await.unwrap_or(HostKeyDecision::Reject);
        self.asking.store(false, Ordering::SeqCst);
        match decision {
            HostKeyDecision::Reject => {
                self.reject(format!("Host key of {shown} not trusted: not connected"))
            }
            HostKeyDecision::AcceptOnce => {
                tracing::info!(target = %self.label, %fingerprint, "host key accepted once");
                true
            }
            HostKeyDecision::AcceptAndSave => {
                match self
                    .known_hosts
                    .save(&self.host, self.port, key, was_changed)
                {
                    Ok(()) => {
                        tracing::info!(target = %self.label, %fingerprint, "host key saved");
                        info(&self.sink, &format!("Saved the host key of {shown}."));
                    }
                    Err(e) => {
                        tracing::warn!("cannot save the host key: {e:#}");
                        info(&self.sink, &format!("Cannot save the host key: {e:#}"));
                    }
                }
                true
            }
        }
    }
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(self.trust(&key.public_key()).await)
    }

    async fn auth_banner(
        &mut self,
        banner: &str,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        self.sink.feed(crlf(banner).as_bytes());
        Ok(())
    }

    /// A connection to a remote forward's port on the server: carried to its target here.
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        originator_address: &str,
        originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        match self.remotes.lookup(connected_address, connected_port) {
            Some((host, port, stats)) => {
                tracing::debug!(
                    target = %self.label,
                    from = %format!("{originator_address}:{originator_port}"),
                    to = %format!("{host}:{port}"),
                    "remote forward connection"
                );
                reply.accept().await;
                tokio::spawn(forward::serve_forwarded(
                    channel.into_stream(),
                    host,
                    port,
                    stats,
                ));
            }
            None => {
                tracing::info!(target = %self.label, connected_port, "forwarded channel for no forward of ours");
                reply
                    .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                    .await;
            }
        }
        Ok(())
    }
}

/// Bare `\n` → `\r\n`, for text shown in the terminal.
fn crlf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn info(sink: &Arc<dyn Sink>, text: &str) {
    sink.feed(format!("\x1b[2m{text}\x1b[0m\r\n").as_bytes());
}

/// The connection's slot in [`SshTransport`].
type Slot = Mutex<Option<Connection>>;

/// The whole life of a session, reconnecting as needed; returns how it ended.
async fn run(
    target: &SshTarget,
    options: &SshOptions,
    size: TermSize,
    sink: &Arc<dyn Sink>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    slot: &Slot,
    tunnels: &Tunnels,
) -> SessionEnd {
    let label = target.label();
    let route = jump_route(options);
    info(sink, &format!("Connecting to {label}{route}…"));
    let mut size = size;
    let mut ever_connected = false;
    let mut attempt = 0;
    loop {
        let mut connected = false;
        let outcome = connect_once(
            target,
            options,
            &mut size,
            sink,
            &mut commands,
            slot,
            &mut connected,
            tunnels,
        )
        .await;
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        ever_connected |= connected;
        let why = match outcome {
            Outcome::End(end) => return end,
            // A first connection that fails is an error, as in other clients.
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
        tracing::info!(target = %label, reason = %why, attempt, auto = options.auto_reconnect, "ssh connection lost");
        sink.feed(format!("\r\n\x1b[31m{why}\x1b[0m\r\n").as_bytes());
        sink.disconnected(why, retry_at);
        if !wait_to_reconnect(retry_at, &mut commands, &mut size, tunnels).await {
            return SessionEnd::Exited(None);
        }
        sink.reconnecting();
        info(sink, &format!("Reconnecting to {label}{route}…"));
    }
}

/// " through a → b" for the terminal's connecting line, or "" without jump hosts.
fn jump_route(options: &SshOptions) -> String {
    if options.jumps.is_empty() {
        return String::new();
    }
    let hops: Vec<String> = options.jumps.iter().map(|h| h.target.label()).collect();
    format!(" through {}", hops.join(" → "))
}

/// Waits until `retry_at` or a reconnect request; `false` when the session is closed.
async fn wait_to_reconnect(
    retry_at: Option<Instant>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    size: &mut TermSize,
    tunnels: &Tunnels,
) -> bool {
    // Forwards switched while disconnected are noted; they start with the next login.
    let idle = (RemoteTargets::default(), CancellationToken::new());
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
                // Nothing to type into while disconnected.
                Some(Command::Input(_)) => {}
                Some(Command::Tunnel(cmd)) => {
                    tunnels.apply::<SshOpener>(cmd, None, &idle.0, &idle.1);
                }
                Some(Command::Close) | None => return false,
            },
        }
    }
}

/// How one connection ended.
enum Outcome {
    /// The session is over: the shell exited, the tab closed, the login or host key was
    /// refused.
    End(SessionEnd),
    /// The network failed (refused, unreachable, timed out, dropped): worth reconnecting.
    Lost(String),
}

/// Errors that come from the network rather than from the server's answers.
fn is_network(e: &russh::Error) -> bool {
    matches!(
        e,
        russh::Error::IO(_)
            | russh::Error::Disconnect
            | russh::Error::HUP
            | russh::Error::ConnectionTimeout
            | russh::Error::KeepaliveTimeout
            | russh::Error::InactivityTimeout
            | russh::Error::SendError
            | russh::Error::Elapsed(_)
    )
}

/// Connects, logs in and runs the shell until something ends it.
#[allow(clippy::too_many_arguments)] // the run loop's state, shared across reconnects
async fn connect_once(
    target: &SshTarget,
    options: &SshOptions,
    size: &mut TermSize,
    sink: &Arc<dyn Sink>,
    commands: &mut mpsc::UnboundedReceiver<Command>,
    slot: &Slot,
    connected: &mut bool,
    tunnels: &Tunnels,
) -> Outcome {
    let label = target.label();
    let remotes = RemoteTargets::default();
    // The jump hosts first, each reached through the one before, then the target through the
    // last of them. Their connections live as long as this one (`hops` is dropped with it).
    let mut hops: Vec<client::Handle<Client>> = Vec::new();
    for hop in &options.jumps {
        let via = hops.last();
        let remotes = RemoteTargets::default();
        match login(
            &hop.target,
            &hop.auth,
            via,
            options,
            sink,
            remotes,
            Role::Jump,
        )
        .await
        {
            Ok(h) => hops.push(h),
            Err(outcome) => return outcome,
        }
    }
    let via = hops.last();
    let handle = login(
        target,
        &options.auth,
        via,
        options,
        sink,
        remotes.clone(),
        Role::Target,
    );
    let handle = match handle.await {
        Ok(h) => h,
        Err(outcome) => return outcome,
    };
    let channel = match open_shell(&handle, *size, options.remote_session.as_deref()).await {
        Ok(c) => c,
        Err(e) => {
            let why = format!("Cannot start a shell on {label}: {e}");
            return if is_network(&e) {
                Outcome::Lost(why)
            } else {
                Outcome::End(SessionEnd::Error(why))
            };
        }
    };
    tracing::info!(target = %label, "ssh session started");
    let handle = Arc::new(handle);
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&handle));
    *connected = true;
    sink.connected();
    // The port forwards live as long as this connection: the guard stops them with it.
    let forwards = ForwardGuard {
        tunnels,
        token: CancellationToken::new(),
    };
    let opener = SshOpener(Arc::clone(&handle));
    tunnels.start_all(&opener, &remotes, &forwards.token);
    if !tunnels.is_empty() {
        let report = tunnels.clone();
        let sink_for = Arc::clone(sink);
        let token = forwards.token.clone();
        tokio::spawn(async move {
            // Give the listeners a moment, then say in the terminal what failed.
            tokio::select! {
                () = token.cancelled() => {}
                () = tokio::time::sleep(Duration::from_millis(400)) => {
                    for p in report.problems() {
                        info(&sink_for, &format!("Port forward {p}"));
                    }
                }
            }
        });
    }

    let (mut reader, writer) = channel.split();
    let mut exit_status = None;
    let mut exit_signal = None;
    // Keepalive: after a quiet interval, ping the server; a ping unanswered for
    // KEEPALIVE_MAX intervals means the connection is gone.
    let every = options.keepalive.unwrap_or(Duration::from_secs(3600));
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + every, every);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (pong_tx, mut pongs) = mpsc::unbounded_channel::<()>();
    let mut last_heard = Instant::now();
    let mut ping_since: Option<Instant> = None;
    let dead_after = every * u32::try_from(KEEPALIVE_MAX).unwrap_or(3);
    loop {
        tokio::select! {
            _ = ticks.tick(), if options.keepalive.is_some() => {
                match ping_since {
                    Some(since) if since.elapsed() >= dead_after => {
                        tracing::info!(target = %label, "no answer to keepalives");
                        return Outcome::Lost(format!(
                            "Connection to {label} lost (no answer for {} s)",
                            dead_after.as_secs()
                        ));
                    }
                    Some(_) => {}
                    None if last_heard.elapsed() >= every => {
                        ping_since = Some(Instant::now());
                        let (handle, pong) = (Arc::clone(&handle), pong_tx.clone());
                        tokio::spawn(async move {
                            if handle.send_ping().await.is_ok() {
                                let _ = pong.send(());
                            }
                        });
                    }
                    None => {}
                }
            }
            Some(()) = pongs.recv() => {
                ping_since = None;
                last_heard = Instant::now();
            }
            msg = reader.wait() => match msg {
                Some(ChannelMsg::Data { data }) => {
                    last_heard = Instant::now();
                    sink.feed(&data);
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => sink.feed(&data),
                Some(ChannelMsg::ExitStatus { exit_status: code }) => exit_status = Some(code),
                Some(ChannelMsg::ExitSignal { signal_name, .. }) => exit_signal = Some(signal_name),
                Some(ChannelMsg::Close) | None => break,
                Some(_) => {}
            },
            command = commands.recv() => match command {
                Some(Command::Input(bytes)) => {
                    if writer.data_bytes(bytes).await.is_err() {
                        break;
                    }
                }
                Some(Command::Resize(s)) => {
                    *size = s;
                    let _ = writer
                        .window_change(
                            u32::from(s.cols),
                            u32::from(s.rows),
                            u32::from(s.cols) * u32::from(s.cell_width),
                            u32::from(s.rows) * u32::from(s.cell_height),
                        )
                        .await;
                }
                Some(Command::Reconnect) => {}
                Some(Command::Tunnel(cmd)) => {
                    tunnels.apply(cmd, Some(&opener), &remotes, &forwards.token);
                }
                Some(Command::Close) | None => {
                    let _ = writer.close().await;
                    let _ = handle
                        .disconnect(Disconnect::ByApplication, "", "en")
                        .await;
                    return Outcome::End(SessionEnd::Exited(None));
                }
            },
        }
    }
    match (exit_status, exit_signal) {
        (Some(code), _) => Outcome::End(SessionEnd::Exited(Some(code))),
        (None, Some(signal)) => Outcome::End(SessionEnd::Error(format!(
            "The remote shell was killed ({signal:?})"
        ))),
        // The channel closed without an exit status: a clean logout on some servers, a
        // dropped connection (or unanswered keepalives) on others.
        (None, None) if handle.is_closed() => Outcome::Lost(format!("Connection to {label} lost")),
        (None, None) => Outcome::End(SessionEnd::Exited(None)),
    }
}

/// Stops a connection's forwards when it ends, however it ends.
struct ForwardGuard<'a> {
    tunnels: &'a Tunnels,
    token: CancellationToken,
}

impl Drop for ForwardGuard<'_> {
    fn drop(&mut self) {
        self.token.cancel();
        self.tunnels.stop_all("connection lost");
    }
}

/// Whose connection `login` makes: the error messages name a jump host as such.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Target,
    Jump,
}

impl Role {
    /// "" or "jump host ", before the address.
    fn who(self) -> &'static str {
        match self {
            Self::Target => "",
            Self::Jump => "jump host ",
        }
    }
}

/// Connects to `target` (over TCP, or through a `direct-tcpip` channel of `via`), checks its
/// host key and logs in. `Err` is how the session ends (or loses its connection).
async fn login(
    target: &SshTarget,
    auth: &AuthOptions,
    via: Option<&client::Handle<Client>>,
    options: &SshOptions,
    sink: &Arc<dyn Sink>,
    remotes: RemoteTargets,
    role: Role,
) -> Result<client::Handle<Client>, Outcome> {
    let who = role.who();
    // Keepalives are ours (see the shell loop): russh's would also run during the handshake,
    // and break it while the user reads the host key question.
    let config = Arc::new(client::Config::default());
    let rejected = Arc::new(Mutex::new(None));
    let asking = Arc::new(AtomicBool::new(false));
    let client = Client {
        sink: Arc::clone(sink),
        label: target.label(),
        host: target.host.clone(),
        port: target.port,
        known_hosts: KnownHosts::new(&options.known_hosts),
        rejected: Arc::clone(&rejected),
        asking: Arc::clone(&asking),
        remotes,
    };
    let no_answer = || {
        Outcome::Lost(format!(
            "Cannot connect to {who}{}:{}: no answer within {} s",
            target.host,
            target.port,
            CONNECT_TIMEOUT.as_secs()
        ))
    };
    let result = match via {
        None => {
            let address = (target.host.as_str(), target.port);
            let connecting = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address));
            let stream = match connecting.await {
                Ok(Ok(s)) => s,
                Ok(Err(e)) => {
                    return Err(Outcome::Lost(connect_error(
                        target,
                        role,
                        &russh::Error::IO(e),
                    )));
                }
                Err(_) => return Err(no_answer()),
            };
            let _ = stream.set_nodelay(true);
            handshake(config, stream, client, &asking).await
        }
        Some(jump) => {
            let opening = jump.channel_open_direct_tcpip(
                target.host.clone(),
                u32::from(target.port),
                "127.0.0.1",
                0,
            );
            let channel = match tokio::time::timeout(CONNECT_TIMEOUT, opening).await {
                Ok(Ok(c)) => c,
                Ok(Err(e)) => {
                    return Err(Outcome::Lost(format!(
                        "Cannot connect to {who}{}:{} through the jump host: {}",
                        target.host,
                        target.port,
                        through_error(&e)
                    )));
                }
                Err(_) => return Err(no_answer()),
            };
            handshake(config, channel.into_stream(), client, &asking).await
        }
    };
    let mut handle = match result {
        None => return Err(no_answer()),
        Some(Ok(h)) => h,
        Some(Err(e)) => {
            if let Some(why) = rejected.lock().unwrap_or_else(|e| e.into_inner()).take() {
                return Err(Outcome::End(SessionEnd::Error(why)));
            }
            let why = connect_error(target, role, &e);
            return Err(if is_network(&e) {
                Outcome::Lost(why)
            } else {
                Outcome::End(SessionEnd::Error(why))
            });
        }
    };
    if let Err(e) = ssh_auth::authenticate(&mut handle, target, auth, sink).await {
        let e = match role {
            Role::Target => e,
            Role::Jump => format!("Jump host {}: {e}", target.label()),
        };
        return Err(Outcome::End(SessionEnd::Error(e)));
    }
    Ok(handle)
}

/// The SSH handshake with the connect time limit, not counting time the user spends on the
/// host key question. `None`: no answer in time.
async fn handshake<S>(
    config: Arc<client::Config>,
    stream: S,
    client: Client,
    asking: &AtomicBool,
) -> Option<Result<client::Handle<Client>, russh::Error>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let handshake = client::connect_stream(config, stream, client);
    tokio::pin!(handshake);
    let mut waited = Duration::ZERO;
    let tick = Duration::from_millis(250);
    loop {
        tokio::select! {
            result = &mut handshake => return Some(result),
            () = tokio::time::sleep(tick) => {
                if !asking.load(Ordering::SeqCst) {
                    waited += tick;
                }
                if waited >= CONNECT_TIMEOUT {
                    return None;
                }
            }
        }
    }
}

/// Why a jump host could not open the channel to the next hop.
fn through_error(e: &russh::Error) -> String {
    use russh::ChannelOpenFailure as F;
    match e {
        russh::Error::ChannelOpenFailure(F::ConnectFailed) => {
            "the jump host could not reach it".into()
        }
        russh::Error::ChannelOpenFailure(F::AdministrativelyProhibited) => {
            "the jump host does not allow TCP forwarding (AllowTcpForwarding)".into()
        }
        russh::Error::ChannelOpenFailure(other) => format!("{other:?}"),
        other => other.to_string(),
    }
}

fn connect_error(target: &SshTarget, role: Role, e: &russh::Error) -> String {
    let place = format!("{}{}:{}", role.who(), target.host, target.port);
    if let russh::Error::IO(io) = e {
        use std::io::ErrorKind;
        let why = match io.kind() {
            ErrorKind::ConnectionRefused => {
                "connection refused (is an SSH server running on that port?)".into()
            }
            ErrorKind::TimedOut => "timed out".into(),
            ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => "host unreachable".into(),
            _ if io.to_string().contains("No such host") || io.raw_os_error() == Some(11001) => {
                "unknown host name".into()
            }
            _ => io.to_string(),
        };
        return format!("Cannot connect to {place}: {why}");
    }
    format!("Cannot connect to {place}: {e}")
}

async fn open_shell(
    handle: &client::Handle<Client>,
    size: TermSize,
    remote_session: Option<&str>,
) -> Result<russh::Channel<client::Msg>, russh::Error> {
    let channel = handle.channel_open_session().await?;
    // Backspace sends DEL (0x7f), and input is UTF-8.
    let modes = [(Pty::VERASE, 127), (Pty::IUTF8, 1)];
    channel
        .request_pty(
            false,
            "xterm-256color",
            u32::from(size.cols),
            u32::from(size.rows),
            u32::from(size.cols) * u32::from(size.cell_width),
            u32::from(size.rows) * u32::from(size.cell_height),
            &modes,
        )
        .await?;
    match remote_session {
        Some(name) => {
            channel
                .exec(false, persistent_shell_command(name).into_bytes())
                .await?;
        }
        None => channel.request_shell(false).await?,
    }
    Ok(channel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::tests::fixture;
    use crate::keys::{AgentSource, KeyFile};
    use crate::transport::ssh_auth::{AuthMethod, KeySpec};
    use crate::transport::test_sink::RecordingSink;
    use crate::transport::{AuthPrompt, PromptField};
    use russh::server::{self, Auth, Msg, Response, Session};
    use russh::{Channel, ChannelId};
    use russh::{MethodKind, MethodSet};
    use std::borrow::Cow;
    use zeroize::Zeroizing;

    #[test]
    fn parses_targets() {
        let t = |s: &str| SshTarget::parse(s, "me");
        let target = |user: &str, host: &str, port| SshTarget {
            user: user.into(),
            host: host.into(),
            port,
        };
        assert_eq!(t("root@server"), Ok(target("root", "server", 22)));
        assert_eq!(t("server"), Ok(target("me", "server", 22)));
        assert_eq!(
            t(" root@10.0.0.5:2222 "),
            Ok(target("root", "10.0.0.5", 2222))
        );
        assert_eq!(
            t("ssh://pi@raspberry:22/"),
            Ok(target("pi", "raspberry", 22))
        );
        assert_eq!(t("a@b.c@host"), Ok(target("a@b.c", "host", 22)));
        assert_eq!(
            t("admin@[fe80::1]:2200"),
            Ok(target("admin", "fe80::1", 2200))
        );
        assert_eq!(t("[::1]"), Ok(target("me", "::1", 22)));
        assert_eq!(t("::1"), Ok(target("me", "::1", 22)));
        for bad in [
            "",
            "@host",
            "user@",
            "host:0",
            "host:99999",
            "host:ssh",
            "my host",
            "[::1",
        ] {
            assert!(t(bad).is_err(), "{bad:?} should not parse");
        }
        assert_eq!(target("root", "server", 22).label(), "root@server");
        assert_eq!(target("root", "server", 2222).label(), "root@server:2222");
        assert_eq!(target("root", "::1", 2222).label(), "root@[::1]:2222");
    }

    /// What the test server saw.
    #[derive(Default)]
    struct Seen {
        pty: Option<(String, u32, u32)>,
        sizes: Vec<(u32, u32)>,
        /// Public keys offered without a signature (fingerprints).
        offered: Vec<String>,
        /// Signature algorithms of successful key logins.
        key_logins: Vec<String>,
        /// Commands run instead of a shell (exec requests).
        execs: Vec<String>,
        /// `direct-tcpip` channels asked for: (host, port).
        tcpip_opens: Vec<(String, u32)>,
        /// Remote forwards asked for (`tcpip_forward`), and those cancelled again.
        forwards: Vec<(String, u32)>,
        cancelled: Vec<(String, u32)>,
        /// One handle per connection served, to open channels from the server side.
        handles: Vec<server::Handle>,
    }

    /// A small SSH server: user `tester`, password `secret`. Its "shell" greets, echoes what it
    /// receives, reports window changes, and exits with status 3 on `exit`.
    #[derive(Clone)]
    struct TestServer {
        seen: Arc<std::sync::Mutex<Seen>>,
        methods: Vec<MethodKind>,
        /// Public keys that may log in as `tester`.
        authorized: Vec<russh::keys::PublicKey>,
        /// The line typed so far (each connection has its own copy of the handler).
        line: String,
        /// Forwarded channels: their data is for the echo task, not the "shell".
        tcpip: std::collections::HashSet<ChannelId>,
    }

    impl TestServer {
        /// Like OpenSSH, a wrong password leaves every method open for another try (russh's
        /// server would drop "password" from the list by default).
        fn reject(&self) -> Auth {
            Auth::Reject {
                proceed_with_methods: Some(MethodSet::from(&self.methods[..])),
                partial_success: false,
            }
        }

        fn is_authorized(&self, key: &russh::keys::PublicKey) -> bool {
            self.authorized
                .iter()
                .any(|k| k.key_data() == key.key_data())
        }
    }

    impl server::Handler for TestServer {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            Ok(if user == "tester" && password == "secret" {
                Auth::Accept
            } else {
                self.reject()
            })
        }

        async fn auth_publickey_offered(
            &mut self,
            user: &str,
            offer: server::PublicKeyOffer<'_>,
        ) -> Result<Auth, Self::Error> {
            let fingerprint = offer.public_key.fingerprint(HashAlg::Sha256).to_string();
            self.seen.lock().unwrap().offered.push(fingerprint);
            Ok(
                if user == "tester" && self.is_authorized(offer.public_key) {
                    Auth::Accept
                } else {
                    self.reject()
                },
            )
        }

        async fn auth_publickey(
            &mut self,
            user: &str,
            key: server::VerifiedPublicKey<'_>,
        ) -> Result<Auth, Self::Error> {
            if user == "tester" && self.is_authorized(key.public_key) {
                let algorithm = key.algorithm.to_string();
                self.seen.lock().unwrap().key_logins.push(algorithm);
                Ok(Auth::Accept)
            } else {
                Ok(self.reject())
            }
        }

        async fn auth_keyboard_interactive<'a>(
            &'a mut self,
            user: &str,
            _submethods: &str,
            response: Option<Response<'a>>,
        ) -> Result<Auth, Self::Error> {
            match response {
                None => Ok(Auth::Partial {
                    name: Cow::Borrowed(""),
                    instructions: Cow::Borrowed("One-time login"),
                    prompts: Cow::Owned(vec![
                        (Cow::Borrowed("Code: "), true),
                        (Cow::Borrowed("Password: "), false),
                    ]),
                }),
                Some(answers) => {
                    let answers: Vec<_> = answers.collect();
                    let ok = user == "tester"
                        && answers.len() == 2
                        && answers[0].as_ref() == b"42"
                        && answers[1].as_ref() == b"secret";
                    Ok(if ok { Auth::Accept } else { self.reject() })
                }
            }
        }

        async fn channel_open_session(
            &mut self,
            _channel: Channel<Msg>,
            reply: server::ChannelOpenHandle,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            Ok(())
        }

        /// A local forward's channel: the server side "connects" by echoing what it gets,
        /// after a first line that names the target, so a test sees where it went.
        async fn channel_open_direct_tcpip(
            &mut self,
            channel: Channel<Msg>,
            host: &str,
            port: u32,
            _originator: &str,
            _originator_port: u32,
            reply: server::ChannelOpenHandle,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.seen
                .lock()
                .unwrap()
                .tcpip_opens
                .push((host.to_owned(), port));
            if host == "refused.example" {
                reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                return Ok(());
            }
            // `*.example` targets are pretended (a header line, then an echo); anything
            // else is really connected to, as a jump host would (T11.2).
            let real = if host.ends_with(".example") {
                None
            } else {
                match TcpStream::connect((host, u16::try_from(port).unwrap_or(0))).await {
                    Ok(s) => Some(s),
                    Err(_) => {
                        reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                        return Ok(());
                    }
                }
            };
            self.tcpip.insert(channel.id());
            reply.accept().await;
            let header = format!("{host}:{port}\n");
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut stream = channel.into_stream();
                if let Some(mut real) = real {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut real).await;
                    return;
                }
                if stream.write_all(header.as_bytes()).await.is_err() {
                    return;
                }
                let mut buf = [0u8; 4096];
                while let Ok(n) = stream.read(&mut buf).await {
                    if n == 0 || stream.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            });
            Ok(())
        }

        async fn tcpip_forward(
            &mut self,
            address: &str,
            port: &mut u32,
            _session: &mut Session,
        ) -> Result<bool, Self::Error> {
            if *port == 1 {
                return Ok(false); // "privileged": refused
            }
            if *port == 0 {
                *port = 40_000;
            }
            self.seen
                .lock()
                .unwrap()
                .forwards
                .push((address.to_owned(), *port));
            Ok(true)
        }

        async fn cancel_tcpip_forward(
            &mut self,
            address: &str,
            port: u32,
            _session: &mut Session,
        ) -> Result<bool, Self::Error> {
            self.seen
                .lock()
                .unwrap()
                .cancelled
                .push((address.to_owned(), port));
            Ok(true)
        }

        async fn pty_request(
            &mut self,
            _channel: ChannelId,
            term: &str,
            cols: u32,
            rows: u32,
            _pw: u32,
            _ph: u32,
            _modes: &[(Pty, u32)],
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.seen.lock().unwrap().pty = Some((term.to_owned(), cols, rows));
            Ok(())
        }

        async fn shell_request(
            &mut self,
            channel: ChannelId,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            session.data(channel, &b"WELCOME\r\n$ "[..])?;
            Ok(())
        }

        /// A command instead of a shell: noted, then served like the shell.
        async fn exec_request(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            let command = String::from_utf8_lossy(data).into_owned();
            self.seen.lock().unwrap().execs.push(command);
            session.data(channel, &b"WELCOME\r\n$ "[..])?;
            Ok(())
        }

        async fn window_change_request(
            &mut self,
            channel: ChannelId,
            cols: u32,
            rows: u32,
            _pw: u32,
            _ph: u32,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            self.seen.lock().unwrap().sizes.push((cols, rows));
            session.data(channel, format!("SIZE {cols}x{rows}\r\n").into_bytes())?;
            Ok(())
        }

        async fn data(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            if self.tcpip.contains(&channel) {
                return Ok(());
            }
            // A tiny line-based shell: echo keys, act on Enter.
            for &byte in data {
                if byte != b'\r' {
                    self.line.push(char::from(byte));
                    session.data(channel, vec![byte])?;
                    continue;
                }
                let line = std::mem::take(&mut self.line);
                if line == "exit" {
                    session.data(channel, &b"\r\nlogout\r\n"[..])?;
                    session.exit_status_request(channel, 3)?;
                    session.eof(channel)?;
                    session.close(channel)?;
                    break;
                }
                session.data(channel, format!("\r\nECHO:{line}\r\n$ ").into_bytes())?;
            }
            Ok(())
        }
    }

    /// Starts the server on a free port; `methods` are the login methods it offers.
    fn start_server(methods: &[MethodKind]) -> (u16, Arc<std::sync::Mutex<Seen>>) {
        let (port, seen, _) = start_server_on(0, methods);
        (port, seen)
    }

    fn random_key() -> russh::keys::PrivateKey {
        russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap()
    }

    /// Also returns the server's public host key.
    fn start_server_on(
        port: u16,
        methods: &[MethodKind],
    ) -> (u16, Arc<std::sync::Mutex<Seen>>, russh::keys::PublicKey) {
        start_server_with(port, methods, Vec::new())
    }

    /// `authorized` keys may log in as `tester`.
    fn start_server_with(
        port: u16,
        methods: &[MethodKind],
        authorized: Vec<russh::keys::PublicKey>,
    ) -> (u16, Arc<std::sync::Mutex<Seen>>, russh::keys::PublicKey) {
        start_server_keyed(port, methods, authorized, random_key())
    }

    fn start_server_keyed(
        port: u16,
        methods: &[MethodKind],
        authorized: Vec<russh::keys::PublicKey>,
        host_key: russh::keys::PrivateKey,
    ) -> (u16, Arc<std::sync::Mutex<Seen>>, russh::keys::PublicKey) {
        let public = host_key.public_key().clone();
        let config = Arc::new(server::Config {
            methods: MethodSet::from(methods),
            auth_rejection_time: Duration::from_millis(10),
            auth_rejection_time_initial: Some(Duration::ZERO),
            keys: vec![host_key],
            ..Default::default()
        });
        let seen = Arc::new(std::sync::Mutex::new(Seen::default()));
        let server = TestServer {
            seen: Arc::clone(&seen),
            methods: methods.to_vec(),
            authorized,
            line: String::new(),
            tcpip: Default::default(),
        };
        let rt = crate::runtime::handle();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind(("127.0.0.1", port)))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        rt.spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let config = Arc::clone(&config);
                let handler = server.clone();
                let seen = Arc::clone(&handler.seen);
                tokio::spawn(async move {
                    if let Ok(session) = server::run_stream(config, socket, handler).await {
                        seen.lock().unwrap().handles.push(session.handle());
                        let _ = session.await;
                    }
                });
            }
        });
        (port, seen, public)
    }

    /// Connects with a known_hosts file that is never written (host keys are trusted once,
    /// see [`next_login`]).
    fn connect(port: u16, user: &str) -> (SshTransport, RecordingSink, TaskScope) {
        let unwritten = std::env::temp_dir()
            .join("climinal-tests-never-created")
            .join("known_hosts");
        connect_full(port, user, &unwritten, no_keys())
    }

    fn connect_with(
        port: u16,
        user: &str,
        known_hosts: &std::path::Path,
    ) -> (SshTransport, RecordingSink, TaskScope) {
        connect_full(port, user, known_hosts, no_keys())
    }

    /// Every method, but no keys or agents (whatever the machine running the tests has).
    fn no_keys() -> AuthOptions {
        AuthOptions {
            order: AuthMethod::ALL.to_vec(),
            keys: Vec::new(),
            agents: Vec::new(),
            saved: Default::default(),
        }
    }

    fn connect_auth(
        port: u16,
        user: &str,
        auth: AuthOptions,
    ) -> (SshTransport, RecordingSink, TaskScope) {
        let unwritten = std::env::temp_dir()
            .join("climinal-tests-never-created")
            .join("known_hosts");
        connect_full(port, user, &unwritten, auth)
    }

    fn connect_full(
        port: u16,
        user: &str,
        known_hosts: &std::path::Path,
        auth: AuthOptions,
    ) -> (SshTransport, RecordingSink, TaskScope) {
        let options = SshOptions {
            known_hosts: known_hosts.to_path_buf(),
            auth,
            keepalive: None,
            auto_reconnect: false,
            remote_session: None,
            forwards: Vec::new(),
            jumps: Vec::new(),
        };
        connect_opts(port, user, options)
    }

    fn connect_opts(
        port: u16,
        user: &str,
        options: SshOptions,
    ) -> (SshTransport, RecordingSink, TaskScope) {
        let sink = RecordingSink::default();
        let scope = TaskScope::new("ssh test");
        let target = SshTarget {
            user: user.into(),
            host: "127.0.0.1".into(),
            port,
        };
        let transport = SshTransport::start(
            target,
            options,
            TermSize::new(80, 24),
            Arc::new(sink.clone()),
            &scope,
        );
        (transport, sink, scope)
    }

    const WAIT: Duration = Duration::from_secs(10);

    /// The next login prompt, trusting host keys once on the way. `None` if the session ends.
    fn next_login(sink: &RecordingSink) -> Option<Arc<AuthPrompt>> {
        loop {
            match sink.next_prompt(WAIT)? {
                Prompt::HostKey(p) => p.answer(HostKeyDecision::AcceptOnce),
                Prompt::Login(p) => return Some(p),
            }
        }
    }

    fn next_host_key(sink: &RecordingSink) -> Arc<HostKeyPrompt> {
        match sink.next_prompt(WAIT) {
            Some(Prompt::HostKey(p)) => p,
            other => panic!(
                "expected a host key question, got {other:?}; end {:?}: {}",
                sink.end(),
                sink.output_text()
            ),
        }
    }

    fn wait_end(sink: &RecordingSink) -> SessionEnd {
        assert!(
            sink.wait_for(WAIT, |r| r.end.is_some()),
            "{}",
            sink.output_text()
        );
        sink.end().unwrap()
    }

    #[test]
    fn host_keys_are_checked_and_remembered() {
        let (port, _, server_key) = start_server_on(0, &[MethodKind::Password]);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("known_hosts");

        // First connection: asked, showing the server's fingerprint; trust and save.
        let (_t, sink, _s) = connect_with(port, "tester", &file);
        let prompt = next_host_key(&sink);
        assert_eq!(prompt.host, format!("127.0.0.1:{port}"));
        assert_eq!(prompt.key_type, "ssh-ed25519");
        assert_eq!(
            prompt.fingerprint,
            server_key.fingerprint(HashAlg::Sha256).to_string()
        );
        assert_eq!(prompt.changed, None);
        prompt.answer(HostKeyDecision::AcceptAndSave);
        answer(&next_login(&sink).expect("login"), &["secret"]);
        assert!(sink.wait_for(WAIT, |r| r.connected));
        assert!(sink.output_text().contains("Saved the host key"));

        // Second connection: no question, straight to the login.
        let (_t, sink, _s) = connect_with(port, "tester", &file);
        assert!(matches!(sink.next_prompt(WAIT), Some(Prompt::Login(_))));

        // A tampered entry (another key saved for the host): a warning, and not connecting is
        // the default.
        let other = random_key().public_key().to_openssh().unwrap();
        std::fs::write(&file, format!("# saved\n[127.0.0.1]:{port} {other}\n")).unwrap();
        let (_t, sink, _s) = connect_with(port, "tester", &file);
        let prompt = next_host_key(&sink);
        assert_eq!(
            prompt.changed,
            Some(SavedKey {
                file: file.clone(),
                line: 2
            })
        );
        prompt.answer(HostKeyDecision::Reject);
        match wait_end(&sink) {
            SessionEnd::Error(e) => assert!(e.contains("not trusted"), "{e}"),
            other => panic!("{other:?}"),
        }
        assert!(
            sink.next_prompt(Duration::ZERO).is_none(),
            "no login after a rejected key"
        );

        // Replacing the saved key: the next connection is trusted again.
        let (_t, sink, _s) = connect_with(port, "tester", &file);
        next_host_key(&sink).answer(HostKeyDecision::AcceptAndSave);
        answer(&next_login(&sink).expect("login"), &["secret"]);
        assert!(sink.wait_for(WAIT, |r| r.connected));
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(
            saved.starts_with("# saved\n") && !saved.contains(&other),
            "{saved}"
        );
        let (_t, sink, _s) = connect_with(port, "tester", &file);
        assert!(matches!(sink.next_prompt(WAIT), Some(Prompt::Login(_))));

        // Closing the tab while the question is open: no connection.
        std::fs::remove_file(&file).unwrap();
        let (_t, sink, _s) = connect_with(port, "tester", &file);
        drop(next_host_key(&sink));
        assert!(matches!(wait_end(&sink), SessionEnd::Error(_)));
    }

    fn answer(prompt: &AuthPrompt, answers: &[&str]) {
        prompt.answer(Some(
            answers
                .iter()
                .map(|a| Zeroizing::new((*a).to_owned()))
                .collect(),
        ));
    }

    fn wait_output(sink: &RecordingSink, text: &str) {
        let ok = sink.wait_for(WAIT, |r| String::from_utf8_lossy(&r.output).contains(text));
        assert!(ok, "no {text:?} in {:?}", sink.output_text());
    }

    #[test]
    fn password_login_shell_resize_and_exit() {
        let (port, seen) = start_server(&[MethodKind::Password]);
        let (transport, sink, _scope) = connect(port, "tester");

        // A wrong password asks again, saying why.
        let first = next_login(&sink).expect("password prompt");
        assert_eq!(first.title, format!("Log in to tester@127.0.0.1:{port}"));
        assert_eq!(
            first.fields,
            [PromptField {
                label: "Password".into(),
                echo: false
            }]
        );
        assert_eq!(first.error, None);
        answer(&first, &["wrong"]);
        let second = next_login(&sink)
            .unwrap_or_else(|| panic!("no second prompt: {:?} {}", sink.end(), sink.output_text()));
        assert_eq!(second.error.as_deref(), Some("Wrong password, try again."));
        answer(&second, &["secret"]);

        assert!(sink.wait_for(WAIT, |r| r.connected));
        wait_output(&sink, "WELCOME");
        assert_eq!(
            seen.lock().unwrap().pty,
            Some(("xterm-256color".into(), 80, 24))
        );

        transport.write(b"hello\r").unwrap();
        wait_output(&sink, "ECHO:hello");
        transport.resize(TermSize::new(100, 30)).unwrap();
        wait_output(&sink, "SIZE 100x30");
        assert_eq!(seen.lock().unwrap().sizes, [(100, 30)]);

        transport.write(b"exit\r").unwrap();
        assert!(sink.wait_for(WAIT, |r| r.end.is_some()));
        assert_eq!(sink.end(), Some(SessionEnd::Exited(Some(3))));
        let out = sink.output_text();
        assert!(out.contains("Connecting to tester@127.0.0.1"), "{out}");
        assert!(!out.contains("secret") && !out.contains("wrong"), "{out}");
    }

    #[test]
    fn saved_secrets_log_in_without_asking() {
        use crate::transport::ssh_auth::SavedSecrets;
        let secret = |s: &str| Arc::new(zeroize::Zeroizing::new(s.to_owned()));
        let (port, _) = start_server(&[MethodKind::Password]);
        let with_password = |p: &str| AuthOptions {
            saved: SavedSecrets {
                password: Some(secret(p)),
                passphrase: None,
            },
            ..no_keys()
        };
        let (_t, sink, _s) = connect_auth(port, "tester", with_password("secret"));
        logs_in_silently(&sink);
        // A saved password that no longer works: asked for, saying why.
        let (_t, sink, _s) = connect_auth(port, "tester", with_password("old"));
        let prompt = next_login(&sink).expect("prompt after the saved password");
        assert_eq!(
            prompt.error.as_deref(),
            Some("The saved password was rejected; enter it.")
        );
        answer(&prompt, &["secret"]);
        assert!(sink.wait_for(WAIT, |r| r.connected));

        // A key passphrase, only for its own key.
        let (port, _, _) =
            start_server_with(0, &[MethodKind::PublicKey], vec![public("ed25519_enc", "")]);
        let key = KeySpec::File(fixture("ed25519_enc"));
        let with_passphrase = |p: &str| AuthOptions {
            saved: SavedSecrets {
                password: None,
                passphrase: Some((key.clone(), secret(p))),
            },
            ..with_keys(&["ed25519_enc"])
        };
        let (_t, sink, _s) = connect_auth(port, "tester", with_passphrase("hunter2"));
        logs_in_silently(&sink);
        let (_t, sink, _s) = connect_auth(port, "tester", with_passphrase("nope"));
        let prompt = next_login(&sink).expect("passphrase prompt");
        assert_eq!(
            prompt.error.as_deref(),
            Some("The saved passphrase doesn't fit this key; enter it.")
        );
        answer(&prompt, &["hunter2"]);
        assert!(sink.wait_for(WAIT, |r| r.connected));
        let out = sink.output_text();
        assert!(!out.contains("hunter2") && !out.contains("nope"), "{out}");
    }

    #[test]
    fn keyboard_interactive_login() {
        let (port, _) = start_server(&[MethodKind::KeyboardInteractive]);
        let (_transport, sink, _scope) = connect(port, "tester");
        let prompt = next_login(&sink).expect("prompt");
        assert_eq!(prompt.instructions, "One-time login");
        assert_eq!(
            prompt.fields,
            [
                PromptField {
                    label: "Code".into(),
                    echo: true
                },
                PromptField {
                    label: "Password".into(),
                    echo: false
                },
            ]
        );
        answer(&prompt, &["41", "secret"]);
        let retry = next_login(&sink).expect("retry");
        assert_eq!(retry.error.as_deref(), Some("Login failed, try again."));
        answer(&retry, &["42", "secret"]);
        assert!(sink.wait_for(WAIT, |r| r.connected));
        wait_output(&sink, "WELCOME");
    }

    #[test]
    fn cancelling_and_failures_end_with_a_message() {
        let (port, _) = start_server(&[MethodKind::Password]);
        // Cancel at the password prompt.
        let (_t, sink, _scope) = connect(port, "tester");
        next_login(&sink).expect("prompt").answer(None);
        assert!(sink.wait_for(WAIT, |r| r.end.is_some()));
        assert_eq!(
            sink.end(),
            Some(SessionEnd::Error("Login cancelled".into()))
        );
        assert!(sink.output_text().contains("Login cancelled"));

        // Closing the tab while the prompt is open (the prompt is dropped unanswered).
        let (_t, sink, _scope) = connect(port, "tester");
        drop(next_login(&sink).expect("prompt"));
        assert!(sink.wait_for(WAIT, |r| r.end.is_some()));

        // Nothing listening.
        let closed_port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let (_t, sink, _scope) = connect(closed_port, "tester");
        assert!(sink.wait_for(WAIT, |r| r.end.is_some()));
        match sink.end() {
            Some(SessionEnd::Error(e)) => assert!(e.contains("connection refused"), "{e}"),
            other => panic!("{other:?}"),
        }

        // A server that offers no method we can use.
        let (port, _) = start_server(&[MethodKind::PublicKey]);
        let (_t, sink, _scope) = connect(port, "tester");
        assert!(next_login(&sink).is_none());
        assert!(sink.wait_for(WAIT, |r| r.end.is_some()));
        match sink.end() {
            Some(SessionEnd::Error(e)) => assert!(e.contains("offers: publickey"), "{e}"),
            other => panic!("{other:?}"),
        }
    }

    /// Waits for the login to finish without any question but the host key.
    fn logs_in_silently(sink: &RecordingSink) {
        let deadline = std::time::Instant::now() + WAIT;
        while !sink.wait_for(Duration::from_millis(50), |r| r.connected) {
            match sink.next_prompt(Duration::from_millis(50)) {
                Some(Prompt::HostKey(p)) => p.answer(HostKeyDecision::AcceptOnce),
                Some(Prompt::Login(p)) => panic!("unexpected question: {} {:?}", p.title, p.fields),
                None => {}
            }
            assert!(
                sink.end().is_none(),
                "{:?} {}",
                sink.end(),
                sink.output_text()
            );
            assert!(
                std::time::Instant::now() < deadline,
                "{}",
                sink.output_text()
            );
        }
    }

    fn with_keys(names: &[&str]) -> AuthOptions {
        AuthOptions {
            keys: names.iter().map(|n| KeySpec::File(fixture(n))).collect(),
            ..no_keys()
        }
    }

    fn public(name: &str, passphrase: &str) -> russh::keys::PublicKey {
        let file = KeyFile::read(&fixture(name)).unwrap();
        match &file.public {
            Some(p) => p.clone(),
            None => file.unlock(Some(passphrase)).unwrap().public_key().clone(),
        }
    }

    /// Answers the passphrase question for `key`: first wrongly, then with `passphrase`.
    fn unlock_key(sink: &RecordingSink, port: u16, key: &str, passphrase: &str) {
        let prompt = next_login(sink).expect("passphrase prompt");
        assert_eq!(
            prompt.title,
            format!("Unlock key for tester@127.0.0.1:{port}")
        );
        assert!(prompt.instructions.contains(key), "{}", prompt.instructions);
        assert_eq!(prompt.fields[0].label, "Passphrase");
        assert!(!prompt.fields[0].echo);
        assert_eq!(prompt.buttons, ["Unlock", "Skip key"]);
        answer(&prompt, &["not it"]);
        let retry = next_login(sink).expect("second passphrase prompt");
        assert_eq!(retry.error.as_deref(), Some("Wrong passphrase, try again."));
        answer(&retry, &[passphrase]);
    }

    #[test]
    fn key_file_logins() {
        let authorized = vec![
            public("ed25519", ""),
            public("ed25519_enc", ""),
            public("rsa_pem_enc", ""),
            public("ecdsa_pkcs8_enc", "hunter2"),
            public("ed25519_enc.ppk", ""),
            public("rsa_enc.ppk2", ""),
        ];
        let methods = [MethodKind::PublicKey, MethodKind::Password];
        let (port, seen, _) = start_server_with(0, &methods, authorized);
        let last_login = || seen.lock().unwrap().key_logins.last().cloned();

        // A key without a passphrase: no questions.
        let (_t, sink, _s) = connect_auth(port, "tester", with_keys(&["ed25519"]));
        logs_in_silently(&sink);
        wait_output(&sink, "WELCOME");
        assert_eq!(last_login().as_deref(), Some("ssh-ed25519"));

        // Encrypted keys: OpenSSH, PEM (RSA, so SHA-2 signatures), PKCS#8 without a .pub
        // (asked for before the server is), PuTTY v3 and v2.
        for (key, passphrase, algorithm) in [
            ("ed25519_enc", "hunter2", "ssh-ed25519"),
            ("rsa_pem_enc", "hunter2", "rsa-sha2-512"),
            ("ecdsa_pkcs8_enc", "hunter2", "ecdsa-sha2-nistp256"),
            ("ed25519_enc.ppk", "123", "ssh-ed25519"),
            ("rsa_enc.ppk2", "123", "rsa-sha2-512"),
        ] {
            let (_t, sink, _s) = connect_auth(port, "tester", with_keys(&[key]));
            unlock_key(&sink, port, key, passphrase);
            assert!(
                sink.wait_for(WAIT, |r| r.connected),
                "{key}: {}",
                sink.output_text()
            );
            assert_eq!(last_login().as_deref(), Some(algorithm), "{key}");
        }
    }

    /// The key manager's keys: generated ones (held in memory as the vault holds them, or
    /// written as files) log in once their public half is in `authorized_keys`.
    #[test]
    fn generated_keys_log_in() {
        use crate::keys::generate::{KeyKind, generate, write_files};
        let ed = generate(KeyKind::Ed25519, "gen@test", "").unwrap();
        let rsa = generate(KeyKind::Rsa4096, "gen@test", "").unwrap();
        let enc = generate(KeyKind::Ed25519, "gen@test", "pass phrase").unwrap();
        let authorized = [&ed, &rsa, &enc]
            .iter()
            .map(|k| russh::keys::PublicKey::from_openssh(&k.public).unwrap())
            .collect();
        let (port, seen, _) = start_server_with(0, &[MethodKind::PublicKey], authorized);
        let last_login = || seen.lock().unwrap().key_logins.last().cloned();
        let in_vault = |label: &str, key: &crate::keys::generate::Generated| AuthOptions {
            keys: vec![KeySpec::Text {
                label: label.into(),
                text: Arc::new(key.private.clone()),
            }],
            ..no_keys()
        };

        let (_t, sink, _s) = connect_auth(port, "tester", in_vault("ed (vault)", &ed));
        logs_in_silently(&sink);
        assert_eq!(last_login().as_deref(), Some("ssh-ed25519"));

        let (_t, sink, _s) = connect_auth(port, "tester", in_vault("rsa (vault)", &rsa));
        logs_in_silently(&sink);
        assert_eq!(last_login().as_deref(), Some("rsa-sha2-512"));

        // With a passphrase, from a file.
        let dir = tempfile::tempdir().unwrap();
        let path = write_files(dir.path(), "id_gen", &enc).unwrap();
        let auth = AuthOptions {
            keys: vec![KeySpec::File(path)],
            ..no_keys()
        };
        let (_t, sink, _s) = connect_auth(port, "tester", auth);
        unlock_key(&sink, port, "id_gen", "pass phrase");
        assert!(
            sink.wait_for(WAIT, |r| r.connected),
            "{}",
            sink.output_text()
        );
        assert_eq!(last_login().as_deref(), Some("ssh-ed25519"));

        // A generated key that isn't authorized is refused.
        let other = generate(KeyKind::Ed25519, "", "").unwrap();
        let (_t, sink, _s) = connect_auth(port, "tester", in_vault("other (vault)", &other));
        next_host_key(&sink).answer(HostKeyDecision::AcceptOnce);
        match wait_end(&sink) {
            SessionEnd::Error(e) => assert!(e.contains("keys other (vault)"), "{e}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn keys_the_server_refuses_cost_no_passphrase() {
        let (port, seen, _) = start_server_with(
            0,
            &[MethodKind::PublicKey, MethodKind::Password],
            vec![public("ed25519", "")],
        );
        // The encrypted key isn't authorized: offered, refused, never unlocked; then the
        // plain key logs in.
        let (_t, sink, _s) = connect_auth(port, "tester", with_keys(&["ed25519_enc", "ed25519"]));
        logs_in_silently(&sink);
        assert_eq!(seen.lock().unwrap().offered.len(), 2);

        // Skipping the passphrase moves on to the password.
        let (_t, sink, _s) = connect_auth(port, "tester", with_keys(&["ecdsa_pkcs8_enc"]));
        next_login(&sink).expect("passphrase").answer(None);
        let password = next_login(&sink).expect("password prompt");
        assert_eq!(password.title, format!("Log in to tester@127.0.0.1:{port}"));
        answer(&password, &["secret"]);
        assert!(sink.wait_for(WAIT, |r| r.connected));

        // A server that only takes keys, and none fits: say what was tried.
        let (port, _, _) = start_server_with(0, &[MethodKind::PublicKey], Vec::new());
        let (_t, sink, _s) = connect_auth(port, "tester", with_keys(&["ed25519", "missing"]));
        next_host_key(&sink).answer(HostKeyDecision::AcceptOnce);
        match wait_end(&sink) {
            SessionEnd::Error(e) => assert_eq!(
                e,
                format!(
                    "Permission denied by tester@127.0.0.1:{port} (it offers: publickey; tried no agent keys, keys ed25519)"
                )
            ),
            other => panic!("{other:?}"),
        }
        assert!(sink.output_text().contains("Skipping key: cannot read"));
    }

    /// An SSH agent (russh's) on a private named pipe, holding `keys`.
    fn start_agent(keys: &[russh::keys::PrivateKey]) -> String {
        use tokio::net::windows::named_pipe::ServerOptions;
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let name = format!(
            r"\\.\pipe\climinal-test-agent-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        );
        let rt = crate::runtime::handle();
        let first = {
            let _inside = rt.enter();
            ServerOptions::new()
                .first_pipe_instance(true)
                .create(&name)
                .unwrap()
        };
        let pipe = name.clone();
        let listener = futures::stream::unfold(Some(first), move |server| {
            let pipe = pipe.clone();
            async move {
                let server = server?;
                server.connect().await.ok()?;
                let next = ServerOptions::new().create(&pipe).ok();
                Some((Ok::<_, std::io::Error>(server), next))
            }
        });
        rt.spawn(russh::keys::agent::server::serve(Box::pin(listener), ()));
        rt.block_on(async {
            let mut client = russh::keys::agent::client::AgentClient::connect_named_pipe(&name)
                .await
                .unwrap();
            for key in keys {
                client.add_identity(key, &[]).await.unwrap();
            }
        });
        name
    }

    #[test]
    fn agent_logins() {
        let allowed = KeyFile::read(&fixture("ed25519"))
            .unwrap()
            .unlock(None)
            .unwrap();
        let (port, seen, _) = start_server_with(
            0,
            &[MethodKind::PublicKey, MethodKind::Password],
            vec![allowed.public_key().clone()],
        );
        let pipe = start_agent(&[random_key(), allowed]);
        let agent_auth = |order: Vec<AuthMethod>| AuthOptions {
            order,
            keys: vec![KeySpec::File(fixture("ed25519_enc"))],
            // A missing agent is skipped.
            agents: vec![
                AgentSource::Pipe(r"\\.\pipe\climinal-test-no-such-agent".into()),
                AgentSource::Pipe(pipe.clone()),
            ],
            saved: Default::default(),
        };

        // One of the agent's keys fits (russh's agent lists them in any order): no
        // questions, and the key files aren't touched.
        let (_t, sink, _s) = connect_auth(port, "tester", agent_auth(AuthMethod::ALL.to_vec()));
        logs_in_silently(&sink);
        let (offered, logins) = {
            let seen = seen.lock().unwrap();
            (seen.offered.len(), seen.key_logins.clone())
        };
        assert!(matches!(offered, 1 | 2), "{offered}");
        assert_eq!(logins, ["ssh-ed25519"]);

        // The order is followed: password first.
        let order = vec![AuthMethod::Password, AuthMethod::Agent];
        let (_t, sink, _s) = connect_auth(port, "tester", agent_auth(order));
        let prompt = next_login(&sink).expect("password first");
        assert_eq!(prompt.fields[0].label, "Password");
        // Cancelling the password ends the login (the user said no).
        prompt.answer(None);
        assert_eq!(wait_end(&sink), SessionEnd::Error("Login cancelled".into()));
    }

    #[test]
    fn reconnect_delays_grow_to_30_s() {
        let secs: Vec<u64> = (1..=8).map(|n| reconnect_delay(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 5, 10, 20, 30, 30, 30]);
        assert_eq!(reconnect_delay(0).as_secs(), 1);
        assert_eq!(reconnect_delay(u32::MAX).as_secs(), 30);
    }

    /// A TCP relay in front of the test server whose "cable" can be pulled: while it is out,
    /// bytes are dropped silently (a dead link: only keepalives notice) and new connections
    /// are refused. Connections from before a cut stay dead after the cable is back.
    struct Cable {
        port: u16,
        up: Arc<AtomicBool>,
        generation: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Cable {
        fn new(server_port: u16) -> Self {
            use std::sync::atomic::AtomicUsize;
            let rt = crate::runtime::handle();
            let listener = rt
                .block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            let up = Arc::new(AtomicBool::new(true));
            let generation = Arc::new(AtomicUsize::new(0));
            let (flag, current) = (Arc::clone(&up), Arc::clone(&generation));
            rt.spawn(async move {
                while let Ok((client, _)) = listener.accept().await {
                    if !flag.load(Ordering::SeqCst) {
                        continue; // dropped: the client sees the connection close
                    }
                    let Ok(server) = TcpStream::connect(("127.0.0.1", server_port)).await else {
                        continue;
                    };
                    let born = current.load(Ordering::SeqCst);
                    let alive = {
                        let (flag, current) = (Arc::clone(&flag), Arc::clone(&current));
                        move || {
                            flag.load(Ordering::SeqCst) && current.load(Ordering::SeqCst) == born
                        }
                    };
                    let (from_client, to_client) = client.into_split();
                    let (from_server, to_server) = server.into_split();
                    tokio::spawn(relay(from_client, to_server, alive.clone()));
                    tokio::spawn(relay(from_server, to_client, alive));
                }
            });
            Self {
                port,
                up,
                generation,
            }
        }

        fn cut(&self) {
            self.up.store(false, Ordering::SeqCst);
            self.generation.fetch_add(1, Ordering::SeqCst);
        }

        fn restore(&self) {
            self.up.store(true, Ordering::SeqCst);
        }
    }

    async fn relay(
        mut from: tokio::net::tcp::OwnedReadHalf,
        mut to: tokio::net::tcp::OwnedWriteHalf,
        alive: impl Fn() -> bool,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut buf = vec![0; 16 * 1024];
        while let Ok(n) = from.read(&mut buf).await {
            if n == 0 {
                return;
            }
            if alive() && to.write_all(&buf[..n]).await.is_err() {
                return;
            }
        }
    }

    /// A key-login server behind a cable, and a session through it that has saved the host
    /// key and logged in.
    fn connected_through_cable(
        auto_reconnect: bool,
        known_hosts: &std::path::Path,
    ) -> (Cable, SshTransport, RecordingSink, TaskScope) {
        let (cable, transport, sink, scope, _) =
            connected_through_cable_to(auto_reconnect, known_hosts, None);
        (cable, transport, sink, scope)
    }

    /// The same, running the shell in `remote_session`; also what the server saw.
    fn connected_through_cable_to(
        auto_reconnect: bool,
        known_hosts: &std::path::Path,
        remote_session: Option<&str>,
    ) -> (
        Cable,
        SshTransport,
        RecordingSink,
        TaskScope,
        Arc<std::sync::Mutex<Seen>>,
    ) {
        connected_through_cable_forwarding(auto_reconnect, known_hosts, remote_session, &[])
    }

    /// The same, with port forwards (OpenSSH-style lines).
    fn connected_through_cable_forwarding(
        auto_reconnect: bool,
        known_hosts: &std::path::Path,
        remote_session: Option<&str>,
        forwards: &[String],
    ) -> (
        Cable,
        SshTransport,
        RecordingSink,
        TaskScope,
        Arc<std::sync::Mutex<Seen>>,
    ) {
        let (server_port, seen, _) =
            start_server_with(0, &[MethodKind::PublicKey], vec![public("ed25519", "")]);
        let cable = Cable::new(server_port);
        let (forwards, bad) = forward::Forward::parse_lines(forwards);
        assert!(bad.is_empty(), "{bad:?}");
        let options = SshOptions {
            known_hosts: known_hosts.to_path_buf(),
            auth: with_keys(&["ed25519"]),
            keepalive: Some(Duration::from_millis(300)),
            auto_reconnect,
            remote_session: remote_session.map(str::to_owned),
            forwards,
            jumps: Vec::new(),
        };
        let (transport, sink, scope) = connect_opts(cable.port, "tester", options);
        next_host_key(&sink).answer(HostKeyDecision::AcceptAndSave);
        assert!(
            sink.wait_for(WAIT, |r| r.connected),
            "{}",
            sink.output_text()
        );
        transport.write(b"one\r").unwrap();
        wait_output(&sink, "ECHO:one");
        (cable, transport, sink, scope, seen)
    }

    #[test]
    fn a_persistent_shell_is_attached_again_after_a_drop() {
        let dir = tempfile::tempdir().unwrap();
        let name = remote_session_name("climinal-0000-4000:x");
        assert_eq!(name, "climinal-0000-4000_x");
        let (cable, transport, sink, _scope, seen) =
            connected_through_cable_to(true, &dir.path().join("known_hosts"), Some(&name));
        let command = persistent_shell_command(&name);
        assert!(
            command.contains("tmux new -A -s climinal-0000-4000_x;"),
            "{command}"
        );
        assert!(
            command.contains("screen -xRR -S climinal-0000-4000_x;"),
            "{command}"
        );
        assert_eq!(seen.lock().unwrap().execs, std::slice::from_ref(&command));

        cable.cut();
        assert!(sink.wait_for(WAIT, |r| !r.disconnects.is_empty()));
        cable.restore();
        assert!(
            sink.wait_for(Duration::from_secs(15), |r| r.connects == 2),
            "{}",
            sink.output_text()
        );
        // The same session is asked for again (tmux reattaches to it); the request is on its
        // way when the client counts as connected.
        let execs = || seen.lock().unwrap().execs.clone();
        let deadline = Instant::now() + WAIT;
        while execs().len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(execs(), [command.clone(), command]);
        transport.write(b"two\r").unwrap();
        wait_output(&sink, "ECHO:two");
    }

    /// T7.2 against a real server with tmux: `top` keeps running across a dropped connection.
    /// `CLIMINAL_PANES_SSH=user@127.0.0.1:2022 CLIMINAL_PANES_KEY=<key file>
    ///  cargo test top_survives -- --ignored` (the server must listen on 127.0.0.1).
    #[test]
    #[ignore = "needs an SSH server with tmux named in CLIMINAL_PANES_SSH"]
    fn top_survives_a_dropped_connection() {
        let env = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("set {k}"));
        let target = SshTarget::parse(&env("CLIMINAL_PANES_SSH"), "root").unwrap();
        let key = std::path::PathBuf::from(env("CLIMINAL_PANES_KEY"));
        let dir = tempfile::tempdir().unwrap();
        let cable = Cable::new(target.port);
        let name = remote_session_name(&format!("climinal-test-{}", std::process::id()));
        let options = SshOptions {
            known_hosts: dir.path().join("known_hosts"),
            auth: AuthOptions {
                order: vec![AuthMethod::Key],
                keys: vec![KeySpec::File(key)],
                agents: vec![],
                saved: Default::default(),
            },
            keepalive: Some(Duration::from_millis(300)),
            auto_reconnect: true,
            remote_session: Some(name),
            forwards: Vec::new(),
            jumps: Vec::new(),
        };
        let (transport, sink, _scope) = connect_opts(cable.port, &target.user, options);
        next_host_key(&sink).answer(HostKeyDecision::AcceptAndSave);
        assert!(
            sink.wait_for(WAIT, |r| r.connected),
            "{}",
            sink.output_text()
        );
        std::thread::sleep(Duration::from_secs(1));
        transport.write(b"top\r").unwrap();
        wait_output(&sink, "load average");

        cable.cut();
        assert!(sink.wait_for(WAIT, |r| !r.disconnects.is_empty()));
        let before = sink.output_text().len();
        cable.restore();
        assert!(
            sink.wait_for(Duration::from_secs(20), |r| r.connects == 2),
            "{}",
            sink.output_text()
        );
        // Reattached: tmux redraws the window and top goes on refreshing it; nothing was
        // typed since.
        let redrawn = sink.wait_for(WAIT, |r| {
            String::from_utf8_lossy(&r.output[before..]).contains("load average")
        });
        let after = sink.output_text()[before..].to_owned();
        assert!(redrawn, "{after:?}");
        assert!(!after.contains("$ top"), "{after:?}");

        // Leave nothing behind on the server: quit top, end the tmux session.
        transport.write(b"q").unwrap();
        std::thread::sleep(Duration::from_millis(500));
        transport.write(b"exit\r").unwrap();
        assert!(
            sink.wait_for(WAIT, |r| r.end.is_some()),
            "{}",
            sink.output_text()
        );
    }

    /// Without tmux or screen the command says so and falls back to a login shell.
    #[test]
    fn a_persistent_shell_without_tmux_or_screen_says_so() {
        let Some(busybox) = crate::transport::shells::busybox_exe() else {
            return;
        };
        let out = std::process::Command::new(busybox)
            .args(["sh", "-c", &persistent_shell_command("t")])
            .env("PATH", "")
            .env("SHELL", "no-such-shell")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            text.contains("neither tmux nor screen is installed here"),
            "{text}"
        );
        // It went on to start the login shell (here one that doesn't exist).
        assert!(String::from_utf8_lossy(&out.stderr).contains("no-such-shell"));
    }

    #[test]
    fn lost_connections_reconnect_by_themselves() {
        let dir = tempfile::tempdir().unwrap();
        let (cable, transport, sink, _scope) =
            connected_through_cable(true, &dir.path().join("known_hosts"));

        // Pull the cable: the keepalives (300 ms, 3 tries) notice within about a second.
        let cut = Instant::now();
        cable.cut();
        assert!(sink.wait_for(WAIT, |r| !r.disconnects.is_empty()));
        assert!(
            cut.elapsed() < Duration::from_secs(5),
            "{:?}",
            cut.elapsed()
        );
        let (why, auto) = sink.with(|r| r.disconnects[0].clone());
        assert!(why.contains("lost"), "{why}");
        assert!(auto);
        assert!(sink.end().is_none());

        // While it is out, the attempts (after 1 s, then 2 s, …) fail and are rescheduled.
        assert!(sink.wait_for(WAIT, |r| r.disconnects.len() >= 2 && r.reconnects >= 1));
        assert!(
            sink.output_text()
                .contains("Reconnecting to tester@127.0.0.1")
        );

        // Plug it back: the next attempt logs in again, without questions.
        cable.restore();
        assert!(
            sink.wait_for(Duration::from_secs(15), |r| r.connects == 2),
            "{}",
            sink.output_text()
        );
        assert!(sink.next_prompt(Duration::ZERO).is_none());
        transport.write(b"two\r").unwrap();
        wait_output(&sink, "ECHO:two");
        assert_eq!(sink.output_text().matches("WELCOME").count(), 2);
        assert!(sink.end().is_none());
    }

    #[test]
    fn manual_reconnect_and_closing_while_disconnected() {
        let dir = tempfile::tempdir().unwrap();
        let (cable, transport, sink, _scope) =
            connected_through_cable(false, &dir.path().join("known_hosts"));
        cable.cut();
        assert!(sink.wait_for(WAIT, |r| !r.disconnects.is_empty()));
        assert!(!sink.with(|r| r.disconnects[0].1), "no automatic retry");
        cable.restore();

        // Nothing happens by itself, and typing goes nowhere.
        transport.write(b"lost\r").unwrap();
        std::thread::sleep(Duration::from_millis(1500));
        assert_eq!(sink.with(|r| r.connects), 1);
        assert!(!sink.output_text().contains("ECHO:lost"));

        // "R": reconnect now.
        transport.reconnect();
        assert!(
            sink.wait_for(WAIT, |r| r.connects == 2),
            "{}",
            sink.output_text()
        );
        transport.write(b"back\r").unwrap();
        wait_output(&sink, "ECHO:back");

        // Closing the tab while disconnected ends the session quietly.
        cable.cut();
        assert!(sink.wait_for(WAIT, |r| r.disconnects.len() == 2));
        transport.shutdown();
        assert_eq!(wait_end(&sink), SessionEnd::Exited(None));
    }

    fn free_port() -> u16 {
        let rt = crate::runtime::handle();
        rt.block_on(async {
            let l = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            l.local_addr().unwrap().port()
        })
    }

    /// Waits until every forward of the transport is in `want` (Listening, Stopped, …).
    fn wait_tunnels(transport: &SshTransport, want: impl Fn(&forward::TunnelStatus) -> bool) {
        let tunnels = transport.tunnels().expect("an SSH transport has tunnels");
        let deadline = Instant::now() + WAIT;
        loop {
            let snapshot = tunnels.snapshot();
            if !snapshot.is_empty() && snapshot.iter().all(|t| want(&t.status)) {
                return;
            }
            assert!(Instant::now() < deadline, "forwards stuck at {snapshot:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Connects to a forwarded port, sends `text`, and returns what came back (up to `n` bytes).
    async fn through(port: u16, text: &[u8], n: usize) -> Vec<u8> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut s = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        s.write_all(text).await.unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        while out.len() < n {
            let got = tokio::time::timeout(WAIT, s.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            if got == 0 {
                break;
            }
            out.extend_from_slice(&buf[..got]);
        }
        out
    }

    /// T11.1: a local forward and a SOCKS5 proxy carry connections to the server side, stop
    /// with a dropped connection, and come back with it; closing the tab closes them.
    #[test]
    fn local_and_dynamic_forwards_work_and_follow_the_connection() {
        let dir = tempfile::tempdir().unwrap();
        let (local, socks) = (free_port(), free_port());
        let lines = [
            format!("L {local}:target.example:80"),
            format!("D {socks}"),
            "R 1:localhost:22".to_owned(), // the server refuses port 1
        ];
        let (cable, transport, sink, _scope, _seen) =
            connected_through_cable_forwarding(true, &dir.path().join("known_hosts"), None, &lines);
        let tunnels = transport.tunnels().unwrap();
        wait_tunnels(&transport, |s| {
            !matches!(
                s,
                forward::TunnelStatus::Starting | forward::TunnelStatus::Off
            )
        });
        let snapshot = tunnels.snapshot();
        assert_eq!(snapshot[0].status, forward::TunnelStatus::Listening);
        assert_eq!(snapshot[1].status, forward::TunnelStatus::Listening);
        assert!(
            matches!(&snapshot[2].status, forward::TunnelStatus::Failed(e) if e.contains("refused")),
            "{:?}",
            snapshot[2]
        );
        assert_eq!(tunnels.problems().len(), 1);
        // The failure is also told in the terminal.
        wait_output(&sink, "Port forward");

        let rt = crate::runtime::handle();
        // Local: the server side names the target, then echoes.
        let got = rt.block_on(through(local, b"hello", "target.example:80\nhello".len()));
        assert_eq!(got, b"target.example:80\nhello");
        // Dynamic: a SOCKS5 CONNECT to a name reaches it by name.
        let got = rt.block_on(async {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut s = TcpStream::connect(("127.0.0.1", socks)).await.unwrap();
            s.write_all(&[5, 1, 0]).await.unwrap();
            let mut hello = [0u8; 2];
            s.read_exact(&mut hello).await.unwrap();
            assert_eq!(hello, [5, 0]);
            let mut req = vec![5, 1, 0, 3, 10];
            req.extend_from_slice(b"db.example");
            req.extend_from_slice(&5432u16.to_be_bytes());
            s.write_all(&req).await.unwrap();
            let mut reply = [0u8; 10];
            s.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply[..2], [5, 0], "{reply:?}");
            s.write_all(b"q").await.unwrap();
            let mut out = Vec::new();
            let mut buf = [0u8; 256];
            while out.len() < "db.example:5432\nq".len() {
                let n = s.read(&mut buf).await.unwrap();
                assert!(n > 0);
                out.extend_from_slice(&buf[..n]);
            }
            out
        });
        assert_eq!(got, b"db.example:5432\nq");
        let v = tunnels.snapshot();
        assert_eq!(v[0].connections, 1);
        assert_eq!(v[0].up, 5);
        assert_eq!(v[1].connections, 1);

        // The connection drops: the listeners close with it, and open again on reconnect.
        cable.cut();
        assert!(sink.wait_for(WAIT, |r| !r.disconnects.is_empty()));
        wait_tunnels(&transport, |s| {
            matches!(
                s,
                forward::TunnelStatus::Stopped(_) | forward::TunnelStatus::Failed(_)
            )
        });
        assert!(
            rt.block_on(TcpStream::connect(("127.0.0.1", local)))
                .is_err()
        );
        cable.restore();
        assert!(
            sink.wait_for(Duration::from_secs(15), |r| r.connects == 2),
            "{}",
            sink.output_text()
        );
        wait_tunnels(&transport, |s| {
            !matches!(
                s,
                forward::TunnelStatus::Starting | forward::TunnelStatus::Stopped(_)
            )
        });
        let got = rt.block_on(through(local, b"again", "target.example:80\nagain".len()));
        assert_eq!(got, b"target.example:80\nagain");

        // Switched off from the tunnel manager: the port closes; on again: it listens.
        transport.tunnel(forward::TunnelCommand::Enable(0, false));
        let deadline = Instant::now() + WAIT;
        while rt
            .block_on(TcpStream::connect(("127.0.0.1", local)))
            .is_ok()
        {
            assert!(Instant::now() < deadline, "the listener stayed open");
            std::thread::sleep(Duration::from_millis(20));
        }
        transport.tunnel(forward::TunnelCommand::Enable(0, true));
        wait_tunnels(&transport, |s| {
            !matches!(s, forward::TunnelStatus::Starting)
        });
        let got = rt.block_on(through(local, b"on", "target.example:80\non".len()));
        assert_eq!(got, b"target.example:80\non");

        // Closing the tab closes the forwards.
        transport.shutdown();
        assert_eq!(wait_end(&sink), SessionEnd::Exited(None));
        let deadline = Instant::now() + WAIT;
        while rt
            .block_on(TcpStream::connect(("127.0.0.1", local)))
            .is_ok()
        {
            assert!(
                Instant::now() < deadline,
                "the listener outlived the session"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// T11.1: a remote forward is asked of the server; a connection the server opens on it
    /// reaches the local port named, and ports the server was not asked for are refused.
    #[test]
    fn a_remote_forward_reaches_a_local_port_from_the_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let rt = crate::runtime::handle();
        // A local service: answers "LOCAL:" + what it gets.
        let listener = rt
            .block_on(tokio::net::TcpListener::bind(("127.0.0.1", 0)))
            .unwrap();
        let local = listener.local_addr().unwrap().port();
        rt.spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 256];
                    while let Ok(n) = s.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        let mut out = b"LOCAL:".to_vec();
                        out.extend_from_slice(&buf[..n]);
                        if s.write_all(&out).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let lines = [format!("R 2222:127.0.0.1:{local}")];
        let (_cable, transport, _sink, _scope, seen) = connected_through_cable_forwarding(
            false,
            &dir.path().join("known_hosts"),
            None,
            &lines,
        );
        wait_tunnels(&transport, |s| *s == forward::TunnelStatus::Listening);
        assert_eq!(
            seen.lock().unwrap().forwards,
            [("localhost".to_owned(), 2222)]
        );
        let handle = seen.lock().unwrap().handles.last().cloned().unwrap();
        let answer = rt.block_on(async {
            let mut channel = handle
                .channel_open_forwarded_tcpip("localhost", 2222, "10.0.0.9", 5555)
                .await
                .expect("the client accepts its own forward");
            channel.data(&b"ping"[..]).await.unwrap();
            loop {
                match channel.wait().await {
                    Some(ChannelMsg::Data { data }) => break data.to_vec(),
                    Some(_) => continue,
                    None => panic!("the channel closed without an answer"),
                }
            }
        });
        assert_eq!(answer, b"LOCAL:ping");
        // A port the client never asked for is refused.
        let refused = rt.block_on(handle.channel_open_forwarded_tcpip("localhost", 9, "x", 1));
        assert!(refused.is_err());
        // Removing the forward cancels it on the server.
        transport.tunnel(forward::TunnelCommand::Remove(0));
        let deadline = Instant::now() + WAIT;
        while seen.lock().unwrap().cancelled.is_empty() {
            assert!(Instant::now() < deadline, "the forward was not cancelled");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            seen.lock().unwrap().cancelled,
            [("localhost".to_owned(), 2222)]
        );
    }

    /// T11.2: a session through a jump host logs in at the jump host (its own key), then at
    /// the target through a `direct-tcpip` channel; each failing hop is named.
    #[test]
    fn a_session_through_a_jump_host_opens_and_a_failing_hop_is_named() {
        let (target_port, _target_seen, _) = start_server_on(0, &[MethodKind::Password]);
        let (bastion_port, bastion_seen, _) =
            start_server_with(0, &[MethodKind::PublicKey], vec![public("ed25519", "")]);
        let dir = tempfile::tempdir().unwrap();
        let known = dir.path().join("known_hosts");
        let hop = |port| Hop {
            target: SshTarget {
                user: "tester".into(),
                host: "127.0.0.1".into(),
                port,
            },
            auth: with_keys(&["ed25519"]),
        };
        let options = |jumps| SshOptions {
            known_hosts: known.clone(),
            auth: no_keys(),
            keepalive: None,
            auto_reconnect: false,
            remote_session: None,
            forwards: Vec::new(),
            jumps,
        };

        // Through the bastion: its host key and the target's are both asked about.
        let (transport, sink, _scope) =
            connect_opts(target_port, "tester", options(vec![hop(bastion_port)]));
        let first = next_host_key(&sink);
        assert_eq!(first.host, format!("127.0.0.1:{bastion_port}"));
        first.answer(HostKeyDecision::AcceptOnce);
        let second = next_host_key(&sink);
        assert_eq!(second.host, format!("127.0.0.1:{target_port}"));
        second.answer(HostKeyDecision::AcceptOnce);
        let login = next_login(&sink).expect("the target's login");
        assert!(
            login.title.contains(&format!("127.0.0.1:{target_port}")),
            "{}",
            login.title
        );
        answer(&login, &["secret"]);
        assert!(
            sink.wait_for(WAIT, |r| r.connected),
            "{}",
            sink.output_text()
        );
        transport.write(b"one\r").unwrap();
        wait_output(&sink, "ECHO:one");
        assert!(
            sink.output_text()
                .contains(&format!("through tester@127.0.0.1:{bastion_port}")),
            "{}",
            sink.output_text()
        );
        assert_eq!(
            bastion_seen.lock().unwrap().tcpip_opens,
            [("127.0.0.1".to_owned(), u32::from(target_port))]
        );
        // The file panel's connection is the same handle, so it goes through the bastion too.
        assert!(transport.connection().is_some());
        transport.shutdown();
        assert_eq!(wait_end(&sink), SessionEnd::Exited(None));

        // No server at the jump host's address: the error names the jump host.
        let dead = free_port();
        let (_t, sink, _scope) = connect_opts(target_port, "tester", options(vec![hop(dead)]));
        match wait_end(&sink) {
            SessionEnd::Error(e) => {
                assert!(e.contains(&format!("jump host 127.0.0.1:{dead}")), "{e}")
            }
            other => panic!("{other:?}"),
        }

        // The jump host cannot reach the target.
        let unreachable = SshTarget {
            user: "tester".into(),
            host: "refused.example".into(),
            port: 22,
        };
        let (_t, sink, _scope) = {
            let sink = RecordingSink::default();
            let scope = TaskScope::new("ssh test");
            let transport = SshTransport::start(
                unreachable,
                options(vec![hop(bastion_port)]),
                TermSize::new(80, 24),
                Arc::new(sink.clone()),
                &scope,
            );
            (transport, sink, scope)
        };
        next_host_key(&sink).answer(HostKeyDecision::AcceptOnce);
        match wait_end(&sink) {
            SessionEnd::Error(e) => {
                assert!(
                    e.contains("refused.example:22 through the jump host"),
                    "{e}"
                );
                assert!(e.contains("could not reach it"), "{e}");
            }
            other => panic!("{other:?}"),
        }

        // The login at a jump host that wants a password is cancelled: the error names it.
        let (asking_port, _, _) = start_server_on(0, &[MethodKind::Password]);
        let (_t, sink, _scope) = connect_opts(
            target_port,
            "tester",
            options(vec![Hop {
                auth: no_keys(),
                ..hop(asking_port)
            }]),
        );
        let login = next_login(&sink).expect("the jump host's login");
        assert!(
            login.title.contains(&format!("127.0.0.1:{asking_port}")),
            "{}",
            login.title
        );
        login.answer(None);
        match wait_end(&sink) {
            SessionEnd::Error(e) => assert!(
                e.starts_with(&format!("Jump host tester@127.0.0.1:{asking_port}: ")),
                "{e}"
            ),
            other => panic!("{other:?}"),
        }
    }

    /// Keeps the test server running for manual and GUI checks:
    /// `cargo test serve_for_gui -- --ignored`, then `climinal ssh://tester@127.0.0.1:2222`
    /// (password `secret`; or `-i tests/keys/ed25519`, or `-i tests/keys/ed25519_enc` with
    /// passphrase `hunter2`).
    /// `CLIMINAL_TEST_SSH_PORT` / `CLIMINAL_TEST_SSH_SECS` override.
    #[test]
    #[ignore = "manual helper: serves until the time runs out"]
    fn serve_for_gui() {
        let env = |name: &str, default: u64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let port = u16::try_from(env("CLIMINAL_TEST_SSH_PORT", 2222)).unwrap();
        let methods = [MethodKind::PublicKey, MethodKind::Password];
        let keys = vec![
            public("ed25519", ""),
            public("ed25519_enc", ""),
            public("ed25519_enc.ppk", ""),
        ];
        // The same host key every run, so a restarted server is still trusted.
        let host_key = KeyFile::read(&fixture("ed25519"))
            .unwrap()
            .unlock(None)
            .unwrap();
        let _server = start_server_keyed(port, &methods, keys, host_key);
        println!("test SSH server on 127.0.0.1:{port} (tester / secret)");
        std::thread::sleep(Duration::from_secs(env("CLIMINAL_TEST_SSH_SECS", 120)));
    }

    #[test]
    fn closing_disconnects() {
        let (port, _) = start_server(&[MethodKind::Password]);
        let (transport, sink, _scope) = connect(port, "tester");
        answer(&next_login(&sink).expect("prompt"), &["secret"]);
        assert!(sink.wait_for(WAIT, |r| r.connected));
        assert!(transport.connection().is_some());
        transport.shutdown();
        assert!(sink.wait_for(WAIT, |r| r.end.is_some()));
        assert_eq!(sink.end(), Some(SessionEnd::Exited(None)));
        // Input after the end is refused, not queued forever.
        assert!(transport.write(b"late").is_err());
    }
}
