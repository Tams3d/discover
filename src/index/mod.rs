//! In-memory file index: immutable segments behind an atomic snapshot
//!
//! Every row has a globally unique id. Paths are not stored; they are rebuilt
//! from the parent links in [`Snapshot::path`] only when a result is shown

pub mod build;
pub mod roots;
pub mod walk;

#[cfg(windows)]
pub mod mft_win;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use arc_swap::ArcSwap;
use rayon::prelude::*;

use crate::cache::{self, JournalState};
use crate::config::Config;
use crate::rules::Rules;

/// A globally unique row id. Zero means "no parent"
pub type RowId = u64;

/// Allocates row ids across every segment
#[derive(Debug)]
pub struct RowIds {
    next: AtomicU64,
}

impl Default for RowIds {
    fn default() -> Self {
        Self {
            next: AtomicU64::new(1),
        }
    }
}

impl RowIds {
    /// Creates an allocator that reserves id zero as "no parent"
    pub fn new() -> Self {
        Self::default()
    }

    /// Reserves the next row id
    pub fn allocate(&self) -> RowId {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    /// Reserves `count` consecutive row ids and returns the first
    pub fn allocate_many(&self, count: usize) -> RowId {
        self.next.fetch_add(count as u64, Ordering::Relaxed)
    }

    /// Ensures future ids are greater than any id already in use
    pub fn ensure_after(&self, id: RowId) {
        self.next.fetch_max(id.saturating_add(1), Ordering::Relaxed);
    }
}

/// Per-row bits
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RowFlags(u8);

impl RowFlags {
    const PRIORITY: u8 = 1;
    const DIRECTORY: u8 = 2;

    /// Sets the priority bit
    pub fn with_priority(self, priority: bool) -> Self {
        if priority {
            Self(self.0 | Self::PRIORITY)
        } else {
            self
        }
    }

    /// Sets the directory bit
    pub fn with_directory(self, is_dir: bool) -> Self {
        if is_dir {
            Self(self.0 | Self::DIRECTORY)
        } else {
            self
        }
    }

    /// Returns true when the row lives below a priority directory
    pub fn is_priority(self) -> bool {
        self.0 & Self::PRIORITY != 0
    }

    /// Returns true when the row is a directory
    pub fn is_directory(self) -> bool {
        self.0 & Self::DIRECTORY != 0
    }

    pub(crate) fn bits(self) -> u8 {
        self.0
    }

    pub(crate) fn from_bits(bits: u8) -> Self {
        Self(bits)
    }
}

/// One immutable batch of rows. Keys are strictly increasing
///
/// A segment with epoch zero is a base segment. Deltas carry a higher epoch
/// and may repeat keys from the base: the newest row wins, and a dead row
/// tombstones the key
#[derive(Debug)]
pub struct Segment {
    epoch: u64,
    keys: Vec<RowId>,
    parents: Vec<RowId>,
    flags: Vec<RowFlags>,
    dead: Vec<bool>,
    names: Vec<u8>,
    name_offsets: Vec<u32>,
    names_lower: Vec<u8>,
    lower_offsets: Vec<u32>,
}

impl Segment {
    /// Number of rows in the segment
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Returns true when the segment has no rows
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Smallest row id, or `None` when empty
    pub fn first_key(&self) -> Option<RowId> {
        self.keys.first().copied()
    }

    /// Largest row id, or `None` when empty
    pub fn last_key(&self) -> Option<RowId> {
        self.keys.last().copied()
    }

    /// Returns true when `id` lies inside the key range
    pub fn contains(&self, id: RowId) -> bool {
        self.first_key()
            .zip(self.last_key())
            .is_some_and(|(first, last)| (first..=last).contains(&id))
    }

    /// Heap bytes held by this segment, for the memory budget
    pub fn heap_size(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.keys.capacity() * std::mem::size_of::<RowId>()
            + self.parents.capacity() * std::mem::size_of::<RowId>()
            + self.flags.capacity() * std::mem::size_of::<RowFlags>()
            + self.dead.capacity() / 8
            + self.names.capacity()
            + self.name_offsets.capacity() * std::mem::size_of::<u32>()
            + self.names_lower.capacity()
            + self.lower_offsets.capacity() * std::mem::size_of::<u32>()
    }

    /// Publication order; zero for base segments
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Iterates every row in local order
    pub fn rows(&self) -> impl Iterator<Item = RowRef<'_>> {
        (0..self.len()).map(move |local| self.row_at(local))
    }

    /// Looks up a row by its global id
    pub fn row(&self, id: RowId) -> Option<RowRef<'_>> {
        let local = self.keys.binary_search(&id).ok()?;
        Some(self.row_at(local))
    }

    /// Returns the row at a local position
    pub fn row_at(&self, local: usize) -> RowRef<'_> {
        RowRef {
            segment: self,
            local,
        }
    }

    pub(crate) fn keys(&self) -> &[RowId] {
        &self.keys
    }

    pub(crate) fn parents(&self) -> &[RowId] {
        &self.parents
    }

    pub(crate) fn flags(&self) -> &[RowFlags] {
        &self.flags
    }

    pub(crate) fn names(&self) -> &[u8] {
        &self.names
    }

    pub(crate) fn name_offsets(&self) -> &[u32] {
        &self.name_offsets
    }

    /// Rebuilds a segment from cached parts; the lowercase arena is derived
    pub(crate) fn from_parts(
        keys: Vec<RowId>,
        parents: Vec<RowId>,
        flags: Vec<RowFlags>,
        names: Vec<u8>,
        name_offsets: Vec<u32>,
    ) -> Self {
        let (names_lower, lower_offsets) = lowercase_arena(&names, &name_offsets);
        Self {
            epoch: 0,
            dead: vec![false; keys.len()],
            keys,
            parents,
            flags,
            names,
            name_offsets,
            names_lower,
            lower_offsets,
        }
    }
}

/// Builds the lowercase name arena in parallel chunks of rows
fn lowercase_arena(names: &[u8], name_offsets: &[u32]) -> (Vec<u8>, Vec<u32>) {
    const CHUNK: usize = 4_096;

    let rows = name_offsets.len().saturating_sub(1);
    if rows == 0 {
        return (Vec::new(), vec![0]);
    }
    let chunks = (0..rows)
        .step_by(CHUNK)
        .map(|start| start..(start + CHUNK).min(rows))
        .collect::<Vec<_>>();
    let lowered = chunks
        .par_iter()
        .map(|range| {
            let mut bytes = Vec::new();
            let mut offsets = Vec::with_capacity(range.len());
            for row in range.clone() {
                offsets.push(bytes.len() as u32);
                let start = name_offsets[row] as usize;
                let end = name_offsets[row + 1] as usize;
                // Names are written from `&str`, so the arena is valid UTF-8
                let name = std::str::from_utf8(&names[start..end]).unwrap_or_default();
                if name.is_ascii() {
                    bytes.extend(name.bytes().map(|byte| byte.to_ascii_lowercase()));
                } else {
                    bytes.extend_from_slice(name.to_lowercase().as_bytes());
                }
            }
            (bytes, offsets)
        })
        .collect::<Vec<_>>();

    let total = lowered.iter().map(|(bytes, _)| bytes.len()).sum();
    let mut names_lower = Vec::with_capacity(total);
    let mut lower_offsets = Vec::with_capacity(rows + 1);
    for (bytes, offsets) in lowered {
        let base = names_lower.len() as u32;
        lower_offsets.extend(offsets.into_iter().map(|offset| offset + base));
        names_lower.extend_from_slice(&bytes);
    }
    lower_offsets.push(names_lower.len() as u32);
    (names_lower, lower_offsets)
}

/// A borrowed row
#[derive(Clone, Copy, Debug)]
pub struct RowRef<'a> {
    segment: &'a Segment,
    local: usize,
}

impl<'a> RowRef<'a> {
    /// Global row id
    pub fn id(self) -> RowId {
        self.segment.keys[self.local]
    }

    /// Parent row id, or zero for a root
    pub fn parent(self) -> RowId {
        self.segment.parents[self.local]
    }

    /// Priority and directory bits
    pub fn flags(self) -> RowFlags {
        self.segment.flags[self.local]
    }

    /// Original-case file name
    pub fn name(self) -> &'a str {
        let offsets = &self.segment.name_offsets;
        let start = offsets[self.local] as usize;
        let end = offsets[self.local + 1] as usize;
        // Names are written from `&str`, so the arena is always valid UTF-8
        std::str::from_utf8(&self.segment.names[start..end]).unwrap_or_default()
    }

    /// Lowercase file name used for matching
    pub fn name_lower(self) -> &'a str {
        // Lowercased names are written from `&str`, so the arena is valid UTF-8
        std::str::from_utf8(self.name_lower_bytes()).unwrap_or_default()
    }

    /// Lowercase name bytes, skipping the UTF-8 validation of the hot scan
    pub fn name_lower_bytes(self) -> &'a [u8] {
        let offsets = &self.segment.lower_offsets;
        let start = offsets[self.local] as usize;
        let end = offsets[self.local + 1] as usize;
        &self.segment.names_lower[start..end]
    }

    /// True when this row tombstones an older row with the same id
    pub fn is_dead(self) -> bool {
        self.segment.dead[self.local]
    }

    /// Publication order of the owning segment
    pub fn epoch(self) -> u64 {
        self.segment.epoch
    }
}

/// Collects rows for a [`Segment`]. Keys must be pushed in increasing order
#[derive(Debug, Default)]
pub struct SegmentBuilder {
    keys: Vec<RowId>,
    parents: Vec<RowId>,
    flags: Vec<RowFlags>,
    dead: Vec<bool>,
    names: Vec<u8>,
    name_offsets: Vec<u32>,
    names_lower: Vec<u8>,
    lower_offsets: Vec<u32>,
}

impl SegmentBuilder {
    /// Creates an empty builder
    pub fn new() -> Self {
        Self {
            name_offsets: vec![0],
            lower_offsets: vec![0],
            ..Self::default()
        }
    }

    /// Number of rows pushed so far
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Returns true when no rows were pushed
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Appends one row; keys must increase
    pub fn push(
        &mut self,
        key: RowId,
        parent: RowId,
        flags: RowFlags,
        name: &str,
        name_lower: &str,
    ) {
        self.keys.push(key);
        self.parents.push(parent);
        self.flags.push(flags);
        self.dead.push(false);
        self.names.extend_from_slice(name.as_bytes());
        self.name_offsets.push(self.names.len() as u32);
        self.names_lower.extend_from_slice(name_lower.as_bytes());
        self.lower_offsets.push(self.names_lower.len() as u32);
    }

    /// Appends a tombstone that removes an older row with the same key
    pub fn push_tombstone(&mut self, key: RowId) {
        self.keys.push(key);
        self.parents.push(0);
        self.flags.push(RowFlags::default());
        self.dead.push(true);
        self.name_offsets.push(self.names.len() as u32);
        self.lower_offsets.push(self.names_lower.len() as u32);
    }

    /// Freezes the collected rows into a base segment
    pub fn finish(self) -> Segment {
        self.finish_with_epoch(0)
    }

    /// Freezes the collected rows into a delta segment
    pub fn finish_delta(self, epoch: u64) -> Segment {
        self.finish_with_epoch(epoch)
    }

    fn finish_with_epoch(self, epoch: u64) -> Segment {
        Segment {
            epoch,
            keys: self.keys,
            parents: self.parents,
            flags: self.flags,
            dead: self.dead,
            names: self.names,
            name_offsets: self.name_offsets,
            names_lower: self.names_lower,
            lower_offsets: self.lower_offsets,
        }
    }
}

/// An immutable view of the index. Segments are kept ordered by first key
/// An immutable view of the index
///
/// Base segments are ordered by first key and have disjoint key ranges.
/// Deltas are newer, may overlap the base, and resolve newest first
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    base: Vec<Arc<Segment>>,
    deltas: Vec<Arc<Segment>>,
}

impl Snapshot {
    /// Inserts a segment: base segments stay ordered, deltas append
    pub fn push(&mut self, segment: Arc<Segment>) {
        if segment.is_empty() {
            return;
        }
        if segment.epoch() > 0 {
            self.deltas.push(segment);
            return;
        }
        let Some(first) = segment.first_key() else {
            return;
        };
        let position = self
            .base
            .partition_point(|existing| existing.first_key().is_some_and(|key| key < first));
        self.base.insert(position, segment);
    }

    /// True when deltas still overlap the base
    pub fn has_deltas(&self) -> bool {
        !self.deltas.is_empty()
    }

    /// Number of delta segments waiting for compaction
    pub fn delta_count(&self) -> usize {
        self.deltas.len()
    }

    /// Base segments in key order
    pub fn segments(&self) -> &[Arc<Segment>] {
        &self.base
    }

    /// Total number of live rows
    pub fn len(&self) -> usize {
        self.iter().count()
    }

    /// Returns true when nothing was indexed
    pub fn is_empty(&self) -> bool {
        self.base.is_empty() && self.deltas.is_empty()
    }

    /// Heap bytes held by every segment in this snapshot
    pub fn heap_size(&self) -> usize {
        std::mem::size_of::<Self>()
            + (self.base.capacity() + self.deltas.capacity()) * std::mem::size_of::<Arc<Segment>>()
            + self
                .base
                .iter()
                .chain(self.deltas.iter())
                .map(|segment| segment.heap_size())
                .sum::<usize>()
    }

    /// Looks up the newest live row for a global id
    pub fn row(&self, id: RowId) -> Option<RowRef<'_>> {
        for delta in self.deltas.iter().rev() {
            if let Some(row) = delta.row(id) {
                return (!row.is_dead()).then_some(row);
            }
        }
        let position = self
            .base
            .partition_point(|segment| segment.first_key().is_some_and(|first| first <= id));
        let segment = self.base.get(position.checked_sub(1)?)?;
        segment.row(id)
    }

    /// Rebuilds the full path of a row by walking its parent links
    pub fn path(&self, id: RowId) -> Option<String> {
        let mut parts = Vec::new();
        let mut current = id;
        // The guard bounds a corrupt index with a parent cycle
        for _ in 0..256 {
            if current == 0 {
                break;
            }
            let row = self.row(current)?;
            parts.push(row.name());
            current = row.parent();
        }
        if parts.is_empty() {
            return None;
        }
        parts.reverse();
        Some(parts.join("\\"))
    }

    /// Number of stored rows, without resolving deltas
    pub fn row_count(&self) -> usize {
        self.base
            .iter()
            .chain(self.deltas.iter())
            .map(|segment| segment.len())
            .sum()
    }

    /// Largest row id across every segment
    pub fn max_key(&self) -> Option<RowId> {
        self.base
            .iter()
            .chain(self.deltas.iter())
            .filter_map(|segment| segment.last_key())
            .max()
    }

    /// Iterates every live row; newest overrides win
    pub fn iter(&self) -> impl Iterator<Item = RowRef<'_>> {
        let overrides = self.latest_overrides();
        let overridden: HashSet<RowId> = overrides.keys().copied().collect();
        let base = self
            .base
            .iter()
            .flat_map(|segment| segment.rows())
            .filter(move |row| !overridden.contains(&row.id()));
        let delta = overrides.into_values().flatten();
        base.chain(delta)
    }

    fn latest_overrides(&self) -> HashMap<RowId, Option<RowRef<'_>>> {
        let mut overrides = HashMap::new();
        for delta in &self.deltas {
            for row in delta.rows() {
                overrides.insert(row.id(), (!row.is_dead()).then_some(row));
            }
        }
        overrides
    }

    /// Fraction of the base that deltas have tombstoned
    pub fn dead_ratio(&self) -> f32 {
        let base = self.base.iter().map(|segment| segment.len()).sum::<usize>();
        let dead = self
            .deltas
            .iter()
            .flat_map(|delta| delta.rows())
            .filter(|row| row.is_dead())
            .count();
        dead as f32 / base.max(1) as f32
    }

    /// Merges base and deltas into one compact base
    pub fn compacted(&self) -> Snapshot {
        if self.deltas.is_empty() {
            return self.clone();
        }
        let mut overrides = self.latest_overrides();
        let mut builder = SegmentBuilder::new();
        for segment in &self.base {
            for row in segment.rows() {
                match overrides.remove(&row.id()) {
                    None => push_row(&mut builder, row),
                    Some(None) => {}
                    Some(Some(latest)) => push_row(&mut builder, latest),
                }
            }
        }
        let mut remaining: Vec<RowRef<'_>> = overrides.into_values().flatten().collect();
        remaining.sort_by_key(|row| row.id());
        for row in remaining {
            push_row(&mut builder, row);
        }
        let mut snapshot = Snapshot::default();
        snapshot.push(Arc::new(builder.finish()));
        snapshot
    }
}

fn push_row(builder: &mut SegmentBuilder, row: RowRef<'_>) {
    builder.push(
        row.id(),
        row.parent(),
        row.flags(),
        row.name(),
        row.name_lower(),
    );
}

/// The published index. Readers load a snapshot without blocking the writer
#[derive(Debug)]
pub struct Index {
    current: ArcSwap<Snapshot>,
    ids: RowIds,
    generation: AtomicU64,
    indexing: AtomicBool,
    notify: (async_channel::Sender<()>, async_channel::Receiver<()>),
    rescan: (async_channel::Sender<()>, async_channel::Receiver<()>),
}

impl Default for Index {
    fn default() -> Self {
        Self::new()
    }
}

impl Index {
    /// Creates an empty index
    pub fn new() -> Self {
        let (notify, updates) = async_channel::bounded(1);
        let (rescan, rescans) = async_channel::bounded(1);
        Self {
            current: ArcSwap::from_pointee(Snapshot::default()),
            ids: RowIds::new(),
            generation: AtomicU64::new(0),
            indexing: AtomicBool::new(true),
            notify: (notify, updates),
            rescan: (rescan, rescans),
        }
    }

    /// Asks the indexer to rebuild the index
    pub fn request_rescan(&self) {
        match self.rescan.0.try_send(()) {
            Ok(()) => {}
            // A pending request already covers this one
            Err(async_channel::TrySendError::Full(())) => {}
            Err(async_channel::TrySendError::Closed(())) => {
                tracing::debug!("indexer is not running");
            }
        }
    }

    fn rescan(&self) -> &async_channel::Receiver<()> {
        &self.rescan.1
    }

    /// True while the initial scan is still running
    pub fn is_indexing(&self) -> bool {
        self.indexing.load(Ordering::Acquire)
    }

    /// Updates the indexing flag and notifies subscribers
    pub fn set_indexing(&self, indexing: bool) {
        self.indexing.store(indexing, Ordering::Release);
        self.ping();
    }

    /// Receives one ping whenever the index changes
    pub fn subscribe(&self) -> async_channel::Receiver<()> {
        self.notify.1.clone()
    }

    fn ping(&self) {
        match self.notify.0.try_send(()) {
            Ok(()) => {}
            // A full channel already means there is a pending notification
            Err(async_channel::TrySendError::Full(())) => {}
            Err(async_channel::TrySendError::Closed(())) => {
                tracing::debug!("no index subscribers left");
            }
        }
    }

    /// The shared row id allocator
    pub fn ids(&self) -> &RowIds {
        &self.ids
    }

    /// Loads the current snapshot
    pub fn load_full(&self) -> Arc<Snapshot> {
        self.current.load_full()
    }

    /// Increases after every publish, so the UI can tell when to search again
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Applies a delta segment on top of the current snapshot
    pub fn apply_delta(&self, delta: Segment) {
        if delta.is_empty() {
            return;
        }
        if delta.epoch() == 0 {
            tracing::warn!("ignoring a delta with epoch zero");
            return;
        }
        let delta = Arc::new(delta);
        self.current.rcu(|current| {
            let mut next = Snapshot::clone(current);
            next.push(Arc::clone(&delta));
            Arc::new(next)
        });
        self.generation.fetch_add(1, Ordering::Release);
        self.ping();
    }

    /// True when the deltas should be merged into the base
    pub fn needs_compaction(&self) -> bool {
        const MAX_DELTAS: usize = 8;
        const MAX_DEAD_RATIO: f32 = 0.05;

        let snapshot = self.current.load();
        snapshot.delta_count() >= MAX_DELTAS || snapshot.dead_ratio() > MAX_DEAD_RATIO
    }

    /// Merges base and deltas into one base snapshot
    pub fn compact(&self) {
        let compacted = self.current.load_full().compacted();
        self.current.store(Arc::new(compacted));
        self.generation.fetch_add(1, Ordering::Release);
        self.ping();
    }

    /// Replaces the whole snapshot and bumps the generation
    pub fn replace(&self, snapshot: Snapshot) {
        self.current.store(Arc::new(snapshot));
        self.generation.fetch_add(1, Ordering::Release);
        self.ping();
    }

    /// Publishes a new segment and bumps the generation
    pub fn publish(&self, segment: Segment) {
        if segment.is_empty() {
            return;
        }
        let segment = Arc::new(segment);
        self.current.rcu(|current| {
            let mut next = Snapshot::clone(current);
            next.push(Arc::clone(&segment));
            Arc::new(next)
        });
        self.generation.fetch_add(1, Ordering::Release);
        self.ping();
    }
}

/// Starts the background indexer and returns immediately
pub fn spawn_indexer(index: Arc<Index>, config: Arc<Config>) {
    std::thread::spawn(move || run_indexer(index, config));
}

fn run_indexer(index: Arc<Index>, config: Arc<Config>) {
    let rules = match Rules::new(config.index.clone()) {
        Ok(rules) => rules,
        Err(err) => {
            tracing::error!(%err, "invalid exclusion rules; indexing without exclusions");
            Rules::empty()
        }
    };
    let rules_hash = config.settings_hash();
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
    spawn_cache_writer(Arc::clone(&index), rules_hash, journal);

    // Later rebuilds are requested by the tray or a config change
    while index.rescan().recv_blocking().is_ok() {
        index.set_indexing(true);
        rebuild(&index, &rules);
        index.set_indexing(false);
    }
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
fn spawn_cache_writer(index: Arc<Index>, rules_hash: u64, journal: JournalState) {
    std::thread::spawn(move || {
        let mut saved = index.generation();
        loop {
            std::thread::sleep(Duration::from_secs(600));
            let generation = index.generation();
            if generation == saved {
                continue;
            }
            let snapshot = index.load_full();
            match cache::save(&snapshot, rules_hash, journal) {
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

/// Locks a mutex, recovering the data if another thread panicked while holding it
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
#[path = "../tests/index.rs"]
mod tests;
