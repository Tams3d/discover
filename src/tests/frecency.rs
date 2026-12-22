use super::*;

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("discover-frecency-{}-{name}", std::process::id()))
}

#[test]
fn round_trips_escaped_ids() {
    let path = temp_path("roundtrip.tsv");
    let _ = std::fs::remove_file(&path);
    let mut store = FrecencyStore::default();
    for id in [
        r"file:C:\Users\me\notes.txt",
        "app:line\twith\ttabs",
        "app:multi\nline\rreturn",
        "app:unknown\\escape",
    ] {
        store.record_launch(id);
    }
    store.save_to(&path).expect("save store");

    let raw = std::fs::read_to_string(&path).expect("read raw store");
    assert!(raw.starts_with(FORMAT_HEADER));
    // Every entry is still one line even when the id held line separators
    assert_eq!(raw.lines().count(), 1 + 4);

    let loaded = FrecencyStore::load_from(&path);
    assert_eq!(loaded.entries.len(), 4);
    for id in [
        r"file:C:\Users\me\notes.txt",
        "app:line\twith\ttabs",
        "app:multi\nline\rreturn",
        "app:unknown\\escape",
    ] {
        assert_eq!(
            loaded.entries.get(id).map(|entry| entry.launches),
            Some(1),
            "missing {id:?}"
        );
    }
    let _ = std::fs::remove_file(&path);
}

#[test]
fn loads_legacy_unescaped_backslashes() {
    let path = temp_path("legacy.tsv");
    std::fs::write(
        &path,
        "file:C:\\temp\\new.txt\t3\t1700000000\napp:calculator\t7\t1700000001\n",
    )
    .expect("write legacy store");

    let loaded = FrecencyStore::load_from(&path);
    assert_eq!(
        loaded
            .entries
            .get(r"file:C:\temp\new.txt")
            .map(|entry| (entry.launches, entry.last_launch_unix)),
        Some((3, 1_700_000_000))
    );
    assert_eq!(
        loaded
            .entries
            .get("app:calculator")
            .map(|entry| entry.launches),
        Some(7)
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn ignores_malformed_lines_and_oversized_ids() {
    let path = temp_path("malformed.tsv");
    let long_id = "a".repeat(MAX_ID_BYTES + 1);
    std::fs::write(
        &path,
        format!(
            "{FORMAT_HEADER}\
             \tbroken\t1\n\
             good\tnotanumber\t1\n\
             good\t1\tnotanumber\n\
             {long_id}\t1\t1\n\
             ok\t2\t3\n"
        ),
    )
    .expect("write malformed store");

    let loaded = FrecencyStore::load_from(&path);
    assert_eq!(loaded.entries.len(), 1);
    assert_eq!(
        loaded.entries.get("ok").map(|entry| entry.launches),
        Some(2)
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn rejects_entries_past_the_cap() {
    let path = temp_path("cap.tsv");
    let mut text = String::from(FORMAT_HEADER);
    for index in 0..=MAX_ENTRIES {
        text.push_str(&format!("id{index}\t1\t{index}\n"));
    }
    std::fs::write(&path, text).expect("write capped store");

    let loaded = FrecencyStore::load_from(&path);
    assert_eq!(loaded.entries.len(), MAX_ENTRIES);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn record_launch_evicts_the_oldest_entry() {
    let mut store = FrecencyStore::default();
    for index in 0..MAX_ENTRIES {
        store.entries.insert(
            format!("old{index}"),
            FrecencyEntry {
                launches: 1,
                last_launch_unix: index as u64,
            },
        );
    }
    store.record_launch("fresh");

    assert_eq!(store.entries.len(), MAX_ENTRIES);
    assert!(!store.entries.contains_key("old0"));
    assert!(store.entries.contains_key("fresh"));
    assert!(store.boost("fresh") > 1.0);
}

#[test]
fn ignores_an_oversized_file() {
    let path = temp_path("oversized.tsv");
    let file = std::fs::File::create(&path).expect("create store");
    file.set_len(MAX_FILE_BYTES as u64 + 1)
        .expect("extend file");
    let loaded = FrecencyStore::load_from(&path);
    assert!(loaded.entries.is_empty());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn missing_file_is_empty() {
    let path = temp_path("missing.tsv");
    let _ = std::fs::remove_file(&path);
    assert!(FrecencyStore::load_from(&path).entries.is_empty());
}
