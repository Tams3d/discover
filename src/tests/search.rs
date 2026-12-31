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

fn names(index: &Snapshot, results: Vec<ScoredRow>) -> Vec<String> {
    results
        .into_iter()
        .filter_map(|scored| index.row(scored.id).map(|row| row.name().to_owned()))
        .collect()
}

#[test]
fn ranks_exact_stem_then_priority_prefix_then_prefix() {
    let index = snapshot(&[
        ("video.mp4", false),
        ("steam_api64.dll", false),
        ("Steam.exe", false),
        ("Steam Notes.txt", true),
    ]);

    let names = names(&index, search_snapshot(&index, "STEAM", 3, None));
    // Steam.exe is an exact stem match, which outranks a priority prefix
    assert_eq!(names, ["Steam.exe", "Steam Notes.txt", "steam_api64.dll"]);
}

#[test]
fn exact_names_rank_first() {
    let index = snapshot(&[("foo bar.txt", false), ("my foo.txt", true), ("foo", false)]);
    let names = names(&index, search_snapshot(&index, "foo", 3, None));

    // The exact name beats even a priority row
    assert_eq!(names.first().map(String::as_str), Some("foo"));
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

#[test]
fn short_non_ascii_queries_use_character_length() {
    let index = snapshot(&[("a é", false)]);

    // "é" is two bytes but one character, so only a prefix or exact hit is allowed
    assert!(search_snapshot(&index, "é", 8, None).is_empty());
}

#[test]
fn duplicate_tokens_are_removed_everywhere() {
    let tokens = Tokens::new("foo bar foo");

    let sequence = tokens
        .sequence()
        .iter()
        .map(Token::as_str)
        .collect::<Vec<_>>();
    assert_eq!(sequence, ["foo", "bar"]);
    assert_eq!(tokens.ordered.len(), 2);
}

/// Straightforward single-threaded implementation used as the oracle
fn naive_reference(snapshot: &Snapshot, query: &str, limit: usize) -> Vec<ScoredRow> {
    let tokens = Tokens::new(query);
    if tokens.is_empty() || limit == 0 {
        return Vec::new();
    }

    let mut candidates = snapshot
        .iter()
        .filter_map(|row| naive_match(&row, &tokens).map(|score| (score, row.id())))
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    candidates.truncate(limit);
    candidates
        .into_iter()
        .map(|(score, id)| ScoredRow { id, score })
        .collect()
}

fn naive_match(row: &RowRef<'_>, tokens: &Tokens) -> Option<f32> {
    let name = row.name_lower_bytes();
    let orig = row.name_bytes();

    let (tier, hit) = if tokens.sequence().len() == 1 {
        let token = tokens.anchor();
        let (tier, hit) = naive_sequence(name, orig, token.as_bytes())?;
        if !tier.is_allowed(token.char_len()) {
            return None;
        }
        (tier, hit)
    } else {
        match naive_whole(name, orig, tokens.normalized()) {
            Some((tier, hit)) if tier.is_allowed(tokens.text_chars()) => (tier, hit),
            _ => naive_tokens(name, orig, tokens)?,
        }
    };

    let kind = if row.flags().is_directory() {
        Kind::Folder
    } else {
        Kind::File
    };
    let features = Features {
        priority_dir: row.flags().is_priority(),
        name_len: name.len(),
        hit_pos: hit,
        ..Features::default()
    };
    Some(ranking::score(tier, kind, &features))
}

fn naive_sequence(name: &[u8], orig: &[u8], needle: &[u8]) -> Option<(Tier, usize)> {
    let text = std::str::from_utf8(name).ok()?;
    let needle_text = std::str::from_utf8(needle).ok()?;
    if let Some(hit) = text.find(needle_text) {
        return Some((ranking::classify(name, orig, hit, needle.len()), hit));
    }
    if !name.contains(&b' ') {
        return None;
    }
    let compact = name
        .iter()
        .copied()
        .filter(|byte| *byte != b' ')
        .collect::<Vec<_>>();
    let hit = std::str::from_utf8(&compact).ok()?.find(needle_text)?;
    Some((ranking::classify(&compact, orig, hit, needle.len()), hit))
}

fn naive_whole(name: &[u8], orig: &[u8], query: &[u8]) -> Option<(Tier, usize)> {
    if query.is_empty() {
        return None;
    }
    let text = std::str::from_utf8(name).ok()?;
    let query_text = std::str::from_utf8(query).ok()?;
    if let Some(hit) = text.find(query_text) {
        return Some((ranking::classify(name, orig, hit, query.len()), hit));
    }
    if !name.iter().any(|byte| ranking::is_sep(*byte)) {
        return None;
    }
    // Separators collapse into a single space, matching the engine
    let mut normalized = Vec::with_capacity(name.len());
    let mut after_separator = false;
    for &byte in name {
        if ranking::is_sep(byte) {
            if !after_separator {
                normalized.push(b' ');
                after_separator = true;
            }
        } else {
            normalized.push(byte);
            after_separator = false;
        }
    }
    let hit = std::str::from_utf8(&normalized).ok()?.find(query_text)?;
    Some((ranking::classify(&normalized, orig, hit, query.len()), hit))
}

fn naive_tokens(name: &[u8], orig: &[u8], tokens: &Tokens) -> Option<(Tier, usize)> {
    let text = std::str::from_utf8(name).ok()?;
    let mut worst = Tier::Exact;
    let mut first_hit = usize::MAX;
    let mut previous_end: Option<usize> = None;
    let mut ordered = true;
    let mut adjacent = true;

    for token in tokens.sequence() {
        let hit = text.find(token.as_str())?;
        let tier = ranking::classify(name, orig, hit, token.len());
        if !tier.is_allowed(token.char_len()) {
            return None;
        }
        worst = worst.max(tier);
        first_hit = first_hit.min(hit);
        if let Some(end) = previous_end {
            if hit < end {
                ordered = false;
            } else if hit != end {
                adjacent = false;
            }
        }
        previous_end = Some(hit + token.len());
    }

    let tier = if adjacent && ordered {
        worst.lift()
    } else if ordered {
        worst.max(Tier::MultiOrdered)
    } else {
        worst.max(Tier::MultiAny)
    };
    Some((tier, first_hit))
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
