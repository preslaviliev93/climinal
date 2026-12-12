//! Remote files (M8): [`RemoteFs`], what the file panel and transfers use to work with a
//! server's files, whatever the protocol behind it ([`sftp::SftpFs`], [`scp::ScpFs`]).
//!
//! Paths are the server's: POSIX strings, `/`-separated.

pub mod edit;
pub mod ops;
pub mod queue;
pub mod scp;
pub mod sftp;

use std::future::Future;
use std::pin::Pin;
use std::time::SystemTime;

use tokio::io::{AsyncRead, AsyncWrite};

/// What a [`RemoteFs`] call returns: a boxed future, so the trait works behind `dyn`.
pub type FsFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, FsError>> + Send + 'a>>;

/// A file being read from the server.
pub type Reader = Box<dyn AsyncRead + Send + Unpin>;
/// A file being written to the server: shut it down to finish the file.
pub type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// A server's files.
pub trait RemoteFs: Send + Sync {
    /// The folder the server starts in (the user's home).
    fn home(&self) -> FsFuture<'_, String>;
    /// A folder's entries, without `.` and `..`. Symbolic links are listed as links.
    fn list<'a>(&'a self, dir: &'a str) -> FsFuture<'a, Vec<Entry>>;
    /// One entry; a symbolic link is described itself, not what it points to.
    fn stat<'a>(&'a self, path: &'a str) -> FsFuture<'a, Entry>;
    fn mkdir<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()>;
    fn rename<'a>(&'a self, from: &'a str, to: &'a str) -> FsFuture<'a, ()>;
    fn remove_file<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()>;
    /// Removes an empty folder (see [`remove_all`] for the rest).
    fn remove_dir<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()>;
    /// Sets the permission bits (`0o644`, …).
    fn chmod<'a>(&'a self, path: &'a str, mode: u32) -> FsFuture<'a, ()>;
    fn open_read<'a>(&'a self, path: &'a str) -> FsFuture<'a, Reader>;
    /// Creates the file, or empties it if it exists. `size`: the bytes that will be written
    /// (SCP announces it before the data); writing more, or shutting down with fewer, fails.
    fn open_write<'a>(&'a self, path: &'a str, size: u64) -> FsFuture<'a, Writer>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

/// A file or folder on the server.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// Permission bits (`0o755`), if the server said.
    pub mode: Option<u32>,
    /// The owner's name, or the number when that is all the server said (SFTP stat).
    pub owner: Option<String>,
    pub group: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsErrorKind {
    NotFound,
    PermissionDenied,
    /// The connection or the protocol failed (not the file).
    Connection,
    /// The server doesn't offer the protocol (SFTP subsystem off).
    Unsupported,
    Other,
}

/// Why a remote file operation failed, in words the user can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsError {
    pub kind: FsErrorKind,
    pub message: String,
}

impl FsError {
    pub fn new(kind: FsErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// The same error, saying which path it was about.
    pub fn at(mut self, path: &str) -> Self {
        self.message = format!("{path}: {}", self.message);
        self
    }
}

impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FsError {}

/// `name` inside folder `dir`.
pub fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// The folder `path` is in (`/` for the root and its children).
pub fn parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None if path.starts_with('/') => "/".to_owned(),
        Some(i) => trimmed[..i].to_owned(),
        None => ".".to_owned(),
    }
}

/// Removes a file, or a folder with everything in it. Links are removed, never followed.
pub async fn remove_all(fs: &dyn RemoteFs, path: &str) -> Result<(), FsError> {
    if fs.stat(path).await?.kind != EntryKind::Dir {
        return fs.remove_file(path).await;
    }
    // Depth first, without recursion in the future itself: folders are emptied, then removed
    // children before parents.
    let mut stack = vec![(path.to_owned(), false)];
    while let Some((dir, emptied)) = stack.pop() {
        if emptied {
            fs.remove_dir(&dir).await?;
            continue;
        }
        stack.push((dir.clone(), true));
        for entry in fs.list(&dir).await? {
            let child = join(&dir, &entry.name);
            if entry.kind == EntryKind::Dir {
                stack.push((child, false));
            } else {
                fs.remove_file(&child).await?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub mod mem {
    //! A [`RemoteFs`] in memory, for tests.

    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};

    use super::*;

    #[derive(Debug, Clone)]
    enum Node {
        Dir,
        File(Vec<u8>),
        Link,
    }

    /// Paths are absolute; `/` always exists.
    #[derive(Default, Clone)]
    pub struct MemFs {
        nodes: Arc<Mutex<BTreeMap<String, (Node, u32)>>>,
    }

    fn missing(path: &str) -> FsError {
        FsError::new(FsErrorKind::NotFound, "No such file").at(path)
    }

    impl MemFs {
        pub fn new() -> Self {
            let fs = Self::default();
            fs.nodes().insert("/".into(), (Node::Dir, 0o755));
            fs
        }

        fn nodes(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, (Node, u32)>> {
            self.nodes.lock().unwrap()
        }

        pub fn add_file(&self, path: &str, data: &[u8]) {
            self.nodes()
                .insert(path.into(), (Node::File(data.to_vec()), 0o644));
        }

        pub fn add_dir(&self, path: &str) {
            self.nodes().insert(path.into(), (Node::Dir, 0o755));
        }

        pub fn add_link(&self, path: &str) {
            self.nodes().insert(path.into(), (Node::Link, 0o777));
        }

        /// Every path, sorted.
        pub fn paths(&self) -> Vec<String> {
            self.nodes().keys().cloned().collect()
        }

        fn entry(path: &str, node: &Node, mode: u32) -> Entry {
            let (kind, size) = match node {
                Node::Dir => (EntryKind::Dir, 0),
                Node::File(d) => (EntryKind::File, d.len() as u64),
                Node::Link => (EntryKind::Symlink, 0),
            };
            Entry {
                name: path.rsplit('/').next().unwrap_or_default().to_owned(),
                kind,
                size,
                modified: None,
                mode: Some(mode),
                owner: None,
                group: None,
            }
        }

        fn sync<T: Send + 'static>(r: Result<T, FsError>) -> FsFuture<'static, T> {
            Box::pin(std::future::ready(r))
        }
    }

    /// Writes into the file as it goes.
    struct MemWriter {
        fs: MemFs,
        path: String,
    }

    impl AsyncWrite for MemWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            if let Some((Node::File(d), _)) = self.fs.nodes().get_mut(&self.path) {
                d.extend_from_slice(buf);
            }
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    impl RemoteFs for MemFs {
        fn home(&self) -> FsFuture<'_, String> {
            Self::sync(Ok("/".into()))
        }

        fn list<'a>(&'a self, dir: &'a str) -> FsFuture<'a, Vec<Entry>> {
            let nodes = self.nodes();
            let r = match nodes.get(dir) {
                Some((Node::Dir, _)) => Ok(nodes
                    .iter()
                    .filter(|(p, _)| *p != "/" && parent(p) == dir)
                    .map(|(p, (n, m))| Self::entry(p, n, *m))
                    .collect()),
                Some(_) => Err(FsError::new(FsErrorKind::Other, "Not a folder").at(dir)),
                None => Err(missing(dir)),
            };
            Self::sync(r)
        }

        fn stat<'a>(&'a self, path: &'a str) -> FsFuture<'a, Entry> {
            let r = self
                .nodes()
                .get(path)
                .map(|(n, m)| Self::entry(path, n, *m))
                .ok_or_else(|| missing(path));
            Self::sync(r)
        }

        fn mkdir<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()> {
            let mut nodes = self.nodes();
            let r = if nodes.contains_key(path) {
                Err(FsError::new(FsErrorKind::Other, "Already exists").at(path))
            } else if !matches!(nodes.get(&parent(path)), Some((Node::Dir, _))) {
                Err(missing(&parent(path)))
            } else {
                nodes.insert(path.into(), (Node::Dir, 0o755));
                Ok(())
            };
            Self::sync(r)
        }

        fn rename<'a>(&'a self, from: &'a str, to: &'a str) -> FsFuture<'a, ()> {
            let mut nodes = self.nodes();
            let moved: Vec<String> = nodes
                .keys()
                .filter(|p| *p == from || p.starts_with(&format!("{from}/")))
                .cloned()
                .collect();
            let r = if moved.is_empty() {
                Err(missing(from))
            } else {
                for p in moved {
                    let node = nodes.remove(&p).unwrap();
                    nodes.insert(format!("{to}{}", &p[from.len()..]), node);
                }
                Ok(())
            };
            Self::sync(r)
        }

        fn remove_file<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()> {
            let mut nodes = self.nodes();
            let r = match nodes.get(path) {
                Some((Node::Dir, _)) => Err(FsError::new(FsErrorKind::Other, "Is a folder")),
                Some(_) => {
                    nodes.remove(path);
                    Ok(())
                }
                None => Err(missing(path)),
            };
            Self::sync(r)
        }

        fn remove_dir<'a>(&'a self, path: &'a str) -> FsFuture<'a, ()> {
            let mut nodes = self.nodes();
            let has_children = nodes.keys().any(|p| p.starts_with(&format!("{path}/")));
            let r = match nodes.get(path) {
                Some((Node::Dir, _)) if has_children => {
                    Err(FsError::new(FsErrorKind::Other, "Folder not empty").at(path))
                }
                Some((Node::Dir, _)) => {
                    nodes.remove(path);
                    Ok(())
                }
                Some(_) => Err(FsError::new(FsErrorKind::Other, "Not a folder").at(path)),
                None => Err(missing(path)),
            };
            Self::sync(r)
        }

        fn chmod<'a>(&'a self, path: &'a str, mode: u32) -> FsFuture<'a, ()> {
            let r = match self.nodes().get_mut(path) {
                Some((_, m)) => {
                    *m = mode;
                    Ok(())
                }
                None => Err(missing(path)),
            };
            Self::sync(r)
        }

        fn open_read<'a>(&'a self, path: &'a str) -> FsFuture<'a, Reader> {
            let r = match self.nodes().get(path) {
                Some((Node::File(d), _)) => Ok(Box::new(std::io::Cursor::new(d.clone())) as Reader),
                Some(_) => Err(FsError::new(FsErrorKind::Other, "Not a file").at(path)),
                None => Err(missing(path)),
            };
            Self::sync(r)
        }

        fn open_write<'a>(&'a self, path: &'a str, _size: u64) -> FsFuture<'a, Writer> {
            let mut nodes = self.nodes();
            let r = if matches!(nodes.get(&parent(path)), Some((Node::Dir, _))) {
                nodes.insert(path.into(), (Node::File(Vec::new()), 0o644));
                Ok(Box::new(MemWriter {
                    fs: self.clone(),
                    path: path.into(),
                }) as Writer)
            } else {
                Err(missing(&parent(path)))
            };
            Self::sync(r)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mem::MemFs;
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn paths_join_and_split() {
        assert_eq!(join("/home/me", "a.txt"), "/home/me/a.txt");
        assert_eq!(join("/", "etc"), "/etc");
        assert_eq!(join("", "x"), "x");
        assert_eq!(parent("/home/me/a.txt"), "/home/me");
        assert_eq!(parent("/home/me/"), "/home");
        assert_eq!(parent("/etc"), "/");
        assert_eq!(parent("/"), "/");
        assert_eq!(parent("a"), ".");
        assert_eq!(parent("a/b"), "a");
    }

    #[test]
    fn removing_a_folder_removes_what_is_in_it_but_not_what_links_point_to() {
        let fs = MemFs::new();
        fs.add_dir("/keep");
        fs.add_file("/keep/precious", b"x");
        fs.add_dir("/t");
        fs.add_file("/t/a", b"1");
        fs.add_dir("/t/sub");
        fs.add_dir("/t/sub/deeper");
        fs.add_file("/t/sub/deeper/b", b"2");
        // A link to /keep: removed as a link, /keep stays.
        fs.add_link("/t/sub/to-keep");
        fs.add_file("/other", b"3");
        crate::runtime::handle()
            .block_on(remove_all(&fs, "/t"))
            .unwrap();
        assert_eq!(fs.paths(), ["/", "/keep", "/keep/precious", "/other"]);
        // A file goes the same way; a missing path says so.
        let rt = crate::runtime::handle();
        rt.block_on(remove_all(&fs, "/other")).unwrap();
        let err = rt.block_on(remove_all(&fs, "/other")).unwrap_err();
        assert_eq!(err.kind, FsErrorKind::NotFound);
        assert!(err.message.starts_with("/other"), "{err}");
    }

    #[test]
    fn files_stream_in_and_out_through_the_trait() {
        let fs: Box<dyn RemoteFs> = Box::new(MemFs::new());
        let rt = crate::runtime::handle();
        rt.block_on(async {
            let mut w = fs.open_write("/f", 11).await.unwrap();
            w.write_all(b"hello ").await.unwrap();
            w.write_all(b"world").await.unwrap();
            w.shutdown().await.unwrap();
            let mut text = String::new();
            fs.open_read("/f")
                .await
                .unwrap()
                .read_to_string(&mut text)
                .await
                .unwrap();
            assert_eq!(text, "hello world");
            assert_eq!(fs.stat("/f").await.unwrap().size, 11);
            assert_eq!(
                fs.open_write("/nope/f", 0).await.err().unwrap().kind,
                FsErrorKind::NotFound
            );
        });
    }
}
