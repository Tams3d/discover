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
fn settings_hash_is_stable_and_sensitive() {
    let baseline = Config::default().settings_hash();
    assert_eq!(baseline, Config::default().settings_hash());

    let mut changed = Config::default();
    changed.index.exclude_names.push("custom.bin".to_owned());
    assert_ne!(baseline, changed.settings_hash());
}
