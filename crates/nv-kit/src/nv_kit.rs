//! Headless shared NVIDIA RTX application utilities (`nv-kit`).
//!
//! **What.** Single Source of Truth for multi-SDK RTX utilities shared across `nv-demo`,
//! `csg-render-optix`, and downstream CUDA/OptiX applications:
//! - [`mp4_muxer`] — pure-Rust zero-dependency ISO BMFF MP4 muxer (H.264 SDR / HEVC PQ10 HDR10).
//! - [`gpu_export`] — NVENC MP4 recorder, nvJPEG still capture, atomic file writer, and content-
//!   addressed NVRTC PTX disk cache.
//! - [`fft_bloom`] — 2D cuFFT diffraction bloom pass (`float4` and zero-copy `f16` HDR).
//! - [`profiler`] — non-stalling 3-slot CUDA event GPU pass profiler, NVML/CUPTI telemetry, and
//!   optional NGX probe (`feature = "ngx"`).
//! - [`nvtx`] — optional header-only NVTX v3 Nsight Systems range markers.
//! - [`verified_ptx`] — pre-compiled Lean 4 formally verified `sm_75` PTX compute kernels.
//! - [`optix_sdk`] — re-export of [`nv_loader::optix_sdk`] for unified `<optix.h>` discovery.
//!
//! **Why.** Keeps the low-level 1:1 SDK wrapper crates (`nv-cufft`, `nv-enc`, `nv-jpeg`, `nv-ml`,
//! `nv-cupti`, `nv-rtc`) free of cross-SDK coupling while eliminating code duplication and
//! divergence across desktop and headless RTX renderers.
//! **Uses.** `nv-loader`, `nv-rtc`, `nv-cufft`, `nv-enc`, `nv-jpeg`, `nv-ml`, `nv-cupti`,
//! `cuda-core`, `cuda-bindings`, plus optional `nv-ngx` (`feature = "ngx"`) and `wgpu`
//! (`feature = "wgpu"`).
//! **Used by.** `nv-demo`, `csg-render-optix`, and headless RTX tools.

pub mod fft_bloom;
pub mod gpu_export;
pub mod mp4_muxer;
pub mod nvtx;
pub mod profiler;
pub mod verified_ptx;

pub use nv_loader::optix_sdk;
