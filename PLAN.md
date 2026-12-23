# nv-rs — Authoritative Plan & Handoff

> Single source of truth for current status, resume pointer, open items, active ADRs, measured baselines, and verification gates (updated `2026-12-13`). Historical closed ledgers (`HANDOFF.md`, `plan1.md`, `plan2_full.md`, `plan3.md`, `wave_final.md`) live in [`CHANGELOG.md`](CHANGELOG.md) and git history. Repository guide: [`AGENTS.md`](AGENTS.md); diagrams: [`DIAGRAMS.md`](DIAGRAMS.md).

## 1. Current State & Resume Pointer

- **OptiX IAS (2026-12-23)**. [Instance buffers](crates/optix/src/accel.rs) now share child ownership across pose updates and bound spare capacity on growth. Check `instance_growth_bounds_spare_capacity` and run the ignored GPU test `instances_into_shares_pose_only_refs_and_isolates_replacements` for partial and full replacements.
- **Current work** follows `008783a`. See the [unreleased changes](CHANGELOG.md#unreleased) for `SgemmArena`, GEMM validation, handle and workspace lifetime, runtime selection and capture cleanup. The CI and hardware results below describe the earlier `6c2c8e3` baseline.
- **Open-source invariant**: **zero private git dependencies**. `deny.toml` allows only crates.io + `https://github.com/NVIDIA/cuda-rust.git` (`cargo deny check`: `advisories ok, bans ok, licenses ok, sources ok`). Pure-CSG worlds, `csg-render-optix`, `csg-studio`, and `csg-flight-nav` live in companion repo `csg-rs`.
- **CI/CD & Docs**: GitHub Actions `CI` **5/5 GREEN** (`check` Ubuntu + Windows, `cargo deny`, `device build`, `workspace` Windows) and `Deploy Docs to GitHub Pages` GREEN (`docs/` Starlight 20 pages + 6 SVG/WebP visuals in `docs/slides/`).
- **Hardware verification (`RTX 3080 Ti`, `sm_86`, CUDA 13.3, OptiX 9.1, Windows 11)**:
  - Host gates: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo deny check` — all GREEN.
  - Live RTX GPU tests: **169/169 PASS** across all 18 runtime-backed targets (`cufft` 3, `curand` 4, `cupti` 5, `cusparse` 11, `cudnn` 5, `optix` 68, `nv-wgpu` 14, `nv-kit` 2, `cublas` 9, `cusolver` 9, `nvrtc` 4, `nvjpeg` 7, `nvml` 1, `nvenc` 4, `cuda-core-ext` 14, `nvapi` 1, `npp` 4, `nv-demo` 3) + **`ngx` Vulkan harness 2/2 PASS** (`ash`, 0 teardown errors). Only `nvcomp` lacks `nvcomp64_*.dll` on this host.
  - `compute-sanitizer`: `memcheck` **0 errors** (`cufft`, `cusparse`, `cudnn`, `cublas`, `optix`, `nv-demo` NURBS OMM veil); `synccheck` **0 errors** (`cufft`, `optix`); `racecheck` **0 hazards** (`cufft`).
  - `nv-demo`: sculpted periodic bicubic **NURBS hyperboloid astral rain veil** in smooth 3D noisy space (`48 × 12` tris, analytical $C^2$ normals, 32-phase live Hardware OMM `Accel::refit_triangles` + synchronized `__anyhit__omm`), installed to `~/.cargo/bin/nv-demo.exe`.
- **Recent completed waves**:
  - `2026-12-12` (`6c2c8e3`): `nv-demo` NURBS astral rain OMM veil, `CUPTI:PANIC-RESET`, `GPU:RERUN`, `BK:SANITIZER`, `BK:SPAN-TRAIT` (`cuda_core_ext::span::{DeviceSpan, DeviceSpanMut}` SSOT), `SYS:NGX-HARNESS`, `BK:PROFILE` (`criterion`), `REV:W1`/`REV:W2` audits, `LDR:L-31a` (ADR-8 below).
  - `2026-12-12` (`434ca96..6939871`): CI/CD 5/5 fix (`CI:EXEC`), SSH remote, 6 README/Starlight diagrams & banners.
  - `2026-12-09` (`10dd143`): `nv-kit` / `nv-loader::optix_sdk` / `nv-demo` `/bughunt` (`BH3-01..25`) + window geometry persistence.
  - `2026-11-29..30` (`9b9eb94`): open-source split from `csg-rs`, `HOF:PY-FOLLOW`, `BK:PY-DTYPE`, `DPY:P17` (26 PEP 561 `.pyi` stubs).

## 2. Open Items

| ID | What | Blocker / Owner |
| --- | --- | --- |
| `BLAS:LEASE` | Ordinary `Handle` GEMM calls validate contexts but acquire no operand leases. Callers must order external cross-stream access and keep buffers alive through completion. | Extend lease coverage beyond `SgemmArena` and test conflicting access on a second stream. |
| `LDR:CUBLASLT` | `cublaslt-sys` lacks a runtime ABI major check. An unversioned Linux link or a Windows wildcard may select an older runtime. | Validate the runtime against the generated headers before expanding the cuBLASLt soname list. |
| `VIS:DEMO` | Interactive visual inspection of `nv-demo` (Hero SDF fractals, NURBS hyperboloid astral rain OMM/Any-Hit veil, SER, DLSS SR/RR, cuFFT bloom, NVRTC hot-reload, MP4/JPEG export). | Human at desktop (`~/.cargo/bin/nv-demo.exe` ready) |
| `LNX:ALL` | Live Linux execution of `nccl` (needs 2+ GPUs), `cufile` (needs GDS), `python/` Linux wheel build, and Linux `nvcomp` headers. *(Linux compile + clippy already clean in CI.)* | Needs Linux GPU host |
| `PREBUILT:REGEN` | Run `cargo xtask prebuilt` once newer SDKs (NVAPI ≥ 62115, cuDNN, NGX, OptiX) are installed locally; regenerating on older local NVAPI (61683) would downgrade committed bindings. | Needs newer SDKs |
| `DEV:FORK` | Track upstream `NVIDIA/cuda-rust` `main` alignment for root, `device/`, and `python/`. | Ongoing upstream watch |
| `DPY:DLPACK-WAIT` | Replace context-wide sync in `__dlpack__` with exact pending write-event wait once `cuda-core` exposes pending write events. | Blocked on upstream `cuda-core` |

*(Note: All pure-CSG world renderer, ocean, crowd/traffic, Flight Lab, EXV, and `csg-studio` items live in `csg-rs/PLAN.md`. The `nv-rs`-side contracts from `csg-fit-rs` — primary CUDA context sharing via `same_context`, `nvrtc::MathMode::StrictF32`, and stream-ordered async OptiX launch — are already shipped.)*

## 3. Active Architecture Decisions (ADR)

| # | Context | Decision | Rejected Alternative & Why |
| --- | --- | --- | --- |
| 1 | Open-source hygiene & CI (`nv-demo` previously carried 14 private `ssoj13/*` git deps). | Keep `nv-rs` 100% open-source (`allow-git = ["https://github.com/NVIDIA/cuda-rust.git"]` in `deny.toml`, crates.io `gpu-info-rs`). Pure-CSG / studio code lives in `csg-rs`. | Feature-gating private deps in `nv-rs`: `Cargo.lock` and `cargo deny` would still expose private SSH URLs. |
| 2 | Stream-ordered buffers (`DeviceBuffer::uninitialized_async`) dropped while used on another stream corrupted memory 20/20 on RTX. | Lease cross-stream caller buffers via `cuda_core_ext::lease::enqueue_leased`; compare contexts/streams by value (`same_context` / `same_stream`), never `Arc::ptr_eq`. | Always context-syncing on drop: destroys async throughput; `Arc::ptr_eq` breaks DLPack imports and `default_stream()`. |
| 3 | Shared wrapper contracts (`DeviceSpan`, scratch workspaces, teardown errors). | Single SSOT in `cuda-core-ext`: `span::{DeviceSpan, DeviceSpanMut}` (`unsafe trait`, re-exported by `cudnn`/`nccl`/`cufile`), `Scratch`, and bounded `teardown` sink (`Drop` never panics or overwrites `CUDA_ERROR_UNKNOWN`). | Per-crate duplicated traits and silent `let _ =` teardown drops. |
| 4 | `nv-wgpu` Vulkan queue synchronization & `wgpu 30` fatal `DeviceLost` panics. | Record all raw Vulkan work into a `wgpu::CommandEncoder` and submit via `wgpu::Queue::submit` (`submit_vulkan_raw`, zero raw `vkQueueSubmit`); wrap `Device::poll` in `catch_unwind` + `VULKAN_SUBMIT_TIMEOUT`. | Raw `vkQueueSubmit` on `wgpu`'s `VkQueue`: races concurrent `wgpu` submits; unbounded `poll` hangs process exit / aborts `Drop`. |
| 5 | Prebuilt bindings previously hid generator errors; runtime DLL lists drifted (`dlssd` missing). | Single `nv_loader::catalog` + version gates; `nv-bindgen` writes `<lib>_manifest.json` and falls back to prebuilt ONLY on `NV_RS_USE_PREBUILT=1`, absent SDK, or unloadable libclang (never on generator errors; in-tree `Sdk::CrateDir` fixtures bypass `NV_RS_USE_PREBUILT=1`). | Sticky prebuilt fallback and duplicated DLL tables: masked ABI drift and generator bugs. |
| 6 | Cross-platform C enum signedness (`i32` MSVC vs `u32` GCC). | Use bit-preserving `u32::from_ne_bytes(x.to_ne_bytes())` instead of `as u32` casts. | `as u32` with `#[allow(clippy::unnecessary_cast)]`: hides real cast bugs and breaks `-D warnings`. |
| 7 | Python handles lacked deterministic release and IDE typing. | Nine `nv_rs` classes expose idempotent `close()` + `__enter__`/`__exit__`; `cargo xtask py-stubs` generates & verifies 26 PEP 561 `.pyi` files. | Relying solely on Python GC / `__del__`: nondeterministic VRAM/context teardown. |
| 8 | `cudnn64_9.dll` loads split companion DLLs (`cudnn_graph64_9.dll`, `cudnn_ops64_9.dll`, ...) by bare filename on Windows (`LDR:L-31a`). | Keep leaf-first eager `preload_siblings` (`crates/cudnn-sys/src/cudnn_sys.rs`) paired with `loaded_copy` `adopt` hook (PyTorch imported before `nv_rs` shares one cuDNN copy). | `SetDllDirectoryW` / `AddDllDirectory`: mutates process-global DLL resolution unsafely for unrelated host plugins/wheels; lazy per-feature loading fails mid-inference. |

## 4. Measured `criterion` Hot-Path Baselines (`2026-12-12`, release)

Run via `cargo bench -p nv-loader -p cuda-core-ext -p nv-kit --bench hot_paths`:

| Benchmark | Median Time | Throughput |
| --- | --- | --- |
| `nv_loader/diag_is_enabled_off` | `2.73 ns` | — |
| `nv_loader/glob_match_dll_versioned` | `720 ns` | — |
| `nv_loader/diag_gpu_alloc_free_pair` | `724 ns` | — |
| `cuda_core_ext/teardown_check_success_fast_path` | `2.63 ns` | — |
| `cuda_core_ext/media_psnr_u8_1080p` | `2.68 ms` | `737.5 MiB/s` |
| `nv_kit/unpack_pitched_rgba8_1080p` | `937 µs` | `8.25 GiB/s` |
| `nv_kit/ptx_cache_key_128_32kib` | `49.6 µs` | `618.7 MiB/s` |
| `nv_kit/mp4_muxer_write_16kib_pframe` | `45.4 µs` | `344.5 MiB/s` |

## 5. Verification Gates

| Scope | Commands |
| --- | --- |
| Root workspace | `cargo fmt --all -- --check`; `cargo clippy --workspace --all-targets --message-format=short -- -D warnings`; `cargo test --workspace --quiet`; `cargo deny check` |
| Live GPU & Sanitizer | `cargo test -p <crate> -- --ignored --test-threads=1`; `compute-sanitizer --tool memcheck --error-exitcode 1 <test_exe> --ignored --test-threads=1` |
| `nv-demo` | `cargo build -p nv-demo --release` & `cargo test -p nv-demo -- --ignored --test-threads=1` |
| `python/` | inside `python/`: `cargo clippy --all-targets -- -D warnings`; `cargo test --lib`; `maturin develop && pytest python/nv-py/tests`; `cargo run -p xtask -- py-stubs check` |
| `device/` | inside `device/`: `cargo oxide build --arch sm_86`; `cargo oxide run --arch sm_86`; `cargo clippy --workspace --all-targets` |
| `docs/` | inside `docs/`: `bun run build` |
