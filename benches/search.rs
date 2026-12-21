//! Search benchmarks over synthetic index snapshots

use std::hint::black_box;
use std::sync::Arc;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};

use discover::index::{RowFlags, SegmentBuilder, Snapshot};
use discover::search::search_snapshot;

/// Builds a synthetic index of `rows` entries with short names
fn synthetic_snapshot(rows: usize) -> Snapshot {
    let mut builder = SegmentBuilder::new();
    for i in 0..rows {
        let name = format!("f{i}.txt");
        builder.push(
            (i + 1) as u64,
            0,
            RowFlags::default(),
            &name,
            &name.to_lowercase(),
        );
    }
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    snapshot
}

fn bench_search(c: &mut Criterion) {
    let mut group = c.benchmark_group("search_snapshot");
    group.sample_size(10);

    for rows in [1_000_000usize, 5_000_000, 10_000_000] {
        let snapshot = synthetic_snapshot(rows);
        group.bench_with_input(
            BenchmarkId::from_parameter(rows),
            &snapshot,
            |b, snapshot| {
                b.iter(|| black_box(search_snapshot(snapshot, "f123456", 8, None)));
            },
        );
    }

    group.finish();
}

criterion_group!(benches, bench_search);
criterion_main!(benches);
