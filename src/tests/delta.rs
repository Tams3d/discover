use std::sync::Arc;

use super::*;

fn snapshot_with_sources(rows: &[(u128, &str, RowFlags)]) -> Snapshot {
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

fn change(file: u128, parent: u128, name: &str, reason: u32) -> JournalChange {
    JournalChange {
        file,
        parent,
        name: name.to_owned(),
        reason,
        is_dir: false,
        attributes: Attributes::default(),
    }
}

fn default_rules() -> Rules {
    Rules::new(crate::rules::RulesConfig::default()).expect("default rules build")
}

fn apply_changes(
    changes: Vec<JournalChange>,
    sources: &mut SourceMap,
    snapshot: &Snapshot,
    ids: &RowIds,
    epoch: u64,
) -> DeltaOutcome {
    build_delta(
        changes,
        &default_rules(),
        &[],
        sources,
        snapshot,
        ids,
        epoch,
    )
}

fn ids_after(snapshot: &Snapshot) -> RowIds {
    let ids = RowIds::new();
    if let Some(max) = snapshot.max_key() {
        ids.ensure_after(max);
    }
    ids
}

fn priority_tree(parent: RowId, priority: bool) -> Snapshot {
    let mut builder = SegmentBuilder::new();
    builder.push_sourced(
        1,
        0,
        RowFlags::default().with_directory(true),
        "C:",
        "c:",
        1,
    );
    builder.push_sourced(
        2,
        1,
        RowFlags::default().with_directory(true).with_priority(true),
        "Documents",
        "documents",
        2,
    );
    builder.push_sourced(
        3,
        parent,
        RowFlags::default().with_priority(priority),
        "notes.txt",
        "notes.txt",
        10,
    );
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    snapshot
}

#[test]
fn rename_overrides_the_existing_row() {
    let snapshot = snapshot_with_sources(&[
        (1, "C:", RowFlags::default().with_directory(true)),
        (10, "old.txt", RowFlags::default()),
    ]);
    let mut sources = SourceMap::build(&snapshot);

    let delta = apply_changes(
        vec![change(10, 1, "new.txt", REASON_RENAME_NEW_NAME)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .segment
    .expect("delta");

    let row = delta.row(2).expect("row");
    assert_eq!(row.name(), "new.txt");
    assert_eq!(row.source(), 10);
    assert_eq!(row.parent(), 1);
    assert!(!row.is_dead());
}

#[test]
fn delete_tombstones_and_forgets_the_source() {
    let snapshot = snapshot_with_sources(&[(10, "gone.txt", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);

    let delta = apply_changes(
        vec![change(10, 0, "gone.txt", REASON_FILE_DELETE)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .segment
    .expect("delta");

    assert!(delta.row(1).expect("row").is_dead());
    assert!(sources.row(10).is_none());
}

#[test]
fn deleting_a_directory_requests_a_rescan_for_its_children() {
    let snapshot = snapshot_with_sources(&[
        (
            10,
            "projects",
            RowFlags::default().with_directory(true).with_priority(true),
        ),
        (
            20,
            "projects\\README.md",
            RowFlags::default().with_priority(true),
        ),
    ]);
    let mut sources = SourceMap::build(&snapshot);

    let outcome = apply_changes(
        vec![change(10, 1, "projects", REASON_FILE_DELETE)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    let delta = outcome.segment.expect("tombstone delta");

    assert!(delta.row(1).expect("directory row").is_dead());
    assert!(sources.row(10).is_none());
    assert!(outcome.needs_rescan);
}

#[test]
fn create_under_a_known_parent_allocates_a_row() {
    let parent_flags = RowFlags::default().with_directory(true).with_priority(true);
    let snapshot = snapshot_with_sources(&[(10, "Documents", parent_flags)]);
    let mut sources = SourceMap::build(&snapshot);
    let ids = ids_after(&snapshot);

    let delta = apply_changes(
        vec![change(20, 10, "notes.txt", REASON_FILE_CREATE)],
        &mut sources,
        &snapshot,
        &ids,
        1,
    )
    .segment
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

    let outcome = apply_changes(
        vec![change(20, 999, "orphan.txt", REASON_FILE_CREATE)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    assert!(outcome.segment.is_none());
    assert!(!outcome.needs_rescan);
    assert!(sources.row(20).is_none());
}

#[test]
fn changes_are_coalesced_per_file() {
    let snapshot = snapshot_with_sources(&[(10, "a.txt", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);

    // Renamed twice and then deleted: only the tombstone survives
    let delta = apply_changes(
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
    .segment
    .expect("delta");

    assert!(delta.row(1).expect("row").is_dead());
    assert!(sources.row(10).is_none());
}

#[test]
fn created_then_deleted_file_leaves_no_rows() {
    let snapshot = snapshot_with_sources(&[(10, "Documents", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);

    let outcome = apply_changes(
        vec![
            change(20, 10, "temp.txt", REASON_FILE_CREATE),
            change(20, 10, "temp.txt", REASON_FILE_DELETE),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    assert!(outcome.segment.is_none());
    assert!(!outcome.needs_rescan);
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

    let delta = apply_changes(
        vec![
            change(10, 1, "old.txt", REASON_FILE_DELETE),
            change(10, 1, "new.txt", REASON_FILE_CREATE),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .segment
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

    let outcome = apply_changes(
        vec![
            change(10, 1, "old.txt", REASON_FILE_DELETE),
            change(10, 0, "new.txt", REASON_FILE_CREATE),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    let delta = outcome.segment.expect("tombstone delta");

    // The old row is tombstoned, while the replacement cannot be placed
    assert!(delta.row(2).expect("tombstone").is_dead());
    assert!(sources.row(10).is_none());
    assert_eq!(delta.len(), 1);
    assert!(outcome.needs_rescan);
}

#[test]
fn reused_record_number_with_a_new_sequence_is_a_new_source() {
    let root = RowFlags::default().with_directory(true);
    let snapshot = snapshot_with_sources(&[(1, "C:", root), (100, "old.txt", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);
    let old_row = sources.row(100).expect("old row");

    let delta = apply_changes(
        vec![
            change(100, 1, "old.txt", REASON_FILE_DELETE),
            change(200, 1, "new.txt", REASON_FILE_CREATE),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .segment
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
    let delta = apply_changes(
        vec![child, parent],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .segment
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
    let delta = apply_changes(changes, &mut sources, &snapshot, &ids_after(&snapshot), 1)
        .segment
        .expect("delta");

    let outer = sources.row(7).expect("outer row");
    let inner = sources.row(6).expect("inner row");
    let file = sources.row(5).expect("file row");
    assert_eq!(delta.row(inner).expect("inner").parent(), outer);
    assert_eq!(delta.row(file).expect("file").parent(), inner);
}

#[test]
fn rename_old_name_records_do_not_overwrite_the_new_name() {
    let snapshot = snapshot_with_sources(&[
        (1, "C:", RowFlags::default().with_directory(true)),
        (10, "old.txt", RowFlags::default()),
    ]);
    let mut sources = SourceMap::build(&snapshot);

    let delta = apply_changes(
        vec![
            change(10, 1, "new.txt", REASON_RENAME_NEW_NAME),
            change(10, 1, "old.txt", REASON_RENAME_OLD_NAME),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .segment
    .expect("delta");

    let row = delta.row(2).expect("row");
    assert_eq!(row.name(), "new.txt");
    assert_eq!(row.parent(), 1);
}

#[test]
fn data_writes_and_closes_do_not_create_delta_rows() {
    let snapshot = snapshot_with_sources(&[(10, "a.txt", RowFlags::default())]);
    let mut sources = SourceMap::build(&snapshot);

    let outcome = apply_changes(
        vec![
            change(10, 0, "a.txt", 0x0000_0001),
            change(10, 0, "", 0x8000_0000),
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    assert!(outcome.segment.is_none());
    assert!(!outcome.needs_rescan);
    assert_eq!(sources.row(10), Some(1));
}

#[test]
fn moving_out_of_a_priority_directory_clears_the_flag() {
    let snapshot = priority_tree(2, true);
    let mut sources = SourceMap::build(&snapshot);

    let delta = apply_changes(
        vec![change(10, 1, "notes.txt", REASON_RENAME_NEW_NAME)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .segment
    .expect("delta");

    let row = delta.row(3).expect("row");
    assert_eq!(row.parent(), 1);
    assert!(!row.flags().is_priority());
    assert!(!row.flags().is_directory());
}

#[test]
fn moving_into_a_priority_directory_sets_the_flag() {
    let snapshot = priority_tree(1, false);
    let mut sources = SourceMap::build(&snapshot);

    let delta = apply_changes(
        vec![change(10, 2, "notes.txt", REASON_RENAME_NEW_NAME)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    )
    .segment
    .expect("delta");

    let row = delta.row(3).expect("row");
    assert_eq!(row.parent(), 2);
    assert!(row.flags().is_priority());
}

#[test]
fn moving_a_file_out_of_the_index_tombstones_it() {
    let snapshot = priority_tree(2, true);
    let mut sources = SourceMap::build(&snapshot);

    let outcome = apply_changes(
        vec![change(10, 999, "notes.txt", REASON_RENAME_NEW_NAME)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    let delta = outcome.segment.expect("tombstone delta");
    assert!(delta.row(3).expect("tombstone").is_dead());
    assert!(sources.row(10).is_none());
    assert!(!outcome.needs_rescan);
}

#[test]
fn created_hidden_and_system_directories_and_their_children_are_skipped() {
    let snapshot = snapshot_with_sources(&[(1, "C:", RowFlags::default().with_directory(true))]);
    let mut sources = SourceMap::build(&snapshot);

    let mut hidden = change(20, 1, "Secret", REASON_FILE_CREATE);
    hidden.is_dir = true;
    hidden.attributes = Attributes {
        hidden: true,
        system: false,
    };
    let mut system = change(21, 1, "Windows", REASON_FILE_CREATE);
    system.is_dir = true;
    system.attributes = Attributes {
        hidden: false,
        system: true,
    };
    let outcome = apply_changes(
        vec![
            change(10, 20, "inside.txt", REASON_FILE_CREATE),
            change(11, 21, "system.log", REASON_FILE_CREATE),
            hidden,
            system,
        ],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );

    assert!(outcome.segment.is_none());
    assert!(!outcome.needs_rescan);
    assert!(sources.row(20).is_none());
    assert!(sources.row(21).is_none());
    assert!(sources.row(10).is_none());
    assert!(sources.row(11).is_none());
}

#[test]
fn created_heavy_directory_is_pruned_and_its_children_are_skipped() {
    let snapshot = snapshot_with_sources(&[(1, "C:", RowFlags::default().with_directory(true))]);
    let mut sources = SourceMap::build(&snapshot);
    let mut modules = change(20, 1, "node_modules", REASON_FILE_CREATE);
    modules.is_dir = true;

    let outcome = apply_changes(
        vec![change(10, 20, "index.js", REASON_FILE_CREATE), modules],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    let delta = outcome.segment.expect("directory row");
    assert!(!outcome.needs_rescan);

    let row_id = sources.row(20).expect("directory source");
    assert!(sources.row(10).is_none());
    let row = delta.row(row_id).expect("directory row");
    assert_eq!(row.name(), "node_modules");
    assert!(row.flags().is_directory());
    assert!(row.flags().is_pruned());
}

#[test]
fn created_entry_under_an_existing_pruned_directory_is_skipped() {
    let snapshot = snapshot_with_sources(&[
        (1, "C:", RowFlags::default().with_directory(true)),
        (
            20,
            "node_modules",
            RowFlags::default().with_directory(true).with_pruned(true),
        ),
    ]);
    let mut sources = SourceMap::build(&snapshot);

    let outcome = apply_changes(
        vec![change(30, 20, "index.js", REASON_FILE_CREATE)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    assert!(outcome.segment.is_none());
    assert!(!outcome.needs_rescan);
    assert!(sources.row(30).is_none());
}

#[test]
fn entries_created_inside_a_priority_path_ignore_exclusions() {
    let mut builder = SegmentBuilder::new();
    let dir = RowFlags::default().with_directory(true);
    builder.push_sourced(1, 0, dir, "C:", "c:", 1);
    builder.push_sourced(2, 1, dir, "Users", "users", 2);
    builder.push_sourced(3, 2, dir, "me", "me", 3);
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    let mut sources = SourceMap::build(&snapshot);
    let prefixes = vec!["c:\\users\\me\\documents".to_owned()];

    let mut documents = change(30, 3, "Documents", REASON_FILE_CREATE);
    documents.is_dir = true;
    let mut modules = change(20, 30, "node_modules", REASON_FILE_CREATE);
    modules.is_dir = true;
    let delta = build_delta(
        vec![
            change(10, 20, "pagefile.sys", REASON_FILE_CREATE),
            modules,
            documents,
        ],
        &default_rules(),
        &prefixes,
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    let delta = delta.segment.expect("priority entries");

    let documents_row = sources.row(30).expect("Documents row");
    let modules_row = sources.row(20).expect("node_modules row");
    let file_row = sources.row(10).expect("file row");
    let row = delta.row(documents_row).expect("Documents");
    assert!(row.flags().is_directory());
    assert!(row.flags().is_priority());
    assert!(!row.flags().is_pruned());
    let row = delta.row(modules_row).expect("node_modules");
    assert!(row.flags().is_directory());
    assert!(row.flags().is_priority());
    assert!(!row.flags().is_pruned());
    let row = delta.row(file_row).expect("pagefile.sys");
    assert!(row.flags().is_priority());
    assert_eq!(row.parent(), modules_row);
}

#[test]
fn renaming_a_file_to_an_excluded_name_removes_the_row() {
    let snapshot = snapshot_with_sources(&[
        (1, "C:", RowFlags::default().with_directory(true)),
        (10, "old.txt", RowFlags::default()),
    ]);
    let mut sources = SourceMap::build(&snapshot);

    let outcome = apply_changes(
        vec![change(10, 1, "pagefile.sys", REASON_RENAME_NEW_NAME)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    let delta = outcome.segment.expect("tombstone delta");
    assert!(delta.row(2).expect("row").is_dead());
    assert!(sources.row(10).is_none());
    assert!(!outcome.needs_rescan);
}

#[test]
fn renaming_a_directory_to_a_hidden_name_tombstones_it_and_requests_a_rescan() {
    let snapshot = snapshot_with_sources(&[
        (1, "C:", RowFlags::default().with_directory(true)),
        (10, "src", RowFlags::default().with_directory(true)),
    ]);
    let mut sources = SourceMap::build(&snapshot);

    let outcome = apply_changes(
        vec![change(10, 1, ".hidden", REASON_RENAME_NEW_NAME)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    let delta = outcome.segment.expect("tombstone delta");
    assert!(delta.row(2).expect("row").is_dead());
    assert!(sources.row(10).is_none());
    assert!(outcome.needs_rescan);
}

#[test]
fn renaming_a_pruned_directory_to_a_normal_name_requests_a_rescan() {
    let snapshot = snapshot_with_sources(&[
        (1, "C:", RowFlags::default().with_directory(true)),
        (
            20,
            "node_modules",
            RowFlags::default().with_directory(true).with_pruned(true),
        ),
    ]);
    let mut sources = SourceMap::build(&snapshot);

    let outcome = apply_changes(
        vec![change(20, 1, "src", REASON_RENAME_NEW_NAME)],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    let delta = outcome.segment.expect("updated directory");
    let row = delta.row(2).expect("row");
    assert_eq!(row.name(), "src");
    assert!(row.flags().is_directory());
    assert!(!row.flags().is_pruned());
    assert!(outcome.needs_rescan);
}

#[test]
fn custom_exclusion_globs_apply_to_created_files() {
    let config = crate::rules::RulesConfig {
        exclude_globs: vec!["*.tmp".to_owned()],
        ..crate::rules::RulesConfig::default()
    };
    let rules = Rules::new(config).expect("rules build");
    let snapshot = snapshot_with_sources(&[(1, "C:", RowFlags::default().with_directory(true))]);
    let mut sources = SourceMap::build(&snapshot);

    let outcome = build_delta(
        vec![
            change(10, 1, "draft.tmp", REASON_FILE_CREATE),
            change(11, 1, "keep.txt", REASON_FILE_CREATE),
        ],
        &rules,
        &[],
        &mut sources,
        &snapshot,
        &ids_after(&snapshot),
        1,
    );
    let delta = outcome.segment.expect("kept file");
    assert!(sources.row(10).is_none());
    let kept = sources.row(11).expect("kept source");
    assert_eq!(delta.row(kept).expect("kept row").name(), "keep.txt");
    assert!(!outcome.needs_rescan);
}

#[cfg(windows)]
#[test]
#[ignore = "reads the USN journal; run from an elevated shell"]
fn live_journal_changes_apply_to_the_index() {
    use std::time::{Duration, Instant};

    use crate::index::cache::JournalState;
    use crate::index::mft_win::{file_reference, pack_source, query_journal, read_journal};
    use crate::index::usn::FileReference;

    struct TempDir(std::path::PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // Polls the journal until every needed name has been seen, returning
    // everything read
    fn poll(letter: char, position: &mut JournalState, needles: &[&str]) -> Vec<JournalChange> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut changes = Vec::new();
        while Instant::now() < deadline {
            let read = read_journal(letter, *position).expect("read the USN journal");
            position.next_usn = read.next_usn;
            changes.extend(read.changes);
            if needles
                .iter()
                .all(|needle| changes.iter().any(|change| change.name == *needle))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        changes
    }

    let dir = std::env::temp_dir().join(format!("discover-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let dir = TempDir(dir);
    let letter = dir
        .0
        .to_string_lossy()
        .chars()
        .next()
        .expect("drive letter");

    let mut position = query_journal(letter).expect("journal access (run elevated)");

    // The directory's real file reference is the source key the journal
    // names as the parent of entries created inside it
    let dir_ref = file_reference(&dir.0).expect("read the directory file reference");
    let dir_source = pack_source(letter, FileReference::new(dir_ref.low(), 0));

    // Baseline holding just the directory row
    let mut builder = SegmentBuilder::new();
    let name = dir
        .0
        .file_name()
        .expect("dir name")
        .to_string_lossy()
        .into_owned();
    builder.push_sourced(
        1,
        0,
        RowFlags::default().with_directory(true),
        &name,
        &name.to_lowercase(),
        dir_source,
    );
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    let mut sources = SourceMap::build(&snapshot);
    let ids = RowIds::new();
    ids.ensure_after(snapshot.max_key().expect("baseline key"));

    std::fs::write(dir.0.join("created.txt"), "").expect("create file");
    std::fs::write(dir.0.join("renamed-old.txt"), "").expect("create file");
    std::fs::rename(dir.0.join("renamed-old.txt"), dir.0.join("renamed-new.txt")).expect("rename");

    let changes = poll(letter, &mut position, &["created.txt", "renamed-new.txt"]);
    let delta = apply_changes(changes, &mut sources, &snapshot, &ids, 1)
        .segment
        .expect("delta");
    let mut merged = snapshot.clone();
    merged.push(Arc::new(delta));
    let names = merged.iter().map(|row| row.name()).collect::<Vec<_>>();

    assert!(
        names.contains(&"created.txt"),
        "missing created.txt: {names:?}"
    );
    assert!(
        names.contains(&"renamed-new.txt"),
        "missing renamed-new.txt: {names:?}"
    );
    assert!(
        !names.contains(&"renamed-old.txt"),
        "old name still present: {names:?}"
    );
}
