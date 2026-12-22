//! Tracing setup and the panic hook
//!
//! Logs are plain text in daily files under `%LOCALAPPDATA%\discover\logs`
//! The level comes from `RUST_LOG` (default `info`), old files are rotated
//! out, and panics are also written synchronously so they survive an abort

use std::path::PathBuf;

use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

/// Daily log files kept on disk
const MAX_LOG_FILES: usize = 7;

/// Keeps the non-blocking log writer alive for the lifetime of the process
pub struct LogGuard {
    _file: tracing_appender::non_blocking::WorkerGuard,
}

impl std::fmt::Debug for LogGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogGuard").finish_non_exhaustive()
    }
}

/// Installs the tracing subscriber and the panic hook
pub fn init() -> LogGuard {
    let directory = log_directory();
    if let Err(err) = std::fs::create_dir_all(&directory) {
        eprintln!(
            "{}: cannot create log directory {}: {err}",
            crate::identity::APP_SLUG,
            directory.display()
        );
    }

    let appender = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix(crate::identity::LOG_PREFIX)
        .max_log_files(MAX_LOG_FILES)
        .build(&directory)
        .unwrap_or_else(|err| {
            eprintln!(
                "{}: log rotation unavailable ({err}); using one file",
                crate::identity::APP_SLUG
            );
            tracing_appender::rolling::never(&directory, crate::identity::LOG_PREFIX)
        });
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(writer)
                .with_ansi(false)
                .with_file(true)
                .with_line_number(true)
                .with_thread_names(true),
        )
        .init();

    install_panic_hook();
    LogGuard { _file: guard }
}

/// Directory that holds the rotating log files
pub fn log_directory() -> PathBuf {
    crate::identity::local_data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join(crate::identity::LOG_DIR)
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(panic = %info, %backtrace, "application panicked");

        // The async writer can lose its buffer when the process aborts, so
        // keep a synchronous text copy of the panic and its backtrace
        let path = log_directory().join(crate::identity::PANIC_LOG);
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                if let Err(err) = writeln!(file, "{info}\n{backtrace}") {
                    eprintln!(
                        "{}: cannot write {}: {err}",
                        crate::identity::APP_SLUG,
                        path.display()
                    );
                }
            }
            Err(err) => eprintln!(
                "{}: cannot open {}: {err}",
                crate::identity::APP_SLUG,
                path.display()
            ),
        }
    }));
}
