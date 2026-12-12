//! File transfers (T8.4): downloads and uploads of files and whole folders, run on the network
//! runtime, at most [`PARALLEL`] at a time. Each [`Job`] has live progress (bytes and files)
//! the UI reads every frame, can be cancelled (the file being written is removed), and asks
//! the UI what to do when a file already exists (overwrite, skip, keep both; for all).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Semaphore, oneshot};
use tokio_util::sync::CancellationToken;

use super::{EntryKind, FsError, FsErrorKind, RemoteFs, join};

/// Transfers running at the same time by default (the `parallel_transfers` setting); the
/// others wait their turn.
pub const PARALLEL: usize = 2;
/// The most `parallel_transfers` may ask for.
pub const MAX_PARALLEL: usize = 8;
/// Bytes read and written at a time.
const CHUNK: usize = 256 * 1024;

/// What to copy where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spec {
    /// A remote file or folder into a local folder.
    Download { remote: String, to_dir: PathBuf },
    /// A local file or folder into a remote folder.
    Upload { local: PathBuf, to_dir: String },
}

impl Spec {
    /// The file or folder's name.
    pub fn name(&self) -> String {
        match self {
            Spec::Download { remote, .. } => remote
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(remote)
                .to_owned(),
            Spec::Upload { local, .. } => local.file_name().map_or_else(
                || local.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
        }
    }
}

/// How far a job is. Written by the transfer, read by the UI.
#[derive(Debug, Default)]
pub struct Progress {
    pub bytes: AtomicU64,
    pub total: AtomicU64,
    pub files: AtomicU32,
    pub file_count: AtomicU32,
    /// Files left alone (the user said skip, or links and special files in folders).
    pub skipped: AtomicU32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Queued,
    /// Working out what to copy (walking folders).
    Preparing,
    Running,
    /// Waiting for the user: a file already exists.
    Asking,
    Done,
    Cancelled,
    Failed(String),
}

impl JobState {
    pub fn finished(&self) -> bool {
        matches!(
            self,
            JobState::Done | JobState::Cancelled | JobState::Failed(_)
        )
    }
}

/// What to do with a file that is already there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Overwrite,
    Skip,
    /// Keep both: the new one gets a free name (`name (1).ext`).
    Rename,
}

/// The user's answer: a choice (or `None`: cancel the transfer), and whether it goes for every
/// other file of this transfer too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Answer {
    pub choice: Option<Choice>,
    pub all: bool,
}

/// A question for the UI: `path` exists.
pub struct Conflict {
    pub job: u64,
    pub path: String,
    pub reply: oneshot::Sender<Answer>,
}

/// One transfer.
pub struct Job {
    pub id: u64,
    pub spec: Spec,
    pub progress: Progress,
    state: Mutex<JobState>,
    cancel: CancellationToken,
    /// When it started copying (for speed and time left).
    started: Mutex<Option<Instant>>,
    finished: Mutex<Option<Instant>>,
    /// Time spent waiting for the user's answers (not copying).
    waited: Mutex<Duration>,
}

impl Job {
    pub fn state(&self) -> JobState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set_state(&self, state: JobState) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = state;
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Time spent copying so far (until the end, once finished), not counting the time the
    /// user took to answer questions.
    pub fn elapsed(&self) -> Option<Duration> {
        let started = (*self.started.lock().unwrap_or_else(|e| e.into_inner()))?;
        let end = self
            .finished
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unwrap_or_else(Instant::now);
        let waited = *self.waited.lock().unwrap_or_else(|e| e.into_inner());
        Some(
            end.saturating_duration_since(started)
                .saturating_sub(waited),
        )
    }
}

/// The transfers of the app: started jobs, and the questions they ask.
pub struct Queue {
    jobs: Vec<Arc<Job>>,
    slots: Arc<Semaphore>,
    /// How many slots there are (or will be, once running transfers hand back the extra ones).
    parallel: usize,
    next_id: AtomicUsize,
    ask_tx: mpsc::Sender<Conflict>,
    ask_rx: mpsc::Receiver<Conflict>,
}

impl Default for Queue {
    fn default() -> Self {
        let (ask_tx, ask_rx) = mpsc::channel();
        Self {
            jobs: Vec::new(),
            slots: Arc::new(Semaphore::new(PARALLEL)),
            parallel: PARALLEL,
            next_id: AtomicUsize::new(1),
            ask_tx,
            ask_rx,
        }
    }
}

impl Queue {
    pub fn jobs(&self) -> &[Arc<Job>] {
        &self.jobs
    }

    /// Lets `n` transfers (1 to [`MAX_PARALLEL`]) run at the same time from now on. Fewer:
    /// running ones finish first, the waiting ones start only once below the new limit.
    pub fn set_parallel(&mut self, n: usize) {
        let n = n.clamp(1, MAX_PARALLEL);
        if n > self.parallel {
            self.slots.add_permits(n - self.parallel);
        } else if n < self.parallel {
            // Take the extra slots out as they come free; the semaphore is fair, so this goes
            // ahead of transfers that start waiting later.
            let extra = (self.parallel - n) as u32;
            let slots = Arc::clone(&self.slots);
            crate::runtime::handle().spawn(async move {
                if let Ok(p) = slots.acquire_many_owned(extra).await {
                    p.forget();
                }
            });
        }
        self.parallel = n;
    }

    /// Starts copying in `scope` (the session's tasks: closing it stops the transfer);
    /// `repaint` wakes the UI as it goes.
    pub fn start(
        &mut self,
        spec: Spec,
        fs: Arc<dyn RemoteFs>,
        scope: &crate::runtime::TaskScope,
        repaint: Option<eframe::egui::Context>,
    ) -> Arc<Job> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) as u64;
        let job = Arc::new(Job {
            id,
            spec,
            progress: Progress::default(),
            state: Mutex::new(JobState::Queued),
            cancel: scope.token(),
            started: Mutex::new(None),
            finished: Mutex::new(None),
            waited: Mutex::new(Duration::ZERO),
        });
        self.jobs.push(Arc::clone(&job));
        let slots = Arc::clone(&self.slots);
        let ask = self.ask_tx.clone();
        let task = Arc::clone(&job);
        crate::runtime::handle().spawn(async move {
            let permit = tokio::select! {
                p = slots.acquire_owned() => p.ok(),
                () = task.cancel.cancelled() => None,
            };
            let state = match permit {
                None => JobState::Cancelled,
                Some(_permit) => {
                    // Repaint a few times a second while copying.
                    let ticker = repaint.clone().map(|ctx| {
                        let token = task.cancel.child_token();
                        let stop = token.clone();
                        crate::runtime::handle().spawn(async move {
                            loop {
                                tokio::select! {
                                    () = stop.cancelled() => break,
                                    () = tokio::time::sleep(Duration::from_millis(250)) => ctx.request_repaint(),
                                }
                            }
                        });
                        token
                    });
                    let asker = |path: String| {
                        let (reply, rx) = oneshot::channel();
                        let _ = ask.send(Conflict {
                            job: task.id,
                            path,
                            reply,
                        });
                        if let Some(ctx) = &repaint {
                            ctx.request_repaint();
                        }
                        rx
                    };
                    let result = execute(&task, fs.as_ref(), &asker).await;
                    if let Some(t) = ticker {
                        t.cancel();
                    }
                    match result {
                        Ok(()) => JobState::Done,
                        Err(Failure::Cancelled) => JobState::Cancelled,
                        Err(Failure::Error(e)) => JobState::Failed(e.message),
                    }
                }
            };
            tracing::info!(job = task.id, ?state, bytes = task.progress.bytes.load(Ordering::Relaxed), "transfer finished");
            *task.finished.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
            task.set_state(state);
            if let Some(ctx) = &repaint {
                ctx.request_repaint();
            }
        });
        job
    }

    /// The next question a transfer asks, if any. Once a frame.
    pub fn next_question(&self) -> Option<Conflict> {
        self.ask_rx.try_recv().ok()
    }

    /// Forgets finished transfers.
    #[cfg(test)]
    pub fn clear_finished(&mut self) {
        self.forget(|j| j.state().finished());
    }

    /// Forgets the transfers `gone` picks (a running one keeps running unless cancelled).
    pub fn forget(&mut self, mut gone: impl FnMut(&Job) -> bool) {
        self.jobs.retain(|j| !gone(j));
    }

    /// Runs a failed or cancelled transfer again, as a new job in the old one's place.
    pub fn retry(
        &mut self,
        id: u64,
        fs: Arc<dyn RemoteFs>,
        scope: &crate::runtime::TaskScope,
        repaint: Option<eframe::egui::Context>,
    ) -> Option<Arc<Job>> {
        let i = self.jobs.iter().position(|j| {
            j.id == id && matches!(j.state(), JobState::Failed(_) | JobState::Cancelled)
        })?;
        let spec = self.jobs.remove(i).spec.clone();
        let job = self.start(spec, fs, scope, repaint);
        // `start` put it last: move it back where the old one was.
        let new = self.jobs.pop()?;
        self.jobs.insert(i, new);
        Some(job)
    }
}

#[derive(Debug)]
enum Failure {
    Cancelled,
    Error(FsError),
}

impl From<FsError> for Failure {
    fn from(e: FsError) -> Self {
        Failure::Error(e)
    }
}

fn io_error(e: &std::io::Error, path: &str) -> FsError {
    let kind = match e.kind() {
        std::io::ErrorKind::NotFound => FsErrorKind::NotFound,
        std::io::ErrorKind::PermissionDenied => FsErrorKind::PermissionDenied,
        _ => FsErrorKind::Other,
    };
    FsError::new(kind, e.to_string()).at(path)
}

/// One thing to create or copy.
#[derive(Debug)]
enum Item {
    Dir(String, PathBuf),
    File(String, PathBuf, u64),
}

/// The plan: (remote, local) pairs, folders before what is in them.
async fn plan(spec: &Spec, fs: &dyn RemoteFs, progress: &Progress) -> Result<Vec<Item>, FsError> {
    let mut items = Vec::new();
    match spec {
        Spec::Download { remote, to_dir } => {
            let top = fs.stat(remote).await?;
            let local = to_dir.join(spec.name());
            if top.kind != EntryKind::Dir {
                // A link to a file reads through to the file.
                items.push(Item::File(remote.clone(), local, top.size));
                return Ok(items);
            }
            let mut stack = vec![(remote.clone(), local)];
            while let Some((rdir, ldir)) = stack.pop() {
                items.push(Item::Dir(rdir.clone(), ldir.clone()));
                for e in fs.list(&rdir).await? {
                    let (r, l) = (join(&rdir, &e.name), ldir.join(&e.name));
                    match e.kind {
                        EntryKind::Dir => stack.push((r, l)),
                        EntryKind::File => items.push(Item::File(r, l, e.size)),
                        // Links and special files inside folders are left alone.
                        EntryKind::Symlink | EntryKind::Other => {
                            progress.skipped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        }
        Spec::Upload { local, to_dir } => {
            let shown = local.display().to_string();
            let meta = tokio::fs::metadata(local)
                .await
                .map_err(|e| io_error(&e, &shown))?;
            let remote = join(to_dir, &spec.name());
            if !meta.is_dir() {
                items.push(Item::File(remote, local.clone(), meta.len()));
                return Ok(items);
            }
            let mut stack = vec![(remote, local.clone())];
            while let Some((rdir, ldir)) = stack.pop() {
                items.push(Item::Dir(rdir.clone(), ldir.clone()));
                let shown = ldir.display().to_string();
                let mut dir = tokio::fs::read_dir(&ldir)
                    .await
                    .map_err(|e| io_error(&e, &shown))?;
                while let Some(e) = dir.next_entry().await.map_err(|e| io_error(&e, &shown))? {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let kind = e.file_type().await.map_err(|e| io_error(&e, &shown))?;
                    let (r, l) = (join(&rdir, &name), e.path());
                    if kind.is_dir() {
                        stack.push((r, l));
                    } else if kind.is_file() {
                        let size = e.metadata().await.map(|m| m.len()).unwrap_or(0);
                        items.push(Item::File(r, l, size));
                    } else {
                        progress.skipped.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }
    Ok(items)
}

/// `name (1).ext`, `name (2).ext`, … : the `n`-th other name for `name`.
pub fn numbered(name: &str, n: u32) -> String {
    match name.rfind('.').filter(|&i| i > 0) {
        Some(i) => format!("{} ({n}){}", &name[..i], &name[i..]),
        None => format!("{name} ({n})"),
    }
}

async fn local_exists(path: &Path) -> bool {
    tokio::fs::try_exists(path).await.unwrap_or(false)
}

async fn remote_exists(fs: &dyn RemoteFs, path: &str) -> bool {
    fs.stat(path).await.is_ok()
}

/// Copies everything `job.spec` names.
async fn execute(
    job: &Job,
    fs: &dyn RemoteFs,
    ask: &(dyn Fn(String) -> oneshot::Receiver<Answer> + Sync),
) -> Result<(), Failure> {
    job.set_state(JobState::Preparing);
    let progress = &job.progress;
    let items = tokio::select! {
        () = job.cancel.cancelled() => return Err(Failure::Cancelled),
        items = plan(&job.spec, fs, progress) => items?,
    };
    let (count, total) = items.iter().fold((0u32, 0u64), |(c, t), i| match i {
        Item::File(_, _, size) => (c + 1, t + size),
        Item::Dir(..) => (c, t),
    });
    progress.file_count.store(count, Ordering::Relaxed);
    progress.total.store(total, Ordering::Relaxed);
    *job.started.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    job.set_state(JobState::Running);
    let download = matches!(job.spec, Spec::Download { .. });
    let mut for_all: Option<Choice> = None;
    for item in items {
        if job.cancel.is_cancelled() {
            return Err(Failure::Cancelled);
        }
        match item {
            Item::Dir(remote, local) => {
                if download {
                    let shown = local.display().to_string();
                    tokio::fs::create_dir_all(&local)
                        .await
                        .map_err(|e| io_error(&e, &shown))?;
                } else if !remote_exists(fs, &remote).await {
                    fs.mkdir(&remote).await?;
                }
            }
            Item::File(mut remote, mut local, size) => {
                let exists = if download {
                    local_exists(&local).await
                } else {
                    remote_exists(fs, &remote).await
                };
                if exists {
                    let choice = match for_all {
                        Some(c) => c,
                        None => {
                            job.set_state(JobState::Asking);
                            let shown = if download {
                                local.display().to_string()
                            } else {
                                remote.clone()
                            };
                            let asked = Instant::now();
                            let answer = tokio::select! {
                                () = job.cancel.cancelled() => return Err(Failure::Cancelled),
                                a = ask(shown) => a.unwrap_or(Answer { choice: None, all: false }),
                            };
                            *job.waited.lock().unwrap_or_else(|e| e.into_inner()) +=
                                asked.elapsed();
                            job.set_state(JobState::Running);
                            let Some(choice) = answer.choice else {
                                return Err(Failure::Cancelled);
                            };
                            if answer.all {
                                for_all = Some(choice);
                            }
                            choice
                        }
                    };
                    match choice {
                        Choice::Overwrite => {}
                        Choice::Skip => {
                            progress.skipped.fetch_add(1, Ordering::Relaxed);
                            progress.total.fetch_sub(size, Ordering::Relaxed);
                            continue;
                        }
                        Choice::Rename => {
                            if download {
                                let name = local
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_default();
                                let mut n = 1;
                                while local_exists(&local).await {
                                    local.set_file_name(numbered(&name, n));
                                    n += 1;
                                }
                            } else {
                                let dir = super::parent(&remote);
                                let name = remote.rsplit('/').next().unwrap_or_default().to_owned();
                                let mut n = 1;
                                while remote_exists(fs, &remote).await {
                                    remote = join(&dir, &numbered(&name, n));
                                    n += 1;
                                }
                            }
                        }
                    }
                }
                copy_file(job, fs, download, &remote, &local).await?;
                progress.files.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    Ok(())
}

/// Copies one file; on failure or cancel the half-written file is removed.
async fn copy_file(
    job: &Job,
    fs: &dyn RemoteFs,
    download: bool,
    remote: &str,
    local: &Path,
) -> Result<(), Failure> {
    let shown_local = local.display().to_string();
    let result = if download {
        let reader = fs.open_read(remote).await?;
        let writer = tokio::fs::File::create(local)
            .await
            .map_err(|e| io_error(&e, &shown_local))?;
        pump(job, reader, Box::new(writer), remote, &shown_local).await
    } else {
        let reader = tokio::fs::File::open(local)
            .await
            .map_err(|e| io_error(&e, &shown_local))?;
        // The size now (it may have changed since the plan).
        let size = reader
            .metadata()
            .await
            .map_err(|e| io_error(&e, &shown_local))?
            .len();
        let writer = fs.open_write(remote, size).await?;
        pump(job, Box::new(reader), writer, &shown_local, remote).await
    };
    if result.is_err() {
        // The partial file goes; the error (or the cancel) is what the user sees.
        if download {
            let _ = tokio::fs::remove_file(local).await;
        } else {
            let _ = fs.remove_file(remote).await;
        }
        tracing::info!("transfer stopped: partial file removed");
    }
    result
}

async fn pump(
    job: &Job,
    mut reader: Box<dyn AsyncRead + Send + Unpin>,
    mut writer: Box<dyn AsyncWrite + Send + Unpin>,
    from: &str,
    to: &str,
) -> Result<(), Failure> {
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = tokio::select! {
            () = job.cancel.cancelled() => return Err(Failure::Cancelled),
            r = reader.read(&mut buf) => r.map_err(|e| io_error(&e, from))?,
        };
        if n == 0 {
            break;
        }
        tokio::select! {
            () = job.cancel.cancelled() => return Err(Failure::Cancelled),
            r = writer.write_all(&buf[..n]) => r.map_err(|e| io_error(&e, to))?,
        }
        job.progress.bytes.fetch_add(n as u64, Ordering::Relaxed);
    }
    tokio::select! {
        () = job.cancel.cancelled() => Err(Failure::Cancelled),
        r = writer.shutdown() => r.map_err(|e| Failure::Error(io_error(&e, to))),
    }
}

#[cfg(test)]
mod tests {
    use super::super::mem::MemFs;
    use super::*;
    use crate::runtime::TaskScope;

    fn wait(job: &Job) -> JobState {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !job.state().finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        job.state()
    }

    /// Progress samples while `job` runs: (time, bytes), every 100 ms until it ends.
    fn watch(job: &Job, limit: Duration) -> Vec<(Instant, u64)> {
        let deadline = Instant::now() + limit;
        let mut samples = Vec::new();
        while !job.state().finished() && Instant::now() < deadline {
            samples.push((Instant::now(), job.progress.bytes.load(Ordering::Relaxed)));
            std::thread::sleep(Duration::from_millis(100));
        }
        samples
    }

    /// The longest time progress stood still (after copying started).
    fn longest_stall(samples: &[(Instant, u64)]) -> Duration {
        let mut longest = Duration::ZERO;
        let mut since = None;
        for w in samples.windows(2) {
            assert!(w[1].1 >= w[0].1, "progress went backwards");
            if w[1].1 == w[0].1 && w[0].1 > 0 {
                let start = *since.get_or_insert(w[0].0);
                longest = longest.max(w[1].0 - start);
            } else {
                since = None;
            }
        }
        longest
    }

    fn sha256(path: &Path) -> Vec<u8> {
        use sha2::Digest;
        use std::io::Read;
        let mut f = std::fs::File::open(path).unwrap();
        let mut h = sha2::Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        h.finalize().to_vec()
    }

    /// T8.4 against a real server: 1 GiB up and back down with steady progress, then a cancelled
    /// upload that leaves nothing behind. Local files go in `CLIMINAL_TRANSFER_DIR` (2 GiB free
    /// needed), remote ones in `/tmp`; both are removed.
    /// `CLIMINAL_PANES_SSH=… CLIMINAL_PANES_KEY=… CLIMINAL_TRANSFER_DIR=…
    ///  cargo test --release a_gigabyte -- --ignored --nocapture`
    #[test]
    #[ignore = "needs an SSH server and 2 GiB of disk"]
    fn a_gigabyte_goes_up_and_down_steadily() {
        use std::io::Write;
        const SIZE: u64 = 1 << 30;
        let (_transport, scope, connection, _dir) = super::super::sftp::tests::connect_from_env();
        let rt = crate::runtime::handle();
        let fs: Arc<dyn RemoteFs> = Arc::new(
            rt.block_on(super::super::sftp::SftpFs::open(&connection))
                .unwrap(),
        );
        let base = PathBuf::from(
            std::env::var("CLIMINAL_TRANSFER_DIR").expect("set CLIMINAL_TRANSFER_DIR"),
        )
        .join(format!("climinal-transfer-{}", std::process::id()));
        std::fs::create_dir_all(base.join("back")).unwrap();
        let big = base.join("big.bin");
        {
            let mut f = std::io::BufWriter::new(std::fs::File::create(&big).unwrap());
            let block: Vec<u8> = (0..8u32 << 20)
                .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
                .collect();
            for _ in 0..SIZE / block.len() as u64 {
                f.write_all(&block).unwrap();
            }
        }
        let remote = format!("/tmp/climinal-transfer-{}", std::process::id());
        rt.block_on(fs.mkdir(&remote)).unwrap();
        let mut q = Queue::default();

        let up = q.start(
            Spec::Upload {
                local: big.clone(),
                to_dir: remote.clone(),
            },
            Arc::clone(&fs),
            &scope,
            None,
        );
        let samples = watch(&up, Duration::from_secs(600));
        let took = up.elapsed().unwrap();
        assert_eq!(up.state(), JobState::Done);
        assert_eq!(up.progress.bytes.load(Ordering::Relaxed), SIZE);
        let stall = longest_stall(&samples);
        eprintln!(
            "upload: {took:?}, {:.0} MB/s, longest stall {stall:?}",
            SIZE as f64 / took.as_secs_f64() / 1e6
        );
        assert!(stall < Duration::from_secs(2), "stalled {stall:?}");

        let down = q.start(
            Spec::Download {
                remote: format!("{remote}/big.bin"),
                to_dir: base.join("back"),
            },
            Arc::clone(&fs),
            &scope,
            None,
        );
        let samples = watch(&down, Duration::from_secs(600));
        let took = down.elapsed().unwrap();
        assert_eq!(down.state(), JobState::Done);
        let stall = longest_stall(&samples);
        eprintln!(
            "download: {took:?}, {:.0} MB/s, longest stall {stall:?}",
            SIZE as f64 / took.as_secs_f64() / 1e6
        );
        assert!(stall < Duration::from_secs(2), "stalled {stall:?}");
        assert!(
            sha256(&big) == sha256(&base.join("back").join("big.bin")),
            "the copy differs"
        );
        std::fs::remove_file(base.join("back").join("big.bin")).unwrap();

        // Cancel an upload half-way: the partial remote file goes.
        rt.block_on(fs.mkdir(&format!("{remote}/c"))).unwrap();
        let cancelled = q.start(
            Spec::Upload {
                local: big.clone(),
                to_dir: format!("{remote}/c"),
            },
            Arc::clone(&fs),
            &scope,
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(60);
        while cancelled.progress.bytes.load(Ordering::Relaxed) < SIZE / 4 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        cancelled.cancel();
        assert_eq!(wait(&cancelled), JobState::Cancelled);
        let gone = rt
            .block_on(fs.stat(&format!("{remote}/c/big.bin")))
            .unwrap_err();
        assert_eq!(gone.kind, FsErrorKind::NotFound);
        // And a cancelled download leaves no local file.
        let cancelled = q.start(
            Spec::Download {
                remote: format!("{remote}/big.bin"),
                to_dir: base.join("back"),
            },
            Arc::clone(&fs),
            &scope,
            None,
        );
        while cancelled.progress.bytes.load(Ordering::Relaxed) < SIZE / 4 {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        cancelled.cancel();
        assert_eq!(wait(&cancelled), JobState::Cancelled);
        assert!(!base.join("back").join("big.bin").exists());

        rt.block_on(super::super::remove_all(fs.as_ref(), &remote))
            .unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn other_names_keep_the_extension() {
        assert_eq!(numbered("report.pdf", 1), "report (1).pdf");
        assert_eq!(numbered("archive.tar.gz", 2), "archive.tar (2).gz");
        assert_eq!(numbered("README", 3), "README (3)");
        assert_eq!(numbered(".bashrc", 1), ".bashrc (1)");
    }

    #[test]
    fn folders_go_down_and_up_whole() {
        let fs = Arc::new(MemFs::new());
        fs.add_dir("/proj");
        fs.add_file("/proj/a.txt", b"alpha");
        fs.add_dir("/proj/src");
        fs.add_file("/proj/src/main.rs", b"fn main() {}");
        fs.add_link("/proj/link");
        let dir = tempfile::tempdir().unwrap();
        let scope = TaskScope::new("test");
        let mut q = Queue::default();
        let down = q.start(
            Spec::Download {
                remote: "/proj".into(),
                to_dir: dir.path().into(),
            },
            fs.clone(),
            &scope,
            None,
        );
        assert_eq!(wait(&down), JobState::Done);
        let local = dir.path().join("proj");
        assert_eq!(std::fs::read(local.join("a.txt")).unwrap(), b"alpha");
        assert_eq!(
            std::fs::read(local.join("src").join("main.rs")).unwrap(),
            b"fn main() {}"
        );
        let p = &down.progress;
        assert_eq!(
            (
                p.files.load(Ordering::Relaxed),
                p.file_count.load(Ordering::Relaxed),
                p.skipped.load(Ordering::Relaxed),
                p.bytes.load(Ordering::Relaxed),
                p.total.load(Ordering::Relaxed),
            ),
            (2, 2, 1, 17, 17)
        );
        // And back up, into another folder.
        fs.add_dir("/copy");
        let up = q.start(
            Spec::Upload {
                local,
                to_dir: "/copy".into(),
            },
            fs.clone(),
            &scope,
            None,
        );
        assert_eq!(wait(&up), JobState::Done);
        assert_eq!(
            fs.paths()
                .into_iter()
                .filter(|p| p.starts_with("/copy"))
                .collect::<Vec<_>>(),
            [
                "/copy",
                "/copy/proj",
                "/copy/proj/a.txt",
                "/copy/proj/src",
                "/copy/proj/src/main.rs"
            ]
        );
        q.clear_finished();
        assert!(q.jobs().is_empty());
    }

    #[test]
    fn existing_files_are_asked_about() {
        let fs = Arc::new(MemFs::new());
        for name in ["a", "b", "c"] {
            fs.add_file(&format!("/{name}.txt"), b"new");
        }
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b", "c"] {
            std::fs::write(dir.path().join(format!("{name}.txt")), b"old").unwrap();
        }
        let scope = TaskScope::new("test");
        let mut q = Queue::default();
        let run = |q: &mut Queue, name: &str, answer: Answer| {
            let job = q.start(
                Spec::Download {
                    remote: format!("/{name}.txt"),
                    to_dir: dir.path().into(),
                },
                fs.clone(),
                &scope,
                None,
            );
            let deadline = Instant::now() + Duration::from_secs(10);
            let question = loop {
                if let Some(c) = q.next_question() {
                    break c;
                }
                assert!(Instant::now() < deadline, "no question");
                std::thread::sleep(Duration::from_millis(5));
            };
            assert!(question.path.ends_with(&format!("{name}.txt")));
            assert_eq!(job.state(), JobState::Asking);
            // The time the user takes to answer isn't copying time.
            std::thread::sleep(Duration::from_millis(300));
            question.reply.send(answer).unwrap();
            let state = wait(&job);
            if state == JobState::Done {
                assert!(job.elapsed().unwrap() < Duration::from_millis(250));
            }
            state
        };
        let read = |n: &str| std::fs::read_to_string(dir.path().join(n)).unwrap();
        let answer = |choice| Answer { choice, all: false };
        assert_eq!(
            run(&mut q, "a", answer(Some(Choice::Overwrite))),
            JobState::Done
        );
        assert_eq!(read("a.txt"), "new");
        assert_eq!(run(&mut q, "b", answer(Some(Choice::Skip))), JobState::Done);
        assert_eq!(read("b.txt"), "old");
        assert_eq!(
            run(&mut q, "c", answer(Some(Choice::Rename))),
            JobState::Done
        );
        assert_eq!(
            (read("c.txt"), read("c (1).txt")),
            ("old".into(), "new".into())
        );
        assert_eq!(run(&mut q, "c", answer(None)), JobState::Cancelled);
        assert_eq!(read("c.txt"), "old");
    }

    #[test]
    fn a_failed_transfer_can_be_tried_again_in_its_place() {
        let fs = Arc::new(MemFs::new());
        let dir = tempfile::tempdir().unwrap();
        let scope = TaskScope::new("test");
        let mut q = Queue::default();
        let spec = |name: &str| Spec::Download {
            remote: format!("/{name}"),
            to_dir: dir.path().into(),
        };
        let missing = q.start(spec("later.txt"), fs.clone(), &scope, None);
        assert!(matches!(wait(&missing), JobState::Failed(_)));
        fs.add_file("/other.txt", b"x");
        let other = q.start(spec("other.txt"), fs.clone(), &scope, None);
        assert_eq!(wait(&other), JobState::Done);
        // A running or done job isn't retried; the failed one is, where it was.
        assert!(q.retry(other.id, fs.clone(), &scope, None).is_none());
        fs.add_file("/later.txt", b"now here");
        let again = q.retry(missing.id, fs.clone(), &scope, None).unwrap();
        assert_ne!(again.id, missing.id);
        assert_eq!(q.jobs()[0].id, again.id);
        assert_eq!(wait(&again), JobState::Done);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("later.txt")).unwrap(),
            "now here"
        );
    }

    #[test]
    fn the_number_of_parallel_transfers_can_change() {
        let mut q = Queue::default();
        assert_eq!(q.slots.available_permits(), PARALLEL);
        q.set_parallel(5);
        assert_eq!(q.slots.available_permits(), 5);
        q.set_parallel(100);
        assert_eq!(q.slots.available_permits(), MAX_PARALLEL);
        // One running transfer holds a slot: going down to 1 waits for it.
        let held = q.slots.clone().try_acquire_owned().unwrap();
        q.set_parallel(1);
        let deadline = Instant::now() + Duration::from_secs(5);
        while q.slots.available_permits() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(q.slots.available_permits(), 0);
        drop(held);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(q.slots.available_permits(), 1);
    }

    #[test]
    fn one_answer_can_go_for_all() {
        let fs = Arc::new(MemFs::new());
        fs.add_dir("/d");
        for i in 0..5 {
            fs.add_file(&format!("/d/f{i}"), b"new");
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("d")).unwrap();
        for i in 0..5 {
            std::fs::write(dir.path().join("d").join(format!("f{i}")), b"old").unwrap();
        }
        let scope = TaskScope::new("test");
        let mut q = Queue::default();
        let job = q.start(
            Spec::Download {
                remote: "/d".into(),
                to_dir: dir.path().into(),
            },
            fs,
            &scope,
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut asked = 0;
        while !job.state().finished() && Instant::now() < deadline {
            if let Some(c) = q.next_question() {
                asked += 1;
                c.reply
                    .send(Answer {
                        choice: Some(Choice::Skip),
                        all: true,
                    })
                    .unwrap();
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!((job.state(), asked), (JobState::Done, 1));
        assert_eq!(job.progress.skipped.load(Ordering::Relaxed), 5);
    }

    /// A remote side that serves a big file slowly, to cancel in the middle.
    struct Slow(MemFs);

    struct SlowReader(u64);

    impl AsyncRead for SlowReader {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            if self.0 == 0 {
                return std::task::Poll::Ready(Ok(()));
            }
            let n = buf.remaining().min(4096).min(self.0 as usize);
            buf.put_slice(&vec![7u8; n]);
            self.0 -= n as u64;
            // Come back later: a slow network.
            let waker = cx.waker().clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(2));
                waker.wake();
            });
            std::task::Poll::Ready(Ok(()))
        }
    }

    impl RemoteFs for Slow {
        fn home(&self) -> super::super::FsFuture<'_, String> {
            self.0.home()
        }
        fn list<'a>(&'a self, d: &'a str) -> super::super::FsFuture<'a, Vec<super::super::Entry>> {
            self.0.list(d)
        }
        fn stat<'a>(&'a self, p: &'a str) -> super::super::FsFuture<'a, super::super::Entry> {
            Box::pin(async move {
                let mut e = self.0.stat(p).await?;
                e.size = 1 << 30;
                Ok(e)
            })
        }
        fn mkdir<'a>(&'a self, p: &'a str) -> super::super::FsFuture<'a, ()> {
            self.0.mkdir(p)
        }
        fn rename<'a>(&'a self, a: &'a str, b: &'a str) -> super::super::FsFuture<'a, ()> {
            self.0.rename(a, b)
        }
        fn remove_file<'a>(&'a self, p: &'a str) -> super::super::FsFuture<'a, ()> {
            self.0.remove_file(p)
        }
        fn remove_dir<'a>(&'a self, p: &'a str) -> super::super::FsFuture<'a, ()> {
            self.0.remove_dir(p)
        }
        fn chmod<'a>(&'a self, p: &'a str, m: u32) -> super::super::FsFuture<'a, ()> {
            self.0.chmod(p, m)
        }
        fn open_read<'a>(&'a self, _: &'a str) -> super::super::FsFuture<'a, super::super::Reader> {
            Box::pin(async { Ok(Box::new(SlowReader(1 << 30)) as super::super::Reader) })
        }
        fn open_write<'a>(
            &'a self,
            p: &'a str,
            size: u64,
        ) -> super::super::FsFuture<'a, super::super::Writer> {
            self.0.open_write(p, size)
        }
    }

    #[test]
    fn cancelling_removes_the_partial_file() {
        let mem = MemFs::new();
        mem.add_file("/big.iso", b"");
        let dir = tempfile::tempdir().unwrap();
        let scope = TaskScope::new("test");
        let mut q = Queue::default();
        let job = q.start(
            Spec::Download {
                remote: "/big.iso".into(),
                to_dir: dir.path().into(),
            },
            Arc::new(Slow(mem)),
            &scope,
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while job.progress.bytes.load(Ordering::Relaxed) < 100_000 {
            assert!(Instant::now() < deadline, "no progress");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(dir.path().join("big.iso").exists());
        job.cancel();
        assert_eq!(wait(&job), JobState::Cancelled);
        assert!(
            !dir.path().join("big.iso").exists(),
            "the partial file stays"
        );
        // Closing the session cancels its transfers too.
        let job = q.start(
            Spec::Download {
                remote: "/big.iso".into(),
                to_dir: dir.path().into(),
            },
            Arc::new(Slow({
                let m = MemFs::new();
                m.add_file("/big.iso", b"");
                m
            })),
            &scope,
            None,
        );
        while job.progress.bytes.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < deadline, "no progress");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(scope);
        assert_eq!(wait(&job), JobState::Cancelled);
        assert!(!dir.path().join("big.iso").exists());
    }
}
