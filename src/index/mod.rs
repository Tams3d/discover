//! In-memory file index: immutable segments behind an atomic snapshot.
//!
//! Every row has a globally unique id. Paths are not stored; they are rebuilt
//! from the parent links in [`Snapshot::path`] only when a result is shown.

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

/// A globally unique row id. Zero means "no parent".
pub type RowId = u64;

/// Allocates row ids across every segment.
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
    pub fn new() -> Self {
        Self::default()
    }

    pub fn allocate(&self) -> RowId {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    pub fn allocate_many(&self, count: usize) -> RowId {
        self.next.fetch_add(count as u64, Ordering::Relaxed)
    }
}

/// Per-row bits.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RowFlags(u8);

impl RowFlags {
    const PRIORITY: u8 = 1;
    const DIRECTORY: u8 = 2;

    pub fn with_priority(self, priority: bool) -> Self {
        if priority {
            Self(self.0 | Self::PRIORITY)
        } else {
            self
        }
    }

    pub fn with_directory(self, is_dir: bool) -> Self {
        if is_dir {
            Self(self.0 | Self::DIRECTORY)
        } else {
            self
        }
    }

    pub fn is_priority(self) -> bool {
        self.0 & Self::PRIORITY != 0
    }

    pub fn is_directory(self) -> bool {
        self.0 & Self::DIRECTORY != 0
    }
}

/// One immutable batch of rows. Keys are strictly increasing.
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
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    pub fn first_key(&self) -> Option<RowId> {
        self.keys.first().copied()
    }

    pub fn last_key(&self) -> Option<RowId> {
        self.keys.last().copied()
    }

    pub fn contains(&self, id: RowId) -> bool {
        self.first_key()
            .zip(self.last_key())
            .is_some_and(|(first, last)| (first..=last).contains(&id))
    }

    /// Heap bytes held by this segment, for the memory budget.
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

    pub fn row(&self, id: RowId) -> Option<RowRef<'_>> {
        let local = self.keys.binary_search(&id).ok()?;
        Some(RowRef {
            segment: self,
            local,
        })
    }
}

/// A borrowed row.
#[derive(Clone, Copy)]
pub struct RowRef<'a> {
    segment: &'a Segment,
    local: usize,
}

impl<'a> RowRef<'a> {
    pub fn id(self) -> RowId {
        self.segment.keys[self.local]
    }

    pub fn parent(self) -> RowId {
        self.segment.parents[self.local]
    }

    pub fn flags(self) -> RowFlags {
        self.segment.flags[self.local]
    }

    pub fn name(self) -> &'a str {
        let offsets = &self.segment.name_offsets;
        let start = offsets[self.local] as usize;
        let end = offsets[self.local + 1] as usize;
        // Names are written from `&str`, so the arena is always valid UTF-8.
        std::str::from_utf8(&self.segment.names[start..end]).unwrap_or_default()
    }

    pub fn name_lower(self) -> &'a str {
        let offsets = &self.segment.lower_offsets;
        let start = offsets[self.local] as usize;
        let end = offsets[self.local + 1] as usize;
        // Lowercased names are written from `&str`, so the arena is valid UTF-8.
        std::str::from_utf8(&self.segment.names_lower[start..end]).unwrap_or_default()
    }
}

/// Collects rows for a [`Segment`]. Keys must be pushed in increasing order.
#[derive(Default)]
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
    pub fn new() -> Self {
        Self {
            name_offsets: vec![0],
            lower_offsets: vec![0],
            ..Self::default()
        }
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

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

/// An immutable view of the index. Segments are kept ordered by first key.
#[derive(Clone, Default)]
pub struct Snapshot {
    segments: Vec<Arc<Segment>>,
}

impl Snapshot {
    pub fn push(&mut self, segment: Arc<Segment>) {
        let Some(first) = segment.first_key() else {
            return;
        };
        let position = self
            .segments
            .partition_point(|existing| existing.first_key().is_some_and(|key| key < first));
        self.segments.insert(position, segment);
    }

    pub fn len(&self) -> usize {
        self.segments.iter().map(|segment| segment.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Heap bytes held by every segment in this snapshot.
    pub fn heap_size(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.segments.capacity() * std::mem::size_of::<Arc<Segment>>()
            + self
                .segments
                .iter()
                .map(|segment| segment.heap_size())
                .sum::<usize>()
    }

    pub fn row(&self, id: RowId) -> Option<RowRef<'_>> {
        let position = self
            .segments
            .partition_point(|segment| segment.first_key().is_some_and(|first| first <= id));
        let segment = self.segments.get(position.checked_sub(1)?)?;
        segment.row(id)
    }

    /// Rebuilds the full path of a row by walking its parent links.
    pub fn path(&self, id: RowId) -> Option<String> {
        let mut parts = Vec::new();
        let mut current = id;
        // The guard bounds a corrupt index with a parent cycle.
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

    pub fn iter(&self) -> impl Iterator<Item = RowRef<'_>> {
        self.segments
            .iter()
            .flat_map(|segment| (0..segment.len()).map(move |local| RowRef { segment, local }))
    }
}

/// The published index. Readers load a snapshot without blocking the writer.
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
    pub fn new() -> Self {
        Self {
            current: ArcSwap::from_pointee(Snapshot::default()),
            ids: RowIds::new(),
            generation: AtomicU64::new(0),
        }
    }

    pub fn ids(&self) -> &RowIds {
        &self.ids
    }

    pub fn load_full(&self) -> Arc<Snapshot> {
        self.current.load_full()
    }

    /// Increases after every publish, so the UI can tell when to search again.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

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

/// Starts the background indexer and returns immediately.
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

/// Locks a mutex, recovering the data if another thread panicked while holding it.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
#[path = "../tests/index.rs"]
mod tests;
