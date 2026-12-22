//! Command snippets (`snippets.toml`, T11.3): saved commands with a name, a folder, the text
//! and whether Enter is pressed after it. `{placeholders}` in the text are asked for when the
//! snippet runs. The text is a command, never a secret by design, but it is treated as private
//! all the same: it is never logged.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::bookmarks::new_id;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    /// Stable across renames; an import matches by it.
    pub id: String,
    pub name: String,
    /// `/`-separated folder path; empty = top level.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub folder: String,
    /// What is typed; `{name}` is a placeholder asked for on run, `{{` and `}}` are braces.
    pub text: String,
    /// Press Enter after the text.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enter: bool,
}

fn yes() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
fn is_true(b: &bool) -> bool {
    *b
}

impl Snippet {
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            folder: String::new(),
            text: text.into(),
            enter: true,
        }
    }

    /// The placeholders of the text, in order of first use, each once.
    pub fn placeholders(&self) -> Vec<String> {
        placeholders(&self.text)
    }
}

/// The placeholders in `text`: `{name}` with a name of letters, digits, `_`, `-`, spaces or
/// `.`; `{{` and `}}` are literal braces. In order of first use, each once.
pub fn placeholders(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for_each_part(text, |part| {
        if let Part::Placeholder(name) = part
            && !out.iter().any(|n| n == name)
        {
            out.push(name.to_owned());
        }
    });
    out
}

/// `text` with every `{name}` replaced by its value (a missing one stays as typed) and `{{`,
/// `}}` turned into single braces.
pub fn fill(text: &str, values: &[(String, String)]) -> String {
    let mut out = String::with_capacity(text.len());
    for_each_part(text, |part| match part {
        Part::Text(t) => out.push_str(t),
        Part::Brace(c) => out.push(c),
        Part::Placeholder(name) => match values.iter().find(|(n, _)| n == name) {
            Some((_, v)) => out.push_str(v),
            None => {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
        },
    });
    out
}

enum Part<'a> {
    Text(&'a str),
    Brace(char),
    Placeholder(&'a str),
}

fn for_each_part<'a>(text: &'a str, mut f: impl FnMut(Part<'a>)) {
    let mut rest = text;
    while let Some(i) = rest.find(['{', '}']) {
        if i > 0 {
            f(Part::Text(&rest[..i]));
        }
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            f(Part::Brace(tail.chars().next().unwrap_or('{')));
            rest = &tail[2..];
            continue;
        }
        if let Some(end) = tail.strip_prefix('{').and_then(|t| t.find('}')) {
            let name = &tail[1..=end];
            if !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' ' | '.'))
            {
                f(Part::Placeholder(name));
                rest = &tail[end + 2..];
                continue;
            }
        }
        // A lone brace, or one that doesn't open a placeholder: literal.
        f(Part::Text(&tail[..1]));
        rest = &tail[1..];
    }
    if !rest.is_empty() {
        f(Part::Text(rest));
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippets {
    #[serde(default, rename = "snippet", skip_serializing_if = "Vec::is_empty")]
    pub snippets: Vec<Snippet>,
}

impl Snippets {
    /// A missing or unreadable file gives an empty list (an unreadable one is kept aside).
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).unwrap_or_else(|e| {
                tracing::warn!("{}: {e:#}; starting with no snippets", path.display());
                let _ = std::fs::copy(path, path.with_extension("toml.broken"));
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).context("cannot parse the snippets file")
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = toml::to_string_pretty(self).context("cannot serialize the snippets")?;
        super::write_atomic(path, text.as_bytes())
    }

    pub fn get(&self, id: &str) -> Option<&Snippet> {
        self.snippets.iter().find(|s| s.id == id)
    }

    /// Adds or replaces (by id); keeps the list sorted by folder, then name.
    pub fn put(&mut self, snippet: Snippet) {
        match self.snippets.iter_mut().find(|s| s.id == snippet.id) {
            Some(slot) => *slot = snippet,
            None => self.snippets.push(snippet),
        }
        self.sort();
    }

    pub fn remove(&mut self, id: &str) -> Option<Snippet> {
        let i = self.snippets.iter().position(|s| s.id == id)?;
        Some(self.snippets.remove(i))
    }

    /// Every folder named by a snippet, sorted.
    pub fn folders(&self) -> Vec<String> {
        self.snippets
            .iter()
            .filter(|s| !s.folder.is_empty())
            .map(|s| s.folder.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Takes `other`'s snippets in: one with a known id replaces ours, the rest are added.
    /// Returns how many were new and how many replaced.
    pub fn merge(&mut self, other: Snippets) -> (usize, usize) {
        let (mut new, mut replaced) = (0, 0);
        for s in other.snippets {
            if self.get(&s.id).is_some() {
                replaced += 1;
            } else {
                new += 1;
            }
            self.put(s);
        }
        (new, replaced)
    }

    fn sort(&mut self) {
        self.snippets.sort_by(|a, b| {
            a.folder
                .to_lowercase()
                .cmp(&b.folder.to_lowercase())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_found_once_and_filled() {
        let text = "ssh {user}@{host} -p {port}; echo {{literal}} {user} {bad name!} {}";
        assert_eq!(placeholders(text), ["user", "host", "port"]);
        let values = [
            ("user".to_owned(), "root".to_owned()),
            ("host".to_owned(), "db".to_owned()),
        ];
        assert_eq!(
            fill(text, &values),
            "ssh root@db -p {port}; echo {literal} root {bad name!} {}"
        );
        assert_eq!(placeholders("no braces"), Vec::<String>::new());
        assert_eq!(fill("a }} b {{ c", &[]), "a } b { c");
        assert_eq!(fill("{unclosed", &[]), "{unclosed");
    }

    #[test]
    fn snippets_round_trip_and_sort() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snippets.toml");
        let mut list = Snippets::load(&path);
        assert!(list.snippets.is_empty(), "no file: no snippets");
        let mut tail = Snippet::new("tail syslog", "tail -f /var/log/syslog");
        tail.folder = "Logs".into();
        let mut df = Snippet::new("disk", "df -h {path}");
        df.enter = false;
        list.put(tail.clone());
        list.put(df.clone());
        list.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[[snippet]]"), "{text}");
        assert!(
            !text.contains("enter = true"),
            "the default is left out: {text}"
        );
        assert!(text.contains("enter = false"), "{text}");
        let loaded = Snippets::load(&path);
        assert_eq!(
            loaded.snippets,
            [df.clone(), tail.clone()],
            "top level first, then folders"
        );
        assert_eq!(loaded.folders(), ["Logs"]);
        assert_eq!(loaded.get(&df.id).unwrap().placeholders(), ["path"]);

        // Merging: a known id replaces, a new one adds.
        let mut other = Snippets::default();
        let mut renamed = tail.clone();
        renamed.name = "syslog".into();
        other.put(renamed.clone());
        other.put(Snippet::new("uptime", "uptime"));
        let mut list = loaded;
        assert_eq!(list.merge(other), (1, 1));
        assert_eq!(list.snippets.len(), 3);
        assert_eq!(list.get(&tail.id).unwrap().name, "syslog");
        assert!(list.remove(&df.id).is_some());
        assert!(list.remove(&df.id).is_none());

        // A broken file is kept aside and the list starts empty.
        std::fs::write(&path, "[[snippet]]\nname = 1\n").unwrap();
        assert!(Snippets::load(&path).snippets.is_empty());
        assert!(path.with_extension("toml.broken").exists());
    }
}
