//! Turns USN journal changes into index deltas
//!
//! Changes are coalesced per file reference and applied against a map from
//! source key to row id: a rename updates the existing row, a delete
//! tombstones it, and a new file becomes a new row.

use std::collections::{HashMap, HashSet};

use super::{RowFlags, RowId, RowIds, Segment, SegmentBuilder, Snapshot};
use crate::index::roots::is_priority_path;
use crate::rules::{Attributes, Decision, Rules};

// USN reason bits (see the Win32 USN_REASON_* constants)
const REASON_FILE_CREATE: u32 = 0x0000_0100;
const REASON_FILE_DELETE: u32 = 0x0000_0200;
const REASON_RENAME_OLD_NAME: u32 = 0x0000_1000;
const REASON_RENAME_NEW_NAME: u32 = 0x0000_2000;
/// Reasons that can change a row's name, parent or existence
const REASON_PATH_CHANGE: u32 = REASON_FILE_CREATE | REASON_FILE_DELETE | REASON_RENAME_NEW_NAME;

/// One change from the USN journal
#[derive(Clone, Debug)]
pub struct JournalChange {
    /// Packed volume and file reference of the file
    pub file: u128,
    /// Packed volume and file reference of the parent directory
    pub parent: u128,
    /// File name at the time of the change
    pub name: String,
    /// USN reason bits
    pub reason: u32,
    /// Whether the entry is a directory
    pub is_dir: bool,
    /// Hidden and system attribute bits
    pub attributes: Attributes,
}

/// Maps packed source keys to row ids
#[derive(Debug, Default)]
pub struct SourceMap {
    rows: HashMap<u128, RowId>,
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
    pub fn row(&self, source: u128) -> Option<RowId> {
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

    fn insert(&mut self, source: u128, row: RowId) {
        self.rows.insert(source, row);
    }

    fn remove(&mut self, source: u128) {
        self.rows.remove(&source);
    }
}

#[derive(Default)]
struct Pending {
    parent: u128,
    name: String,
    is_dir: bool,
    attributes: Attributes,
    deleted: bool,
    /// A delete was followed by a create, so the old row must not be reused
    recreated: bool,
    saw_delete: bool,
}

fn coalesce(changes: Vec<JournalChange>) -> Vec<(u128, Pending)> {
    let mut pending: HashMap<u128, Pending> = HashMap::new();
    for change in changes {
        // A zero reference cannot identify a file
        if change.file == 0 {
            continue;
        }
        // Data writes, closes and metadata updates do not move or rename a
        // file; only path and existence changes belong in a delta. Rename
        // old-name records are ignored because the new-name record carries
        // the final name and parent
        if change.reason & REASON_PATH_CHANGE == 0
            || (change.reason & REASON_RENAME_OLD_NAME != 0
                && change.reason & REASON_RENAME_NEW_NAME == 0)
        {
            continue;
        }
        let entry = pending.entry(change.file).or_default();
        if change.reason & REASON_FILE_DELETE != 0 {
            // A delete's name and parent describe where the entry was, not
            // where a replacement lives, so they must not overwrite them
            entry.deleted = true;
            entry.saw_delete = true;
            continue;
        }
        if !change.name.is_empty() {
            entry.name = change.name;
        }
        entry.parent = change.parent;
        entry.is_dir = change.is_dir;
        entry.attributes = change.attributes;
        if entry.saw_delete && entry.deleted {
            entry.recreated = true;
        }
        entry.deleted = false;
    }
    let mut pending: Vec<(u128, Pending)> = pending.into_iter().collect();
    // Deterministic processing order: parents with lower keys resolve first
    pending.sort_unstable_by_key(|(file, _)| *file);
    pending
}

struct DeltaRow {
    key: RowId,
    parent: RowId,
    flags: RowFlags,
    source: u128,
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

enum Parent {
    Known(RowId),
    Waiting,
    Dropped,
    Missing,
}

struct Evaluation {
    decision: Decision,
    priority: bool,
    path: Option<String>,
}

struct DeltaState<'a> {
    rules: &'a Rules,
    priority_prefixes: &'a [String],
    snapshot: &'a Snapshot,
    ids: &'a RowIds,
    sources: &'a mut SourceMap,
    local_flags: HashMap<RowId, RowFlags>,
    local_paths: HashMap<RowId, String>,
    /// Files whose new or moved entry was excluded, so their children are too
    dropped: HashSet<u128>,
    rows: Vec<DeltaRow>,
    needs_rescan: bool,
}

impl DeltaState<'_> {
    fn flags_of(&self, row: RowId) -> Option<RowFlags> {
        self.local_flags
            .get(&row)
            .copied()
            .or_else(|| self.snapshot.row(row).map(|row| row.flags()))
    }

    fn resolve_parent(
        &self,
        parent: u128,
        pending: &HashSet<u128>,
        resolved: &HashSet<u128>,
    ) -> Parent {
        if let Some(row) = self.sources.row(parent) {
            return Parent::Known(row);
        }
        if self.dropped.contains(&parent) {
            return Parent::Dropped;
        }
        if parent != 0 && pending.contains(&parent) && !resolved.contains(&parent) {
            Parent::Waiting
        } else {
            Parent::Missing
        }
    }

    /// Applies the rules to an entry placed under `parent`
    fn evaluate(&self, parent: RowId, change: &Pending, is_dir: bool) -> Option<Evaluation> {
        let parent_flags = self.flags_of(parent)?;
        if parent_flags.is_priority() {
            return Some(Evaluation {
                decision: Decision::Keep,
                priority: true,
                path: None,
            });
        }
        if parent_flags.is_pruned() {
            return Some(Evaluation {
                decision: Decision::Drop,
                priority: false,
                path: None,
            });
        }
        let parent_path = match self.local_paths.get(&parent) {
            Some(path) => path.clone(),
            None => self.snapshot.path(parent)?,
        };
        let path = join_child(&parent_path, &change.name);
        let priority = is_priority_path(&path, self.priority_prefixes);
        let decision = self
            .rules
            .decide(&path, &change.name, is_dir, change.attributes, priority);
        Some(Evaluation {
            decision,
            priority,
            path: Some(path),
        })
    }

    fn flags_for(&self, priority: bool, is_dir: bool, decision: Decision) -> RowFlags {
        RowFlags::default()
            .with_priority(priority)
            .with_directory(is_dir)
            .with_pruned(decision == Decision::Prune)
    }

    fn push_row(
        &mut self,
        file: u128,
        key: RowId,
        parent: RowId,
        flags: RowFlags,
        path: Option<String>,
        name: String,
    ) {
        self.local_flags.insert(key, flags);
        match path {
            Some(path) => {
                self.local_paths.insert(key, path);
            }
            None => {
                self.local_paths.remove(&key);
            }
        }
        self.rows.push(DeltaRow {
            key,
            parent,
            flags,
            source: file,
            name: Some(name),
        });
    }

    fn tombstone(&mut self, key: RowId) {
        self.local_flags.remove(&key);
        self.local_paths.remove(&key);
        self.rows.push(tombstone(key));
    }

    /// Tombstones the current row of `file`, if any; returns whether it was a
    /// directory whose children now need a rescan
    fn forget_source(&mut self, file: u128) -> bool {
        let Some(row) = self.sources.row(file) else {
            return false;
        };
        let was_directory = self
            .snapshot
            .row(row)
            .is_some_and(|row| row.flags().is_directory());
        self.sources.remove(file);
        self.tombstone(row);
        was_directory
    }

    fn skip_outside_index(&mut self, file: u128, change: &Pending) {
        if change.recreated {
            let was_directory = self.forget_source(file);
            self.dropped.insert(file);
            if was_directory || change.parent == 0 {
                self.needs_rescan = true;
            }
            tracing::debug!("recreated file has an unknown parent; waiting for a rescan");
            return;
        }
        // An entry under a directory the index does not hold is either in an
        // excluded subtree or beyond a parent created before this batch. The
        // former is common (for example writes under `.git`), so a create is
        // skipped without scheduling rescans; an existing row is removed.
        if self.sources.row(file).is_some() {
            let was_directory = self.forget_source(file);
            self.dropped.insert(file);
            if was_directory {
                self.needs_rescan = true;
            }
            tracing::debug!("moved file has an unknown parent; removing its old row");
        }
    }

    /// Applies one coalesced change, returning false while its parent waits
    fn apply(
        &mut self,
        file: u128,
        change: &Pending,
        pending: &HashSet<u128>,
        resolved: &HashSet<u128>,
    ) -> bool {
        if change.deleted {
            if self.forget_source(file) {
                self.needs_rescan = true;
            }
            self.dropped.insert(file);
            return true;
        }
        if change.name.is_empty() {
            return true;
        }
        let parent = match self.resolve_parent(change.parent, pending, resolved) {
            Parent::Known(row) => row,
            Parent::Waiting => return false,
            Parent::Dropped => {
                let was_directory = self.forget_source(file);
                self.dropped.insert(file);
                if was_directory {
                    self.needs_rescan = true;
                }
                return true;
            }
            Parent::Missing => {
                self.skip_outside_index(file, change);
                return true;
            }
        };

        if change.recreated {
            let old_directory = self.forget_source(file);
            if old_directory {
                self.needs_rescan = true;
            }
            let Some(evaluation) = self.evaluate(parent, change, change.is_dir) else {
                self.needs_rescan = true;
                return true;
            };
            if evaluation.decision == Decision::Drop {
                self.dropped.insert(file);
                return true;
            }
            let row = self.ids.allocate();
            let flags = self.flags_for(evaluation.priority, change.is_dir, evaluation.decision);
            self.sources.insert(file, row);
            self.push_row(
                file,
                row,
                parent,
                flags,
                evaluation.path,
                change.name.clone(),
            );
            return true;
        }

        if let Some(row) = self.sources.row(file) {
            let old_flags = self
                .snapshot
                .row(row)
                .map_or_else(RowFlags::default, |row| row.flags());
            let is_dir = old_flags.is_directory();
            let Some(evaluation) = self.evaluate(parent, change, is_dir) else {
                self.needs_rescan = true;
                return true;
            };
            if evaluation.decision == Decision::Drop {
                self.forget_source(file);
                self.dropped.insert(file);
                if is_dir {
                    self.needs_rescan = true;
                }
                return true;
            }
            let flags = self.flags_for(evaluation.priority, is_dir, evaluation.decision);
            // A directory's children inherit priority and pruning from it, so
            // a change to either needs a rescan to refresh the subtree
            if is_dir
                && (old_flags.is_priority() != flags.is_priority()
                    || old_flags.is_pruned() != flags.is_pruned())
            {
                self.needs_rescan = true;
            }
            self.push_row(
                file,
                row,
                parent,
                flags,
                evaluation.path,
                change.name.clone(),
            );
            return true;
        }

        let Some(evaluation) = self.evaluate(parent, change, change.is_dir) else {
            self.needs_rescan = true;
            return true;
        };
        if evaluation.decision == Decision::Drop {
            self.dropped.insert(file);
            return true;
        }
        let row = self.ids.allocate();
        let flags = self.flags_for(evaluation.priority, change.is_dir, evaluation.decision);
        self.sources.insert(file, row);
        self.push_row(
            file,
            row,
            parent,
            flags,
            evaluation.path,
            change.name.clone(),
        );
        true
    }
}

fn join_child(parent: &str, name: &str) -> String {
    let mut path = String::with_capacity(parent.len() + name.len() + 1);
    path.push_str(parent);
    if !path.ends_with('\\') {
        path.push('\\');
    }
    path.push_str(name);
    path
}

/// Result of building a delta from journal changes
#[derive(Debug)]
pub struct DeltaOutcome {
    /// Segment to publish, if any
    pub segment: Option<Segment>,
    /// True when a change could not be placed and a rescan is required
    pub needs_rescan: bool,
}

/// Builds a delta segment from journal changes, or `None` when nothing applies
///
/// The source map is updated in place for created and deleted rows.
pub fn build_delta(
    changes: Vec<JournalChange>,
    rules: &Rules,
    priority_prefixes: &[String],
    sources: &mut SourceMap,
    snapshot: &Snapshot,
    ids: &RowIds,
    epoch: u64,
) -> DeltaOutcome {
    let pending = coalesce(changes);
    let pending_files: HashSet<u128> = pending.iter().map(|(file, _)| *file).collect();
    let mut state = DeltaState {
        rules,
        priority_prefixes,
        snapshot,
        ids,
        sources,
        local_flags: HashMap::new(),
        local_paths: HashMap::new(),
        dropped: HashSet::new(),
        rows: Vec::new(),
        needs_rescan: false,
    };
    let mut resolved: HashSet<u128> = HashSet::new();
    let mut remaining = pending;
    loop {
        let mut deferred = Vec::new();
        let mut progress = false;
        for (file, change) in remaining.drain(..) {
            if state.apply(file, &change, &pending_files, &resolved) {
                resolved.insert(file);
                progress = true;
            } else {
                deferred.push((file, change));
            }
        }
        if deferred.is_empty() {
            break;
        }
        if !progress {
            // Parents still unresolved form a cycle or point outside the
            // batch; drop the rest and let a rescan place them
            state.needs_rescan = true;
            break;
        }
        remaining = deferred;
    }

    let rows = std::mem::take(&mut state.rows);
    let needs_rescan = state.needs_rescan;
    if rows.is_empty() {
        return DeltaOutcome {
            segment: None,
            needs_rescan,
        };
    }
    // Segment keys must be strictly increasing
    let mut rows = rows;
    rows.sort_by_key(|row| row.key);

    let mut builder = SegmentBuilder::with_capacity(rows.len());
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
    DeltaOutcome {
        segment: Some(builder.finish_delta(epoch)),
        needs_rescan,
    }
}

#[cfg(test)]
#[path = "../tests/delta.rs"]
mod tests;
