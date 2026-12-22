pub mod apps;
pub mod frecency;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::ranking::Kind;

#[derive(Clone, Debug)]
pub struct Query {
    #[expect(dead_code, reason = "providers only consume the text")]
    pub raw: String,
    pub text: String,
}

impl Query {
    /// Trims the raw query text
    pub fn parse(raw: String) -> Self {
        let text = raw.trim().to_owned();
        Self { raw, text }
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
    Open(String),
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

#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    #[expect(dead_code, reason = "cancellation is driven by the search generation")]
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

pub trait Provider: Send + Sync {
    #[expect(dead_code, reason = "the router does not need provider ids yet")]
    fn id(&self) -> &'static str;
    fn query(&self, q: &Query, cancel: &CancelToken) -> Vec<Item>;
}
