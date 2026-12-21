//! Background indexer: scans roots, publishes segments and rebuilds on demand

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::cache::{self, JournalState, VolumeJournal};
use crate::config::{self, Config};
use crate::rules::Rules;

use super::delta::{self, SourceMap};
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
    let cached_journals = match cache::load(rules_hash) {
        Ok(Some((snapshot, journals))) => {
            if let Some(max) = snapshot.max_key() {
                index.ids().ensure_after(max);
            }
            index.replace(snapshot);
            journals
        }
        Ok(None) => Vec::new(),
        Err(err) => {
            tracing::warn!(%err, "discarding the index cache");
            Vec::new()
        }
    };

    // Record the journal position before scanning: anything that changes
    // during the scan must make the next start rescan
    let journals_before_scan = journal_states();

    // Without a cache the scan streams into the live index so results appear
    // early; a current cache skips the scan entirely
    if index.load_full().is_empty() {
        scan(&index, &rules);
    } else if journal_is_current(&cached_journals) {
        tracing::info!("index cache is current; skipping the initial rescan");
    } else {
        rebuild(&index, &rules);
    }

    if let Err(err) = cache::save(&index.load_full(), rules_hash, &journals_before_scan) {
        tracing::warn!(%err, "failed to save the index cache");
    }
    index.set_indexing(false);
    spawn_cache_writer(Arc::clone(&index), Arc::clone(&config));

    // Watchers replay from the position after the scan
    spawn_watchers(&index, &journal_states());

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
        // Same as above: the position is taken before the rebuild
        let journals = journal_states();
        rebuild(&index, &rules);
        index.set_indexing(false);
        last_scan = Some(std::time::Instant::now());
        if let Err(err) = cache::save(&index.load_full(), config.load().settings_hash(), &journals)
        {
            tracing::warn!(%err, "failed to save the index cache");
        }
    }
}

/// Saves the current index to the cache file
pub fn persist(index: &Index, rules_hash: u64) {
    match cache::save(&index.load_full(), rules_hash, &journal_states()) {
        Ok(()) => tracing::info!("index cache saved"),
        Err(err) => tracing::warn!(%err, "failed to save the index cache"),
    }
}

/// Minimum gap between watcher-triggered rebuilds
const BACKGROUND_COOLDOWN: Duration = Duration::from_secs(300);

/// Current journal position of every NTFS volume
fn journal_states() -> Vec<VolumeJournal> {
    #[cfg(windows)]
    {
        roots::discover_roots()
            .into_iter()
            .filter_map(|root| match root.kind {
                roots::RootKind::NtfsVolume(letter) => Some(letter),
                roots::RootKind::Directory => None,
            })
            .filter_map(|letter| match mft_win::query_journal(letter) {
                Ok(state) => Some(VolumeJournal { letter, state }),
                Err(err) => {
                    tracing::debug!(%err, "journal position unavailable");
                    None
                }
            })
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// True when the cached journals still match the volumes
fn journal_is_current(cached: &[VolumeJournal]) -> bool {
    #[cfg(windows)]
    {
        let mut checked = 0usize;
        for root in roots::discover_roots() {
            let letter = match root.kind {
                roots::RootKind::NtfsVolume(letter) => letter,
                // A walked root cannot be vouched for by a journal
                roots::RootKind::Directory => return false,
            };
            let Some(expectation) = cached.iter().find(|journal| journal.letter == letter) else {
                return false;
            };
            match mft_win::query_journal(letter) {
                Ok(state)
                    if state.journal_id == expectation.state.journal_id
                        && state.next_usn == expectation.state.next_usn =>
                {
                    checked += 1;
                }
                Ok(_) => return false,
                Err(err) => {
                    tracing::debug!(%err, "cannot verify the journal; rescanning");
                    return false;
                }
            }
        }
        checked > 0
    }
    #[cfg(not(windows))]
    {
        let _ = cached;
        false
    }
}

/// Feeds file system changes into the index
fn spawn_watchers(index: &Arc<Index>, journals: &[VolumeJournal]) {
    let directory_index = Arc::clone(index);
    crate::watcher::spawn_dirs(
        roots::priority_paths().to_vec(),
        Duration::from_secs(30),
        move || directory_index.request_background_rescan(),
    );

    #[cfg(windows)]
    for root in roots::discover_roots() {
        if let roots::RootKind::NtfsVolume(letter) = root.kind {
            // With a known journal position changes can be applied as deltas;
            // otherwise fall back to rescanning when the journal moves
            match journals.iter().find(|journal| journal.letter == letter) {
                Some(journal) => spawn_delta_watcher(letter, Arc::clone(index), journal.state),
                None => {
                    let journal_index = Arc::clone(index);
                    mft_win::spawn_journal_watcher(letter, move || {
                        journal_index.request_background_rescan();
                    });
                }
            }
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

/// Replays USN journal changes into the index as deltas
#[cfg(windows)]
fn spawn_delta_watcher(letter: char, index: Arc<Index>, start: JournalState) {
    std::thread::spawn(move || {
        let mut state = start;
        let mut sources = SourceMap::build(&index.load_full());
        loop {
            let before = index.generation();
            match mft_win::read_journal(letter, state) {
                Ok(read) => {
                    state.next_usn = read.next_usn;
                    if read.changes.is_empty() {
                        continue;
                    }
                    let snapshot = index.load_full();
                    let epoch = index.next_epoch();
                    if let Some(segment) = delta::build_delta(
                        read.changes,
                        &mut sources,
                        &snapshot,
                        index.ids(),
                        epoch,
                    ) {
                        index.apply_delta(segment);
                    }
                    if index.needs_compaction() {
                        index.compact();
                    }
                    // A rescan or compaction changed row ids under us
                    let after = index.generation();
                    if after != before && after != before + 1 {
                        sources = SourceMap::build(&index.load_full());
                        match mft_win::query_journal(letter) {
                            Ok(current) => state = current,
                            Err(err) => {
                                tracing::warn!(%err, "journal unavailable; stopping live updates");
                                return;
                            }
                        }
                    }
                }
                Err(err) => {
                    // Journal reset or overflow: rebuild and restart from the
                    // new position
                    tracing::warn!(%err, "journal read failed; rescanning");
                    index.request_background_rescan();
                    std::thread::sleep(Duration::from_secs(30));
                    match mft_win::query_journal(letter) {
                        Ok(current) => {
                            state = current;
                            sources = SourceMap::build(&index.load_full());
                        }
                        Err(err) => {
                            tracing::warn!(%err, "journal unavailable; stopping live updates");
                            return;
                        }
                    }
                }
            }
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
fn spawn_cache_writer(index: Arc<Index>, config: config::Shared) {
    std::thread::spawn(move || {
        let mut saved = index.generation();
        loop {
            std::thread::sleep(Duration::from_secs(600));
            let generation = index.generation();
            if generation == saved {
                continue;
            }
            let snapshot = index.load_full();
            match cache::save(&snapshot, config.load().settings_hash(), &journal_states()) {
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
