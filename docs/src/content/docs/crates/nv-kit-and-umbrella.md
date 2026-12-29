---
title: nv-kit & Umbrella Crate (nv-rs)
description: Headless multi-SDK RTX utilities (nv-kit) with Lean 4 verified PTX kernels and the single-dependency opt-in umbrella facade crate (nv-rs).
sidebar:
  order: 4
---

Beyond the 1:1 SDK wrapper crates, the workspace provides two higher-level crates for downstream Rust applications: **`nv-kit`** (headless shared RTX application utilities) and **`nv-rs`** (the single-dependency opt-in umbrella facade).

---

## `nv-kit` (Headless RTX Application Utilities)

`nv-kit` (`crates/nv-kit`) is the 100% open-source Single Source of Truth for multi-SDK RTX utilities shared across `nv-demo`, `csg-render-optix`, and downstream CUDA/OptiX applications. It carries zero GUI or private dependencies, with optional `ngx` and `wgpu` Cargo features.

### Modules

| Module | Purpose |
|---|---|
| `mp4_muxer` | Pure-Rust, zero-dependency ISO BMFF MP4 muxer for H.264 SDR (`avc1`) and HEVC PQ10 HDR10 (`hvc1`), plus crash-safe atomic `PartialFile` helpers. |
| `gpu_export` | Hardware `VideoRecorder` (NVENC H.264/HEVC MP4 recording — executes Lean 4 verified `sm_75` `rgba8_to_luma_bt709` + `rgba8_to_nv12_uv_row` PTX with an 8-entry CUDA Graph cache for `SdrH264` + `Rgba8` without runtime NVRTC compilation), `JpegExporter` (reusable nvJPEG still capture), `write_bytes_atomic`, and a content-addressed NVRTC PTX disk cache (`nv-kit/ptx_cache_v1`). |
| `fft_bloom` | Stream-bound 2D cuFFT optical diffraction bloom pass (`FftBloomPass`, supporting `float4` and zero-copy `f16` HDR) executing the formally proven `sm_75` PSF/spectrum kernels from `verified_ptx` with `!isfinite` radiance sanitization. |
| `verified_ptx` | Embeds the pre-compiled Lean 4 `#[verify]` `sm_75` PTX (`14.7 KiB`, `0 trap`, all 37 bounds checks elided) from `device/verified-kernels` together with host launch-contract validators — imposing zero Lean or `cuda-oxide` build dependency on crates.io consumers. |
| `profiler` | Non-stalling 3-slot CUDA event `GpuPassProfiler`, live `nv-ml` and `nv-cupti` telemetry aggregation, and optional `ngx` DLSS availability probing (`feature = "ngx"`). |
| `nvtx` | Optional header-only NVTX v3 Nsight Systems range markers (`nvtx_shim.c` compiled when `<nvtx3/nvToolsExt.h>` is present, zero-overhead Rust no-ops otherwise). |
| `optix_sdk` | Re-export of `nv_loader::optix_sdk` for unified `<optix.h>` discovery at build time and runtime. |

---

## `nv-rs` (Umbrella Facade Crate)

`nv-rs` (`crates/nv-rs`) gives downstream applications one crates.io dependency with unified versioning while compiling only the SDKs you enable. It always re-exports `cuda_core` and `cuda_bindings`, and gates all 23 safe `nv-*` crates behind fine-grained opt-in Cargo features (`docs.rs` builds with `all-features = true` and `doc(cfg(...))` badges).

```toml
[dependencies]
# Pick individual SDKs:
nv-rs = { version = "0.1", features = ["optix", "cufft", "wgpu"] }

# Or combine convenience bundles:
nv-rs = { version = "0.1", features = ["math", "media", "graphics", "telemetry", "kit"] }
```

### Feature Flags & Module Re-Exports

- **Defaults**: `default = ["loader", "cuda-ext"]` (`nv_rs::loader`, `nv_rs::cuda_ext`).
- **Per-crate features**:
  - Core & Interop: `loader` (`nv-loader`), `cuda-ext` (`nv-cuda-ext`), `wgpu` (`nv-wgpu`), `kit` (`nv-kit`), `kit-ngx` (`kit` + `nv-kit/ngx`), `kit-wgpu` (`kit` + `nv-kit/wgpu`).
  - Math: `cublas`, `cufft`, `curand`, `cusolver`, `cusparse`.
  - Graphics & Video: `optix`, `ngx`, `enc`, `dec`, `ofa`, `npp`, `jpeg`.
  - AI, Storage, Comms & Telemetry: `cudnn`, `comp`, `cufile`, `nccl`, `rtc`, `cupti`, `ml`, `api`.
- **Convenience bundles**:
  - `math` = `["cublas", "cufft", "curand", "cusolver", "cusparse"]`
  - `media` = `["enc", "dec", "ofa", "jpeg", "npp"]`
  - `graphics` = `["optix", "wgpu", "rtc"]`
  - `telemetry` = `["ml", "cupti"]`
