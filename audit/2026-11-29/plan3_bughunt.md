# Post-Split `nv-rs` & `nv-demo` Bughunt Remediation Ledger (`2026-11-29`)

**Status: CLOSED & VERIFIED (`9b9eb94`)** — all `nv-demo` P0/P1/P2 findings fixed, gated (`409` unit + `4/4` RTX GPU tests incl. live NVRTC `FftBloomPass`, `cargo deny check` PASS, 0 private git deps), fresh `~/.cargo/bin/nv-demo.exe` installed, and pushed to `origin/main`.

Source audit: swarm board `#458` (`bh-nvrs-csgrs`, read-only `/bughunt` on post-split open-source `nv-rs` and `csg-rs@78a3dc9..20b32ee`).

## 1. Findings Ledger

### P0 — Critical (GPU UAF / Data Race / Corruption / Device-Lost)

- [x] **P0-1 — GPU Use-After-Free & missing generation handshake on target resize/toggle** (`crates/nv-demo/src/renderer.rs`, `crates/nv-demo/src/main.rs`)
  - Added `gen_id: u64` to `FrameReport`, `WorkerCmd::SetTargets { ptrs, gen_id, ack_tx }`, and `WorkerCmd::ReturnBuffer { idx, gen_id }`, plus `SharedState::targets_gen` / `pending_cmds` wakeups so `SetTargets` never deadlocks when both buffers are busy.
  - Added synchronous `RenderHandle::set_targets(ptrs, gen_id)` handshake; `DemoApp::ensure_targets()` drains pending Vulkan submissions on old slots without returning them to CUDA, allocates new `RenderTargets`, awaits worker ack before dropping old `RenderTargets` (and retains old targets in `retired_targets` on timeout), and `redraw()` drops any stale `FrameReport` with `rep.gen_id != self.targets_gen`.
  - Regression test: `renderer::tests::shared_state_rejects_stale_generation_returns`.

- [x] **P0-2 — `FftBloomPass` in-place mutation of `color_f32` under `AiMode::Off` causing runaway accumulation blowout & `#474` `FFT_BLOOM_CU` `#include <math.h>` silent init failure** (`crates/nv-demo/src/fft_bloom.rs`, `crates/nv-demo/src/renderer.rs`)
  - Removed `#include <math.h>` from `FFT_BLOOM_CU` (`fft_bloom.rs:29`), which failed NVRTC compilation with empty `include_dirs` on every startup, and surfaced `FftBloomPass::new` / `GpuPassProfiler::new` init errors visibly via `OptixRig::init_warnings` -> `WorkerEvent::Status` + stderr (plus stderr logging for NGX/NVML startup probes in `main.rs`).
  - When `should_run_bloom(...)` is true and `!denoised_ran`, `OptixRig::render_into_ptrs` now async-copies `color_f32 -> denoised_f32` via `cuMemcpyDtoDAsync_v2` on `self.stream` and runs `bloom.apply` on `denoised_f32` so `color_f32` (used by `raytracer.cu` for progressive accumulation) is never mutated in-place.
  - Regression tests: `fft_bloom::tests::fft_bloom_cuda_source_is_headerless`, `fft_bloom::tests::fft_bloom_cuda_source_compiles_via_nvrtc_with_empty_includes` (`#[ignore]`), `renderer::tests::should_run_bloom_respects_dlss_rr_and_split_compare`, and GPU test `renderer::tests::optix_bloom_under_ai_off_preserves_accumulation_without_blowout` (`#[ignore]`, asserting `rig.bloom.is_some()`).

- [x] **P0-3 — Cross-stream GPU data race, legacy stream-0 stall, per-frame `cuMemAlloc` churn & dead `Condvar` in `ExportWorker`** (`crates/nv-demo/src/main.rs`)
  - Replaced legacy stream-0 `cuMemcpyDtoD_v2` + per-frame `cuMemAlloc_v2` with a dedicated non-blocking `ExportWorker::copy_stream` (`cuMemcpyDtoDAsync_v2` + `copy_stream.synchronize()`), dedicated `jpeg_stream` on the export worker thread, async `cuMemcpyDtoHAsync_v2` + sync for PNG readback, and a bounded reusable `device_pool: Arc<Mutex<Vec<OwnedDeviceBuf>>>`.
  - Wired `ExportWorker::in_flight` `Condvar` with bounded `wait_timeout_while(..., VIDEO_BACKPRESSURE_WAIT)` + `dropped_frames` counter, and logged `cuMemFree_v2` / shutdown `rec.finish()` errors instead of swallowing them.

- [x] **P0-4 — `wait_and_return_buffer` returning slots on fence failure / `DeviceLost` & missing Vulkan drain in `DemoApp::drop`** (`crates/nv-demo/src/main.rs`)
  - `wait_and_return_buffer` now gates `WorkerCmd::ReturnBuffer` on `should_return_buffer_after_wait(!self.interop.is_device_lost(), wait_ok)`.
  - `DemoApp::drop` stops active recording, returns the front buffer if safe, joins both `render_handle` and `export_worker`, and drains Vulkan via `interop.wait_submission(None, GPU_WAIT_TIMEOUT, "DemoApp::drop Vulkan drain")` guarded by `!std::thread::panicking() && !self.interop.is_device_lost()`.
  - Regression test: `main::tests::return_buffer_gate_blocks_on_device_lost_or_wait_failure`.

### P1 — High (Functional / Visual / Reliability)

- [x] **P1-5 — OptiX `TemporalAov` inverted flow sign, missing `denoiser.reset()` / history cuts, and fatal worker exit on invoke error** (`crates/nv-demo/src/renderer.rs`)
  - Added `optix_denoiser_params(is_temporal)` passing `DenoiserParams { blend: 0.0, flow_mul: [-1.0, -1.0] }` for `TemporalAov` (negating `raytracer.cu`'s backward `prev_px - curr_px` motion vectors to OptiX's forward flow convention).
  - Added `OptixRig::reset_temporal_history()` + `settings_need_temporal_cut(prev, cur)` invoked on `SetTargets`, `ReloadShader`, `ResetAccum`, discontinuous scene/mode/formula/OMM/sky cuts, and whenever leaving `AiMode::Optix` beauty denoising.
  - Made denoiser image construction and `denoiser.invoke(...)` non-fatal (synchronizes `self.stream`, disables denoiser cleanly, reports status message, continues undenoised); checks and reports `cuMemcpyDtoDAsync_v2` temporal history copy failures instead of collapsing to `bool`.
  - Regression tests: `renderer::tests::optix_temporal_denoiser_negates_backward_motion_flow`, `renderer::tests::settings_temporal_cut_triggers_on_scene_and_mode_switches`.

- [x] **P1-6 — DLSS-RR matrices using live UI camera & output aspect instead of rendered frame camera & render aspect** (`crates/nv-demo/src/renderer.rs`, `crates/nv-demo/src/main.rs`)
  - Added `#[cfg(any(feature = "ngx", test))] pub camera: CameraFrame` to `FrameReport` populated by `worker_loop` from the exact `state.camera` rendered.
  - Updated `main.rs` DLSS-RR evaluation to call `rep.camera.dlss_rr_matrices(rep.width as f32 / rep.height.max(1) as f32)`.

- [x] **P1-7 — Swallowed `wait_submission` errors before raw Vulkan DLSS-SR / DLSS-RR evaluation & resize** (`crates/nv-demo/src/main.rs`)
  - Handled all `wait_submission` errors in `ensure_targets()` (target resize and DLSS-SR/DLSS-RR rebuild/teardown) and before `rr.evaluate(...)` / `sr.evaluate(...)` (aborting DLSS eval, falling back to `AiMode::Optix` when device is not lost, and reporting in `self.status_msg`).

- [x] **P1-8 — HDR10 PQ10 MP4 abort under DLSS-RR (on SDR display) & DLSS-SR; stuck recording UI on export failure** (`crates/nv-demo/src/main.rs`)
  - Added `dlss_rr_tonemap_targets(display_hdr_on, record_hdr_pq)` so DLSS-RR dispatches both `rr.ldr_bg` and `rr.hdr_bg` when recording HDR10 PQ10 on an SDR monitor, and passed `prefer_hdr` into `copy_active_viewport_to_cuda(prefer_hdr)`.
  - Added `can_start_pq10_recording(ai_mode, aov_mode)` guard rejecting PQ10 start under 8-bit SDR `DlssSr` with a clear status message.
  - Added `ExportWorker::video_failed: Arc<AtomicBool>` + `video_gen` generation tagging so `DemoApp::redraw()` clears `self.recording = None` immediately if `VideoRecorder::start_with_format` or `push_frame` fails.
  - Regression tests: `main::tests::dlss_rr_tonemap_targets_dispatches_hdr_for_pq10_on_sdr_display`, `main::tests::pq10_recording_rejects_dlss_sr_beauty_only`.

### P2 — Medium / Low (Perf, Lifecycle, Hygiene, Docs)

- [x] **P2-10 — `nv-demo` per-frame egui texture bind-group churn & minor UI/lifecycle/doc gaps** (`crates/nv-demo/src/{main,renderer,camera}.rs`, `crates/nv-demo/shaders/raytracer.cu`)
  - Cached `display_ldr_view` / `display_hdr_view` on `RenderTargets`, stored `viewport_tex_id_hdr: Option<egui::TextureId>` separately instead of discarding it, and tracked `BoundViewportTex` so `update_egui_texture_from_wgpu_texture` runs only when the active viewport texture actually changes.
  - Removed dead `hdr_on` in `active_viewport_dims()`.
  - Submitted encoded GPU copy/tonemap work and recorded `buf_vulkan_sub[idx]` before early returns on `CurrentSurfaceTexture::{Outdated, Lost, Timeout, Occluded, Validation}` or size/format mismatch.
  - Upgraded `output_file_path` to millisecond timestamp + monotonic `EXPORT_FILE_SEQ` counter (regression test: `main::tests::output_file_path_is_unique_across_rapid_calls`).
  - Added `WindowEvent::Focused(false)` handler resetting `keys_held`, mouse buttons, and `last_cursor`.
  - Added `IasTopologyKey` in `renderer.rs` so same-count child GAS switches (`omm_mode` `1 <-> 2`, `glass_analytic` custom primitives <-> triangle mesh) trigger a full `OPTIX_BUILD_OPERATION_BUILD` (regression test: `renderer::tests::ias_topology_key_detects_same_count_child_gas_switches`).
  - Excluded bloom during denoised vs. raw `split_compare` for apples-to-apples A/B comparison.
  - Logged `TonemapKernel` `cuModuleUnload`, `GpuPassProfiler::new`, and worker thread `join()` errors instead of swallowing them.
  - Fixed stale comments in `camera.rs` (`row-major` -> `column-major`) and `shaders/raytracer.cu` (`8` skies -> `5` skies `0..=4`).

### Out-of-Scope Items Recorded in `#458`

- [ ] **P2-9 — `cupti::ActivityProfiler` `st.panic_msg` leak across sessions** (`crates/cupti/src/activity.rs:631-641, 680-686`) — outside `crates/nv-demo/**` ownership scope; tracked in [`PLAN.md`](../../PLAN.md) as `CUPTI:PANIC-RESET`.
- [x] **P2-11 — `csg-rs` stale `nv-demo` doc references** (`csg-rs/**`) — resolved and synced in `csg-rs @ 20b32ee..3618d8c`.

## 2. Verification Gate (PASSED at `9b9eb94`)

- [x] `cargo tree --workspace | Select-String ssoj13` -> **0 matches**.
- [x] `cargo deny check licenses sources advisories` -> **PASS (0 warnings)**.
- [x] `cargo clippy -p nv-demo --no-default-features --all-targets -- -D warnings` -> **PASS (0 warnings)**.
- [x] `cargo clippy --workspace --all-targets -- -D warnings` -> **PASS (0 warnings)**.
- [x] `cargo test --release --workspace` -> **PASS (`409` passed / `0` failed)**.
- [x] `cargo test --release -p nv-demo -- --ignored --test-threads=1` -> **PASS (`4/4` RTX 3080 Ti GPU tests incl. `fft_bloom_cuda_source_compiles_via_nvrtc_with_empty_includes` and `optix_bloom_under_ai_off_preserves_accumulation_without_blowout`)**.
- [x] Fresh `C:/Users/joss1/.cargo/bin/nv-demo.exe` (`16.3 MB`) built and installed.
