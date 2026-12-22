//! Watches files or directories and runs a callback when they change
//!
//! Events are coalesced, so a burst of writes from one save only triggers a
//! single reload

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use notify::{RecursiveMode, Watcher};

/// Bounded queue of raw watcher events; a full queue means an event is
/// already pending so dropping the newest one loses nothing
const EVENT_QUEUE: usize = 1_024;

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

fn run(
    paths: Vec<PathBuf>,
    recursive: bool,
    debounce: Duration,
    on_change: impl Fn() + Send + 'static,
) {
    let (events, incoming) = async_channel::bounded(EVENT_QUEUE);
    let mut watcher = match notify::recommended_watcher(move |event| {
        match events.try_send(event) {
            Ok(()) => {}
            // An event is already queued, so the debounce will still fire
            Err(async_channel::TrySendError::Full(_)) => {}
            Err(async_channel::TrySendError::Closed(_)) => {
                tracing::debug!("watcher channel closed");
            }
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

    // The debounce runs off the event-draining thread: this thread keeps
    // draining the queue while the timer waits for a quiet period
    let pulse = Arc::new(Pulse::default());
    {
        let pulse = Arc::clone(&pulse);
        std::thread::spawn(move || debounce_loop(pulse, debounce, on_change));
    }

    // The watcher must stay alive for the duration of this thread
    let _watcher = watcher;
    while let Ok(event) = incoming.recv_blocking() {
        let relevant = match event {
            Ok(event) => {
                // A file watch only cares about that file, including an
                // atomic replacement written under a sibling temporary name
                recursive
                    || event
                        .paths
                        .iter()
                        .any(|changed| paths.iter().any(|path| matches_watched(changed, path)))
            }
            Err(err) => {
                tracing::warn!(%err, "file watcher error");
                continue;
            }
        };
        if relevant {
            pulse.notify();
        }
    }
    pulse.close();
}

#[derive(Default)]
struct PulseState {
    generation: u64,
    closed: bool,
}

#[derive(Default)]
struct Pulse {
    state: Mutex<PulseState>,
    condvar: Condvar,
}

impl std::fmt::Debug for Pulse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pulse").finish_non_exhaustive()
    }
}

impl Pulse {
    fn lock(&self) -> std::sync::MutexGuard<'_, PulseState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn notify(&self) {
        let mut state = self.lock();
        state.generation = state.generation.wrapping_add(1);
        self.condvar.notify_all();
    }

    fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        self.condvar.notify_all();
    }
}

fn matches_watched(changed: &Path, watched: &Path) -> bool {
    if changed == watched {
        return true;
    }
    let (Some(changed_parent), Some(watched_parent)) = (changed.parent(), watched.parent()) else {
        return false;
    };
    if !same_wide(changed_parent.as_os_str(), watched_parent.as_os_str()) {
        return false;
    }
    let (Some(changed_name), Some(watched_name)) = (changed.file_name(), watched.file_name())
    else {
        return false;
    };
    same_wide(changed_name, watched_name) || {
        let watched_name = watched_name.to_string_lossy();
        changed_name
            .to_string_lossy()
            .starts_with(watched_name.as_ref())
    }
}

fn same_wide(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> bool {
    if left == right {
        return true;
    }
    left.to_string_lossy()
        .eq_ignore_ascii_case(&right.to_string_lossy())
}

fn debounce_loop(pulse: Arc<Pulse>, debounce: Duration, on_change: impl Fn()) {
    let mut seen = 0u64;
    let mut state = pulse.lock();
    loop {
        while state.generation == seen && !state.closed {
            state = pulse
                .condvar
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        if state.closed {
            return;
        }
        loop {
            let target = state.generation;
            let (next, timeout) = pulse
                .condvar
                .wait_timeout(state, debounce)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
            if state.closed {
                return;
            }
            if timeout.timed_out() && state.generation == target {
                seen = target;
                drop(state);
                on_change();
                state = pulse.lock();
                break;
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/watcher.rs"]
mod tests;
