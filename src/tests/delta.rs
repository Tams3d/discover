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
