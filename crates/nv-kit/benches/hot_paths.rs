//! Criterion micro-benchmarks for `nv-kit` host-side hot paths (`BK:PROFILE`).
//!
//! **What.** Measures steady-state CPU throughput of 1080p pitched RGBA8 unpack (reusing `dst`),
//! 32 KiB shader `ptx_cache_key_128` hashing, and H.264 Annex-B -> AVCC MP4 frame muxing.

#![expect(
    missing_docs,
    reason = "criterion_group! macro generates a public bench entrypoint without doc comments"
)]

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use nv_kit::gpu_export::{SourcePixelFormat, ptx_cache_key_128, unpack_pitched_to_rgba8};
use nv_kit::mp4_muxer::{Mp4Muxer, VideoProfile};

fn bench_nv_kit(c: &mut Criterion) {
    let mut group = c.benchmark_group("nv_kit");

    // 1. 1080p RGBA8 pitched unpack (256-byte row alignment -> 1920 px = 7680 B, already aligned;
    //    test 1924 px pitch to force row-by-row copy path).
    let (w, h, pitch_px) = (1920u32, 1080u32, 1984u32);
    let src = vec![0x7Au8; (pitch_px as usize) * (h as usize) * 4];
    let mut dst = Vec::with_capacity((w as usize) * (h as usize) * 4);
    group.throughput(Throughput::Bytes((w as u64) * (h as u64) * 4));
    group.bench_function("unpack_pitched_rgba8_1080p", |b| {
        b.iter(|| {
            unpack_pitched_to_rgba8(
                black_box(&src),
                &mut dst,
                w,
                h,
                pitch_px,
                SourcePixelFormat::Rgba8,
            )
            .expect("unpack");
            black_box(dst.len())
        });
    });

    // 2. Content-addressed PTX cache key on a 32 KiB CUDA kernel source.
    let shader =
        "extern \"C\" __global__ void k(float* p) { p[threadIdx.x] += 1.0f; }\n".repeat(480);
    group.throughput(Throughput::Bytes(shader.len() as u64));
    group.bench_function("ptx_cache_key_128_32kib", |b| {
        b.iter(|| {
            black_box(ptx_cache_key_128(
                black_box("raytracer"),
                black_box("sm_86"),
                black_box(13030),
                black_box(&shader),
                black_box(&[]),
            ))
        });
    });

    // 3. MP4 Annex-B -> AVCC muxing on synthetic 16 KiB P-frame packet.
    let tmp_path = std::env::temp_dir().join(format!("nv_kit_bench_{}.mp4", std::process::id()));
    let idr: [u8; 25] = [
        0, 0, 0, 1, 0x67, 0x42, 0xC0, 0x1F, 0xDA, // SPS
        0, 0, 0, 1, 0x68, 0xCE, 0x38, 0x80, // PPS
        0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, // IDR
    ];
    let mut p_frame = vec![0x5Au8; 16 * 1024];
    p_frame[0..5].copy_from_slice(&[0, 0, 0, 1, 0x41]);
    let mut mux = Mp4Muxer::create(&tmp_path, 1920, 1080, VideoProfile::SdrH264).expect("muxer");
    mux.write_annexb_frame(&idr, 1500).expect("idr");

    group.throughput(Throughput::Bytes(p_frame.len() as u64));
    group.bench_function("mp4_muxer_write_16kib_pframe", |b| {
        b.iter(|| {
            mux.write_annexb_frame(black_box(&p_frame), 1500)
                .expect("write_annexb_frame");
        });
    });
    let _ = mux.finish();
    let _ = std::fs::remove_file(&tmp_path);

    group.finish();
}

criterion_group!(benches, bench_nv_kit);
criterion_main!(benches);
