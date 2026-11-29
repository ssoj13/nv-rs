# `nv-demo` Agent Guide

## What & Why
`crates/nv-demo/` is the self-contained, 100% open-source interactive OptiX 9 RTX showcase binary (`nv-demo`) of `nv-rs` with **zero private git dependencies**. It exercises OptiX 9 hardware ray tracing (RT Cores), OptiX AI Denoiser & NGX DLSS SR/RR (Tensor Cores), `cufft` 2D diffraction bloom + CUDA ACES tonemapping (CUDA Compute SMs), `nvrtc` live `.cu -> PTX` hot-reload, `nvenc` MP4 + `nvjpeg`/PNG export, zero-copy `nv-wgpu` CUDA ↔ Vulkan presentation, and NVML/CUPTI/NVTX3 telemetry inside a compact `egui` + `winit` desktop window with a built-in `glam` orbit/fly camera.

> The full analytical pure-CSG world renderer, crowd/traffic/ocean simulator, Flight Lab/Player, 16-channel `.exv` Media Router, Maya `Q/W/E/R` gizmo, and desktop studio were extracted on 2026-11-29 into companion repository **`csg-render-rs`** (`csg-render-optix` + `csg-studio` @ `528d204`).

## Callers & Dependencies
- **Callers**: standalone desktop binary (`cargo run -p nv-demo --release`).
- **Workspace crates**: `optix`, `nv-wgpu`, `nvrtc`, `nvml`, `cufft`, `nvjpeg`, `nvenc`, `cupti`, optional `ngx` (`default = ["ngx"]`).
- **Public upstream / crates.io dependencies only**: `cuda-core`, `cuda-bindings` (`NVIDIA/cuda-rust`), `wgpu`, `winit`, `egui`, `egui-wgpu`, `egui-winit`, `glam`, `bytemuck`, `png`, `cc`. Zero private `ssoj13/*` git dependencies.

## Module Layout
- `src/main.rs`: `winit` + `wgpu` + `egui` window loop, zero-copy `nv-wgpu` CUDA ↔ Vulkan presentation (using panic-free `InteropContext::wait_submission` and `is_device_lost()`), optional NGX DLSS SR/RR post-passes, and still/MP4 capture triggers.
- `src/renderer.rs`: OptiX 9 classic stage pipeline — Hero SDF Fractals (**Mandelbulb**, **Mandelbox**, **KIFS Octahedron** with full TRS, spin, iterations/power/scale), procedural brushed-metal stage floor (`TriangleMesh` with `random_vertex_access: true`), orbiting dielectric glass satellites, emissive neon accent ring, dual-GAS **Opacity Micro-Map (`OMM Halo`: `Off | OMM | Any-Hit`)**, **OptiX 9 SER** (`optixTraverse` / `optixReorder` / `optixInvoke`), **OptiX AI Denoiser**, NVRTC shader hot-reload, and per-instance classic motion vectors (`classic_motion`).
- `src/camera.rs`: Pure-`glam` smooth `OrbitFlyCamera` (`LMB` orbit, `MMB` pan, scroll zoom, `RMB` + `WASD`/`QE` free-fly, `RMB` + wheel speed tuning) and `CameraFrame` (including `dlss_rr_matrices`).
- `src/ui.rs`: Compact `egui` side panel for fractal/material/sky/camera controls, OMM Halo & SER toggles, AI denoiser / DLSS SR & RR selection, bloom, NVRTC hot-reload, still/MP4 export, and live hardware telemetry.
- `src/fft_bloom.rs`: Stream-bound `cufft` 2D `R2C`/`C2R` optical diffraction bloom pass.
- `src/gpu_export.rs` & `src/mp4_muxer.rs`: GPU `nvenc` MP4 recording, `nvjpeg` JPEG stills, lossless PNG export, and disk PTX cache helpers.
- `src/profiler.rs`: Stack-allocated `RingBuffer` frame histories, non-stalling 3-slot `GpuPassProfiler` (`cuEventQuery` for RT Cores / Tensor Cores / CUDA Compute), and NVML / CUPTI / NGX capability probing.
- `src/optix_sdk.rs`: Single OptiX SDK discovery (`OPTIX_ROOT/include` or highest installed `%ProgramData%/NVIDIA Corporation/OptiX SDK*`), shared between `build.rs` and runtime NVRTC compilation.
- `src/nvtx.rs` + `nvtx_shim.c`: Optional header-only NVTX3 profiling ranges (`cfg(has_nvtx3)` when `<nvtx3/nvToolsExt.h>` is present, inline Rust no-ops otherwise).
- `shaders/raytracer.cu` & `shaders/tonemap.cu`: Classic RTX showcase OptiX 9 device kernels and CUDA ACES tonemap / DLSS-RR AOV pack kernels.
- `build.rs`: Optional `nvcc` PTX precompile, `nvtx_shim.c` compilation, and Windows NGX DLSS DLL staging (`nvngx_dlss.dll` / `nvngx_dlssd.dll`) when present in `.sdk/ngx/` or `NGX_SDK_ROOT`.

## Invariants & Traps
- **Strict 448-byte `LaunchParams` / `Params` C ABI**: `LaunchParams` (`src/renderer.rs`) and `Params` (`shaders/raytracer.cu`) are locked by compile-time Rust `size_of`/`offset_of` assertions and CUDA `static_assert(sizeof(Params) == 448)` (`classic_motion` at `64`, `width` at `72`, `jitter_x` at `120`, `cam_pos` at `128`, `prev_cam_pos` at `192`, `fractal_p0` at `256`, `sun_dir` at `352`, `env_params` at `416`). Keep both definitions synchronized when adding launch fields.
- **Zero private git dependencies**: never re-introduce `csg-*`, `exv-*`, `fnav-*`, `camera`, `appbus`, `egui_dock`, `egui-phosphor`, or `sl-*` crates here; pure-CSG / studio work belongs in `csg-render-rs`.
- **Bounded GPU waits**: route `wgpu` submission waits through panic-free `InteropContext::wait_submission` and check `is_device_lost()` so Vulkan device-loss never triggers a double-panic abort.
- **Verification**:
  - `cargo clippy -p nv-demo --all-targets -- -D warnings`
  - `cargo test --release -p nv-demo` (unit tests covering 448 B `LaunchParams` C-ABI parity, camera orbit/fly math, MP4 muxer, profiler ring buffer, OMM/denoiser selection)
  - `cargo test --release -p nv-demo -- --ignored --test-threads=1` (live OptiX 9 GPU smoke test on RTX hardware)
