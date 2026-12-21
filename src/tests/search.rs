use std::sync::Arc;

use super::*;
use crate::index::{RowFlags, SegmentBuilder};

fn snapshot(rows: &[(&str, bool)]) -> Snapshot {
    let mut builder = SegmentBuilder::new();
    for (position, (name, priority)) in rows.iter().enumerate() {
        builder.push(
            (position + 1) as RowId,
            0,
            RowFlags::default().with_priority(*priority),
            name,
            &name.to_lowercase(),
        );
    }
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    snapshot
}

#[test]
fn ranks_priority_then_prefix_then_substring() {
    let index = snapshot(&[
        ("video.mp4", false),
        ("steam_api64.dll", false),
        ("Steam.exe", false),
        ("Steam Notes.txt", true),
    ]);

    let ids = search_snapshot(&index, "STEAM", 3, None);
    let names = ids
        .into_iter()
        .filter_map(|id| index.row(id).map(|row| row.name().to_owned()))
        .collect::<Vec<_>>();
    assert_eq!(names, ["Steam Notes.txt", "Steam.exe", "steam_api64.dll"]);
}

#[test]
fn respects_the_limit_and_ignores_empty_queries() {
    let index = snapshot(&[("alpha.txt", false), ("beta.txt", false)]);
    assert_eq!(search_snapshot(&index, "txt", 1, None).len(), 1);
    assert!(search_snapshot(&index, "   ", 8, None).is_empty());
}
