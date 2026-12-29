# Architecture and runtime flows

Doc sync 2026-12-28 (unified `nv-*` crates, zero-private-dep open-source `nv-rs`; full pure-CSG renderer & studio diagrams live in `csg-rs/DIAGRAMS.md`). See [repository guidance](AGENTS.md), [crate codepaths](crates/AGENTS.md), and the [single plan](PLAN.md) (status, open items, decisions).

## Build architecture

```mermaid
flowchart TD
  Spec["*-sys/build.rs: LibSpec"] --> Generate["nv-bindgen::generate"]
  SDK["vcv-rs SDK discovery"] --> Generate
  Headers["Installed SDK headers"] --> Bindgen["bindings / shims / inventory"]
  Generate --> Bindgen
  Prebuilt["Target-specific prebuilt artifacts"] --> Generate
  Bindgen --> Out["OUT_DIR generated Rust + inventory JSON"]
  Generate --> Out
  Out --> Sys["*-sys crate"]
  Sys --> Wrapper["Rust wrapper"]
  Cuda["cuda-core / cuda-bindings"] --> Wrapper
  Wrapper --> App["nv-demo / applications"]
  Wrapper --> Py["Separate python workspace"]
  Device["Separate device workspace"] --> PTX["PTX / device code"]
  PTX --> App
```

Prebuilt bindings replace generation only when requested (`NV_RS_USE_PREBUILT=1`), the SDK is absent, or libclang cannot be loaded; any other generator failure is a build error. Static-link shapes still require native link inputs; normal export shapes load libraries at runtime.

## First call and cached failures

```mermaid
sequenceDiagram
  participant Caller
  participant Shim as Generated shim
  participant Cache as Sys OnceLock
  participant Loader as nv-loader
  participant Native as Native library
  Caller->>Shim: Call entry point
  Shim->>Cache: Get API result
  alt First call
    Cache->>Loader: open_first(DllSpec)
    Loader->>Loader: Enumerate candidates and attempt load
    Loader-->>Cache: Loaded API or LoadError
  end
  Cache-->>Shim: Cached result
  alt API and symbol available
    Shim->>Native: Native call
    Native-->>Caller: Native result
  else Library or symbol unavailable
    Shim-->>Caller: Configured return policy / checked failure
  end
```

The shared macros retain a failed initialization for the process lifetime. Configure search paths before the first call.

## Graphics and CUDA interop

```mermaid
flowchart LR
  Adapter["wgpu adapter/device"] --> Verify["Backend support + UUID/LUID match"]
  CUDA["CUDA Context"] --> Verify
  Verify --> Context["InteropContext"]
  Context --> Shared["SharedBuffer / SharedTexture"]
  Shared --> Export["Export Vulkan or DX12 handle"]
  Export --> Import["nv-cuda-ext import"]
  Import --> Work["CUDA device access"]
  Context --> Semaphore["InteropSemaphore"]
  Semaphore --> Work
  Semaphore --> Graphics["Graphics queue access"]
  Shared --> Graphics
```

External memory shares storage. Timeline synchronization controls when either API may access it; sharing alone does not order work.

## `nv-wgpu::SharedFrameRing` CUDA ↔ `wgpu` timeline presentation

```mermaid
sequenceDiagram
  participant CUDA as CUDA / OptiX Stream
  participant Ring as SharedFrameRing (2..8 SharedBuffer slots)
  participant Sem as InteropSemaphore (monotonic timeline)
  participant WGPU as wgpu::Queue (display / copy)
  CUDA->>Ring: acquire_for_cuda(stream)
  Ring->>Sem: wait_in_cuda(stream, slot.wgpu_done)
  CUDA->>Ring: write frame into slot.cu_deviceptr()
  CUDA->>Ring: CudaWriteSlot::submit(stream)
  Ring->>Sem: signal_from_cuda(stream, cuda_done)
  Ring-->>WGPU: FrameTicket { slot, gen, cuda_done }
  WGPU->>Ring: copy_to_texture(ctx, ticket, dst)
  Ring->>Sem: stage_wait_in_wgpu(cuda_done) + stage_signal_in_wgpu(wgpu_done)
  Ring->>WGPU: queue.submit(copy_buffer_to_texture)
  Note over Ring,Sem: On resize: validate -> bounded drain -> clear slots -> bump gen -> realloc
```

See [`plan5.md`](plan5.md) (`BH5-01`, `BH5-07`, `BH5-08`) for active `SharedFrameRing` drop-drain, failed-signal timeline reservation, and ticket/wraparound hardening items.

## `nv-demo` classic RTX showcase pipeline (zero private git dependencies)

```mermaid
flowchart TD
  UI["winit + egui UI + built-in glam orbit/fly camera"] --> IAS["Classic Stage IAS (Hero SDF Fractal + Glass Satellites + Floor + Neon Ring + NURBS Astral Rain OMM Veil)"]
  IAS --> RT["OptiX 9 RT Cores (SER optixTraverse/optixReorder/optixInvoke, OMM Veil, NVRTC hot-reload)"]
  RT --> Tensor["Tensor Cores (OptiX AI Denoiser or NGX DLSS SR/RR)"]
  Tensor --> Post["CUDA Compute (cuFFT 2D Diffraction Bloom w/ Lean-verified PTX spectrum -> ACES Tonemap)"]
  Post --> Fence["Single End-of-Frame stream.synchronize() + 3-slot cuEventQuery GpuPassProfiler"]
  Fence --> Present["Zero-Copy nv-wgpu SharedBuffer -> wgpu Display / NVENC MP4 / nvJPEG & PNG"]
```

The slim `nv-demo` showcase exercises the `nv-rs` wrapper stack (`nv-optix`, `nv-kit`, `nv-loader`, `nv-wgpu`, `nv-rtc`, `nv-ml`, `nv-ngx`, `nv-cuda-ext`) using only public crates.io dependencies plus public `NVIDIA/cuda-rust`. For the analytical pure-CSG world renderer, GPU `FramePlan` pipelines, and `csg-studio` architecture, see `csg-rs/DIAGRAMS.md`.

## Shared headless RTX utility layer (`nv-kit` + `nv-loader::optix_sdk` SSOT)

```mermaid
flowchart TD
  OptixSdk["nv-loader::optix_sdk::include_dir()"] --> Kit["crates/nv-kit (default = [], optional ngx & wgpu)"]
  OptixSdk --> DemoBuild["nv-demo/build.rs (nvcc PTX)"]
  OptixSdk --> CsgBuild["csg-render-optix/build.rs (nvcc PTX)"]
  Wrappers["nv-cufft / nv-enc / nv-jpeg / nv-rtc / nv-ml / nv-cupti / opt. nv-ngx"] --> Kit
  Verified["device/verified-kernels (Lean 4 sm_75 PTX)"] --> Kit
  Kit --> KitMods["mp4_muxer | gpu_export | fft_bloom | verified_ptx | profiler | nvtx (+ nvtx_shim.c) | optix_sdk"]
  KitMods --> NvDemo["nv-rs/crates/nv-demo (wgpu + opt. ngx)"]
  KitMods --> CsgOptix["csg-rs/crates/csg-render-optix (headless default, opt. wgpu)"]
```

`nv-kit` eliminates ~5,500 LOC of duplicated utilities between `nv-demo` and `csg-render-optix` while preserving strict `--no-default-features` `wgpu`-free headless isolation in `csg-render-optix` and zero private git dependencies in `nv-rs`. See [`CHANGELOG.md`](CHANGELOG.md) (`10dd143`) for the closed 2026-12-09 `/bughunt` audit of this layer.

## Systemic defects found by the workspace audit (closed, 2026-11-23..2026-12-28)

Status: all three flows below are closed and gated in CI and on RTX 3080 Ti (see `PLAN.md` for latest verification counts and remaining Linux/hardware items).

Async work outlives a stream-ordered buffer used on another stream (audit-time hazard; real only for `DeviceBuffer::uninitialized_async` used across streams, measured 20/20 in Rust and 10/10 from Python):

```mermaid
sequenceDiagram
    participant App as Caller (Rust / Python)
    participant W as Safe wrapper (nv-cublas, nv-curand, nv-cufft, nv-cusparse, ...)
    participant S1 as Stream A (work)
    participant S2 as Stream B (allocation)
    App->>W: op(&buf, stream A)
    W->>S1: enqueue kernel on buf.cu_deviceptr()
    W-->>App: Ok(()) (no lease taken)
    App->>S2: drop(buf) -> cuMemFreeAsync on stream B
    Note over S1,S2: no ordering between A and B
    S1--xS1: kernel reads/writes freed device memory
```

Fixed in `nv-curand`, `nv-cublas` (`Handle` & `LtHandle`, `BLAS:LEASE`), and every `python/nv-py` binding via `nv_cuda_ext::lease::enqueue_leased`; remaining 6 async Rust wrappers (`nv-cufft`, `nv-cusolver`, `nv-cudnn`, `nv-npp`, `nv-comp`, `nv-nccl`) plus `nv_cuda_ext::lease` unwind retention are tracked in [`plan5.md`](plan5.md) (`BH5-02`, `BH5-11`). Wrapper-internal scratch stays on one checked stream; `nv-cusparse` SpSV/SpSM/SpGEMM own their buffers.

Binding generation (`nv-bindgen::generate`), current flow. Before the repair any generator failure silently used prebuilt output and the fallback was sticky:

```mermaid
flowchart TD
    A[sys build.rs: nv_bindgen::generate] --> R{NV_RS_USE_PREBUILT=1?}
    R -- yes --> P[prebuilt/ bindings, named in a cargo warning]
    R -- no --> B{SDK headers found?}
    B -- no --> P
    B -- yes --> L{libclang loads?}
    L -- no --> P
    L -- yes --> C[bindgen + shims]
    C -- ok --> O[OUT_DIR output + rerun triggers: SDK roots, libclang vars, found headers]
    C -- bindgen error / missing header / panic --> E[build error with its own cause]
    P --> H[prebuilt header sha256 compared with the installed SDK; differences warned]
    P --> Z[SDK installed later or libclang fixed: rerun triggers refresh the build, fallback is not sticky]
```

Static-link specs (NGX) never fall back to prebuilt when the SDK is absent.

`nv-demo` render-worker failure path, current flow. Before the repair the worker panicked on `expect` / `assert` and the UI froze:

```mermaid
flowchart LR
    R[renderer.rs worker: driver error] --> F[RenderEvent::Fatal]
    F --> U[UI status line, no further render work is sent]
    R -. panic without Fatal .-> J[UI polls JoinHandle::is_finished and reports the panic payload]
```
