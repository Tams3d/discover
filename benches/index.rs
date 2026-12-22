//! Index building and lookup benchmarks

use std::hint::black_box;
use std::sync::Arc;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};

use discover::index::{RowFlags, RowId, SegmentBuilder, Snapshot};

/// Builds a snapshot where every row has a shallow parent chain
fn synthetic_snapshot(rows: usize) -> Snapshot {
    let mut builder = SegmentBuilder::new();
    for i in 0..rows {
        let name = format!("f{i}.txt");
        // A parent always comes before its child, and the chain stays shallow
        let parent = (i as RowId) / 10;
        builder.push(
            (i + 1) as RowId,
            parent,
            RowFlags::default(),
            &name,
            &name.to_lowercase(),
        );
    }
    let mut snapshot = Snapshot::default();
    snapshot.push(Arc::new(builder.finish()));
    snapshot
}

fn bench_index(c: &mut Criterion) {
    let mut group = c.benchmark_group("index");
    group.sample_size(10);

    for rows in [100_000usize, 1_000_000] {
        group.bench_with_input(BenchmarkId::new("build", rows), &rows, |b, &rows| {
            b.iter(|| {
                let mut builder = SegmentBuilder::new();
                for i in 0..rows {
                    let name = format!("f{i}.txt");
                    builder.push(
                        (i + 1) as RowId,
                        0,
                        RowFlags::default(),
                        &name,
                        &name.to_lowercase(),
                    );
                }
                black_box(builder.finish())
            });
        });

        let snapshot = synthetic_snapshot(rows);
        group.bench_with_input(
            BenchmarkId::new("lookup", rows),
            &snapshot,
            |b, snapshot| {
                let mut id = 1u64;
                b.iter(|| {
                    id = id % (rows as u64) + 1;
                    black_box(snapshot.row(id).map(|row| row.name().len()))
                });
            },
        );
        group.bench_with_input(BenchmarkId::new("path", rows), &snapshot, |b, snapshot| {
            b.iter(|| black_box(snapshot.path(rows as u64)))
        });
    }

    group.finish();
}

criterion_group!(benches, bench_index);
criterion_main!(benches);
