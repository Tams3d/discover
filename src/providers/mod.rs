pub mod apps;
pub mod frecency;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::ranking::Kind;

#[derive(Clone, Debug)]
pub struct Query {
    #[expect(dead_code, reason = "providers only consume the trigger and text")]
    pub raw: String,
    /// Leading token that scoped the query to a provider
    pub trigger: Option<String>,
    pub text: String,
}

impl Query {
    /// Splits an optional leading trigger token from the query text
    pub fn parse(raw: String, is_trigger: impl Fn(&str) -> bool) -> Self {
        let trimmed = raw.trim();
        let (trigger, text) = match trimmed.split_once(char::is_whitespace) {
            Some((head, rest)) if is_trigger(head) => {
                (Some(head.to_owned()), rest.trim().to_owned())
            }
            _ => (None, trimmed.to_owned()),
        };
        Self { raw, trigger, text }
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
    /// Tokens that scope the query to this provider
    fn triggers(&self) -> &'static [&'static str] {
        &[]
    }
    /// Whether the provider runs for queries without a trigger
    fn is_global(&self) -> bool {
        true
    }
    /// True when this provider should answer `query`
    fn accepts(&self, query: &Query) -> bool {
        match &query.trigger {
            Some(trigger) => self
                .triggers()
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(trigger)),
            None => self.is_global(),
        }
    }
    fn query(&self, q: &Query, cancel: &CancelToken) -> Vec<Item>;
}
