//! Launch history and frecency scoring
//!
//! The store is a bounded tab-separated text file. Ids are escaped so paths
//! and other arbitrary id strings cannot break the line format

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Largest history file accepted on load or produced on save
const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Largest number of remembered items
const MAX_ENTRIES: usize = 10_000;
/// Longest item id accepted, in UTF-8 bytes
const MAX_ID_BYTES: usize = 16 * 1024;
/// Header written by the escaped format; old files have no header
const FORMAT_HEADER: &str = "# discover-frecency v2\n";

static SAVE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Default)]
struct FrecencyEntry {
    launches: u32,
    last_launch_unix: u64,
}

/// Counts launches and remembers the last launch time per item
#[derive(Clone, Debug, Default)]
pub struct FrecencyStore {
    entries: HashMap<String, FrecencyEntry>,
}

impl FrecencyStore {
    /// Loads the persisted history, falling back to an empty store
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        Self::load_from(&path)
    }

    fn load_from(path: &Path) -> Self {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                tracing::warn!(%err, path = %path.display(), "failed to read the frecency store");
                return Self::default();
            }
        };
        match file.metadata() {
            Ok(metadata) if metadata.len() > MAX_FILE_BYTES as u64 => {
                tracing::warn!(path = %path.display(), "ignoring oversized frecency store");
                return Self::default();
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(%err, path = %path.display(), "failed to inspect the frecency store");
                return Self::default();
            }
        }
        let mut contents = String::new();
        if let Err(err) = file
            .take(MAX_FILE_BYTES as u64 + 1)
            .read_to_string(&mut contents)
        {
            tracing::warn!(%err, path = %path.display(), "failed to read the frecency store");
            return Self::default();
        }
        if contents.len() > MAX_FILE_BYTES {
            tracing::warn!(path = %path.display(), "ignoring oversized frecency store");
            return Self::default();
        }
        let (escaped, body) = match contents.strip_prefix(FORMAT_HEADER) {
            Some(body) => (true, body),
            None => (false, contents.as_str()),
        };
        let mut entries = HashMap::new();
        for line in body.lines() {
            let mut parts = line.splitn(3, '\t');
            let Some(raw_id) = parts.next() else {
                continue;
            };
            let Some(launches) = parts.next().and_then(|value| value.parse::<u32>().ok()) else {
                continue;
            };
            let Some(last) = parts.next().and_then(|value| value.parse::<u64>().ok()) else {
                continue;
            };
            let id = if escaped {
                match decode_id(raw_id) {
                    Some(id) => id,
                    None => continue,
                }
            } else {
                // Legacy files stored raw ids and only need basic bounds checks
                if raw_id.is_empty() || raw_id.len() > MAX_ID_BYTES {
                    continue;
                }
                raw_id.to_owned()
            };
            if !valid_id(&id) {
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                tracing::warn!("frecency store exceeds the entry cap; ignoring the rest");
                break;
            }
            entries.insert(
                id,
                FrecencyEntry {
                    launches,
                    last_launch_unix: last,
                },
            );
        }
        Self { entries }
    }

    /// Persists the history, logging failures instead of propagating them
    pub fn save(&self) {
        let Some(path) = path() else {
            tracing::debug!("no data directory available for the frecency store");
            return;
        };
        if let Err(err) = self.save_to(&path) {
            tracing::error!(%err, path = %path.display(), "failed to save the frecency store");
        }
    }

    fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let Some(parent) = path.parent() else {
            return Ok(());
        };
        let _guard = SAVE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::fs::create_dir_all(parent)?;
        let mut entries: Vec<_> = self.entries.iter().filter(|(id, _)| valid_id(id)).collect();
        entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
        let mut out = String::from(FORMAT_HEADER);
        for (id, entry) in entries {
            let encoded = encode_id(id);
            let launches = entry.launches.to_string();
            let last = entry.last_launch_unix.to_string();
            let line_len = encoded.len() + 1 + launches.len() + 1 + last.len() + 1;
            if out.len() + line_len > MAX_FILE_BYTES {
                break;
            }
            out.push_str(&encoded);
            out.push('\t');
            out.push_str(&launches);
            out.push('\t');
            out.push_str(&last);
            out.push('\n');
        }
        let tmp = path.with_extension("tsv.tmp");
        if let Err(err) = std::fs::write(&tmp, out) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }

    /// Records that an item was launched
    pub fn record_launch(&mut self, id: &str) {
        if !valid_id(id) {
            return;
        }
        if !self.entries.contains_key(id) && self.entries.len() >= MAX_ENTRIES {
            let oldest = self
                .entries
                .iter()
                .min_by(|a, b| {
                    a.1.last_launch_unix
                        .cmp(&b.1.last_launch_unix)
                        .then_with(|| a.0.cmp(b.0))
                })
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            }
        }
        let now = now_unix();
        let entry = self.entries.entry(id.to_owned()).or_default();
        entry.launches = entry.launches.saturating_add(1);
        entry.last_launch_unix = now;
    }

    /// Ranking multiplier for an item based on launch count and recency
    pub fn boost(&self, id: &str) -> f32 {
        let Some(entry) = self.entries.get(id) else {
            return 1.0;
        };
        let launches = (1.0 + entry.launches as f32).ln();
        let age_hours = now_unix().saturating_sub(entry.last_launch_unix) as f32 / 3600.0;
        let recency = 1.0 / (1.0 + (age_hours / 24.0));
        1.0 + launches + recency
    }
}

/// Ids must fit the per-entry limit; separators are escaped by the writer
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_BYTES
}

fn encode_id(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for character in id.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn decode_id(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            // Unknown escapes are preserved so hand-edited or older ids
            // still load instead of being silently dropped
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
        if out.len() > MAX_ID_BYTES {
            return None;
        }
    }
    if out.is_empty() || out.len() > MAX_ID_BYTES {
        return None;
    }
    Some(out)
}

/// Deletes the persisted launch history
pub fn clear_store() -> std::io::Result<()> {
    let Some(path) = path() else {
        return Ok(());
    };
    let _guard = SAVE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match std::fs::remove_file(&path) {
        Ok(()) => tracing::info!(path = %path.display(), "removed the frecency store"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    Ok(())
}

fn path() -> Option<PathBuf> {
    crate::identity::local_data_dir().map(|dir| dir.join(crate::identity::FRECENCY_FILE))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
#[path = "../tests/frecency.rs"]
mod tests;
