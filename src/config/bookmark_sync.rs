//! Keeps the bookmarks the UI shows in step with `bookmarks.toml`, without file work on the UI
//! thread.
//!
//! The UI owns a copy ([`BookmarkSync::contents`]) and applies each [`Change`] to it at once, so
//! the sidebar never waits. The change also goes to a worker thread that owns the
//! [`BookmarkStore`]: it applies the change, saves (lock, re-read, merge, atomic write) and sends
//! back what was saved. Between changes the worker watches the file and reloads it when another
//! climinal window or a hand edit changes it. A save that fails (the file locked for too long, a
//! full disk) is retried on the next tick, and the error is shown until a save works.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime};

use super::bookmarks::{BookmarkStore, Change, Contents, LoadOutcome};

/// How often the worker looks for changes made elsewhere (and retries a failed save).
const WATCH_EVERY: Duration = Duration::from_millis(1000);

enum Msg {
    Change(u64, Change),
}

enum Update {
    /// What the file now holds, after every change up to `seq`.
    Saved {
        seq: u64,
        contents: Contents,
    },
    Loaded(LoadOutcome),
    Error(String),
}

/// A message for the user about the bookmarks file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The file did not parse; it was moved aside to this path.
    MovedAside(PathBuf),
}

pub struct BookmarkSync {
    contents: Contents,
    loaded: bool,
    /// The last change sent; the worker's copy replaces ours only once it has them all.
    sent: u64,
    error: Option<String>,
    notices: Vec<Notice>,
    tx: Option<Sender<Msg>>,
    rx: Receiver<Update>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl BookmarkSync {
    /// Starts the worker, which loads `path`. `wake` is called (from the worker) when there is
    /// something new for [`poll`](Self::poll).
    pub fn start(path: &Path, wake: impl Fn() + Send + 'static) -> Self {
        let (tx, worker_rx) = mpsc::channel();
        let (worker_tx, rx) = mpsc::channel();
        let path = path.to_owned();
        let worker = std::thread::Builder::new()
            .name("bookmarks".into())
            .spawn(move || run(&path, &worker_rx, &worker_tx, &wake));
        let (worker, error) = match worker {
            Ok(w) => (Some(w), None),
            Err(e) => (None, Some(format!("Bookmarks can't be saved: {e}"))),
        };
        Self {
            contents: Contents::default(),
            loaded: false,
            sent: 0,
            error,
            notices: Vec::new(),
            tx: worker.is_some().then_some(tx),
            rx,
            worker,
        }
    }

    pub fn contents(&self) -> &Contents {
        &self.contents
    }

    /// The file has been read (until then the list is empty because it isn't known yet).
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// The last save or load error, until a save works again.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Messages for the user, each returned once.
    pub fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    /// Applies `change` here at once and has the worker save it.
    pub fn apply(&mut self, change: Change) {
        self.contents.apply(&change);
        if let Some(tx) = &self.tx {
            self.sent += 1;
            if tx.send(Msg::Change(self.sent, change)).is_err() {
                self.error = Some("Bookmarks can't be saved: the saving thread stopped".into());
            }
        }
    }

    /// Takes in what the worker sent. Call once a frame.
    pub fn poll(&mut self) {
        while let Ok(update) = self.rx.try_recv() {
            match update {
                Update::Loaded(outcome) => {
                    self.loaded = true;
                    if let LoadOutcome::MovedAsideInvalid(path) = outcome {
                        self.notices.push(Notice::MovedAside(path));
                    }
                }
                // Older than our latest change: a newer copy is on its way.
                Update::Saved { seq, contents } if seq == self.sent => {
                    self.contents = contents;
                    self.error = None;
                }
                Update::Saved { .. } => {}
                Update::Error(e) => self.error = Some(e),
            }
        }
    }
}

impl Drop for BookmarkSync {
    /// Lets the worker save what is left, then waits for it (at most the file lock's wait).
    fn drop(&mut self) {
        self.tx = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// The file's identity for change detection: modified time and length.
fn stamp(path: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn run(path: &Path, rx: &Receiver<Msg>, tx: &Sender<Update>, wake: &dyn Fn()) {
    let send = |update: Update| {
        let _ = tx.send(update);
        wake();
    };
    let mut store = loop {
        match BookmarkStore::load(path) {
            Ok((store, outcome)) => {
                tracing::info!(count = store.bookmarks().len(), "bookmarks loaded");
                send(Update::Loaded(outcome));
                break store;
            }
            Err(e) => {
                tracing::warn!("cannot load bookmarks: {e:#}");
                send(Update::Error(format!("Can't read the bookmarks: {e:#}")));
                // Retry; stop if the app has gone.
                if matches!(
                    rx.recv_timeout(WATCH_EVERY),
                    Err(RecvTimeoutError::Disconnected)
                ) {
                    return;
                }
            }
        }
    };
    let mut seq = 0;
    send(Update::Saved {
        seq,
        contents: store.contents().clone(),
    });
    let mut seen = stamp(path);
    let mut failing = false;
    loop {
        let first = rx.recv_timeout(WATCH_EVERY);
        let closing = matches!(first, Err(RecvTimeoutError::Disconnected));
        if let Ok(msg) = first {
            // Take every change already queued: one save for a burst of edits.
            for Msg::Change(n, change) in std::iter::once(msg).chain(rx.try_iter()) {
                store.apply(&change);
                seq = n;
            }
        }
        if store.is_dirty() {
            match store.save() {
                Ok(()) => {
                    seen = stamp(path);
                    failing = false;
                    send(Update::Saved {
                        seq,
                        contents: store.contents().clone(),
                    });
                }
                Err(e) => {
                    tracing::warn!("cannot save bookmarks: {e:#}");
                    if !failing || closing {
                        send(Update::Error(format!("Can't save the bookmarks: {e:#}")));
                    }
                    failing = true;
                }
            }
        } else if !closing && stamp(path) != seen {
            match store.reload() {
                Ok(()) => {
                    seen = stamp(path);
                    tracing::info!(
                        count = store.bookmarks().len(),
                        "bookmarks changed elsewhere, reloaded"
                    );
                    send(Update::Saved {
                        seq,
                        contents: store.contents().clone(),
                    });
                }
                Err(e) => tracing::debug!("cannot reload bookmarks yet: {e:#}"),
            }
        }
        if closing {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::bookmarks::{Bookmark, BookmarkKind};
    use super::*;
    use std::time::Instant;

    fn wait_for(sync: &mut BookmarkSync, what: impl Fn(&BookmarkSync) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            sync.poll();
            if what(sync) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn named(name: &str) -> Bookmark {
        let mut b = Bookmark::new(BookmarkKind::Ssh, name);
        b.host = "h".into();
        b
    }

    #[test]
    fn changes_show_at_once_and_reach_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        let mut sync = BookmarkSync::start(&path, || {});
        wait_for(&mut sync, BookmarkSync::is_loaded);
        for i in 0..20 {
            sync.apply(Change::Add(named(&format!("b{i}"))));
        }
        // Shown before anything is saved.
        assert_eq!(sync.contents().bookmarks.len(), 20);
        sync.apply(Change::AddFolder("Empty".into()));
        drop(sync);
        let (store, _) = BookmarkStore::load(&path).unwrap();
        assert_eq!(store.bookmarks().len(), 20);
        assert_eq!(store.contents().folders, ["Empty"]);
    }

    #[test]
    fn changes_made_elsewhere_show_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        let mut a = BookmarkSync::start(&path, || {});
        let mut b = BookmarkSync::start(&path, || {});
        wait_for(&mut a, BookmarkSync::is_loaded);
        wait_for(&mut b, BookmarkSync::is_loaded);
        a.apply(Change::Add(named("from-a")));
        b.apply(Change::Add(named("from-b")));
        let both = |s: &BookmarkSync| s.contents().bookmarks.len() == 2;
        wait_for(&mut a, both);
        wait_for(&mut b, both);
        assert!(a.error().is_none() && b.error().is_none());
    }

    #[test]
    fn an_invalid_file_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bookmarks.toml");
        std::fs::write(&path, "this is [not toml").unwrap();
        let mut sync = BookmarkSync::start(&path, || {});
        wait_for(&mut sync, BookmarkSync::is_loaded);
        let notices = sync.take_notices();
        assert!(matches!(notices.as_slice(), [Notice::MovedAside(p)] if p.exists()));
        assert!(sync.take_notices().is_empty());
    }
}
