//! Watches files or directories and runs a callback when they change
//!
//! Events are coalesced, so a burst of writes from one save only triggers a
//! single reload

use std::path::PathBuf;
use std::time::Duration;

use notify::{RecursiveMode, Watcher};

/// Watches one file (through its parent directory)
pub fn spawn_file(path: PathBuf, on_change: impl Fn() + Send + 'static) {
    spawn(vec![path], false, Duration::from_millis(250), on_change);
}

/// Watches directories recursively, coalescing events for `debounce`
pub fn spawn_dirs(paths: Vec<PathBuf>, debounce: Duration, on_change: impl Fn() + Send + 'static) {
    spawn(paths, true, debounce, on_change);
}

fn spawn(
    paths: Vec<PathBuf>,
    recursive: bool,
    debounce: Duration,
    on_change: impl Fn() + Send + 'static,
) {
    std::thread::spawn(move || run(paths, recursive, debounce, on_change));
}

fn run(paths: Vec<PathBuf>, recursive: bool, debounce: Duration, on_change: impl Fn()) {
    let (events, incoming) = async_channel::unbounded();
    let mut watcher = match notify::recommended_watcher(move |event| {
        if events.try_send(event).is_err() {
            tracing::debug!("watcher channel closed");
        }
    }) {
        Ok(watcher) => watcher,
        Err(err) => {
            tracing::error!(%err, "failed to create the file watcher");
            return;
        }
    };

    let mode = if recursive {
        RecursiveMode::Recursive
    } else {
        RecursiveMode::NonRecursive
    };
    let mut watched = 0usize;
    for path in &paths {
        let target = if recursive {
            path.clone()
        } else {
            match path.parent() {
                Some(parent) => parent.to_path_buf(),
                None => {
                    tracing::error!(path = %path.display(), "watched file has no parent directory");
                    continue;
                }
            }
        };
        if !target.exists() {
            continue;
        }
        match watcher.watch(&target, mode) {
            Ok(()) => watched += 1,
            Err(err) => tracing::error!(%err, path = %target.display(), "failed to watch a path"),
        }
    }
    if watched == 0 {
        tracing::debug!("nothing to watch");
        return;
    }

    // The watcher must stay alive for the duration of this thread
    let _watcher = watcher;
    while let Ok(event) = incoming.recv_blocking() {
        match event {
            Ok(event) => {
                // A file watch only cares about that exact file
                if !recursive
                    && !event
                        .paths
                        .iter()
                        .any(|changed| paths.iter().any(|path| changed == path))
                {
                    continue;
                }
            }
            Err(err) => {
                tracing::warn!(%err, "file watcher error");
                continue;
            }
        }

        // Coalesce the burst of events a single save produces
        std::thread::sleep(debounce);
        while incoming.try_recv().is_ok() {}
        on_change();
    }
}
