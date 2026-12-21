use std::sync::Arc;

use super::*;
use crate::index::SegmentBuilder;

fn sample_snapshot() -> Snapshot {
    let mut builder = SegmentBuilder::new();
    for (position, name) in ["Alpha.txt", "beta.log", "Gamma.bin"].iter().enumerate() {
        let key = (position + 1) as RowId;
        let parent = if position == 0 { 0 } else { 1 };
        let flags = RowFlags::default()
            .with_priority(position == 0)
            .with_directory(position == 2);
        if position == 0 {
            // A source key proves it survives the round trip
            builder.push_sourced(key, parent, flags, name, &name.to_lowercase(), 42);
        } else {
            builder.push(key, parent, flags, name, &name.to_lowercase());
        }
    }
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    snapshot
}

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("discover-cache-{}-{name}", std::process::id()))
}

fn save_sample(name: &str) -> PathBuf {
    let path = temp_path(name);
    let _ = std::fs::remove_file(&path);
    save_to(
        &path,
        &sample_snapshot(),
        42,
        &[
            VolumeJournal {
                letter: 'C',
                state: JournalState {
                    journal_id: 7,
                    next_usn: 99,
                },
            },
            VolumeJournal {
                letter: 'D',
                state: JournalState {
                    journal_id: 8,
                    next_usn: 5,
                },
            },
        ],
    )
    .expect("save cache");
    path
}

#[test]
fn round_trips_segments() {
    let path = save_sample("roundtrip.bin");
    let (snapshot, journals) = load_from(&path, 42)
        .expect("load cache")
        .expect("cache exists");

    assert_eq!(journals.len(), 2);
    assert_eq!(journals[0].letter, 'C');
    assert_eq!(
        journals[0].state,
        JournalState {
            journal_id: 7,
            next_usn: 99
        }
    );
    assert_eq!(journals[1].letter, 'D');
    assert_eq!(snapshot.len(), 3);
    let rows = snapshot.iter().collect::<Vec<_>>();
    // The lowercase arena is rebuilt from the stored names
    assert_eq!(rows[0].name(), "Alpha.txt");
    assert_eq!(rows[0].name_lower(), "alpha.txt");
    assert_eq!(rows[0].source(), 42);
    assert!(rows[0].flags().is_priority());
    assert!(rows[2].flags().is_directory());
    assert_eq!(rows[1].parent(), 1);

    std::fs::remove_file(path).expect("clean temp file");
}

#[test]
fn rejects_wrong_rules_hash() {
    let path = save_sample("hash.bin");
    let err = load_from(&path, 43).expect_err("hash mismatch must fail");
    assert!(format!("{err}").contains("rules"));
    std::fs::remove_file(path).expect("clean temp file");
}

#[test]
fn rejects_truncated_file() {
    let path = save_sample("truncated.bin");
    let bytes = std::fs::read(&path).expect("read cache");
    std::fs::write(&path, &bytes[..bytes.len() - 6]).expect("truncate cache");
    assert!(load_from(&path, 42).is_err());
    std::fs::remove_file(path).expect("clean temp file");
}

#[test]
fn rejects_bit_flip() {
    let path = save_sample("bitflip.bin");
    let mut bytes = std::fs::read(&path).expect("read cache");
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0xff;
    std::fs::write(&path, bytes).expect("write cache");
    assert!(load_from(&path, 42).is_err());
    std::fs::remove_file(path).expect("clean temp file");
}

#[test]
fn rejects_absurd_segment_counts() {
    let path = temp_path("segments.bin");
    let _ = std::fs::remove_file(&path);
    save_to(&path, &sample_snapshot(), 42, &[]).expect("save cache");
    let mut bytes = std::fs::read(&path).expect("read cache");
    // magic + version + rules hash + journal count (no journal entries)
    let count_offset = MAGIC.len() + 1 + 8 + 4;
    bytes[count_offset..count_offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let len = bytes.len();
    let crc = crc32fast::hash(&bytes[..len - 4]);
    bytes[len - 4..].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(&path, bytes).expect("write cache");

    let err = load_from(&path, 42).expect_err("absurd count must fail");
    assert!(format!("{err}").contains("segments"));
    std::fs::remove_file(path).expect("clean temp file");
}

#[test]
fn rejects_wrong_version_with_a_valid_checksum() {
    let path = save_sample("version.bin");
    let mut bytes = std::fs::read(&path).expect("read cache");
    bytes[MAGIC.len()] = VERSION.wrapping_add(1);
    // Keep the CRC valid so the version check is what rejects the file
    let len = bytes.len();
    let crc = crc32fast::hash(&bytes[..len - 4]);
    bytes[len - 4..].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(&path, bytes).expect("write cache");

    let err = load_from(&path, 42).expect_err("wrong version must fail");
    assert!(format!("{err}").contains("version"));
    std::fs::remove_file(path).expect("clean temp file");
}

#[test]
#[ignore = "writes a 5M-row cache; run manually for the cold-start budget"]
fn five_million_rows_load_under_the_budget() {
    let mut builder = SegmentBuilder::new();
    for i in 0..5_000_000u64 {
        let name = format!("f{i}.txt");
        builder.push(i + 1, 0, RowFlags::default(), &name, &name.to_lowercase());
    }
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));

    let path = temp_path("five-million.bin");
    save_to(&path, &snapshot, 42, &[]).expect("save cache");
    let started = std::time::Instant::now();
    let loaded = load_from(&path, 42)
        .expect("load cache")
        .expect("cache exists");
    let elapsed = started.elapsed();
    println!("5M-row cache load: {} ms", elapsed.as_millis());

    assert_eq!(loaded.0.len(), 5_000_000);
    // The budget only applies to the shipping (release) build
    if !cfg!(debug_assertions) {
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "cold start budget exceeded: {elapsed:?}"
        );
    }
    let _ = std::fs::remove_file(path);
}

#[test]
fn missing_file_is_not_an_error() {
    let path = temp_path("missing.bin");
    let _ = std::fs::remove_file(&path);
    assert!(load_from(&path, 42).expect("load cache").is_none());
}
