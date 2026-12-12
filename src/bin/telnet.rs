//! `telnet host [port]`: a console Telnet client, so the command works in climinal's Linux
//! shell (busybox-w32 has no `telnet`, and Windows' optional Telnet Client is rarely installed).
//!
//! It uses the same protocol code as climinal's Telnet tabs (`transport/telnet_proto.rs`):
//! character at a time, terminal type `xterm-256color`, the console's size (sent again when it
//! changes). When the server doesn't echo, what you type is echoed locally. Ctrl+] closes the
//! connection.

#[path = "../transport/telnet_proto.rs"]
#[allow(dead_code)]
mod telnet_proto;

use std::io::Write;
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use telnet_proto::{Encoder, Negotiation, Parser};

const USAGE: &str = "usage: telnet host [port]";
/// Ctrl+]: close the connection.
const ESCAPE: u8 = 0x1d;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

fn main() {
    let code = match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("telnet: {e}");
            1
        }
    };
    std::process::exit(code);
}

/// Where to connect, from `host [port]`.
fn parse_args(args: &[String]) -> Result<(String, u16), String> {
    match args {
        [host] if !host.starts_with('-') => Ok((host.clone(), 23)),
        [host, port] if !host.starts_with('-') => port
            .parse::<u16>()
            .ok()
            .filter(|&p| p != 0)
            .map(|p| (host.clone(), p))
            .ok_or_else(|| format!("bad port: {port}")),
        _ => Err(USAGE.into()),
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Negotiation, encoder and socket, shared by the reading, typing and resize threads.
struct Link {
    negotiation: Mutex<Negotiation>,
    encoder: Mutex<Encoder>,
    socket: Mutex<TcpStream>,
}

impl Link {
    fn send(&self, bytes: &[u8]) {
        if !bytes.is_empty() {
            let _ = lock(&self.socket).write_all(bytes);
        }
    }
}

fn run() -> Result<i32, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if matches!(args.as_slice(), [a] if a == "-h" || a == "--help") {
        println!("{USAGE}\n\nCtrl+] closes the connection.");
        return Ok(0);
    }
    let (host, port) = parse_args(&args)?;
    let addresses: Vec<_> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("{host}: {e}"))?
        .collect();
    let mut stream = None;
    let mut last_error = None;
    for address in &addresses {
        println!("Trying {}...", address.ip());
        match TcpStream::connect_timeout(address, CONNECT_TIMEOUT) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(e) => last_error = Some(e),
        }
    }
    let Some(stream) = stream else {
        return Err(format!(
            "Unable to connect to remote host: {}",
            last_error.map_or_else(|| "no address".to_owned(), |e| e.to_string())
        ));
    };
    println!("Connected to {host}.\r\nEscape character is '^]'.");
    let _ = stream.set_nodelay(true);
    let writer = stream.try_clone().map_err(|e| e.to_string())?;

    let raw = console::Raw::enter();
    let (cols, rows) = console::size().unwrap_or((80, 24));
    let link = Arc::new(Link {
        negotiation: Mutex::new(Negotiation::new(cols, rows)),
        encoder: Mutex::new(Encoder::default()),
        socket: Mutex::new(writer),
    });
    let mut out = Vec::new();
    lock(&link.negotiation).start(&mut out);
    link.send(&out);

    let escaped = Arc::new(AtomicBool::new(false));
    spawn_typing(Arc::clone(&link), Arc::clone(&escaped));
    spawn_resize_watch(Arc::clone(&link), (cols, rows));

    let reason = read_server(stream, &link);
    drop(raw);
    let message = if escaped.load(Ordering::SeqCst) {
        "Connection closed.".to_owned()
    } else {
        reason
    };
    println!("\r\n{message}");
    Ok(0)
}

/// Server → console until the connection ends; returns why it ended.
fn read_server(mut stream: TcpStream, link: &Link) -> String {
    use std::io::Read;
    let mut console_out = console::Output::new();
    let mut parser = Parser::default();
    let (mut data, mut events, mut replies) = (Vec::new(), Vec::new(), Vec::new());
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return "Connection closed by foreign host.".into(),
            Ok(n) => {
                parser.feed(&buf[..n], &mut data, &mut events);
                if !events.is_empty() {
                    let mut negotiation = lock(&link.negotiation);
                    for event in events.drain(..) {
                        negotiation.handle(event, &mut replies);
                    }
                }
                link.send(&replies);
                replies.clear();
                if !data.is_empty() {
                    console_out.write(&data);
                    data.clear();
                }
            }
            Err(e) => return format!("Connection closed: {e}"),
        }
    }
}

/// Console → server. Ctrl+] (or the end of input) closes the connection.
fn spawn_typing(link: Arc<Link>, escaped: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let mut input = console::Input::new();
        let mut echo = console::Output::new();
        let mut out = Vec::new();
        while let Some(typed) = input.read() {
            let (typed, escape) = match typed.iter().position(|&b| b == ESCAPE) {
                Some(i) => (&typed[..i], true),
                None => (&typed[..], false),
            };
            let (binary, server_echoes) = {
                let n = lock(&link.negotiation);
                (n.binary_out(), n.remote_echo())
            };
            if !server_echoes {
                echo.write(&local_echo(typed));
            }
            out.clear();
            lock(&link.encoder).encode(typed, binary, &mut out);
            link.send(&out);
            if escape {
                escaped.store(true, Ordering::SeqCst);
                break;
            }
        }
        // Ends the reading loop in `run`.
        let _ = lock(&link.socket).shutdown(Shutdown::Both);
    });
}

/// What to show for typed bytes when the server doesn't echo them.
fn local_echo(typed: &[u8]) -> Vec<u8> {
    let mut shown = Vec::with_capacity(typed.len());
    for &b in typed {
        match b {
            b'\r' => shown.extend_from_slice(b"\r\n"),
            0x08 | 0x7f => shown.extend_from_slice(b"\x08 \x08"),
            b if b < 0x20 && b != b'\t' => {}
            b => shown.push(b),
        }
    }
    shown
}

/// Sends the new size when the console is resized.
fn spawn_resize_watch(link: Arc<Link>, mut last: (u16, u16)) {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        loop {
            std::thread::sleep(Duration::from_millis(250));
            let Some(now) = console::size() else {
                continue;
            };
            if now != last {
                last = now;
                out.clear();
                lock(&link.negotiation).resize(now.0, now.1, &mut out);
                link.send(&out);
            }
        }
    });
}

// Console modes and I/O need Win32 calls; each unsafe block has a SAFETY note.
#[cfg(windows)]
#[allow(unsafe_code)]
mod console {
    use std::fs::File;
    use std::io::{Read, Write};
    use std::mem::ManuallyDrop;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};

    use windows_sys::Win32::System::Console::{
        CONSOLE_MODE, CONSOLE_SCREEN_BUFFER_INFO, DISABLE_NEWLINE_AUTO_RETURN, ENABLE_ECHO_INPUT,
        ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetConsoleOutputCP,
        GetConsoleScreenBufferInfo, ReadConsoleW, SetConsoleMode, SetConsoleOutputCP,
    };

    const CP_UTF8: u32 = 65001;

    fn mode(handle: *mut std::ffi::c_void) -> Option<CONSOLE_MODE> {
        let mut mode: CONSOLE_MODE = 0;
        // SAFETY: a handle from the std streams and a valid out pointer.
        (unsafe { GetConsoleMode(handle, &mut mode) } != 0).then_some(mode)
    }

    fn stdin_handle() -> *mut std::ffi::c_void {
        std::io::stdin().as_raw_handle()
    }

    fn stdout_handle() -> *mut std::ffi::c_void {
        std::io::stdout().as_raw_handle()
    }

    /// Raw keyboard input (no line editing, no local echo, Ctrl+C as a byte, keys as VT
    /// sequences) and VT output with UTF-8. Restores the console when dropped.
    pub struct Raw {
        input: Option<CONSOLE_MODE>,
        output: Option<CONSOLE_MODE>,
        output_cp: u32,
    }

    impl Raw {
        pub fn enter() -> Self {
            let input = mode(stdin_handle());
            let output = mode(stdout_handle());
            // SAFETY: plain query of the process's console.
            let output_cp = unsafe { GetConsoleOutputCP() };
            // SAFETY: handles from the std streams; modes derived from their current ones.
            unsafe {
                if let Some(m) = input {
                    let raw =
                        (m & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT))
                            | ENABLE_VIRTUAL_TERMINAL_INPUT;
                    SetConsoleMode(stdin_handle(), raw);
                }
                if let Some(m) = output {
                    SetConsoleMode(
                        stdout_handle(),
                        m | ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN,
                    );
                }
                SetConsoleOutputCP(CP_UTF8);
            }
            Self {
                input,
                output,
                output_cp,
            }
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            // SAFETY: restores the values read in `enter` on the same handles.
            unsafe {
                if let Some(m) = self.input {
                    SetConsoleMode(stdin_handle(), m);
                }
                if let Some(m) = self.output {
                    SetConsoleMode(stdout_handle(), m);
                }
                if self.output_cp != 0 {
                    SetConsoleOutputCP(self.output_cp);
                }
            }
        }
    }

    /// The console window's size in cells.
    pub fn size() -> Option<(u16, u16)> {
        // SAFETY: zeroed is a valid CONSOLE_SCREEN_BUFFER_INFO; the call fills it.
        let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: stdout handle and a valid out pointer.
        if unsafe { GetConsoleScreenBufferInfo(stdout_handle(), &mut info) } == 0 {
            return None;
        }
        let w = info.srWindow;
        let cols = u16::try_from(i32::from(w.Right) - i32::from(w.Left) + 1).ok()?;
        let rows = u16::try_from(i32::from(w.Bottom) - i32::from(w.Top) + 1).ok()?;
        (cols > 0 && rows > 0).then_some((cols, rows))
    }

    /// Raw bytes to stdout. `std::io::Stdout` insists on valid UTF-8 for a console, but a
    /// server may send anything; with the UTF-8 code page, invalid bytes just show as �.
    pub struct Output(ManuallyDrop<File>);

    impl Output {
        pub fn new() -> Self {
            // SAFETY: stdout's handle stays open for the whole process; ManuallyDrop keeps
            // this File from closing it.
            Self(ManuallyDrop::new(unsafe {
                File::from_raw_handle(stdout_handle())
            }))
        }

        pub fn write(&mut self, bytes: &[u8]) {
            if !bytes.is_empty() {
                let _ = self.0.write_all(bytes);
            }
        }
    }

    /// Typed input as UTF-8 bytes. From a console it is read as UTF-16 (`ReadConsoleW`), which
    /// is reliable for non-ASCII text, unlike byte reads with the UTF-8 code page.
    pub struct Input {
        console: bool,
        /// A high surrogate waiting for its pair from the next read.
        pending: Option<u16>,
    }

    impl Input {
        pub fn new() -> Self {
            Self {
                console: mode(stdin_handle()).is_some(),
                pending: None,
            }
        }

        /// The next typed bytes; None at the end of input.
        pub fn read(&mut self) -> Option<Vec<u8>> {
            if !self.console {
                let mut buf = [0u8; 4096];
                return match std::io::stdin().lock().read(&mut buf) {
                    Ok(0) | Err(_) => None,
                    Ok(n) => Some(buf[..n].to_vec()),
                };
            }
            let mut units = [0u16; 1024];
            let mut read: u32 = 0;
            // SAFETY: stdin is a console (checked); the buffer and count pointers are valid.
            let ok = unsafe {
                ReadConsoleW(
                    stdin_handle(),
                    units.as_mut_ptr().cast(),
                    units.len() as u32,
                    &mut read,
                    std::ptr::null(),
                )
            };
            if ok == 0 {
                return None;
            }
            let mut all: Vec<u16> = self.pending.take().into_iter().collect();
            all.extend_from_slice(&units[..read as usize]);
            if all.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
                self.pending = all.pop();
            }
            let text: String = char::decode_utf16(all)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect();
            Some(text.into_bytes())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let a = |v: &[&str]| parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(a(&["router"]), Ok(("router".into(), 23)));
        assert_eq!(
            a(&["192.0.2.250", "8006"]),
            Ok(("192.0.2.250".into(), 8006))
        );
        assert!(a(&["router", "x"]).is_err());
        assert!(a(&["router", "0"]).is_err());
        assert!(a(&[]).is_err());
        assert!(a(&["-l", "x"]).is_err());
    }

    #[test]
    fn local_echo_shows_what_a_terminal_would() {
        assert_eq!(local_echo(b"GET /\r"), b"GET /\r\n");
        assert_eq!(local_echo(b"ab\x7f"), b"ab\x08 \x08");
        assert_eq!(local_echo(b"\x03x"), b"x");
    }
}
