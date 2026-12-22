//! Typed user configuration
//!
//! Loaded from `%APPDATA%\discover\config.json`. Missing values fall back to
//! defaults and a missing file is created on first run. Parse errors are
//! reported to the caller instead of panicking

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};

use crate::rules::RulesConfig;

/// Configuration shared across threads and swappable at runtime
pub type Shared = Arc<ArcSwap<Config>>;

/// Wraps a configuration for sharing
pub fn shared(config: Config) -> Shared {
    Arc::new(ArcSwap::from_pointee(config))
}

/// Application configuration
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Global hotkeys
    pub hotkey: HotkeyConfig,
    /// Search tuning
    pub search: SearchConfig,
    /// Index exclusions and pruning
    pub index: RulesConfig,
    /// Appearance
    pub ui: UiConfig,
}

impl Config {
    /// Hash of the settings that invalidate the index cache
    pub fn settings_hash(&self) -> u64 {
        crate::rules::rules_hash(&self.index)
    }

    /// Rejects values that would harm the launcher
    fn validate(&self) -> Result<(), String> {
        if self.hotkey.show.len() > MAX_HOTKEY_LEN {
            return Err("hotkey.show is too long".to_owned());
        }
        if self.search.debounce_ms > MAX_DEBOUNCE_MS {
            return Err(format!(
                "search.debounce_ms must be at most {MAX_DEBOUNCE_MS}"
            ));
        }
        if self.search.max_results == 0 || self.search.max_results > MAX_RESULTS_LIMIT {
            return Err(format!(
                "search.max_results must be between 1 and {MAX_RESULTS_LIMIT}"
            ));
        }
        for (name, list) in [
            ("prune_but_keep_dir_row", &self.index.prune_but_keep_dir_row),
            ("exclude_names", &self.index.exclude_names),
            ("exclude_paths", &self.index.exclude_paths),
            ("exclude_globs", &self.index.exclude_globs),
        ] {
            if list.len() > MAX_RULE_ENTRIES {
                return Err(format!(
                    "index.{name} has more than {MAX_RULE_ENTRIES} entries"
                ));
            }
        }
        Ok(())
    }
}

/// Largest configuration file that will be parsed
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
/// Longest accepted hotkey description
const MAX_HOTKEY_LEN: usize = 64;
/// Longest accepted debounce
const MAX_DEBOUNCE_MS: u64 = 10_000;
/// Upper bound for `search.max_results`
const MAX_RESULTS_LIMIT: usize = 1_000;
/// Upper bound for each exclusion list
const MAX_RULE_ENTRIES: usize = 10_000;

/// Global hotkeys
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeyConfig {
    /// Toggles the launcher, for example `Ctrl+Space`
    pub show: String,
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            show: "Ctrl+Space".to_owned(),
        }
    }
}

/// Search tuning
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
    /// Milliseconds to wait after the last keystroke
    pub debounce_ms: u64,
    /// Ranked results kept per query
    pub max_results: usize,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            debounce_ms: 35,
            max_results: 50,
        }
    }
}

/// Appearance
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Palette preference
    pub theme: ThemePreference,
}

/// Palette preference
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemePreference {
    /// Follow the system appearance
    #[default]
    System,
    /// Always dark
    Dark,
    /// Always light
    Light,
}

/// Result of loading the configuration
#[derive(Debug)]
pub struct Loaded {
    pub config: Config,
    /// Human readable problem when the file could not be used
    pub problem: Option<String>,
}

/// Loads the configuration, creating the file with defaults on first run
pub fn load() -> Loaded {
    let Some(path) = config_path() else {
        return Loaded {
            config: Config::default(),
            problem: Some("No APPDATA directory for config.json".to_owned()),
        };
    };
    load_from(&path)
}

pub(crate) fn load_from(path: &Path) -> Loaded {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            if text.len() as u64 > MAX_CONFIG_BYTES {
                tracing::error!(path = %path.display(), "config file is too large");
                return Loaded {
                    config: Config::default(),
                    problem: Some(format!(
                        "{} is larger than {MAX_CONFIG_BYTES} bytes",
                        path.display()
                    )),
                };
            }
            match serde_json::from_str::<Config>(&text) {
                Ok(config) => match config.validate() {
                    Ok(()) => Loaded {
                        config,
                        problem: None,
                    },
                    Err(problem) => {
                        tracing::error!(
                            %problem,
                            path = %path.display(),
                            "invalid config; falling back to defaults"
                        );
                        Loaded {
                            config: Config::default(),
                            problem: Some(format!("{} is invalid: {problem}", path.display())),
                        }
                    }
                },
                Err(err) => {
                    tracing::error!(
                        %err,
                        path = %path.display(),
                        "invalid config; falling back to defaults"
                    );
                    Loaded {
                        config: Config::default(),
                        problem: Some(format!("{} is invalid: {err}", path.display())),
                    }
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let config = Config::default();
            if let Err(err) = save_to(path, &config) {
                tracing::error!(
                    %err,
                    path = %path.display(),
                    "failed to write the default config"
                );
                return Loaded {
                    config,
                    problem: Some(format!("Cannot write {}: {err}", path.display())),
                };
            }
            tracing::info!(path = %path.display(), "created the default config");
            Loaded {
                config,
                problem: None,
            }
        }
        Err(err) => {
            tracing::error!(
                %err,
                path = %path.display(),
                "failed to read the config"
            );
            Loaded {
                config: Config::default(),
                problem: Some(format!("Cannot read {}: {err}", path.display())),
            }
        }
    }
}

pub(crate) fn save_to(path: &Path, config: &Config) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = serde_json::to_string_pretty(config).map_err(std::io::Error::other)?;
    std::fs::write(path, text)
}

/// Path of the user configuration file
pub fn config_path() -> Option<PathBuf> {
    crate::identity::roaming_config_dir().map(|dir| dir.join(crate::identity::CONFIG_FILE))
}

#[cfg(test)]
#[path = "tests/config.rs"]
mod tests;
