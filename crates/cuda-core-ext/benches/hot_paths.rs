//! Criterion micro-benchmarks for `cuda-core-ext` host-side hot paths (`BK:PROFILE`).
//!
//! **What.** Measures `teardown::check` on the zero-error fast path (invoked in every wrapper
//! `Drop`) and `media::psnr_u8` on a 1080p monochrome plane.

#![expect(
    missing_docs,
    reason = "criterion_group! macro generates a public bench entrypoint without doc comments"
)]

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use cuda_core_ext::media::psnr_u8;
use cuda_core_ext::teardown::{self, Library};

fn bench_cuda_core_ext(c: &mut Criterion) {
    let mut group = c.benchmark_group("cuda_core_ext");

    group.bench_function("teardown_check_success_fast_path", |b| {
        b.iter(|| {
            teardown::check(
                Library::Cublas,
                "cublasDestroy_v2",
                black_box(0),
                black_box(0),
            );
        });
    });

    let len = 1920usize * 1080usize;
    let a: Vec<u8> = (0..len)
        .map(|i| (i.wrapping_mul(31) & 0xff) as u8)
        .collect();
    let mut b_buf = a.clone();
    for (idx, px) in b_buf.iter_mut().enumerate().step_by(17) {
        *px = px.wrapping_add(((idx & 3) as u8).saturating_add(1));
    }

    group.throughput(Throughput::Bytes(len as u64));
    group.bench_function("media_psnr_u8_1080p", |b| {
        b.iter(|| black_box(psnr_u8(black_box(&a), black_box(&b_buf))));
    });

    group.finish();
}

criterion_group!(benches, bench_cuda_core_ext);
criterion_main!(benches);
