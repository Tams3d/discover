pub mod apps;
pub mod frecency;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug)]
pub struct Query {
    #[allow(dead_code)]
    pub raw: String,
    pub text: String,
}

impl Query {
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

#[derive(Clone, Debug)]
pub enum Action {
    Open(String),
    RevealInFolder(PathBuf),
}

#[derive(Clone, Debug)]
pub struct Item {
    pub id: ItemId,
    pub title: String,
    pub subtitle: Option<String>,
    pub score: f32,
    #[allow(dead_code)]
    pub actions: Vec<Action>,
}

#[derive(Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    #[allow(dead_code)]
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

pub trait Provider: Send + Sync {
    #[allow(dead_code)]
    fn id(&self) -> &'static str;
    fn query(&self, q: &Query, cancel: &CancelToken) -> Vec<Item>;
}
