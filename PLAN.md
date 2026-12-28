# nv-rs — Authoritative Plan & Handoff

> Single source of truth for current status, resume pointer, open items, active ADRs, measured baselines, and verification gates (updated `2026-12-28`). Historical closed ledgers (`HANDOFF.md`, `plan1.md`, `plan2_full.md`, `plan3.md`, `wave_final.md`) live in [`CHANGELOG.md`](CHANGELOG.md) and git history. Repository guide: [`AGENTS.md`](AGENTS.md); diagrams: [`DIAGRAMS.md`](DIAGRAMS.md).

## 1. Current State & Resume Pointer

- **Unified `nv-*` crates.io readiness (`2026-12-28`)**: All 48 publishable workspace crates (including the `crates/nv-rs` umbrella facade crate and `nv-cuda-ext`, `nv-optix`, `nv-cublas`, `nv-cublas-sys`, `nv-cublaslt-sys`, `nv-api`, `nv-ml`, `nv-demo` with `publish = true`; internal `nv-bindgen-fixture`, `xtask`, `device/*`, `python/*` remain `publish = false`) carry complete `crates.io` metadata (`authors`, `homepage`, `documentation`, `readme`, `keywords`, `categories`, `exclude = ["AGENTS.md"]`, `[package.metadata.docs.rs]`), declare crates.io `cuda-core = "0.5"`, `cuda-bindings = "0.5"`, and `gpu-info-rs = "0.1.6"` (largest compressed `.crate`: `nv-npp-sys` at `0.41 MiB`, well under the `10 MiB` limit), and are gated by `cargo xtask publish-plan --check` (5 deterministic topological waves, 0 issues). Root `Cargo.toml` carries a temporary `[patch.crates-io]` to `NVIDIA/cuda-rust` `main#92b68869` until `cuda-bindings` `0.5.2+` publishes the Windows MSVC `positive_enums` fix (see ADR-9, `NVIDIA/cuda-rust#2013`).
- **Recent core additions & safety closures (`2026-12-23..28`)**:
  - `BLAS:LEASE` **CLOSED**: all ordinary `nv-cublas` `Handle` GEMM/batched/strided-batched/Ex and `LtHandle` matmul/transform calls now acquire operand completion leases via `nv_cuda_ext::lease::enqueue_leased` (verified on RTX 3080 Ti with deterministic cross-stream conflict & drop-in-flight test `gpu_handle_gemm_leases_operands_and_rejects_cross_stream_conflict`); `SgemmArena` retains its capture-friendly session leases.
  - `LDR:CUBLASLT` **CLOSED**: `nv-cublaslt-sys` now enforces `cublasLtGetProperty(MAJOR_VERSION)` against header `CUBLAS_VER_MAJOR` plus required core export validation before caching; `nv_loader::catalog::CUBLASLT` Linux candidates expanded to `.so.13/.12/.11/.so`.
  - `nv-optix`: shared child ownership & bounded capacity growth in `InstanceBuffer` (`crates/nv-optix/src/accel.rs`) plus `nv-optix::batched` (`BatchedIasBuild`, `BatchedIasRefit`, `DevicePacker`).
  - `nv-cuda-ext`: added `transfer` (`copy_h2d_pitched`, `copy_d2h_pitched`, `copy_d2d_pitched`, `memset_d8_async`), `driver` (`EventFlags`, `Event::record`, `Stream::wait_event`, `PrimaryContext`), and `graph_cond` (CUDA 12.4/12.8 conditional graph helpers).
- **Open-source invariant**: **zero private git dependencies**. `deny.toml` allows only crates.io + `https://github.com/NVIDIA/cuda-rust.git` (`cargo deny check`: `advisories ok, bans ok, licenses ok, sources ok`). Pure-CSG worlds, `csg-render-optix`, `csg-studio`, and `csg-flight-nav` live in companion repo `csg-rs`.
- **CI/CD & Docs**: GitHub Actions `CI` (`check` Ubuntu + Windows incl. `xtask publish-plan --check`, `xtask coverage check`, and `xtask py-stubs check`, `cargo deny`, `device build`, `workspace` on **both `windows-latest` and `ubuntu-26.04`** using committed `x86_64-pc-windows-msvc` and `x86_64-unknown-linux-gnu` prebuilt bindings across all 20 Linux `*-sys` crates incl. `nv-nccl-sys` & `nv-cufile-sys`, `nv-rs --all-features`, `python/nv-py` clippy, and `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`), `Release` (`nv-demo` portable bundles + `abi3-py311` Python wheels for Windows & Linux), and `Deploy Docs to GitHub Pages` (`docs/` Starlight 20 pages + 6 SVG/WebP visuals in `docs/slides/`).
- **Lean 4 verified PTX, `SharedFrameRing`, examples & bench runner (`2026-12-28`)**:
  - `crates/nv-kit/src/verified_ptx.rs` embeds the Lean 4 verified `sm_75` PTX (`14.7 KiB`, `0 trap`, all 37 `mir.assert` checks elided, zero Lean dependency for crates.io consumers) from `device/verified-kernels`: `FftBloomPass` executes the proven PSF/spectrum kernels, and `VideoRecorder` (`crates/nv-kit/src/gpu_export.rs`) executes the proven `rgba8_to_luma_bt709` + `rgba8_to_nv12_uv_row` kernels for `SdrH264` + `Rgba8` with zero runtime NVRTC compilation (verified end-to-end on RTX 3080 Ti).
  - `crates/nv-wgpu/src/frame_ring.rs` adds reusable `SharedFrameRing` (2..8 256-byte row-aligned `SharedBuffer` slots, monotonic timeline `InteropSemaphore`, generation-tagged `FrameTicket`s, `copy_to_texture`, bounded panic-free `drain`/`resize` — verified live on RTX 3080 Ti).
  - `crates/nv-rs` enables `docs.rs` `all-features = true` + `doc(cfg(feature = "..."))`; all 8 runnable `examples/` (`nv-cublas/sgemm`, `nv-cufft/fft2d`, `nv-rtc/saxpy`, `nv-wgpu/wgpu_interop`, `nv-optix/optix_triangle`, `nv-ml/gpu_telemetry`, `nv-jpeg/roundtrip_jpeg`, `nv-enc/encode_h264`) verified live on RTX 3080 Ti.
  - `COVERAGE.md` synced (`cublaslt` 36 tested on GPU, `cufft` 19/19, `nvjpeg` 45/45) and gated via `xtask coverage check`; `bootstrap.py bm`/`bench` adds Criterion JSON regression checking against `benches/baseline.json`.
- **Hardware verification (`RTX 3080 Ti`, `sm_86`, CUDA 13.3, OptiX 9.1, Windows 11)**:
  - Host gates: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo deny check`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --exclude nv-npp-sys --no-deps`, `cargo package --workspace --exclude nv-bindgen-fixture --exclude xtask --allow-dirty --no-verify`, `xtask py-stubs check`, `python/nv-py` clippy — all GREEN.
  - Live RTX GPU tests (`2026-12-28`, post-`nv-*` rename): **135/135 PASS** across all 19 runtime-backed Windows crates (`nv-cufft` 3, `nv-curand` 4, `nv-cublas` 11, `nv-cusolver` 9, `nv-cusparse` 11, `nv-cudnn` 5, `nv-cuda-ext` 22, `nv-wgpu` 14, `nv-rtc` 4, `nv-cupti` 5, `nv-ml` 1, `nv-api` 1, `nv-jpeg` 7, `nv-enc` 4, `nv-npp` 4, `nv-ngx` 3 incl. 2 Vulkan DLSS harness, `nv-kit` 2, `nv-demo` 3, `nv-optix` 22 covering `batched`/IAS sharing/denoiser) + **`device/verified-kernels` 7/7 Lean 4 verified kernels PASS**. Only `nv-comp` lacks `nvcomp64_*.dll` on this host.
  - `compute-sanitizer`: `memcheck` **0 errors** (`nv-cufft`, `nv-cusparse`, `nv-cudnn`, `nv-cublas`, `nv-optix`, `nv-demo` NURBS OMM veil); `synccheck` **0 errors** (`nv-cufft`, `nv-optix`); `racecheck` **0 hazards** (`nv-cufft`).
  - `nv-demo`: sculpted periodic bicubic **NURBS hyperboloid astral rain veil** in smooth 3D noisy space (`48 × 12` tris, analytical $C^2$ normals, 32-phase live Hardware OMM `Accel::refit_triangles` + synchronized `__anyhit__omm`), installed to `~/.cargo/bin/nv-demo.exe`.
- **`cuda-oxide` Lean 4 `#[verify]` pilot (`2026-12-28`)**: `device/verified-kernels` (`publish = false`, zero Lean dependency for crates.io consumers) proves **7** production-equivalent `nv-kit` compute kernels (`compute_psf_norm`, `normalize_psf_spectrum`, `freq_mul_psf_plane`, `bright_pass_extract_1d`, `composite_bloom_plane`, `rgba8_to_luma_bt709`, `rgba8_to_nv12_uv_row`) in Lean `v4.33.1` (`0 sorryAx`, **37 `mir.assert` bounds checks elided before PTX lowering**), builds portable Turing+ PTX (`cargo oxide build --arch sm_75`), and verifies exact numerical results + host `LaunchContractError` rejection on RTX 3080 Ti (`cargo oxide run --arch sm_86`). Evaluated `crates/nv-optix/src/device/pack_instances.cu` and recorded scope boundaries in ADR-10.
- **Recent completed waves**:
  - `2026-12-28`: Unified `nv-*` crate rename (47 publishable crates + crates.io metadata + `cuda-core`/`cuda-bindings` `0.5`), `BLAS:LEASE`, `LDR:CUBLASLT`, `device/verified-kernels` Lean 4 `#[verify]` pilot, docs sync (`plan4.md`).
  - `2026-12-12` (`6c2c8e3`): `nv-demo` NURBS astral rain OMM veil, `CUPTI:PANIC-RESET`, `GPU:RERUN`, `BK:SANITIZER`, `BK:SPAN-TRAIT` (`nv_cuda_ext::span::{DeviceSpan, DeviceSpanMut}` SSOT), `SYS:NGX-HARNESS`, `BK:PROFILE` (`criterion`), `REV:W1`/`REV:W2` audits, `LDR:L-31a` (ADR-8 below).
  - `2026-12-12` (`434ca96..6939871`): CI/CD 5/5 fix (`CI:EXEC`), SSH remote, 6 README/Starlight diagrams & banners.
  - `2026-12-09` (`10dd143`): `nv-kit` / `nv-loader::optix_sdk` / `nv-demo` `/bughunt` (`BH3-01..25`) + window geometry persistence.
  - `2026-11-29..30` (`9b9eb94`): open-source split from `csg-rs`, `HOF:PY-FOLLOW`, `BK:PY-DTYPE`, `DPY:P17` (26 PEP 561 `.pyi` stubs).

## 2. Open Items

| ID | What | Blocker / Owner |
| --- | --- | --- |
| `VIS:DEMO` | Interactive visual inspection of `nv-demo` (Hero SDF fractals, NURBS hyperboloid astral rain OMM/Any-Hit veil, SER, DLSS SR/RR, cuFFT bloom, NVRTC hot-reload, MP4/JPEG export). | Human at desktop (`~/.cargo/bin/nv-demo.exe` ready) |
| `LNX:MULTI` | Bare-metal multi-GPU Linux verification of `nv-nccl` (2+ GPUs) and kernel-mode GDS NVMe `nv-cufile`. *(Single-GPU WSL2 Ubuntu verified: 20 Linux `*-sys` prebuilt sets committed, `ubuntu-26.04` workspace CI + Linux `release.yml` wheels live, `nv-nccl` 4/4 & `nv-cufile` 7/7 GPU tests PASS on RTX 3080 Ti.)* | Needs bare-metal multi-GPU Linux host |
| `PREBUILT:REGEN` | Run `cargo xtask prebuilt` once newer SDKs (NVAPI ≥ 62115, cuDNN, NGX, OptiX) are installed locally; regenerating on older local NVAPI (61683) would downgrade committed bindings. | Needs newer SDKs |
| `DEV:FORK` | Drop root `[patch.crates-io]` for `cuda-core` / `cuda-bindings` once `NVIDIA/cuda-rust` publishes `0.5.2+` with the Windows MSVC `positive_enums` fix. | Upstream `NVIDIA/cuda-rust` |
| `DPY:DLPACK-WAIT` | Replace context-wide sync in `__dlpack__` with exact pending write-event wait once `cuda-core` exposes pending write events. | Blocked on upstream `cuda-core` |

*(Note: All pure-CSG world renderer, ocean, crowd/traffic, Flight Lab, EXV, and `csg-studio` items live in `csg-rs/PLAN.md`. The `nv-rs`-side contracts from `csg-fit-rs` — primary CUDA context sharing via `same_context`, `nv_rtc::MathMode::StrictF32`, and stream-ordered async OptiX launch — are already shipped.)*

## 3. Active Architecture Decisions (ADR)

| # | Context | Decision | Rejected Alternative & Why |
| --- | --- | --- | --- |
| 1 | Open-source hygiene & CI (`nv-demo` previously carried 14 private `ssoj13/*` git deps). | Keep `nv-rs` 100% open-source (`allow-git = ["https://github.com/NVIDIA/cuda-rust.git"]` in `deny.toml`, crates.io `gpu-info-rs`). Pure-CSG / studio code lives in `csg-rs`. | Feature-gating private deps in `nv-rs`: `Cargo.lock` and `cargo deny` would still expose private SSH URLs. |
| 2 | Stream-ordered buffers (`DeviceBuffer::uninitialized_async`) dropped while used on another stream corrupted memory 20/20 on RTX. | Lease cross-stream caller buffers via `nv_cuda_ext::lease::enqueue_leased` (`nv-curand`, `nv-cublas` `Handle`/`LtHandle`, `python/nv-py`); compare contexts/streams by value (`same_context` / `same_stream`), never `Arc::ptr_eq`. | Always context-syncing on drop: destroys async throughput; `Arc::ptr_eq` breaks DLPack imports and `default_stream()`. |
| 3 | Shared wrapper contracts (`DeviceSpan`, scratch workspaces, teardown errors). | Single SSOT in `nv-cuda-ext`: `span::{DeviceSpan, DeviceSpanMut}` (`unsafe trait`, re-exported by `nv-cudnn`/`nv-nccl`/`nv-cufile`), `Scratch`, and bounded `teardown` sink (`Drop` never panics or overwrites `CUDA_ERROR_UNKNOWN`). | Per-crate duplicated traits and silent `let _ =` teardown drops. |
| 4 | `nv-wgpu` Vulkan queue synchronization & `wgpu 30` fatal `DeviceLost` panics. | Record all raw Vulkan work into a `wgpu::CommandEncoder` and submit via `wgpu::Queue::submit` (`submit_vulkan_raw`, zero raw `vkQueueSubmit`); wrap `Device::poll` in `catch_unwind` + `VULKAN_SUBMIT_TIMEOUT`. | Raw `vkQueueSubmit` on `wgpu`'s `VkQueue`: races concurrent `wgpu` submits; unbounded `poll` hangs process exit / aborts `Drop`. |
| 5 | Prebuilt bindings previously hid generator errors; runtime DLL lists drifted (`dlssd` missing). | Single `nv_loader::catalog` + version gates; `nv-bindgen` writes `<lib>_manifest.json` and falls back to prebuilt ONLY on `NV_RS_USE_PREBUILT=1`, absent SDK, or unloadable libclang (never on generator errors; in-tree `Sdk::CrateDir` fixtures bypass `NV_RS_USE_PREBUILT=1`). | Sticky prebuilt fallback and duplicated DLL tables: masked ABI drift and generator bugs. |
| 6 | Cross-platform C enum signedness (`i32` MSVC vs `u32` GCC). | Use bit-preserving `u32::from_ne_bytes(x.to_ne_bytes())` instead of `as u32` casts. | `as u32` with `#[allow(clippy::unnecessary_cast)]`: hides real cast bugs and breaks `-D warnings`. |
| 7 | Python handles lacked deterministic release and IDE typing. | Nine `nv_rs` classes expose idempotent `close()` + `__enter__`/`__exit__`; `cargo xtask py-stubs` generates & verifies 26 PEP 561 `.pyi` files. | Relying solely on Python GC / `__del__`: nondeterministic VRAM/context teardown. |
| 8 | `cudnn64_9.dll` loads split companion DLLs (`cudnn_graph64_9.dll`, `cudnn_ops64_9.dll`, ...) by bare filename on Windows (`LDR:L-31a`). | Keep leaf-first eager `preload_siblings` (`crates/nv-cudnn-sys/src/nv_cudnn_sys.rs`) paired with `loaded_copy` `adopt` hook (PyTorch imported before `nv_rs` shares one cuDNN copy). | `SetDllDirectoryW` / `AddDllDirectory`: mutates process-global DLL resolution unsafely for unrelated host plugins/wheels; lazy per-feature loading fails mid-inference. |
| 9 | Crates.io publication vs Windows MSVC `cuda-bindings 0.5.1` (`positive_enums` omitted in 0.5.1, causing 15 `E0308` errors in `cuda-core 0.5.1` on Windows). | Every publishable crate declares pure crates.io `cuda-core = "0.5"` / `cuda-bindings = "0.5"` (zero git deps in `.crate` tarballs); root `Cargo.toml`, `python/nv-py/Cargo.toml`, and `device/Cargo.toml` carry a documented `[patch.crates-io]` to `NVIDIA/cuda-rust` `main#92b68869` until `0.5.2+` ships. | Keeping `git = "..."` in member crates: blocks `cargo publish` on crates.io because crates.io rejects git dependencies. |
| 10 | Compile-time Lean 4 GPU kernel verification (`cuda-oxide` `oxide-proofs-preview`, `#[verify]`). | Keep Lean-verified kernels in `device/verified-kernels` (`publish = false`) for affine 1D compute kernels (`compute_psf_norm`, `normalize_psf_spectrum`, `freq_mul_psf_plane`, `bright_pass_extract_1d`, `composite_bloom_plane`, `rgba8_to_luma_bt709`, `rgba8_to_nv12_uv_row`: `no_oob_idx` + `disjoint_writes`, `0 sorryAx`, 37 bounds checks elided, `sm_75` PTX + `sm_86` RTX verified). Keep `crates/nv-optix/src/device/pack_instances.cu` and OptiX raygen/hit/miss shaders outside `#[verify]`: `pack_instances.cu` uses double data-dependent gather (`geoms[tlas_geom_indices[slot]].body_id`), raw `u64` pose pointers, and cross-block `atomicMax`, which depend on runtime buffer contents rather than launch-contract affine inequalities. | Putting Lean proofs in `crates/*` build scripts (would require Lean `v4.33.1` for every crates.io user) or forcing data-dependent gather/OptiX shaders into affine `MirFunc` proofs. |

## 4. Measured `criterion` Hot-Path Baselines (`2026-12-12`, release)

Run via `python bootstrap.py bm --quick --compare` (checked against [`benches/baseline.json`](benches/baseline.json)) or `cargo bench -p nv-loader -p nv-cuda-ext -p nv-kit --bench hot_paths`:

| Benchmark | Median Time | Throughput |
| --- | --- | --- |
| `nv_loader/diag_is_enabled_off` | `2.73 ns` | — |
| `nv_loader/glob_match_dll_versioned` | `720 ns` | — |
| `nv_loader/diag_gpu_alloc_free_pair` | `724 ns` | — |
| `nv_cuda_ext/teardown_check_success_fast_path` | `2.63 ns` | — |
| `nv_cuda_ext/media_psnr_u8_1080p` | `2.68 ms` | `737.5 MiB/s` |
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
