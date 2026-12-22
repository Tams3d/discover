use proptest::prelude::*;

use super::*;

fn name_bytes(name: &str) -> Vec<u8> {
    name.encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

fn v2_record(file: u64, parent: u64, name: &str) -> Vec<u8> {
    let name = name_bytes(name);
    let mut record = vec![0u8; V2_HEADER];
    record[0..4].copy_from_slice(&((V2_HEADER + name.len()) as u32).to_le_bytes());
    record[4..6].copy_from_slice(&2u16.to_le_bytes());
    record[8..16].copy_from_slice(&file.to_le_bytes());
    record[16..24].copy_from_slice(&parent.to_le_bytes());
    record[24..32].copy_from_slice(&7i64.to_le_bytes());
    record[32..40].copy_from_slice(&11i64.to_le_bytes());
    record[40..44].copy_from_slice(&1u32.to_le_bytes());
    record[52..56].copy_from_slice(&0x20u32.to_le_bytes());
    record[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
    record[58..60].copy_from_slice(&(V2_HEADER as u16).to_le_bytes());
    record.extend_from_slice(&name);
    record
}

fn v3_record(file: (u64, u64), parent: (u64, u64), name: &str) -> Vec<u8> {
    let name = name_bytes(name);
    let mut record = vec![0u8; V3_HEADER];
    record[0..4].copy_from_slice(&((V3_HEADER + name.len()) as u32).to_le_bytes());
    record[4..6].copy_from_slice(&3u16.to_le_bytes());
    record[8..16].copy_from_slice(&file.0.to_le_bytes());
    record[16..24].copy_from_slice(&file.1.to_le_bytes());
    record[24..32].copy_from_slice(&parent.0.to_le_bytes());
    record[32..40].copy_from_slice(&parent.1.to_le_bytes());
    record[40..48].copy_from_slice(&5i64.to_le_bytes());
    record[48..56].copy_from_slice(&9i64.to_le_bytes());
    record[56..60].copy_from_slice(&2u32.to_le_bytes());
    record[68..72].copy_from_slice(&0x10u32.to_le_bytes());
    record[72..74].copy_from_slice(&(name.len() as u16).to_le_bytes());
    record[74..76].copy_from_slice(&(V3_HEADER as u16).to_le_bytes());
    record.extend_from_slice(&name);
    record
}

fn buffer(records: &[Vec<u8>]) -> Vec<u8> {
    let mut out = 123u64.to_le_bytes().to_vec();
    for record in records {
        out.extend_from_slice(record);
    }
    out
}

#[test]
fn parses_v2_record_and_masks_sequence_number() {
    let file = (7u64 << 48) | 42;
    let parent = (3u64 << 48) | 5;
    let bytes = buffer(&[v2_record(file, parent, "hello.txt")]);

    assert_eq!(next_file_reference(&bytes), Some(123));

    let records = Records::new(&bytes).collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    let record = records[0];
    assert_eq!(record.major_version, 2);
    assert_eq!(record.file.record_number(), 42);
    assert_eq!(record.parent.record_number(), 5);
    assert_eq!(record.name_lossy(), "hello.txt");
    assert_eq!(record.attributes, 0x20);
    assert_eq!(record.reason, 1);
}

#[test]
fn parses_v3_record_with_128_bit_references() {
    let file = ((9u64 << 48) | 900, 77);
    let bytes = buffer(&[v3_record(file, (4, 0), "unicode-π.txt")]);

    let records = Records::new(&bytes).collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    let record = records[0];
    assert_eq!(record.major_version, 3);
    assert_eq!(record.file.record_number(), 900);
    assert_eq!(record.file.high(), 77);
    assert_eq!(record.name_lossy(), "unicode-π.txt");
}

#[test]
fn truncated_buffer_stops_without_panic() {
    let mut bytes = buffer(&[v2_record(1, 2, "one.txt"), v2_record(3, 4, "two.txt")]);
    bytes.truncate(bytes.len() - 4);

    let records = Records::new(&bytes).collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].name_lossy(), "one.txt");
}

#[test]
fn zero_length_record_stops_iterator() {
    let mut bytes = 0u64.to_le_bytes().to_vec();
    bytes.extend_from_slice(&[0u8; 8]);

    assert_eq!(Records::new(&bytes).next(), None);
}

#[test]
fn odd_name_length_is_skipped() {
    let mut bad = v2_record(1, 2, "ab");
    bad[56..58].copy_from_slice(&3u16.to_le_bytes());

    let bytes = buffer(&[bad, v2_record(3, 4, "ok.txt")]);
    let records = Records::new(&bytes).collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].name_lossy(), "ok.txt");
}

#[test]
fn unknown_version_is_skipped() {
    let mut unknown = v2_record(1, 2, "x");
    unknown[4..6].copy_from_slice(&4u16.to_le_bytes());

    let bytes = buffer(&[unknown, v2_record(3, 4, "ok")]);
    let records = Records::new(&bytes).collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].name_lossy(), "ok");
}

#[test]
fn parses_multi_record_buffer() {
    let bytes = buffer(&[
        v2_record(1, 2, "a.txt"),
        v3_record((3, 0), (4, 0), "b.txt"),
        v2_record(5, 6, "c.txt"),
    ]);
    let names = Records::new(&bytes)
        .map(|record| record.name_lossy())
        .collect::<Vec<_>>();
    assert_eq!(names, ["a.txt", "b.txt", "c.txt"]);
}

#[test]
fn next_usn_and_file_reference_read_the_header() {
    let bytes = buffer(&[]);
    assert_eq!(next_usn(&bytes), Some(123));
    assert_eq!(next_file_reference(&bytes), Some(123));
    assert_eq!(next_usn(&bytes[..7]), None);
    assert_eq!(next_file_reference(&bytes[..7]), None);
}

#[test]
fn record_length_below_the_common_header_stops_iteration() {
    let mut bytes = buffer(&[]);
    bytes.extend_from_slice(&4u32.to_le_bytes());
    bytes.extend_from_slice(&[0u8; 4]);
    assert_eq!(Records::new(&bytes).next(), None);
}

#[test]
fn absurd_record_length_stops_iteration() {
    let mut bytes = buffer(&[]);
    bytes.extend_from_slice(&u32::MAX.to_le_bytes());
    bytes.extend_from_slice(&[0u8; 16]);
    assert_eq!(Records::new(&bytes).next(), None);
}

#[test]
fn short_header_record_is_skipped() {
    let mut short = v2_record(1, 2, "short");
    short[0..4].copy_from_slice(&40u32.to_le_bytes());
    short.truncate(40);
    let bytes = buffer(&[short, v2_record(3, 4, "ok.txt")]);
    let records = Records::new(&bytes).collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].name_lossy(), "ok.txt");
}

#[test]
fn short_v3_header_record_is_skipped() {
    let mut short = v3_record((1, 0), (2, 0), "short");
    short[0..4].copy_from_slice(&70u32.to_le_bytes());
    short.truncate(70);
    let bytes = buffer(&[short, v2_record(3, 4, "ok.txt")]);
    let records = Records::new(&bytes).collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].name_lossy(), "ok.txt");
}

#[test]
fn name_overlapping_the_header_is_rejected() {
    let mut bad = v2_record(1, 2, "bad.txt");
    bad[58..60].copy_from_slice(&10u16.to_le_bytes());
    let bytes = buffer(&[bad, v2_record(3, 4, "ok.txt")]);
    let records = Records::new(&bytes).collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].name_lossy(), "ok.txt");
}

#[test]
fn name_past_the_record_end_is_rejected() {
    let mut bad = v2_record(1, 2, "bad.txt");
    bad[56..58].copy_from_slice(&64u16.to_le_bytes());
    let bytes = buffer(&[bad, v2_record(3, 4, "ok.txt")]);
    let records = Records::new(&bytes).collect::<Vec<_>>();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].name_lossy(), "ok.txt");
}

proptest! {
    #[test]
    fn parser_never_panics_on_random_bytes(bytes in proptest::collection::vec(any::<u8>(), 0..8192)) {
        let mut count = 0usize;
        for _record in Records::new(&bytes) {
            count += 1;
            // Every record consumes at least the common header, so the
            // iterator must terminate well before this bound
            prop_assert!(count <= bytes.len() / COMMON_HEADER + 1);
        }
    }
}
