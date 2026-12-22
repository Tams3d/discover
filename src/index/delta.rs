//! Turns USN journal changes into index deltas
//!
//! Changes are coalesced per file reference and applied against a map from
//! source key to row id: a rename updates the existing row, a delete
//! tombstones it, and a new file becomes a new row.

use std::collections::HashMap;

use super::{RowFlags, RowId, RowIds, Segment, SegmentBuilder, Snapshot};

// USN reason bits (see the Win32 USN_REASON_* constants)
const REASON_FILE_CREATE: u32 = 0x0000_0100;
const REASON_FILE_DELETE: u32 = 0x0000_0200;
const REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
/// Bits that may bring a row into existence
const REASON_APPEAR: u32 = REASON_FILE_CREATE | REASON_RENAME_NEW_NAME;

/// One change from the USN journal
#[derive(Clone, Debug)]
pub struct JournalChange {
    /// Packed volume + FRN of the file
    pub file: u64,
    /// Packed volume + FRN of the parent directory
    pub parent: u64,
    /// File name at the time of the change
    pub name: String,
    /// USN reason bits
    pub reason: u32,
    /// Whether the entry is a directory
    pub is_dir: bool,
}

/// Maps packed source keys to row ids
#[derive(Debug, Default)]
pub struct SourceMap {
    rows: HashMap<u64, RowId>,
}

impl SourceMap {
    /// Builds the map from every row that carries a source key
    pub fn build(snapshot: &Snapshot) -> Self {
        let mut rows = HashMap::new();
        for row in snapshot.iter() {
            let source = row.source();
            if source != 0 {
                rows.insert(source, row.id());
            }
        }
        Self { rows }
    }

    /// Row currently registered for a source key
    pub fn row(&self, source: u64) -> Option<RowId> {
        self.rows.get(&source).copied()
    }

    /// Number of registered sources
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// True when no source is registered
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn insert(&mut self, source: u64, row: RowId) {
        self.rows.insert(source, row);
    }

    fn remove(&mut self, source: u64) {
        self.rows.remove(&source);
    }
}

#[derive(Default)]
struct Pending {
    parent: u64,
    /// Parent of the latest record, even when it is zero (unknown)
    latest_parent: u64,
    name: String,
    is_dir: bool,
    deleted: bool,
    /// A delete was followed by a create, so the old row must not be reused
    recreated: bool,
    saw_delete: bool,
    /// The latest non-delete record may bring a new row into existence
    appear: bool,
}

fn coalesce(changes: Vec<JournalChange>) -> Vec<(u64, Pending)> {
    let mut pending: HashMap<u64, Pending> = HashMap::new();
    for change in changes {
        // A zero reference cannot identify a file
        if change.file == 0 {
            continue;
        }
        let entry = pending.entry(change.file).or_default();
        entry.latest_parent = change.parent;
        if change.parent != 0 {
            entry.parent = change.parent;
        }
        entry.is_dir |= change.is_dir;
        if !change.name.is_empty() {
            entry.name = change.name;
        }
        // Later records win: a file can be created, renamed and deleted again
        if change.reason & REASON_FILE_DELETE != 0 {
            entry.deleted = true;
            entry.saw_delete = true;
        } else if change.reason & REASON_APPEAR != 0 {
            if entry.saw_delete && entry.deleted {
                entry.recreated = true;
            }
            entry.deleted = false;
            entry.appear = true;
        }
    }
    let mut pending: Vec<(u64, Pending)> = pending.into_iter().collect();
    // Deterministic processing order: parents with lower keys resolve first
    pending.sort_unstable_by_key(|(file, _)| *file);
    pending
}

struct DeltaRow {
    key: RowId,
    parent: RowId,
    flags: RowFlags,
    source: u64,
    /// `None` marks a tombstone
    name: Option<String>,
}

fn tombstone(row: RowId) -> DeltaRow {
    DeltaRow {
        key: row,
        parent: 0,
        flags: RowFlags::default(),
        source: 0,
        name: None,
    }
}

/// Builds a delta segment from journal changes, or `None` when nothing applies
///
/// The source map is updated in place for created and deleted rows.
pub fn build_delta(
    changes: Vec<JournalChange>,
    sources: &mut SourceMap,
    snapshot: &Snapshot,
    ids: &RowIds,
    epoch: u64,
) -> Option<Segment> {
    let pending = coalesce(changes);
    let pending_files: std::collections::HashSet<u64> =
        pending.iter().map(|(file, _)| *file).collect();
    let mut rows: Vec<DeltaRow> = Vec::new();
    let mut local_flags: HashMap<RowId, RowFlags> = HashMap::new();
    let mut remaining = pending;

    loop {
        let mut deferred: Vec<(u64, Pending)> = Vec::new();
        let mut progress = false;
        for (file, change) in remaining.drain(..) {
            if change.deleted {
                if let Some(row) = sources.row(file) {
                    sources.remove(file);
                    rows.push(tombstone(row));
                }
                progress = true;
                continue;
            }
            if change.name.is_empty() {
                progress = true;
                continue;
            }

            if change.recreated {
                if let Some(row) = sources.row(file) {
                    sources.remove(file);
                    rows.push(tombstone(row));
                }
                // The parent of the latest record decides: a zero parent is
                // unknown and must not reuse the old location
                let Some(parent) = sources.row(change.latest_parent) else {
                    if change.latest_parent != 0 && pending_files.contains(&change.latest_parent) {
                        deferred.push((file, change));
                    } else {
                        tracing::debug!("recreated file has an unknown parent; skipping");
                        progress = true;
                    }
                    continue;
                };
                let priority = local_flags
                    .get(&parent)
                    .copied()
                    .or_else(|| snapshot.row(parent).map(|row| row.flags()))
                    .is_some_and(RowFlags::is_priority);
                let row = ids.allocate();
                sources.insert(file, row);
                let flags = RowFlags::default()
                    .with_priority(priority)
                    .with_directory(change.is_dir);
                local_flags.insert(row, flags);
                rows.push(DeltaRow {
                    key: row,
                    parent,
                    flags,
                    source: file,
                    name: Some(change.name),
                });
                progress = true;
                continue;
            }

            if let Some(row) = sources.row(file) {
                // Rename or move: override the existing row, keeping its flags
                let parent = match sources.row(change.parent) {
                    Some(parent) => parent,
                    None if change.parent != 0 && pending_files.contains(&change.parent) => {
                        deferred.push((file, change));
                        continue;
                    }
                    None => 0,
                };
                let flags = local_flags
                    .get(&row)
                    .copied()
                    .or_else(|| snapshot.row(row).map(|existing| existing.flags()))
                    .unwrap_or_default();
                local_flags.insert(row, flags);
                rows.push(DeltaRow {
                    key: row,
                    parent,
                    flags,
                    source: file,
                    name: Some(change.name),
                });
                progress = true;
            } else if !change.appear {
                // A change for a file the index never had (for example an
                // excluded path) must not create a row
                progress = true;
            } else if let Some(parent) = sources.row(change.parent) {
                // New file: inherit the priority of its parent row
                let priority = local_flags
                    .get(&parent)
                    .copied()
                    .or_else(|| snapshot.row(parent).map(|row| row.flags()))
                    .is_some_and(RowFlags::is_priority);
                let row = ids.allocate();
                sources.insert(file, row);
                let flags = RowFlags::default()
                    .with_priority(priority)
                    .with_directory(change.is_dir);
                local_flags.insert(row, flags);
                rows.push(DeltaRow {
                    key: row,
                    parent,
                    flags,
                    source: file,
                    name: Some(change.name),
                });
                progress = true;
            } else if change.parent != 0 && pending_files.contains(&change.parent) {
                deferred.push((file, change));
            } else {
                tracing::debug!("journal change for an unknown parent; waiting for a rescan");
                progress = true;
            }
        }

        if deferred.is_empty() {
            break;
        }
        if !progress {
            // Parents still unresolved: apply what can be applied and drop the
            // rest; a later rescan picks them up
            for (file, change) in deferred {
                if let Some(row) = sources.row(file) {
                    let parent = sources.row(change.parent).unwrap_or(0);
                    let flags = local_flags
                        .get(&row)
                        .copied()
                        .or_else(|| snapshot.row(row).map(|existing| existing.flags()))
                        .unwrap_or_default();
                    local_flags.insert(row, flags);
                    rows.push(DeltaRow {
                        key: row,
                        parent,
                        flags,
                        source: file,
                        name: Some(change.name),
                    });
                } else {
                    tracing::debug!("journal change for an unknown parent; waiting for a rescan");
                }
            }
            break;
        }
        remaining = deferred;
    }

    if rows.is_empty() {
        return None;
    }
    // Segment keys must be strictly increasing
    rows.sort_by_key(|row| row.key);

    let mut builder = SegmentBuilder::new();
    for row in rows {
        match row.name {
            Some(name) => {
                builder.push_sourced(
                    row.key,
                    row.parent,
                    row.flags,
                    &name,
                    &crate::text::lowercase(&name),
                    row.source,
                );
            }
            None => builder.push_tombstone(row.key),
        }
    }
    Some(builder.finish_delta(epoch))
}

#[cfg(test)]
#[path = "../tests/delta.rs"]
mod tests;
