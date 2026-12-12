//! The shared tokio runtime that runs all network work (SSH, SFTP, Telnet), and the helpers the
//! UI thread uses to talk to it without ever blocking:
//!
//! - [`TaskScope`]: the tasks of one session. Dropping the scope (closing the tab) cancels them.
//! - [`request`]: run a future and pick up its result later with [`Pending::check`], once per
//!   frame; the UI is woken when the result arrives.

use std::future::Future;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use eframe::egui;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// Network work is light (waiting on sockets, a little crypto); two workers are plenty and
/// keep the idle footprint small.
const WORKER_THREADS: usize = 2;

/// The shared runtime, started on first use (`main` starts it early).
pub fn handle() -> &'static tokio::runtime::Handle {
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(WORKER_THREADS)
                .thread_name("climinal-net")
                .enable_all()
                .build()
                .expect("cannot start the async runtime")
        })
        .handle()
}

/// The tasks belonging to one owner (a session). Dropping the scope cancels every task still
/// running in it: each one stops at its next `.await`.
pub struct TaskScope {
    name: String,
    token: CancellationToken,
    running: Arc<AtomicUsize>,
}

impl TaskScope {
    /// `name` appears in the logs, e.g. `ssh user@host`.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            token: CancellationToken::new(),
            running: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Runs `fut` on the shared runtime until it finishes or the scope is cancelled.
    pub fn spawn<F>(&self, task: &'static str, fut: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let token = self.token.clone();
        let running = Arc::clone(&self.running);
        let scope = self.name.clone();
        running.fetch_add(1, Ordering::SeqCst);
        handle().spawn(async move {
            tokio::select! {
                biased;
                () = token.cancelled() => tracing::debug!(%scope, task, "task cancelled"),
                () = fut => tracing::debug!(%scope, task, "task finished"),
            }
            running.fetch_sub(1, Ordering::SeqCst);
        });
    }

    /// A token cancelled together with the scope, for code that wants to clean up itself
    /// (send a disconnect message) instead of being stopped mid-await.
    pub fn token(&self) -> CancellationToken {
        self.token.child_token()
    }

    /// Tasks started in this scope that haven't finished or stopped yet.
    pub fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    /// Cancels every task in the scope (also done on drop).
    pub fn cancel(&self) {
        if !self.token.is_cancelled() {
            let tasks = self.running();
            if tasks > 0 {
                tracing::info!(scope = %self.name, tasks, "cancelling tasks");
            }
            self.token.cancel();
        }
    }
}

impl Drop for TaskScope {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// A result the UI is waiting for.
pub struct Pending<T> {
    rx: oneshot::Receiver<T>,
}

/// What [`Pending::check`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply<T> {
    Waiting,
    Ready(T),
    /// The task was cancelled (or panicked) before answering.
    Gone,
}

impl<T> Pending<T> {
    /// Never blocks: call it once per frame.
    pub fn check(&mut self) -> Reply<T> {
        match self.rx.try_recv() {
            Ok(v) => Reply::Ready(v),
            Err(oneshot::error::TryRecvError::Empty) => Reply::Waiting,
            Err(oneshot::error::TryRecvError::Closed) => Reply::Gone,
        }
    }
}

/// Runs `fut` in `scope` and returns a handle to its result. `repaint` (the UI context) is
/// woken when the result is ready, so the next frame picks it up.
pub fn request<T, F>(
    scope: &TaskScope,
    task: &'static str,
    repaint: Option<egui::Context>,
    fut: F,
) -> Pending<T>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    scope.spawn(task, async move {
        let value = fut.await;
        // The UI may have stopped waiting (dialog closed): nothing to do then.
        let _ = tx.send(value);
        if let Some(ctx) = repaint {
            ctx.request_repaint();
        }
    });
    Pending { rx }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !f() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn dropping_a_scope_cancels_its_tasks() {
        let scope = TaskScope::new("test tab");
        // A task that would run forever, and notices being stopped (its future is dropped).
        struct Flag(Arc<AtomicUsize>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let stopped = Arc::new(AtomicUsize::new(0));
        for _ in 0..3 {
            let flag = Flag(Arc::clone(&stopped));
            scope.spawn("forever", async move {
                let _flag = flag;
                std::future::pending::<()>().await;
            });
        }
        let token = scope.token();
        wait_until("tasks to start", || scope.running() == 3);
        let running = Arc::clone(&scope.running);
        drop(scope);
        wait_until("tasks to stop", || stopped.load(Ordering::SeqCst) == 3);
        wait_until("count to drop", || running.load(Ordering::SeqCst) == 0);
        assert!(token.is_cancelled());
    }

    #[test]
    fn requests_answer_without_blocking() {
        let scope = TaskScope::new("test");
        let mut answer = request(&scope, "add", None, async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            40 + 2
        });
        assert_eq!(answer.check(), Reply::Waiting);
        let end = Instant::now() + Duration::from_secs(5);
        let value = loop {
            match answer.check() {
                Reply::Ready(v) => break v,
                Reply::Waiting if Instant::now() < end => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(value, 42);

        // Cancelled before answering: the UI learns it's gone instead of waiting forever.
        let mut never = request(&scope, "never", None, std::future::pending::<u8>());
        scope.cancel();
        wait_until("cancellation", || never.check() == Reply::Gone);
    }
}
