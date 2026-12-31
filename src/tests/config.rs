use super::*;

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("discover-config-{}-{name}", std::process::id()))
}

#[test]
fn defaults_round_trip_through_json() {
    let config = Config::default();
    let text = serde_json::to_string_pretty(&config).expect("serialise defaults");
    let parsed: Config = serde_json::from_str(&text).expect("parse defaults");

    assert_eq!(parsed, config);
    assert_eq!(parsed.hotkey.show, "Ctrl+Space");
    assert_eq!(parsed.search.debounce_ms, 35);
    assert_eq!(parsed.search.max_results, 50);
    assert_eq!(parsed.ui.theme, ThemePreference::System);
}

#[test]
fn partial_files_use_defaults() {
    let parsed: Config =
        serde_json::from_str(r#"{"search": {"debounce_ms": 100}}"#).expect("parse partial");

    assert_eq!(parsed.search.debounce_ms, 100);
    assert_eq!(parsed.search.max_results, 50);
    assert_eq!(parsed.hotkey.show, "Ctrl+Space");
    assert_eq!(parsed.ui.theme, ThemePreference::System);
}

#[test]
fn hotkey_is_read_from_the_file() {
    let parsed: Config =
        serde_json::from_str(r#"{"hotkey": {"show": "Alt+Space"}}"#).expect("parse hotkey");
    assert_eq!(parsed.hotkey.show, "Alt+Space");
}

#[test]
fn invalid_json_is_an_error() {
    assert!(serde_json::from_str::<Config>("this is [not json").is_err());
    assert!(serde_json::from_str::<Config>(r#"{"hotkey": 5}"#).is_err());
}

#[test]
fn missing_file_is_regenerated() {
    let path = temp_path("missing.json");
    let _ = std::fs::remove_file(&path);

    let loaded = load_from(&path);
    assert!(loaded.problem.is_none());
    assert_eq!(loaded.config, Config::default());
    assert!(path.exists(), "the default config must be written");

    let _ = std::fs::remove_file(&path);
}

#[test]
fn corrupt_file_falls_back_with_a_problem() {
    let path = temp_path("corrupt.json");
    std::fs::write(&path, "this is [not json").expect("write corrupt config");

    let loaded = load_from(&path);
    assert!(loaded.problem.is_some());
    assert_eq!(loaded.config, Config::default());

    let _ = std::fs::remove_file(&path);
}

#[test]
fn out_of_range_values_fall_back_with_a_problem() {
    let path = temp_path("bounds.json");
    std::fs::write(&path, r#"{"search": {"max_results": 0}}"#).expect("write config");

    let loaded = load_from(&path);
    assert!(loaded.problem.is_some());
    assert_eq!(loaded.config, Config::default());

    let _ = std::fs::remove_file(&path);
}

#[test]
fn oversized_config_file_falls_back_with_a_problem() {
    let path = temp_path("oversized.json");
    let file = std::fs::File::create(&path).expect("create config");
    file.set_len(MAX_CONFIG_BYTES + 1).expect("extend config");
    let loaded = load_from(&path);
    assert!(loaded.problem.is_some());
    assert_eq!(loaded.config, Config::default());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn invalid_rule_entries_fall_back_with_a_problem() {
    let path = temp_path("rules.json");
    std::fs::write(&path, r#"{"index": {"exclude_names": [""]}}"#).expect("write config");
    let loaded = load_from(&path);
    assert!(loaded.problem.is_some());
    assert_eq!(loaded.config, Config::default());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn invalid_globs_fall_back_with_a_problem() {
    let path = temp_path("glob.json");
    std::fs::write(&path, r#"{"index": {"exclude_globs": ["[unclosed"]}}"#).expect("write config");
    let loaded = load_from(&path);
    assert!(loaded.problem.is_some());
    assert_eq!(loaded.config, Config::default());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn invalid_hotkeys_fall_back_with_a_problem() {
    let path = temp_path("hotkey.json");
    std::fs::write(&path, r#"{"hotkey": {"show": "Ctrl+NotAKey"}}"#).expect("write config");
    let loaded = load_from(&path);
    assert!(loaded.problem.is_some());
    assert_eq!(loaded.config, Config::default());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn save_to_replaces_the_file_atomically() {
    let path = temp_path("replace.json");
    let _ = std::fs::remove_file(&path);
    let mut first = Config::default();
    first.search.max_results = 10;
    save_to(&path, &first).expect("save first config");
    let mut second = Config::default();
    second.search.max_results = 25;
    save_to(&path, &second).expect("save second config");

    let loaded = load_from(&path);
    assert!(loaded.problem.is_none());
    assert_eq!(loaded.config.search.max_results, 25);
    assert!(!path.with_extension("json.tmp").exists());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn failed_save_cleans_up_the_temporary_file() {
    let path = temp_path("blocked.json");
    let _ = std::fs::remove_file(&path);
    std::fs::create_dir_all(&path).expect("create blocking directory");
    assert!(save_to(&path, &Config::default()).is_err());
    assert!(!path.with_extension("json.tmp").exists());
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn settings_hash_is_stable_and_sensitive() {
    let baseline = Config::default().settings_hash();
    assert_eq!(baseline, Config::default().settings_hash());

    let mut changed = Config::default();
    changed.index.exclude_names.push("custom.bin".to_owned());
    assert_ne!(baseline, changed.settings_hash());
}
