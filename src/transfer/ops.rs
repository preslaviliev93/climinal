//! File operations from the panel (T8.6): rename, delete, new folder, new file, permissions.
//! Whatever the protocol: they go through [`RemoteFs`]. None of them replaces something that is
//! already there (SCP's `mv` would, silently).

use super::{EntryKind, FsError, FsErrorKind, RemoteFs, remove_all};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileOp {
    Rename {
        from: String,
        to: String,
    },
    /// A file, link, or a folder with everything in it.
    Delete {
        path: String,
    },
    NewFolder {
        path: String,
    },
    /// An empty file.
    NewFile {
        path: String,
    },
    Chmod {
        path: String,
        mode: u32,
    },
}

fn exists(path: &str) -> FsError {
    let name = path.rsplit('/').next().unwrap_or(path);
    FsError::new(
        FsErrorKind::Other,
        format!("\u{201c}{name}\u{201d} already exists"),
    )
}

/// Fails if something is at `path`.
async fn free(fs: &dyn RemoteFs, path: &str) -> Result<(), FsError> {
    match fs.stat(path).await {
        Ok(_) => Err(exists(path)),
        Err(e) if e.kind == FsErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Does `op`.
pub async fn apply(fs: &dyn RemoteFs, op: &FileOp) -> Result<(), FsError> {
    match op {
        FileOp::Rename { from, to } => {
            if from == to {
                return Ok(());
            }
            free(fs, to).await?;
            fs.rename(from, to).await
        }
        FileOp::Delete { path } => {
            if fs.stat(path).await?.kind == EntryKind::Dir {
                remove_all(fs, path).await
            } else {
                fs.remove_file(path).await
            }
        }
        FileOp::NewFolder { path } => {
            free(fs, path).await?;
            fs.mkdir(path).await
        }
        FileOp::NewFile { path } => {
            use tokio::io::AsyncWriteExt;
            free(fs, path).await?;
            let mut w = fs.open_write(path, 0).await?;
            w.shutdown()
                .await
                .map_err(|e| FsError::new(FsErrorKind::Other, e.to_string()).at(path))
        }
        FileOp::Chmod { path, mode } => fs.chmod(path, *mode).await,
    }
}

/// Why `name` can't be a file name, if it can't.
pub fn name_problem(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        Some("Type a name")
    } else if name.contains('/') {
        Some("A name can't contain \u{201c}/\u{201d}")
    } else if name == "." || name == ".." {
        Some("That name is taken by the system")
    } else if name.contains(['\0', '\n']) {
        Some("A name can't contain line breaks")
    } else {
        None
    }
}

/// `0o755` → `755`; with setuid, setgid or sticky bits, four digits (`4755`).
pub fn octal(mode: u32) -> String {
    if mode & 0o7000 != 0 {
        format!("{:04o}", mode & 0o7777)
    } else {
        format!("{:03o}", mode & 0o777)
    }
}

/// `"755"` / `"0644"` / `"4755"` → the bits; anything else is `None`.
pub fn parse_octal(text: &str) -> Option<u32> {
    let t = text.trim();
    if t.is_empty() || t.len() > 4 || !t.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return None;
    }
    u32::from_str_radix(t, 8).ok()
}

#[cfg(test)]
mod tests {
    use super::super::mem::MemFs;
    use super::*;

    fn run(fs: &MemFs, op: FileOp) -> Result<(), FsError> {
        crate::runtime::handle().block_on(apply(fs, &op))
    }

    #[test]
    fn operations_do_what_they_say_and_never_replace() {
        let fs = MemFs::new();
        fs.add_dir("/d");
        fs.add_file("/d/a.txt", b"a");
        fs.add_file("/d/b.txt", b"b");
        fs.add_dir("/d/sub");
        fs.add_file("/d/sub/x", b"x");

        run(
            &fs,
            FileOp::NewFolder {
                path: "/d/new".into(),
            },
        )
        .unwrap();
        run(
            &fs,
            FileOp::NewFile {
                path: "/d/new/empty".into(),
            },
        )
        .unwrap();
        let rt = crate::runtime::handle();
        assert_eq!(rt.block_on(fs.stat("/d/new/empty")).unwrap().size, 0);
        let e = run(
            &fs,
            FileOp::NewFolder {
                path: "/d/new".into(),
            },
        )
        .unwrap_err();
        assert_eq!(e.message, "\u{201c}new\u{201d} already exists");
        assert!(
            run(
                &fs,
                FileOp::NewFile {
                    path: "/d/a.txt".into()
                }
            )
            .is_err()
        );

        // Renaming onto an existing name is refused; the file stays.
        let e = run(
            &fs,
            FileOp::Rename {
                from: "/d/a.txt".into(),
                to: "/d/b.txt".into(),
            },
        )
        .unwrap_err();
        assert!(e.message.contains("already exists"), "{e}");
        run(
            &fs,
            FileOp::Rename {
                from: "/d/a.txt".into(),
                to: "/d/c.txt".into(),
            },
        )
        .unwrap();
        assert!(rt.block_on(fs.stat("/d/a.txt")).is_err());

        run(
            &fs,
            FileOp::Chmod {
                path: "/d/c.txt".into(),
                mode: 0o600,
            },
        )
        .unwrap();
        assert_eq!(rt.block_on(fs.stat("/d/c.txt")).unwrap().mode, Some(0o600));

        // A folder goes with what is in it.
        run(
            &fs,
            FileOp::Delete {
                path: "/d/sub".into(),
            },
        )
        .unwrap();
        run(
            &fs,
            FileOp::Delete {
                path: "/d/c.txt".into(),
            },
        )
        .unwrap();
        let mut left = fs.paths();
        left.sort();
        assert_eq!(left, ["/", "/d", "/d/b.txt", "/d/new", "/d/new/empty"]);
        let gone = run(
            &fs,
            FileOp::Delete {
                path: "/d/zzz".into(),
            },
        )
        .unwrap_err();
        assert_eq!(gone.kind, FsErrorKind::NotFound);
    }

    #[test]
    fn names_are_checked() {
        assert!(name_problem("ok name.txt").is_none());
        for bad in ["", "  ", "a/b", ".", "..", "a\nb"] {
            assert!(name_problem(bad).is_some(), "{bad:?}");
        }
    }

    #[test]
    fn octal_text_goes_both_ways() {
        assert_eq!(octal(0o755), "755");
        assert_eq!(octal(0o4755), "4755");
        assert_eq!(octal(0o100_644), "644");
        assert_eq!(parse_octal("644"), Some(0o644));
        assert_eq!(parse_octal("0750"), Some(0o750));
        assert_eq!(parse_octal("2775"), Some(0o2775));
        for bad in ["", "8", "12345", "rwx", "-1"] {
            assert_eq!(parse_octal(bad), None, "{bad}");
        }
    }
}
