use super::*;
use crate::index::build::{RawRow, build_segment};
use crate::rules::{Attributes, Rules, RulesConfig};

fn rules() -> Rules {
    Rules::new(RulesConfig::default()).expect("default rules build")
}

fn row(key: u128, parent: u128, name: &str, is_dir: bool) -> RawRow {
    RawRow {
        key,
        parent,
        name: name.to_owned(),
        is_dir,
        attributes: Attributes::default(),
    }
}

fn snapshot_of(rows: Vec<RawRow>, prefixes: &[String]) -> Snapshot {
    let ids = RowIds::new();
    let segment = build_segment(&rules(), prefixes, &ids, rows);
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(segment));
    snapshot
}

fn find<'a>(snapshot: &'a Snapshot, name: &str) -> RowRef<'a> {
    snapshot
        .iter()
        .find(|row| row.name() == name)
        .expect("row is present")
}

#[test]
fn resolves_three_levels_and_the_root() {
    let snapshot = snapshot_of(
        vec![
            row(1, 0, "C:", true),
            row(2, 1, "Users", true),
            row(3, 2, "me", true),
            row(4, 3, "file.txt", false),
        ],
        &[],
    );

    assert_eq!(snapshot.path(1).as_deref(), Some("C:\\"));
    let file = find(&snapshot, "file.txt");
    assert_eq!(file.parent(), find(&snapshot, "me").id());
    assert_eq!(
        snapshot.path(file.id()).as_deref(),
        Some("C:\\Users\\me\\file.txt")
    );
}

#[test]
fn overlapping_segment_ranges_still_resolve() {
    // Concurrent scan roots can interleave row ids, so segments may overlap
    let mut first = SegmentBuilder::new();
    first.push(1, 0, RowFlags::default(), "a1", "a1");
    first.push(3, 0, RowFlags::default(), "a3", "a3");
    first.push(5, 0, RowFlags::default(), "a5", "a5");
    let mut second = SegmentBuilder::new();
    second.push(2, 0, RowFlags::default(), "b2", "b2");
    second.push(4, 0, RowFlags::default(), "b4", "b4");

    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(first.finish()));
    snapshot.push(Arc::new(second.finish()));

    // 3 sits inside both ranges and belongs to the first segment
    assert_eq!(snapshot.row(3).expect("row 3").name(), "a3");
    assert_eq!(snapshot.row(4).expect("row 4").name(), "b4");
    assert!(snapshot.row(6).is_none());
}

#[test]
fn missing_parent_becomes_a_root() {
    let snapshot = snapshot_of(vec![row(9, 1234, "orphan.txt", false)], &[]);
    let orphan = find(&snapshot, "orphan.txt");
    assert_eq!(orphan.parent(), 0);
    assert_eq!(snapshot.path(orphan.id()).as_deref(), Some("orphan.txt"));
}

#[test]
fn parent_cycle_does_not_hang() {
    // Build the cycle directly; the tree builder breaks cycles while indexing
    let mut builder = SegmentBuilder::new();
    builder.push(1, 2, RowFlags::default().with_directory(true), "a", "a");
    builder.push(2, 1, RowFlags::default().with_directory(true), "b", "b");
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    assert_eq!(snapshot.len(), 2);
    let a = find(&snapshot, "a");
    assert!(snapshot.path(a.id()).is_none());
    assert!(snapshot.path(2).is_none());
}

#[test]
fn prunes_subtrees_but_keeps_the_directory_row() {
    let snapshot = snapshot_of(
        vec![
            row(1, 0, "C:", true),
            row(2, 1, "project", true),
            row(3, 2, "node_modules", true),
            row(4, 3, "package.json", false),
            row(5, 2, "main.rs", false),
        ],
        &[],
    );

    assert!(find(&snapshot, "node_modules").flags().is_directory());
    assert!(snapshot.iter().all(|row| row.name() != "package.json"));
    assert!(snapshot.iter().any(|row| row.name() == "main.rs"));
}

#[test]
fn drops_ntfs_metadata_at_the_volume_root() {
    let snapshot = snapshot_of(
        vec![
            row(1, 0, "C:", true),
            row(2, 1, "$MFT", false),
            row(3, 1, "$Extend", true),
            row(4, 1, "Users", true),
        ],
        &[],
    );

    let names = snapshot.iter().map(|row| row.name()).collect::<Vec<_>>();
    assert!(!names.contains(&"$MFT"));
    assert!(!names.contains(&"$Extend"));
    assert!(names.contains(&"Users"));
}

#[test]
fn excludes_by_full_path_and_keeps_the_directory_row() {
    let snapshot = snapshot_of(
        vec![
            row(1, 0, "C:", true),
            row(2, 1, "Windows", true),
            row(3, 2, "WinSxS", true),
            row(4, 3, "foo.dll", false),
            row(5, 2, "System32", true),
        ],
        &[],
    );

    assert!(snapshot.iter().any(|row| row.name() == "WinSxS"));
    assert!(snapshot.iter().all(|row| row.name() != "foo.dll"));
    assert!(snapshot.iter().any(|row| row.name() == "System32"));
}

#[test]
fn priority_flag_inherits_down_the_tree() {
    let prefixes = vec!["c:\\users\\me\\documents".to_owned()];
    let snapshot = snapshot_of(
        vec![
            row(1, 0, "C:", true),
            row(2, 1, "Users", true),
            row(3, 2, "me", true),
            row(4, 3, "Documents", true),
            row(5, 4, "notes.txt", false),
            row(6, 3, "Downloads", true),
            row(7, 6, "setup.exe", false),
        ],
        &prefixes,
    );

    assert!(find(&snapshot, "Documents").flags().is_priority());
    assert!(find(&snapshot, "notes.txt").flags().is_priority());
    assert!(!find(&snapshot, "setup.exe").flags().is_priority());
}

#[test]
fn deltas_override_and_tombstone_rows() {
    let index = Index::new();
    let mut base = SegmentBuilder::new();
    base.push(1, 0, RowFlags::default(), "C:", "c:");
    base.push(2, 1, RowFlags::default().with_directory(true), "old", "old");
    base.push(3, 2, RowFlags::default(), "child.txt", "child.txt");
    index.publish(base.finish());

    let mut delta = SegmentBuilder::new();
    delta.push(
        2,
        1,
        RowFlags::default().with_directory(true),
        "renamed",
        "renamed",
    );
    delta.push_tombstone(3);
    index.apply_delta(delta.finish_delta(1));

    let snapshot = index.load_full();
    assert!(snapshot.has_deltas());
    assert_eq!(snapshot.row(2).expect("renamed row").name(), "renamed");
    assert!(snapshot.row(3).is_none());
    // Paths resolve the renamed parent through the delta
    assert_eq!(snapshot.path(2).as_deref(), Some("C:\\renamed"));

    let names = snapshot.iter().map(|row| row.name()).collect::<Vec<_>>();
    assert!(names.contains(&"renamed"));
    assert!(!names.contains(&"old"));
    assert!(!names.contains(&"child.txt"));
}

#[test]
fn compaction_preserves_the_live_view() {
    let index = Index::new();
    let mut base = SegmentBuilder::new();
    base.push(1, 0, RowFlags::default(), "C:", "c:");
    base.push(2, 1, RowFlags::default(), "keep.txt", "keep.txt");
    base.push(3, 1, RowFlags::default(), "drop.txt", "drop.txt");
    index.publish(base.finish());

    let mut delta = SegmentBuilder::new();
    delta.push(2, 1, RowFlags::default(), "renamed.txt", "renamed.txt");
    delta.push_tombstone(3);
    index.apply_delta(delta.finish_delta(1));
    assert!(index.needs_compaction() || !index.load_full().has_deltas());

    index.compact();
    let snapshot = index.load_full();
    assert!(!snapshot.has_deltas());
    assert_eq!(snapshot.row(2).expect("row").name(), "renamed.txt");
    assert!(snapshot.row(3).is_none());
    assert_eq!(snapshot.len(), 2);
}

#[test]
fn walker_indexes_a_real_directory_end_to_end() {
    let dir = std::env::temp_dir().join(format!("discover-walk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).expect("create sub");
    std::fs::write(dir.join("sub").join("hello.txt"), "").expect("write file");
    std::fs::create_dir_all(dir.join("node_modules").join("pkg")).expect("create modules");
    std::fs::write(dir.join("node_modules").join("pkg").join("index.js"), "").expect("write js");

    let index = Arc::new(Index::new());
    walk::scan_root(&dir, false, &rules(), &[], &index);
    let snapshot = index.load_full();

    let names = snapshot.iter().map(|row| row.name()).collect::<Vec<_>>();
    assert!(names.contains(&"hello.txt"));
    // Pruned directories keep their row, their contents do not
    assert!(names.contains(&"node_modules"));
    assert!(!names.contains(&"index.js"));

    let file = snapshot
        .iter()
        .find(|row| row.name() == "hello.txt")
        .expect("file indexed");
    let path = snapshot.path(file.id()).expect("path resolves");
    assert!(path.ends_with("sub\\hello.txt"), "unexpected path: {path}");

    let hits = crate::search::search_snapshot(&snapshot, "hello", 8, None);
    assert!(!hits.is_empty());

    std::fs::remove_dir_all(&dir).expect("clean temp dir");
}

#[test]
#[ignore = "allocates a 5M-row index; run manually for the memory budget"]
fn five_million_rows_fit_the_memory_budget() {
    let mut builder = SegmentBuilder::new();
    for i in 0..5_000_000u64 {
        let name = format!("f{i}.txt");
        builder.push(i + 1, 0, RowFlags::default(), &name, &name.to_lowercase());
    }
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));

    let bytes = snapshot.heap_size();
    println!("5M-row index heap: {} MB", bytes / (1024 * 1024));
    assert!(bytes < 400 * 1024 * 1024);
}

#[test]
fn walker_indexes_a_junctioned_directory_once() {
    let dir = std::env::temp_dir().join(format!("discover-junction-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let real = dir.join("real");
    let link = dir.join("link");
    std::fs::create_dir_all(&real).expect("create real dir");
    std::fs::write(real.join("hello.txt"), "").expect("write file");

    let created = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&real)
        .status();
    if !created.is_ok_and(|status| status.success()) {
        // Junctions are unavailable in this environment; nothing to assert
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    let index = Arc::new(Index::new());
    walk::scan_root(&dir, false, &rules(), &[], &index);
    let snapshot = index.load_full();
    let occurrences = snapshot
        .iter()
        .filter(|row| row.name() == "hello.txt")
        .count();
    assert_eq!(occurrences, 1, "junction content must not be indexed twice");
    let link_row = snapshot
        .iter()
        .find(|row| row.name() == "link")
        .expect("junction keeps a row");
    assert!(link_row.flags().is_directory());

    let _ = std::fs::remove_dir(&link);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rescan_requests_are_coalesced_and_manual_wins() {
    let index = Index::new();
    index.request_background_rescan();
    index.request_background_rescan();
    assert_eq!(index.wait_rescan(), Some(RescanRequest::Background));
    // The duplicate background request was coalesced into the one wake-up
    assert!(index.rescan_wake.1.try_recv().is_err());

    index.request_background_rescan();
    index.request_rescan();
    assert_eq!(index.wait_rescan(), Some(RescanRequest::Manual));

    index.request_rescan();
    index.request_background_rescan();
    assert_eq!(index.wait_rescan(), Some(RescanRequest::Manual));
}

#[test]
fn snapshot_and_rules_hash_are_published_together() {
    let index = Index::new();
    assert_eq!(index.snapshot_and_rules_hash().1, 0);

    index.set_rules_hash(7);
    assert_eq!(index.snapshot_and_rules_hash().1, 7);

    let mut builder = SegmentBuilder::new();
    builder.push(1, 0, RowFlags::default(), "a", "a");
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    index.replace_with_rules_hash(snapshot, 11);

    let (snapshot, hash) = index.snapshot_and_rules_hash();
    assert_eq!(hash, 11);
    assert_eq!(snapshot.row(1).expect("row").name(), "a");
}

#[test]
fn stale_generation_delta_and_compaction_are_rejected() {
    let index = Index::new();
    let mut builder = SegmentBuilder::new();
    builder.push(1, 0, RowFlags::default(), "a", "a");
    index.publish(builder.finish());
    let (_, expected) = index.snapshot_and_generation();

    let mut replacement = SegmentBuilder::new();
    replacement.push(1, 0, RowFlags::default(), "replacement", "replacement");
    index.replace({
        let mut snapshot = Snapshot::default();
        snapshot.push(Arc::new(replacement.finish()));
        snapshot
    });
    let current = index.generation();
    assert_ne!(expected, current);

    let mut called = false;
    let outcome = index.apply_delta_for_generation(expected, |_, _| {
        called = true;
        None
    });
    assert_eq!(outcome, DeltaApply::Stale(current));
    assert!(!called, "stale closures must not run");
    assert_eq!(index.load_full().row(1).expect("row").name(), "replacement");

    for _ in 0..8 {
        let mut delta = SegmentBuilder::new();
        delta.push(1, 0, RowFlags::default(), "replacement", "replacement");
        index.apply_delta(delta.finish_delta(index.next_epoch()));
    }
    assert_eq!(
        index.compact_for_generation(expected),
        Err(index.generation())
    );
}

#[test]
fn compacted_merges_overlapping_base_segments() {
    let mut first = SegmentBuilder::new();
    first.push(1, 0, RowFlags::default(), "a", "a");
    first.push(3, 0, RowFlags::default(), "old", "old");
    let mut second = SegmentBuilder::new();
    second.push(2, 0, RowFlags::default(), "b", "b");
    second.push(4, 0, RowFlags::default(), "d", "d");

    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(first.finish()));
    snapshot.push(Arc::new(second.finish()));

    let mut delta = SegmentBuilder::new();
    delta.push(3, 0, RowFlags::default(), "renamed", "renamed");
    delta.push_tombstone(2);
    snapshot.push(Arc::new(delta.finish_delta(1)));

    let compacted = snapshot.compacted();
    assert!(!compacted.has_deltas());
    assert_eq!(compacted.len(), 3);
    let keys: Vec<_> = compacted.iter().map(|row| row.id()).collect();
    assert_eq!(keys, vec![1, 3, 4]);
    assert_eq!(compacted.row(3).expect("row").name(), "renamed");
    assert!(compacted.row(2).is_none());
}

#[test]
fn cycle_snapshot_path_rejects_missing_parents() {
    let mut builder = SegmentBuilder::new();
    builder.push(1, 99, RowFlags::default(), "orphan.txt", "orphan.txt");
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    assert!(snapshot.path(1).is_none());
}

#[test]
fn priority_directories_are_never_excluded() {
    let prefixes = vec!["c:\\users\\me\\documents".to_owned()];
    let snapshot = snapshot_of(
        vec![
            row(1, 0, "C:", true),
            row(2, 1, "Users", true),
            row(3, 2, "me", true),
            row(4, 3, "Documents", true),
            row(5, 4, "node_modules", true),
            row(6, 5, "keep.js", false),
        ],
        &prefixes,
    );

    assert!(snapshot.iter().any(|row| row.name() == "node_modules"));
    assert!(snapshot.iter().any(|row| row.name() == "keep.js"));
}
