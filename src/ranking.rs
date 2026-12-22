//! Match tiers and the single ranking score
//!
//! Tiers describe how well a query hit a name; the score turns a tier plus
//! item signals into one comparable number so providers merge cleanly.

/// Match quality, best first
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Tier {
    Exact,
    ExactStem,
    Prefix,
    Word,
    WordPrefix,
    Suffix,
    Substring,
    MultiOrdered,
    MultiAny,
    Acronym,
    Fuzzy,
    #[expect(dead_code, reason = "path matching is not wired up yet")]
    Path,
}

impl Tier {
    // index is the discriminant
    fn index(self) -> u32 {
        self as u32
    }

    /// One step better, saturating at `Exact`
    pub fn lift(self) -> Self {
        match self {
            Self::Exact => Self::Exact,
            Self::ExactStem => Self::Exact,
            Self::Prefix => Self::ExactStem,
            Self::Word => Self::Prefix,
            Self::WordPrefix => Self::Word,
            Self::Suffix => Self::WordPrefix,
            Self::Substring => Self::Suffix,
            Self::MultiOrdered => Self::Substring,
            Self::MultiAny => Self::MultiOrdered,
            Self::Acronym => Self::MultiAny,
            Self::Fuzzy => Self::Acronym,
            Self::Path => Self::Fuzzy,
        }
    }

    /// True when a query this short may return this tier
    pub fn is_allowed(self, query_len: usize) -> bool {
        match query_len {
            0 => false,
            1 => matches!(self, Self::Exact | Self::ExactStem | Self::Prefix),
            2 => matches!(
                self,
                Self::Exact | Self::ExactStem | Self::Prefix | Self::Word | Self::WordPrefix
            ),
            _ => true,
        }
    }
}

/// What the row represents
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    App,
    Folder,
    File,
}

/// Signals used to break ties inside a tier
#[derive(Clone, Copy, Debug, Default)]
pub struct Features {
    pub priority_dir: bool,
    pub launches: u32,
    pub recency_decay: f32,
    pub name_len: usize,
    pub hit_pos: usize,
    pub depth: usize,
}

/// Word separators in file names
pub fn is_sep(byte: u8) -> bool {
    matches!(byte, b' ' | b'_' | b'-' | b'.' | b'(' | b')' | b'[' | b']')
}

fn starts_word(orig: &[u8], position: usize) -> bool {
    if position == 0 {
        return true;
    }
    let previous = orig[position - 1];
    let current = orig[position];
    is_sep(previous)
        || (previous.is_ascii_digit() && current.is_ascii_alphabetic())
        || (previous.is_ascii_lowercase() && current.is_ascii_uppercase())
}

fn ends_word(orig: &[u8], position: usize) -> bool {
    if position >= orig.len() {
        return true;
    }
    let previous = orig[position - 1];
    let current = orig[position];
    is_sep(current)
        || (previous.is_ascii_digit() && current.is_ascii_alphabetic())
        || (previous.is_ascii_lowercase() && current.is_ascii_uppercase())
}

/// Classifies one hit of `qlen` bytes at `hit` inside `name`
///
/// `orig` is the original-case name; camelCase boundaries need it. When the
/// two names differ in length (non-ASCII lowercasing) the boundary check
/// falls back to `name`.
pub fn classify(name: &[u8], orig: &[u8], hit: usize, qlen: usize) -> Tier {
    let end = hit + qlen;
    let stem_end = name
        .iter()
        .rposition(|&byte| byte == b'.')
        .filter(|&position| position > 0)
        .unwrap_or(name.len());
    let boundary = if orig.len() == name.len() { orig } else { name };
    let starts = starts_word(boundary, hit);
    let ends = ends_word(boundary, end);

    if hit == 0 && end == name.len() {
        Tier::Exact
    } else if hit == 0 && end == stem_end {
        Tier::ExactStem
    } else if hit == 0 {
        Tier::Prefix
    } else if starts && ends {
        Tier::Word
    } else if starts {
        Tier::WordPrefix
    } else if end == name.len() || end == stem_end {
        Tier::Suffix
    } else {
        Tier::Substring
    }
}

/// Turns a tier and item signals into one comparable score
pub fn score(tier: Tier, kind: Kind, features: &Features) -> f32 {
    let base = 1000.0 - tier.index() as f32 * 80.0;
    let kind = match kind {
        Kind::App => 40.0,
        Kind::Folder => 10.0,
        Kind::File => 0.0,
    };
    let priority = if features.priority_dir { 25.0 } else { 0.0 };
    let frecency =
        ((1.0 + features.launches as f32).ln() * 30.0).min(150.0) * features.recency_decay;
    let length = features.name_len.min(60) as f32 * 0.5;
    let position = features.hit_pos.min(30) as f32 * 0.3;
    let depth = features.depth.min(20) as f32;

    base + kind + priority + frecency - length - position - depth
}

#[cfg(test)]
#[path = "tests/ranking.rs"]
mod tests;
