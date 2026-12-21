use std::sync::Arc;

use proptest::prelude::*;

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
fn matches_across_spaces_in_names() {
    let index = snapshot(&[("My Videos", false), ("MyDocuments", false)]);

    // Query without the space still matches the spaced name
    assert_eq!(search_snapshot(&index, "myvideos", 8, None).len(), 1);
    // Spaced query matches the unspaced name through its tokens
    assert_eq!(search_snapshot(&index, "my documents", 8, None).len(), 1);
}

#[test]
fn respects_the_limit_and_ignores_empty_queries() {
    let index = snapshot(&[("alpha.txt", false), ("beta.txt", false)]);
    assert_eq!(search_snapshot(&index, "txt", 1, None).len(), 1);
    assert!(search_snapshot(&index, "   ", 8, None).is_empty());
}

#[test]
fn stale_generation_cancels_the_scan() {
    use std::sync::atomic::AtomicU64;

    let index = snapshot(&[("alpha.txt", false), ("beta.txt", false)]);
    let generation = AtomicU64::new(2);

    // The scan started at generation 1 and has been superseded
    assert!(search_snapshot(&index, "txt", 8, Some((&generation, 1))).is_empty());
    // The current generation still produces results
    assert!(!search_snapshot(&index, "txt", 8, Some((&generation, 2))).is_empty());
}

/// Straightforward single-threaded implementation used as the oracle
fn naive_reference(snapshot: &Snapshot, query: &str, limit: usize) -> Vec<RowId> {
    let tokens = Tokens::new(query);
    if tokens.is_empty() || limit == 0 {
        return Vec::new();
    }
    let mut candidates = snapshot
        .iter()
        .filter_map(|row| {
            let name = row.name_lower();
            let offset = name.find(tokens.anchor())?;
            if !tokens.ordered()[1..]
                .iter()
                .all(|token| name.contains(token.as_str()))
            {
                return None;
            }
            let tier = if row.flags().is_priority() {
                0
            } else if offset == 0 {
                1
            } else {
                2
            };
            Some((tier, name.len(), row.id()))
        })
        .collect::<Vec<_>>();
    candidates.sort_unstable();
    candidates.truncate(limit);
    candidates.into_iter().map(|(_, _, id)| id).collect()
}

proptest! {
    #[test]
    fn engine_matches_the_naive_reference(
        rows in prop::collection::vec(
            (
                prop::collection::vec(
                    prop_oneof![
                        prop::char::range('a', 'z'),
                        prop::char::range('0', '9'),
                        Just('.'),
                        Just('_'),
                    ],
                    1..10,
                ),
                any::<bool>(),
            ),
            0..40,
        ),
        query in prop::collection::vec(
            prop_oneof![
                prop::char::range('a', 'z'),
                prop::char::range('0', '9'),
                Just('.'),
                Just(' '),
            ],
            0..6,
        ),
        limit in 1usize..6,
    ) {
        let mut builder = SegmentBuilder::new();
        for (position, (name, priority)) in rows.iter().enumerate() {
            let name: String = name.iter().collect();
            builder.push(
                (position + 1) as RowId,
                0,
                RowFlags::default().with_priority(*priority),
                &name,
                &name.to_lowercase(),
            );
        }
        let mut snapshot = Snapshot::default();
        snapshot.push(Arc::new(builder.finish()));

        let query: String = query.iter().collect();
        let engine = search_snapshot(&snapshot, &query, limit, None);
        let naive = naive_reference(&snapshot, &query, limit);
        prop_assert_eq!(engine, naive);
    }
}
