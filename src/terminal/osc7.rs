//! OSC 7 (`ESC ] 7 ; file://host/path BEL`): the shell telling the terminal its current folder.
//! alacritty_terminal ignores it, so the output is scanned for it on the way in (T8.3).

/// The longest folder report taken (longer ones are dropped).
const MAX_LEN: usize = 4096;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Esc,
    /// After `ESC ]`: the OSC number so far (only 7 matters).
    Number(u16),
    Payload,
    /// `ESC` inside the payload: `\` ends it (ST).
    PayloadEsc,
}

/// Finds OSC 7 reports in a stream of output chunks (a report may be split across chunks).
#[derive(Debug, Default)]
pub struct Osc7Scanner {
    state: State,
    payload: Vec<u8>,
}

impl Osc7Scanner {
    /// Scans a chunk; returns the last folder it reported, if any.
    pub fn scan(&mut self, data: &[u8]) -> Option<String> {
        let mut found = None;
        let mut rest = data;
        while !rest.is_empty() {
            if self.state == State::Ground {
                // Fast path: nothing to do until an ESC.
                match rest.iter().position(|&b| b == 0x1b) {
                    Some(i) => rest = &rest[i..],
                    None => break,
                }
            }
            let b = rest[0];
            rest = &rest[1..];
            self.state = match (self.state, b) {
                (State::Ground, 0x1b) => State::Esc,
                (State::Ground, _) => State::Ground,
                (State::Esc, b']') => State::Number(0),
                (State::Esc, 0x1b) => State::Esc,
                (State::Esc, _) => State::Ground,
                (State::Number(n), b'0'..=b'9') if n < 1000 => {
                    State::Number(n * 10 + u16::from(b - b'0'))
                }
                (State::Number(7), b';') => {
                    self.payload.clear();
                    State::Payload
                }
                (State::Number(_), 0x1b) => State::Esc,
                (State::Number(_), _) => State::Ground,
                (State::Payload, 0x07) => {
                    found = parse(&self.payload).or(found);
                    State::Ground
                }
                (State::Payload, 0x1b) => State::PayloadEsc,
                (State::Payload, _) if self.payload.len() >= MAX_LEN => State::Ground,
                (State::Payload, b) => {
                    self.payload.push(b);
                    State::Payload
                }
                (State::PayloadEsc, b'\\') => {
                    found = parse(&self.payload).or(found);
                    State::Ground
                }
                (State::PayloadEsc, b']') => State::Number(0),
                (State::PayloadEsc, _) => State::Ground,
            };
        }
        found
    }
}

/// The folder in a report: `file://host/path` (percent-encoded), or a bare `/path`.
fn parse(payload: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(payload).ok()?;
    let path = match text.strip_prefix("file://") {
        // The host part runs to the next `/` (it may be empty).
        Some(rest) => &rest[rest.find('/')?..],
        None if text.starts_with('/') => text,
        None => return None,
    };
    let decoded = percent_decode(path)?;
    (!decoded.is_empty()).then_some(decoded)
}

fn percent_decode(s: &str) -> Option<String> {
    let hex = |b: u8| {
        char::from(b)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// What is typed into a bash or zsh login shell (bookmark option "File panel follows the
/// shell's folder") so it reports its folder at every prompt. The leading space keeps it out
/// of the history (`HISTCONTROL=ignorespace`); it reports once right away too.
pub const SHELL_HOOK: &str = " __climinal_cwd() { printf '\\033]7;file://%s%s\\033\\\\' \"${HOSTNAME:-}\" \"$PWD\"; }; if [ -n \"$ZSH_VERSION\" ]; then eval 'precmd_functions+=(__climinal_cwd)'; else PROMPT_COMMAND=\"__climinal_cwd${PROMPT_COMMAND:+;$PROMPT_COMMAND}\"; fi; __climinal_cwd\r";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_are_found_whole_or_in_pieces() {
        let mut s = Osc7Scanner::default();
        assert_eq!(
            s.scan(b"prompt\x1b]7;file://box/home/me\x07$ "),
            Some("/home/me".into())
        );
        // ST instead of BEL, an empty host, percent-encoding.
        assert_eq!(
            s.scan(b"\x1b]7;file:///var/log/my%20dir\x1b\\"),
            Some("/var/log/my dir".into())
        );
        // Split anywhere.
        let report = b"x\x1b]7;file://h/tmp/a\x1b\\y";
        for cut in 0..report.len() {
            let mut s = Osc7Scanner::default();
            let first = s.scan(&report[..cut]);
            let second = s.scan(&report[cut..]);
            assert_eq!(first.or(second), Some("/tmp/a".into()), "cut at {cut}");
        }
        // The last of several wins.
        assert_eq!(
            s.scan(b"\x1b]7;/one\x07\x1b]7;/two\x07"),
            Some("/two".into())
        );
    }

    #[test]
    fn other_sequences_are_not_reports() {
        let mut s = Osc7Scanner::default();
        // Titles (OSC 0/2), OSC 77, colour queries, CSI.
        assert_eq!(s.scan(b"\x1b]0;title\x07\x1b]2;/x\x07"), None);
        assert_eq!(s.scan(b"\x1b]77;/x\x07\x1b]10;?\x1b\\\x1b[1;31m"), None);
        // Not a path, or not UTF-8.
        assert_eq!(s.scan(b"\x1b]7;relative\x07"), None);
        assert_eq!(s.scan(b"\x1b]7;file://host\x07"), None);
        assert_eq!(s.scan(b"\x1b]7;/a%FF\x07"), None);
        // An over-long one is dropped, and the scanner recovers.
        let mut long = b"\x1b]7;/".to_vec();
        long.extend(std::iter::repeat_n(b'a', MAX_LEN + 10));
        long.push(0x07);
        assert_eq!(s.scan(&long), None);
        assert_eq!(s.scan(b"\x1b]7;/ok\x07"), Some("/ok".into()));
    }

    #[test]
    fn a_session_knows_its_shell_s_folder() {
        use crate::transport::{Sink, TermSize};
        let (mut session, sink, _) = crate::terminal::Session::for_test(TermSize::new(80, 24));
        assert_eq!(session.cwd, None);
        sink.feed(b"me@box:~$ \x1b]7;file://box/var/log\x07");
        session.poll_events();
        assert_eq!(session.cwd.as_deref(), Some("/var/log"));
        assert!(
            session
                .quiet_for()
                .is_some_and(|q| q < std::time::Duration::from_secs(5))
        );
        // A new login is a new shell: it has to say again.
        sink.connected();
        session.poll_events();
        assert_eq!((session.cwd.as_deref(), session.connects), (None, 1));
    }

    #[test]
    fn the_hook_reports_through_printf() {
        // What bash would print for HOSTNAME=box PWD=/srv: checked with busybox sh when present.
        let Some(busybox) = crate::transport::shells::busybox_exe() else {
            return;
        };
        let script = format!("HOSTNAME=box; cd /; {}", SHELL_HOOK.trim_end_matches('\r'));
        let out = std::process::Command::new(busybox)
            .args(["sh", "-c", &script])
            .output()
            .unwrap();
        let mut s = Osc7Scanner::default();
        let found = s.scan(&out.stdout);
        assert!(
            found.as_deref().is_some_and(|p| p.ends_with('/')),
            "{found:?} from {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}
