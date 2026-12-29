---
title: nv-cuda-ext
description: Safe Rust wrappers for CUDA driver features beyond cuda-core — external memory/semaphores, arrays, textures/surfaces, transfers, conditional graphs, and green contexts.
sidebar:
  order: 1
---

`nv-cuda-ext` (`crates/nv-cuda-ext`) wraps CUDA driver APIs not yet exposed by `cuda-core`, following `cuda-core` conventions: every handle owns its driver resource and destroys it on `Drop`, recording any teardown error on the owning `cuda_core::Context` (`Context::record_err`) or in the typed `teardown` sink rather than panicking. Fallible operations return `cuda_core::DriverError`.

## External Memory and Semaphores (`external`)

The `external` module provides the CUDA side of zero-copy graphics interop:

- `MemoryHandle` — `OpaqueWin32(*mut c_void)`, `OpaqueFd(i32)`, `D3d12Resource(*mut c_void)`, and `D3d12Heap(*mut c_void)`. Win32 NT handles are not consumed on import (the exporter still closes them), whereas POSIX file descriptors (`OpaqueFd`) are consumed on a successful import; D3D12 resources must be imported as `dedicated: true`.
- `ExternalMemory::import(ctx, handle, size, dedicated)` — imports an exported allocation via `cuImportExternalMemory` and exposes:
  - `mapped_buffer(offset, size)` -> `cuda_core::RawDeviceBuffer`
  - `mapped_mipmapped_array(desc, levels, offset)` -> `MipmappedArray`
  - `RawDeviceBuffer` and `MipmappedArray` views retain an `Arc<ExternalMemory>` so mapped views are always destroyed before the underlying external memory object.
- `SemaphoreHandle` — `OpaqueWin32`, `OpaqueFd`, `TimelineOpaqueWin32`, `TimelineOpaqueFd`, and `D3d12Fence`.
- `ExternalSemaphore::import(ctx, handle)` — imports a binary or timeline semaphore / D3D12 fence and provides `signal(stream, value)`, `wait(stream, value)`, and `is_valued()`.

## Arrays and Sparse Arrays (`array`, `sparse`)

- `array`: `Array` and `MipmappedArray` wrap `CUarray` and `CUmipmappedArray` with `ArrayDesc` and `ArrayFormat`. `Array::upload` / `Array::download` transfer bytes on a `Stream`, and `MipmappedArray::level(level)` returns a `LevelRef<'_>` view of a single mip level.
- `sparse`: `sparse_arrays_supported(ctx)` queries device support; `TilePool` manages backing memory for sparse (tiled) arrays, and `MipmappedArray::sparse_properties`, `map_tiles`, and `unmap_tiles` manage virtual tile mappings.

## Textures and Surfaces (`texture`)

- `TextureObject` wraps `CUtexObject` for filtered hardware reads, constructed via `from_array`, `from_mipmapped`, `from_pitched`, or `from_linear` with `TextureDesc`, `AddressMode`, and `FilterMode`.
- `SurfaceObject` wraps `CUsurfObject` (`SurfaceObject::new(&array)`) for image writes.
- Both expose `.handle() -> u64`, matching `TexObject` and `SurfObject` in `cuda-tex-device` for device-side texture fetches and surface stores.

## CUDA Graphs and Conditional Nodes (`graph`)

- `Graph`, `GraphNode`, `GraphExec`, and `GraphUpdateStatus` wrap explicit CUDA graph creation, kernel/host/child node construction, instantiation, stream-ordered `upload` / `launch`, and in-place `update`.
- `CaptureGuard` (`!Send + !Sync`) wraps `cuStreamBeginCaptureToGraph` / `cuStreamEndCapture` with `CaptureMode` so sibling graph handles cannot mutate a capturing graph and teardown stays unwind-safe.
- CUDA 12.4/12.8 device-side control flow: `ConditionalHandle`, `ConditionalNode`, `ConditionalType` (`If`, `IfElse`, `While`, `Switch`), `PredicateMode`, and `SlotPredicateKernels` enable dynamic GPU branching and loops without host round-trips or graph recompilation.

## Stream-Ordered Transfers and Driver Queries (`transfer`, `driver`)

- `transfer`: `TransferPool` and `Batch` stage checked subrange copies through reusable pinned memory; `UploadSlot` keeps asynchronous host snapshots alive until GPU completion; `readback` (`ReadbackPlane`, `ReadbackError`) validates all planes before starting DMA and retains destination vectors if waiting fails.
- `driver`: `driver::version()` queries `cuDriverGetVersion` (`major * 1000 + minor * 10`), and `driver::current_memory_info()` returns `(free, total)` VRAM bytes for the CUDA context currently bound on the calling thread.

## Device Identity, Host Memory, and Green Contexts (`device_id`, `host`, `green`)

- `device_id`: `device_uuid(ctx) -> Result<[u8; 16], DriverError>` and `device_luid(ctx) -> Result<Luid, DriverError>` match a CUDA context against a Vulkan or DXGI adapter (`DeviceRef`).
- `host`: `HostRegistration` page-locks caller-owned slices (`unregister` for explicit error handling), `MappedPinnedBuffer` allocates host-pinned `DEVICEMAP` memory (cached or write-combined), and `ManagedBuffer<T>` wraps unified (managed) memory (`zeroed`, `unsafe` host slice views).
- `green`: `split_sms(device, min_sms)` partitions a GPU's streaming multiprocessors into `GreenContext` instances (`cuDeviceGetDevResource` -> `cuDevSmResourceSplitByCount` -> `cuDevResourceGenerateDesc` -> `cuGreenCtxCreate`). Each `GreenContext` exposes `.context()`, `.sm_count()`, `.stream()`, and priority-validated `.stream_with_priority(priority)`.

## Shared Wrapper Contracts (`lease`, `identity`, `scratch`, `span`, `media`, `teardown`)

Every safe wrapper crate in `nv-rs` shares one implementation of these safety primitives:

- `lease`: `enqueue_leased` and `enqueue_leased_slice` (`Access::{Read, Write}`) acquire `cuda_core::AllocationLease` handles before launching async native work on raw device pointers and retain them until stream completion (even on error or panic unwind).
- `identity`: `same_context` and `same_stream` compare CUDA contexts and streams by native handle / value rather than `Arc::ptr_eq` (supporting `default_stream()` and multiple primary-context handles).
- `scratch`: `Scratch` and `ScratchError` provide one reusable, byte-budgeted, stream-ordered workspace with generation tracking (used by `nv-cublas`, `nv-cufft`, `nv-cudnn`, `nv-cusolver`, `nv-cusparse`, and `nv-comp`).
- `span`: `DeviceSpan` and `DeviceSpanMut` (`unsafe trait`, exposing `raw_storage()`) are the shared device-buffer traits re-exported by `nv-cudnn`, `nv-nccl`, and `nv-cufile`.
- `media`: shared 4:2:0 plane geometry, pitched 2D copies, PSNR calculation, and native error-detail formatting used across `nv-enc`, `nv-dec`, `nv-ofa`, and `nv-jpeg`.
- `teardown`: bounded process-wide sink (`Library`, `TeardownError`, `Drained`, `take`, `record`, `bind`) capturing native `Drop` failures with real error codes without panicking or clobbering the CUDA context sticky error.
