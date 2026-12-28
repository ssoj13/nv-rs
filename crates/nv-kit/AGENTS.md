# `nv-kit` Agent Guide

## What & Why
`crates/nv-kit/` is the 100% open-source, headless RTX application utility crate of `nv-rs` (`[lib] path = "src/nv_kit.rs"`). It is the Single Source of Truth (SSOT) shared by `nv-rs/crates/nv-demo` and companion repository `csg-rs/crates/csg-render-optix`, eliminating ~5,500 LOC of duplicated GPU export, bloom, profiling, NVTX3, and OptiX SDK discovery code.

## Feature Flags & Dependencies
- `default = []` (strictly zero `wgpu`, zero `ngx`, zero GUI/windowing dependencies).
- `ngx`: enables `nv_ngx::dlss_rr_availability` / `nv_ngx::dlss_sr_availability` probes in `profiler::Profiler`.
- `wgpu`: enables `gpu_export::SourcePixelFormat::from_wgpu`.
- **Zero private git dependencies**: depends only on workspace NVIDIA wrapper crates, crates.io `cuda-core`/`cuda-bindings`, and public crates.io crates (`png`, optional `wgpu`, `cc` build-dep). Zero Lean 4 / `cuda-oxide` build dependency (embedded `sm_75` PTX).

## Dataflow
```text
nv-kit::optix_sdk (re-export of nv_loader::optix_sdk)
  -> build.rs & runtime NVRTC <optix.h> include discovery

nv-kit::gpu_export
  -> NVRTC PTX disk cache (load_ptx_cached / compile_ptx_cached / PtxCompileSpec)
  -> Color-convert CUDA kernels (RGBA8 / scRGB F16 / Linear F32 -> RGB8 / NV12 / P010 PQ10)
  -> nvJPEG still export / PNG still export / NVENC H.264 & HEVC VideoRecorder -> mp4_muxer::Mp4Muxer

nv-kit::verified_ptx (embedded Lean 4 #[verify] sm_75 PTX, 0 trap, 37 bounds checks elided)
  -> nv-kit::fft_bloom (compute_psf_norm, normalize_psf_spectrum, freq_mul_psf_plane)
  -> + Headerless NVRTC 2D kernels -> nv-cufft 2D R2C/C2R diffraction bloom (F32 & F16 HDR)

nv-kit::profiler + nv-kit::nvtx (+ nvtx_shim.c via build.rs)
  -> 3-slot cuEventQuery GpuPassProfiler + NVML + CUPTI + optional NGX probes + NVTX3 ranges
```

## Module Map
- `src/nv_kit.rs`: Crate root exporting `fft_bloom`, `gpu_export`, `mp4_muxer`, `nvtx`, `profiler`, `verified_ptx`, and re-exporting `nv_loader::optix_sdk`.
- `src/mp4_muxer.rs`: Zero-dependency ISO BMFF (`ftyp`/`mdat`/`moov`/`avc1`/`hvc1`/`colr`/`mdcv`/`clli`) muxer with atomic `.partial` temp-file staging and `create_dir_all`.
- `src/gpu_export.rs`: `VideoRecorder` (NVENC H.264/HEVC), `save_jpeg_from_rgba8`/`save_jpeg_from_pitched` (nvJPEG), `save_png_from_rgba8`, `write_bytes_atomic`, and content-addressed NVRTC PTX disk cache.
- `src/verified_ptx.rs` + `src/verified_kernels_sm75.ptx`: Embedded Lean 4 verified `sm_75` PTX (`14.7 KiB`, `0 trap`) from `device/verified-kernels`, NUL-terminated CUDA module loader, and host launch-contract validators.
- `src/fft_bloom.rs`: Stream-bound `FftBloomPass` (`apply` F32 and `apply_f16` zero-copy FP16 HDR) running Lean-verified 1D spectrum kernels from `verified_ptx` plus headerless 2D NVRTC kernels and `nv_cufft::Scratch`.
- `src/profiler.rs`: `RingBuffer<N>`, 3-slot non-stalling `GpuPassProfiler`, `FrameTimings`, `GpuSnapshot`, and `Profiler` (NVML/CUPTI/optional NGX).
- `src/nvtx.rs` + `nvtx_shim.c` + `build.rs`: Optional header-only NVTX3 ranges (`cfg(has_nvtx3)` when `<nvtx3/nvToolsExt.h>` is found, inline Rust no-ops otherwise).

## Traps (Audited 2026-12-09 — closed in `10dd143`, see `CHANGELOG.md`)
- **Feature isolation**: verify all 4 feature combinations (`default`, `ngx`, `wgpu`, `ngx,wgpu`) with `cargo clippy -p nv-kit --all-targets -- -D warnings`. `csg-render-optix --no-default-features` relies on `nv-kit` having `default = []` with zero `wgpu` dependency.
- **CUDA context & stream contracts**: every CUDA handle/event method must bind its `Arc<CudaContext>` (`bind_to_thread()`) on entry and in `Drop`; `FftBloomPass` must synchronize its *previous* `self.scratch.stream()` before tearing down plans/buffers on resize or `Drop`, and validate `same_stream` on reuse (`BH3-01`, `BH3-02`).
- **Cross-compilation in `build.rs`**: always check `CARGO_CFG_TARGET_OS` rather than host `cfg!(target_os = ...)` (`BH3-05`).
- **Headerless NVRTC**: `FFT_BLOOM_CU` and `gpu_export` color-conversion kernels must never `#include` external headers so NVRTC compiles with empty `include_dirs`.
- **Rustdoc cleanliness**: keep `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps -p nv-kit -p nv-loader --all-features` free of `private_intra_doc_links` (`BH3-22`).
