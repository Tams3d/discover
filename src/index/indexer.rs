//! Background indexer: scans roots, publishes segments and rebuilds on demand

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::cache::{self, JournalState};
use crate::config::{self, Config};
use crate::rules::Rules;

#[cfg(windows)]
use super::mft_win;
use super::{Index, RescanRequest, Snapshot, lock, roots, walk};

/// Starts the background indexer and returns immediately
pub fn spawn_indexer(index: Arc<Index>, config: config::Shared) {
    std::thread::spawn(move || run_indexer(index, config));
}

fn rules_for(config: &Config) -> Rules {
    match Rules::new(config.index.clone()) {
        Ok(rules) => rules,
        Err(err) => {
            tracing::error!(%err, "invalid exclusion rules; indexing without exclusions");
            Rules::empty()
        }
    }
}

fn run_indexer(index: Arc<Index>, config: config::Shared) {
    let rules = rules_for(&config.load_full());
    let rules_hash = config.load().settings_hash();
    let journal = match cache::load(rules_hash) {
        Ok(Some((snapshot, journal))) => {
            if let Some(max) = snapshot.max_key() {
                index.ids().ensure_after(max);
            }
            index.replace(snapshot);
            journal
        }
        Ok(None) => JournalState::default(),
        Err(err) => {
            tracing::warn!(%err, "discarding the index cache");
            JournalState::default()
        }
    };
    // With a cache the fresh scan builds aside and swaps in when complete;
    // without one it streams into the live index so results appear early
    if index.load_full().is_empty() {
        scan(&index, &rules);
    } else {
        rebuild(&index, &rules);
    }

    if let Err(err) = cache::save(&index.load_full(), rules_hash, journal) {
        tracing::warn!(%err, "failed to save the index cache");
    }
    index.set_indexing(false);
    spawn_cache_writer(Arc::clone(&index), Arc::clone(&config), journal);

    spawn_watchers(&index);

    // Later rebuilds are requested by the tray, the config or a watcher
    let mut last_scan: Option<std::time::Instant> = None;
    while let Ok(mut request) = index.rescan().recv_blocking() {
        // Coalesce pending requests, keeping an explicit one
        while let Ok(next) = index.rescan().try_recv() {
            if next == RescanRequest::Manual {
                request = next;
            }
        }
        // Watcher churn should not keep the indexer busy forever
        if request == RescanRequest::Background
            && last_scan.is_some_and(|at| at.elapsed() < BACKGROUND_COOLDOWN)
        {
            continue;
        }

        index.set_indexing(true);
        let rules = rules_for(&config.load_full());
        rebuild(&index, &rules);
        index.set_indexing(false);
        last_scan = Some(std::time::Instant::now());
        if let Err(err) = cache::save(&index.load_full(), config.load().settings_hash(), journal) {
            tracing::warn!(%err, "failed to save the index cache");
        }
    }
}

/// Minimum gap between watcher-triggered rebuilds
const BACKGROUND_COOLDOWN: Duration = Duration::from_secs(300);

/// Feeds file system changes into the rescan channel
fn spawn_watchers(index: &Arc<Index>) {
    let directory_index = Arc::clone(index);
    crate::watcher::spawn_dirs(
        roots::priority_paths().to_vec(),
        Duration::from_secs(30),
        move || directory_index.request_background_rescan(),
    );

    #[cfg(windows)]
    for root in roots::discover_roots() {
        if let roots::RootKind::NtfsVolume(letter) = root.kind {
            let journal_index = Arc::clone(index);
            mft_win::spawn_journal_watcher(letter, move || {
                journal_index.request_background_rescan();
            });
        }
    }

    // Safety net: periodic rescans catch anything the watchers missed
    let periodic = Arc::clone(index);
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(1800));
            periodic.request_rescan();
        }
    });
}

/// Scans every root into `index`
fn scan(index: &Arc<Index>, rules: &Rules) {
    let prefixes = roots::priority_prefixes();
    let mut scan_roots = roots::discover_roots();
    if scan_roots.is_empty() {
        tracing::warn!("no volumes or directories to index");
        return;
    }
    scan_roots.sort_by_key(|root| u8::from(!root.priority));

    let queue = Arc::new(Mutex::new(VecDeque::from(scan_roots)));
    let worker_count = std::thread::available_parallelism()
        .map_or(4, |count| count.get())
        .clamp(2, 8);

    let handles = (0..worker_count)
        .map(|_| {
            let queue = Arc::clone(&queue);
            let rules = rules.clone();
            let prefixes = prefixes.clone();
            let index = Arc::clone(index);
            std::thread::spawn(move || {
                while let Some(root) = next_root(&queue) {
                    scan_root(root, &rules, &prefixes, &index);
                }
            })
        })
        .collect::<Vec<_>>();

    for handle in handles {
        if handle.join().is_err() {
            tracing::error!("an index worker panicked");
        }
    }
}

/// Scans into a side index and swaps it in when complete
fn rebuild(index: &Arc<Index>, rules: &Rules) {
    let target = Arc::new(Index::new());
    scan(&target, rules);

    let fresh = Snapshot::clone(&target.load_full());
    if fresh.is_empty() {
        return;
    }
    if let Some(max) = fresh.max_key() {
        index.ids().ensure_after(max);
    }
    index.replace(fresh);
}

/// Persists the index every ten minutes when it changed
fn spawn_cache_writer(index: Arc<Index>, config: config::Shared, journal: JournalState) {
    std::thread::spawn(move || {
        let mut saved = index.generation();
        loop {
            std::thread::sleep(Duration::from_secs(600));
            let generation = index.generation();
            if generation == saved {
                continue;
            }
            let snapshot = index.load_full();
            match cache::save(&snapshot, config.load().settings_hash(), journal) {
                Ok(()) => saved = generation,
                Err(err) => tracing::warn!(%err, "failed to save the index cache"),
            }
        }
    });
}

fn scan_root(root: roots::ScanRoot, rules: &Rules, prefixes: &[String], index: &Arc<Index>) {
    match root.kind {
        #[cfg(windows)]
        roots::RootKind::NtfsVolume(letter) => {
            match mft_win::scan_volume(letter, rules, prefixes, index) {
                Ok(()) => return,
                Err(err) => {
                    tracing::warn!(
                        volume = %letter,
                        %err,
                        "MFT enumeration unavailable; falling back to a directory walk"
                    );
                }
            }
            walk::scan_root(&root.path, root.priority, rules, prefixes, index);
        }
        roots::RootKind::Directory => {
            walk::scan_root(&root.path, root.priority, rules, prefixes, index);
        }
    }
}

fn next_root(queue: &Mutex<VecDeque<roots::ScanRoot>>) -> Option<roots::ScanRoot> {
    lock(queue).pop_front()
}
