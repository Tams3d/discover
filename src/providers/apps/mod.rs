use std::path::PathBuf;

mod packaged;

use super::{Action, CancelToken, Item, ItemId, Provider, Query};

#[derive(Clone, Debug)]
struct AppEntry {
    name: String,
    name_lower: String,
    /// Target handed to the shell when launching
    launch: String,
    /// Line shown under the name
    subtitle: String,
}

#[derive(Debug, Default)]
pub struct AppProvider {
    apps: Vec<AppEntry>,
}

impl AppProvider {
    pub fn load() -> Self {
        Self { apps: scan_apps() }
    }
}

impl Provider for AppProvider {
    fn id(&self) -> &'static str {
        "apps"
    }

    fn query(&self, q: &Query, cancel: &CancelToken) -> Vec<Item> {
        if q.is_empty() {
            return Vec::new();
        }
        let needle = q.text.to_lowercase();
        let mut out = Vec::new();
        for app in &self.apps {
            if cancel.is_cancelled() {
                break;
            }
            let score = score_name(&app.name_lower, &needle);
            if score <= 0.0 {
                continue;
            }
            // Packaged apps have no file to reveal, only a shell target
            let mut actions = vec![
                Action::Open(app.launch.clone()),
                Action::CopyText(app.launch.clone()),
            ];
            if !app.launch.starts_with("shell:") {
                actions.insert(1, Action::RevealInFolder(PathBuf::from(&app.launch)));
            }
            out.push(Item {
                id: ItemId(format!("app:{}", app.launch)),
                title: app.name.clone(),
                subtitle: Some(app.subtitle.clone()),
                score,
                actions,
            });
        }
        out.sort_by(|a, b| b.score.total_cmp(&a.score));
        out
    }
}

fn score_name(name: &str, needle: &str) -> f32 {
    if name == needle {
        return 100.0;
    }
    if name.starts_with(needle) {
        return 80.0;
    }
    if name.contains(needle) {
        return 50.0;
    }
    fuzzy_score(name, needle)
}

fn fuzzy_score(name: &str, needle: &str) -> f32 {
    let mut it = name.chars();
    let mut matched = 0usize;
    for ch in needle.chars() {
        let mut found = false;
        for n in it.by_ref() {
            if n == ch {
                found = true;
                matched += 1;
                break;
            }
        }
        if !found {
            return 0.0;
        }
    }
    if matched == needle.chars().count() {
        20.0
    } else {
        0.0
    }
}

fn scan_apps() -> Vec<AppEntry> {
    let mut roots = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
        roots.push(appdata.join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    if let Some(program_data) = std::env::var_os("ProgramData").map(PathBuf::from) {
        roots.push(program_data.join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    if let Some(user) = std::env::var_os("USERPROFILE").map(PathBuf::from) {
        roots.push(user.join("Desktop"));
    }

    let mut apps = Vec::new();
    for root in roots {
        let walker = ignore::WalkBuilder::new(root)
            .follow_links(false)
            .max_depth(Some(5))
            // A plain directory scan: no ignore files, no hidden filtering
            .hidden(false)
            .ignore(false)
            .git_ignore(false)
            .git_global(false)
            .git_exclude(false)
            .build();
        for entry in walker {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    tracing::debug!(%err, "skipping unreadable app entry");
                    continue;
                }
            };
            let path = entry.path();
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            let ext = ext.to_ascii_lowercase();
            if ext != "lnk" && ext != "exe" {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let name = stem.to_owned();
            let path = path.to_string_lossy().into_owned();
            apps.push(AppEntry {
                name_lower: name.to_lowercase(),
                name,
                subtitle: path.clone(),
                launch: path,
            });
        }
    }

    #[cfg(windows)]
    packaged::scan_packaged_apps(&mut apps);

    apps.sort_by(|a, b| a.name_lower.cmp(&b.name_lower));
    apps.dedup_by(|a, b| a.name_lower == b.name_lower && a.launch == b.launch);
    apps
}

#[cfg(test)]
#[path = "../../tests/apps.rs"]
mod tests;
