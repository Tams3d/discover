pub mod apps;
pub mod frecency;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::ranking::Kind;

#[derive(Clone, Debug)]
pub struct Query {
    pub text: String,
}

impl Query {
    /// Trims the raw query text
    pub fn parse(raw: String) -> Self {
        let text = raw.trim().to_owned();
        Self { text }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct ItemId(pub String);

impl std::fmt::Display for ItemId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug)]
pub enum Action {
    /// Native path or shell target to open
    Open(OsString),
    RevealInFolder(PathBuf),
    CopyText(String),
}

#[derive(Clone, Debug)]
pub struct Item {
    pub id: ItemId,
    pub title: String,
    pub subtitle: Option<String>,
    pub score: f32,
    /// What the item represents, used for ranking and dedupe
    pub kind: Kind,
    pub actions: Vec<Action>,
}

/// Cancellation token tied to the active search generation
#[derive(Clone, Debug)]
pub struct CancelToken {
    generation: Arc<AtomicU64>,
    expected: u64,
}

impl CancelToken {
    /// Creates a token for a query started at generation `expected`
    pub fn new(generation: Arc<AtomicU64>, expected: u64) -> Self {
        Self {
            generation,
            expected,
        }
    }

    /// Returns true once a newer search has superseded this one
    pub fn is_cancelled(&self) -> bool {
        self.generation.load(Ordering::Relaxed) != self.expected
    }
}

pub trait Provider: Send + Sync {
    fn query(&self, q: &Query, cancel: &CancelToken) -> Vec<Item>;
}
