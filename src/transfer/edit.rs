//! Editing a remote file in a Windows program (T8.7): the file is downloaded into its own temp
//! folder and opened; every save (a new modified time or size that holds still for one more
//! look) is uploaded back in place. It runs until its token is cancelled (the session closed);
//! the app removes the temp folder.
//!
//! Saves are noticed by looking every [`POLL`]: it works with editors that write in place
//! (Notepad) and ones that replace the file (most others), and costs nothing worth measuring.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use super::{FsError, FsErrorKind, RemoteFs};

/// How often the file is looked at.
pub const POLL: Duration = Duration::from_millis(700);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditEvent {
    /// Downloaded and handed to the editor.
    Opened,
    /// A save went to the server.
    Saved,
    Failed(String),
}

/// Opens the downloaded file in the editor (it may wait for Windows: runs on a blocking
/// thread).
pub type Opener = Box<dyn FnOnce(&Path) -> Result<(), String> + Send>;

pub type Events = Arc<dyn Fn(EditEvent) + Send + Sync>;

/// When and how big the file was when last looked at.
type Stamp = (Option<SystemTime>, u64);

async fn stamp(path: &Path) -> Option<Stamp> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    Some((meta.modified().ok(), meta.len()))
}

fn local_error(e: &std::io::Error, path: &Path) -> FsError {
    FsError::new(FsErrorKind::Other, e.to_string()).at(&path.display().to_string())
}

async fn download(fs: &dyn RemoteFs, remote: &str, local: &Path) -> Result<(), FsError> {
    let mut reader = fs.open_read(remote).await?;
    let mut file = tokio::fs::File::create(local)
        .await
        .map_err(|e| local_error(&e, local))?;
    tokio::io::copy(&mut reader, &mut file)
        .await
        .map_err(|e| FsError::new(FsErrorKind::Connection, e.to_string()).at(remote))?;
    file.flush().await.map_err(|e| local_error(&e, local))
}

async fn upload(fs: &dyn RemoteFs, local: &Path, remote: &str) -> Result<(), FsError> {
    let mut file = tokio::fs::File::open(local)
        .await
        .map_err(|e| local_error(&e, local))?;
    let size = file
        .metadata()
        .await
        .map_err(|e| local_error(&e, local))?
        .len();
    let mut writer = fs.open_write(remote, size).await?;
    let failed =
        |e: std::io::Error| FsError::new(FsErrorKind::Connection, e.to_string()).at(remote);
    tokio::io::copy(&mut file, &mut writer)
        .await
        .map_err(failed)?;
    writer.shutdown().await.map_err(failed)
}

/// Downloads `remote` to `local`, opens it, and uploads every save until `cancel`.
pub async fn edit(
    fs: Arc<dyn RemoteFs>,
    remote: String,
    local: PathBuf,
    open: Opener,
    events: Events,
    cancel: CancellationToken,
    poll: Duration,
) {
    let name = remote.rsplit('/').next().unwrap_or(&remote).to_owned();
    let prepared = async {
        if let Some(dir) = local.parent() {
            tokio::fs::create_dir_all(dir)
                .await
                .map_err(|e| local_error(&e, dir))?;
        }
        download(fs.as_ref(), &remote, &local).await
    };
    let ready = tokio::select! {
        () = cancel.cancelled() => return,
        r = prepared => r,
    };
    if let Err(e) = ready {
        events(EditEvent::Failed(format!("Cannot open {name}: {e}")));
        return;
    }
    let mut last = stamp(&local).await;
    let path = local.clone();
    match tokio::task::spawn_blocking(move || open(&path)).await {
        Ok(Ok(())) => events(EditEvent::Opened),
        Ok(Err(e)) => {
            events(EditEvent::Failed(format!("Cannot open {name}: {e}")));
            return;
        }
        Err(_) => return,
    }
    // A change is uploaded once it holds still for one more look (editors may write in steps).
    let mut changed: Option<Stamp> = None;
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(poll) => {}
        }
        // Missing for a moment while an editor replaces it: look again later.
        let Some(now) = stamp(&local).await else {
            continue;
        };
        if Some(now) == last {
            changed = None;
            continue;
        }
        if changed != Some(now) {
            changed = Some(now);
            continue;
        }
        changed = None;
        last = Some(now);
        let result = tokio::select! {
            () = cancel.cancelled() => return,
            r = upload(fs.as_ref(), &local, &remote) => r,
        };
        match result {
            Ok(()) => {
                tracing::info!(bytes = now.1, "edited file saved to the server");
                events(EditEvent::Saved);
            }
            Err(e) => events(EditEvent::Failed(format!("Cannot save {name}: {e}"))),
        }
    }
}

/// A file name Windows accepts (and editors recognise): characters Windows forbids become
/// `_`, and reserved device names get a leading `_`.
pub fn windows_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 32 => '_',
            c => c,
        })
        .collect();
    while out.ends_with([' ', '.']) {
        out.pop();
    }
    let stem = out
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved || out.is_empty() {
        out.insert(0, '_');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::mem::MemFs;
    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;

    fn read(fs: &MemFs, path: &str) -> Option<String> {
        use tokio::io::AsyncReadExt;
        crate::runtime::handle().block_on(async {
            let mut s = String::new();
            fs.open_read(path)
                .await
                .ok()?
                .read_to_string(&mut s)
                .await
                .ok()?;
            Some(s)
        })
    }

    fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    struct Run {
        events: Arc<Mutex<Vec<EditEvent>>>,
        opened: Arc<Mutex<Option<PathBuf>>>,
        cancel: CancellationToken,
        local: PathBuf,
        _dir: tempfile::TempDir,
    }

    fn start(fs: Arc<MemFs>, remote: &str) -> Run {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join("edit-1").join("motd");
        let events = Arc::new(Mutex::new(Vec::new()));
        let opened = Arc::new(Mutex::new(None));
        let cancel = CancellationToken::new();
        let (e, o) = (Arc::clone(&events), Arc::clone(&opened));
        let open: Opener = Box::new(move |p: &Path| {
            *o.lock().unwrap() = Some(p.to_path_buf());
            Ok(())
        });
        crate::runtime::handle().spawn(edit(
            fs,
            remote.into(),
            local.clone(),
            open,
            Arc::new(move |ev| e.lock().unwrap().push(ev)),
            cancel.clone(),
            Duration::from_millis(40),
        ));
        Run {
            events,
            opened,
            cancel,
            local,
            _dir: dir,
        }
    }

    #[test]
    fn every_save_goes_to_the_server() {
        let fs = Arc::new(MemFs::new());
        fs.add_dir("/etc");
        fs.add_file("/etc/motd", b"welcome\n");
        let run = start(Arc::clone(&fs), "/etc/motd");
        wait_until("opened", || {
            run.events.lock().unwrap().contains(&EditEvent::Opened)
        });
        assert_eq!(
            run.opened.lock().unwrap().as_deref(),
            Some(run.local.as_path())
        );
        assert_eq!(std::fs::read_to_string(&run.local).unwrap(), "welcome\n");

        for (i, text) in ["welcome, friend\n", "bye\n"].into_iter().enumerate() {
            std::fs::write(&run.local, text).unwrap();
            wait_until("a save", || {
                run.events
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|e| **e == EditEvent::Saved)
                    .count()
                    == i + 1
            });
            assert_eq!(read(&fs, "/etc/motd").as_deref(), Some(text));
        }
        // Nothing changes, nothing is sent.
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(run.events.lock().unwrap().len(), 3);
        run.cancel.cancel();
    }

    #[test]
    fn a_failed_save_says_why_and_the_next_one_still_goes() {
        let fs = Arc::new(MemFs::new());
        fs.add_dir("/srv");
        fs.add_file("/srv/app.conf", b"a=1\n");
        let run = start(Arc::clone(&fs), "/srv/app.conf");
        wait_until("opened", || {
            run.events.lock().unwrap().contains(&EditEvent::Opened)
        });
        // The folder is gone on the server: the save fails, readably.
        let rt = crate::runtime::handle();
        rt.block_on(fs.remove_file("/srv/app.conf")).unwrap();
        rt.block_on(fs.remove_dir("/srv")).unwrap();
        std::fs::write(&run.local, "a=2\n").unwrap();
        wait_until("a failure", || {
            run.events
                .lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, EditEvent::Failed(m) if m.starts_with("Cannot save app.conf")))
        });
        rt.block_on(fs.mkdir("/srv")).unwrap();
        std::fs::write(&run.local, "a=3\n").unwrap();
        wait_until("a save", || {
            run.events.lock().unwrap().contains(&EditEvent::Saved)
        });
        assert_eq!(read(&fs, "/srv/app.conf").as_deref(), Some("a=3\n"));
        run.cancel.cancel();
    }

    #[test]
    fn a_missing_file_is_not_opened() {
        let fs = Arc::new(MemFs::new());
        let run = start(fs, "/nope.txt");
        wait_until("a failure", || !run.events.lock().unwrap().is_empty());
        assert!(
            matches!(&run.events.lock().unwrap()[0], EditEvent::Failed(m) if m.starts_with("Cannot open nope.txt"))
        );
        assert!(run.opened.lock().unwrap().is_none());
    }

    #[test]
    fn names_become_windows_names() {
        assert_eq!(windows_name("motd"), "motd");
        assert_eq!(windows_name("a:b*c?.txt"), "a_b_c_.txt");
        assert_eq!(windows_name("con"), "_con");
        assert_eq!(windows_name("COM1.log"), "_COM1.log");
        assert_eq!(windows_name("trailing. "), "trailing");
        assert_eq!(windows_name("..."), "_");
    }
}
