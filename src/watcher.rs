//! Watches a file and runs a callback when it changes
//!
//! Events are coalesced so an editor that writes the file several times only
//! triggers one reload

use std::path::PathBuf;
use std::time::Duration;

use notify::{RecursiveMode, Watcher};

/// Starts watching `path` on a background thread
pub fn spawn(path: PathBuf, on_change: impl Fn() + Send + 'static) {
    std::thread::spawn(move || run(path, on_change));
}

fn run(path: PathBuf, on_change: impl Fn()) {
    let Some(directory) = path.parent().map(std::path::Path::to_path_buf) else {
        tracing::error!(path = %path.display(), "watched file has no parent directory");
        return;
    };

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
    if let Err(err) = watcher.watch(&directory, RecursiveMode::NonRecursive) {
        tracing::error!(%err, path = %directory.display(), "failed to watch the config directory");
        return;
    }

    // The watcher must stay alive for the duration of this thread
    let _watcher = watcher;
    while let Ok(event) = incoming.recv_blocking() {
        match event {
            Ok(event) if event.paths.iter().any(|changed| changed == &path) => {}
            Ok(_) => continue,
            Err(err) => {
                tracing::warn!(%err, "file watcher error");
                continue;
            }
        }

        // Coalesce the burst of events a single save produces
        std::thread::sleep(Duration::from_millis(250));
        while incoming.try_recv().is_ok() {}
        on_change();
    }
}
