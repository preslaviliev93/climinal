//! SSH port forwarding (T11.1): local (`-L`), remote (`-R`) and dynamic SOCKS5 (`-D`) forwards.
//! A forward's spec is part of its bookmark (one line each, OpenSSH's syntax); its listener
//! runs in the session's transport task, and its state (listening, failed, bytes) is shared
//! with the tunnel manager through [`Tunnels`].

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ForwardKind {
    /// `-L`: a local port, connections go to `host:host_port` as seen from the server.
    Local,
    /// `-R`: a port on the server, connections come here and go to `host:host_port`.
    Remote,
    /// `-D`: a local SOCKS5 proxy; each connection names its own target.
    Dynamic,
}

impl ForwardKind {
    pub fn letter(self) -> char {
        match self {
            Self::Local => 'L',
            Self::Remote => 'R',
            Self::Dynamic => 'D',
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Remote => "Remote",
            Self::Dynamic => "SOCKS5",
        }
    }
}

/// One forward, as a bookmark line says it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Forward {
    pub kind: ForwardKind,
    /// Where it listens: an address on this machine for Local and Dynamic (unset: loopback),
    /// an address on the server for Remote (unset: the server's loopback).
    pub bind: Option<String>,
    pub port: u16,
    /// Local and Remote: where connections go. Empty for Dynamic.
    pub host: String,
    pub host_port: u16,
}

impl Forward {
    /// Parses a line: `[L|R|D] [bind:]port:host:hostport`, or `D [bind:]port`. `L` is the
    /// default; the letter may also be written `-L`, `local`, `remote`, `dynamic`.
    pub fn parse(line: &str) -> Result<Self, String> {
        let line = line.trim();
        if line.is_empty() {
            return Err("Nothing to forward".into());
        }
        let (kind, spec) = match line.split_once(char::is_whitespace) {
            Some((word, rest)) => {
                match word.trim_start_matches('-').to_ascii_lowercase().as_str() {
                    "l" | "local" => (ForwardKind::Local, rest.trim()),
                    "r" | "remote" => (ForwardKind::Remote, rest.trim()),
                    "d" | "dynamic" | "socks" | "socks5" => (ForwardKind::Dynamic, rest.trim()),
                    _ => return Err(format!("Unknown kind {word:?}: use L, R or D")),
                }
            }
            None => (ForwardKind::Local, line),
        };
        let parts = split_spec(spec);
        let port = |s: &str, what: &str| -> Result<u16, String> {
            match s.parse::<u16>() {
                Ok(p) if p > 0 => Ok(p),
                _ => Err(format!(
                    "{what} must be a number from 1 to 65535, not {s:?}"
                )),
            }
        };
        let host = |s: &str| -> Result<String, String> {
            let s = s.trim();
            if s.is_empty() || s.chars().any(char::is_whitespace) {
                return Err(format!("Not a host: {s:?}"));
            }
            Ok(s.to_owned())
        };
        match (kind, parts.as_slice()) {
            (ForwardKind::Dynamic, [p]) => Ok(Self {
                kind,
                bind: None,
                port: port(p, "The port")?,
                host: String::new(),
                host_port: 0,
            }),
            (ForwardKind::Dynamic, [b, p]) => Ok(Self {
                kind,
                bind: Some(host(b)?),
                port: port(p, "The port")?,
                host: String::new(),
                host_port: 0,
            }),
            (ForwardKind::Dynamic, _) => Err("A SOCKS5 forward is D [bind:]port".into()),
            (_, [p, h, hp]) => Ok(Self {
                kind,
                bind: None,
                port: port(p, "The listening port")?,
                host: host(h)?,
                host_port: port(hp, "The target port")?,
            }),
            (_, [b, p, h, hp]) => Ok(Self {
                kind,
                bind: Some(host(b)?),
                port: port(p, "The listening port")?,
                host: host(h)?,
                host_port: port(hp, "The target port")?,
            }),
            _ => Err(format!(
                "A forward is {} [bind:]port:host:hostport",
                kind.letter()
            )),
        }
    }

    /// Every non-empty line of a bookmark; the bad ones come back with their message.
    pub fn parse_lines(lines: &[String]) -> (Vec<Self>, Vec<(String, String)>) {
        let mut ok = Vec::new();
        let mut bad = Vec::new();
        for line in lines.iter().filter(|l| !l.trim().is_empty()) {
            match Self::parse(line) {
                Ok(f) => ok.push(f),
                Err(e) => bad.push((line.clone(), e)),
            }
        }
        (ok, bad)
    }

    /// The line form: `L 8080:localhost:80`, `R 2222:localhost:22`, `D 1080`.
    pub fn to_line(&self) -> String {
        format!("{} {}", self.kind.letter(), self.spec())
    }

    /// The spec without the kind: `[bind:]port:host:hostport`, or `[bind:]port`.
    pub fn spec(&self) -> String {
        let mut s = String::new();
        if let Some(b) = &self.bind {
            s.push_str(&bracketed(b));
            s.push(':');
        }
        s.push_str(&self.port.to_string());
        if self.kind != ForwardKind::Dynamic {
            s.push(':');
            s.push_str(&bracketed(&self.host));
            s.push(':');
            s.push_str(&self.host_port.to_string());
        }
        s
    }

    /// What the tunnel manager shows: `8080 → localhost:80`, `SOCKS5 on 1080`,
    /// `server 2222 → localhost:22`.
    pub fn describe(&self) -> String {
        let listen = match &self.bind {
            Some(b) => format!("{}:{}", bracketed(b), self.port),
            None => self.port.to_string(),
        };
        match self.kind {
            ForwardKind::Local => {
                format!("{listen} → {}:{}", bracketed(&self.host), self.host_port)
            }
            ForwardKind::Remote => format!(
                "server {listen} → {}:{}",
                bracketed(&self.host),
                self.host_port
            ),
            ForwardKind::Dynamic => format!("SOCKS5 on {listen}"),
        }
    }

    /// The address a Local or Dynamic forward listens on.
    pub fn listen_addr(&self) -> (String, u16) {
        (
            self.bind.clone().unwrap_or_else(|| "127.0.0.1".into()),
            self.port,
        )
    }

    /// The address a Remote forward asks the server to listen on.
    pub fn remote_bind(&self) -> String {
        self.bind.clone().unwrap_or_else(|| "localhost".into())
    }
}

/// `[::1]` for an IPv6 address, the host as it is otherwise.
fn bracketed(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

/// Splits `a:b:c` on colons outside `[...]`, with the brackets removed.
fn split_spec(spec: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut depth = 0;
    for c in spec.chars() {
        match c {
            '[' => depth += 1,
            ']' => depth = (depth - 1).max(0),
            ':' if depth == 0 => parts.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    parts.push(cur);
    parts
}

/// Where a forward stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelStatus {
    /// Switched off in the manager.
    Off,
    /// Waiting for the connection, or binding.
    Starting,
    Listening,
    Failed(String),
    /// The connection is down; it comes back with it.
    Stopped(String),
}

impl TunnelStatus {
    pub fn text(&self) -> String {
        match self {
            Self::Off => "Off".into(),
            Self::Starting => "Starting…".into(),
            Self::Listening => "Listening".into(),
            Self::Failed(e) => format!("Failed: {e}"),
            Self::Stopped(e) => format!("Stopped: {e}"),
        }
    }
}

/// Live counters of one forward.
#[derive(Debug, Default)]
pub struct TunnelStats {
    /// Bytes from this machine to the server side.
    pub up: AtomicU64,
    /// Bytes from the server side to this machine.
    pub down: AtomicU64,
    /// Connections carried so far.
    pub connections: AtomicU32,
    pub active: AtomicU32,
}

impl TunnelStats {
    fn opened(&self) {
        self.connections.fetch_add(1, Ordering::Relaxed);
        self.active.fetch_add(1, Ordering::Relaxed);
    }
    fn closed(&self) {
        self.active.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Tunnel {
    spec: Forward,
    enabled: bool,
    status: TunnelStatus,
    stats: Arc<TunnelStats>,
    /// Stops the listener: dropping the guard cancels the task's token.
    stop: Option<tokio_util::sync::DropGuard>,
}

/// One forward as the UI sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelView {
    pub spec: Forward,
    pub enabled: bool,
    pub status: TunnelStatus,
    pub up: u64,
    pub down: u64,
    pub connections: u32,
    pub active: u32,
}

/// What the UI asks the transport to do with a forward.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelCommand {
    /// Switch one on or off.
    Enable(usize, bool),
    /// Add one (on demand, for this session only) and start it.
    Add(Forward),
    Remove(usize),
}

/// Where a remote forward's connections go: host, port, and the counters to add them to.
type Target = (String, u16, Arc<TunnelStats>);

/// The remote forwards of a connection: the server's `(address, port)` → where connections go.
/// The client handler looks a forwarded channel up here.
#[derive(Clone, Default)]
pub struct RemoteTargets(Arc<Mutex<HashMap<(String, u32), Target>>>);

impl RemoteTargets {
    fn insert(&self, bind: String, port: u32, target: Target) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((bind, port), target);
    }

    fn remove(&self, bind: &str, port: u32) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(bind.to_owned(), port));
    }

    /// The target of a forwarded channel. Servers report the port they bound; the address as
    /// requested, or empty, or `localhost` vs `127.0.0.1`: the port alone decides when the
    /// address doesn't match.
    pub fn lookup(&self, address: &str, port: u32) -> Option<Target> {
        let map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        map.get(&(address.to_owned(), port))
            .or_else(|| map.iter().find(|((_, p), _)| *p == port).map(|(_, t)| t))
            .cloned()
    }
}

/// What a running connection offers the forwards: a way to open channels on it.
pub trait Opener: Send + Sync + 'static {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static;
    /// A `direct-tcpip` channel to `host:port`, for a connection from `from`.
    fn open(
        &self,
        host: String,
        port: u16,
        from: SocketAddr,
    ) -> impl std::future::Future<Output = Result<Self::Stream, String>> + Send;
    /// Asks the server to listen on `bind:port` (`tcpip-forward`); the port it bound.
    fn forward_remote(
        &self,
        bind: String,
        port: u16,
    ) -> impl std::future::Future<Output = Result<u32, String>> + Send;
    fn cancel_remote(
        &self,
        bind: String,
        port: u32,
    ) -> impl std::future::Future<Output = ()> + Send;
}

/// The forwards of one session, shared between its transport task and the UI.
#[derive(Clone, Default)]
pub struct Tunnels(Arc<Mutex<Vec<Tunnel>>>);

impl Tunnels {
    pub fn new(specs: Vec<Forward>) -> Self {
        let list = specs
            .into_iter()
            .map(|spec| Tunnel {
                spec,
                enabled: true,
                status: TunnelStatus::Starting,
                stats: Arc::default(),
                stop: None,
            })
            .collect();
        Self(Arc::new(Mutex::new(list)))
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    pub fn snapshot(&self) -> Vec<TunnelView> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|t| TunnelView {
                spec: t.spec.clone(),
                enabled: t.enabled,
                status: t.status.clone(),
                up: t.stats.up.load(Ordering::Relaxed),
                down: t.stats.down.load(Ordering::Relaxed),
                connections: t.stats.connections.load(Ordering::Relaxed),
                active: t.stats.active.load(Ordering::Relaxed),
            })
            .collect()
    }

    /// The failed forwards, one line each (for the pane header).
    pub fn problems(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|t| match &t.status {
                TunnelStatus::Failed(e) if t.enabled => Some(format!("{}: {e}", t.spec.describe())),
                _ => None,
            })
            .collect()
    }

    /// Starts every enabled forward on a connection that just logged in. `token` stops them
    /// all (the connection ended).
    pub fn start_all<O: Opener + Clone>(
        &self,
        opener: &O,
        remotes: &RemoteTargets,
        token: &CancellationToken,
    ) {
        let n = self.0.lock().unwrap_or_else(|e| e.into_inner()).len();
        for i in 0..n {
            self.start(i, opener, remotes, token);
        }
    }

    /// Applies what the UI asked. `opener` is `None` while disconnected.
    pub fn apply<O: Opener + Clone>(
        &self,
        cmd: TunnelCommand,
        opener: Option<&O>,
        remotes: &RemoteTargets,
        token: &CancellationToken,
    ) {
        match cmd {
            TunnelCommand::Enable(i, on) => {
                {
                    let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(t) = list.get_mut(i) else { return };
                    t.enabled = on;
                    if !on {
                        t.stop.take();
                        t.status = TunnelStatus::Off;
                        return;
                    }
                }
                match opener {
                    Some(o) => self.start(i, o, remotes, token),
                    None => self.set_status(i, TunnelStatus::Stopped("not connected".into())),
                }
            }
            TunnelCommand::Add(spec) => {
                let i = {
                    let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
                    list.push(Tunnel {
                        spec,
                        enabled: true,
                        status: TunnelStatus::Starting,
                        stats: Arc::default(),
                        stop: None,
                    });
                    list.len() - 1
                };
                match opener {
                    Some(o) => self.start(i, o, remotes, token),
                    None => self.set_status(i, TunnelStatus::Stopped("not connected".into())),
                }
            }
            TunnelCommand::Remove(i) => {
                let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
                if i < list.len() {
                    list.remove(i);
                }
            }
        }
    }

    /// Marks every running forward stopped (the connection ended); their tasks end with the
    /// connection's token.
    pub fn stop_all(&self, why: &str) {
        for t in self.0.lock().unwrap_or_else(|e| e.into_inner()).iter_mut() {
            t.stop.take();
            if t.enabled {
                t.status = TunnelStatus::Stopped(why.to_owned());
            }
        }
    }

    fn set_status(&self, i: usize, status: TunnelStatus) {
        if let Some(t) = self.0.lock().unwrap_or_else(|e| e.into_inner()).get_mut(i) {
            t.status = status;
        }
    }

    /// Starts forward `i` on the connection. Its task sets the status; the entry may have been
    /// removed meanwhile, which is fine.
    fn start<O: Opener + Clone>(
        &self,
        i: usize,
        opener: &O,
        remotes: &RemoteTargets,
        token: &CancellationToken,
    ) {
        let (spec, stats, stop) = {
            let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let Some(t) = list.get_mut(i) else { return };
            if !t.enabled {
                return;
            }
            let stop = token.child_token();
            t.stop = Some(stop.clone().drop_guard());
            t.status = TunnelStatus::Starting;
            (t.spec.clone(), Arc::clone(&t.stats), stop)
        };
        let tunnels = self.clone();
        let opener = opener.clone();
        let remotes = remotes.clone();
        tokio::spawn(async move {
            let result = match spec.kind {
                ForwardKind::Local | ForwardKind::Dynamic => {
                    let (addr, port) = spec.listen_addr();
                    match TcpListener::bind((addr.as_str(), port)).await {
                        Ok(listener) => {
                            tunnels.set_for(&spec, TunnelStatus::Listening);
                            tracing::info!(forward = %spec.to_line(), "forward listening");
                            if spec.kind == ForwardKind::Local {
                                serve_local(listener, opener, spec.clone(), stats, stop.clone())
                                    .await;
                            } else {
                                serve_socks5(listener, opener, stats, stop.clone()).await;
                            }
                            Ok(())
                        }
                        Err(e) => Err(bind_error(&addr, port, &e)),
                    }
                }
                ForwardKind::Remote => {
                    let bind = spec.remote_bind();
                    match opener.forward_remote(bind.clone(), spec.port).await {
                        Ok(bound) => {
                            // The reply carries a port only when 0 (any) was asked for.
                            let bound = if bound == 0 {
                                u32::from(spec.port)
                            } else {
                                bound
                            };
                            remotes.insert(
                                bind.clone(),
                                bound,
                                (spec.host.clone(), spec.host_port, Arc::clone(&stats)),
                            );
                            tunnels.set_for(&spec, TunnelStatus::Listening);
                            tracing::info!(forward = %spec.to_line(), bound, "remote forward set up");
                            stop.cancelled().await;
                            remotes.remove(&bind, bound);
                            opener.cancel_remote(bind, bound).await;
                            Ok(())
                        }
                        Err(e) => Err(format!("the server refused: {e}")),
                    }
                }
            };
            if let Err(e) = result {
                tracing::info!(forward = %spec.to_line(), error = %e, "forward failed");
                tunnels.set_for(&spec, TunnelStatus::Failed(e));
            } else if !stop.is_cancelled() {
                tunnels.set_for(&spec, TunnelStatus::Stopped("listener closed".into()));
            }
        });
    }

    /// Sets the status of the entry with this spec, if it still exists and is still on.
    fn set_for(&self, spec: &Forward, status: TunnelStatus) {
        if let Some(t) = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter_mut()
            .find(|t| &t.spec == spec && t.enabled)
        {
            t.status = status;
        }
    }
}

fn bind_error(addr: &str, port: u16, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::AddrInUse => format!("port {port} is in use on {addr}"),
        std::io::ErrorKind::AddrNotAvailable => {
            format!("{addr} is not an address of this machine")
        }
        std::io::ErrorKind::PermissionDenied => {
            format!("no permission to listen on {addr}:{port}")
        }
        _ => format!("cannot listen on {addr}:{port}: {e}"),
    }
}

/// Accepts connections and carries each over its own channel to the forward's target.
pub async fn serve_local<O: Opener + Clone>(
    listener: TcpListener,
    opener: O,
    spec: Forward,
    stats: Arc<TunnelStats>,
    stop: CancellationToken,
) {
    loop {
        let (socket, peer) = tokio::select! {
            () = stop.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                Err(e) => {
                    tracing::debug!("accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let _ = socket.set_nodelay(true);
        let (opener, stats, stop) = (opener.clone(), Arc::clone(&stats), stop.clone());
        let (host, port) = (spec.host.clone(), spec.host_port);
        tokio::spawn(async move {
            match opener.open(host, port, peer).await {
                Ok(channel) => {
                    stats.opened();
                    tokio::select! {
                        () = stop.cancelled() => {}
                        () = pump(socket, channel, &stats) => {}
                    }
                    stats.closed();
                }
                Err(e) => tracing::info!(%peer, "forward: cannot open the channel: {e}"),
            }
        });
    }
}

/// A SOCKS5 proxy: each connection names where it wants to go, which is opened on the server.
pub async fn serve_socks5<O: Opener + Clone>(
    listener: TcpListener,
    opener: O,
    stats: Arc<TunnelStats>,
    stop: CancellationToken,
) {
    loop {
        let (socket, peer) = tokio::select! {
            () = stop.cancelled() => return,
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                Err(e) => {
                    tracing::debug!("accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                }
            },
        };
        let _ = socket.set_nodelay(true);
        let (opener, stats, stop) = (opener.clone(), Arc::clone(&stats), stop.clone());
        tokio::spawn(async move {
            let mut socket = socket;
            let (host, port) = match socks5_request(&mut socket).await {
                Ok(t) => t,
                Err(e) => {
                    tracing::debug!(%peer, "socks5: {e}");
                    return;
                }
            };
            match opener.open(host, port, peer).await {
                Ok(channel) => {
                    if socks5_reply(&mut socket, 0).await.is_err() {
                        return;
                    }
                    stats.opened();
                    tokio::select! {
                        () = stop.cancelled() => {}
                        () = pump(socket, channel, &stats) => {}
                    }
                    stats.closed();
                }
                Err(e) => {
                    tracing::info!(%peer, "socks5: cannot open the channel: {e}");
                    // 5: connection refused.
                    let _ = socks5_reply(&mut socket, 5).await;
                }
            }
        });
    }
}

/// Reads a SOCKS5 greeting and CONNECT request (RFC 1928), answering the greeting with "no
/// authentication". Returns the target. The reply to the request is sent by [`socks5_reply`].
pub async fn socks5_request<S: AsyncRead + AsyncWrite + Unpin>(
    s: &mut S,
) -> Result<(String, u16), String> {
    let io = |e: std::io::Error| e.to_string();
    let mut head = [0u8; 2];
    s.read_exact(&mut head).await.map_err(io)?;
    if head[0] != 5 {
        return Err(format!("not SOCKS5 (version {})", head[0]));
    }
    let mut methods = vec![0u8; usize::from(head[1])];
    s.read_exact(&mut methods).await.map_err(io)?;
    if !methods.contains(&0) {
        s.write_all(&[5, 0xff]).await.map_err(io)?;
        return Err("the client wants authentication".into());
    }
    s.write_all(&[5, 0]).await.map_err(io)?;
    let mut req = [0u8; 4];
    s.read_exact(&mut req).await.map_err(io)?;
    if req[0] != 5 {
        return Err("bad request version".into());
    }
    if req[1] != 1 {
        // Only CONNECT; 7: command not supported.
        s.write_all(&[5, 7, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .map_err(io)?;
        return Err(format!("command {} not supported", req[1]));
    }
    let host = match req[3] {
        1 => {
            let mut a = [0u8; 4];
            s.read_exact(&mut a).await.map_err(io)?;
            std::net::Ipv4Addr::from(a).to_string()
        }
        3 => {
            let mut len = [0u8; 1];
            s.read_exact(&mut len).await.map_err(io)?;
            let mut name = vec![0u8; usize::from(len[0])];
            s.read_exact(&mut name).await.map_err(io)?;
            String::from_utf8_lossy(&name).into_owned()
        }
        4 => {
            let mut a = [0u8; 16];
            s.read_exact(&mut a).await.map_err(io)?;
            std::net::Ipv6Addr::from(a).to_string()
        }
        other => {
            s.write_all(&[5, 8, 0, 1, 0, 0, 0, 0, 0, 0])
                .await
                .map_err(io)?;
            return Err(format!("address type {other} not supported"));
        }
    };
    let mut p = [0u8; 2];
    s.read_exact(&mut p).await.map_err(io)?;
    Ok((host, u16::from_be_bytes(p)))
}

/// The reply to a CONNECT: `code` 0 = succeeded, 5 = connection refused.
pub async fn socks5_reply<S: AsyncWrite + Unpin>(s: &mut S, code: u8) -> std::io::Result<()> {
    s.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
    s.flush().await
}

/// Copies both ways until both sides are done, counting bytes: `a` is the local side (its
/// reads are `up`), `b` the server side.
pub async fn pump<A, B>(a: A, b: B, stats: &TunnelStats)
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    let (mut ar, mut aw) = tokio::io::split(a);
    let (mut br, mut bw) = tokio::io::split(b);
    let up = async {
        copy_counting(&mut ar, &mut bw, &stats.up).await;
        let _ = bw.shutdown().await;
    };
    let down = async {
        copy_counting(&mut br, &mut aw, &stats.down).await;
        let _ = aw.shutdown().await;
    };
    tokio::join!(up, down);
}

async fn copy_counting<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    r: &mut R,
    w: &mut W,
    count: &AtomicU64,
) {
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if w.write_all(&buf[..n]).await.is_err() || w.flush().await.is_err() {
                    break;
                }
                count.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
    }
}

/// Bytes as `1.2 MB`, for the manager.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// An opener over a logged-in russh connection.
#[derive(Clone)]
pub struct SshOpener(pub super::ssh::Connection);

impl Opener for SshOpener {
    type Stream = russh::ChannelStream<russh::client::Msg>;

    async fn open(
        &self,
        host: String,
        port: u16,
        from: SocketAddr,
    ) -> Result<Self::Stream, String> {
        self.0
            .channel_open_direct_tcpip(
                host,
                u32::from(port),
                from.ip().to_string(),
                u32::from(from.port()),
            )
            .await
            .map(russh::Channel::into_stream)
            .map_err(|e| e.to_string())
    }

    async fn forward_remote(&self, bind: String, port: u16) -> Result<u32, String> {
        self.0
            .tcpip_forward(bind, u32::from(port))
            .await
            .map_err(|e| e.to_string())
    }

    async fn cancel_remote(&self, bind: String, port: u32) {
        let _ = self.0.cancel_tcpip_forward(bind, port).await;
    }
}

/// Serves one `forwarded-tcpip` channel the server opened for a remote forward: connects to
/// the forward's target here and pumps.
pub async fn serve_forwarded<S>(channel: S, host: String, port: u16, stats: Arc<TunnelStats>)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    match TcpStream::connect((host.as_str(), port)).await {
        Ok(socket) => {
            let _ = socket.set_nodelay(true);
            stats.opened();
            // The channel is the server side here: what it sends comes "down".
            pump(socket, channel, &stats).await;
            stats.closed();
        }
        Err(e) => tracing::info!(%host, port, "remote forward: cannot connect here: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    fn f(line: &str) -> Forward {
        Forward::parse(line).unwrap_or_else(|e| panic!("{line:?}: {e}"))
    }

    #[test]
    fn parses_openssh_style_lines() {
        let local = f("8080:localhost:80");
        assert_eq!(local.kind, ForwardKind::Local);
        assert_eq!(
            (local.port, local.host.as_str(), local.host_port),
            (8080, "localhost", 80)
        );
        assert_eq!(local.bind, None);
        assert_eq!(f("L 8080:localhost:80"), local);
        assert_eq!(f("-L 8080:localhost:80"), local);
        assert_eq!(f("local  8080:localhost:80 "), local);
        assert_eq!(local.to_line(), "L 8080:localhost:80");
        assert_eq!(local.describe(), "8080 → localhost:80");
        assert_eq!(local.listen_addr(), ("127.0.0.1".into(), 8080));

        let bound = f("0.0.0.0:8080:10.0.0.5:443");
        assert_eq!(bound.bind.as_deref(), Some("0.0.0.0"));
        assert_eq!(bound.listen_addr(), ("0.0.0.0".into(), 8080));
        assert_eq!(bound.to_line(), "L 0.0.0.0:8080:10.0.0.5:443");

        let v6 = f("R [::1]:2222:[fe80::1]:22");
        assert_eq!(v6.kind, ForwardKind::Remote);
        assert_eq!(v6.bind.as_deref(), Some("::1"));
        assert_eq!(v6.host, "fe80::1");
        assert_eq!(v6.to_line(), "R [::1]:2222:[fe80::1]:22");
        assert_eq!(f("R 2222:localhost:22").remote_bind(), "localhost");

        let socks = f("D 1080");
        assert_eq!(socks.kind, ForwardKind::Dynamic);
        assert_eq!(socks.port, 1080);
        assert_eq!(socks.describe(), "SOCKS5 on 1080");
        assert_eq!(
            f("dynamic 127.0.0.1:1080").bind.as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(f("D 1080").to_line(), "D 1080");

        for bad in [
            "",
            "X 1:2:3",
            "8080",
            "8080:localhost",
            "0:localhost:80",
            "70000:localhost:80",
            "8080::80",
            "8080:my host:80",
            "D 1080:localhost:80",
            "D abc",
        ] {
            assert!(Forward::parse(bad).is_err(), "{bad:?} should not parse");
        }
        let (ok, bad) = Forward::parse_lines(&["8080:a:80".into(), "".into(), "nope".into()]);
        assert_eq!(ok.len(), 1);
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].0, "nope");
    }

    /// An opener whose "channels" are in-memory pipes to an echo, noting what was asked.
    #[derive(Clone, Default)]
    struct EchoOpener {
        asked: Arc<Mutex<Vec<(String, u16)>>>,
        refuse: bool,
    }

    impl Opener for EchoOpener {
        type Stream = tokio::io::DuplexStream;
        async fn open(
            &self,
            host: String,
            port: u16,
            _from: SocketAddr,
        ) -> Result<Self::Stream, String> {
            self.asked.lock().unwrap().push((host, port));
            if self.refuse {
                return Err("refused".into());
            }
            let (ours, theirs) = duplex(64 * 1024);
            tokio::spawn(async move {
                let (mut r, mut w) = tokio::io::split(theirs);
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
            Ok(ours)
        }
        async fn forward_remote(&self, _bind: String, port: u16) -> Result<u32, String> {
            Ok(u32::from(port))
        }
        async fn cancel_remote(&self, _bind: String, _port: u32) {}
    }

    async fn talk(port: u16, send: &[u8]) -> Vec<u8> {
        let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        c.write_all(send).await.unwrap();
        let mut got = vec![0u8; send.len()];
        c.read_exact(&mut got).await.unwrap();
        got
    }

    async fn settle() {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    }

    #[test]
    fn a_local_forward_carries_connections_and_counts_bytes() {
        let rt = crate::runtime::handle();
        rt.block_on(async {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let opener = EchoOpener::default();
            let stats = Arc::new(TunnelStats::default());
            let stop = CancellationToken::new();
            let spec = f("1:web.internal:80");
            tokio::spawn(serve_local(
                listener,
                opener.clone(),
                spec,
                Arc::clone(&stats),
                stop.clone(),
            ));
            assert_eq!(
                talk(port, b"GET / HTTP/1.0\r\n\r\n").await,
                b"GET / HTTP/1.0\r\n\r\n"
            );
            assert_eq!(talk(port, b"again").await, b"again");
            settle().await;
            assert_eq!(
                opener.asked.lock().unwrap()[0],
                ("web.internal".to_owned(), 80)
            );
            assert_eq!(stats.connections.load(Ordering::Relaxed), 2);
            assert_eq!(stats.up.load(Ordering::Relaxed), 18 + 5);
            assert_eq!(stats.down.load(Ordering::Relaxed), 18 + 5);
            stop.cancel();
            settle().await;
            assert!(
                TcpStream::connect(("127.0.0.1", port)).await.is_err(),
                "the listener closed"
            );
        });
    }

    #[test]
    fn socks5_connect_names_the_target() {
        let rt = crate::runtime::handle();
        rt.block_on(async {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let opener = EchoOpener::default();
            let stats = Arc::new(TunnelStats::default());
            let stop = CancellationToken::new();
            tokio::spawn(serve_socks5(
                listener,
                opener.clone(),
                Arc::clone(&stats),
                stop.clone(),
            ));
            let mut c = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            // Greeting: version 5, one method, "no auth".
            c.write_all(&[5, 1, 0]).await.unwrap();
            let mut reply = [0u8; 2];
            c.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply, [5, 0]);
            // CONNECT example.org:443 by name.
            let mut req = vec![5, 1, 0, 3, 11];
            req.extend_from_slice(b"example.org");
            req.extend_from_slice(&443u16.to_be_bytes());
            c.write_all(&req).await.unwrap();
            let mut reply = [0u8; 10];
            c.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply[..2], [5, 0]);
            c.write_all(b"hello").await.unwrap();
            let mut got = [0u8; 5];
            c.read_exact(&mut got).await.unwrap();
            assert_eq!(&got, b"hello");
            assert_eq!(
                opener.asked.lock().unwrap()[0],
                ("example.org".to_owned(), 443)
            );

            // IPv4 form, refused by the "server": reply 5.
            let refusing = EchoOpener {
                refuse: true,
                ..Default::default()
            };
            let l2 = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let p2 = l2.local_addr().unwrap().port();
            tokio::spawn(serve_socks5(
                l2,
                refusing,
                Arc::new(TunnelStats::default()),
                stop.clone(),
            ));
            let mut c = TcpStream::connect(("127.0.0.1", p2)).await.unwrap();
            c.write_all(&[5, 1, 0]).await.unwrap();
            c.read_exact(&mut [0u8; 2]).await.unwrap();
            c.write_all(&[5, 1, 0, 1, 10, 0, 0, 5, 0, 80])
                .await
                .unwrap();
            let mut reply = [0u8; 10];
            c.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply[1], 5);
            stop.cancel();
        });
    }

    #[test]
    fn tunnels_track_state_and_commands() {
        let rt = crate::runtime::handle();
        rt.block_on(async {
            let taken = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let busy = taken.local_addr().unwrap().port();
            let free = {
                let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                l.local_addr().unwrap().port()
            };
            let tunnels = Tunnels::new(vec![
                f(&format!("{busy}:a:1")),
                f(&format!("{free}:b:2")),
                f("R 2222:localhost:22"),
            ]);
            let opener = EchoOpener::default();
            let remotes = RemoteTargets::default();
            let token = CancellationToken::new();
            tunnels.start_all(&opener, &remotes, &token);
            settle().await;
            let v = tunnels.snapshot();
            assert!(
                matches!(&v[0].status, TunnelStatus::Failed(e) if e.contains("in use")),
                "{:?}",
                v[0]
            );
            assert_eq!(v[1].status, TunnelStatus::Listening);
            assert_eq!(v[2].status, TunnelStatus::Listening);
            assert_eq!(tunnels.problems().len(), 1);
            assert!(remotes.lookup("localhost", 2222).is_some());
            assert!(
                remotes.lookup("", 2222).is_some(),
                "the port alone finds it"
            );

            tunnels.apply(
                TunnelCommand::Enable(1, false),
                Some(&opener),
                &remotes,
                &token,
            );
            settle().await;
            assert_eq!(tunnels.snapshot()[1].status, TunnelStatus::Off);
            assert!(TcpStream::connect(("127.0.0.1", free)).await.is_err());
            tunnels.apply(
                TunnelCommand::Enable(1, true),
                Some(&opener),
                &remotes,
                &token,
            );
            settle().await;
            assert_eq!(tunnels.snapshot()[1].status, TunnelStatus::Listening);
            assert_eq!(talk(free, b"x").await, b"x");

            let socks = {
                let l = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
                l.local_addr().unwrap().port()
            };
            tunnels.apply(
                TunnelCommand::Add(f(&format!("D {socks}"))),
                Some(&opener),
                &remotes,
                &token,
            );
            settle().await;
            assert_eq!(tunnels.snapshot().len(), 4);
            assert_eq!(tunnels.snapshot()[3].status, TunnelStatus::Listening);
            tunnels.apply(TunnelCommand::Remove(3), Some(&opener), &remotes, &token);
            assert_eq!(tunnels.snapshot().len(), 3);
            settle().await;
            assert!(
                TcpStream::connect(("127.0.0.1", socks)).await.is_err(),
                "removing closes the listener"
            );

            // The connection ends: everything stops, the remote entry is forgotten.
            token.cancel();
            tunnels.stop_all("connection lost");
            settle().await;
            assert!(matches!(
                tunnels.snapshot()[1].status,
                TunnelStatus::Stopped(_)
            ));
            assert!(remotes.lookup("localhost", 2222).is_none());
            assert!(TcpStream::connect(("127.0.0.1", free)).await.is_err());
        });
    }

    #[test]
    fn bytes_read_well() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(999), "999 B");
        assert_eq!(human_bytes(1_500), "1.5 KB");
        assert_eq!(human_bytes(2_340_000), "2.3 MB");
    }
}
