use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug, Default)]
struct FrecencyEntry {
    launches: u32,
    last_launch_unix: u64,
}

#[derive(Clone, Debug, Default)]
pub struct FrecencyStore {
    entries: HashMap<String, FrecencyEntry>,
}

impl FrecencyStore {
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        let contents = match std::fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(err) => {
                tracing::warn!(%err, path = %path.display(), "failed to read the frecency store");
                return Self::default();
            }
        };
        let mut entries = HashMap::new();
        for line in contents.lines() {
            let mut parts = line.splitn(3, '\t');
            let Some(id) = parts.next() else { continue };
            let Some(launches) = parts.next().and_then(|v| v.parse::<u32>().ok()) else {
                continue;
            };
            let Some(last) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
                continue;
            };
            if !id.is_empty() {
                entries.insert(
                    id.to_owned(),
                    FrecencyEntry {
                        launches,
                        last_launch_unix: last,
                    },
                );
            }
        }
        Self { entries }
    }

    pub fn save(&self) {
        let Some(path) = path() else {
            tracing::debug!("no data directory available for the frecency store");
            return;
        };
        let Some(parent) = path.parent() else {
            return;
        };
        if let Err(err) = std::fs::create_dir_all(parent) {
            tracing::error!(%err, "failed to create the frecency directory");
            return;
        }
        let mut out = String::new();
        for (id, entry) in &self.entries {
            out.push_str(id);
            out.push('\t');
            out.push_str(&entry.launches.to_string());
            out.push('\t');
            out.push_str(&entry.last_launch_unix.to_string());
            out.push('\n');
        }
        let tmp = path.with_extension("tsv.tmp");
        if let Err(err) = std::fs::write(&tmp, out) {
            tracing::error!(%err, "failed to write the frecency store");
            return;
        }
        if let Err(err) = std::fs::rename(&tmp, &path) {
            tracing::error!(%err, "failed to replace the frecency store");
        }
    }

    pub fn record_launch(&mut self, id: &str) {
        let now = now_unix();
        let entry = self.entries.entry(id.to_owned()).or_default();
        entry.launches = entry.launches.saturating_add(1);
        entry.last_launch_unix = now;
    }

    pub fn boost(&self, id: &str) -> f32 {
        let Some(entry) = self.entries.get(id) else {
            return 1.0;
        };
        let launches = (1.0 + entry.launches as f32).ln();
        let age_hours = now_unix().saturating_sub(entry.last_launch_unix) as f32 / 3600.0;
        let recency = 1.0 / (1.0 + (age_hours / 24.0));
        1.0 + launches + recency
    }

    #[expect(dead_code, reason = "empty-state suggestions are not wired up yet")]
    pub fn recent_ids(&self, limit: usize) -> Vec<String> {
        let mut items = self.entries.iter().collect::<Vec<_>>();
        items.sort_by_key(|a| std::cmp::Reverse(a.1.last_launch_unix));
        items
            .into_iter()
            .take(limit)
            .map(|(id, _)| id.clone())
            .collect()
    }
}

/// Deletes the persisted launch history
pub fn clear_store() -> std::io::Result<()> {
    let Some(path) = path() else {
        return Ok(());
    };
    match std::fs::remove_file(&path) {
        Ok(()) => tracing::info!(path = %path.display(), "removed the frecency store"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    Ok(())
}

fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData").join("Local"))
        })?;
    Some(base.join("discover").join("frecency.tsv"))
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
