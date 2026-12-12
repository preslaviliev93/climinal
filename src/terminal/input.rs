//! Keyboard and paste input → the bytes a terminal program expects (xterm encoding).
//!
//! Printable text arrives as `egui::Event::Text` (layout, dead keys, AltGr and IME are handled by
//! the OS); everything else (Enter, arrows, F-keys, Ctrl+letter, ...) is encoded here from
//! `egui::Event::Key`.

use alacritty_terminal::term::TermMode;
use eframe::egui::{Key, Modifiers};

/// xterm's modifier parameter (`1 + shift + 2·alt + 4·ctrl`), or `None` without modifiers.
fn modifier_param(m: Modifiers) -> Option<u8> {
    let v = 1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl);
    (v > 1).then_some(v)
}

/// Bytes for a key press, or `None` if the key produces text (sent from `Event::Text`) or isn't
/// meant for the terminal (e.g. Ctrl+Shift+letter, reserved for app shortcuts).
pub fn key_bytes(key: Key, mods: Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    let param = modifier_param(mods);
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    // Arrows/Home/End: CSI X, SS3 X in application cursor mode, CSI 1;m X with modifiers.
    let cursor = |c: u8| match param {
        Some(m) => format!("\x1b[1;{m}{}", c as char).into_bytes(),
        None if app_cursor => vec![0x1b, b'O', c],
        None => vec![0x1b, b'[', c],
    };
    // F1–F4: SS3 X, CSI 1;m X with modifiers.
    let ss3 = |c: u8| match param {
        Some(m) => format!("\x1b[1;{m}{}", c as char).into_bytes(),
        None => vec![0x1b, b'O', c],
    };
    // Editing keys and F5+: CSI n ~, CSI n;m ~ with modifiers.
    let tilde = |n: u8| match param {
        Some(m) => format!("\x1b[{n};{m}~").into_bytes(),
        None => format!("\x1b[{n}~").into_bytes(),
    };
    // Alt as a "meta" prefix: ESC before the key's own byte.
    let meta = |b: u8| if mods.alt { vec![0x1b, b] } else { vec![b] };

    Some(match key {
        Key::ArrowUp => cursor(b'A'),
        Key::ArrowDown => cursor(b'B'),
        Key::ArrowRight => cursor(b'C'),
        Key::ArrowLeft => cursor(b'D'),
        Key::Home => cursor(b'H'),
        Key::End => cursor(b'F'),
        Key::Insert => tilde(2),
        Key::Delete => tilde(3),
        Key::PageUp => tilde(5),
        Key::PageDown => tilde(6),
        Key::F1 => ss3(b'P'),
        Key::F2 => ss3(b'Q'),
        Key::F3 => ss3(b'R'),
        Key::F4 => ss3(b'S'),
        Key::F5 => tilde(15),
        Key::F6 => tilde(17),
        Key::F7 => tilde(18),
        Key::F8 => tilde(19),
        Key::F9 => tilde(20),
        Key::F10 => tilde(21),
        Key::F11 => tilde(23),
        Key::F12 => tilde(24),
        Key::Enter => meta(b'\r'),
        Key::Tab if mods.shift => b"\x1b[Z".to_vec(),
        Key::Tab => meta(b'\t'),
        Key::Backspace => meta(if mods.ctrl { 0x08 } else { 0x7f }),
        Key::Escape => meta(0x1b),
        _ if mods.ctrl && !mods.shift => meta(ctrl_code(key)?),
        _ => return None,
    })
}

/// The C0 control code for Ctrl+`key` (Ctrl+A = 0x01 ... Ctrl+Z = 0x1A, plus the xterm extras).
fn ctrl_code(key: Key) -> Option<u8> {
    let name = key.name().as_bytes();
    if let [c @ b'A'..=b'Z'] = name {
        return Some(c - b'A' + 1);
    }
    Some(match key {
        Key::Space | Key::Num2 => 0x00,
        Key::OpenBracket | Key::Num3 => 0x1b,
        Key::Backslash | Key::Num4 => 0x1c,
        Key::CloseBracket | Key::Num5 => 0x1d,
        Key::Num6 => 0x1e,
        Key::Minus | Key::Slash | Key::Num7 => 0x1f,
        Key::Num8 => 0x7f,
        _ => return None,
    })
}

/// Typed text. Left Alt held → ESC prefix ("meta"). AltGr never reaches here as Alt: the OS
/// reports it without Ctrl/Alt on layouts that have it.
pub fn text_bytes(text: &str, alt: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() + 1);
    if alt {
        out.push(0x1b);
    }
    out.extend_from_slice(text.as_bytes());
    out
}

/// Pasted text: line breaks become CR (what Enter sends). With bracketed paste on, the text is
/// wrapped in ESC[200~ … ESC[201~ and any ESC inside is dropped, so the pasted text can't end the
/// bracket early and run commands.
pub fn paste_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    let text = text.replace("\r\n", "\r").replace('\n', "\r");
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut out = b"\x1b[200~".to_vec();
        out.extend(text.bytes().filter(|&b| b != 0x1b));
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.into_bytes()
    }
}

/// A mouse button as the terminal protocol sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    /// Motion with no button held.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// Encodes a mouse event for a program that turned on mouse reporting (1000/1002/1003), in SGR
/// (1006), UTF-8 (1005) or the classic X10 encoding. `None` if the mode doesn't want this event
/// or the position can't be encoded. `col`/`line` are 0-based screen cells.
pub fn mouse_report(
    button: MouseButton,
    action: MouseAction,
    col: usize,
    line: usize,
    mods: Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    let wanted = match action {
        MouseAction::Press | MouseAction::Release => mode.intersects(TermMode::MOUSE_MODE),
        MouseAction::Motion => {
            mode.contains(TermMode::MOUSE_MOTION)
                || (mode.contains(TermMode::MOUSE_DRAG) && button != MouseButton::None)
        }
    };
    let is_wheel = matches!(button, MouseButton::WheelUp | MouseButton::WheelDown);
    if !wanted || (is_wheel && action != MouseAction::Press) {
        return None;
    }
    let mut code: u32 = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::None => 3,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    };
    if action == MouseAction::Motion {
        code += 32;
    }
    code += 4 * u32::from(mods.shift) + 8 * u32::from(mods.alt) + 16 * u32::from(mods.ctrl);
    let (x, y) = (col + 1, line + 1);

    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if action == MouseAction::Release {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes());
    }
    // The older encodings can't say which button was released.
    if action == MouseAction::Release {
        code = (code & !0b11) | 3;
    }
    let mut out = vec![0x1b, b'[', b'M', 32 + code as u8];
    for v in [x, y] {
        let v = 32 + v as u32;
        if mode.contains(TermMode::UTF8_MOUSE) {
            let c = char::from_u32(v).filter(|_| v < 2048)?;
            let mut buf = [0; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        } else {
            out.push(u8::try_from(v).ok()?);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers::NONE;
    const CTRL: Modifiers = Modifiers::CTRL;
    const SHIFT: Modifiers = Modifiers::SHIFT;
    const ALT: Modifiers = Modifiers::ALT;

    fn k(key: Key, mods: Modifiers) -> Option<Vec<u8>> {
        key_bytes(key, mods, TermMode::empty())
    }

    #[test]
    fn editing_keys() {
        assert_eq!(k(Key::Enter, NONE).unwrap(), b"\r");
        assert_eq!(k(Key::Enter, ALT).unwrap(), b"\x1b\r");
        assert_eq!(k(Key::Backspace, NONE).unwrap(), b"\x7f");
        assert_eq!(k(Key::Backspace, CTRL).unwrap(), b"\x08");
        assert_eq!(k(Key::Backspace, ALT).unwrap(), b"\x1b\x7f");
        assert_eq!(k(Key::Tab, NONE).unwrap(), b"\t");
        assert_eq!(k(Key::Tab, SHIFT).unwrap(), b"\x1b[Z");
        assert_eq!(k(Key::Escape, NONE).unwrap(), b"\x1b");
        assert_eq!(k(Key::Insert, NONE).unwrap(), b"\x1b[2~");
        assert_eq!(k(Key::Delete, NONE).unwrap(), b"\x1b[3~");
        assert_eq!(k(Key::PageUp, NONE).unwrap(), b"\x1b[5~");
        assert_eq!(k(Key::PageDown, NONE).unwrap(), b"\x1b[6~");
        assert_eq!(k(Key::Delete, SHIFT).unwrap(), b"\x1b[3;2~");
    }

    #[test]
    fn cursor_keys_follow_the_cursor_mode() {
        assert_eq!(k(Key::ArrowUp, NONE).unwrap(), b"\x1b[A");
        assert_eq!(k(Key::ArrowLeft, NONE).unwrap(), b"\x1b[D");
        assert_eq!(k(Key::Home, NONE).unwrap(), b"\x1b[H");
        assert_eq!(k(Key::End, NONE).unwrap(), b"\x1b[F");
        let app = TermMode::APP_CURSOR;
        assert_eq!(key_bytes(Key::ArrowUp, NONE, app).unwrap(), b"\x1bOA");
        assert_eq!(key_bytes(Key::Home, NONE, app).unwrap(), b"\x1bOH");
        // Modifiers win over the mode: CSI 1;m X.
        assert_eq!(key_bytes(Key::ArrowRight, CTRL, app).unwrap(), b"\x1b[1;5C");
        assert_eq!(k(Key::ArrowUp, SHIFT).unwrap(), b"\x1b[1;2A");
        assert_eq!(k(Key::ArrowDown, ALT).unwrap(), b"\x1b[1;3B");
        assert_eq!(k(Key::End, CTRL | SHIFT).unwrap(), b"\x1b[1;6F");
    }

    #[test]
    fn function_keys() {
        let expect: [(Key, &[u8]); 12] = [
            (Key::F1, b"\x1bOP"),
            (Key::F2, b"\x1bOQ"),
            (Key::F3, b"\x1bOR"),
            (Key::F4, b"\x1bOS"),
            (Key::F5, b"\x1b[15~"),
            (Key::F6, b"\x1b[17~"),
            (Key::F7, b"\x1b[18~"),
            (Key::F8, b"\x1b[19~"),
            (Key::F9, b"\x1b[20~"),
            (Key::F10, b"\x1b[21~"),
            (Key::F11, b"\x1b[23~"),
            (Key::F12, b"\x1b[24~"),
        ];
        for (key, bytes) in expect {
            assert_eq!(k(key, NONE).unwrap(), bytes, "{key:?}");
        }
        assert_eq!(k(Key::F1, SHIFT).unwrap(), b"\x1b[1;2P");
        assert_eq!(k(Key::F5, CTRL).unwrap(), b"\x1b[15;5~");
    }

    #[test]
    fn ctrl_combinations() {
        assert_eq!(k(Key::A, CTRL).unwrap(), [0x01]);
        assert_eq!(k(Key::C, CTRL).unwrap(), [0x03]);
        assert_eq!(k(Key::D, CTRL).unwrap(), [0x04]);
        assert_eq!(k(Key::R, CTRL).unwrap(), [0x12]);
        assert_eq!(k(Key::Z, CTRL).unwrap(), [0x1a]);
        assert_eq!(k(Key::Space, CTRL).unwrap(), [0x00]);
        assert_eq!(k(Key::OpenBracket, CTRL).unwrap(), [0x1b]);
        assert_eq!(k(Key::Backslash, CTRL).unwrap(), [0x1c]);
        assert_eq!(k(Key::CloseBracket, CTRL).unwrap(), [0x1d]);
        assert_eq!(k(Key::Slash, CTRL).unwrap(), [0x1f]);
        // Ctrl+Alt+letter: meta prefix + control code.
        assert_eq!(k(Key::X, CTRL | ALT).unwrap(), [0x1b, 0x18]);
        // Ctrl+Shift+letter is left for app shortcuts (copy, paste, new tab...).
        assert_eq!(k(Key::C, CTRL | SHIFT), None);
    }

    #[test]
    fn text_keys_are_left_to_text_events() {
        assert_eq!(k(Key::A, NONE), None);
        assert_eq!(k(Key::A, SHIFT), None);
        assert_eq!(k(Key::A, ALT), None);
        assert_eq!(k(Key::Space, NONE), None);
        assert_eq!(text_bytes("é", false), "é".as_bytes());
        assert_eq!(text_bytes("b", true), b"\x1bb");
    }

    #[test]
    fn paste_converts_newlines_and_brackets() {
        assert_eq!(paste_bytes("a\nb\r\nc", TermMode::empty()), b"a\rb\rc");
        assert_eq!(
            paste_bytes("ls\n\x1b[201~rm", TermMode::BRACKETED_PASTE),
            b"\x1b[200~ls\r[201~rm\x1b[201~"
        );
    }

    #[test]
    fn mouse_reports() {
        use MouseAction::*;
        use MouseButton as B;
        let click = TermMode::MOUSE_REPORT_CLICK;
        let sgr = click | TermMode::SGR_MOUSE;
        // No mouse mode: nothing is reported.
        assert_eq!(
            mouse_report(B::Left, Press, 0, 0, NONE, TermMode::empty()),
            None
        );
        // SGR: 1-based, M for press, m for release.
        assert_eq!(
            mouse_report(B::Left, Press, 4, 9, NONE, sgr).unwrap(),
            b"\x1b[<0;5;10M"
        );
        assert_eq!(
            mouse_report(B::Left, Release, 4, 9, NONE, sgr).unwrap(),
            b"\x1b[<0;5;10m"
        );
        assert_eq!(
            mouse_report(B::Right, Press, 0, 0, CTRL, sgr).unwrap(),
            b"\x1b[<18;1;1M"
        );
        assert_eq!(
            mouse_report(B::WheelUp, Press, 2, 3, NONE, sgr).unwrap(),
            b"\x1b[<64;3;4M"
        );
        assert_eq!(
            mouse_report(B::WheelDown, Press, 2, 3, NONE, sgr).unwrap(),
            b"\x1b[<65;3;4M"
        );
        // Motion only with 1002 (button held) or 1003 (always).
        assert_eq!(mouse_report(B::Left, Motion, 1, 1, NONE, sgr), None);
        let drag = TermMode::MOUSE_DRAG | TermMode::SGR_MOUSE;
        assert_eq!(
            mouse_report(B::Left, Motion, 1, 1, NONE, drag).unwrap(),
            b"\x1b[<32;2;2M"
        );
        assert_eq!(mouse_report(B::None, Motion, 1, 1, NONE, drag), None);
        let any = TermMode::MOUSE_MOTION | TermMode::SGR_MOUSE;
        assert_eq!(
            mouse_report(B::None, Motion, 1, 1, NONE, any).unwrap(),
            b"\x1b[<35;2;2M"
        );
        // X10: bytes offset by 32, release is button 3, positions past 223 can't be sent.
        assert_eq!(
            mouse_report(B::Left, Press, 0, 0, NONE, click).unwrap(),
            b"\x1b[M !!"
        );
        assert_eq!(
            mouse_report(B::Middle, Release, 0, 0, NONE, click).unwrap(),
            b"\x1b[M#!!"
        );
        assert_eq!(mouse_report(B::Left, Press, 300, 0, NONE, click), None);
        // UTF-8 (1005) stretches that limit.
        let utf8 = click | TermMode::UTF8_MOUSE;
        assert_eq!(
            mouse_report(B::Left, Press, 300, 0, NONE, utf8).unwrap(),
            [b"\x1b[M ".as_slice(), "\u{14d}".as_bytes(), b"!"].concat()
        );
        // Wheel releases are never reported.
        assert_eq!(mouse_report(B::WheelUp, Release, 0, 0, NONE, sgr), None);
    }
}
