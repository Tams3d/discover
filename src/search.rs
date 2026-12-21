//! Query engine over the in-memory index.
//!
//! Stage 3 keeps this deliberately simple: one sequential scan of the
//! snapshot with `memmem`, a small top-k buffer and a generation-based cancel
//! token. Parallelism and multi-word queries come next.

use std::sync::atomic::{AtomicU64, Ordering};

use memchr::memmem;

use crate::index::{RowId, Snapshot};

/// Scans `snapshot` and returns the best matching row ids, best first.
pub fn search_snapshot(
    snapshot: &Snapshot,
    query: &str,
    limit: usize,
    cancel: Option<(&AtomicU64, u64)>,
) -> Vec<RowId> {
    let query = query.trim().to_lowercase();
    if query.is_empty() || limit == 0 {
        return Vec::new();
    }
    let finder = memmem::Finder::new(query.as_bytes());
    let mut best: Vec<(u8, usize, RowId)> = Vec::with_capacity(limit);

    for (position, row) in snapshot.iter().enumerate() {
        if position % 4096 == 0
            && let Some((generation, expected)) = cancel
            && generation.load(Ordering::Relaxed) != expected
        {
            break;
        }

        let name = row.name_lower();
        let Some(offset) = finder.find(name.as_bytes()) else {
            continue;
        };
        // Priority rows (user documents) win, then prefix matches, then the rest.
        let tier = if row.flags().is_priority() {
            0
        } else if offset == 0 {
            1
        } else {
            2
        };
        let candidate = (tier, name.len(), row.id());

        if best.len() < limit {
            best.push(candidate);
            continue;
        }
        let Some((worst, _)) = best
            .iter()
            .enumerate()
            .max_by_key(|(_, entry)| (entry.0, entry.1, entry.2))
        else {
            continue;
        };
        if candidate < best[worst] {
            best[worst] = candidate;
        }
    }

    best.sort_by_key(|entry| (entry.0, entry.1, entry.2));
    best.into_iter().map(|(_, _, id)| id).collect()
}

#[cfg(test)]
#[path = "tests/search.rs"]
mod tests;
