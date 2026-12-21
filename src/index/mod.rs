//! In-memory file index: immutable segments behind an atomic snapshot
//!
//! Every row has a globally unique id. Paths are not stored; they are rebuilt
//! from the parent links in [`Snapshot::path`] only when a result is shown

pub mod build;
pub mod roots;
pub mod walk;

#[cfg(windows)]
pub mod mft_win;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use arc_swap::ArcSwap;

use crate::rules::{Rules, RulesConfig};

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
}

/// One immutable batch of rows. Keys are strictly increasing
#[derive(Debug)]
pub struct Segment {
    keys: Vec<RowId>,
    parents: Vec<RowId>,
    flags: Vec<RowFlags>,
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
            + self.names.capacity()
            + self.name_offsets.capacity() * std::mem::size_of::<u32>()
            + self.names_lower.capacity()
            + self.lower_offsets.capacity() * std::mem::size_of::<u32>()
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
        let offsets = &self.segment.lower_offsets;
        let start = offsets[self.local] as usize;
        let end = offsets[self.local + 1] as usize;
        // Lowercased names are written from `&str`, so the arena is valid UTF-8
        std::str::from_utf8(&self.segment.names_lower[start..end]).unwrap_or_default()
    }
}

/// Collects rows for a [`Segment`]. Keys must be pushed in increasing order
#[derive(Debug, Default)]
pub struct SegmentBuilder {
    keys: Vec<RowId>,
    parents: Vec<RowId>,
    flags: Vec<RowFlags>,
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
        self.names.extend_from_slice(name.as_bytes());
        self.name_offsets.push(self.names.len() as u32);
        self.names_lower.extend_from_slice(name_lower.as_bytes());
        self.lower_offsets.push(self.names_lower.len() as u32);
    }

    /// Freezes the collected rows into a segment
    pub fn finish(self) -> Segment {
        Segment {
            keys: self.keys,
            parents: self.parents,
            flags: self.flags,
            names: self.names,
            name_offsets: self.name_offsets,
            names_lower: self.names_lower,
            lower_offsets: self.lower_offsets,
        }
    }
}

/// An immutable view of the index. Segments are kept ordered by first key
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    segments: Vec<Arc<Segment>>,
}

impl Snapshot {
    /// Inserts a segment, keeping segments ordered by first key
    pub fn push(&mut self, segment: Arc<Segment>) {
        let Some(first) = segment.first_key() else {
            return;
        };
        let position = self
            .segments
            .partition_point(|existing| existing.first_key().is_some_and(|key| key < first));
        self.segments.insert(position, segment);
    }

    /// Total number of rows
    pub fn len(&self) -> usize {
        self.segments.iter().map(|segment| segment.len()).sum()
    }

    /// Returns true when there are no segments
    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Heap bytes held by every segment in this snapshot
    pub fn heap_size(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.segments.capacity() * std::mem::size_of::<Arc<Segment>>()
            + self
                .segments
                .iter()
                .map(|segment| segment.heap_size())
                .sum::<usize>()
    }

    /// Looks up a row by its global id
    pub fn row(&self, id: RowId) -> Option<RowRef<'_>> {
        let position = self
            .segments
            .partition_point(|segment| segment.first_key().is_some_and(|first| first <= id));
        let segment = self.segments.get(position.checked_sub(1)?)?;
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

    /// All segments in key order
    pub fn segments(&self) -> &[Arc<Segment>] {
        &self.segments
    }

    /// Iterates every row in the snapshot
    pub fn iter(&self) -> impl Iterator<Item = RowRef<'_>> {
        self.segments
            .iter()
            .flat_map(|segment| (0..segment.len()).map(move |local| RowRef { segment, local }))
    }
}

/// The published index. Readers load a snapshot without blocking the writer
#[derive(Debug)]
pub struct Index {
    current: ArcSwap<Snapshot>,
    ids: RowIds,
    generation: AtomicU64,
}

impl Default for Index {
    fn default() -> Self {
        Self::new()
    }
}

impl Index {
    /// Creates an empty index
    pub fn new() -> Self {
        Self {
            current: ArcSwap::from_pointee(Snapshot::default()),
            ids: RowIds::new(),
            generation: AtomicU64::new(0),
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
    }
}

/// Starts the background indexer and returns immediately
pub fn spawn_indexer(index: Arc<Index>) {
    std::thread::spawn(move || run_indexer(index));
}

fn run_indexer(index: Arc<Index>) {
    let rules = match Rules::new(RulesConfig::default()) {
        Ok(rules) => rules,
        Err(err) => {
            tracing::error!(%err, "invalid exclusion rules; indexing without exclusions");
            Rules::empty()
        }
    };
    let prefixes = roots::priority_prefixes();
    let mut scan_roots = roots::discover_roots();
    if scan_roots.is_empty() {
        tracing::warn!("no volumes or directories to index");
        return;
    }
    scan_roots.sort_by_key(|root| u8::from(!root.priority));

    let queue = Arc::new(Mutex::new(VecDeque::from(scan_roots)));
    let worker_count = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(4)
        .clamp(2, 8);

    let handles = (0..worker_count)
        .map(|_| {
            let queue = Arc::clone(&queue);
            let rules = rules.clone();
            let prefixes = prefixes.clone();
            let index = Arc::clone(&index);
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
