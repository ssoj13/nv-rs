# HANDOFF - resume pointer (updated 2026-12-12)

Read [`PLAN.md`](PLAN.md) first (status, open items, ADRs, gate commands). The pure-CSG geometry engine, OptiX 9 renderer (`csg-render-optix`), desktop studio (`csg-studio`), and flight bridge (`csg-flight-nav`) are unified in companion repository **`csg-rs`** (`ssoj13/csg-rs`, 32-crate acyclic monorepo).

## State at handoff

- **`nv-rs` (`main` @ `9b9eb94`)**: 100% open-source with **zero private git dependencies** (`Cargo.toml` removes all 14 `ssoj13/*` deps; `crates/cuda-core-ext/Cargo.toml` uses crates.io `gpu-info-rs.workspace = true`; `deny.toml` enforces `allow-git = ["https://github.com/NVIDIA/cuda-rust.git"]` with zero `LicenseRef-Proprietary` blocks). Verified at `9b9eb94` on RTX 3080 Ti: `cargo deny check` PASS, 0 `ssoj13` deps, `cargo clippy` (`--no-default-features` & `--workspace`) 0 warnings, **`409`** release unit tests passed (`nv-demo`: `49/0`), **`4`** RTX GPU tests passed (incl. live NVRTC `FftBloomPass` compile & non-blowout), and fresh `~/.cargo/bin/nv-demo.exe` installed. Leave untracked foreign WIP files (`device/*`, `.agents/`, `NOTE.md`) untouched.
- **Wave 1 Core/Python Hardening (2026-11-29, gated PASS)**:
  - `HOF:PY-FOLLOW`: `cuda-core-ext` `ManagedBuffer::{as_slice, as_mut_slice}` marked `unsafe`, `ManagedBuffer::zeroed` via `cuMemsetD8_v2` + stream sync, `HostRegistration::unregister(self) -> Result`; `cupti::{Subscriber, ActivityProfiler}::close`; `python/nv-py` Windows NVAPI `ErrorKind::General`.
  - `BK:PY-DTYPE`: `python/nv-py/src/core.rs` reuses `dlpack::find_dtype_entry`.
  - `W7.1`: `optix.rs` / `accel.rs` module docs updated and root/crate/Astro docs synchronized.
  - `DPY:P17`: `cargo xtask py-stubs` emits **26 real PEP 561 `.pyi` stub files** (`__init__.pyi` + 25 submodule stubs; verified by `test_stub_sync.py` `8/8 OK`).
- **Companion `csg-rs` (unified 32-crate acyclic monorepo, `2026-11-30`)**: hosts the full analytical pure-CSG geometry/world stack, zero-shear building/water/road pipeline, 5-row CSG Zoo, leaf bridge `csg-flight-nav`, headless zero-UI library `csg-render-optix` (`OptixCsgSession`, 4-tier procedural Ocean & Shoreline Surf, EXV Media Router, 7 post-DLSS overlays, FP16 bloom, 11 SDG AOVs, CUDA voxel baker), and `csg-studio` 60 Hz desktop app.
- **Slim Open-Source `crates/nv-demo/` (`9b9eb94`)**: self-contained classic RTX showcase (Hero SDF Fractals, scratched metal stage floor, orbiting dielectric glass satellites, emissive neon ring, OMM Halo, SER, OptiX AI Denoiser, NGX DLSS SR/RR, headerless NVRTC `cufft` 2D bloom, `nvrtc` live hot-reload, `nvenc` MP4 / `nvjpeg` / PNG export, `nv-wgpu` zero-copy presentation, built-in `glam` orbit/fly camera, `nvml`/`cupti`/`NVTX3` telemetry).

## Exact resume point

- [x] **Open-Source Split, Core/Python Hardening & Post-Split `/bughunt` Gate (2026-11-29..30)**: `nv-rs@9b9eb94` gated 100% GREEN (`409` release unit + `4` RTX GPU tests incl. live NVRTC `FftBloomPass`, `cargo deny check` PASS, 0 `ssoj13` deps, fresh `~/.cargo/bin/nv-demo.exe`); companion `csg-rs` 32-crate unification & docs synced; `HOF:PY-FOLLOW`, `BK:PY-DTYPE`, `W7.1`, `DPY:P17`, `APP:F21`, `RAIL:ROLL`, and `DENY:LIC` closed.
- [x] **CI/CD Remediation & Live GitHub Actions Gate (2026-12-12, `434ca96..6939871`)**: `CI:EXEC` closed — GitHub Actions `CI` 5/5 GREEN + `Deploy Docs to GitHub Pages` GREEN; 6 generated vector/WebP visual assets embedded across `README.md` and Starlight `docs/`.
- [x] **M1..M6 Hardening, Audit & `nv-demo` NURBS Astral Rain OMM Veil (2026-12-12)**: Closed `CUPTI:PANIC-RESET`, `GPU:RERUN` (**169/169** live RTX 3080 Ti GPU tests PASS), `BK:SANITIZER` (`compute-sanitizer` memcheck/synccheck/racecheck 0 errors/hazards), `BK:SPAN-TRAIT` (`cuda_core_ext::span::{DeviceSpan, DeviceSpanMut}` SSOT), `SYS:NGX-HARNESS` (live `ash` Vulkan NGX harness **2/2 PASS**), `BK:PROFILE` (`criterion` release baselines), `REV:W1`/`REV:W2` analytical audits, `LDR:L-31a` (ADR-28), and `nv-demo` parametric NURBS hyperboloid astral rain OMM veil + fresh `~/.cargo/bin/nv-demo.exe`.
- [ ] **Remaining `nv-rs` Open Items (`PLAN.md` Section 2 — 5 external/human-blocked)**: `VIS:DEMO` (interactive visual check of `nv-demo` NURBS astral rain veil), `LNX:ALL` (live Linux NCCL/cuFile runtime), `PREBUILT:REGEN` (newer SDKs), `DEV:FORK` (upstream `NVIDIA/cuda-rust` tracking), `DPY:DLPACK-WAIT` (upstream `cuda-core` private write events).

## Operator rules

- **Zero private git dependencies in `nv-rs`**: keep `nv-rs` strictly public crates.io + `NVIDIA/cuda-rust`; all pure-CSG / studio work belongs in `csg-rs`.
- Rustdocs everywhere explaining WHY (`//!` + `///`, CUDA block comments).
- Russian chat, English code/docs; no `Co-authored-by`; no `git reset`/`checkout --`/`stash`; never kill `bun`; push to `main` after green gates.
