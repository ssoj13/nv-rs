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
- **Synchronous target generation handshake (`gen_id`)**: `SetTargets { ptrs, gen_id, ack_tx }` blocks until `nv-demo-optix` synchronizes CUDA and adopts the new `SharedBufferPtrs` before dropping old `RenderTargets`; `FrameReport` and `ReturnBuffer` carry `gen_id` so stale frames/returns from older generations are ignored.
- **Headerless `FFT_BLOOM_CU` & non-mutating bloom copy**: `FFT_BLOOM_CU` (`src/fft_bloom.rs`) MUST remain headerless (no `#include`) because NVRTC compiles it with empty `include_dirs`; any `FftBloomPass::new` / `GpuPassProfiler::new` init failure is surfaced via `OptixRig::init_warnings` -> `WorkerEvent::Status` + stderr (never silent `None`). `raytracer.cu` reads `color_f32` for progressive accumulation (`accum_count > 0`), so when `!denoised_ran`, async-copy `color_f32 -> denoised_f32` on `self.stream` before `FftBloomPass::apply`.
- **OptiX `TemporalAov` flow sign & history cuts**: `raytracer.cu` writes backward motion (`prev_px - curr_px`, matching DLSS `mv_scale = +1.0`), so OptiX `TemporalAov` MUST receive `flow_mul: [-1.0, -1.0]` (`optix_denoiser_params`) and `reset_temporal_history()` on target swaps, shader reloads, resets, mode leaves, and discontinuous scene cuts. Denoiser invoke errors are non-fatal (disable denoiser cleanly, continue undenoised).
- **DLSS-RR camera & aspect parity**: `FrameReport` carries the exact `CameraFrame` rendered; DLSS-RR computes `dlss_rr_matrices(rep.width / rep.height)` (render aspect, not output aspect) and dispatches both LDR and HDR tonemap targets when recording HDR10 PQ10 on an SDR monitor.
- **Dedicated non-blocking `ExportWorker` copy stream & pool**: never call legacy stream-0 `cuMemcpyDtoD_v2` or per-frame `cuMemAlloc_v2`; copy on `ExportWorker::copy_stream` (`cuMemcpyDtoDAsync_v2` + `synchronize()`) into pooled `OwnedDeviceBuf`s with `Condvar` backpressure and `video_failed` atomic error propagation.
- **Bounded GPU waits & safe `Drop`**: route `wgpu` submission waits through panic-free `InteropContext::wait_submission`, never send `ReturnBuffer` on fence failure or `is_device_lost()`, and in `DemoApp::drop` stop recording, join `render_handle` and `export_worker`, then drain Vulkan guarded by `!std::thread::panicking() && !self.interop.is_device_lost()`.
- **IAS topology rebuilds**: track `IasTopologyKey` (child GAS type, OMM mode `1 <-> 2`, analytic vs. mesh spheres, mesh subdivision, visibility) so same-count child GAS swaps force `OPTIX_BUILD_OPERATION_BUILD` rather than `UPDATE`.
- **Verification**:
  - `cargo clippy -p nv-demo --no-default-features --all-targets -- -D warnings`
  - `cargo clippy -p nv-demo --all-targets -- -D warnings`
  - `cargo test --release -p nv-demo` (unit tests covering 448 B `LaunchParams` C-ABI parity, camera orbit/fly math, MP4 muxer, profiler ring buffer, OMM/denoiser/bloom/IAS topology/generation handshake/PQ10 invariants)
  - `cargo test --release -p nv-demo -- --ignored --test-threads=1` (live OptiX 9 & cuFFT bloom accumulation GPU smoke tests on RTX hardware)
