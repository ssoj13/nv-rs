# HANDOFF - resume pointer (updated 2026-11-29)

Read [`PLAN.md`](PLAN.md) first (status, open items, ADRs, gate commands). The extracted pure-CSG OptiX 9 renderer and desktop studio now live in the companion repository `cglibs/csg-render-rs` (`ssoj13/csg-render-rs` @ `1c67dc9`, docs `70d9d6a`, synced with `csg-rs` @ `c22c290`, docs `dcc0861`).

## State at handoff

- **`nv-rs` (`main` @ `9b9eb94`)**: 100% open-source with **zero private git dependencies** (`Cargo.toml` removes all 14 `ssoj13/*` deps; `crates/cuda-core-ext/Cargo.toml` uses crates.io `gpu-info-rs.workspace = true`; `deny.toml` enforces `allow-git = ["https://github.com/NVIDIA/cuda-rust.git"]` with zero `LicenseRef-Proprietary` blocks). Verified at `9b9eb94` on RTX 3080 Ti: `cargo deny check` PASS, 0 `ssoj13` deps, `cargo clippy` (`--no-default-features` & `--workspace`) 0 warnings, **`409`** release unit tests passed (`nv-demo`: `49/0`), **`4`** RTX GPU tests passed (incl. live NVRTC `FftBloomPass` compile & non-blowout), and fresh `~/.cargo/bin/nv-demo.exe` installed. Leave untracked foreign WIP files (`device/*`, `.agents/`, `NOTE.md`) untouched.
- **Wave 1 Core/Python Hardening (2026-11-29, gated PASS)**:
  - `HOF:PY-FOLLOW`: `cuda-core-ext` `ManagedBuffer::{as_slice, as_mut_slice}` marked `unsafe`, `ManagedBuffer::zeroed` via `cuMemsetD8_v2` + stream sync, `HostRegistration::unregister(self) -> Result`; `cupti::{Subscriber, ActivityProfiler}::close`; `python/nv-py` Windows NVAPI `ErrorKind::General`.
  - `BK:PY-DTYPE`: `python/nv-py/src/core.rs` reuses `dlpack::find_dtype_entry`.
  - `W7.1`: `optix.rs` / `accel.rs` module docs updated and root/crate/Astro docs synchronized.
  - `DPY:P17`: `cargo xtask py-stubs` emits **26 real PEP 561 `.pyi` stub files** (`__init__.pyi` + 25 submodule stubs; verified by `test_stub_sync.py` `8/8 OK`).
- **Companion `csg-render-rs` (`main` @ `1c67dc9` / docs `70d9d6a`, `csg-rs` @ `c22c290` / docs `dcc0861`)**: extracted headless zero-UI library `csg-render-optix` (`OptixCsgSession` incl. safe `render_into_raw_beauty_f32` & `apply_dynamic_xforms`, dedicated non-blocking OptiX CUDA stream, `ExvLayerMask`/`ExvBeautySource`/`ExvChannelPlan` Media Router, `OverlayKind::Frustum`, hardened 4-tier procedural Ocean & Shoreline Surf with 24-plane 3D `cuFFT` + `shaders/ocean_desc.cuh` + zero-alloc per-frame `update_wakes`, post-DLSS-RR `FftBloomPass::apply_f16`, 7-mode `CompareSource`, GPU Traffic v1 / Crowd v5 / Camera v1 `FramePlan` runner, 11 SDG AOVs, CUDA voxel baker) + `csg-studio` 60 Hz desktop app (`World`/`Render`/`Camera & Stats`/`Flight` tabs, Vulkan layout-safe `RR_HDR_TO_STAGING_WGSL` + UI `rr_bloom_stream`, compact `overlay_toolbar_menu` popover + `Render -> Overlay & Display`, interactive A/B compare across all 4 AI modes, `F1` ambient viewport tips, 4-preset Ocean UI, `APP:F21` `#[serde(remote)]`, `SceneCategory` SSOT). Verified at `1c67dc9`/`78b5c1a`: `csg-render-optix --no-default-features` 0 forbidden deps, `354` unit + `13` RTX GPU tests passing, fresh `~/.cargo/bin/csg-studio.exe`.
- **Slim Open-Source `crates/nv-demo/` (`9b9eb94`)**: self-contained classic RTX showcase (Hero SDF Fractals, scratched metal stage floor, orbiting dielectric glass satellites, emissive neon ring, OMM Halo, SER, OptiX AI Denoiser, NGX DLSS SR/RR, headerless NVRTC `cufft` 2D bloom, `nvrtc` live hot-reload, `nvenc` MP4 / `nvjpeg` / PNG export, `nv-wgpu` zero-copy presentation, built-in `glam` orbit/fly camera, `nvml`/`cupti`/`NVTX3` telemetry).

## Exact resume point

- [x] **Open-Source Split, Core/Python Hardening & Post-Split `/bughunt` Gate (2026-11-29)**: `nv-rs@9b9eb94` gated 100% GREEN (`409` release unit + `4` RTX GPU tests incl. live NVRTC `FftBloomPass`, `cargo deny check` PASS, 0 `ssoj13` deps, fresh `~/.cargo/bin/nv-demo.exe`); companion `csg-render-rs@1c67dc9` (docs `70d9d6a`, `354` unit + `13` GPU tests) & `csg-rs@c22c290` (docs `dcc0861`) synced; `HOF:PY-FOLLOW`, `BK:PY-DTYPE`, `W7.1`, `DPY:P17`, `APP:F21`, `RAIL:ROLL`, and `DENY:LIC` closed.
- [ ] **Remaining `nv-rs` Open Items (`PLAN.md` Section 2)**: `CI:EXEC` (live GitHub Actions execution), `VIS:DEMO` (interactive visual check of slim `nv-demo`), `LNX:ALL` (live Linux NCCL/cuFile runtime), `SYS:NGX-HARNESS`, `PREBUILT:REGEN`, `BK:SANITIZER` (`compute-sanitizer`), `BK:SPAN-TRAIT`, `BK:PROFILE`.

## Operator rules

- **Zero private git dependencies in `nv-rs`**: keep `nv-rs` strictly public crates.io + `NVIDIA/cuda-rust`; all pure-CSG / studio work belongs in `csg-render-rs`.
- Rustdocs everywhere explaining WHY (`//!` + `///`, CUDA block comments).
- Russian chat, English code/docs; no `Co-authored-by`; no `git reset`/`checkout --`/`stash`; never kill `bun`; push to `main` after green gates.
