//! In-memory file index: immutable segments behind an atomic snapshot
//!
//! Every row has a globally unique id. Paths are not stored; they are rebuilt
//! from the parent links in [`Snapshot::path`] only when a result is shown

pub mod build;
pub mod cache;
pub mod delta;
pub mod roots;
pub mod usn;
pub mod walk;

#[cfg(windows)]
pub mod mft_win;

mod indexer;

#[doc(inline)]
pub use indexer::{persist, spawn_indexer};

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use arc_swap::ArcSwap;
use rayon::prelude::*;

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
    /// The entry is indexed, but its contents are not
    const PRUNED: u8 = 4;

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

    /// Sets the pruned bit for entries whose contents are excluded
    pub fn with_pruned(self, pruned: bool) -> Self {
        if pruned {
            Self(self.0 | Self::PRUNED)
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

    /// Returns true when the row's contents were excluded
    pub fn is_pruned(self) -> bool {
        self.0 & Self::PRUNED != 0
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
    /// Source key (volume letter and file reference); zero for walked rows
    sources: Vec<u64>,
    /// Volume tags for [`Self::sources`]
    volumes: Vec<u8>,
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
            + self.dead.capacity() * std::mem::size_of::<bool>()
            + self.sources.capacity() * std::mem::size_of::<u64>()
            + self.volumes.capacity()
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

    pub(crate) fn sources(&self) -> &[u64] {
        &self.sources
    }

    pub(crate) fn volumes(&self) -> &[u8] {
        &self.volumes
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
        sources: Vec<u64>,
        volumes: Vec<u8>,
        names: Vec<u8>,
        name_offsets: Vec<u32>,
    ) -> Result<Self, &'static str> {
        let row_count = keys.len();
        if parents.len() != row_count
            || flags.len() != row_count
            || sources.len() != row_count
            || volumes.len() != row_count
            || name_offsets.len() != row_count.checked_add(1).ok_or("too many rows")?
        {
            return Err("row columns differ in length");
        }
        if keys.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err("row keys are not strictly increasing");
        }
        if flags.iter().any(|flag| flag.bits() & !0b111 != 0) {
            return Err("invalid row flags");
        }
        if volumes.iter().any(|&volume| volume > 26) {
            return Err("invalid source volume");
        }
        if name_offsets.first().copied() != Some(0)
            || name_offsets
                .last()
                .copied()
                .and_then(|len| usize::try_from(len).ok())
                != Some(names.len())
            || name_offsets.windows(2).any(|pair| pair[0] >= pair[1]) && row_count > 0
        {
            return Err("invalid name offsets");
        }
        let (names_lower, lower_offsets) =
            lowercase_arena(&names, &name_offsets).ok_or("invalid or oversized name arena")?;
        Ok(Self {
            epoch: 0,
            dead: vec![false; keys.len()],
            keys,
            parents,
            flags,
            sources,
            volumes,
            names,
            name_offsets,
            names_lower,
            lower_offsets,
        })
    }
}

/// Builds the lowercase name arena in parallel chunks of rows
///
/// Returns `None` when the cached offsets are invalid, the names are not UTF-8,
/// or the lowercased arena would exceed the on-disk `u32` offset range
fn lowercase_arena(names: &[u8], name_offsets: &[u32]) -> Option<(Vec<u8>, Vec<u32>)> {
    const CHUNK: usize = 4_096;

    let rows = name_offsets.len().checked_sub(1)?;
    if rows == 0 {
        return Some((Vec::new(), vec![0]));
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
                let offset = u32::try_from(bytes.len()).ok()?;
                offsets.push(offset);
                let start = usize::try_from(*name_offsets.get(row)?).ok()?;
                let end = usize::try_from(*name_offsets.get(row + 1)?).ok()?;
                let name = std::str::from_utf8(names.get(start..end)?).ok()?;
                if name.is_ascii() {
                    bytes.extend(name.bytes().map(|byte| byte.to_ascii_lowercase()));
                } else {
                    bytes.extend_from_slice(name.to_lowercase().as_bytes());
                }
                u32::try_from(bytes.len()).ok()?;
            }
            Some((bytes, offsets))
        })
        .collect::<Option<Vec<_>>>()?;

    let total = lowered
        .iter()
        .try_fold(0usize, |total, (bytes, _)| total.checked_add(bytes.len()))?;
    let mut names_lower = Vec::with_capacity(total);
    let mut lower_offsets = Vec::with_capacity(rows + 1);
    for (bytes, offsets) in lowered {
        let base = u32::try_from(names_lower.len()).ok()?;
        for offset in offsets {
            lower_offsets.push(offset.checked_add(base)?);
        }
        names_lower.extend_from_slice(&bytes);
    }
    lower_offsets.push(u32::try_from(names_lower.len()).ok()?);
    Some((names_lower, lower_offsets))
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
        // Builders only accept `&str` and the cache rejects invalid UTF-8
        std::str::from_utf8(self.name_bytes()).expect("segment names are valid UTF-8")
    }

    /// Original-case name bytes, skipping the UTF-8 validation of the hot scan
    pub fn name_bytes(self) -> &'a [u8] {
        let offsets = &self.segment.name_offsets;
        let start = offsets[self.local] as usize;
        let end = offsets[self.local + 1] as usize;
        &self.segment.names[start..end]
    }

    /// Lowercase file name used for matching
    pub fn name_lower(self) -> &'a str {
        // Lowercased names are derived from valid UTF-8 and stay valid UTF-8
        std::str::from_utf8(self.name_lower_bytes())
            .expect("lowercase segment names are valid UTF-8")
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

    /// Source key (volume letter and file reference); zero for walked rows
    pub fn source(self) -> u128 {
        let volume = u128::from(self.segment.volumes[self.local]);
        (volume << 64) | u128::from(self.segment.sources[self.local])
    }
}

/// Collects rows for a [`Segment`]. Keys must be pushed in increasing order
#[derive(Debug, Default)]
pub struct SegmentBuilder {
    keys: Vec<RowId>,
    parents: Vec<RowId>,
    flags: Vec<RowFlags>,
    dead: Vec<bool>,
    sources: Vec<u64>,
    volumes: Vec<u8>,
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

    /// Creates a builder whose row columns have room for `rows` entries
    pub fn with_capacity(rows: usize) -> Self {
        let mut name_offsets = Vec::with_capacity(rows.saturating_add(1));
        name_offsets.push(0);
        let mut lower_offsets = Vec::with_capacity(rows.saturating_add(1));
        lower_offsets.push(0);
        Self {
            keys: Vec::with_capacity(rows),
            parents: Vec::with_capacity(rows),
            flags: Vec::with_capacity(rows),
            dead: Vec::with_capacity(rows),
            sources: Vec::with_capacity(rows),
            volumes: Vec::with_capacity(rows),
            names: Vec::new(),
            name_offsets,
            names_lower: Vec::new(),
            lower_offsets,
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
        self.push_sourced(key, parent, flags, name, name_lower, 0);
    }

    /// Appends one row with the source key it came from
    ///
    /// Panics when the name arena would exceed the 4 GiB `u32` offset range
    pub fn push_sourced(
        &mut self,
        key: RowId,
        parent: RowId,
        flags: RowFlags,
        name: &str,
        name_lower: &str,
        source: u128,
    ) {
        let name_offset = self
            .names
            .len()
            .checked_add(name.len())
            .and_then(|len| u32::try_from(len).ok())
            .expect("original name arena exceeds the 4 GiB segment limit");
        let lower_offset = self
            .names_lower
            .len()
            .checked_add(name_lower.len())
            .and_then(|len| u32::try_from(len).ok())
            .expect("lowercase name arena exceeds the 4 GiB segment limit");
        self.keys.push(key);
        self.parents.push(parent);
        self.flags.push(flags);
        self.dead.push(false);
        self.sources.push(source as u64);
        self.volumes.push((source >> 64) as u8);
        self.names.extend_from_slice(name.as_bytes());
        self.name_offsets.push(name_offset);
        self.names_lower.extend_from_slice(name_lower.as_bytes());
        self.lower_offsets.push(lower_offset);
    }

    /// Appends a tombstone that removes an older row with the same key
    pub fn push_tombstone(&mut self, key: RowId) {
        self.keys.push(key);
        self.parents.push(0);
        self.flags.push(RowFlags::default());
        self.dead.push(true);
        self.sources.push(0);
        self.volumes.push(0);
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
        // Streaming callers grow the columns geometrically; return the spare
        // capacity to the allocator instead of keeping it for the index lifetime
        let mut keys = self.keys;
        let mut parents = self.parents;
        let mut flags = self.flags;
        let mut dead = self.dead;
        let mut sources = self.sources;
        let mut volumes = self.volumes;
        let mut names = self.names;
        let mut name_offsets = self.name_offsets;
        let mut names_lower = self.names_lower;
        let mut lower_offsets = self.lower_offsets;
        keys.shrink_to_fit();
        parents.shrink_to_fit();
        flags.shrink_to_fit();
        dead.shrink_to_fit();
        sources.shrink_to_fit();
        volumes.shrink_to_fit();
        names.shrink_to_fit();
        name_offsets.shrink_to_fit();
        names_lower.shrink_to_fit();
        lower_offsets.shrink_to_fit();
        Segment {
            epoch,
            keys,
            parents,
            flags,
            dead,
            sources,
            volumes,
            names,
            name_offsets,
            names_lower,
            lower_offsets,
        }
    }
}

/// An immutable view of the index
///
/// Base segments are ordered by first key. Their key ranges are usually
/// disjoint, but concurrent scan roots can interleave ids, so lookups use the
/// running maximum of each segment's last key. Deltas are newer, may overlap
/// the base, and resolve newest first
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    base: Vec<Arc<Segment>>,
    /// `max_last[i]` is the largest last key among `base[..=i]`
    max_last: Vec<RowId>,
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

        // Refresh the running maximum from the insertion point on
        self.max_last.resize(self.base.len(), 0);
        let mut running = if position == 0 {
            0
        } else {
            self.max_last[position - 1]
        };
        for position in position..self.base.len() {
            running = running.max(self.base[position].last_key().unwrap_or(0));
            self.max_last[position] = running;
        }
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
        // Walk back over every segment whose range can still hold `id`
        let mut candidate = position;
        while candidate > 0 {
            candidate -= 1;
            if self.max_last[candidate] < id {
                break;
            }
            if let Some(row) = self.base[candidate].row(id) {
                return Some(row);
            }
        }
        None
    }

    /// Rebuilds the full path of a row by walking its parent links
    ///
    /// Returns `None` for missing rows, invalid parent links and parent cycles
    pub fn path(&self, id: RowId) -> Option<String> {
        let mut parts = Vec::new();
        let mut visited = HashSet::new();
        let mut current = id;
        while current != 0 {
            if !visited.insert(current) {
                return None;
            }
            let row = self.row(current)?;
            parts.push(row.name());
            current = row.parent();
        }
        if parts.is_empty() {
            return None;
        }
        parts.reverse();
        let mut path = parts.join("\\");
        // A drive root is `C:\`, not the drive-relative path `C:`
        if parts.len() == 1 && is_drive_root(&path) {
            path.push('\\');
        }
        Some(path)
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

    /// Merges base and deltas into compact base segments
    pub fn compacted(&self) -> Snapshot {
        if self.deltas.is_empty() {
            return self.clone();
        }
        const COMPACT_BATCH: usize = 500_000;
        let mut overrides = self.latest_overrides();
        let mut snapshot = Snapshot::default();
        let mut builder = SegmentBuilder::new();
        // Base segments can have interleaving key ranges after concurrent roots
        // scan, so merge them by key instead of concatenating segment by segment
        let mut merge: BinaryHeap<Reverse<(RowId, usize, usize)>> =
            BinaryHeap::with_capacity(self.base.len());
        for (segment_index, segment) in self.base.iter().enumerate() {
            if let Some(first) = segment.first_key() {
                merge.push(Reverse((first, segment_index, 0)));
            }
        }
        while let Some(Reverse((key, segment_index, local))) = merge.pop() {
            let segment = &self.base[segment_index];
            let row = segment.row_at(local);
            match overrides.remove(&key) {
                None => push_row(&mut builder, row),
                Some(None) => {}
                Some(Some(latest)) => push_row(&mut builder, latest),
            }
            if builder.len() >= COMPACT_BATCH {
                snapshot.push(Arc::new(std::mem::take(&mut builder).finish()));
                builder = SegmentBuilder::new();
            }
            if local + 1 < segment.len() {
                merge.push(Reverse((segment.keys[local + 1], segment_index, local + 1)));
            }
        }
        let mut remaining: Vec<RowRef<'_>> = overrides.into_values().flatten().collect();
        remaining.sort_by_key(|row| row.id());
        for row in remaining {
            push_row(&mut builder, row);
            if builder.len() >= COMPACT_BATCH {
                snapshot.push(Arc::new(std::mem::take(&mut builder).finish()));
                builder = SegmentBuilder::new();
            }
        }
        if !builder.is_empty() {
            snapshot.push(Arc::new(builder.finish()));
        }
        snapshot
    }
}

fn is_drive_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn push_row(builder: &mut SegmentBuilder, row: RowRef<'_>) {
    builder.push_sourced(
        row.id(),
        row.parent(),
        row.flags(),
        row.name(),
        row.name_lower(),
        row.source(),
    );
}

/// Result of building and applying a journal delta against an expected generation
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DeltaApply {
    /// Applied; carries the new generation
    Applied(u64),
    /// Nothing changed; the generation is unchanged
    Unchanged,
    /// The snapshot was replaced or mutated concurrently; carries the current generation
    Stale(u64),
}

/// The published index. Readers load a snapshot without blocking the writer
#[derive(Debug)]
pub struct Index {
    current: ArcSwap<Snapshot>,
    ids: RowIds,
    generation: AtomicU64,
    epoch: AtomicU64,
    /// Exclusion rules hash paired with the published snapshot
    rules_hash: AtomicU64,
    indexing: AtomicBool,
    writer: Mutex<()>,
    subscribers: Mutex<Vec<async_channel::Sender<()>>>,
    rescan: Mutex<Option<RescanRequest>>,
    rescan_wake: (async_channel::Sender<()>, async_channel::Receiver<()>),
}

/// Why the indexer was asked to rescan
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RescanRequest {
    /// Explicit request (tray, config change): rebuild now
    Manual,
    /// File system watcher: rebuild unless one just finished
    Background,
}

impl Default for Index {
    fn default() -> Self {
        Self::new()
    }
}

impl Index {
    /// Creates an empty index
    pub fn new() -> Self {
        let (rescan_wake, rescan_wait) = async_channel::bounded(1);
        Self {
            current: ArcSwap::from_pointee(Snapshot::default()),
            ids: RowIds::new(),
            generation: AtomicU64::new(0),
            epoch: AtomicU64::new(1),
            rules_hash: AtomicU64::new(0),
            indexing: AtomicBool::new(true),
            writer: Mutex::new(()),
            subscribers: Mutex::new(Vec::new()),
            rescan: Mutex::new(None),
            rescan_wake: (rescan_wake, rescan_wait),
        }
    }

    /// Next publication epoch for delta segments
    pub fn next_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Asks the indexer to rebuild the index
    pub fn request_rescan(&self) {
        self.send_rescan(RescanRequest::Manual);
    }

    /// Asks for a rebuild after file system changes
    pub fn request_background_rescan(&self) {
        self.send_rescan(RescanRequest::Background);
    }

    fn send_rescan(&self, request: RescanRequest) {
        let mut pending = lock(&self.rescan);
        let replace = match *pending {
            None => true,
            // A manual request must never be dropped because a background one is pending
            Some(RescanRequest::Background) if request == RescanRequest::Manual => true,
            _ => false,
        };
        if replace {
            *pending = Some(request);
        }
        drop(pending);
        // A full wake channel already has a pending wake-up
        let _ = self.rescan_wake.0.try_send(());
    }

    /// Blocks until a rescan request is pending, coalescing duplicates
    pub(crate) fn wait_rescan(&self) -> Option<RescanRequest> {
        loop {
            self.rescan_wake.1.recv_blocking().ok()?;
            if let Some(request) = lock(&self.rescan).take() {
                return Some(request);
            }
        }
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
    ///
    /// Every subscriber gets its own channel, so multiple listeners do not
    /// compete for the same notification
    pub fn subscribe(&self) -> async_channel::Receiver<()> {
        let (sender, receiver) = async_channel::bounded(1);
        lock(&self.subscribers).push(sender);
        receiver
    }

    fn ping(&self) {
        let mut subscribers = lock(&self.subscribers);
        subscribers.retain(|sender| match sender.try_send(()) {
            Ok(()) | Err(async_channel::TrySendError::Full(())) => true,
            Err(async_channel::TrySendError::Closed(())) => false,
        });
    }

    /// The shared row id allocator
    pub fn ids(&self) -> &RowIds {
        &self.ids
    }

    /// Loads the current snapshot
    pub fn load_full(&self) -> Arc<Snapshot> {
        self.current.load_full()
    }

    /// Loads the current snapshot with the exclusion rules hash it was built with
    pub(crate) fn snapshot_and_rules_hash(&self) -> (Arc<Snapshot>, u64) {
        let _guard = lock(&self.writer);
        (
            self.current.load_full(),
            self.rules_hash.load(Ordering::Acquire),
        )
    }

    /// Records the exclusion rules hash for a snapshot that is still being built
    pub(crate) fn set_rules_hash(&self, hash: u64) {
        let _guard = lock(&self.writer);
        self.rules_hash.store(hash, Ordering::Release);
    }

    /// Loads a snapshot and its generation atomically with respect to writers
    pub(crate) fn snapshot_and_generation(&self) -> (Arc<Snapshot>, u64) {
        let _guard = lock(&self.writer);
        (
            self.current.load_full(),
            self.generation.load(Ordering::Acquire),
        )
    }

    /// Increases after every publish, so the UI can tell when to search again
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn commit_locked(&self, snapshot: Snapshot) -> u64 {
        self.current.store(Arc::new(snapshot));
        let next = self.generation.load(Ordering::Acquire).wrapping_add(1);
        self.generation.store(next, Ordering::Release);
        self.ping();
        next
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
        let _guard = lock(&self.writer);
        let mut next = Snapshot::clone(&self.current.load_full());
        next.push(Arc::new(delta));
        self.commit_locked(next);
    }

    /// Builds and applies a delta only when the snapshot still has `expected`
    ///
    /// The writer lock is held while `build` runs, so another rebuild cannot
    /// replace row ids between building and publishing the delta
    pub(crate) fn apply_delta_for_generation(
        &self,
        expected: u64,
        build: impl FnOnce(&Snapshot, u64) -> Option<Segment>,
    ) -> DeltaApply {
        let _guard = lock(&self.writer);
        let current = self.generation.load(Ordering::Acquire);
        if current != expected {
            return DeltaApply::Stale(current);
        }
        let snapshot = self.current.load_full();
        let epoch = self.next_epoch();
        let Some(delta) = build(&snapshot, epoch) else {
            return DeltaApply::Unchanged;
        };
        if delta.is_empty() {
            return DeltaApply::Unchanged;
        }
        let mut next = Snapshot::clone(&snapshot);
        next.push(Arc::new(delta));
        DeltaApply::Applied(self.commit_locked(next))
    }

    /// True when the deltas should be merged into the base
    pub fn needs_compaction(&self) -> bool {
        needs_compaction_snapshot(&self.current.load())
    }

    /// Compacts only when the snapshot still has `expected`
    pub(crate) fn compact_for_generation(&self, expected: u64) -> Result<Option<u64>, u64> {
        let _guard = lock(&self.writer);
        let current = self.generation.load(Ordering::Acquire);
        if current != expected {
            return Err(current);
        }
        let snapshot = self.current.load_full();
        if !needs_compaction_snapshot(&snapshot) {
            return Ok(None);
        }
        let next = snapshot.compacted();
        Ok(Some(self.commit_locked(next)))
    }

    /// Merges base and deltas into compact base segments
    pub fn compact(&self) {
        let _guard = lock(&self.writer);
        let next = self.current.load_full().compacted();
        self.commit_locked(next);
    }

    /// Replaces the whole snapshot and bumps the generation
    pub fn replace(&self, snapshot: Snapshot) {
        let _guard = lock(&self.writer);
        self.commit_locked(snapshot);
    }

    /// Replaces the snapshot and records the rules hash it was built with
    pub(crate) fn replace_with_rules_hash(&self, snapshot: Snapshot, hash: u64) {
        let _guard = lock(&self.writer);
        self.rules_hash.store(hash, Ordering::Release);
        self.commit_locked(snapshot);
    }

    /// Publishes a new segment and bumps the generation
    pub fn publish(&self, segment: Segment) {
        if segment.is_empty() {
            return;
        }
        let _guard = lock(&self.writer);
        let mut next = Snapshot::clone(&self.current.load_full());
        next.push(Arc::new(segment));
        self.commit_locked(next);
    }
}

fn needs_compaction_snapshot(snapshot: &Snapshot) -> bool {
    const MAX_DELTAS: usize = 8;
    const MAX_DEAD_RATIO: f32 = 0.05;

    snapshot.delta_count() >= MAX_DELTAS || snapshot.dead_ratio() > MAX_DEAD_RATIO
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
