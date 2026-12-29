---
title: nv-demo (Interactive RTX Showcase)
description: Self-contained open-source OptiX 9 classic RTX showcase with analytical SDF fractals, OMM Halo, SER, OptiX AI Denoiser, NGX DLSS SR/RR, cuFFT 2D bloom, NVRTC hot-reload, NVENC MP4 / nvJPEG export, zero-copy nv-wgpu interop, and NVML/CUPTI/NVTX3 telemetry.
sidebar:
  order: 5
---

`nv-demo` (`crates/nv-demo/`) is the self-contained, 100% open-source interactive RTX showcase for `nv-rs` with **zero private git dependencies**. It exercises `nv-optix`, `nv-rtc`, `nv-cufft`, `nv-jpeg`, `nv-enc`, `nv-ml`, `nv-cupti`, optional `nv-ngx`, `nv-kit`, and `nv-wgpu` inside a compact `winit` + `wgpu` + `egui` desktop app with a built-in `glam` orbit/fly camera and atomic window geometry persistence (`src/window_state.rs`).

![nv-demo Interactive OptiX 9 Showcase and Telemetry](../../../../slides/nv-demo-showcase.webp)

> Looking for the analytical pure-CSG city renderer, crowd/traffic/ocean simulator, Flight Lab/Player, or 16-channel `.exv` studio? That stack lives in the unified companion repository **`csg-rs`** (`crates/csg-render-optix` headless library + `crates/csg-studio` app) so `nv-rs` stays lean and 100% open-source.

## Building & Running

```powershell
$env:NV_SDK_DIRS = "$PWD\.sdk"   # or set OPTIX_ROOT / CUDA_PATH / NGX_SDK_ROOT
python bootstrap.py b -p nv-demo
cargo run -p nv-demo --release
```

On Windows, `ngx` is enabled by default (`default = ["ngx"]`) and gracefully falls back when DLSS DLLs (`nvngx_dlss.dll` / `nvngx_dlssd.dll`) are absent. `crates/nv-demo/build.rs` stages both DLLs alongside the binary when present in `.sdk/ngx/` or `NGX_SDK_ROOT`.

---

## Classic Procedural OptiX 9 Stage

- **Hero Analytical SDF Fractals**: switch live between **Mandelbulb**, **Mandelbox**, and **KIFS Octahedron** with 4-tap tetrahedral normals, multi-scale cavity AO, orbit-trap cosine palette, 4-step interior bisection refinement, full TRS positioning, spin, and iteration/power/scale controls.
- **Multi-Instance Stage Geometry**: procedural brushed/scratched metal stage floor (`TriangleMesh` with `random_vertex_access: true`), orbiting dielectric glass satellites (Beer-Lambert absorption, Schlick Fresnel, TIR), emissive pulsing neon accent ring, and dual-GAS **Opacity Micro-Map** (`Off | OMM | Any-Hit`) sculpted periodic bicubic **NURBS hyperboloid astral rain veil** warped in smooth 3D noisy space (`48 × 12` triangles, exact analytical C² NURBS normals, 32-phase live `Accel::refit_triangles` streaming rain, and synchronized `__anyhit__omm`).
- **Shader Execution Reordering (OptiX 9 SER)**: `optixTraverse` → coherence-hint `optixReorder` → `optixInvoke` toggleable live for A/B RT comparison.
- **Strict `448 B` C ABI (`LaunchParams` / `Params`)**: compile-time verified on both Rust (`src/renderer.rs`) and CUDA (`shaders/raytracer.cu`) via Rust `size_of`/`offset_of` checks and CUDA `static_assert(sizeof(Params) == 448)`, supporting Beauty, Albedo, Normal, Depth, Motion (`classic_motion` per-instance previous transforms), and Diffuse/Specular Albedo AOVs.

---

## Denoising, DLSS SR / RR, Post-Processing & Export

- **AI Denoising & Upscaling**: switch live between **Off**, **OptiX AI Denoiser**, **NGX DLSS Super Resolution (DLSS SR)**, and **NGX DLSS Ray Reconstruction (DLSS RR)** (when the `ngx` feature and DLSS runtime DLLs are available).
- **`nv-rtc` Shader Hot-Reload & `nv-cufft` Diffraction Bloom**: recompile and reload `shaders/raytracer.cu` → PTX live via `nv-rtc` (with content-addressed PTX disk caching in `nv_kit::gpu_export`) without restarting, and apply stream-bound batched 2D `R2C`/`C2R` optical diffraction bloom via `nv_kit::fft_bloom` (`crates/nv-kit/src/fft_bloom.rs`).
- **Zero-Copy `nv-wgpu` Presentation**: renders directly into CUDA-imported `wgpu` shared buffers with panic-free `InteropContext::wait_submission` and `DeviceLost` tracking.
- **Hardware Export (`nv-enc` / `nv-jpeg` / PNG)**: record hardware-encoded MP4 clips via `nv-enc` + `nv_kit::mp4_muxer`, capture GPU-encoded JPEG stills via `nv-jpeg` (`nv_kit::gpu_export`), or save lossless PNGs atomically.

---

## Telemetry & Camera Controls

- **Non-Stalling 3-Slot `GpuPassProfiler` (`nv_kit::profiler`)**: uses `cuEventQuery` to report **RT Cores (OptiX)**, **Tensor Cores (Denoiser / DLSS)**, and **CUDA Compute (cuFFT / Tonemap)** timings inside fixed-capacity `RingBuffer`s, alongside live `nv-ml` thermals/clocks/VRAM/power, `nv-cupti` activity probing, and optional `NVTX3` markers (`crates/nv-kit/nvtx_shim.c`).
- **Built-in `glam` Orbit/Fly Camera (`src/camera.rs`)**:
  - **`LMB` Drag**: smooth orbit around pivot target.
  - **`MMB` Drag**: screen-space pan.
  - **Scroll Wheel**: smooth zoom.
  - **`RMB` + `WASD` / `QE`**: free-fly navigation (`RMB` + scroll wheel tunes movement speed).
