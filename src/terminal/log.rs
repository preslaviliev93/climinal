//! Session logging (T11.4): what the program printed, as plain text with a timestamp at the
//! start of every line, escape sequences stripped. The reader thread only copies each chunk
//! into a channel; a logger thread strips and writes it, so a flood costs the terminal nothing
//! it would notice. Only output is logged, never what is typed: a password the server does not
//! echo is not in the file.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};

/// One session's log file, written by its own thread. Dropping it ends the log (the thread
/// writes what is queued, a closing line, and stops).
pub struct LogWriter {
    path: PathBuf,
    tx: mpsc::Sender<Vec<u8>>,
}

impl LogWriter {
    /// Opens (or appends to) `path`, writes an opening line naming `title`, and starts the
    /// logger thread.
    pub fn start(path: &Path, title: &str) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let header = format!(
            "---- climinal: {title}, log started {} ----\n",
            Stamp::now().date_time()
        );
        let thread_path = path.to_path_buf();
        std::thread::Builder::new()
            .name("session log".into())
            .spawn(move || run(file, rx, header, &thread_path))?;
        Ok(Self {
            path: path.to_path_buf(),
            tx,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Queues a chunk of output (a copy; the reader thread goes on at once).
    pub fn feed(&self, data: &[u8]) {
        let _ = self.tx.send(data.to_vec());
    }
}

/// The logger thread: strips, stamps and writes; flushes when the output pauses.
fn run(file: File, rx: mpsc::Receiver<Vec<u8>>, header: String, path: &Path) {
    let mut out = BufWriter::with_capacity(64 * 1024, file);
    let mut lines = Lines::default();
    let mut buf = Vec::with_capacity(64 * 1024);
    let _ = out.write_all(header.as_bytes());
    loop {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(chunk) => {
                buf.clear();
                lines.push(&chunk, &mut buf);
                if out.write_all(&buf).is_err() {
                    tracing::warn!("cannot write the session log {}", path.display());
                    return;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = out.flush();
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    buf.clear();
    lines.finish(&mut buf);
    let footer = format!("\n---- log ended {} ----\n", Stamp::now().date_time());
    let _ = out.write_all(&buf);
    let _ = out.write_all(footer.as_bytes());
    let _ = out.flush();
}

/// Turns raw output into stamped lines: strips the escape sequences, drops carriage returns
/// and other control bytes, and puts `[HH:MM:SS] ` before the first text of every line.
#[derive(Default)]
pub struct Lines {
    strip: Stripper,
    /// A line is open (text was written since the last newline).
    in_line: bool,
}

impl Lines {
    pub fn push(&mut self, data: &[u8], out: &mut Vec<u8>) {
        let mut text = Vec::with_capacity(data.len());
        self.strip.strip(data, &mut text);
        for &b in &text {
            if b == b'\n' {
                out.push(b'\n');
                self.in_line = false;
                continue;
            }
            if !self.in_line {
                let stamp = Stamp::now();
                out.extend_from_slice(stamp.clock().as_bytes());
                self.in_line = true;
            }
            out.push(b);
        }
    }

    /// Ends an open line.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if self.in_line {
            out.push(b'\n');
            self.in_line = false;
        }
    }
}

/// Where the stripper is inside the byte stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum State {
    #[default]
    Ground,
    /// After ESC.
    Escape,
    /// ESC with intermediates (`ESC ( B`, `ESC # 8`): one more final byte.
    EscapeIntermediate,
    /// Inside `ESC [ … final`.
    Csi,
    /// Inside OSC / DCS / SOS / PM / APC, until BEL or ESC \.
    Text,
    /// ESC seen inside a string: `\` ends it, anything else is part of it.
    TextEscape,
}

/// Removes escape sequences from a byte stream, keeping text (UTF-8 as it is), newlines and
/// tabs. State carries over between calls, so a sequence split across chunks still goes.
#[derive(Debug, Default)]
pub struct Stripper {
    state: State,
}

impl Stripper {
    pub fn strip(&mut self, data: &[u8], out: &mut Vec<u8>) {
        for &b in data {
            self.state = match self.state {
                State::Ground => match b {
                    0x1b => State::Escape,
                    b'\n' | b'\t' => {
                        out.push(b);
                        State::Ground
                    }
                    // \r, BEL, BS, FF and the rest of C0 and DEL: dropped.
                    0x00..=0x1f | 0x7f => State::Ground,
                    _ => {
                        out.push(b);
                        State::Ground
                    }
                },
                State::Escape => match b {
                    b'[' => State::Csi,
                    b']' | b'P' | b'X' | b'^' | b'_' => State::Text,
                    0x20..=0x2f => State::EscapeIntermediate,
                    // ESC + one final byte (`ESC 7`, `ESC M`, `ESC =`); also a stray ESC
                    // before a control byte.
                    _ => State::Ground,
                },
                State::EscapeIntermediate => match b {
                    0x20..=0x2f => State::EscapeIntermediate,
                    _ => State::Ground,
                },
                State::Csi => match b {
                    0x40..=0x7e => State::Ground,
                    0x1b => State::Escape,
                    _ => State::Csi,
                },
                State::Text => match b {
                    0x07 => State::Ground,
                    0x1b => State::TextEscape,
                    _ => State::Text,
                },
                State::TextEscape => match b {
                    b'\\' => State::Ground,
                    b'[' => State::Csi,
                    _ => State::Text,
                },
            };
        }
    }
}

/// A moment in the computer's time zone.
pub struct Stamp {
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
}

impl Stamp {
    pub fn now() -> Self {
        Self::at(SystemTime::now())
    }

    pub fn at(t: SystemTime) -> Self {
        let secs = t
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let (year, month, day) = civil_from_days(i64::try_from(secs / 86_400).unwrap_or(0));
        let rest = secs % 86_400;
        let utc = Self {
            year,
            month,
            day,
            hour: (rest / 3600) as u16,
            minute: ((rest % 3600) / 60) as u16,
            second: (rest % 60) as u16,
        };
        utc.to_local().unwrap_or(utc)
    }

    /// `[14:05:09] `
    pub fn clock(&self) -> String {
        format!("[{:02}:{:02}:{:02}] ", self.hour, self.minute, self.second)
    }

    /// `2026-12-22 14:05:09`
    pub fn date_time(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    /// `2026-12-22-140509`, for file names.
    pub fn file_part(&self) -> String {
        format!(
            "{:04}-{:02}-{:02}-{:02}{:02}{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }

    #[allow(unsafe_code)]
    fn to_local(&self) -> Option<Self> {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::Time::SystemTimeToTzSpecificLocalTime;
        let utc = SYSTEMTIME {
            wYear: self.year,
            wMonth: self.month,
            wDayOfWeek: 0,
            wDay: self.day,
            wHour: self.hour,
            wMinute: self.minute,
            wSecond: self.second,
            wMilliseconds: 0,
        };
        let mut local = utc;
        // SAFETY: both pointers are to live SYSTEMTIMEs; a null zone means the current one.
        let ok = unsafe {
            SystemTimeToTzSpecificLocalTime(std::ptr::null(), &raw const utc, &raw mut local)
        };
        (ok != 0).then_some(Self {
            year: local.wYear,
            month: local.wMonth,
            day: local.wDay,
            hour: local.wHour,
            minute: local.wMinute,
            second: local.wSecond,
        })
    }
}

/// Days since 1970-01-01 to (year, month, day) (H. Hinnant's algorithm).
fn civil_from_days(days: i64) -> (u16, u16, u16) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (
        u16::try_from(y).unwrap_or(0),
        u16::try_from(m).unwrap_or(1),
        u16::try_from(d).unwrap_or(1),
    )
}

/// `{title}-{date}.log` with the title made safe for a file name.
pub fn file_name(title: &str) -> String {
    let mut safe: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '@') {
                c
            } else {
                '_'
            }
        })
        .collect();
    safe.truncate(60);
    let safe = safe.trim_matches(['_', '.']);
    let safe = if safe.is_empty() { "session" } else { safe };
    format!("{safe}-{}.log", Stamp::now().file_part())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stripped(data: &[u8]) -> String {
        let mut s = Stripper::default();
        let mut out = Vec::new();
        s.strip(data, &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn escape_sequences_go_and_text_stays() {
        assert_eq!(
            stripped(b"\x1b[32mgreen\x1b[0m and \x1b[1;31mred\x1b[m\r\n"),
            "green and red\n"
        );
        assert_eq!(
            stripped(b"\x1b]0;title\x07prompt$ \x1b]7;file://h/x\x1b\\ok"),
            "prompt$ ok"
        );
        assert_eq!(
            stripped(b"\x1b(B\x1b=\x1b7a\x1b8\x1b[?2004hb\x1b[?2004l"),
            "ab"
        );
        assert_eq!(
            stripped("héllo wörld ✓\ttab\x08\x07".as_bytes()),
            "héllo wörld ✓\ttab"
        );
        assert_eq!(stripped(b"\x1bP+q544e\x1b\\after"), "after");
        // A sequence split across chunks.
        let mut s = Stripper::default();
        let mut out = Vec::new();
        s.strip(b"one\x1b[3", &mut out);
        s.strip(b"8;5;12mtwo", &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "onetwo");
    }

    #[test]
    fn lines_are_stamped_once_and_names_are_safe() {
        let mut lines = Lines::default();
        let mut out = Vec::new();
        lines.push(b"\x1b[1mfirst\r\nsec", &mut out);
        lines.push(b"ond\n\nthird", &mut out);
        lines.finish(&mut out);
        let text = String::from_utf8(out).unwrap();
        let rows: Vec<&str> = text.lines().collect();
        assert_eq!(rows.len(), 4, "{text:?}");
        assert!(rows[0].ends_with("] first"), "{text:?}");
        assert!(rows[1].ends_with("] second"), "{text:?}");
        assert_eq!(rows[2], "", "an empty line gets no stamp");
        assert!(rows[3].ends_with("] third"), "{text:?}");
        assert!(rows[0].starts_with('[') && rows[0].len() == "[HH:MM:SS] first".len());

        let name = file_name("deploy@10.0.0.5: prod/web <1>");
        assert!(name.starts_with("deploy@10.0.0.5__prod_web__1-"), "{name}");
        assert!(name.ends_with(".log"));
        assert!(file_name("///").starts_with("session-"));
    }

    #[test]
    fn the_writer_logs_only_output_stripped_and_stamped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs").join("web-1.log");
        let log = LogWriter::start(&path, "web-1").unwrap();
        log.feed(b"Password: ");
        // The typed password is never fed: only the server's echo (none) would be.
        log.feed(b"\r\n\x1b[32mWelcome\x1b[0m\r\n$ ls\r\nfile.txt\r\n");
        drop(log);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut text = String::new();
        while std::time::Instant::now() < deadline {
            text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.contains("log ended") {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            text.starts_with("---- climinal: web-1, log started 20"),
            "{text}"
        );
        assert!(text.contains("] Password: \n"), "{text}");
        assert!(text.contains("] Welcome\n"), "{text}");
        assert!(text.contains("] file.txt\n"), "{text}");
        assert!(!text.contains('\x1b') && !text.contains('\r'), "{text:?}");
        assert!(text.trim_end().ends_with("----"), "{text}");
    }
}
