//! Text selection and link detection on top of alacritty's grid.
//!
//! Selections live in grid coordinates (negative lines are scrollback), so they stay on the same
//! text while the view scrolls, and alacritty moves them along when new output scrolls the grid.

use alacritty_terminal::Term;
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;

/// Link schemes that Ctrl+click opens. Anything else (file:, custom app protocols from OSC 8
/// links a program printed) is ignored: a terminal shouldn't launch arbitrary handlers.
const OPENABLE: [&str; 4] = ["https://", "http://", "ftp://", "mailto:"];

/// Starts a selection at `point` (replacing any previous one).
pub fn start<T>(term: &mut Term<T>, ty: SelectionType, point: Point, side: Side) {
    term.selection = Some(Selection::new(ty, point, side));
}

/// Moves the selection's moving end to `point`.
pub fn update<T>(term: &mut Term<T>, point: Point, side: Side) {
    if let Some(sel) = term.selection.as_mut() {
        sel.update(point, side);
    }
}

/// The selected text, if any: trailing padding is trimmed, wrapped lines are joined.
pub fn text<T>(term: &Term<T>) -> Option<String> {
    let sel = term.selection.as_ref()?;
    if sel.is_empty() {
        return None;
    }
    term.selection_to_string().filter(|t| !t.is_empty())
}

/// Selects the whole scrollback and screen.
pub fn select_all<T>(term: &mut Term<T>) {
    let top = Point::new(Line(-(term.grid().history_size() as i32)), Column(0));
    let bottom = Point::new(
        Line(term.screen_lines() as i32 - 1),
        Column(term.columns() - 1),
    );
    let mut sel = Selection::new(SelectionType::Lines, top, Side::Left);
    sel.update(bottom, Side::Right);
    term.selection = Some(sel);
}

/// A link under the pointer: where it starts and ends (inclusive) and what to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    pub start: Point,
    pub end: Point,
    pub uri: String,
}

/// The openable link at `point`: an OSC 8 hyperlink or a plain-text URL.
pub fn link_at<T>(term: &Term<T>, point: Point) -> Option<Link> {
    let grid = term.grid();
    if point.line.0 < -(grid.history_size() as i32)
        || point.line.0 >= grid.screen_lines() as i32
        || point.column.0 >= grid.columns()
    {
        return None;
    }
    if let Some(link) = grid[point].hyperlink() {
        let uri = link.uri().to_owned();
        if !is_openable(&uri) {
            return None;
        }
        // The link's extent on this row: neighbouring cells with the same hyperlink.
        let same =
            |c: usize| grid[Point::new(point.line, Column(c))].hyperlink() == Some(link.clone());
        let mut first = point.column.0;
        while first > 0 && same(first - 1) {
            first -= 1;
        }
        let mut last = point.column.0;
        while last + 1 < grid.columns() && same(last + 1) {
            last += 1;
        }
        return Some(Link {
            start: Point::new(point.line, Column(first)),
            end: Point::new(point.line, Column(last)),
            uri,
        });
    }

    // Plain text: the whole logical line (rows joined by soft wraps), with each char's cell.
    let wraps = |line: i32| {
        grid[Line(line)][Column(grid.columns() - 1)]
            .flags
            .contains(Flags::WRAPLINE)
    };
    let top_line = -(grid.history_size() as i32);
    let mut first = point.line.0;
    while first > top_line && wraps(first - 1) {
        first -= 1;
    }
    let mut last = point.line.0;
    while last + 1 < grid.screen_lines() as i32 && wraps(last) {
        last += 1;
    }
    let mut chars = Vec::new();
    for line in first..=last {
        for col in 0..grid.columns() {
            let p = Point::new(Line(line), Column(col));
            let cell = &grid[p];
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            chars.push((cell.c, p));
        }
    }
    let text: String = chars.iter().map(|(c, _)| *c).collect();
    let at = chars.iter().position(|(_, p)| *p == point)?;
    find_urls(&text)
        .into_iter()
        .find(|r| r.contains(&at))
        .map(|r| Link {
            start: chars[r.start].1,
            end: chars[r.end - 1].1,
            uri: chars[r].iter().map(|(c, _)| *c).collect(),
        })
}

fn is_openable(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    OPENABLE.iter().any(|s| lower.starts_with(s))
}

/// Char-index ranges of URLs in `text`.
fn find_urls(text: &str) -> Vec<std::ops::Range<usize>> {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars.iter().map(|c| c.to_ascii_lowercase()).collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let at_word_start = i == 0 || !chars[i - 1].is_alphanumeric();
        let scheme = OPENABLE
            .iter()
            .find(|s| lower[i..].iter().take(s.len()).copied().eq(s.chars()));
        let (true, Some(scheme)) = (at_word_start, scheme) else {
            i += 1;
            continue;
        };
        let mut end = i + scheme.len();
        while end < chars.len() && is_url_char(chars[end]) {
            end += 1;
        }
        // Trailing punctuation usually ends the sentence, not the URL; a closing bracket only
        // belongs to the URL if it has an opening one inside it (Wikipedia-style links).
        while end > i + scheme.len() {
            let c = chars[end - 1];
            let unbalanced = |open: char, close: char| {
                c == close && {
                    let s = &chars[i..end];
                    s.iter().filter(|&&x| x == open).count()
                        < s.iter().filter(|&&x| x == close).count()
                }
            };
            if ".,;:!?'\"".contains(c) || unbalanced('(', ')') || unbalanced('[', ']') {
                end -= 1;
            } else {
                break;
            }
        }
        if end > i + scheme.len() {
            found.push(i..end);
        }
        i = end.max(i + 1);
    }
    found
}

fn is_url_char(c: char) -> bool {
    !c.is_whitespace() && !c.is_control() && !"<>\"`{}|\\^".contains(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        find_urls(text)
            .into_iter()
            .map(|r| chars[r].iter().collect())
            .collect()
    }

    #[test]
    fn finds_urls_in_text() {
        assert_eq!(
            urls("see https://example.com/a?b=1."),
            ["https://example.com/a?b=1"]
        );
        assert_eq!(urls("(http://x.org/y)"), ["http://x.org/y"]);
        assert_eq!(
            urls("https://en.wikipedia.org/wiki/Rust_(language), ok"),
            ["https://en.wikipedia.org/wiki/Rust_(language)"]
        );
        assert_eq!(urls("<https://a.b/c>"), ["https://a.b/c"]);
        assert_eq!(
            urls("mailto:me@example.com and ftp://f.example/x"),
            ["mailto:me@example.com", "ftp://f.example/x"]
        );
        assert!(urls("nothttps://x.y https:// file:///etc/passwd").is_empty());
        assert_eq!(urls("HTTPS://UPPER.CASE"), ["HTTPS://UPPER.CASE"]);
    }

    #[test]
    fn only_safe_schemes_open() {
        assert!(is_openable("https://x"));
        assert!(is_openable("MAILTO:a@b"));
        assert!(!is_openable("file:///C:/Windows/System32/calc.exe"));
        assert!(!is_openable("ms-settings:"));
        assert!(!is_openable("javascript:alert(1)"));
    }

    #[test]
    fn links_on_the_grid() {
        use crate::terminal::Session;
        use crate::transport::{Sink, TermSize};

        let (s, sink, _) = Session::for_test(TermSize::new(20, 5));
        // A plain URL soft-wrapped over two rows, an OSC 8 link, and an OSC 8 link to a file.
        sink.feed(b"go https://example.com/abc/def ok\r\n");
        sink.feed(b"\x1b]8;;https://docs.rs/\x1b\\\x1b[4mdocs\x1b[0m\x1b]8;;\x1b\\ ");
        sink.feed(b"\x1b]8;;file:///C:/x.exe\x1b\\run\x1b]8;;\x1b\\");
        let term = s.term.lock();
        let at = |line: i32, col: usize| link_at(&term, Point::new(Line(line), Column(col)));

        let wrapped = at(1, 2).expect("second row of the wrapped URL");
        assert_eq!(wrapped.uri, "https://example.com/abc/def");
        assert_eq!(wrapped.start, Point::new(Line(0), Column(3)));
        assert_eq!(wrapped.end, Point::new(Line(1), Column(9)));
        assert_eq!(at(0, 3), Some(wrapped));
        assert_eq!(at(0, 1), None, "'go' is not part of it");
        assert_eq!(at(1, 12), None, "'ok' is not part of it");

        let docs = at(2, 1).expect("OSC 8 link");
        assert_eq!(
            (docs.uri.as_str(), docs.start.column.0, docs.end.column.0),
            ("https://docs.rs/", 0, 3)
        );
        assert_eq!(at(2, 6), None, "file: links are not opened");
    }
}
