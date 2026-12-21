//! Query engine over the in-memory index
//!
//! The snapshot is scanned in parallel chunks on a dedicated thread pool. Each
//! work item keeps its own bounded top-k, and the partial heaps are merged
//! into the final result set. Multi-word queries match every token anywhere
//! in the name, in any order

use std::collections::BinaryHeap;
use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use memchr::memmem;
use rayon::prelude::*;

use crate::index::{RowId, RowRef, Segment, Snapshot};

/// Rows scanned between cancellation checks inside a chunk
const CANCEL_INTERVAL: usize = 4_096;
/// Rows per parallel work item
const CHUNK: usize = 16_384;

/// `(tier, name length, row id)`, smaller is better
type Candidate = (u8, usize, RowId);

/// Scans `snapshot` and returns the best matching row ids, best first
pub fn search_snapshot(
    snapshot: &Snapshot,
    query: &str,
    limit: usize,
    cancel: Option<(&AtomicU64, u64)>,
) -> Vec<RowId> {
    let tokens = Tokens::new(query);
    if tokens.is_empty() || limit == 0 {
        return Vec::new();
    }

    // Deltas override base rows, so the merged view is scanned sequentially
    if snapshot.has_deltas() {
        let mut results = scan_rows(snapshot.iter(), &tokens, cancel, limit);
        results.sort_unstable();
        return results.into_iter().map(|(_, _, id)| id).collect();
    }

    let mut best: BinaryHeap<Candidate> = BinaryHeap::with_capacity(limit + 1);
    match pool() {
        Some(pool) => {
            let work = work_items(snapshot);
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
        None => {
            for segment in snapshot.segments() {
                merge(
                    &mut best,
                    scan_range(segment, 0..segment.len(), &tokens, cancel, limit),
                    limit,
                );
            }
        }
    }

    let mut results = best.into_vec();
    results.sort_unstable();
    results.into_iter().map(|(_, _, id)| id).collect()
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

/// Matches one row against the query tokens
///
/// When the anchor misses, the name is retried with spaces removed so
/// `myvideos` also matches `my videos`; `scratch` is reused per work item
fn match_row(
    row: RowRef<'_>,
    anchor: &memmem::Finder<'_>,
    rest: &[String],
    scratch: &mut Vec<u8>,
) -> Option<Candidate> {
    let name = row.name_lower_bytes();
    let (haystack, offset) = match anchor.find(name) {
        Some(offset) => (name, offset),
        None => {
            if !name.contains(&b' ') {
                return None;
            }
            compact_into(scratch, name);
            let offset = anchor.find(scratch.as_slice())?;
            (scratch.as_slice(), offset)
        }
    };
    if !rest
        .iter()
        .all(|token| memmem::find(haystack, token.as_bytes()).is_some())
    {
        return None;
    }
    // Priority rows (user documents) win, then prefix matches, then the rest
    let tier = if row.flags().is_priority() {
        0
    } else if offset == 0 {
        1
    } else {
        2
    };
    Some((tier, name.len(), row.id()))
}

/// Bounded top-k over any row iterator
fn scan_rows<'a>(
    rows: impl Iterator<Item = RowRef<'a>>,
    tokens: &Tokens,
    cancel: Option<(&AtomicU64, u64)>,
    limit: usize,
) -> Vec<Candidate> {
    let anchor = memmem::Finder::new(tokens.anchor().as_bytes());
    let rest = &tokens.ordered()[1..];
    let mut scratch = Vec::new();
    let mut best: BinaryHeap<Candidate> = BinaryHeap::with_capacity(limit + 1);

    for (position, row) in rows.enumerate() {
        if position % CANCEL_INTERVAL == 0 && is_cancelled(cancel) {
            break;
        }
        if let Some(candidate) = match_row(row, &anchor, rest, &mut scratch) {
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

fn is_cancelled(cancel: Option<(&AtomicU64, u64)>) -> bool {
    let Some((generation, expected)) = cancel else {
        return false;
    };
    generation.load(Ordering::Relaxed) != expected
}

/// Query tokens ordered longest first
///
/// The longest token is the best available proxy for the rarest one, so it is
/// used as the anchor that rejects most rows with a single `memmem` search
struct Tokens {
    ordered: Vec<String>,
}

impl Tokens {
    fn new(query: &str) -> Self {
        let mut ordered: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        ordered.sort_by_key(|token| std::cmp::Reverse(token.len()));
        ordered.dedup();
        Self { ordered }
    }

    fn is_empty(&self) -> bool {
        self.ordered.is_empty()
    }

    fn anchor(&self) -> &str {
        &self.ordered[0]
    }

    fn ordered(&self) -> &[String] {
        &self.ordered
    }
}

#[cfg(test)]
#[path = "tests/search.rs"]
mod tests;
