//! Application identity
//!
//! One place for the names and locations used across the app, so a rename or
//! a move does not have to be chased through every module

use std::path::PathBuf;

/// Display name used in the UI, the registry, folders and logs
pub const APP_NAME: &str = "Discover";
/// Lowercase name used for file names, keys and thread names
pub const APP_SLUG: &str = "discover";

/// Named mutex that keeps a single launcher running
pub const INSTANCE_MUTEX: &str = "Local\\Discover.Launcher";
/// Event a second launch sets to show the running launcher
pub const SHOW_EVENT: &str = "Local\\Discover.Show";

/// Subdirectory that holds the log files
pub const LOG_DIR: &str = "logs";
/// Prefix of the daily log files
pub const LOG_PREFIX: &str = "discover.log";
/// User configuration file
pub const CONFIG_FILE: &str = "config.json";
/// Crash log written synchronously by the panic hook
pub const PANIC_LOG: &str = "panic.log";
/// Cached index file (the format version lives in its header)
pub const CACHE_FILE: &str = "index-cache.bin";
/// Launch history
pub const FRECENCY_FILE: &str = "frecency.tsv";

/// `%LOCALAPPDATA%\Discover`: index, logs and launch history
pub fn local_data_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|profile| PathBuf::from(profile).join("AppData").join("Local"))
        })?;
    Some(base.join(APP_NAME))
}

/// `%APPDATA%\Discover`: user configuration
pub fn roaming_config_dir() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).or_else(|| {
        std::env::var_os("USERPROFILE")
            .map(|profile| PathBuf::from(profile).join("AppData").join("Roaming"))
    })?;
    Some(base.join(APP_NAME))
}
