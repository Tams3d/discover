//! File search provider and result merging

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::index::Snapshot;
use crate::providers::apps::AppProvider;
use crate::providers::frecency::FrecencyStore;
use crate::providers::{Action, CancelToken, Item, ItemId, Provider, Query};
use crate::search;

/// File search as a provider over the current snapshot
struct FileProvider {
    snapshot: Arc<Snapshot>,
    limit: usize,
    generation: Arc<AtomicU64>,
    expected: u64,
}

impl Provider for FileProvider {
    fn id(&self) -> &'static str {
        "files"
    }

    fn triggers(&self) -> &'static [&'static str] {
        &["f", "/"]
    }

    fn query(&self, q: &Query, _cancel: &CancelToken) -> Vec<Item> {
        search::search_snapshot(
            &self.snapshot,
            &q.text,
            self.limit,
            Some((self.generation.as_ref(), self.expected)),
        )
        .into_iter()
        .filter_map(|scored| {
            let row = self.snapshot.row(scored.id)?;
            let path = self
                .snapshot
                .path(scored.id)
                .unwrap_or_else(|| row.name().to_owned());
            let mut item = file_item(&path, row.name(), row.flags().is_directory());
            item.score = scored.score;
            Some(item)
        })
        .collect()
    }
}

/// Merges provider hits into one ranked list
pub(super) fn compute_results(
    snapshot: Arc<Snapshot>,
    query: String,
    apps: Arc<AppProvider>,
    frecency: Arc<FrecencyStore>,
    current: Arc<AtomicU64>,
    generation: u64,
    limit: usize,
) -> Vec<Item> {
    let files = FileProvider {
        snapshot,
        limit,
        generation: Arc::clone(&current),
        expected: generation,
    };
    let providers: [&dyn Provider; 2] = [apps.as_ref(), &files];
    let parsed = Query::parse(query, |token| {
        providers.iter().any(|provider| {
            provider
                .triggers()
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(token))
        })
    });

    let cancel = CancelToken::default();
    let mut items = Vec::new();
    for provider in providers {
        if !provider.accepts(&parsed) {
            continue;
        }
        items.extend(provider.query(&parsed, &cancel));
    }

    for item in &mut items {
        // Tiers are 80 points apart, so the frecency bonus is capped
        let bonus = ((frecency.boost(&item.id.0) - 1.0) * 60.0).min(150.0);
        item.score += bonus;
    }

    items.sort_by(|a, b| b.score.total_cmp(&a.score));
    // The same path can be reached twice (junctions, overlapping sources)
    let mut seen = std::collections::HashSet::new();
    items.retain(|item| seen.insert(item.id.clone()));
    items.truncate(limit);
    items
}

fn file_item(path: &str, name: &str, is_dir: bool) -> Item {
    Item {
        id: ItemId(format!("file:{path}")),
        title: name.to_owned(),
        subtitle: Some(display_path(path, is_dir).into_owned()),
        score: if is_dir { 8.0 } else { 10.0 },
        actions: vec![
            Action::Open(path.to_owned()),
            Action::RevealInFolder(std::path::PathBuf::from(path)),
            Action::CopyText(path.to_owned()),
        ],
    }
}

/// Marks directories with a trailing separator in the displayed path
fn display_path(path: &str, is_dir: bool) -> std::borrow::Cow<'_, str> {
    if is_dir && !path.ends_with('\\') {
        std::borrow::Cow::Owned(format!("{path}\\"))
    } else {
        std::borrow::Cow::Borrowed(path)
    }
}

#[cfg(test)]
#[path = "../../tests/launcher.rs"]
mod tests;
