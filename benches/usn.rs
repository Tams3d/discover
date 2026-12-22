//! USN record parsing benchmarks

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};

use discover::index::usn::Records;

/// Builds a buffer of `records` V2 records after the 8-byte header
fn synthetic_buffer(records: usize) -> Vec<u8> {
    let name = "document_final_v2.docx"
        .encode_utf16()
        .collect::<Vec<u16>>();
    let name_bytes = name
        .iter()
        .flat_map(|unit| unit.to_le_bytes())
        .collect::<Vec<u8>>();
    let record_len = 60 + name_bytes.len();

    let mut buffer = 0u64.to_le_bytes().to_vec();
    for _ in 0..records {
        let start = buffer.len();
        buffer.resize(start + record_len, 0);
        buffer[start..start + 4].copy_from_slice(&(record_len as u32).to_le_bytes());
        buffer[start + 4..start + 6].copy_from_slice(&2u16.to_le_bytes());
        buffer[start + 8..start + 16].copy_from_slice(&1u64.to_le_bytes());
        buffer[start + 16..start + 24].copy_from_slice(&1u64.to_le_bytes());
        buffer[start + 56..start + 58].copy_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        buffer[start + 58..start + 60].copy_from_slice(&60u16.to_le_bytes());
        buffer[start + 60..start + record_len].copy_from_slice(&name_bytes);
    }
    buffer
}

fn bench_usn(c: &mut Criterion) {
    let mut group = c.benchmark_group("usn_parse");
    for records in [1_000usize, 10_000, 100_000] {
        let buffer = synthetic_buffer(records);
        group.throughput(Throughput::Elements(records as u64));
        group.bench_with_input(
            BenchmarkId::from_parameter(records),
            &buffer,
            |b, buffer| {
                b.iter(|| black_box(Records::new(buffer).count()));
            },
        );
    }
    group.finish();
}

criterion_group!(benches, bench_usn);
criterion_main!(benches);
