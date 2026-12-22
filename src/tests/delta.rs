use std::sync::Arc;

use super::*;

fn snapshot_with_sources(rows: &[(u64, &str, RowFlags)]) -> Snapshot {
    let mut builder = SegmentBuilder::new();
    for (position, (source, name, flags)) in rows.iter().enumerate() {
        builder.push_sourced(
            (position + 1) as RowId,
            0,
            *flags,
            name,
            &name.to_lowercase(),
            *source,
        );
    }
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    snapshot
}

fn change(file: u64, parent: u64, name: &str, reason: u32) -> JournalChange {
    JournalChange {
        file,
        parent,
        name: name.to_owned(),
        reason,
        is_dir: false,
    }
}

fn ids_after(snapshot: &Snapshot) -> RowIds {
    let ids = RowIds::new();
    if let Some(max) = snapshot.max_key() {
        ids.ensure_after(max);
    }
    ids
}

#[test]
fn rename_overrides_the_existing_row() {
    let snapshot = snapshot_with_sources(&[(10, "old.txt", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);

    let delta = build_delta(
        vec![change(10, 0, "new.txt", REASON_RENAME_NEW_NAME)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .expect("delta");

    let row = delta.row(1).expect("row");
    assert_eq!(row.name(), "new.txt");
    assert_eq!(row.source(), 10);
    assert!(!row.is_dead());
}

#[test]
fn delete_tombstones_and_forgets_the_source() {
    let snapshot = snapshot_with_sources(&[(10, "gone.txt", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);

    let delta = build_delta(
        vec![change(10, 0, "gone.txt", REASON_FILE_DELETE)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .expect("delta");

    assert!(delta.row(1).expect("row").is_dead());
    assert!(sources.row(10).is_none());
}

#[test]
fn create_under_a_known_parent_allocates_a_row() {
    let parent_flags = RowFlags::default().with_directory(true).with_priority(true);
    let snapshot = snapshot_with_sources(&[(10, "Documents", parent_flags)]);
    let mut sources = SourceMap::build(&snapshot);
    let ids = ids_after(&snapshot);

    let delta = build_delta(
        vec![change(20, 10, "notes.txt", REASON_FILE_CREATE)],
        &mut sources,
        &snapshot,
        &ids,
        1,
    )
    .expect("delta");

    let new_row = sources.row(20).expect("source is registered");
    let row = delta.row(new_row).expect("row");
    assert_eq!(row.name(), "notes.txt");
    assert_eq!(row.parent(), 1);
    // Priority is inherited from the parent row
    assert!(row.flags().is_priority());
}

#[test]
fn create_under_an_unknown_parent_is_skipped() {
    let snapshot = snapshot_with_sources(&[(10, "Documents", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);

    let delta = build_delta(
        vec![change(20, 999, "orphan.txt", REASON_FILE_CREATE)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    assert!(delta.is_none());
    assert!(sources.row(20).is_none());
}

#[test]
fn changes_are_coalesced_per_file() {
    let snapshot = snapshot_with_sources(&[(10, "a.txt", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);

    // Renamed twice and then deleted: only the tombstone survives
    let delta = build_delta(
        vec![
            change(10, 0, "a.txt", REASON_RENAME_NEW_NAME),
            change(10, 0, "b.txt", REASON_RENAME_NEW_NAME),
            change(10, 0, "b.txt", REASON_FILE_DELETE),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .expect("delta");

    assert!(delta.row(1).expect("row").is_dead());
    assert!(sources.row(10).is_none());
}

#[test]
fn created_then_deleted_file_leaves_no_rows() {
    let snapshot = snapshot_with_sources(&[(10, "Documents", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);

    let delta = build_delta(
        vec![
            change(20, 10, "temp.txt", REASON_FILE_CREATE),
            change(20, 10, "temp.txt", REASON_FILE_DELETE),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    assert!(delta.is_none());
    assert!(sources.row(20).is_none());
}

#[test]
fn delete_then_recreate_allocates_a_new_row() {
    // Root row 1 is the parent of file row 2
    let mut builder = SegmentBuilder::new();
    builder.push_sourced(
        1,
        0,
        RowFlags::default().with_directory(true).with_priority(true),
        "C:",
        "c:",
        1,
    );
    builder.push_sourced(2, 1, RowFlags::default(), "old.txt", "old.txt", 10);
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    let mut sources = SourceMap::build(&snapshot);
    let old_row = sources.row(10).expect("old row");

    let delta = build_delta(
        vec![
            change(10, 1, "old.txt", REASON_FILE_DELETE),
            change(10, 1, "new.txt", REASON_FILE_CREATE),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .expect("delta");

    let new_row = sources.row(10).expect("recreated source");
    assert_ne!(new_row, old_row);
    assert!(delta.row(old_row).expect("tombstone").is_dead());
    let row = delta.row(new_row).expect("new row");
    assert_eq!(row.name(), "new.txt");
    assert_eq!(row.parent(), 1);
    assert!(row.flags().is_priority());
    assert!(!row.is_dead());
}

#[test]
fn recreated_file_with_a_zero_parent_tombstones_and_skips_the_new_row() {
    let mut builder = SegmentBuilder::new();
    builder.push_sourced(
        1,
        0,
        RowFlags::default().with_directory(true),
        "C:",
        "c:",
        1,
    );
    builder.push_sourced(2, 1, RowFlags::default(), "old.txt", "old.txt", 10);
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    let mut sources = SourceMap::build(&snapshot);

    let delta = build_delta(
        vec![
            change(10, 1, "old.txt", REASON_FILE_DELETE),
            change(10, 0, "new.txt", REASON_FILE_CREATE),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .expect("tombstone delta");

    // The old row is tombstoned, while the replacement cannot be placed
    assert!(delta.row(2).expect("tombstone").is_dead());
    assert!(sources.row(10).is_none());
    assert_eq!(delta.len(), 1);
}

#[test]
fn reused_record_number_with_a_new_sequence_is_a_new_source() {
    let root = RowFlags::default().with_directory(true);
    let snapshot = snapshot_with_sources(&[(1, "C:", root), (100, "old.txt", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);
    let old_row = sources.row(100).expect("old row");

    let delta = build_delta(
        vec![
            change(100, 1, "old.txt", REASON_FILE_DELETE),
            change(200, 1, "new.txt", REASON_FILE_CREATE),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .expect("delta");

    assert!(delta.row(old_row).expect("tombstone").is_dead());
    let new_row = sources.row(200).expect("new source");
    assert_ne!(new_row, old_row);
    assert_eq!(delta.row(new_row).expect("new row").name(), "new.txt");
    assert!(sources.row(100).is_none());
}

#[test]
fn deferred_children_wait_for_a_new_parent() {
    let root = RowFlags::default().with_directory(true).with_priority(true);
    let snapshot = snapshot_with_sources(&[(1, "C:", root)]);
    let mut sources = SourceMap::build(&snapshot);

    // The child has a lower source key than its new parent, so it is seen
    // first and must wait for the parent row to exist
    let mut child = change(10, 20, "child.txt", REASON_FILE_CREATE);
    child.is_dir = false;
    let mut parent = change(20, 1, "NewDir", REASON_FILE_CREATE);
    parent.is_dir = true;
    let delta = build_delta(
        vec![child, parent],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .expect("delta");

    let parent_row = sources.row(20).expect("parent row");
    let child_row = sources.row(10).expect("child row");
    let parent = delta.row(parent_row).expect("parent delta row");
    assert_eq!(parent.name(), "NewDir");
    assert!(parent.flags().is_directory());
    assert!(parent.flags().is_priority());
    let child = delta.row(child_row).expect("child delta row");
    assert_eq!(child.name(), "child.txt");
    assert_eq!(child.parent(), parent_row);
    // Priority inherits through a parent created in the same delta
    assert!(child.flags().is_priority());
}

#[test]
fn deferred_multi_level_children_resolve_in_order() {
    let snapshot = snapshot_with_sources(&[(1, "C:", RowFlags::default().with_directory(true))]);
    let mut sources = SourceMap::build(&snapshot);
    let changes = vec![
        change(5, 6, "file.txt", REASON_FILE_CREATE),
        change(6, 7, "inner", REASON_FILE_CREATE),
        change(7, 1, "outer", REASON_FILE_CREATE),
    ];
    let delta =
        build_delta(changes, &mut sources, &snapshot, &ids_after(&snapshot), 1).expect("delta");

    let outer = sources.row(7).expect("outer row");
    let inner = sources.row(6).expect("inner row");
    let file = sources.row(5).expect("file row");
    assert_eq!(delta.row(inner).expect("inner").parent(), outer);
    assert_eq!(delta.row(file).expect("file").parent(), inner);
}
