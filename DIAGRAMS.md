# Architecture and runtime flows

Doc sync 2026-11-29 (post-split zero-private-dep open-source `nv-rs`; full pure-CSG renderer & studio diagrams moved to `csg-render-rs/DIAGRAMS.md`). See [repository guidance](AGENTS.md), [crate codepaths](crates/AGENTS.md), the [single plan](PLAN.md) (status, open items, decisions), the closed [`nv-demo` acceleration plan](audit/2026-11-23/plan1_nvdemo.md) and the archived [workspace remediation plan](audit/2026-11-23/plan2_full.md).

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
  Export --> Import["cuda-core-ext import"]
  Import --> Work["CUDA device access"]
  Context --> Semaphore["InteropSemaphore"]
  Semaphore --> Work
  Semaphore --> Graphics["Graphics queue access"]
  Shared --> Graphics
```

External memory shares storage. Timeline synchronization controls when either API may access it; sharing alone does not order work.

## `nv-demo` classic RTX showcase pipeline (zero private git dependencies)

```mermaid
flowchart TD
  UI["winit + egui UI + built-in glam orbit/fly camera"] --> IAS["Classic Stage IAS (Hero SDF Fractal + Glass Satellites + Floor + Neon Ring + OMM Halo)"]
  IAS --> RT["OptiX 9 RT Cores (SER optixTraverse/optixReorder/optixInvoke, OMM Halo, NVRTC hot-reload)"]
  RT --> Tensor["Tensor Cores (OptiX AI Denoiser or NGX DLSS SR/RR)"]
  Tensor --> Post["CUDA Compute (cuFFT 2D Diffraction Bloom -> ACES Tonemap)"]
  Post --> Fence["Single End-of-Frame stream.synchronize() + 3-slot cuEventQuery GpuPassProfiler"]
  Fence --> Present["Zero-Copy nv-wgpu SharedBuffer -> wgpu Display / NVENC MP4 / nvJPEG & PNG"]
```

The slim `nv-demo` showcase exercises the `nv-rs` wrapper stack (`optix`, `nvrtc`, `cufft`, `nvenc`, `nvjpeg`, `nvml`, `cupti`, `ngx`, `nv-wgpu`, `cuda-core-ext`) using only public crates.io dependencies plus public `NVIDIA/cuda-rust`. For the extracted analytical pure-CSG world renderer, GPU `FramePlan` pipelines, and `csg-studio` architecture, see `csg-render-rs/DIAGRAMS.md`.

## Systemic defects found by the workspace audit (`plan2_full.md`, 2026-11-23)

Status (HEAD `a33d21f`): all three diagrams below are closed. They show the state at audit time; the fixed flows are given after each one. Gates: root workspace clippy clean, 500 passed / 0 failed / 207 ignored (`wave_final.md`); `python/` clippy clean, pytest 118 passed / 2 skipped; `device/` 15/15. Not verified: Linux runtime (compile only), CI execution, interactive `nv-demo` features (see `PLAN.md`).

Async work outlives a stream-ordered buffer used on another stream (audit-time hazard; real only for `DeviceBuffer::uninitialized_async` used across streams, measured 20/20 in Rust and 10/10 from Python):

```mermaid
sequenceDiagram
    participant App as Caller (Rust / Python)
    participant W as Safe wrapper (cublas, cufft, cusparse, npp, nvjpeg, ...)
    participant S1 as Stream A (work)
    participant S2 as Stream B (allocation)
    App->>W: op(&buf, stream A)
    W->>S1: enqueue kernel on buf.cu_deviceptr()
    W-->>App: Ok(()) (no lease taken)
    App->>S2: drop(buf) -> cuMemFreeAsync on stream B
    Note over S1,S2: no ordering between A and B
    S1--xS1: kernel reads/writes freed device memory
```

Fixed: `curand` and every `python/nv-py` binding take a `cuda-core` access lease (`cuda_core_ext::lease::enqueue_leased`); wrapper-internal scratch stays on one checked stream; `cusparse` SpSV/SpSM/SpGEMM own their buffers. Other wrappers deliberately take no lease (decision in `plan2_full.md`).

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
