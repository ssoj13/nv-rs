//! Criterion micro-benchmarks for `nv-loader` hot paths (`BK:PROFILE`).
//!
//! **What.** Measures steady-state latency of `glob_match`, `diag::is_enabled`, and
//! `diag::record_gpu_alloc`/`record_gpu_free` so loader and telemetry guards stay sub-nanosecond
//! / single-digit-nanosecond when called on every wrapper entry point.

#![expect(
    missing_docs,
    reason = "criterion_group! macro generates a public bench entrypoint without doc comments"
)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use nv_loader::diag::{self, Level};

fn bench_nv_loader(c: &mut Criterion) {
    let mut group = c.benchmark_group("nv_loader");

    group.bench_function("glob_match_dll_versioned", |b| {
        b.iter(|| {
            black_box(nv_loader::glob_match(
                black_box("cublas64_*.dll"),
                black_box("cublas64_13.dll"),
            ))
        });
    });

    diag::set_level(Level::Off);
    group.bench_function("diag_is_enabled_off", |b| {
        b.iter(|| black_box(diag::is_enabled(black_box(Level::Trace))));
    });

    group.bench_function("diag_gpu_alloc_free_pair", |b| {
        b.iter(|| {
            diag::record_gpu_alloc(black_box(4096));
            diag::record_gpu_free(black_box(4096));
        });
    });

    group.finish();
}

criterion_group!(benches, bench_nv_loader);
criterion_main!(benches);
