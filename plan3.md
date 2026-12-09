# `plan3.md` — `/bughunt` Audit Report & Remediation Plan (`nv-kit`, `nv-loader::optix_sdk`, `nv-demo`, `csg-render-optix` Seam)

> Audit date: `2026-12-09`
> Audited commits: `nv-rs@61fcd07..0820f7e` (`nv-loader::optix_sdk`, `crates/nv-kit`, `crates/nv-demo`) and `csg-rs@9ce93c9..7acef72` (`crates/csg-render-optix`, `crates/csg-studio`).
> Status: **CLOSED (`2026-12-09`)** — All 25 findings (`BH3-01..25`) remediated, verified, and pushed in `nv-rs@10dd143` and `csg-rs@2a65a6c` (plus `nv-demo` atomic window geometry persistence & fresh `C:\Users\joss1\.cargo\bin\nv-demo.exe`).
>
> **Verification gates passed**:
> - `nv-rs`: `cargo clippy --offline -p nv-loader -p nv-kit -p nv-demo --all-targets -- -D warnings` (0 warnings), `nv-kit --no-default-features` (0 warnings), `nv-demo --no-default-features` (0 warnings), `RUSTDOCFLAGS="-D warnings" cargo doc --offline --no-deps -p nv-kit -p nv-loader --all-features` (0 warnings), `cargo deny check sources licenses` (`licenses ok, sources ok`), unit tests (`nv-loader` `41/41`, `nv-kit` `32/32`, `nv-demo` `34/34`), live RTX GPU `--ignored` tests (`nv-kit` `2/2`, `nv-demo` `2/2`).
> - `csg-rs`: `cargo clippy --locked -p csg-render-optix --no-default-features --all-targets -- -D warnings` (0 warnings), `cargo clippy --offline --locked -p csg-render-optix -p csg-studio --all-targets -- -D warnings` (0 warnings), release tests (`csg-render-optix` `225/225` + 12 ignored, `csg-studio` `111/111`).

---

## 1. Executive Summary

- **Compiler / Clippy status**:
  - `cargo clippy --offline -p nv-kit --all-targets -- -D warnings` passes cleanly across all 4 feature combinations (`default`, `ngx`, `wgpu`, `ngx,wgpu`).
  - `cargo clippy --offline -p nv-demo` (default & `--no-default-features`) and `csg-rs` (`--workspace`, `csg-render-optix --no-default-features`) pass with 0 warnings.
  - `cargo doc --offline --no-deps -p nv-kit -p nv-loader --all-features` emits **1 warning**: `rustdoc::private_intra_doc_links` at `crates/nv-kit/src/gpu_export.rs:839`.
  - Zero `#[allow(...)]`, zero `TODO`/`FIXME`, zero production `.unwrap()`/`.expect()` in `nv-kit` and `nv-loader::optix_sdk`.
- **Total confirmed findings**: **25** (`6 HIGH`, `15 MEDIUM`, `4 LOW`).
- **Key systemic themes**:
  1. **CUDA context / stream soundness**: `GpuPassProfiler` omits `bind_to_thread()` on all runtime methods and masks `cuEventElapsedTime_v2` errors as `0.0`; `FftBloomPass::ensure_size` syncs the incoming stream instead of the previous `self.scratch.stream()` and skips `same_stream` checks; 5 safe `pub fn`s accept raw `u64` GPU pointers.
  2. **Build script portability & rerun correctness**: `nv-kit/build.rs` and `nv-demo/build.rs` use host `cfg!()` instead of `CARGO_CFG_TARGET_OS`; moving `nvtx_shim.c` dropped `rerun-if-env-changed=CUDA_HOME` / `CUDA_ROOT` from `nv-demo/build.rs` and `csg-render-optix/build.rs`.
  3. **ISO BMFF & I/O validation**: `build_stsd_hvc1` silently truncates `u16` lengths and silently falls back to hardcoded Main10 L5.1 on short SPS; `make_box`/table builders have unchecked `u32` casts; `compile_and_store_ptx` leaks `.tmp` on write failure.
  4. **Cross-repo seam hygiene**: 5 unused direct dependencies remain in `csg-render-optix/Cargo.toml`; open-source `nv-kit::profiler::FrameTimings` carries 2,400 B of dead CSG-only ring buffers with zero readers; `csg-studio/src/viewport_backend.rs` freezes `denoise_ms` when denoiser is turned `Off`; `nv_demo_cache_dir` shares one PTX/OptiX cache LRU across distinct applications.

---

## 2. Detailed Findings Ledger

### Wave 1 — Soundness, Context/Stream Safety & Hard Build/Muxer Bugs (`HIGH`)

- [x] **BH3-01 `[HIGH]`** — `crates/nv-kit/src/profiler.rs:199-338` — **`GpuPassProfiler` missing `bind_to_thread()`, silent `Drop` leak, and `elapsed_ms()` error masking**
  - *Root cause*: `begin_frame` (`:199`), `mark_accel_end` (`:210`), `mark_rt_end` (`:218`), `mark_denoise_end` (`:226`), `mark_bloom_end` (`:234`), `mark_frame_end` (`:243`), and `poll_completed` (`:256`) never call `self.ctx.bind_to_thread()`, violating the `nv-rs` wrapper contract. In `Drop` (`:302`), a `bind_to_thread()` failure silently skips destroying all 18 `CUevent`s without reporting to `cuda_core_ext::teardown`. `elapsed_ms()` (`:325-338`) converts any `cuEventElapsedTime_v2` error (including unrecorded/skipped stages) into `0.0` and overwrites `self.latest` with partial zeros.
  - *Fix*: Bind `self.ctx.bind_to_thread()` on every entry point (recording failure into `slot.record_failed`), report `Drop` bind/destroy errors via `cuda_core_ext::teardown`, track a per-slot recorded-event bitmask reset in `begin_frame`, and make `elapsed_ms()` return `Result<f32, cu::CUresult>` so any error drops the sample cleanly instead of corrupting `self.latest`.
  - *Verify*: Unit test verifying incomplete/failed stage drops sample without overwriting `latest`; `cargo test -p nv-kit --all-features`.

- [x] **BH3-02 `[HIGH]`** — `crates/nv-kit/src/fft_bloom.rs:582-605` — **`FftBloomPass::ensure_size` cross-stream UAF on resize/reuse & missing `Drop` drain**
  - *Root cause*: On resize (`needs_rebuild == true`), line `:597` synchronizes the *incoming* `stream` instead of `self.scratch.stream()` (the previous stream that may still have in-flight cuFFT/kernel work) before dropping `self.state = None` (`:602`). On same-size reuse (`!needs_rebuild`), `ensure_size` never checks `same_stream(stream, self.scratch.stream())`; when cuFFT `work_size == 0`, executing on another stream against `DeviceBuffer::uninitialized_async` allocations bound to the old stream risks cross-stream UAF. `FftBloomPass` also has no `Drop` draining `self.scratch.stream()`.
  - *Fix*: Treat `!same_stream(stream, self.scratch.stream())` as `needs_rebuild` (or reject with explicit error), synchronize `self.scratch.stream().synchronize()` before `self.state = None`, and add `impl Drop for FftBloomPass` draining `self.scratch.stream()` when `self.state.is_some()` (reporting failures to `cuda_core_ext::teardown`).
  - *Verify*: `cargo test --release -p nv-kit -- --ignored fft_bloom` + new unit/GPU stream-switch regression test.

- [x] **BH3-03 `[HIGH]`** — `crates/nv-kit/src/gpu_export.rs:1071,1128,1616` & `crates/nv-kit/src/fft_bloom.rs:708,728` — **Safe `pub fn` APIs dereferencing arbitrary raw `u64` device pointers**
  - *Root cause*: `save_jpeg_from_rgba8`, `save_jpeg_from_pitched`, `VideoRecorder::push_frame`, `FftBloomPass::apply`, and `FftBloomPass::apply_f16` are safe `pub fn`s that pass raw `u64` GPU pointers directly into `unsafe { cuLaunchKernel(...) }` / `launch_kernel_on_stream(...)`. Safe callers can trigger GPU UAF, out-of-bounds access, or misaligned `float4`/`ushort4` reads.
  - *Fix*: Mark all 5 raw-pointer entry points `pub unsafe fn` with explicit `# Safety` contracts (liveness, alignment, byte extent, context ownership, stream ordering), and update call sites in `nv-demo` and `csg-render-optix` with explicit `// SAFETY:` comments (optionally add safe `&DeviceBuffer` / `&RawDeviceBuffer` wrappers where useful).
  - *Verify*: `cargo clippy --workspace --all-targets -- -D warnings` in both `nv-rs` and `csg-rs` (with `undocumented_unsafe_blocks = "deny"`).

- [x] **BH3-04 `[HIGH]`** — `crates/nv-kit/src/mp4_muxer.rs:350,512,820-851,879-923` — **HEVC `hvcC` silent `u16` length truncation, silent SPS fallback, and unchecked `u32` box/sample casts**
  - *Root cause*: `build_stsd_hvc1` (`:849`) silently truncates `data.len() as u16` for VPS/SPS/PPS (unlike `build_stsd_avc1:775-778` which checks `u16::try_from`) and silently falls back to hardcoded Main10 L5.1 when `strip_epb(sps).len() < 15` (`:820-829`). `make_box` (`:512`) truncates `(8 + payload.len()) as u32`, and `write_annexb_frame` (`:350`) / `build_stts` (`:879,885`) / `build_stss` (`:895`) / `build_stsz` (`:914`) / `build_co64` (`:923`) use unchecked `as u32` / `+= 1`.
  - *Fix*: Change `build_stsd_hvc1` to return `Result<Vec<u8>, String>`, reject short HEVC SPS (`< 15` bytes) and `> u16::MAX` VPS/SPS/PPS, guard `sample_sizes.len() < u32::MAX as usize`, use `checked_add(1)` in `build_stts`, and validate `u32::try_from(8 + payload.len())` in `make_box`.
  - *Verify*: Unit tests in `mp4_muxer.rs` covering oversized VPS/SPS/PPS (`> 65535 B`) and truncated HEVC SPS (`< 15 B`).

- [x] **BH3-05 `[HIGH]`** — `crates/nv-kit/build.rs:9-14,35` — **Host `cfg!()` instead of `CARGO_CFG_TARGET_OS` & empty `CUDA_PATH=""` probe**
  - *Root cause*: `if cfg!(target_os = "linux")` (`:35`) and `#[cfg(not(windows))]` (`:14`) check the build-host OS instead of Cargo's target OS, breaking cross-compilation. Empty `CUDA_PATH=""` probes relative `"include/nvtx3/nvToolsExt.h"`.
  - *Fix*: Use `env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")` / `!= Ok("windows")`, ignore empty env vars (`!root.is_empty()`), and emit `cargo::rerun-if-changed` on the resolved `<inc>/nvtx3/nvToolsExt.h`.
  - *Verify*: `cargo clippy --offline -p nv-kit --all-features --all-targets -- -D warnings`.

- [x] **BH3-06 `[HIGH]`** — `crates/nv-demo/build.rs:19-26,83-119,146-149` & `csg-rs/crates/csg-render-optix/build.rs:35-41,106-109` — **Missing `CUDA_HOME`/`CUDA_ROOT` rerun directives & `stage_dlss_runtime` host `cfg!()` / rerun gap**
  - *Root cause*: Moving `build_nvtx_shim()` to `nv-kit` removed `cargo:rerun-if-env-changed=CUDA_HOME` and `CUDA_ROOT` from both `build.rs` files even though `find_nvcc()` reads all three (`CUDA_PATH`, `CUDA_HOME`, `CUDA_ROOT`) without skipping empty strings. `nv-demo/build.rs:83-119` (`stage_dlss_runtime`) also checks host `cfg!(windows)`/`cfg!(target_os = "linux")`, skips `!root.is_empty()` for `NGX_SDK_ROOT`, and omits `cargo:rerun-if-changed` on `../../.sdk/ngx` and staged DLL/SO files.
  - *Fix*: Add `CUDA_HOME` / `CUDA_ROOT` rerun directives + `!root.is_empty()` guards in both `build.rs` files; switch `stage_dlss_runtime` to `CARGO_CFG_TARGET_OS` and add `rerun-if-changed` directives matching `csg-studio/build.rs`.
  - *Verify*: Clean `cargo clippy` in both `nv-rs` and `csg-rs`.

---

### Wave 2 — Lifecycle, Error Handling, Perf & Kernel Correctness (`MEDIUM`)

- [x] **BH3-07 `[MEDIUM]`** — `crates/nv-kit/src/gpu_export.rs:1128-1154,1191-1268` — **`save_jpeg_from_pitched` missing `same_context` check & late `LinearRgbaF32` rejection**
  - *Root cause*: Never verifies `cuda_core_ext::same_context(stream.context(), cuda)` before issuing nvJPEG/CUDA calls on `stream`. Rejects `SourcePixelFormat::LinearRgbaF32` (`:1265`) only *after* acquiring `JPEG_CACHE`, synchronizing `stream`, and resizing `rgb_buf`.
  - *Fix*: Validate both `same_context(stream.context(), cuda)` and unsupported `SourcePixelFormat::LinearRgbaF32` at entry before touching `JPEG_CACHE` or GPU resources.

- [x] **BH3-08 `[MEDIUM]`** — `crates/nv-kit/src/gpu_export.rs:1053-1065,1160-1189,1290-1350` — **`JPEG_CACHE` pins `Arc<CudaContext>` forever, reallocates `EncoderState`/`EncoderParams` per call, and holds mutex across disk I/O**
  - *Root cause*: `CachedJpegPipeline` holds strong `Arc<CudaContext>` references inside a global `OnceLock`, making `c.ctx_weak.upgrade().is_some()` always true and skipping `Drop` at process exit. `EncoderParams` and `EncoderState` are created and destroyed on every call, and `JPEG_CACHE` stays locked across `write_bytes_atomic` + `sync_all`.
  - *Fix*: Introduce an explicit caller-owned `JpegExporter` struct caching `handle`, `EncoderState`, `EncoderParams`, kernels, `rgb_buf`, and `bitstream` (matching `FftBloomPass`/`VideoRecorder`), or unlock before disk I/O and cache `EncoderState`/`EncoderParams` inside it.

- [x] **BH3-09 `[MEDIUM]`** — `crates/nv-kit/src/gpu_export.rs:985-1050` — **Custom `CudaKernel` duplicates `cuda_core::Module` without `teardown_lock` / `teardown` sink**
  - *Root cause*: Raw `cuModuleLoadData`/`cuModuleUnload` skips `cuda_core`'s `teardown_lock()`, omits `cuda_core_ext::teardown` reporting, and leaks `CUmodule` if `bind_to_thread()` fails in `Drop`.
  - *Fix*: Replace `CudaKernel` with `cuda_core::{Module, Function, launch_kernel_on_stream}` (SSOT matching `fft_bloom.rs`).

- [x] **BH3-10 `[MEDIUM]`** — `crates/nv-kit/src/gpu_export.rs:1198-1206,1570-1575` — **Redundant double `stream.synchronize()` after `DeviceBuffer::zeroed`**
  - *Root cause*: `cuda_core::DeviceBuffer::zeroed` already runs `cuMemsetD8Async` + `stream.synchronize()` internally; both `save_jpeg_from_pitched` and `VideoRecorder::start_with_format` synchronize a second time immediately after, and kernels overwrite the full buffer before reading.
  - *Fix*: Remove the redundant second `synchronize()` (and `alloc_guard`) or switch to `uninitialized_async` on the execution stream where safe.

- [x] **BH3-11 `[MEDIUM]`** — `crates/nv-kit/src/gpu_export.rs:817-834` — **`compile_and_store_ptx` leaks `.tmp` file if `std::fs::write` fails**
  - *Root cause*: When `std::fs::write(&entry.tmp_path, &ptx)` fails mid-write, line `:826` cleanup is never executed and `prune_ptx_cache_dir` skips non-`.ptx` files.
  - *Fix*: Remove `entry.tmp_path` on `write` failure as well as `rename` failure (or route through `write_bytes_atomic`).

- [x] **BH3-12 `[MEDIUM]`** — `crates/nv-kit/src/gpu_export.rs:1713-1715` — **`VideoRecorder::push_frame` silently turns `NaN` `duration_secs` into 1 tick (`1/90000 s`)**
  - *Root cause*: `f64::NAN.clamp(150.0, ...)` returns `NaN`, casting to `0u32`, which `Mp4Muxer` clamps to `1` tick.
  - *Fix*: Validate `if !duration_secs.is_finite() || duration_secs <= 0.0 { return Err(...); }` before scaling.

- [x] **BH3-13 `[MEDIUM]`** — `crates/nv-kit/src/gpu_export.rs:273-274,311,341,348,352-354` — **32-bit `unsigned int` pixel indexing in 3 NVRTC color-conversion kernels**
  - *Root cause*: `RGBA8_TO_RGB8_CU`, `SCRGB_F16_TO_RGB8_CU`, and `RGBA8_TO_NV12_CU` use 32-bit `unsigned int` offsets (inconsistent with `SCRGB_F16_TO_NV12_CU` and `P010_PQ_KERNELS_CU` which use `size_t`).
  - *Fix*: Cast `y` / offsets to `size_t` across all 3 kernels.

- [x] **BH3-14 `[MEDIUM]`** — `crates/nv-kit/src/gpu_export.rs:617-668,851,891-911` — **PTX cache symlink blindspot, uncached `NV_DEMO_STRICT_F32`, and `cached_cuda_driver_version` latching `0`**
  - *Root cause*: `dir_content_digest` uses `entry.file_type()` which skips symlinked files/dirs (common on Linux SDKs); `compile_ptx_cached` reads `std::env::var("NV_DEMO_STRICT_F32")` on every call while `load_ptx_cached` ignores it; `cached_cuda_driver_version` permanently caches `0` if called before CUDA init.
  - *Fix*: Follow symlinks via `std::fs::metadata` with a canonical-path visited set against cycles; read env var once via `OnceLock` (or make `MathMode` explicit); only latch `cached_cuda_driver_version` when `cuDriverGetVersion == CUDA_SUCCESS`.

- [x] **BH3-15 `[MEDIUM]`** — `crates/nv-kit/src/profiler.rs:666-692` — **`Profiler::poll_cupti()` silently swallows `flush`/`drain_records_into` errors & freezes `last_kernel_us`**
  - *Root cause*: `flush(false)` and `drain_records_into` errors (including `CallbackPanicked`) are discarded; `cupti_status` still reports `"Active"` and `last_kernel_us` stays stale on errors or idle periods.
  - *Fix*: Record `flush`/`drain` failure into `self.cupti_status`, reset `last_kernel_us = 0.0` on failure (and on idle drain if desired).

- [x] **BH3-16 `[MEDIUM]`** — `crates/nv-kit/nvtx_shim.c:39-48` — **macOS/BSD 64-bit `pthread_self()` truncation in `nv_kit_nvtx_name_thread`**
  - *Root cause*: `#else` branch casts `pthread_t` pointer directly to `uint32_t` instead of querying the OS thread ID on Apple targets.
  - *Fix*: Add `#elif defined(__APPLE__)` using `pthread_threadid_np(NULL, &tid64)`.

- [x] **BH3-17 `[MEDIUM]`** — `crates/nv-loader/src/optix_sdk.rs:18-66` — **`optix_sdk::include_dir` empty `OPTIX_ROOT`, comment-sensitive version parse, non-deterministic tie-break & Linux discovery**
  - *Root cause*: Empty `OPTIX_ROOT=""` probes relative `"include/optix.h"`; `header_version` fails if `OPTIX_VERSION` line has trailing `// comment`; equal `OPTIX_VERSION` ties depend on `read_dir` order; non-Windows has no default scan paths.
  - *Fix*: Handle empty `OPTIX_ROOT` cleanly, parse `value.split_whitespace().next()?.parse().ok()`, break ties deterministically by path, and add Linux fallback scan paths (`/opt/nvidia/optix*`, `$HOME/NVIDIA-OptiX-SDK-*`) or document `OPTIX_ROOT` requirement explicitly.

---

### Wave 3 — Cross-Repo Seam, Dependency Cleanup & Dead Code (`MEDIUM`)

- [x] **BH3-18 `[MEDIUM]`** — `csg-rs/crates/csg-render-optix/Cargo.toml:21,33-38,62` & `src/csg_render_optix.rs:15-18` — **5 unused direct dependencies + unused `dep:wgpu`**
  - *Root cause*: `nvenc`, `nvjpeg`, `nvml`, `cupti`, and runtime `nv-loader` have 0 references in `csg-render-optix/src/` after migrating to `nv-kit`; `wgpu = ["dep:wgpu", "nv-kit/wgpu"]` enables unused direct `dep:wgpu`.
  - *Fix*: Remove `nvenc`, `nvjpeg`, `nvml`, `cupti`, runtime `nv-loader`, and unused direct `dep:wgpu` (`wgpu = ["nv-kit/wgpu"]`, keeping `nv-loader` in `[build-dependencies]`); update `csg_render_optix.rs` `//! - **Uses**:` doc header.
  - *Verify*: `cargo clippy --offline -p csg-render-optix --no-default-features --all-targets -- -D warnings` & `--all-features`.

- [x] **BH3-19 `[MEDIUM]`** — `crates/nv-kit/src/profiler.rs:457-466,518-531` & `csg-rs/crates/csg-studio/src/viewport_backend.rs:4276-4284,4309` — **Dead CSG fields in open-source `nv-kit::profiler::FrameTimings`**
  - *Root cause*: `crowd_step_ms`, `crowd_kbones_s`, `traffic_step_ms`, `traffic_avg_kmh`, `traffic_ped_events` (2,400 B, cloned every frame in `csg-studio`) have 0 readers across both `nv-rs` and `csg-rs` (`telemetry_panel.rs` reads `SimTelemetry` directly), and `record_sim_metrics` passes `kBones/s` and `km/h` through `sanitize_ms`.
  - *Fix*: Remove the 5 dead CSG fields and `record_sim_metrics` from `nv-kit::profiler::FrameTimings` and remove the dead call in `viewport_backend.rs` (keeping `nv-kit` domain-agnostic).

- [x] **BH3-20 `[MEDIUM]`** — `csg-rs/crates/csg-studio/src/viewport_backend.rs:4261-4265` — **Stale `timings.denoise_ms` / `tensor_cores_ms` freeze when denoiser is turned `Off`**
  - *Root cause*: `if fr.denoise_ms > 0.0 { fr.denoise_ms } else { rt.gpu_profiler.timings.denoise_ms.latest() }` unconditionally carries forward the last non-zero denoiser timing even when DLSS is off (unlike `:4293`).
  - *Fix*: Gate carry-forward on `g.settings.dlss_rr_on || g.settings.dlss_on` (so turning denoiser `Off` records `0.0`).

- [x] **BH3-21 `[MEDIUM]`** — `crates/nv-kit/src/gpu_export.rs:560-577,718,751-795` — **Cross-app `nv_demo_cache_dir` cache collision & LRU eviction**
  - *Root cause*: Both `nv-demo` and `csg-render-optix` share `<LOCALAPPDATA>/nv-demo/{ptx_cache_v1,optix_cache}` under a single 128-file / 256 MiB LRU, letting one app evict the other's compiled PTX.
  - *Fix*: Replace `nv_demo_cache_dir(subdir)` with `app_cache_dir(app_name: &str, subdir: &str)` (or namespace `ptx_cache_v1` under `nv-kit` with higher budget/per-app dirs) and update `nv-demo` & `csg-render-optix` callers.

---

### Wave 4 — Edge Cases, Rustdoc Warning & Hygiene (`LOW`)

- [x] **BH3-22 `[LOW]`** — `crates/nv-kit/src/gpu_export.rs:839,890,913,828,942,1026,1045,1117,1513`, `mp4_muxer.rs:90`, `profiler.rs:19-20,134,289`, `fft_bloom.rs:17`, `optix_sdk.rs:10-13` — **Rustdoc private-link warning & stale crate/UI strings**
  - *Root cause*: `gpu_export.rs:839` links to private `ptx_cache_entry` (`rustdoc::private_intra_doc_links` warning in `cargo doc`); wrong doc names at `gpu_export.rs:890,913`; stale `"nv-demo:"`/`"csg-render-optix:"` log prefixes and UI instructions in headless `nv-kit`; stale `#[path]` comment in `optix_sdk.rs:10-13`.
  - *Fix*: Fix intra-doc link & stale doc names, normalize `eprintln!` prefixes to `"nv-kit:"`, remove `nv-demo` UI wording from `VideoRecorder` error, and update `optix_sdk.rs` header comment.
  - *Verify*: `RUSTDOCFLAGS="-D warnings" cargo doc --offline --no-deps -p nv-kit -p nv-loader --all-features`.

- [x] **BH3-23 `[LOW]`** — `crates/nv-kit/src/gpu_export.rs:1356-1407` & `mp4_muxer.rs:55-64` — **`write_bytes_atomic` & `PartialFile::sibling_of` path validation order & trailing separator**
  - *Root cause*: `write_bytes_atomic` calls `create_dir_all(parent)` before validating `path.file_name()`, allows empty `tmp_ext` (Win32 strips trailing `.`), and does not reject trailing path separators (`"dir/file.mp4/"`) up front.
  - *Fix*: Reject trailing directory separators and validate `file_name()` + non-empty `tmp_ext` before creating directories or temp files.

- [x] **BH3-24 `[LOW]`** — `crates/nv-kit/src/fft_bloom.rs:62-72,100,418-458` & `gpu_export.rs:319-323,446-450` — **Bloom `threshold == 0` soft-knee amplification, `composite_bloom_f16` `+Inf` clamp, `next_7_smooth_even` edge & NaN guards**
  - *Root cause*: At `threshold == 0.0`, `knee = 1e-4f` amplifies dark pixels up to `12.5x`; `composite_bloom_f16` zeroes `+Inf` overflow instead of saturating to `65504.0f`; `next_7_smooth_even` returns `< n` and non-7-smooth near `u32::MAX`; `clamp_u8`/`pack_p010` use `< 0.0f` instead of `!(v >= 0.0f)`.
  - *Fix*: Use hard threshold when `safe_thresh <= 0.0f`, saturate `+Inf` to `65504.0f` in `composite_bloom_f16`, document/guard `next_7_smooth_even` upper bound, and harden `!(v >= 0.0f)` in `clamp_u8`/`pack_p010`.

- [x] **BH3-25 `[LOW]`** — `crates/nv-loader/src/optix_sdk.rs:83-90` & `csg-rs/crates/csg-render-optix/src/exv_export.rs:3517,3623` — **Unit/GPU test temp-dir leaks**
  - *Root cause*: `optix_sdk.rs` `fake_sdk` never deletes its temp dir and uses `nv_demo_optix_sdk_` prefix; `exv_export.rs` `hybrid_exv_nvenc_roundtrip_on_gpu` only cleans up on non-panicking exit.
  - *Fix*: Add small RAII `Drop` temp-dir guards in both test modules.

---

## 3. Out of Scope (Deferred / Explicit Non-Goals)

- Moving `DlssRrPass` / `DlssSrPass` into `nv-kit` (remains intentionally app-local in `nv-demo/src/main.rs` and `csg-studio/src/interop.rs` per Option 2).
- `VideoRecorder` async NVENC `set_io_streams` pipelining (`NVK-17` — only worth pursuing if profiled as a bottleneck on the dedicated `ExportWorker` thread, and requires hardware validation).
- Unrelated dirty worktree diagnostics (`CSG_TRACE_FREEZE` in `csg-rs` `renderer.rs` / `viewport_backend.rs`).
