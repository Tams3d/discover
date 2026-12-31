//! Query engine over the in-memory index
//!
//! The snapshot is scanned in parallel chunks on a dedicated thread pool. Each
//! work item keeps its own bounded top-k, and the partial heaps are merged
//! into the final result set. Ranking comes from `ranking`: the match tier
//! first, then item signals.

use std::collections::{BinaryHeap, HashSet};
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use memchr::memmem;
use rayon::prelude::*;

use crate::index::{RowId, RowRef, Segment, Snapshot};
use crate::ranking::{self, Features, Kind, Tier};

/// Rows scanned between cancellation checks inside a chunk
const CANCEL_INTERVAL: usize = 4_096;
/// Rows per parallel work item
const CHUNK: usize = 16_384;

/// A matching row and its ranking score
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScoredRow {
    /// Global row id
    pub id: RowId,
    /// Ranking score, higher is better
    pub score: f32,
}

/// One ranked candidate; ordered worst first so the heap's max is evictable
#[derive(Clone, Copy, Debug)]
struct Candidate {
    score: f32,
    id: RowId,
}

impl PartialEq for Candidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Candidate {}

impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reversed score, then the row id for a deterministic order
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| self.id.cmp(&other.id))
    }
}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Scans `snapshot` and returns the best matching rows, best first
pub fn search_snapshot(
    snapshot: &Snapshot,
    query: &str,
    limit: usize,
    cancel: Option<(&AtomicU64, u64)>,
) -> Vec<ScoredRow> {
    let tokens = Tokens::new(query);
    if tokens.is_empty() || limit == 0 {
        return Vec::new();
    }

    let mut best: BinaryHeap<Candidate> = BinaryHeap::with_capacity(limit + 1);
    if snapshot.has_deltas() {
        // Deltas override base rows, so the merged view is scanned sequentially
        merge(
            &mut best,
            scan_rows(snapshot.iter(), &tokens, cancel, limit),
            limit,
        );
    } else {
        let work = work_items(snapshot);
        match pool() {
            // Dispatching one chunk to a pool costs more than scanning it
            Some(pool) if work.len() > 1 => {
                let partials = pool.install(|| {
                    work.par_iter()
                        .map(|&(segment, start, end)| {
                            scan_range(segment, start..end, &tokens, cancel, limit)
                        })
                        .collect::<Vec<_>>()
                });
                for partial in partials {
                    merge(&mut best, partial, limit);
                }
            }
            _ => {
                for (segment, start, end) in work {
                    merge(
                        &mut best,
                        scan_range(segment, start..end, &tokens, cancel, limit),
                        limit,
                    );
                }
            }
        }
    }

    best.into_sorted_vec()
        .into_iter()
        .map(|candidate| ScoredRow {
            id: candidate.id,
            score: candidate.score,
        })
        .collect()
}

/// Dedicated pool: every core but one, with a floor of two threads
fn pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(4, |count| count.get());
        let threads = cores.saturating_sub(1).max(2);
        match rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|worker| format!("{}-search-{worker}", crate::identity::APP_SLUG))
            .build()
        {
            Ok(pool) => Some(pool),
            Err(err) => {
                tracing::error!(%err, "failed to create the search thread pool; scanning inline");
                None
            }
        }
    })
    .as_ref()
}

fn work_items(snapshot: &Snapshot) -> Vec<(&Segment, usize, usize)> {
    let mut items = Vec::new();
    for segment in snapshot.segments() {
        let mut start = 0;
        while start < segment.len() {
            let end = (start + CHUNK).min(segment.len());
            items.push((segment.as_ref(), start, end));
            start = end;
        }
    }
    items
}

/// Matches one row and scores it
fn match_row(row: RowRef<'_>, tokens: &Tokens, scratch: &mut Vec<u8>) -> Option<Candidate> {
    let name = row.name_lower_bytes();
    let orig = row.name_bytes();

    let (tier, hit) = if tokens.sequence().len() == 1 {
        let token = tokens.anchor();
        let (tier, hit) = match_sequence(name, orig, token.as_bytes(), scratch)?;
        if !tier.is_allowed(token.char_len()) {
            return None;
        }
        (tier, hit)
    } else {
        match match_whole(name, orig, tokens.normalized(), scratch) {
            Some((tier, hit)) if tier.is_allowed(tokens.text_chars()) => (tier, hit),
            _ => match_tokens(name, orig, tokens)?,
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
    Some(Candidate {
        score: ranking::score(tier, kind, &features),
        id: row.id(),
    })
}

/// Matches one needle anywhere in the name, retrying without spaces
fn match_sequence(
    name: &[u8],
    orig: &[u8],
    needle: &[u8],
    scratch: &mut Vec<u8>,
) -> Option<(Tier, usize)> {
    if let Some(hit) = memmem::find(name, needle) {
        return Some((ranking::classify(name, orig, hit, needle.len()), hit));
    }
    // "myvideos" also matches "my videos"
    if !name.contains(&b' ') {
        return None;
    }
    compact_into(scratch, name);
    let hit = memmem::find(scratch, needle)?;
    Some((ranking::classify(scratch, orig, hit, needle.len()), hit))
}

/// Tries the whole query with separators normalised to spaces
fn match_whole(
    name: &[u8],
    orig: &[u8],
    query: &[u8],
    scratch: &mut Vec<u8>,
) -> Option<(Tier, usize)> {
    if query.is_empty() {
        return None;
    }
    if let Some(hit) = memmem::find(name, query) {
        return Some((ranking::classify(name, orig, hit, query.len()), hit));
    }
    if !name.iter().any(|byte| ranking::is_sep(*byte)) {
        return None;
    }
    normalize_into(scratch, name);
    let hit = memmem::find(scratch, query)?;
    Some((ranking::classify(scratch, orig, hit, query.len()), hit))
}

/// Matches every token anywhere in the name, in any order
fn match_tokens(name: &[u8], orig: &[u8], tokens: &Tokens) -> Option<(Tier, usize)> {
    // Reject with the longest token first: it is the best cheap proxy for
    // the rarest one, so most non-matching rows stop after one search
    for token in &tokens.ordered {
        memmem::find(name, token.as_bytes())?;
    }

    let mut worst = Tier::Exact;
    let mut first_hit = usize::MAX;
    let mut previous_end: Option<usize> = None;
    let mut ordered = true;
    let mut adjacent = true;

    for token in tokens.sequence() {
        let hit = memmem::find(name, token.as_bytes())?;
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

/// Bounded top-k over any row iterator
fn scan_rows<'a>(
    rows: impl Iterator<Item = RowRef<'a>>,
    tokens: &Tokens,
    cancel: Option<(&AtomicU64, u64)>,
    limit: usize,
) -> Vec<Candidate> {
    let mut scratch = Vec::new();
    let mut best: BinaryHeap<Candidate> = BinaryHeap::with_capacity(limit + 1);

    for (position, row) in rows.enumerate() {
        if position % CANCEL_INTERVAL == 0 && is_cancelled(cancel) {
            break;
        }
        if let Some(candidate) = match_row(row, tokens, &mut scratch) {
            best.push(candidate);
            if best.len() > limit {
                best.pop();
            }
        }
    }

    best.into_vec()
}

/// Top-k for one chunk of a segment
fn scan_range(
    segment: &Segment,
    range: Range<usize>,
    tokens: &Tokens,
    cancel: Option<(&AtomicU64, u64)>,
    limit: usize,
) -> Vec<Candidate> {
    if is_cancelled(cancel) {
        return Vec::new();
    }
    scan_rows(
        range.map(|local| segment.row_at(local)),
        tokens,
        cancel,
        limit,
    )
}

fn merge(best: &mut BinaryHeap<Candidate>, partial: Vec<Candidate>, limit: usize) {
    for candidate in partial {
        best.push(candidate);
        if best.len() > limit {
            best.pop();
        }
    }
}

fn compact_into(target: &mut Vec<u8>, name: &[u8]) {
    target.clear();
    target.extend(name.iter().copied().filter(|byte| *byte != b' '));
}

fn normalize_into(target: &mut Vec<u8>, name: &[u8]) {
    target.clear();
    let mut after_separator = false;
    for &byte in name {
        if ranking::is_sep(byte) {
            if !after_separator {
                target.push(b' ');
                after_separator = true;
            }
        } else {
            target.push(byte);
            after_separator = false;
        }
    }
}

fn is_cancelled(cancel: Option<(&AtomicU64, u64)>) -> bool {
    let Some((generation, expected)) = cancel else {
        return false;
    };
    generation.load(Ordering::Relaxed) != expected
}

/// One lowercased query token with lengths precomputed for the scan
#[derive(Clone, Debug)]
struct Token {
    text: String,
    chars: usize,
}

impl Token {
    fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            chars: text.chars().count(),
        }
    }

    #[cfg(test)]
    fn as_str(&self) -> &str {
        &self.text
    }

    fn as_bytes(&self) -> &[u8] {
        self.text.as_bytes()
    }

    fn len(&self) -> usize {
        self.text.len()
    }

    fn char_len(&self) -> usize {
        self.chars
    }
}

/// Query tokens in both typed order and longest-first order
///
/// The longest token is the best available proxy for the rarest one, so it is
/// used as the anchor that rejects most rows with a single `memmem` search.
struct Tokens {
    /// Query with every separator collapsed to a space
    normalized: Vec<u8>,
    /// Character count of the trimmed, lowercased query as typed
    text_chars: usize,
    /// Tokens in typed order, without duplicates
    sequence: Vec<Token>,
    /// Tokens sorted longest first
    ordered: Vec<Token>,
}

impl Tokens {
    fn new(query: &str) -> Self {
        let text = query.trim().to_lowercase();
        let text_chars = text.chars().count();
        let mut seen = HashSet::new();
        let sequence = text
            .split_whitespace()
            .filter(|token| seen.insert(*token))
            .map(Token::new)
            .collect::<Vec<_>>();
        let mut ordered = sequence.clone();
        ordered.sort_by_key(|token| std::cmp::Reverse(token.len()));

        let mut normalized = Vec::new();
        normalize_into(&mut normalized, text.as_bytes());

        Self {
            normalized,
            text_chars,
            sequence,
            ordered,
        }
    }

    fn normalized(&self) -> &[u8] {
        &self.normalized
    }

    fn text_chars(&self) -> usize {
        self.text_chars
    }

    fn is_empty(&self) -> bool {
        self.ordered.is_empty()
    }

    fn anchor(&self) -> &Token {
        &self.ordered[0]
    }

    fn sequence(&self) -> &[Token] {
        &self.sequence
    }
}

#[cfg(test)]
#[path = "tests/search.rs"]
mod tests;
