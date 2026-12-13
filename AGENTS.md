# Repository guide

Doc sync 2026-11-30 against `main` (`nv-rs@9b9eb94`: `409` release unit + `4` RTX GPU tests incl. live NVRTC `FftBloomPass`, zero private git deps; `nv-demo` compact `<= 11.0` typography & smooth `glam` orbit/fly navigation; companion pure-CSG geometry, 19-node `csg-studio-nodes` DAG, OptiX 9 renderer & modular `sl-studio`-hosted studio unified in `csg-rs` [33-crate acyclic monorepo with `csg-flight-nav` + `csg-render-optix` + `csg-studio-nodes` + `csg-studio`]; post-split `nv-demo` bughunt remediation closed & consolidated into `PLAN.md`). Status, open items and decisions live in [`PLAN.md`](PLAN.md); resume pointer in [`HANDOFF.md`](HANDOFF.md). See [crate guidance](crates/AGENTS.md), [architecture diagrams](DIAGRAMS.md), and [build instructions](README.md#building--verification).

## Workspace boundaries

The root Cargo workspace contains `crates/*` and `xtask`. `device/` and `python/` are excluded and have separate build requirements. A successful root workspace check does not validate them. Root, `device/`, and `python/` all consume `NVIDIA/cuda-rust` upstream `main` directly (OptiX device requirements landed in `#1871`–`#1874`; callables use `#[device(export)]` / `#[device(export_name = "...")]`).

## Dataflow

```text
SDK headers + LibSpec in each sys build.rs
  -> nv-bindgen::generate (vcv-rs discovery, bindgen, shims, inventory)
  -> OUT_DIR generated types/API/shims
  -> *-sys crate -> Rust wrapper -> application / Python extension
                         |
                         +-> cuda-core contexts, streams, device buffers

runtime DllSpec (nv_loader::catalog) -> nv-loader::candidates -> open_first -> open_library
  -> cached API / cached LoadError -> native entry point / typed failure

wgpu Vulkan or DX12 allocation
  -> exported OS handle -> cuda-core-ext import
  -> nv-wgpu shared resource + timeline semaphore -> CUDA / graphics work
```

## Source owners

| Area | Responsibility |
| --- | --- |
| `crates/nv-bindgen` | Header discovery, generated bindings, return policies, prebuilt bindings (only on explicit request, absent SDK or unloadable libclang), device PTX wrapper generation |
| `crates/nv-loader` | Runtime library search, shared loader macros, diagnostics, `nv_loader::catalog` (the single owner of runtime library specs), and `nv_loader::optix_sdk` (unified `<optix.h>` discovery for runtime and `build.rs`) |
| `crates/nv-kit` | Headless 100% open-source RTX application utility crate (SSOT shared by `nv-demo` and `csg-render-optix`): `mp4_muxer` (zero-dep ISO BMFF H.264/HEVC), `gpu_export` (NVENC recorder, nvJPEG still capture, `write_bytes_atomic`, content-addressed NVRTC PTX disk cache), `fft_bloom` (`FftBloomPass` F32 & F16 HDR), `profiler` (`GpuPassProfiler`, NVML/CUPTI telemetry, optional `ngx` probe), `nvtx` (optional `nvtx_shim.c`), and `optix_sdk` re-export; optional `ngx` and `wgpu` features, zero GUI/private deps |
| `crates/*-sys` | Per-library binding recipe and runtime entry-point adaptation |
| Wrapper crates | Validation, native status conversion, resource ownership (`nvrtc` adds `MathMode::{Fast, StrictF32}` with `--ftz=false`, `--prec-div=true`, `--prec-sqrt=true`, `--fmad=false`; `cupti::{Subscriber,ActivityProfiler}::close`; `cublas` adds FP8/NVFP4 `DataType::{F4E2M1,F8E4M3,F8E5M2,Ue8m0}`, `element_bits()`, `lt::MatrixScaleMode`, and `MatmulDesc` scale mode/pointer setters) |
| `crates/cuda-core-ext` | External memory/semaphores, arrays, textures, sparse, explicit CUDA graphs & CUDA 12.4/12.8 conditional nodes (`graph::{Graph,ConditionalHandle,ConditionalType,CaptureGuard,GraphExec}`), priority-validated green-context streams (`GreenContext::stream_with_priority`), `MappedPinnedBuffer` (`cuMemHostAlloc` cached/WC `DEVICEMAP`), `ManagedBuffer::{as_slice,as_mut_slice}` (`unsafe`), `ManagedBuffer::zeroed`, `HostRegistration::unregister`; shared `span` (`DeviceSpan`/`DeviceSpanMut` SSOT for `cudnn`, `nccl`, `cufile`), `lease`, `identity` (`same_context` / `same_stream`), `teardown` sink and `scratch` modules used by every wrapper |
| `crates/nv-wgpu` | GPU identity matching, external memory and semaphore interop, `DeviceLost` tracking (`set_device_lost_callback`, `is_device_lost`, `device_lost_message`), and panic-free bounded `wait_submission` / `Drop` waits |
| `crates/nv-demo` | Slim, 100% open-source interactive OptiX 9 classic RTX showcase (zero private git dependencies): Hero SDF Fractals (Mandelbulb, Mandelbox, KIFS Octahedron, TRS + spin), scratched metal stage floor (`random_vertex_access: true`), orbiting dielectric glass satellites, emissive neon ring, dual-GAS OMM parametric NURBS hyperboloid astral rain veil in noisy 3D space (32-phase live `Accel::refit_triangles`, analytical C² normals, `Off | OMM | Any-Hit`), SER, OptiX AI Denoiser, NGX DLSS SR/RR, `cufft` 2D diffraction bloom, `nvrtc` live `.cu` hot-reload, `nvenc` MP4 & `nvjpeg`/PNG export, zero-copy `nv-wgpu` CUDA ↔ Vulkan presentation, compact `egui` panel + built-in `glam` orbit/fly camera, and `nvml`/`cupti`/`GpuPassProfiler`/`NVTX3` telemetry. *(The full analytical pure-CSG world renderer `csg-render-optix`, crowd/traffic/ocean sim, Flight Lab/Player, and 16-channel `.exv` studio `csg-studio` live in companion repo `csg-rs`.)* |
| `xtask` | Coverage inventories, prebuilt artifacts, runtime deployment tooling, and PEP 561 Python stub generation/verification (`26` `.pyi` files across `25` submodules) |
| `device/` | Separately compiled CUDA/OptiX device code |
| `python/` | Separate Python extension workspace (`nv_rs`, PEP 561 `.pyi` stubs, `dlpack::find_dtype_entry` SSOT, Windows NVAPI `ErrorKind::General`) |
| `docs/` | Astro/Starlight documentation site |

## Traps and verification

- **Zero private git dependencies (open-source invariant)**: `nv-rs` depends ONLY on crates.io crates and public `https://github.com/NVIDIA/cuda-rust.git`. `deny.toml` enforces `unknown-git = "deny"` with `allow-git = ["https://github.com/NVIDIA/cuda-rust.git"]` and zero `LicenseRef-Proprietary` exceptions. Never re-introduce private `ssoj13/*` dependencies into `nv-rs`; pure-CSG / studio work belongs in `csg-rs`.
- Inspect each crate's Cargo `[lib].path`; entry points commonly use names such as `nv_loader.rs`, not `lib.rs`.
- Configure runtime search directories before the first sys call. The loader macros cache both success and failure in `OnceLock<Result<...>>`; later search-directory additions do not retry a failed initialization.
- Generated output belongs in `OUT_DIR`; change `LibSpec`, generator logic, or loader macros rather than patching generated files.
- NGX uses static linking; prebuilt Rust bindings do not supply its native libraries (`nvngx_dlss.dll` / `nvngx_dlssd.dll`). `crates/nv-demo/build.rs` stages both DLLs alongside the binary when present in `.sdk/ngx/`.
- `nv-demo` `LaunchParams` (`renderer.rs`) and `Params` (`shaders/raytracer.cu`) share a strict compile-time verified C ABI checked by Rust `size_of`/`offset_of` assertions and CUDA `static_assert`; see [`crates/nv-demo/AGENTS.md`](crates/nv-demo/AGENTS.md) for exact layout, target generation handshake, OptiX temporal flow sign (`flow_mul: [-1.0, -1.0]`), bloom copy invariant, and module details.
- `nvrtc::MathMode::{Fast, StrictF32}` (`crates/nvrtc/src/options.rs`): `StrictF32` emits `--ftz=false`, `--prec-div=true`, `--prec-sqrt=true`, `--fmad=false` (never `--use_fast_math`) for deterministic IEEE-754 single-precision kernels.
- `nv-kit` compiles `nvtx_shim.c` (`cfg(has_nvtx3)`) only when `<nvtx3/nvToolsExt.h>` is found under `CUDA_PATH`/`CUDA_HOME`/`CUDA_ROOT`, falling back to inline Rust no-ops otherwise.
- GPU integration tests marked `#[ignore]` need explicit execution on suitable hardware. Compile success alone does not verify driver behavior, stream ordering, callbacks, or interop.
- Check OS-gated branches separately: Windows-only NVAPI and Linux storage/collective paths cannot all execute on one host.
- **Workspace audit traps (`plan2_full.md`, 2026-11-23)**: `cuda-core` frees a dropped buffer without waiting for GPU work and requires raw-pointer users to hold an access lease (`allocation.rs:94-126`). Measured on GPU: a stream-ordered buffer (`DeviceBuffer::uninitialized_async`) dropped while work on a *different* stream still writes it is reused and corrupted 20/20 (`crates/curand/tests/lease.rs`; 10/10 from Python, `python/nv-py/tests/test_lease.py`), while same-stream and synchronous (`zeroed`, `from_host`) buffers were not; `cuda_core_ext::lease::enqueue_leased` is the fix helper. Fixed and gated in Waves 1-2 (kept as regression hints): `cublas::Handle::set_stream` skipped `bind_to_thread` on a stream-cache hit; `cufft::Plan` was auto-`Sync`; `optix::InstanceBuffer` reused one pinned staging buffer without a fence; `nv-wgpu` `InteropSemaphore` destroyed the Vulkan semaphore before its CUDA import dropped. Fixed in Wave 5 (gated): `nv-bindgen` no longer falls back to prebuilt bindings on a generator error or panic (fallback only for `NV_RS_USE_PREBUILT=1`, an absent SDK, or an unloadable libclang; header drift is warned and the fallback is not sticky); the build-time SDK directory hint in `DllSpec` exists only in debug builds; runtime library specs live once in `nv_loader::catalog` (sys crates, `diag::probe_all`, NPP) and loaded libraries are version-gated against the bound major version where a version query exists.
- **Wrapper contracts after `plan2_full.md` Waves 1-2 and 1b (gated on RTX 3080 Ti)**: a workspace/scratch pointer given to a native library is owned by the handle or descriptor that uses it (`cublas::Handle`, `cusparse` SpSV/SpSM/SpGEMM, `cublasLt` `MatmulDesc`); raw attribute setters that can change what a native call reads or writes are `unsafe fn`; every handle binds its CUDA context on each entry and in `Drop`; `cufft::Plan` and `nccl::GroupGuard` are deliberately `!Sync` / `!Send`; contexts are compared by value (`cuda_core_ext::same_context`) and streams by native handle + context (`same_stream`), never by `Arc::ptr_eq` (`default_stream()` returns a fresh `Arc`, and two `Context::new(0)` handles are one primary context); teardown failures go to the typed, bounded sink `cuda_core_ext::teardown` (library, operation, real native code; drain with `teardown::take`), never into `CUDA_ERROR_UNKNOWN` of the next call; scratch memory is one implementation, `cuda_core_ext::scratch::Scratch` (`cublas`, `cudnn`, `cusolver`, `cusparse`, `nvcomp`; `cufft` wraps it; `optix::Scratch` is separate); caller buffers that may be stream-ordered and cross streams go through `cuda_core_ext::lease::enqueue_leased` (today: `curand`, and every `python/nv-py` binding via `buf_util::enqueue_leased`); `nv-wgpu` records all raw Vulkan work into a wgpu encoder and submits through `wgpu::Queue::submit` (no private queue, no raw `vkQueueSubmit`) and uses panic-free `wait_submission` / `DeviceLost` tracking; `optix` instance structures require children built on the IAS build stream; NGX calls are serialised by one process-wide mutex; a test that asserts a hazard must be backed by a hardware reproduction (three such tests were removed or inverted after the hardware disagreed).
- cuDNN next to another cuDNN 9 in the same process (e.g. PyTorch's, Windows): `cudnn-sys` adopts the already-loaded copy (its directory, version-gated, loader diag `cudnn`/`adopt`) and rejects a different copy; a second build cannot share a Windows process. The reverse order cannot be prevented from Rust: if nv-rs loads cuDNN first, a later `import torch` can fail with `WinError 127`, so import torch first (`python/nv-py/tests/conftest.py` does).
- Preserve CUDA context ownership and stream ordering when changing wrappers. Keep parent objects alive until dependent native objects and queued operations are finished.

Run `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` for host changes. Inspect full diagnostics before suppressing warnings. Scope extra checks to the affected excluded workspace when relevant.
