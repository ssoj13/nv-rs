# `plan4.md` — Crates.io Readiness (`nv-*` Namespace & Metadata), Host Hardening, and `cuda-oxide` Lean 4 `#[verify]` Pilot

> **Date**: `2026-12-27`
> **Baseline**: `nv-rs@b65456b` (`main`, 16 commits ahead of `008783a`, `+20,008 / -353` LOC)
> **Status**: **COMPLETED (`2026-12-28`)** — all P1/P2/P3/P4 milestones verified on RTX 3080 Ti (`sm_86`, CUDA 13.3, Lean `v4.33.1`). `P5` (downstream consumer repo updates) and actual `cargo publish` remain gated on explicit human approval.
> **Related**: [`PLAN.md`](PLAN.md), [`AGENTS.md`](AGENTS.md), [`CHANGELOG.md`](CHANGELOG.md)

---

## 1. Context & Baseline Delta (`008783a..b65456b`)

### 1.1 Recent `nv-rs` Additions to Preserve & Document
1. **`optix::batched`** (`crates/optix/src/batched.rs`, `device/optix_programs.{cu,ptx}`, `device/pack_instances.{cu,ptx}`, `crates/optix/src/accel.rs`):
   - Safe batched multi-environment RL / sensor ray-tracing subsystem (`PackedGeomTable`, `BatchedPoseInput`, `InstancePackKernel`, `IasArena`, `BatchedSensorPipeline` — RGB-D, normals, flow, GGX PBR + SER, 3D LiDAR) designed so downstream consumers (`tars-render-cuda`, `fovea-rs`) stay under `#![forbid(unsafe_code)]`.
   - Single-TLAS 3D spatial grid + analytical planes + up to 8 envs/IAS via `visibilityMask` + disjoint 3D cells above the mask limit (`+13.6%` at 16k envs).
   - Shared child GAS snapshots across pose-only refits, bounded growth spare capacity, `Accel::instance_sizes`, and DMA buffer retention on failed wait/teardown.
2. **`cuda-core-ext`** (`transfer.rs`, `transfer/render.rs`, `graph.rs`, `driver.rs`, `device/graph_cond.{cu,ptx}`):
   - Stream-ordered `TransferPool`, `UploadSlot`, and checked `readback` planes.
   - Safe CUDA 12.4/12.8 conditional graph slot predicates (`graph_cond.ptx`) and capture teardown on sticky context errors.
   - Direct `cuMemGetInfo_v2` and driver version queries (`driver.rs`, zero `cudarc` dependency).
3. **`cublas` / `cublas-sys` / `nv-loader` / `nv-bindgen`**:
   - `SgemmArena` packed column-major `sgemm_nn` with operand leases and overlap/range checks, `Handle::close`, Linux `libcublas.so.12`/`.11` probing with required symbol checks, and in-process `nv-bindgen` formatting independent of external `rustfmt`.
   - Two new open items recorded in `PLAN.md`: **`BLAS:LEASE`** and **`LDR:CUBLASLT`**.
4. **Ecosystem & Registry Inflection Points**:
   - **`cuda-core 0.5.1`, `cuda-bindings 0.5.1`, and `cuda-core-derive 0.5.1` are now published on `crates.io`** (`yanked = false`). The #1 publication blocker (git dependency on `NVIDIA/cuda-rust` for 37 host crates) is gone.
   - **Active downstream consumers**: `tars-rs@81ea2cc` and `fovea-rs@e8269be` synced onto `nv-rs@b65456b` on `2026-12-27`, alongside active work in `csg-rs`, `usd-rs`, `robot-rs`, and `render-rs`. Downstream lockfiles (`--locked`) won't break immediately on a `nv-*` rename, but `cargo update` across ~12 consumer repos will require coordinated migration (`P5`).

---

## 2. `cuda-oxide` Lean 4 `#[verify]` Analysis & Integration Strategy

Reference articles studied (`2026-12-27`):
- Part 1: *Provably Safe and Fast GPU Kernels in Rust* (`https://nihalpasham.github.io/posts/provably-safe-gpu-kernels/`)
- Part 2: *Inside a Provably Safe GPU Kernel: From Spec to Proof* (`https://nihalpasham.github.io/posts/inside-a-provably-safe-gpu-kernel/`)

### 2.1 How It Works (`NVIDIA/cuda-rust` `cuda-oxide/oxide-proofs-preview`)
- **Declarative contracts on 100% Safe Rust `#[kernel]`**:
  - `#[launch_contract(domain = ..., block = (...), requires = (...))]` — checked once on CPU prior to launch.
  - `#[verify(no_oob_idx(...), disjoint_writes(...), writes_all_elems(...), no_data_race(...), uniform_barriers, tmem_lifecycle)]` — unlocks `&mut [T]`, `SharedArray`, barriers, 2-CTA multicast TMA, and Blackwell `tcgen05` TMEM without `unsafe`.
- **Compile-time proof detour**:
  1. Pauses `cargo oxide` at PostMem2Reg SSA MIR (Pliron SSA, before loop unrolling) while every `mir.assert` bounds check is still explicit.
  2. Transcribes MIR 1-to-1 into Lean 4 `MirFunc` (floating-point math becomes `.opaqueVal`; integer indices, lengths, and barrier phases remain exact `Nat`/`Bool` over `∀ env : InputEnv`).
  3. Splits **Finding** (`mir_def_sym_table` runs compiled native search in ~1 ms, widens loop variables to `.unk`, and fails closed via `Option::none` on statically untrackable/indirect indices) from **Checking** (single-pass trusted Lean kernel `rfl` verification via `mirFunc_valid`, `mirAllEvents_eq`, and 6-line library bridge `vcNoOobGlobal_of_table` + `omega`, `0 sorryAx`).
  4. On QED, deletes proven `mir.assert` instructions in memory before LLVM/PTX lowering → **zero runtime bounds-check overhead** (measured `2.118 PFLOP/s` = `100.01%` of `--unchecked-indexing` on B200).
- **TCB & current limits**:
  - Early preview (`cuda-oxide/oxide-proofs-preview/` on `NVIDIA/cuda-rust` `main` @ `92b68869`).
  - Requires `elan`/Lean 4 + `lake` and an updated `cargo-oxide` (host currently has `cargo-oxide 0.5.0`, no `lean`/`lake`).
  - Fail-closed MIR subset: dynamic indirect indexing (`c[table[tid]]`) produces `indexOpt = none` and fails proof; unmodeled intrinsics fail closed.
  - Covers CUDA SIMT `#[kernel]` launches only — does **not** model OptiX raygen/hit/miss traversal (`optixTrace`, SBT, SER, OMM).

### 2.2 Concrete Applicability Map in `nv-rs`

| Target in `nv-rs` | Fit | Engineering Rationale |
| --- | --- | --- |
| **`nv-kit` `fft_bloom.rs` (`FFT_BLOOM_CU`)** — `pad_extract`, `mul_psf`, `composite_bloom_f32`, `composite_bloom_f16` | **100% Exact Fit (Pilot #1)** | Contiguous 1D/2D grid-stride pixel/FFT elementwise kernels over slices (`&[f32]`, `&mut [f32]`). Replaces raw NVRTC `.cu` strings and `pub unsafe fn` `u64` pointer APIs with Lean-proved `no_oob_idx` + `disjoint_writes` and CPU-enforced `#[launch_contract]`. |
| **`nv-kit` `gpu_export.rs` color converters** (`rgba8/bgra8/f16/f32 → NV12/P010`) & **`nv-demo/shaders/tonemap.cu`** | **100% Exact Fit (Pilot #2)** | Regular pitched 2D pixel loops (`x < width && y < height`, chroma subsampling `(w/2, h/2)`). Ideal for `no_oob_idx` + `disjoint_writes` + `requires = (src.len() >= ..., dst.len() >= ...)`. |
| **`optix` `device/pack_instances.cu`** (`pack_optix_instances`, `accum_env_cell_bounds`) | **Partial / High Value (Pilot #3)** | Currently hand-audited C++ PTX trusted to uphold `#![forbid(unsafe_code)]` in `tars-render-cuda`. Output `out_instances[env * n_geoms + g]` (`disjoint_writes`), `geom_static[g]` reads, and shared-memory block reduction (`no_data_race`, `uniform_barriers`) fit well. Caveats: indirect `body_id = geom_static[g].body_id` lookup needs explicit runtime bounds guard (`if body_id < n_bodies`) rather than static elimination, and `atomicMax` support in `MirFunc` preview must be checked. |
| **`cuda-core-ext` `device/graph_cond.cu`** | **Out of scope** | Tiny 1-thread kernels calling `cudaGraphSetConditional` + `volatile` — outside `MirFunc`. |
| **`optix` `device/optix_programs.cu` & `nv-demo/shaders/raytracer.cu`** | **Out of scope** | OptiX ray-tracing shaders (`optixTrace`, SBT, OMM, SER) are not SIMT `#[kernel]` launches; Rust-on-OptiX remains in `device/optix-device`. |

### 2.3 Key Packaging Principle: Zero Lean Dependency for `crates.io` Users
- Keep all verified kernel sources in the excluded `device/` workspace (`device/verified-kernels/`, `publish = false`).
- Build and prove them via `cargo oxide build` + `cargo oxide lean-export` (local dev + dedicated CI job).
- Check in / ship the resulting **Lean-verified `.ptx`** inside `nv-kit` (and optionally `nv-optix`), matching the existing embedded-PTX pattern (`pack_instances.ptx`, `graph_cond.ptx`), with a reproducible header comment recording the exact `cargo-oxide` commit and `0 sorryAx` proof receipt.

---

## 3. Target `nv-*` Crate Naming Map (Verified 100% Free on `crates.io`)

Checked against `index.crates.io` (`2026-12-13`): bare names (`optix`, `cublas`, `cudnn`, `nvapi`, `nvapi-sys`, `nvenc`, `nvjpeg-sys`, `nvml`, `nvml-sys`, `nvrtc`) are taken; every target `nv-*` name below returned `404` (free).

| Current Crate | Target `crates.io` Name | `publish` | Notes |
| --- | --- | --- | --- |
| `nv-loader` | `nv-loader` | `true` | unchanged |
| `nv-bindgen` | `nv-bindgen` | `true` | unchanged |
| `nv-kit` | `nv-kit` | `true` | unchanged |
| `nv-wgpu` | `nv-wgpu` | `true` | unchanged |
| `nv-demo` | `nv-demo` | `true` | operator confirmed `publish = true` |
| `cuda-core-ext` | `nv-cuda-ext` | `true` | operator confirmed `nv-cuda-ext` |
| `cublas` / `cublas-sys` / `cublaslt-sys` | `nv-cublas` / `nv-cublas-sys` / `nv-cublaslt-sys` | `true` | |
| `cudnn` / `cudnn-sys` | `nv-cudnn` / `nv-cudnn-sys` | `true` | add missing `description` |
| `cufft` / `cufft-sys` | `nv-cufft` / `nv-cufft-sys` | `true` | |
| `cufile` / `cufile-sys` | `nv-cufile` / `nv-cufile-sys` | `true` | add missing `description` |
| `cupti` / `cupti-sys` | `nv-cupti` / `nv-cupti-sys` | `true` | |
| `curand` | `nv-curand` | `true` | |
| `cusolver` / `cusolver-sys` / `cusolvermg-sys` | `nv-cusolver` / `nv-cusolver-sys` / `nv-cusolvermg-sys` | `true` | |
| `cusparse` / `cusparse-sys` | `nv-cusparse` / `nv-cusparse-sys` | `true` | |
| `nccl` / `nccl-sys` | `nv-nccl` / `nv-nccl-sys` | `true` | add missing `description` |
| `ngx` / `ngx-sys` | `nv-ngx` / `nv-ngx-sys` | `true` | |
| `npp` / `npp-sys` | `nv-npp` / `nv-npp-sys` | `true` | check `< 10 MiB` `.crate` limit on `prebuilt/` (`18.7 MiB` raw) |
| `nvapi` / `nvapi-sys` | `nv-api` / `nv-api-sys` | `true` | avoids `nv-nv*` stutter |
| `nvcomp` / `nvcomp-sys` | `nv-comp` / `nv-comp-sys` | `true` | add missing `description` |
| `nvcuvid-sys` | `nv-cuvid-sys` | `true` | |
| `nvdec` | `nv-dec` | `true` | |
| `nvenc` / `nvenc-sys` | `nv-enc` / `nv-enc-sys` | `true` | |
| `nvjpeg` / `nvjpeg-sys` | `nv-jpeg` / `nv-jpeg-sys` | `true` | |
| `nvml` / `nvml-sys` | `nv-ml` / `nv-ml-sys` | `true` | |
| `nvofa` / `nvofa-sys` | `nv-ofa` / `nv-ofa-sys` | `true` | |
| `nvrtc` / `nvrtc-sys` | `nv-rtc` / `nv-rtc-sys` | `true` | |
| `optix` / `optix-sys` | `nv-optix` / `nv-optix-sys` | `true` | |
| `nv-bindgen-fixture` | `nv-bindgen-fixture` | `false` | test fixture only |
| `xtask` | `xtask` | `false` | workspace automation only |
| `device/*`, `python/*` | unchanged | `false` | excluded workspaces (consume `nv-*` via path) |

---

## 4. Phased Execution Plan (`P1..P5`)

### Phase P1 — Crates.io `cuda-core 0.5.1` Switch & Open Safety Items
- [ ] **P1.1**: Switch root `Cargo.toml` `[workspace.dependencies]` for `cuda-core` and `cuda-bindings` from git `NVIDIA/cuda-rust` to crates.io **`0.5.1`**; verify API parity (including `cuda_core::completion::retain_until_complete`, `AllocationLease`, `launch_kernel_on_stream`, and `deny.toml` clean with zero git deps needed in root `Cargo.lock`). | verify: `cargo clippy --workspace --all-targets -- -D warnings && cargo deny check`
- [ ] **P1.2 (`BLAS:LEASE`)**: Extend operand lease coverage beyond `SgemmArena` to ordinary `cublas::Handle` GEMM / strided-batched GEMM entry points using `cuda_core_ext::lease::enqueue_leased`, and add a cross-stream conflicting-access GPU regression test. | verify: `cargo test -p cublas -- --ignored --test-threads=1`
- [ ] **P1.3 (`LDR:CUBLASLT`)**: Add runtime ABI major-version validation in `cublaslt-sys` (`cublasLtGetProperty` / `cublasLtGetVersion` against bound header major) and aligned Linux soname candidates, matching `cublas-sys`. | verify: `cargo test -p cublaslt-sys -p cublas --quiet`
- [ ] **P1.4**: Sync `PLAN.md`, `AGENTS.md`, `crates/AGENTS.md`, and `crates/optix/AGENTS.md` with `optix::batched`, `cuda-core-ext::{transfer,driver,graph_cond}`, and `cublas::SgemmArena`. | verify: doc links & `docs/` `bun run build`

### Phase P2 — Unified `nv-*` Rename & Complete `crates.io` Metadata
- [ ] **P2.1**: Rename directories (`crates/nv-*`), `[package].name`, `[lib].path`, internal `[dependencies]` (adding explicit `version = "0.1.0"` alongside every `path = "../..."`), Rust imports (`use nv_*`), tests, benches, `xtask`, `python/`, `device/`, `.github/workflows/`, `README.md`, and `docs/`. | verify: zero stale bare-crate names in `Cargo.toml` and `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] **P2.2**: Populate systemic `crates.io` metadata across root `[workspace.package]` and all 46 publishable crates:
  - `version`, `edition`, `rust-version`, `authors`, `license = "Apache-2.0"`, `repository`, `homepage`, `documentation` (`https://docs.rs/<crate>`), `readme`.
  - Concise per-crate `description` (closing empty descriptions on `nv-cudnn`, `nv-cufile`, `nv-nccl`, `nv-comp`).
  - Valid `keywords` (≤ 5 per crate) and `categories` (e.g., `api-bindings`, `hardware-support`, `graphics`, `multimedia`, `science`).
  - `[package.metadata.docs.rs]` with `env = { NV_RS_USE_PREBUILT = "1" }` (or cfg/build support) so `docs.rs` builds offline without NVIDIA SDKs.
  - `exclude = ["AGENTS.md", ".omh/", "tests/fixtures/"]` where appropriate; explicit `publish = true` on publishable crates and `publish = false` on `nv-bindgen-fixture` and `xtask`. | verify: Python/PowerShell manifest audit script checks every `Cargo.toml`
- [ ] **P2.3 (`nv-npp-sys` size & packaging)**: Run `cargo package --allow-dirty --no-verify` across all publishable crates; verify compressed `.crate` sizes are `< 10 MiB` (especially `nv-npp-sys` with `18.7 MiB` uncompressed `prebuilt/` — if compressed `.crate` exceeds `10 MiB`, trim duplicate target prebuilts or split/compress prebuilt modules), and verify `NV_RS_USE_PREBUILT=1 RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`. | verify: all `.crate` files `< 10 MiB` and 0 rustdoc warnings

### Phase P3 — `cuda-oxide` Lean 4 `#[verify]` Pilot (`device/verified-kernels/`)
- [ ] **P3.1**: Update `device/` workspace `NVIDIA/cuda-rust` lock to `main` (`oxide-proofs-preview`), install/verify `elan` + Lean 4 + matching `cargo-oxide` binary, and confirm `cargo oxide lean-export` works on a minimal `vecadd` smoke test (`0 sorryAx`). | verify: `cargo oxide build` + `lean-export` QED (`0 sorryAx`)
- [ ] **P3.2**: Port `nv-kit` `fft_bloom` kernels (`pad_extract`, `mul_psf`, `composite_bloom_f32`, `composite_bloom_f16`) and `gpu_export` color-conversion kernels (`rgba8/bgra8/f16/f32 → NV12/P010`) into `device/verified-kernels/` with `#[launch_contract]` + `#[verify(no_oob_idx, disjoint_writes)]`. Emit and embed verified `.ptx` in `nv-kit`, adding a host-side bit-exact GPU regression test comparing verified PTX output against the reference implementation. | verify: `0 sorryAx` + bit-exact GPU test PASS + zero runtime bounds checks in emitted PTX (`trap` count == 0)
- [ ] **P3.3**: Evaluate `pack_instances.cu` (`pack_optix_instances` + `accum_env_cell_bounds`) under `#[verify]` (`disjoint_writes`, `no_data_race`, `uniform_barriers`), documenting any `MirFunc` preview limitations (e.g., indirect `body_id` indexing or `atomicMax`) and porting the verifiable parts if clean. | verify: proof receipt or documented ADR in `PLAN.md`

### Phase P4 — Full Workspace Gates & Commit/Push
- [ ] **P4.1**: Run full verification ladder:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets --message-format=short -- -D warnings`
  - `cargo test --workspace --quiet`
  - `cargo deny check`
  - Live RTX GPU tests on touched crates (`nv-cublas`, `nv-cuda-ext`, `nv-optix`, `nv-kit`, `nv-demo`)
  - `docs/` `bun run build`, `python/` check, `device/` check
- [ ] **P4.2**: Commit cleanly per phase (zero `Co-authored-by`, leaving untracked `.agents/` and `NOTE.md` untouched) and push to `origin/main` (SSH). Verify GitHub Actions CI is 5/5 GREEN.

### Phase P5 — Downstream Consumer Sync (On Operator Signal)
- [ ] **P5.1**: Update `Cargo.toml` / imports in downstream repos (`tars-rs`, `fovea-rs`, `csg-rs`, `usd-rs`, `robot-rs`, `render-rs`, `ffmpeg-rs`, `gracefold-rs`, `gracefold-show-rs`, `vfx-view`, `warpbro-rs`, `tars-fleet-integration`, `tars-io-check`, `tars-render-rs`) from old crate names to `nv-*`.

---

## 5. Out of Scope
- Executing actual `cargo publish` uploads to `crates.io` (performed only on explicit human approval after `P4` dry-run packaging passes).
- Porting OptiX raygen/hit/miss shaders (`crates/optix/src/device/optix_programs.cu`, `crates/nv-demo/shaders/raytracer.cu`) or 1-thread conditional graph intrinsics (`crates/cuda-core-ext/src/device/graph_cond.cu`) to Lean 4 `#[verify]`.
- Live Linux GPU runtime verification (`LNX:ALL`: multi-GPU NCCL, GDS cuFile) and newer-SDK prebuilt regeneration (`PREBUILT:REGEN`).
- Modifying downstream repositories before explicit operator approval (`P5`).
