# Host crate codepaths

See the [repository guide](../AGENTS.md) and [diagrams](../DIAGRAMS.md).

## Binding and runtime layers

```text
nv-cublas-sys/build.rs: SPEC
  -> nv_bindgen::generate
  -> OUT_DIR/cublas_types.rs, cublas_api.rs, cublas_shims.rs, inventory
  -> nv-cublas-sys/src/nv_cublas_sys.rs: exports_sys!
  -> nv_loader::open_first (DllSpec from nv_loader::catalog) -> CublasApi::from_library
  -> nv-cublas wrapper checks status and owns handle
```

`Shape::Exports` generates normal symbol-loading shims. `SplitExports` supplies separate API tables for library parts (NPP). `QueryInterface` resolves numeric IDs (NVAPI). `FunctionTable` supplies types for runtime tables (OptiX/NVENC). `StaticLink` emits native link requirements (NGX).

Keep the recipe in each sys `build.rs`, shared generation in `nv-bindgen`, and shared discovery in `nv-loader`. Runtime library specs live once in `nv_loader::catalog`; sys crates, `diag::probe_all` and NPP read it, so do not add a second spec table or a loader in a wrapper crate. `nv-bindgen` uses prebuilt bindings only for `NV_RS_USE_PREBUILT=1`, an absent SDK or an unloadable libclang (static-link specs never); any other generator failure fails the build. The `DllSpec` SDK directory hint exists only in debug builds.

## Resource and interop ownership

```text
CUDA Context (Arc)
  -> OptiX DeviceContext
     -> Module -> ProgramGroup -> Pipeline
     -> acceleration structures / denoiser / transforms

wgpu adapter + device -> backend support + UUID/LUID checks
  -> InteropContext
     -> SharedBuffer / SharedTexture -> CUDA imported memory
     -> InteropSemaphore -> GPU-side ordering
```

OptiX objects retain dependencies through owned handles and `Arc` references. Preserve these relationships on error paths and destruction. Buffer validity includes allocation size, element layout, alignment, context identity, and completion of asynchronous use.

In [OptiX](nv-optix/src/accel.rs), keep the `Arc<Vec<Child>>` shared between `InstanceBuffer` and each published IAS. A partial upload uses copy-on-write only if a child owner or cluster index changes. A full upload replaces a shared table without cloning its contents. Keep upload fences independent of owner identity.

When capacity runs out, `grown_capacity` adds the larger of one eighth of current capacity and one batch, capped at the current capacity, then honors any larger request. Use 65,536 records per batch for device instances (64 minimum capacity) and 4 MiB for IAS output. Replacing a shared IAS that already fits reserves only the required bytes.

## Review checklist

- A finding from review or audit is a claim until re-read against the source and the native header, and, where reading cannot decide it, measured on hardware. In the 2026-11-23 audit a substantial number of re-verified findings were refuted or much narrower than reported; they are summarized in [`PLAN.md`](../PLAN.md) section 5 (full original ledgers preserved in git history at `f516347`).
- Buffer lifetime: `cuda-core` frees a dropped buffer without waiting for GPU work. Synchronous buffers (`zeroed`, `from_host`) did not corrupt in measurement; a stream-ordered buffer (`uninitialized_async`) freed on its own stream while another stream still uses it did, 20/20. Keep internal scratch on one checked stream; lease caller buffers with `nv_cuda_ext::lease::enqueue_leased` where they can cross streams.
- Scratch memory is one type, `nv_cuda_ext::scratch::Scratch` (`nv-cufft` wraps it; `nv_optix::Scratch` keeps its own temp/output accounting). Its budgets bound the whole allocation, and the old buffer is released before the new one is allocated.
- Compare contexts with `nv_cuda_ext::same_context` and streams with `same_stream` (by value / native handle), never `Arc::ptr_eq`: two `Context::new(0)` handles are one primary context and DLPack imports carry their own.
- Search sibling wrappers when a status, dimension, lifetime, overflow, or callback bug appears.
- Validate sizes and layout before unsafe native calls; document why each pointer remains valid.
- Read the actual target-specific handle ownership rules before closing exported handles.
- For interop, match the physical CUDA and graphics device and enable required backend extensions.
- Treat `let _ =` in cleanup separately from ignored operational failures. Destruction errors go to the typed sink `nv_cuda_ext::teardown` (library, operation, real native code), never to `CUDA_ERROR_UNKNOWN` through `Context::record_err`; the sink is process-wide, so tests that assert it is empty assume no concurrent failing teardown of the same library.
- cuDNN and another cuDNN 9 in one process (e.g. PyTorch's; Windows): if a `cudnn64_9.dll` is already loaded, `nv-cudnn-sys` adopts exactly that copy (version-gated, reported as loader diag `cudnn`/`adopt`) instead of searching. The reverse order cannot be prevented from Rust: if nv-rs loads cuDNN first, a later `import torch` that brings a different cuDNN build can fail (`WinError 127`). Import torch first, or use one cuDNN build per process.
- `device/` is a separate workspace built against upstream `NVIDIA/cuda-rust` (`main`), so crates reused there (`nv-optix`, `nv-cuda-ext`) must stay API-compatible with `cuda-core`; check it with `cargo oxide build --arch sm_86` inside `device/optix-device-tests/`.
- Use synthetic generator fixtures and loader probes for hardware-independent regression coverage; run ignored integration tests for driver-dependent changes.
