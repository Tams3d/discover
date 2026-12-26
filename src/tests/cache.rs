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
            .with_directory(position == 2)
            .with_pruned(position == 1);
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
    assert!(rows[1].flags().is_pruned());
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

struct RawSegment {
    keys: Vec<u64>,
    parents: Vec<u64>,
    flags: Vec<u8>,
    sources: Vec<u128>,
    names: Vec<u8>,
    offsets: Vec<u32>,
}

impl RawSegment {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(self.keys.len() as u32).to_le_bytes());
        for key in &self.keys {
            out.extend_from_slice(&key.to_le_bytes());
        }
        for parent in &self.parents {
            out.extend_from_slice(&parent.to_le_bytes());
        }
        out.extend_from_slice(&self.flags);
        for source in &self.sources {
            out.extend_from_slice(&(*source as u64).to_le_bytes());
        }
        for source in &self.sources {
            out.push((*source >> 64) as u8);
        }
        out.extend_from_slice(&(self.names.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.names);
        out.extend_from_slice(&(self.offsets.len() as u32).to_le_bytes());
        for offset in &self.offsets {
            out.extend_from_slice(&offset.to_le_bytes());
        }
        out
    }
}

fn write_payload(path: &Path, payload: &[u8]) {
    let mut bytes = payload.to_vec();
    let crc = crc32fast::hash(payload);
    bytes.extend_from_slice(&crc.to_le_bytes());
    std::fs::write(path, bytes).expect("write raw cache");
}

fn raw_cache(segments: &[RawSegment], trailing: bool) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(MAGIC);
    payload.push(VERSION);
    payload.extend_from_slice(&42u64.to_le_bytes());
    payload.extend_from_slice(&0u32.to_le_bytes());
    payload.extend_from_slice(&(segments.len() as u32).to_le_bytes());
    for segment in segments {
        payload.extend_from_slice(&segment.encode());
    }
    if trailing {
        payload.push(0);
    }
    payload
}

fn single_segment(keys: Vec<u64>, parents: Vec<u64>, names: &str, offsets: Vec<u32>) -> RawSegment {
    let count = keys.len();
    RawSegment {
        keys,
        parents,
        flags: vec![0; count],
        sources: vec![0; count],
        names: names.as_bytes().to_vec(),
        offsets,
    }
}

#[test]
fn rejects_invalid_utf8_names_with_a_valid_checksum() {
    let path = temp_path("utf8.bin");
    let segment = RawSegment {
        keys: vec![1],
        parents: vec![0],
        flags: vec![0],
        sources: vec![0],
        names: vec![0xff, 0xfe],
        offsets: vec![0, 2],
    };
    write_payload(&path, &raw_cache(&[segment], false));
    let err = load_from(&path, 42).expect_err("invalid UTF-8 must fail");
    assert!(format!("{err}").contains("truncated segment"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn rejects_non_increasing_keys() {
    let path = temp_path("keys.bin");
    let segment = single_segment(vec![2, 1], vec![0, 0], "ab", vec![0, 1, 2]);
    write_payload(&path, &raw_cache(&[segment], false));
    let err = load_from(&path, 42).expect_err("unsorted keys must fail");
    assert!(format!("{err}").contains("truncated segment"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn rejects_bad_name_offsets() {
    let path = temp_path("offsets.bin");
    let segment = single_segment(vec![1], vec![0], "ab", vec![0, 3]);
    write_payload(&path, &raw_cache(&[segment], false));
    assert!(load_from(&path, 42).is_err());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn rejects_duplicate_row_ids_across_segments() {
    let path = temp_path("duplicate.bin");
    let first = single_segment(vec![1], vec![0], "a", vec![0, 1]);
    let second = single_segment(vec![1], vec![0], "b", vec![0, 1]);
    write_payload(&path, &raw_cache(&[first, second], false));
    let err = load_from(&path, 42).expect_err("duplicate ids must fail");
    assert!(format!("{err}").contains("duplicate row id"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn rejects_parent_cycles_and_missing_parents() {
    let path = temp_path("cycle.bin");
    let cycle = single_segment(vec![1, 2], vec![2, 1], "ab", vec![0, 1, 2]);
    write_payload(&path, &raw_cache(&[cycle], false));
    let err = load_from(&path, 42).expect_err("cycle must fail");
    assert!(format!("{err}").contains("parent cycle"));

    let missing = single_segment(vec![1], vec![99], "a", vec![0, 1]);
    write_payload(&path, &raw_cache(&[missing], false));
    let err = load_from(&path, 42).expect_err("missing parent must fail");
    assert!(format!("{err}").contains("missing parent"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn rejects_trailing_data() {
    let path = temp_path("trailing.bin");
    let segment = single_segment(vec![1], vec![0], "a", vec![0, 1]);
    write_payload(&path, &raw_cache(&[segment], true));
    let err = load_from(&path, 42).expect_err("trailing data must fail");
    assert!(format!("{err}").contains("trailing data"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn skips_empty_segments_when_writing() {
    let path = temp_path("empty-segment.bin");
    let _ = std::fs::remove_file(&path);
    let mut snapshot = sample_snapshot();
    snapshot.push(Arc::new(SegmentBuilder::new().finish()));
    save_to(&path, &snapshot, 42, &[]).expect("save cache");
    let (loaded, _) = load_from(&path, 42)
        .expect("load cache")
        .expect("cache exists");
    assert_eq!(loaded.len(), 3);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn concurrent_saves_leave_a_loadable_cache() {
    let path = temp_path("concurrent.bin");
    let _ = std::fs::remove_file(&path);
    let snapshot = Arc::new(sample_snapshot());
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            let snapshot = Arc::clone(&snapshot);
            std::thread::spawn(move || save_to(&path, &snapshot, 42, &[]))
        })
        .collect();
    for handle in handles {
        handle.join().expect("thread").expect("save cache");
    }
    let (loaded, _) = load_from(&path, 42)
        .expect("load cache")
        .expect("cache exists");
    assert_eq!(loaded.len(), 3);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn failed_replace_cleans_up_the_temporary_file() {
    let path = temp_path("rename-fail.bin");
    let _ = std::fs::remove_file(&path);
    std::fs::create_dir_all(&path).expect("create blocking directory");
    let result = save_to(&path, &sample_snapshot(), 42, &[]);
    assert!(result.is_err());
    assert!(!path.with_extension("bin.tmp").exists());
    let _ = std::fs::remove_dir_all(&path);
}

#[test]
fn rejects_oversized_file() {
    let path = temp_path("oversized.bin");
    let _ = std::fs::remove_file(&path);
    let file = std::fs::File::create(&path).expect("create cache");
    file.set_len(MAX_CACHE_BYTES + 1).expect("extend cache");
    let err = load_from(&path, 42).expect_err("oversized file must fail");
    assert!(format!("{err}").contains("too large"));
    let _ = std::fs::remove_file(&path);
}
