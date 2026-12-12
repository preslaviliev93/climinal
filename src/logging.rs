//! Logging to a daily rolling file (plus stderr in debug builds) and a panic hook.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{EnvFilter, fmt, layer::SubscriberExt, util::SubscriberInitExt};

/// Keep this many daily log files.
const MAX_LOG_FILES: usize = 7;

/// Must be kept alive for the whole program, or buffered log lines are lost.
pub struct LogGuard {
    _file: WorkerGuard,
}

pub fn init(logs_dir: &Path) -> Result<LogGuard> {
    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("climinal")
        .filename_suffix("log")
        .max_log_files(MAX_LOG_FILES)
        .build(logs_dir)
        .context("cannot open log file")?;
    let (file_writer, guard) = tracing_appender::non_blocking(appender);

    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("climinal=info,warn"));
    let file_layer = fmt::layer().with_ansi(false).with_writer(file_writer);
    let stderr_layer = cfg!(debug_assertions).then(|| fmt::layer().with_writer(std::io::stderr));

    tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .try_init()
        .context("logging already initialised")?;

    install_panic_hook(logs_dir.join("crash.log"));
    Ok(LogGuard { _file: guard })
}

/// Release builds use `panic = "abort"`, so the non-blocking log writer never flushes on panic.
/// The hook therefore also appends the panic synchronously to `crash.log`.
fn install_panic_hook(crash_file: PathBuf) {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(panic = %info, "climinal panicked");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&crash_file)
        {
            let _ = writeln!(
                f,
                "=== {} v{} ===\n{info}\n{backtrace}\n",
                unix_time(),
                env!("CARGO_PKG_VERSION")
            );
        }
        default_hook(info);
    }));
}

fn unix_time() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}
