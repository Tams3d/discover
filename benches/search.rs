use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};

use discover::search::{FileEntry, search_stream};

/// Builds a synthetic index of `rows` entries with short names and paths.
fn synthetic_index(rows: usize) -> (Vec<FileEntry>, Vec<FileEntry>) {
    let mut priority = Vec::with_capacity(rows / 4);
    let mut regular = Vec::with_capacity(rows - rows / 4);
    for i in 0..rows {
        let name = format!("f{i}.txt");
        let path = format!("C:\\d{i}\\{name}");
        let entry = FileEntry {
            name_lower: name.to_lowercase(),
            name,
            path,
        };
        if i % 4 == 0 {
            priority.push(entry);
        } else {
            regular.push(entry);
        }
    }
    (priority, regular)
}

fn bench_search(c: &mut Criterion) {
    let mut group = c.benchmark_group("search_stream");
    group.sample_size(10);

    for rows in [1_000_000usize, 5_000_000, 10_000_000] {
        let (priority, regular) = synthetic_index(rows);
        group.bench_with_input(
            BenchmarkId::from_parameter(rows),
            &(priority, regular),
            |b, (priority, regular)| {
                b.iter(|| black_box(search_stream(priority, regular, "f123456", 8, None, |_| {})));
            },
        );
    }

    group.finish();
}

criterion_group!(benches, bench_search);
criterion_main!(benches);
