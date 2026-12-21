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

struct Pending {
    parent: u64,
    name: String,
    is_dir: bool,
    deleted: bool,
}

fn coalesce(changes: Vec<JournalChange>) -> HashMap<u64, Pending> {
    let mut pending: HashMap<u64, Pending> = HashMap::new();
    for change in changes {
        let entry = pending.entry(change.file).or_insert_with(|| Pending {
            parent: change.parent,
            name: change.name.clone(),
            is_dir: change.is_dir,
            deleted: false,
        });
        if !change.name.is_empty() {
            entry.name = change.name;
        }
        entry.parent = change.parent;
        entry.is_dir |= change.is_dir;
        // Later records win: a file can be created, renamed and deleted again
        if change.reason & REASON_FILE_DELETE != 0 {
            entry.deleted = true;
        } else if change.reason & (REASON_FILE_CREATE | REASON_RENAME_NEW_NAME) != 0 {
            entry.deleted = false;
        }
    }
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
    let mut rows: Vec<DeltaRow> = Vec::new();

    for (file, change) in pending {
        if change.deleted {
            let Some(row) = sources.row(file) else {
                continue;
            };
            sources.remove(file);
            rows.push(DeltaRow {
                key: row,
                parent: 0,
                flags: RowFlags::default(),
                source: 0,
                name: None,
            });
            continue;
        }
        if change.name.is_empty() {
            continue;
        }

        if let Some(row) = sources.row(file) {
            // Rename or move: override the existing row, keeping its flags
            let flags = snapshot
                .row(row)
                .map_or_else(RowFlags::default, |existing| existing.flags());
            let parent = sources.row(change.parent).unwrap_or(0);
            rows.push(DeltaRow {
                key: row,
                parent,
                flags,
                source: file,
                name: Some(change.name),
            });
        } else if let Some(parent) = sources.row(change.parent) {
            // New file: inherit the priority of its parent row
            let priority = snapshot
                .row(parent)
                .is_some_and(|existing| existing.flags().is_priority());
            let row = ids.allocate();
            sources.insert(file, row);
            rows.push(DeltaRow {
                key: row,
                parent,
                flags: RowFlags::default()
                    .with_priority(priority)
                    .with_directory(change.is_dir),
                source: file,
                name: Some(change.name),
            });
        } else {
            tracing::debug!("journal change for an unknown parent; waiting for a rescan");
        }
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
                    &name.to_lowercase(),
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
