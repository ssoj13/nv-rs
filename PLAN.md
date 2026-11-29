# nv-rs - single authoritative plan

Consolidated 2026-11-23 from the old `PLAN.md` (M1..M6), `plan1.md`, `plan2.md`, `TODO.md` and `HANDOFF.md`. Nothing was dropped: the full originals are archived verbatim (see [Archive](#archive)). Resume pointer for a new session: [`HANDOFF.md`](HANDOFF.md). Repository guide: [`AGENTS.md`](AGENTS.md); diagrams: [`DIAGRAMS.md`](DIAGRAMS.md).

Item IDs are stable. `<PREFIX>:<id>` points into the per-slice ledgers `audit/2026-11-23/NN_*.md` (prefixes: `OPX` 01, `BLA` 02, `SOL` 03, `LDR` 04, `MED` 05, `IOP` 06, `SYS` 07, `CAM` 08, `RND` 09, `GPU` 10, `APP` 11, `DPY` 12). `Wn.m` are remediation-wave items (full text: `audit/2026-11-23/plan2_full.md`). An item is closed only when its fix is merged AND verified by a gate, never on a worker's self-report.

## 1. Status

State as of 2026-11-29: **zero-private-dep open-source `nv-rs`** (`Cargo.toml` + `crates/cuda-core-ext/Cargo.toml` + `deny.toml` cleaned to public crates.io + `NVIDIA/cuda-rust` only); core/Python hardening wave landed (`HOF:PY-FOLLOW`, `BK:PY-DTYPE`, `W7.1`, `DPY:P17` 26 PEP 561 `.pyi` stubs); pure-CSG OptiX 9 renderer & interactive desktop studio (incl. EXV Media Router, `OverlayKind::Frustum`, `APP:F21`, `SceneCategory` SSOT, unified `DockTab::Flight`, and `OptixCsgSession` headless zero-UI facade) extracted into companion repository **`csg-render-rs`** (`528d204`, `314` release unit + `12` RTX GPU tests passing); `crates/nv-demo/` refactored into a self-contained open-source classic RTX showcase. Hardware: RTX 3080 Ti (sm_86), CUDA 13.3, OptiX 9.1, Windows 11.

Architectural invariant: **zero private git dependencies** across `nv-rs` (`allow-git = ["https://github.com/NVIDIA/cuda-rust.git"]` in `deny.toml`), keeping all core NVIDIA wrapper crates, `nv-wgpu`, `python/nv-py`, `device/`, and `nv-demo` 100% open-source and cleanly vendorable. Pure-CSG worlds and studio tooling live in `csg-render-rs`.

### Done (by wave; details in section 4)

| Wave | What | Commits / report |
| --- | --- | --- |
| Audit | 12 read-only slices, 10 lead spot-checks | `8af9860`; ledgers `audit/2026-11-23/01..12_*.md` |
| W4.1 | `camera-rs` de-vendored | `camera-rs` `9109108`, `nv-rs` `a4eb85e` |
| W1 + W2 | wrapper crates, `optix`, `nv-wgpu`, `cuda-core-ext`; lease helper | `8e84de4`, gate `05efa7e` (clippy clean, 379 then 375 passed / 0 failed) |
| W3 + W5 | `nv-demo` correctness; loader / bindgen / sys / `xtask` | `7a62138`, root gate `4f457d0`, `gate_root_w3_w5.md` (467 passed / 0 failed / 204 ignored) |
| W5.3 / W5.4 (written) | `bootstrap.py`, CI, `deny.toml` | `a246a6a` (never executed) |
| W6.2 | `python/nv-py` | gate `8f7af2f`, `gate_python_w6.md` (pytest 77/82 at that gate) |
| W6.1 | `device/` | `c04d692`, `wave_6_device.md` (15/15 GPU cases) |
| W1b | context by value, typed teardown sink, one `Scratch`, cuDNN adopts loaded copy | `1467778`, `wave_1b.md` (467 passed / 0 failed / 205 ignored; pytest 80 passed / 1 failed (NVAPI sees 0 displays, environment) / 1 skipped) |
| W7 (partial) | docs sync | `d8dce5f`, `c441ac3`, `3bdc5a6` |
| csg-rs adoption | `csg-rs` `24b22f5` merged | `ea2161d`, `a807624`, `csg_rs_125b870_adoption.md`; gate: clippy clean, 467 / 0 / 205, nv-demo ignored GPU tests 5/5, release app renders Marina with CUDA crowd 180 and DLSS RR |
| nv-demo follow-ups | GPU:D03 (ABI 648 B), GPU:D21, RND:R10, `anim_range` sliders, async launch upload, APP:F19, RND:H13, `nv-wgpu` submit timeout | `ee08ade`, `wave_nvdemo_followups.md` |
| csg-rs bump | `csg-rs` `fa5e170` adopted: typed `SceneBuildError` to the status line, `SceneDescriptor::geo_origin` (closes `APP:F24`), `FIRST_HIT_UNION` stays on RPN, explicit pipeline stack sizing | `9b6e178`, `csg_fa5e170_adoption.md`; gate: clippy clean, 500 / 0 / 208, nv-demo ignored GPU tests 6/6; RT pass +12 % (see `PERF:RT`) |
| Final wave | `W5.2` catalog-driven `xtask` + bindings manifest + loader leftovers + Linux loader search + cross-build fixes (`208e628`); `W4.3` wrapper duplicates + bounded `nv-wgpu` waits (`0508d75`); `nv-demo` OptiX SDK discovery, PTX cache key, `perf_log`, single-source tables, `main()` `ExitCode` (`0714f65`); `DPY:C20` `close()` / context managers (`473e1fe`); device CI job, `deny.toml`, `url` 2.5.9 / RUSTSEC-2026-0592 (`a7b7b49`); report and changelog (`a33d21f`) | `wave_final.md`; gate: clippy clean, **500 passed / 0 failed / 207 ignored** |
| 2026-11-24 UI / Overlays / Pick / Filter | `--bench-rail` / `--bench-views p37`, viewport & possession toolbars, generic GPU overlay (`Contours` + `Axes` + DLSS output-res composite), 32 B GPU picking, IS counters, eye category filter + fast-path hardware mask (`Params` 680 B) | `d4f1098..5b2b69b` |
| 2026-11-25..26 Wave A (P41 + Flight) | `flight-navigator-rs` (`fnav-core` / `fnav-interest` / `fnav-harmony` / `fnav-space` / `fnav-plan`), `nv-demo` Flight Lab + Flight Player replacing `camera_rail.rs`, `csg-rs` P41 (`VEGETATION = 20`, `TERRAIN_FEATURE = 21`, `semantic_masks` fast path) | `flight-navigator-rs` `92d30bd`, `nv-rs` `f93e61d` |
| 2026-11-26 Wave B (`GpuFramePlan`) | Generic `GpuFramePlan` runner (`frame_plan_runner.rs`), `CrowdFramePlan` v2 (`cuda_crowd.rs`), `CameraFramePlan` v1 (`cuda_camera.rs`); private `prepare_crowd_steering_and_grounds` deleted | `5324699` |
| 2026-11-26 NVRTC `StrictF32` | `nvrtc::MathMode::StrictF32` (`--ftz=false`, `--prec-div=true`, `--prec-sqrt=true`, `--fmad=false`) + PTX disk-cache keying on `MathMode` for deterministic IEEE-754 single-precision NVRTC kernels | `d70250e` |
| 2026-11-26 P42 Provenance & Object Axes | `csg-rs` `bd5f73b` adopted: per-instance OSM provenance (`OsmFeatureClass`/kind/`osm_id`) in pick & category filter (`hidden_osm_classes`), `OBJECT_KEY_BIT` logical object selection, `ovl_axes` object-root pivot triads & whole-object selection bounds | `39c71d4` |
| 2026-11-26 Wave 2 (GPU Voxel Bake & Overlays) | GPU `voxel_bake.cuh` (`GpuVoxelBaker` in `flight/voxel_gpu.rs`, wired into `flight::oracle`), `OverlayKind::Skeletons` (zero-readback GPU `ovl_skeletons` on `CrowdWorldJoints` + static `[u32; 4]` `d_skeleton_edges`), `OverlayKind::FlightPath` (cached `FlightPathOverlayData` spline + cut/C2 handover markers) | Included in Wave A gate (PASS) |
| 2026-11-26 Wave A (UI SSOT, Presets, Progress HUD, `SimTelemetry`, B2 Glass, Auto-Plan & `csg-rs` `99dc630`) | `UiTheme::apply` zero hover-height jitter (`bg_stroke.width = 1.0`, `expansion = 0.0`), `VAL_W = 68.0` + `slider_drag_value` + `allocate_clamped_ui` zero-staircase SSOT, Contact Sheet dedup + Playlist Queue overlap fix, `FractalPresetManager` (`sl-controls::preset`, atomic `~/.nv-rs/fractal_presets.json`), live `SceneBuildProgress` HUD overlay + status bar (`AppBus::build_progress`), zero-readback `SimTelemetry` (Crowd/Locomotion/Traffic), `raytracer.cu` B2 thin-glass `glass_passes` (`0..6`) + `2 mm`-capped transmitted bias, `flight-navigator-rs` `c5ad038`, and `csg-rs` `99dc630` (`RoadTerrainTile` v2 `u16` CSR + `smin` height blend + zero embankment sawtooth) | `686942f`; `csg-rs` `99dc630`, `flight-navigator-rs` `c5ad038`; Wave A gate PASS (`230/0/9`) |
| 2026-11-26 Wave B+C+D (GPU Traffic/AEB/ADAS, Smart Boat LOD, Recessed Water, Procedural OSM Street Signs & MP4 Rail Fix) | Adopted `csg-rs` `3fbe5a0`; wired `cuda_traffic.rs` (`PlanKind::Traffic` v1 + zero-copy `Traffic -> Crowd -> IAS -> Camera`), `PossessToolbar` ADAS HUD pill (`THR/BRK` bar) + `OverlayKind::Adas` (`ovl_adas`), `704 B` `LaunchParams` + `628 B` `__constant__` Highway Gothic SDF + 3-tier LOD in `raytracer.cu`, and `FlightWorkspace::toggle_record_playlist` preserving active/previewed rails on MP4 record | `2bf64e4`; `csg-rs` `3fbe5a0`; gate PASS (`238/0/9`) |
| 2026-11-26 Sectioned `Camera & Stats`, `cuFFT` 3-Cascade Ocean, SMA-10 ETA, Tooltips, P0 Fixes & `csg-rs` `2ee1ae3` | Split `Camera & Stats` into 7 color-accented sections with 9 horizontal bars, filled-area sparklines, and plain-English hover tooltips on every control/metric; added 3-cascade `256x256` `cuFFT` JONSWAP+TMA ocean (`cuda_ocean.rs`, persisted `PersistedState::ocean`) + true OptiX 9 dielectric water optics (`752 B` `LaunchParams`/`Params`); wired determinate `SceneBuildProgress` + `BuildEtaTracker` SMA-10 ETA via `csg-rs` `SceneModule::build_with_progress`; fixed Vehicle 0 detached wheels & painted-over windows, 1-frame `TodTransition::step` sky flash on recording, and `wgpu` swapchain `Suboptimal`/shutdown crashes; adopted `csg-rs` `2ee1ae3` (`osm-rs` `301518e`, P37 W2 `GasClass::Sweep`, P42 M4 `FeatureTable::vegetation`) and added `Ground Kerb` (`InTile`/`SweepTile`) + 10-class `Smart Fill` controls in `CSG Settings` | `552736f`..`3f09807`; `csg-rs` `e439611`..`2ee1ae3`; gate PASS (`251/0/10`) |
| 2026-11-26 BLAKE3 `SceneDiskCache`, Parametric 111-Asset Library, Vendored DCC `attr_editor` & Marina Cutout (`csg-rs` `68828bf`) | Widened Marina City Club inner courtyard cutout (`12.51 m -> 23.20 m`, `court_radius_ratio = 0.55`) & `hero_marina_club.rs` (`atrium_r = 15.8 m`, rooftop equipment cleared); added BLAKE3-256 `SceneDiskCache` (`~/.cache/csg-rs/scenes`, source-fingerprint invalidation, `wetness`/`time_of_day` reuse, atomic write, `2 GiB` LRU) wired into `CsgGpuHost` + `CSG World` cache status & `Clear Disk Cache`; upgraded `csg-catalog` with systemic `AssetRegistry` + `AssetParamSpec`/`AssetParamMap`/`AssetPreset` across all 111 kit assets & live `InspectorScene` rebuild; vendored `egui-widgets-rs/crates/sl/panels/src/attr_grid` into `crates/nv-demo/src/attr_editor/` (0 new deps) powering `sec_asset_inspector` | `csg-rs` `68828bf`; gate PASS: `nv-demo` clippy 0 warnings, `256/0/10` release tests (`266` total) + `1/1` OptiX 9 `752 B` pipeline compile/link + `target/release/nv-demo.exe` |
| 2026-11-27 Multi-AOV `.exv` Stream Recorder, NVENC PQ10 `Hybrid`, & Embedded `FMET`/`MetaFooter` (`exr-rs` `ab53b05`) | Implemented 16-channel multi-AOV `.exv` stream recording in `nv-demo` (`src/exv_export.rs`, `ExvProfile::{Compact, Hybrid, Lossless, Fast}`), CUDA `SourcePixelFormat::LinearRgbaF32` -> P010 PQ10 Rec.2020 NVENC HEVC + 13 lossless `Wavelet53` AOVs via `exv_video::HybridClipWriter` (zero FFmpeg), embedded `FMET`/`MetaFooter` `box-rs` `BBOX01` `clip_box` + per-frame `"frames"` camera/SDG table (O(1) seek, zero `.sdg.json` sidecar), 3-slot RAII readback pool sharing D2H AOV readback with SDG Burst, unified Flight Player `PlaylistRecordFormat::{Mp4, Exv}` with Smooth 60 lockstep final-frame flush, and `csg-rs` `feda55c` 6-archetype showcase sync | `exr-rs` `ab53b05`, `nv-rs` `cbef8f9`; Gate A+B PASS: `cargo clippy --workspace --all-targets -- -D warnings` 0 warnings, `nv-demo` `278/0/11` + RTX/NVENC `hybrid_exv_nvenc_roundtrip_on_gpu` PASS |
| 2026-11-28 Checkpoint (`ngx` DLSS SR, Z-Strip `GpuVoxelBaker`, Ocean Realism & Shared Fractal/Sphere TRS) | Added symmetric `ngx::dlss_sr_availability` / `is_dlss_sr_available`; unified `AiMode`/`AiCapabilities`/`step_available` cycling + `cycle_toggle_btn` `.truncate()` + clamped 3-way toggles; fixed 8 GiB Marina del Rey `voxel_gpu` OOM via `cuMemGetInfo_v2` VRAM-budgeted Z-strip chunking (`min(free/8, 128 MiB)`) & 1 MiB linear buffer growth; calibrated `cuFFT` ocean spectrum (`s_toba 0.042`, balanced `L1`/`L2`, `jacobian < 0.52`), Beaufort wind-gated whitecaps, tight `contact_foam`, clean vertical water faces, and `OceanPreset::{Harbor, Coastal, OpenSea}` UI; updated Hero Fractal & satellite defaults (`24` iter, `19` orbiting spheres) and parented satellites under `compose_affine_3x4(fractal_transform, sat_local)` | `9f5726f`, `0670630`, `873f433`, `281902b`; Gate PASS: clippy 0 warnings, `ngx` `23/0`, `nv-demo` `290/0/12` + RTX GPU ocean/OptiX/voxel tests PASS |
| 2026-11-28..29 `PedSafety`, `GIZMO:TRS` & GPU Stability (`DeviceLost`, Vulkan↔CUDA Fence, MP4 Backpressure, TDR Guards) | Added VRAM-direct `OverlayKind::PedSafety` (`ovl_ped_safety`, SSOT `OvlPedSafetyParams` parsed from `crowd_steer_cuh_defines()`); implemented Maya-style `Q/W/E/R` (`Select`/`Move`/`Rotate`/`Scale`) + Local/Global + Reset (`Shift+Click` reset all) 3D transform gizmo (`src/gizmo_host.rs`) via `sl-viewport::gizmo` (`default-features = false`, forward DirectX `[0,1]` projection, all 6 `NavScheme`s conflict-free) editing both Hero Fractal (+ satellites) and any picked CSG object via `csg-rs` `1940035` `WorldScene::apply_target_xforms`; hardened `nv-wgpu` with `set_device_lost_callback` + panic-free `wait_submission` / `Drop` (eliminating `wgpu 30` `Device::poll` double-panic abort); added `buf_vulkan_sub` Vulkan→CUDA fence before `ReturnBuffer`; bounded MP4 fixed-FPS VRAM queue via `Condvar` + dedicated non-blocking CUDA copy stream; clamped `ovl_rasterize` against `int32` overflow / TDR and added `isfinite` guards in `TRAFFIC_BRIDGE_CUH` / `CROWD_BRIDGE_CUH` | `e8d155d`, `e6b6b60` (`csg-rs` `1940035`, `egui-widgets-rs` `70b3eab6`); Gate PASS: `clippy --release -p nv-wgpu -p nv-demo --all-targets -- -D warnings` 0 warnings, `nv-wgpu` `19/0/13`, `nv-demo` `296/0/12`, fresh `~/.cargo/bin/nv-demo.exe` |
| 2026-11-29 Wave 1 Core/Python Hardening & `csg-render-rs` Open-Source Split | Closed `HOF:PY-FOLLOW` (`cuda-core-ext` `ManagedBuffer::{as_slice,as_mut_slice}` `unsafe`, `ManagedBuffer::zeroed`, `HostRegistration::unregister`; `cupti::{Subscriber,ActivityProfiler}::close`; Windows NVAPI `ErrorKind::General`), `BK:PY-DTYPE` (`dlpack::find_dtype_entry` SSOT), `W7.1` (`optix.rs`/`accel.rs` + docs sync), `DPY:P17` (26 real PEP 561 `.pyi` stubs via `xtask py-stubs`, `test_stub_sync.py` 8/8 OK), `APP:F21` (`#[serde(remote)]` + legacy dock migration), `RAIL:ROLL` (`csg-rs@78a3dc9`), and `DENY:LIC` (removed all 14 private `ssoj13/*` workspace deps + `cuda-core-ext` dev-dep switched to crates.io `gpu-info-rs` + `deny.toml` `allow-git = ["https://github.com/NVIDIA/cuda-rust.git"]`). Extracted the pure-CSG OptiX 9 renderer & studio into `csg-render-rs@528d204` (`csg-render-optix` headless zero-UI lib + `csg-studio`, `314` unit + `12` GPU tests) and slimmed `crates/nv-demo/` to a 100% open-source classic RTX showcase | `csg-rs@78a3dc9`, `csg-render-rs@528d204`; Wave 1 gate PASS (`388/0`, `cuda-core-ext` `9/0` GPU, `cupti` `5/0` GPU, `py-stubs` 26 files / `test_stub_sync.py` 8/8 OK) + Wave 4 gate pending |

Final wave GPU tests (`-- --ignored --test-threads=1`, passed / failed): cuda-core-ext 12/0, nv-wgpu 13/0, optix 68/0, cublas 9/0, cudnn 5/0, cusolver 9/0, cusparse 11/0, nvenc 4/0, nvdec 2/0, nvofa 4/0, nvjpeg 7/0, nvenc-sys 1/0, nvapi-sys 1/0, nv-demo 5/0. `python/nv-py`: clippy clean, `cargo test --lib` 19 / 0 / 5 ignored (+ 5 ignored passed), **pytest 118 passed / 2 skipped**. `device/`: **15/15** cases. Linux cross: `cargo clippy --target x86_64-unknown-linux-gnu --workspace --all-targets -- -D warnings` clean except `nvcomp-sys` / `nvcomp` (compile only, nothing ran on Linux). `cargo deny check`: advisories, bans, sources ok; licenses FAILED (`DENY:LIC`).

Final wave performance (release, persisted default scene, 4 spp, 6 bounces, 150 warm-up + 600 measured frames, 5 runs; median of run medians): frame work 51.17 ms (p95 59.70), OptiX RT pass 50.12 ms (98 %), host prep 0.74 ms, CUDA compute 0.68 ms, tonemap 0.089 ms, crowd step 0.175 ms. Runs 1-3 shared the GPU with other processes (20-34 %); the clean figure is about 45.6 ms. No speed-up was made, so there is no before/after pair (`PERF:RT`).

### In flight

- **csg-rs session** (chat name `Mullis-16-3934`): P36 `OverlayCurvePod`, P37 sweeps, future D2 3D `PrimKind::Text`.
- **`device/` session**: upstream `NVIDIA/cuda-rust` `main` unification (unstaged in `device/*`).

### Open

See section 2 (every unticked item, deduplicated).

## 2. Open items

Owner `lead` = this repository's session; `csg-rs` = the csg-rs session. Pointer = ledger or report holding the detail. Updated after the final wave (`wave_final.md`, `ee08ade..a33d21f`).

### Verification and review

| ID | Description | Owner | Pointer |
| --- | --- | --- | --- |
| `REV:W1` | Read the diffs of every P0 fix of Wave 1 and check each new test analytically (does its assertion depend on the fixed line?). No revert-and-rerun mutation runs (operator decision 2026-11-23). The final wave did not repeat it. | lead | `plan2_full.md` Wave 1; `wave_final.md` "Not done" |
| `REV:W2` | Review the `nv-wgpu` encoder-based submit diff. | lead | `plan2_full.md` W2.2; `06_coreext_wgpu.md` |
| `GATE:FINAL` | Narrowed: root (`500 / 0 / 207`), `python/` (`pytest 118 passed / 2 skipped`, `py-stubs` 26 files / 8/8 OK), and `device/` (15/15) gated; Wave 4 re-gates slim open-source `nv-demo` and zero-private-dep `nv-rs`. | lead | section 6; `wave_final.md` Gate results |
| `VIS:DEMO` | Interactive visual check of slim classic `nv-demo` (SDF fractals, OMM Halo, SER, DLSS SR/RR, cuFFT bloom, NVRTC hot-reload, MP4/JPEG capture). *(Pure-CSG AOVs, projections, Flight Lab, EXV Media Router, and gizmo checks moved to `csg-render-rs`.)* | lead (needs a person at the machine) | `plan2_full.md` Status; `wave_final.md` "Not done" |
| `GPU:RERUN` | Narrowed: ignored GPU tests were rerun in the final wave + 2026-11-29 Wave 1 (`cuda-core-ext`, `cupti`, `nv-wgpu`, `optix`, `cublas`, `cudnn`, `cusolver`, `cusparse`, `nvenc`, `nvdec`, `nvofa`, `nvjpeg`, `nvenc-sys`, `nvapi-sys`, `nv-demo`, all 0 failed). Crates not in that list (for example `cufft`, `curand`, `nvcomp`) were not rerun recently. | lead | `wave_final.md` Gate results |
| `LNX:ALL` | Narrowed: Linux code now compiles and `cargo clippy --target x86_64-unknown-linux-gnu --workspace --all-targets -- -D warnings` is clean except `nvcomp-sys` / `nvcomp` (no Linux nvCOMP headers); Linux loader search (globbing, versioned sonames, `extras/CUPTI/lib64`) done in `208e628`. Still open: nothing ever ran on Linux (NCCL needs 2+ GPUs, cuFile needs GDS), `python/` not cross-compiled (PyO3 needs a Linux interpreter config), `nvcomp` on Linux needs Linux headers. | lead (needs a Linux host) | `wave_final.md` Linux-only code, Not done |
| `SYS:NGX-HARNESS` | Vulkan test harness for `ngx` (`ash` as dev-dependency); `SYS:NGX-2`, `SYS:NGX-7`, `SYS:NGX-11` have documentation only. | lead | `07_system_xtask.md` |

### Build, release, CI

| ID | Description | Owner | Pointer |
| --- | --- | --- | --- |
| `CI:EXEC` | Replaces `W5.4`. Workflows (`a246a6a`, fixed in `a7b7b49`) are written and `actionlint` v1.7.12 is clean (only its unknown `ubuntu-26.04` label), but CI was never executed. With zero private git deps in `nv-rs`, the root workspace job runs 100% publicly; `device/` also consumes public `NVIDIA/cuda-rust` upstream `main`. | lead | `wave_final.md` CI / W5.4 |
| `PREBUILT:REGEN` | Committed prebuilt sets (NVAPI, cuDNN, NGX, OptiX) come from newer SDKs than this machine has (NVAPI 62115 vs local 61683), so regenerating here would downgrade them; only `nvenc_types.rs` was regenerated. The committed NVAPI prebuilt shims still resolve the id on every call (L-30). Run `cargo xtask prebuilt` on a machine with the matching SDKs. | lead (needs newer SDKs) | `wave_final.md` Not done |
| `LDR:L-31a` | cuDNN still preloads every `cudnn_*` sibling eagerly. The alternatives (`AddDllDirectory` / `SetDllDirectory`) change the process-wide DLL search and no test covers the effect on other DLLs. | lead | `wave_final.md` L-31 |
| `DEV:FORK` | Monitor upstream `NVIDIA/cuda-rust` `main` alignment for `device/` (currently unified on upstream `NVIDIA/cuda-rust` `main`). | lead | ADR-3 |

### Moved to `csg-render-rs` (formerly `nv-demo` CSG items)

All pure-CSG world renderer, overlay, and benchmark items moved to companion repo `csg-render-rs` (`528d204`): `PERF:RT` (parked), `DEMO:VIEWS`, `OVERLAY:NEXT` (`OverlayKind::Frustum` landed in `528d204`; P36 `OverlayCurvePod` / Voxel view remain in `csg-render-rs`), `P37:SWEEPS`, `LOD:SIZE`, `GPU:D04`, `CSG:RPN-FLAG`. (`GPU:FRAMEPLANS` / `CSG:R00b` were closed by `PlanKind::Traffic` v1 + `PlanKind::Crowd` v3 + `PlanKind::Camera` v1; `APP:F21` closed via `#[serde(remote)]` + legacy dock migration; `RAIL:ROLL` closed upstream in `csg-rs@78a3dc9`.)

### Python and docs

| ID | Description | Owner | Pointer |
| --- | --- | --- | --- |
| `DPY:DLPACK-WAIT` | Exact `__dlpack__` wait: `cuda-core` keeps pending write events private (`allocation.rs:33` at `348895e`); today a context-wide synchronize. | lead (blocked on external `cuda-core`) | `wave_final.md` DPY |

### Old backlog (from the former `PLAN.md`, not re-verified)

| ID | Description | Owner | Pointer |
| --- | --- | --- | --- |
| `BK:SANITIZER` | P2: `cargo test --workspace -- --ignored` plus `compute-sanitizer` on live GPU paths (`cufft` `ManyDesc` / `Scratch` growth, `cudnn`, `cufile`, `optix`). The probabilistic scratch-race tests in `cufft` and `cusparse` have not run under the sanitizer. | lead | `audit/history/PLAN_milestones_M1-M6.md` |
| `BK:SPAN-TRAIT` | P3: consolidate the sealed `DeviceSpan` / `DeviceSpanMut` contracts of `cudnn`, `nccl`, `cufile` into `cuda-core-ext`. | lead | same |
| `BK:PROFILE` | Wrapper hot paths (`criterion`, A/B release) have not been benchmarked. | lead | same; `wave_final.md` Performance |

Item count: 15 open rows in `nv-rs` (7 verification/review, 4 build/release/CI, 1 python/docs, 3 old backlog; CSG renderer items moved to `csg-render-rs`).

Closed on 2026-11-29 (Wave 1 + Open-Source Split): `HOF:PY-FOLLOW` (`cuda-core-ext` `ManagedBuffer::{as_slice,as_mut_slice}` `unsafe` + `ManagedBuffer::zeroed` + `HostRegistration::unregister`, `cupti::{Subscriber,ActivityProfiler}::close`, Windows NVAPI `ErrorKind::General`), `BK:PY-DTYPE` (`python/nv-py/src/core.rs` reuses `dlpack::find_dtype_entry`), `W7.1` (`optix.rs`/`accel.rs` docs + root/crate/Astro docs synced), `DPY:P17` (`xtask py-stubs` emits 26 real PEP 561 `.pyi` files; `test_stub_sync.py` 8/8 OK), `APP:F21` (`#[serde(remote)]` preserving PascalCase JSON + legacy `FlightLab`/`FlightPlayer` dock migration in `csg-render-rs`), `RAIL:ROLL` (verified & strengthened in `csg-rs@78a3dc9`), and `DENY:LIC` (all private `ssoj13/*` dependencies and `LicenseRef-Proprietary` blocks removed from `nv-rs`; `deny.toml` allows only public `https://github.com/NVIDIA/cuda-rust.git`).

Closed on 2026-11-25..26 (`flight-navigator-rs` `92d30bd`, `nv-rs` `f93e61d`, `5324699`, `d70250e`, `39c71d4`, Wave 2 pending gate): `RAIL:GEN` (Flight Lab + Flight Player + live R0+R1 `GpuVoxelBaker` / `voxel_bake.cuh` auto-planner), `FILTER:FAST` (P41 `semantic_masks` fast path), `DEMO:FILTER` (P41 `VEGETATION`/`TERRAIN_FEATURE` + P42 OSM provenance `hidden_osm_classes`), `CSG:R00` (`CrowdFramePlan` v2 on generic `GpuFramePlan` runner in `frame_plan_runner.rs`; private steering deleted). Narrowed: `GPU:FRAMEPLANS` (crowd v2 + camera v1 done; `TrafficFramePlan` `CSG:R00b` remains), `OVERLAY:NEXT` (`Contours`, P42 `Axes`, GPU `Skeletons`, cached `FlightPath` done; frustum + P36 `OverlayCurvePod` remain), `DEMO:VIEWS` (#4 P42 object axes + skeletons + flight path done).

Closed by the csg-rs `fa5e170` adoption (`9b6e178`): `APP:F24` (the WGS84 HUD reads `SceneDescriptor::geo_origin`; the per-scene table in `ui.rs` is deleted; synthetic scenes show no coordinates).

Closed by the final wave (`ee08ade..a33d21f`, 7 items, plus `W5.4` split into `CI:EXEC` and `DENY:LIC`): `W5.2` (`208e628`; catalog-driven `xtask`, `dlssd`, companions, manifest and prebuilt marker, `release.yml` exit codes), `W4.3` (`0508d75`, `0714f65`; geo-origin part stays as `APP:F24`), `DEV:CI` (`a7b7b49`, written, not executed), `DPY:C20` (`473e1fe`, nine classes), `GPU:D07` and `GPU:D08` (`0714f65`), `APP:F27` (`0508d75`, `0714f65`). Closed earlier and absent here: `W4.1`, `W1.1..W1.6`, `W2.1..W2.3`, `W3.1..W3.6`, `W4.2`, `W5.1`, `W5.3`, `W6.1`, `W6.2`, GPU:D03, GPU:D21, RND:R10, RND:H13, APP:F19, `anim_range` sliders, async params upload, `nv-wgpu` submit timeout.

## 3. Decisions (ADR)

Newest decisions last. Operator delegated design decisions to the lead on 2026-11-23: decide, record, push after each green gate.

| # | Context | Decision | Rejected alternatives and why |
| --- | --- | --- | --- |
| 1 | Systemic 1: async GPU work frees buffers early. Measured on GPU: only a stream-ordered buffer (`uninitialized_async`) freed while ANOTHER stream still writes it is corrupted (20/20; synchronous and same-stream buffers 0/20). | Targeted: `curand` (caller buffers) leased via `cuda_core_ext::lease::enqueue_leased`; everything else fixed by ownership or same-stream checks; every `python/nv-py` binding leases. | Lease every wrapper entry point: about +2 us per call and new `NOT_READY` errors for a hazard that only exists for stream-ordered buffers crossing streams. Fork or upstream change to `cuda-core`: unnecessary, the lease API is already public. |
| 2 | Vendored, diverged copy of `camera-rs` in `nv-demo` hid 133 warnings behind a blanket allow. | Depend on upstream `camera-rs` (`9109108`); nv-demo-only feel opt-in through `NavExtras` / `CameraDriver::set_nav_extras`. `altitude_speed_multiplier` stays in `nv-demo` (`ui.rs`). | Keep the vendored copy: 29 of 33 files diverged, upstream fixes missing. Change defaults upstream: `camera-rs` has 8 other consumers. |
| 3 | `device/` test harness: two different `cuda-core` crates in the graph, none of the 15 GPU cases could build. | Keep NVIDIA upstream for the main workspace; add `[patch."https://github.com/NVIDIA/cuda-rust.git"]` in `device/Cargo.toml` redirecting to fork `ssoj13/cuda-rust_b` (`42cc04e`) inside `device/` only. Result: one `cuda-core`, 15/15 pass. | Re-export `cuda_device` from `optix_device` (`DPY:D3`): impossible, `ptx_asm!` expands to `cuda_device::ptx::...`; documented instead. Move everything to the fork or to NVIDIA only: the device code needs unmerged `cuda-oxide` patches (`ptx_asm!` up to 256 inputs, callable rooting, 64-bit pointers, named statics). |
| 4 | `python/nv-py` holds the largest P0 count. | Fix after Wave 1 in the wrapper crates (most of it disappears), then Wave 6. | Fix first: duplicates work that Wave 1 removes. |
| 5 | `nv-wgpu` raw Vulkan work could not be synchronised with wgpu. | Record into a `wgpu` command encoder and submit through `wgpu::Queue::submit`; own command runner, global submit mutex and dedicated barrier queue removed (`with_vulkan_barrier_queue` removed). | Keep raw `vkQueueSubmit` with a private lock: cannot be synchronised with wgpu's own submissions, undefined behaviour under the Vulkan spec. |
| 6 | `optix` IAS children built on another stream. | Require and check one stream (`Accel` records its build stream, `check_children`); document. | Lease every child in `instances_into`: per-child cost on the per-frame path, new dependency, `nv-demo` uses one stream. |
| 7 | `ngx` thread safety. | One process-wide mutex around every NGX call, `Send`/`Sync` kept. | Make `NgxVulkan` `!Sync`: does not cover the static `required_extensions` path Python calls from several threads. |
| 8 | `cublas` workspace dangling pointer and silent reset by `cublasSetStream`. | The handle owns the workspace buffer while set and refuses to switch streams; `clear_workspace` restores the default pool. | Two separate patches for the pointer and the reset. |
| 9 | cuBLASLt / descriptor raw attribute setters bypass typed validation. | `unsafe fn` (also `set_epilogue`, `set_bias_batch_stride`). | Re-validate every raw attribute: the attribute set is open-ended. |
| 10 | `nvenc` B-frames: `NV_ENC_ERR_NEED_MORE_INPUT` was an error. | `encode_picture` returns `EncodeOutcome { Ready, NeedMoreInput }`. | Keep status 17 as `Err`: the header calls it non-fatal and forbids locking the bitstream after it. |
| 11 | `cusparse` SpSV/SpSM/SpGEMM `scratch` parameter and dead `Budget` / `Unsupported` variants. | Scratch parameter reduced to a stream check, then removed in Wave 1b; dead variants removed together with the `python/nv-py` matches in Wave 6. | Keep a parameter that no longer supplies memory; remove variants early (breaks `python/nv-py/src/video.rs`). |
| 12 | Context identity: crates compared contexts with `Arc::ptr_eq`; `default_stream()` returns a fresh `Arc`; two `Context::new(0)` retain one primary context; DLPack imports were rejected. | Compare by value: `cuda_core_ext::same_context` / `same_stream` (native handle + context); crate-local copies deleted or delegating. | `Arc::ptr_eq`: rejects valid buffers and identical contexts behind different `Arc`s. |
| 13 | Teardown errors were mapped to an invented `CUDA_ERROR_UNKNOWN` in a sticky slot (about 20 sites); four `Scratch` implementations. | Typed teardown sink `cuda_core_ext::teardown`; one `Scratch` in `cuda_core_ext::scratch` (`cufft` wraps it; `optix::Scratch` kept separate for its temp/output accounting). | Keep per-crate sinks and scratch types: already diverged budget semantics. |
| 14 | Two cuDNN 9 builds cannot share a Windows process; the `import torch` `WinError 127` cause was not established. | cuDNN adopts an already-loaded copy; documented order: import `torch` before `nv_rs` (`python/nv-py/tests/conftest.py` imports torch first). | `reject_foreign_copy` from the root gate: superseded; the pytest failure was test order, not the loader. |
| 15 | Prebuilt bindings silently replaced failed generation (`LDR:L-01..L-03`). | No prebuilt fallback after a generator failure or when the SDK is present; header-hash warning; runtime version gate; single `nv_loader::catalog`. | Sticky prebuilt fallback: hides generator bugs and ABI drift. |
| 16 | `csg-rs` `24b22f5` derives a crowd-bone flag from the world's `DynamicKind` tag on every pack. | `nv-demo` identifies packed crowd bones by `inst_flags::CROWD_BONE`, owned by `csg-scene` (`a637df6`); GPU scatter, incremental repack and prefix packer test that bit. | Identify crowd bones by a `user_id` range (the previous host-side convention). |
| 17 | Classic geometry had camera-only motion vectors (`GPU:D03`); SDG fractal params missing in probe launches (`GPU:D21`). | New launch fields (`classic_motion_count` at 636 and the previous-transform pointer): `LaunchParams` / `Params` ABI grows 640 B to 648 B, checked by compile-time Rust `assert!` and CUDA `static_assert`. | Not recorded in `wave_nvdemo_followups.md` beyond the layout; none stated. |
| 18 | Alpha code of this repository. | No backward-compatibility shims, adapters or old codepaths for our own alpha code (global rule); removed variants and APIs are replaced, callers adapted. | Transitional shims kept "for now". |
| 19 | Operator process rules. | Lead model does not run clippy / tests / log triage (cheap subagent does); new tests are verified by reading them, no revert-and-rerun mutation runs; one gate per wave, workers edit disjoint files and never run cargo; push after each green gate. | Mutation reruns and per-worker builds: cost and `.cargo-lock` contention. |
| 20 | Prebuilt staging inferred completeness from file times and the inventory; that rejected every `cupti-sys` build (its `build.rs` appends a type after `generate`). | `nv-bindgen` writes `<lib>_manifest.json` last (`Origin::{Generated, Prebuilt}`, promised files must exist); `xtask prebuilt` stages exactly the files of a `generated` manifest and rejects out dirs without one; `xtask stage-dlls` uses `nv_loader::catalog::ALL` with typed `StageError` and companion DLLs. | Keep mtime comparison and the hand-kept `SPECS` table: false rejections and a second DLL list that drifted (`dlssd` was not shipped). |
| 21 | Missing optional SDKs on Linux targets (`L-32`). | One policy: NCCL and cuFile are required on Linux targets; NGX stays a warning (gated `cfg(has_ngx_sdk)`, the wrapper has a stub path). | Warn everywhere: hides a missing library until runtime. |
| 22 | C enum constants are `i32` under MSVC and `u32` under GCC (`unnecessary_cast` on the Linux target). | Bit-preserving `u32::from_ne_bytes(x.to_ne_bytes())`; one `optix::INSTANCE_FLAG_DISABLE_ANYHIT` for `nv-demo`. | `as u32` with `#[allow]`: breaks the clippy gate on one of the targets. |
| 23 | `nv-wgpu` waits polled with `timeout: None`; failures were printed. | `wait_submission_bounded` (`VULKAN_SUBMIT_TIMEOUT`), typed errors, drop failures recorded in `cuda_core_ext::teardown` under `Library::NvWgpu`; `nv-demo` prints the teardown sink once at exit. `ExternalSemaphore` drop stays a driver-side context sync (cannot be bounded from Rust). | Keep indefinite waits in Drop paths: a stalled driver hangs process exit. |
| 24 | Python handles had no deterministic release. | `close()`, `is_closed`, `__enter__` / `__exit__` on nine classes; state in `Arc<Mutex<Option<State>>>`; close waits for in-flight calls, drains the stream, still releases on sync failure and returns the error; idempotent; use after close raises `NvInvalidArgumentError`. | Rely on `Drop` only: not deterministic from Python. |
| 25 | RT pass is 98 % of the frame; the only available lever is the shader, which needs Nsight Compute and can change the image. | No speculative shader change; recorded as `PERF:RT`. | Host-side micro-optimisation: under 3 % of the frame, no measurable gain. |
| 26 | `cargo deny` licenses: crates without a `license` field. | Do not invent a license; per-crate exceptions only for real third-party licenses (`clipboard-win`, `error-code`, `epaint_default_fonts`). | A blanket `clarify` for the operator's crates: asserts a license nobody chose. |
| 27 | `nv-demo` accumulated 14 private `ssoj13/*` git dependencies (`csg-rs`, `exr-rs`, `fnav-rs`, `camera-rs`, `appbus-rs`, `egui-widgets-rs`), blocking clean open-source CI and vendoring of `nv-rs`. | Extract the analytical pure-CSG OptiX 9 engine and desktop studio into companion repo `csg-render-rs` (`csg-render-optix` headless zero-UI library + `csg-studio` binary, `528d204`), shrink `nv-rs` `nv-demo` to a self-contained open-source classic RTX showcase, switch `cuda-core-ext` dev-dep `gpu-info-rs` to crates.io, and restrict `deny.toml` `allow-git` to `["https://github.com/NVIDIA/cuda-rust.git"]`. | Keep private git deps behind feature flags inside `nv-rs`: `Cargo.lock` and `cargo deny` would still carry private SSH URLs and proprietary crates. |

## 4. Done history

One line per wave or milestone; the full text of each is in the archive.

### Audit waves (`audit/2026-11-23/plan2_full.md`)

- Audit (`8af9860`): 12 slices, 7 systemic defects, P0 / P1 ledgers; lead re-read 10 top items, 10 matched, `MED:DEC-1` downgraded P0 to P1.
- W1.1 (`8e84de4`, `05efa7e`) leases targeted (ADR-1). W1.2 context binding. W1.3 `Send`/`Sync` soundness (`cufft::Plan`, `ngx::VulkanSession`, `nccl::GroupGuard`, `nvdec`, `nvofa`, `nvjpeg`). W1.4 workspace ownership. W1.5 validation gaps. All `05efa7e`.
- W1.6 teardown sink and one `Scratch`: Wave 1b `1467778`.
- W2.1 `optix` (`InstanceBuffer` fence, tiled in-place denoise, grow failure, one-stream rule). W2.2 `nv-wgpu` encoder-based submit (ADR-5). W2.3 `cuda-core-ext` cubemap mips, mip clamp, semaphore drop. All `05efa7e`.
- W3.1..W3.6 `nv-demo` correctness (Fatal events, GrowDeviceBuffer ordering, Traffic toggle, SDG burst, denoiser fallback loop, depth/motion per projection, capture and persistence, frame loop): `4f457d0`, `gate_root_w3_w5.md`. `GPU:D04` blocked on csg-rs.
- W4.1 `camera-rs` (ADR-2): `a4eb85e`. W4.2 single `nv_loader::catalog` (`7a62138`, gated `4f457d0`).
- W5.1 `nv-bindgen` rules, runtime version gate (`7a62138`, `4f457d0`). W5.2 mostly (`stage-dlls` fails on missing libs, completeness not mtime, atomic writes). W5.3 `bootstrap.py` (`a246a6a`).
- W6.1 `device/` (`c04d692`). W6.2 `python/nv-py` (`8f7af2f`, `1467778`).
- Gate counts: `05efa7e` clippy clean, 379 passed (follow-up gate 375 / 0 / 203 ignored); `4f457d0` 467 / 0 / 204; `1467778` 467 / 0 / 205.
- Behaviour changes callers notice (per crate, Waves 1-2): see `plan2_full.md` "Behaviour changes callers will notice".

### Follow-ups and adoptions

- Wave 1-2 follow-up: `MED:CMP-4` bitcomp header validation (magic `NVZ\0`, 32-byte header, shortest stream 56 bytes), `nvjpeg` single retrieve, hardware-decided tests turned into regression tests, `cublas` emulation-desc retention, `optix` one-stream check.
- csg-rs adoption (`csg-rs` `24b22f5`): `ff1b178`, `0a96f69`, `76c02d9`, `dee0d00`, `a637df6`, merge `ea2161d`.
- nv-demo follow-up wave (`ee08ade`): see Status table.
- Final wave (`208e628`, `0508d75`, `0714f65`, `473e1fe`, `a7b7b49`, `a33d21f`; `wave_final.md`): see Status table and ADR 20-26.
- 2026-11-24..26 feature & `csg-rs` `bd5f73b` waves (`d4f1098..5b2b69b`, `flight-navigator-rs` `92d30bd`, `f93e61d`, `5324699`, `d70250e`, `39c71d4`, Wave 2 pending gate): `--bench-rail` / `--bench-views p37`, viewport/possession toolbars, 32 B GPU picking + P42 OSM provenance & `OBJECT_KEY_BIT` logical object selection, generic GPU overlay (`Contours`, P42 object-root `Axes`, GPU `Skeletons`, cached `FlightPath`, output-res DLSS composite), eye category filter (`semantic_masks` fast path + P42 `hidden_osm_classes`), Flight Lab & Flight Player + live R0+R1 `GpuVoxelBaker` (`voxel_bake.cuh`), generic `GpuFramePlan` runner (`Crowd` v2 + `Camera` v1), and `nvrtc::MathMode::StrictF32`.

### Old `PLAN.md` milestones (full text `audit/history/PLAN_milestones_M1-M6.md`)

- M1 (`03021de`, `033f1e1`): `DriverError(700)` via `random_vertex_access`, typed errors instead of `unwrap()` panics in `nv-demo`.
- M2 (`033f1e1`): 48 `cublasLt*` and 19/19 `cusolverMg*` entry points wrapped; coverage mapping and `-p xtask` in CI.
- M3 (`ae7c323`): FFI-1..4 (cuFFT scratch retention, `ManyDesc`, sealed `DeviceSpan`, `exec_c2r` `&mut`), PY-1..4 DLPack safety, INFRA-1/2, numeric DLL version sort.
- M4 (`60f9bb4`): manifest cleanup, nightly verification, README / CHANGELOG / docs sync.
- M5 (`py-stubs`): `cargo xtask py-stubs <generate|check>`, PyO3 macros, stub-sync test wired into CI and `bootstrap.py`.
- M6 (`5b4fcf8`, `2c557a6`, `d3ac3f1`, `8e55b4d`): pure-CSG worlds, articulated crowds, 110-variant Inspector, `Motion` AOV, atomic SDG JSON export, 60 Hz paced UI, OptiX `7999` diagnostics.

### `plan1.md` (nv-demo bughunt and acceleration, closed; `audit/2026-11-23/plan1_nvdemo.md`)

- 2026-11-23, baselines `nv-rs` `5a58bab`, `csg-rs` `539f244`: 10 P0 correctness bugs (road tile `t_box_in`, double-negated normals, `+Inf` bloom NaN, `rr_last_exposure` NaN sentinel, PQ10 recording stall, lockstep input loss, Orbit dropdown, cursor grab, `SaveJpeg`, crowd desync) fixed in Wave 1 (traps kept in root `AGENTS.md`, fixed in `02c1cd9`).
- Waves 2-3 (multi-AABB GAS, spill elimination, SER and shadow SBT, AOV early-out, half-res bloom, static-tail split, GPU crowd steering, caches, UI hygiene) all ticked in that file; the "typed payloads" statement in it is wrong (payloads are plain 8-word, `GPU:D31`).

## 5. Refuted and narrowed findings

No code change for the refuted part. Per-item loader verdicts (`LDR:L-01..L-37`) and the `nv-demo` / `xtask` ledgers exist only in worker notes and the commit message of `7a62138`; no per-finding refuted list was recorded for them.

- `BLA:LT-10`: `cublasLtMatmul` itself rejects an undersized workspace (`cublasLt.h:1017-1019`).
- `SOL:S2`: Mg `lwork` is `unsafe fn` with an explicit contract. `SOL:S4`: the module makes no zero-allocation promise.
- cuDNN workspace ownership: cuDNN takes the workspace per call, `Handle` holds none.
- `SYS:NGX-5`: `DlssOptimalSettings` fallbacks mirror the SDK helper. `SYS:NVAPI-1`, `SYS:NVML-2` (no init needed for error strings), `SYS:NVML-1` (literal correct and intentional).
- `SYS:NVRTC-1`: log-fetch error is typed. Null `CStr` checks in `cupti`/`nccl`/`nvrtc`: all seven sites already check.
- `MED:DEC-5` mechanism: `vidLock` is unrelated to the decoder (`cuviddec.h:306`). `MED:ENC-8` for CUDA arrays: pitch is defined differently.
- `MED:CMP-9` compression-level part: levels above the maximum are accepted by design (`cascaded.h:157-165`); nvCOMP internal scratch never crosses streams.
- `OPX:PF1`: SBTs are built only at pipeline creation; stream-ordering them would create the measured cross-stream hazard.
- `IOP:NW-13`: unreachable once the dedicated barrier queue is removed.
- Systemic 1 inside wrappers: scratch buffers in `cublas`, `cudnn`, `cusolver`, `nvcomp`, `optix` are allocated and used on one checked stream; real cross-stream cases were `cusparse` SpSV/SpSM/SpGEMM (fixed by ownership) and caller buffers (`curand`, leased).
- Hardware-decided: `IOP:CE-06` REFUTED (driver accepts DEDICATED for a D3D12 heap import); `MED:DEC-3` not reproduced (24 frames, min PSNR 57.55 dB); `OPX:D2` no corruption on this driver (still outside the OptiX contract); `BLA:FFT-03` cuFFT itself rejects mixed NULL / non-NULL embeds, wrapper matches; `MED:CMP-4` CONFIRMED and fixed; `DPY:D2` PLAUSIBLE then confirmed (`got 3060 want 65517`) and fixed.
- A worker fix reverted by the gate: `MED:JPG-6` (`reserve` + `unsafe set_len` returned uninitialised heap because a second retrieve succeeds without writing); `resize` + `truncate` restored.
- Narrowed: `SYS:CUPTI-3` (field offsets identical across record versions; the reference to a larger struct was formal UB, fixed). `BLA:SEAM-01` / `SOL:X1` / `MED:X-1` P0 ratings do not hold for callers using only safe constructors.
- Wave 3 / 5 / 6 / 1b: `DPY:D3` fix direction impossible (ADR-3); `DPY:D7` doc-only (stack-local `Footprint2d` works under 64-bit pointers); `DPY:D9` not a wrapper bug (driver 621.24 returns key 0 for current-hit vertices, test accepts both); "`spin_speed` unreachable in `ui.rs`" refuted (reachable at `ui.rs:805`); "`cudnn` is the only crate using `Arc::ptr_eq`" refuted (`same_stream` and the `cublas` handle did too); `probe_libraries` key changes and `NV_RS_DEBUG` meaning: nothing in `python/` depends on them; the loader was not established as the cause of the `import torch` `WinError 127` (ADR-14).

- Final wave (`wave_final.md`), refuted as open: `L-31(b)` (zlib failure already in `diag::record_event`), `L-33`, `L-24`, `L-25`, `L-28`, `L-29`, `L-34`, `L-35`, `L-37` (already fixed in Wave 5), `APP:F27` for `nv-demo` (every `device.poll` already waits one submission with `GPU_COPY_WAIT_TIMEOUT`), `CAM:D09`, `CAM:D12`, `RND:H5`, `RND:H6` (already fixed), `IOP:NW-20` part (a) (no runner left), `MED:X-2` entry-macro and nvdec "UNKNOWN" parts, `SE-05` (already fixed in `sys_ext.rs`); `P14` accepted as valid (legacy capsule allowed); `device/.optix_device_tests.oxide-pipeline.lock` already untracked and ignored. Partly confirmed: `GPU:D07`, `GPU:D08`, `APP:F24`. Confirmed by measurement: Linux-target builds got MSVC `vadefs.h` / `vcruntime.h` (fixed: `system_include_dirs` only for windows-msvc, `cross_include_dir`).

## 6. Verification rules and gates

Rules: every audit finding is a claim until the code and the native header are re-read, and, where reading cannot decide, measured on hardware. A test that asserts a hazard must be backed by a hardware reproduction (three such tests were removed or inverted). No `#[allow]` to silence warnings, no swallowed errors, no shims. Preserve CUDA context ownership and stream ordering in wrappers. GPU tests marked `#[ignore]` need explicit execution; compile success does not verify driver behaviour, stream ordering, callbacks or interop. A successful root workspace check does not validate `device/` or `python/`.

Gates (one agent per workspace, one build at a time, never concurrent with other cargo runs):

| Workspace | Commands |
| --- | --- |
| Root | `cargo clippy --workspace --all-targets --message-format=short -- -D warnings`; `cargo test --workspace --quiet`; ignored GPU tests of touched crates: `cargo test -p <crate> -- --ignored --test-threads=1` (`nvcomp` needs `NVCOMP_ROOT=.sdk\nvcomp`); `coverage check` (regenerate `COVERAGE.md` if stale) |
| `nv-demo` run | `cargo run -p nv-demo --release`: the shader compiles at app start, so a green build is not enough; check it starts and renders the classic RTX stage (Hero SDF Fractal, glass satellites, OMM Halo, SER, DLSS SR/RR, cuFFT bloom) with empty logs |
| `python/` | inside `python/`: `cargo clippy --all-targets --message-format=short -- -D warnings`; `cargo test --lib`; `cargo test --lib -- --ignored --test-threads=1`; `maturin develop` then `pytest python/nv-py/tests` with `NVCOMP_ROOT=.sdk\nvcomp` (tests import `torch` first); `cargo run -p xtask -- py-stubs check` |
| `device/` | inside `device/`: `cargo oxide build --arch sm_86`; `cargo oxide run --arch sm_86` (15/15 GPU cases); `cargo clippy --workspace --all-targets` |

Known environment results: NVAPI sees 0 connected displays on this machine (one pytest and the `nvapi` hardware test skip HDR/VRR only there). Nothing was run on Linux.

## Archive

- `audit/2026-11-23/plan2_full.md`: full workspace bughunt and remediation plan (findings, P0 ledger, decisions table, execution record, refuted findings).
- `audit/2026-11-23/plan1_nvdemo.md`: closed `nv-demo` bughunt and acceleration plan.
- `audit/2026-11-23/TODO_final.md`: last execution tracker.
- `audit/history/PLAN_milestones_M1-M6.md`: old master plan with milestones M1..M6 and backlog.
- `audit/2026-11-23/*.md`: slice ledgers `01..12`, gate and wave reports.
