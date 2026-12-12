//! [`RemoteFs`] without SFTP (T8.5): files go over the SCP protocol (`scp -f` to read,
//! `scp -t` to write) on exec channels of the pane's connection, and everything else runs as
//! shell commands: `ls -la` (parsed, best effort), `mkdir`, `mv`, `rm`, `rmdir`, `chmod`. For
//! servers whose `sftp` subsystem is off, and small devices that only have `scp`.
//!
//! One channel per file and per command: a folder transfer walks the folder with `ls` and copies
//! file by file (the queue does that for every protocol), so `scp -r` isn't needed. Modes and
//! times aren't carried over (no `-p`), the same as the SFTP path.

use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::{Context, Poll, ready};
use std::time::{Duration, SystemTime};

use russh::ChannelMsg;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use super::{Entry, EntryKind, FsError, FsErrorKind, FsFuture, Reader, RemoteFs, Writer, parent};
use crate::transport::ssh::Connection;

/// How long a plain command (`ls`, `mkdir`, …) may take.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Whether `ls` takes `--time-style=full-iso` (GNU) or not (busybox and others).
const LS_UNKNOWN: u8 = 0;
const LS_GNU: u8 = 1;
const LS_PLAIN: u8 = 2;

/// A server's files over SCP and shell commands.
pub struct ScpFs {
    connection: Connection,
    ls: AtomicU8,
}

/// What a command printed, and how it ended.
#[derive(Debug, Default)]
struct Output {
    stdout: String,
    stderr: String,
    status: Option<u32>,
}

impl ScpFs {
    /// For a one-off transfer: nothing is checked until it is used.
    pub fn new(connection: &Connection) -> Self {
        Self {
            connection: connection.clone(),
            ls: AtomicU8::new(LS_UNKNOWN),
        }
    }

    /// Checks that commands run on the connection (SCP itself is only tried per file).
    pub async fn open(connection: &Connection) -> Result<Self, FsError> {
        let fs = Self::new(connection);
        let out = fs.run("pwd").await?;
        if out.status != Some(0) || !out.stdout.trim().starts_with('/') {
            return Err(FsError::new(
                FsErrorKind::Connection,
                "The server doesn't run commands for file transfers",
            ));
        }
        Ok(fs)
    }

    async fn channel(&self) -> Result<russh::Channel<russh::client::Msg>, FsError> {
        self.connection.channel_open_session().await.map_err(|e| {
            FsError::new(
                FsErrorKind::Connection,
                format!("Cannot open a channel: {e}"),
            )
        })
    }

    /// Runs `command` and collects its output.
    async fn run(&self, command: &str) -> Result<Output, FsError> {
        let mut channel = self.channel().await?;
        channel.exec(true, command.as_bytes()).await.map_err(|e| {
            FsError::new(
                FsErrorKind::Connection,
                format!("Cannot run a command: {e}"),
            )
        })?;
        let collect = async {
            let mut out = Output::default();
            let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
            while let Some(msg) = channel.wait().await {
                match msg {
                    ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
                    ChannelMsg::ExtendedData { data, .. } => stderr.extend_from_slice(&data),
                    ChannelMsg::ExitStatus { exit_status } => out.status = Some(exit_status),
                    ChannelMsg::Failure => {
                        return Err(FsError::new(
                            FsErrorKind::Connection,
                            "The server refused to run a command",
                        ));
                    }
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
            out.stdout = String::from_utf8_lossy(&stdout).into_owned();
            out.stderr = String::from_utf8_lossy(&stderr).into_owned();
            Ok(out)
        };
        tokio::time::timeout(COMMAND_TIMEOUT, collect)
            .await
            .map_err(|_| {
                FsError::new(FsErrorKind::Connection, "The server didn't answer in time")
            })?
    }

    /// Runs `command` about `path`; a failure becomes an error saying why.
    async fn check(&self, command: &str, path: &str) -> Result<String, FsError> {
        let out = self.run(command).await?;
        if out.status == Some(0) {
            Ok(out.stdout)
        } else {
            Err(command_error(&out.stderr).at(path))
        }
    }

    /// Starts `command` and hands over its input and output (for SCP).
    async fn stream(
        &self,
        command: &str,
    ) -> Result<russh::ChannelStream<russh::client::Msg>, FsError> {
        let channel = self.channel().await?;
        channel
            .exec(false, command.as_bytes())
            .await
            .map_err(|e| FsError::new(FsErrorKind::Connection, format!("Cannot start scp: {e}")))?;
        Ok(channel.into_stream())
    }

    /// `ls -la` of `target` (with `-d`: the entry itself), in UTC so times are exact.
    async fn ls(&self, target: &str, dir_itself: bool) -> Result<Vec<Entry>, FsError> {
        let flags = if dir_itself { "-lad" } else { "-la" };
        let quoted = arg(target);
        if self.ls.load(Ordering::Relaxed) != LS_PLAIN {
            let out = self
                .run(&format!(
                    "TZ=UTC0 LC_ALL=C ls {flags} --time-style=full-iso {quoted}"
                ))
                .await?;
            if out.status == Some(0) {
                self.ls.store(LS_GNU, Ordering::Relaxed);
                return Ok(parse_listing(&out.stdout, true, SystemTime::now()));
            }
            let unsupported = [
                "unrecognized option",
                "invalid option",
                "unknown option",
                "time-style",
            ]
            .iter()
            .any(|s| out.stderr.contains(s));
            if !unsupported || self.ls.load(Ordering::Relaxed) == LS_GNU {
                return Err(command_error(&out.stderr).at(target));
            }
            self.ls.store(LS_PLAIN, Ordering::Relaxed);
        }
        let out = self
            .check(&format!("TZ=UTC0 LC_ALL=C ls {flags} {quoted}"), target)
            .await?;
        Ok(parse_listing(&out, false, SystemTime::now()))
    }
}

/// `s` in single quotes for a POSIX shell.
pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// A path as a command argument: quoted, and never mistaken for an option.
fn arg(path: &str) -> String {
    if path.starts_with('-') {
        quote(&format!("./{path}"))
    } else {
        quote(path)
    }
}

/// What a failed command said, as an error: `ls: cannot access '/x': No such file or
/// directory` → not found, "No such file or directory".
fn command_error(stderr: &str) -> FsError {
    let line = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("The command failed");
    let kind = if line.contains("No such file") || line.contains("not found") {
        FsErrorKind::NotFound
    } else if line.contains("Permission denied") || line.contains("Operation not permitted") {
        FsErrorKind::PermissionDenied
    } else {
        FsErrorKind::Other
    };
    let message = line
        .rsplit(": ")
        .next()
        .filter(|m| !m.is_empty())
        .unwrap_or(line);
    FsError::new(kind, message)
}

/// The lines of `ls -la` as entries (without `.` and `..`); lines that don't parse are left out.
pub fn parse_listing(text: &str, full_iso: bool, now: SystemTime) -> Vec<Entry> {
    text.lines()
        .filter_map(|l| parse_ls_line(l, full_iso, now))
        .filter(|e| e.name != "." && e.name != "..")
        .collect()
}

/// The next whitespace-separated field of `rest`, and what follows it.
fn field(rest: &str) -> Option<(&str, &str)> {
    let rest = rest.trim_start_matches(' ');
    if rest.is_empty() {
        return None;
    }
    let end = rest.find(' ').unwrap_or(rest.len());
    Some((&rest[..end], &rest[end..]))
}

/// One line of `ls -l`: `drwxr-xr-x 2 user group 4096 2026-12-11 23:52:01.123 +0000 name`
/// (`--time-style=full-iso`) or `-rw-r--r-- 1 user group 12 Dec 11 23:52 name` (plain; a year
/// instead of the time for old files). Device files have `major, minor` for the size.
pub fn parse_ls_line(line: &str, full_iso: bool, now: SystemTime) -> Option<Entry> {
    let (perms, rest) = field(line)?;
    if perms.len() < 10 || perms.starts_with("total") {
        return None;
    }
    let (_links, rest) = field(rest)?;
    let (owner, rest) = field(rest)?;
    let (group, rest) = field(rest)?;
    let (size, mut rest) = field(rest)?;
    let size = if size.ends_with(',') {
        // A device: "major, minor".
        rest = field(rest)?.1;
        0
    } else {
        size.parse().ok()?
    };
    let modified;
    if full_iso {
        let (date, r) = field(rest)?;
        let (time, r) = field(r)?;
        let (zone, r) = field(r)?;
        modified = iso_time(date, time, zone);
        rest = r;
    } else {
        let (month, r) = field(rest)?;
        let (day, r) = field(r)?;
        let (time_or_year, r) = field(r)?;
        modified = plain_time(month, day, time_or_year, now);
        rest = r;
    }
    // Exactly one space before the name (names may start with spaces).
    let mut name = rest.strip_prefix(' ')?;
    let kind = match perms.as_bytes()[0] {
        b'd' => EntryKind::Dir,
        b'-' => EntryKind::File,
        b'l' => {
            if let Some(i) = name.find(" -> ") {
                name = &name[..i];
            }
            EntryKind::Symlink
        }
        _ => EntryKind::Other,
    };
    if name.is_empty() {
        return None;
    }
    Some(Entry {
        name: name.to_owned(),
        kind,
        size,
        modified,
        mode: mode_bits(&perms[1..10]),
        owner: Some(owner.to_owned()),
        group: Some(group.to_owned()),
    })
}

/// `rwxr-sr-t` → `0o3755`.
fn mode_bits(p: &str) -> Option<u32> {
    let b = p.as_bytes();
    if b.len() != 9 {
        return None;
    }
    let mut mode = 0;
    for (i, &c) in b.iter().enumerate() {
        let bit = 1 << (8 - i);
        match (i % 3, c) {
            (0, b'r') | (1, b'w') => mode |= bit,
            (2, b'x') => mode |= bit,
            (2, b's' | b't') => {
                mode |= bit | special(i);
            }
            (2, b'S' | b'T') => mode |= special(i),
            (_, b'-') => {}
            _ => return None,
        }
    }
    Some(mode)
}

/// The setuid / setgid / sticky bit for the `x` column at `i`.
fn special(i: usize) -> u32 {
    match i {
        2 => 0o4000,
        5 => 0o2000,
        _ => 0o1000,
    }
}

/// Days since 1970-01-01 of a date (H. Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from((m + 9) % 12);
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The year of a day since 1970-01-01.
fn year_of(days: i64) -> i64 {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    yoe + era * 400 + i64::from(mp >= 10)
}

fn at(secs: i64) -> Option<SystemTime> {
    let secs = u64::try_from(secs).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
}

/// `2026-12-11` `23:52:01.123456789` `+0200`.
fn iso_time(date: &str, time: &str, zone: &str) -> Option<SystemTime> {
    let mut d = date.split('-');
    let (y, m, day) = (
        d.next()?.parse::<i64>().ok()?,
        d.next()?.parse::<u32>().ok()?,
        d.next()?.parse::<u32>().ok()?,
    );
    let mut t = time.split(['.', ':']);
    let (hh, mm, ss) = (
        t.next()?.parse::<i64>().ok()?,
        t.next()?.parse::<i64>().ok()?,
        t.next()?.parse::<i64>().ok()?,
    );
    let sign = match zone.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let z = zone.get(1..5)?;
    let offset = sign * (z[..2].parse::<i64>().ok()? * 3600 + z[2..].parse::<i64>().ok()? * 60);
    at(days_from_civil(y, m, day) * 86_400 + hh * 3600 + mm * 60 + ss - offset)
}

/// `Dec` `11` `23:52` (this year, or last year if that would be in the future) or `Dec` `11`
/// `2025`; in UTC (the listing runs with `TZ=UTC0`).
fn plain_time(month: &str, day: &str, time_or_year: &str, now: SystemTime) -> Option<SystemTime> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let m = MONTHS.iter().position(|&n| n == month)? as u32 + 1;
    let d: u32 = day.parse().ok()?;
    if let Some((hh, mm)) = time_or_year.split_once(':') {
        let (hh, mm): (i64, i64) = (hh.parse().ok()?, mm.parse().ok()?);
        let now_secs =
            i64::try_from(now.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs()).ok()?;
        let year = year_of(now_secs.div_euclid(86_400));
        let secs = |y| days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60;
        let mut t = secs(year);
        if t > now_secs + 86_400 {
            t = secs(year - 1);
        }
        at(t)
    } else {
        at(days_from_civil(time_or_year.parse().ok()?, m, d) * 86_400)
    }
}

/// Reads the server's one-byte answer: 0 is fine; 1 and 2 carry a message line.
async fn ack<S: AsyncRead + Unpin>(stream: &mut S) -> Result<(), FsError> {
    let mut b = [0u8; 1];
    if stream.read(&mut b).await.map_err(lost)? == 0 {
        return Err(no_scp());
    }
    match b[0] {
        0 => Ok(()),
        1 | 2 => Err(scp_error(&read_line(stream).await?)),
        _ => Err(FsError::new(
            FsErrorKind::Connection,
            "scp answered something unexpected",
        )),
    }
}

async fn read_line<S: AsyncRead + Unpin>(stream: &mut S) -> Result<String, FsError> {
    let mut line = Vec::new();
    let mut b = [0u8; 1];
    loop {
        if stream.read(&mut b).await.map_err(lost)? == 0 || b[0] == b'\n' {
            break;
        }
        line.push(b[0]);
        if line.len() > 64 * 1024 {
            return Err(FsError::new(
                FsErrorKind::Connection,
                "scp sent an overlong line",
            ));
        }
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

fn lost(e: io::Error) -> FsError {
    FsError::new(
        FsErrorKind::Connection,
        format!("The connection failed: {e}"),
    )
}

fn no_scp() -> FsError {
    FsError::new(
        FsErrorKind::Connection,
        "scp isn't available on the server (it ended without answering)",
    )
}

/// `scp: /x: No such file or directory`.
fn scp_error(message: &str) -> FsError {
    let mut e = command_error(message);
    if e.message.is_empty() {
        e.message = "scp failed".into();
    }
    e
}

/// Asks an `scp -f` for its file: returns its size once the data is about to come.
pub async fn source_start<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
) -> Result<u64, FsError> {
    stream.write_all(&[0]).await.map_err(lost)?;
    stream.flush().await.map_err(lost)?;
    loop {
        let mut b = [0u8; 1];
        if stream.read(&mut b).await.map_err(lost)? == 0 {
            return Err(no_scp());
        }
        let line = read_line(stream).await?;
        match b[0] {
            // `C0644 1234 name`
            b'C' => {
                let mut parts = line.splitn(3, ' ');
                let _mode = parts.next();
                let size = parts.next().and_then(|s| s.parse().ok()).ok_or_else(|| {
                    FsError::new(FsErrorKind::Connection, "scp sent a bad header")
                })?;
                stream.write_all(&[0]).await.map_err(lost)?;
                stream.flush().await.map_err(lost)?;
                return Ok(size);
            }
            // Times (with -p): fine, go on.
            b'T' => {
                stream.write_all(&[0]).await.map_err(lost)?;
                stream.flush().await.map_err(lost)?;
            }
            1 | 2 => return Err(scp_error(&line)),
            b'D' => {
                return Err(FsError::new(FsErrorKind::Other, "It is a folder"));
            }
            _ => {
                return Err(FsError::new(
                    FsErrorKind::Connection,
                    "scp sent something unexpected",
                ));
            }
        }
    }
}

/// Tells an `scp -t <folder>` a file `name` of `size` bytes is coming.
pub async fn sink_start<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    name: &str,
    size: u64,
) -> Result<(), FsError> {
    ack(stream).await?;
    stream
        .write_all(format!("C0644 {size} {name}\n").as_bytes())
        .await
        .map_err(lost)?;
    stream.flush().await.map_err(lost)?;
    ack(stream).await
}

fn io_err(kind: io::ErrorKind, message: &str) -> io::Error {
    io::Error::new(kind, message.to_owned())
}

/// A file coming from `scp -f`: exactly its size, then the server's status byte.
pub struct ScpReader<S> {
    stream: S,
    remaining: u64,
    done: bool,
}

impl<S> ScpReader<S> {
    pub fn new(stream: S, size: u64) -> Self {
        Self {
            stream,
            remaining: size,
            done: false,
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for ScpReader<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.done || buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if this.remaining > 0 {
            let want = usize::try_from(this.remaining)
                .unwrap_or(usize::MAX)
                .min(buf.remaining());
            let mut limited = ReadBuf::new(buf.initialize_unfilled_to(want));
            ready!(Pin::new(&mut this.stream).poll_read(cx, &mut limited))?;
            let n = limited.filled().len();
            if n == 0 {
                return Poll::Ready(Err(io_err(
                    io::ErrorKind::UnexpectedEof,
                    "the connection closed before the whole file came",
                )));
            }
            buf.advance(n);
            this.remaining -= n as u64;
            return Poll::Ready(Ok(()));
        }
        // All of it came: the status byte says whether the server could read it all.
        let mut status = [0u8; 1];
        let mut sb = ReadBuf::new(&mut status);
        ready!(Pin::new(&mut this.stream).poll_read(cx, &mut sb))?;
        this.done = true;
        match sb.filled().first() {
            None | Some(0) => {
                // Our "fine" lets scp end cleanly; if it can't go now, closing does the same.
                let _ = Pin::new(&mut this.stream).poll_write(cx, &[0]);
                Poll::Ready(Ok(()))
            }
            Some(_) => Poll::Ready(Err(io_err(
                io::ErrorKind::Other,
                "the server couldn't read the whole file",
            ))),
        }
    }
}

enum Finish {
    Data,
    SendZero,
    Flush,
    Ack,
    Message(Vec<u8>),
    Close,
    Done,
}

/// A file going to `scp -t`: exactly the announced size; shutting down waits for the server
/// to say it is written.
pub struct ScpWriter<S> {
    stream: S,
    remaining: u64,
    state: Finish,
}

impl<S> ScpWriter<S> {
    pub fn new(stream: S, size: u64) -> Self {
        Self {
            stream,
            remaining: size,
            state: Finish::Data,
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncWrite for ScpWriter<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if buf.len() as u64 > this.remaining {
            return Poll::Ready(Err(io_err(
                io::ErrorKind::InvalidInput,
                "the file grew while it was being sent",
            )));
        }
        let n = ready!(Pin::new(&mut this.stream).poll_write(cx, buf))?;
        this.remaining -= n as u64;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        loop {
            match &mut this.state {
                Finish::Data => {
                    if this.remaining != 0 {
                        return Poll::Ready(Err(io_err(
                            io::ErrorKind::UnexpectedEof,
                            "the file shrank while it was being sent",
                        )));
                    }
                    this.state = Finish::SendZero;
                }
                Finish::SendZero => {
                    if ready!(Pin::new(&mut this.stream).poll_write(cx, &[0]))? == 1 {
                        this.state = Finish::Flush;
                    }
                }
                Finish::Flush => {
                    ready!(Pin::new(&mut this.stream).poll_flush(cx))?;
                    this.state = Finish::Ack;
                }
                Finish::Ack => {
                    let mut b = [0u8; 1];
                    let mut rb = ReadBuf::new(&mut b);
                    ready!(Pin::new(&mut this.stream).poll_read(cx, &mut rb))?;
                    match rb.filled().first() {
                        None => {
                            return Poll::Ready(Err(io_err(
                                io::ErrorKind::UnexpectedEof,
                                "scp ended before saying the file was written",
                            )));
                        }
                        Some(0) => this.state = Finish::Close,
                        Some(_) => this.state = Finish::Message(Vec::new()),
                    }
                }
                Finish::Message(line) => {
                    let mut b = [0u8; 1];
                    let mut rb = ReadBuf::new(&mut b);
                    ready!(Pin::new(&mut this.stream).poll_read(cx, &mut rb))?;
                    match rb.filled().first() {
                        Some(&c) if c != b'\n' && line.len() < 4096 => line.push(c),
                        _ => {
                            let text = String::from_utf8_lossy(line).into_owned();
                            this.state = Finish::Done;
                            return Poll::Ready(Err(io_err(
                                io::ErrorKind::Other,
                                &scp_error(&text).message,
                            )));
                        }
                    }
                }
                Finish::Close => {
                    ready!(Pin::new(&mut this.stream).poll_shutdown(cx))?;
                    this.state = Finish::Done;
                }
                Finish::Done => return Poll::Ready(Ok(())),
            }
        }
    }
}

impl RemoteFs for ScpFs {
    fn home(&self) -> FsFuture<'_, String> {
        Box::pin(async move { Ok(self.check("pwd", "~").await?.trim().to_owned()) })
    }

    fn list<'a>(&'a self, dir: &'a str) -> FsFuture<'a, Vec<Entry>> {
        Box::pin(async move {
            // The trailing slash lists what a link to a folder points to.
            let target = if dir.ends_with('/') {
                dir.to_owned()
            } else {
                format!("{dir}/")
            };
            self.ls(&target, false).await.map_err(|mut e| {
                e.message = e.message.replacen(&target, dir, 1);
                e
            })
        })
    }

    fn stat<'a>(&'a self, path: &'a str) -> FsFuture<'a, Entry> {
        Box::pin(async move {
            let mut entry = self
                .ls(path, true)
                .await?
                .into_iter()
                .next()
                .ok_or_else(|| FsError::new(FsErrorKind::Other, "ls said nothing").at(path))?;
            entry.name = path
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .filter(|n| !n.is_empty())
                .unwrap_or("/")
                .to_owned();
            Ok(entry)
        })
    }

    fn mkdir<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()> {
        Box::pin(async move {
            self.check(&format!("mkdir {}", arg(path)), path)
                .await
                .map(drop)
        })
    }

    fn rename<'a>(&'a self, from: &'a str, to: &'a str) -> FsFuture<'a, ()> {
        Box::pin(async move {
            self.check(&format!("mv {} {}", arg(from), arg(to)), from)
                .await
                .map(drop)
        })
    }

    fn remove_file<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()> {
        Box::pin(async move {
            self.check(&format!("rm {}", arg(path)), path)
                .await
                .map(drop)
        })
    }

    fn remove_dir<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()> {
        Box::pin(async move {
            self.check(&format!("rmdir {}", arg(path)), path)
                .await
                .map(drop)
        })
    }

    fn chmod<'a>(&'a self, path: &'a str, mode: u32) -> FsFuture<'a, ()> {
        Box::pin(async move {
            self.check(&format!("chmod {:o} {}", mode & 0o7777, arg(path)), path)
                .await
                .map(drop)
        })
    }

    fn open_read<'a>(&'a self, path: &'a str) -> FsFuture<'a, Reader> {
        Box::pin(async move {
            let mut stream = self.stream(&format!("scp -f {}", arg(path))).await?;
            let size = source_start(&mut stream).await.map_err(|e| e.at(path))?;
            Ok(Box::new(ScpReader::new(stream, size)) as Reader)
        })
    }

    fn open_write<'a>(&'a self, path: &'a str, size: u64) -> FsFuture<'a, Writer> {
        Box::pin(async move {
            let name = path.rsplit('/').next().unwrap_or(path);
            if name.is_empty() || name.contains('\n') {
                return Err(FsError::new(FsErrorKind::Other, "SCP can't send this name").at(path));
            }
            let mut stream = self
                .stream(&format!("scp -t {}", arg(&parent(path))))
                .await?;
            sink_start(&mut stream, name, size)
                .await
                .map_err(|e| e.at(path))?;
            Ok(Box::new(ScpWriter::new(stream, size)) as Writer)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    fn time(y: i64, m: u32, d: u32, hh: i64, mm: i64, ss: i64) -> SystemTime {
        at(days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss).unwrap()
    }

    #[test]
    fn names_are_quoted_for_the_shell() {
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(arg("-rf"), "'./-rf'");
        assert_eq!(arg("/tmp/$x"), "'/tmp/$x'");
    }

    #[test]
    fn gnu_listings_parse() {
        let now = time(2026, 12, 12, 0, 0, 0);
        let text = "total 24\n\
            drwxr-xr-x  3 alice alice 4096 2026-12-11 23:52:01.123456789 +0000 .\n\
            drwxr-xr-x 14 root    root    4096 2026-01-02 03:04:05.000000000 +0000 ..\n\
            -rw-r--r--  1 alice staff     12 2026-12-11 21:52:01.5 -0200 with  two spaces.txt\n\
            lrwxrwxrwx  1 root    root       7 2025-06-01 10:00:00.000000000 +0000 bin -> usr/bin\n\
            crw-rw-rw-  1 root    root    1,   3 2026-12-01 00:00:00.000000000 +0000 null\n\
            drwxrwsr-t  2 www     www     4096 2026-12-11 23:00:00.000000000 +0000 shared\n\
            -rwsr-xr-x  1 root    root   55680 2026-03-01 00:00:00.000000000 +0000 sudo\n";
        let e = parse_listing(text, true, now);
        let names: Vec<_> = e.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            ["with  two spaces.txt", "bin", "null", "shared", "sudo"]
        );
        assert_eq!(
            (e[0].kind, e[0].size, e[0].mode),
            (EntryKind::File, 12, Some(0o644))
        );
        // 21:52 at -02:00 is 23:52 UTC.
        assert_eq!(e[0].modified, Some(time(2026, 12, 11, 23, 52, 1)));
        assert_eq!(e[0].owner.as_deref(), Some("alice"));
        assert_eq!(e[0].group.as_deref(), Some("staff"));
        assert_eq!(e[1].kind, EntryKind::Symlink);
        assert_eq!((e[2].kind, e[2].size), (EntryKind::Other, 0));
        assert_eq!((e[3].kind, e[3].mode), (EntryKind::Dir, Some(0o3775)));
        assert_eq!(e[4].mode, Some(0o4755));
    }

    #[test]
    fn plain_listings_parse_with_a_guessed_year() {
        let now = time(2026, 1, 10, 12, 0, 0);
        let text = "-rw-r--r--    1 root     root           42 Jan  9 08:15 recent\n\
            -rw-r--r--    1 root     root            5 Dec 30 23:59 last year\n\
            drwxr-xr-x    2 root     root         4096 Mar  4  2019 old\n";
        let e = parse_listing(text, false, now);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0].modified, Some(time(2026, 1, 9, 8, 15, 0)));
        // December 30 would be in the future this year: it was last year's.
        assert_eq!(e[1].name, "last year");
        assert_eq!(e[1].modified, Some(time(2025, 12, 30, 23, 59, 0)));
        assert_eq!(
            (e[2].kind, e[2].modified),
            (EntryKind::Dir, Some(time(2019, 3, 4, 0, 0, 0)))
        );
    }

    #[test]
    fn junk_lines_are_left_out() {
        let now = SystemTime::now();
        for line in [
            "",
            "total 0",
            "ls: /x: Permission denied",
            "-rw-r--r-- 1 a b notanumber Jan 1 00:00 x",
        ] {
            assert!(parse_ls_line(line, false, now).is_none(), "{line}");
        }
    }

    #[test]
    fn command_errors_keep_their_meaning() {
        let e =
            command_error("ls: cannot access '/nope/': No such file or directory\n").at("/nope");
        assert_eq!(e.kind, FsErrorKind::NotFound);
        assert_eq!(e.message, "/nope: No such file or directory");
        let e = command_error("rm: can't remove '/etc/passwd': Permission denied");
        assert_eq!(e.kind, FsErrorKind::PermissionDenied);
        assert_eq!(
            command_error("mkdir: cannot create directory '/a': File exists").message,
            "File exists"
        );
        assert_eq!(command_error("").message, "The command failed");
    }

    /// A pretend `scp -f` sending `data` (and then `status`).
    async fn fake_source(mut peer: tokio::io::DuplexStream, data: Vec<u8>, status: u8) {
        let mut b = [0u8; 1];
        peer.read_exact(&mut b).await.unwrap();
        assert_eq!(b[0], 0);
        peer.write_all(b"T1700000000 0 1700000000 0\n")
            .await
            .unwrap();
        peer.read_exact(&mut b).await.unwrap();
        peer.write_all(format!("C0644 {} f.bin\n", data.len()).as_bytes())
            .await
            .unwrap();
        peer.read_exact(&mut b).await.unwrap();
        assert_eq!(b[0], 0);
        peer.write_all(&data).await.unwrap();
        peer.write_all(&[status]).await.unwrap();
        if status == 0 {
            peer.read_exact(&mut b).await.unwrap();
            assert_eq!(b[0], 0, "the reader says fine at the end");
        }
    }

    #[test]
    fn a_file_comes_from_scp() {
        crate::runtime::handle().block_on(async {
            let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
            let (mut ours, peer) = duplex(64 * 1024);
            let source = tokio::spawn(fake_source(peer, data.clone(), 0));
            let size = source_start(&mut ours).await.unwrap();
            assert_eq!(size, data.len() as u64);
            let mut back = Vec::new();
            ScpReader::new(ours, size)
                .read_to_end(&mut back)
                .await
                .unwrap();
            assert!(back == data);
            source.await.unwrap();
        });
    }

    #[test]
    fn a_server_read_error_after_the_data_is_an_error() {
        crate::runtime::handle().block_on(async {
            let (mut ours, peer) = duplex(64 * 1024);
            tokio::spawn(fake_source(peer, b"abc".to_vec(), 1));
            let size = source_start(&mut ours).await.unwrap();
            let mut back = Vec::new();
            assert!(
                ScpReader::new(ours, size)
                    .read_to_end(&mut back)
                    .await
                    .is_err()
            );
        });
    }

    #[test]
    fn scp_errors_and_missing_scp_are_told_apart() {
        crate::runtime::handle().block_on(async {
            let (mut ours, mut peer) = duplex(1024);
            tokio::spawn(async move {
                let mut b = [0u8; 1];
                peer.read_exact(&mut b).await.unwrap();
                peer.write_all(b"\x01scp: /nope: No such file or directory\n")
                    .await
                    .unwrap();
            });
            let e = source_start(&mut ours).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (FsErrorKind::NotFound, "No such file or directory")
            );
            // A shell without scp prints to stderr and ends: no answer at all.
            let (mut ours, peer) = duplex(1024);
            drop(peer);
            assert_eq!(
                source_start(&mut ours).await.unwrap_err().kind,
                FsErrorKind::Connection
            );
        });
    }

    /// A pretend `scp -t` taking one file; answers `final_status` after the data.
    async fn fake_sink(
        mut peer: tokio::io::DuplexStream,
        final_status: &'static [u8],
    ) -> (String, Vec<u8>) {
        peer.write_all(&[0]).await.unwrap();
        let mut header = Vec::new();
        let mut b = [0u8; 1];
        loop {
            peer.read_exact(&mut b).await.unwrap();
            if b[0] == b'\n' {
                break;
            }
            header.push(b[0]);
        }
        let header = String::from_utf8(header).unwrap();
        let size: usize = header.split(' ').nth(1).unwrap().parse().unwrap();
        peer.write_all(&[0]).await.unwrap();
        let mut data = vec![0u8; size];
        peer.read_exact(&mut data).await.unwrap();
        peer.read_exact(&mut b).await.unwrap();
        assert_eq!(b[0], 0, "the writer says it sent everything");
        peer.write_all(final_status).await.unwrap();
        (header, data)
    }

    #[test]
    fn a_file_goes_to_scp() {
        crate::runtime::handle().block_on(async {
            let data: Vec<u8> = (0..200_000u32).map(|i| (i % 7) as u8).collect();
            let (mut ours, peer) = duplex(64 * 1024);
            let sink = tokio::spawn(fake_sink(peer, b"\0"));
            sink_start(&mut ours, "my file.bin", data.len() as u64)
                .await
                .unwrap();
            let mut w = ScpWriter::new(ours, data.len() as u64);
            w.write_all(&data).await.unwrap();
            w.shutdown().await.unwrap();
            let (header, got) = sink.await.unwrap();
            assert_eq!(header, format!("C0644 {} my file.bin", data.len()));
            assert!(got == data);
        });
    }

    #[test]
    fn a_write_error_on_the_server_comes_back() {
        crate::runtime::handle().block_on(async {
            let (mut ours, peer) = duplex(64 * 1024);
            tokio::spawn(fake_sink(
                peer,
                b"\x01scp: /full/f: No space left on device\n",
            ));
            sink_start(&mut ours, "f", 3).await.unwrap();
            let mut w = ScpWriter::new(ours, 3);
            w.write_all(b"abc").await.unwrap();
            let e = w.shutdown().await.unwrap_err();
            assert_eq!(e.to_string(), "No space left on device");
        });
    }

    #[test]
    fn a_file_must_match_its_announced_size() {
        crate::runtime::handle().block_on(async {
            let (ours, _peer) = duplex(1024);
            let mut w = ScpWriter::new(ours, 2);
            assert!(w.write_all(b"abc").await.is_err(), "more than announced");
            let (ours, _peer) = duplex(1024);
            let mut w = ScpWriter::new(ours, 5);
            w.write_all(b"abc").await.unwrap();
            assert!(w.shutdown().await.is_err(), "less than announced");
        });
    }

    /// Every operation against a real server, through SCP and shell commands.
    /// `CLIMINAL_PANES_SSH=user@127.0.0.1:2022 CLIMINAL_PANES_KEY=<key file>
    ///  cargo test scp_against_a_real_server -- --ignored`
    #[test]
    #[ignore = "needs an SSH server named in CLIMINAL_PANES_SSH"]
    fn scp_against_a_real_server() {
        let (_transport, _scope, connection, _dir) = super::super::sftp::tests::connect_from_env();
        crate::runtime::handle().block_on(async {
            let fs = ScpFs::open(&connection).await.unwrap();
            super::super::sftp::tests::conformance(&fs, "scp").await;
        });
    }

    /// T8.5's case: a server whose `sftp` subsystem is off says so at once (so "auto" moves on
    /// to SCP), and SCP does everything. Point `CLIMINAL_PANES_SSH` at such a server.
    #[test]
    #[ignore = "needs an SSH server without SFTP named in CLIMINAL_PANES_SSH"]
    fn a_server_without_sftp_gets_scp() {
        let (_transport, _scope, connection, _dir) = super::super::sftp::tests::connect_from_env();
        crate::runtime::handle().block_on(async {
            let asked = std::time::Instant::now();
            let no = super::super::sftp::SftpFs::open(&connection)
                .await
                .err()
                .expect("no sftp");
            assert_eq!(no.kind, FsErrorKind::Unsupported, "{no}");
            assert!(
                asked.elapsed() < Duration::from_secs(3),
                "{:?}",
                asked.elapsed()
            );
            let fs = ScpFs::open(&connection).await.unwrap();
            super::super::sftp::tests::conformance(&fs, "nosftp").await;
        });
    }
}
