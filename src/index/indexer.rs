//! Background indexer: scans roots, publishes segments and rebuilds on demand

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::config::{self, Config};
use crate::index::cache::{self, JournalState, VolumeJournal};
use crate::rules::{Rules, RulesConfig};

#[cfg(windows)]
use super::DeltaApply;
#[cfg(windows)]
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
            tracing::error!(%err, "invalid exclusion rules; using the default exclusions");
            Rules::new(RulesConfig::default()).unwrap_or_else(|_| Rules::empty())
        }
    }
}

fn run_indexer(index: Arc<Index>, config: config::Shared) {
    let initial_config = config.load_full();
    let rules = rules_for(&initial_config);
    let rules_hash = initial_config.settings_hash();
    let cached_journals = match cache::load(rules_hash) {
        Ok(Some((snapshot, journals))) => {
            if let Some(max) = snapshot.max_key() {
                index.ids().ensure_after(max);
            }
            index.replace_with_rules_hash(snapshot, rules_hash);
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
    let mut cache_matches_snapshot = true;
    if index.load_full().is_empty() {
        index.set_rules_hash(rules_hash);
        scan(&index, &rules);
    } else if journal_is_current(&cached_journals) {
        tracing::info!("index cache is current; skipping the initial rescan");
    } else {
        match rebuild_snapshot(&rules) {
            Some(fresh) => publish_rebuilt(&index, fresh, rules_hash),
            None => {
                tracing::warn!(
                    "rebuild produced an empty snapshot; keeping the cached index and skipping the cache save"
                );
                cache_matches_snapshot = false;
            }
        }
    }

    if cache_matches_snapshot
        && let Err(err) = cache::save(&index.load_full(), rules_hash, &journals_before_scan)
    {
        tracing::warn!(%err, "failed to save the index cache");
    }
    index.set_indexing(false);
    spawn_cache_writer(Arc::clone(&index));

    // Watchers replay from the watermark recorded before the scan, so changes
    // made while the scan ran are not lost
    let watermarks: Arc<Mutex<HashMap<char, JournalState>>> = Arc::new(Mutex::new(
        journals_before_scan
            .iter()
            .map(|journal| (journal.letter, journal.state))
            .collect(),
    ));
    spawn_watchers(
        &index,
        &journals_before_scan,
        Arc::clone(&watermarks),
        &config,
    );

    // Later rebuilds are requested by the tray, the config or a watcher
    let mut last_scan: Option<std::time::Instant> = None;
    while let Some(request) = index.wait_rescan() {
        // Watcher churn should not keep the indexer busy forever
        if request == RescanRequest::Background
            && last_scan.is_some_and(|at| at.elapsed() < BACKGROUND_COOLDOWN)
        {
            continue;
        }

        index.set_indexing(true);
        let current_config = config.load_full();
        let rules_hash = current_config.settings_hash();
        let rules = rules_for(&current_config);
        // Same as above: the position is taken before the rebuild, and the
        // delta watchers replay from it after the snapshot is swapped in
        let journals = journal_states();
        let rebuilt = match rebuild_snapshot(&rules) {
            Some(fresh) => {
                {
                    let mut marks = lock(&watermarks);
                    for journal in &journals {
                        marks.insert(journal.letter, journal.state);
                    }
                }
                publish_rebuilt(&index, fresh, rules_hash);
                true
            }
            None => {
                tracing::warn!("rebuild produced an empty snapshot; keeping the current index");
                false
            }
        };
        index.set_indexing(false);
        last_scan = Some(std::time::Instant::now());
        if rebuilt && let Err(err) = cache::save(&index.load_full(), rules_hash, &journals) {
            tracing::warn!(%err, "failed to save the index cache");
        }
    }
}

/// Saves the current index to the cache file
pub fn persist(index: &Index) {
    if index.is_indexing() {
        tracing::info!("indexing in progress; skipping the cache save on exit");
        return;
    }
    // Sample the journal before the snapshot, never after
    let journals = journal_states();
    let (snapshot, rules_hash) = index.snapshot_and_rules_hash();
    match cache::save(&snapshot, rules_hash, &journals) {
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
fn spawn_watchers(
    index: &Arc<Index>,
    journals: &[VolumeJournal],
    watermarks: Arc<Mutex<HashMap<char, JournalState>>>,
    config: &config::Shared,
) {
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
                Some(journal) => spawn_delta_watcher(
                    letter,
                    Arc::clone(index),
                    journal.state,
                    Arc::clone(&watermarks),
                    config.clone(),
                ),
                None => {
                    let journal_index = Arc::clone(index);
                    mft_win::spawn_journal_watcher(letter, move || {
                        journal_index.request_background_rescan();
                    });
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (journals, watermarks, config);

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
fn spawn_delta_watcher(
    letter: char,
    index: Arc<Index>,
    start: JournalState,
    watermarks: Arc<Mutex<HashMap<char, JournalState>>>,
    config: config::Shared,
) {
    std::thread::spawn(move || {
        let volume = match mft_win::JournalVolume::open(letter) {
            Ok(volume) => volume,
            Err(err) => {
                tracing::debug!(%err, "journal unavailable; stopping live updates");
                return;
            }
        };
        let priority_prefixes = roots::priority_prefixes();
        let initial_config = config.load_full();
        let mut rules_hash = initial_config.settings_hash();
        let mut rules = rules_for(&initial_config);
        let mut state = start;
        let (snapshot, mut generation) = index.snapshot_and_generation();
        let mut sources = SourceMap::build(&snapshot);
        drop(snapshot);
        loop {
            // A rebuild replaced row ids and source keys under us; rebuild the
            // source map and replay from the pre-rebuild journal watermark
            if index.generation() != generation {
                let (snapshot, next_generation) = index.snapshot_and_generation();
                sources = SourceMap::build(&snapshot);
                drop(snapshot);
                generation = next_generation;
                match lock(&watermarks).get(&letter).copied() {
                    Some(watermark) => state = watermark,
                    None => match volume.query() {
                        Ok(current) => state = current,
                        Err(err) => {
                            tracing::warn!(%err, "journal unavailable; stopping live updates");
                            return;
                        }
                    },
                }
                continue;
            }

            match volume.read(state) {
                Ok(read) => {
                    state.next_usn = read.next_usn;
                    if read.changes.is_empty() {
                        continue;
                    }
                    let changes = read.changes;
                    let mut needs_rescan = false;
                    let outcome =
                        index.apply_delta_for_generation(generation, |snapshot, epoch| {
                            let current = config.load_full();
                            let hash = current.settings_hash();
                            if hash != rules_hash {
                                rules = rules_for(&current);
                                rules_hash = hash;
                            }
                            let built = delta::build_delta(
                                changes,
                                &rules,
                                &priority_prefixes,
                                &mut sources,
                                snapshot,
                                index.ids(),
                                epoch,
                            );
                            needs_rescan = built.needs_rescan;
                            built.segment
                        });
                    if needs_rescan {
                        index.request_rescan();
                    }
                    match outcome {
                        DeltaApply::Applied(next) => {
                            generation = next;
                            if let Ok(Some(compacted)) = index.compact_for_generation(next) {
                                generation = compacted
                            }
                        }
                        // Nothing changed, or a rebuild raced us and the next
                        // iteration resynchronises
                        DeltaApply::Unchanged | DeltaApply::Stale(_) => {}
                    }
                }
                Err(err) => {
                    // Journal reset or overflow: a rebuild is required before
                    // replay can continue from the new journal state
                    tracing::warn!(%err, "journal read failed; rescanning");
                    if !index.is_indexing() {
                        index.request_rescan();
                    }
                    let deadline = Instant::now() + Duration::from_secs(30);
                    while index.generation() == generation && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(100));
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

/// Scans into a side index and returns the finished snapshot when non-empty
fn rebuild_snapshot(rules: &Rules) -> Option<Snapshot> {
    let target = Arc::new(Index::new());
    scan(&target, rules);

    let fresh = Snapshot::clone(&target.load_full());
    (!fresh.is_empty()).then_some(fresh)
}

/// Publishes a rebuilt snapshot together with the rules it was built with
fn publish_rebuilt(index: &Arc<Index>, fresh: Snapshot, rules_hash: u64) {
    if let Some(max) = fresh.max_key() {
        index.ids().ensure_after(max);
    }
    index.replace_with_rules_hash(fresh, rules_hash);
}

/// Persists the index every ten minutes when it changed
fn spawn_cache_writer(index: Arc<Index>) {
    std::thread::spawn(move || {
        let mut saved = index.generation();
        loop {
            std::thread::sleep(Duration::from_secs(600));
            let generation = index.generation();
            if generation == saved {
                continue;
            }
            // Sample the journal before the snapshot, never after
            let journals = journal_states();
            let (snapshot, rules_hash) = index.snapshot_and_rules_hash();
            match cache::save(&snapshot, rules_hash, &journals) {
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
