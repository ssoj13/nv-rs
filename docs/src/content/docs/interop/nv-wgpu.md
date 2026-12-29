---
title: nv-wgpu
description: Zero-copy CUDA <-> wgpu 30 external memory and timeline semaphore interop for Vulkan and DX12.
sidebar:
  order: 2
---

`nv-wgpu` (`crates/nv-wgpu`) bridges `wgpu` 30 rendering and compute pipelines (Vulkan on Windows and Linux, Direct3D 12 on Windows) with `cuda-core` and `nv-cuda-ext`, allowing GPU buffers and textures to live in device-local VRAM with zero host copies and GPU-side timeline synchronization.

![Zero-Copy CUDA to wgpu Interop in VRAM](../../../../slides/nv-wgpu-interop.svg)

## `InteropContext` and Device Matching

`InteropContext` pairs a `wgpu::Device`, `wgpu::Queue`, and matching `Arc<cuda_core::Context>`:

- `InteropContext::from_wgpu(adapter, device, queue)` — verifies external memory/semaphore support via `verify_device_interop_support` and locates the matching CUDA device by UUID/LUID (`find_matching_cuda_device`).
- `InteropContext::from_wgpu_with_cuda(adapter, device, queue, cuda_ctx)` — verifies both interop support and that the caller-supplied `cuda_ctx` refers to the same physical GPU (`verify_matching_cuda_device`).
- `InteropContext::open_vulkan(adapter, features, limits, label)` — opens a Vulkan `wgpu::Device` with `required_vulkan_extensions` enabled via `wgpu_hal::vulkan::Adapter::open_with_callback` and pairs it with CUDA.
- `InteropContext::from_shared_gpu(shared)` — wraps a `gpu_info::SharedGpu`. Returns `Error::Unsupported` without silent downgrades if required extensions are missing.

Device identity helpers (`wgpu_gpu_identity`, `wgpu_vulkan_uuid`, `wgpu_dx12_luid`) ensure `wgpu` and CUDA never silently run on different GPUs (`Error::DeviceMismatch`, `Error::NoMatchingCudaDevice`).

## Device-Lost Tracking and Panic-Free Waits

Every `InteropContext` constructor registers `wgpu::Device::set_device_lost_callback` and tracks loss atomically:

- `InteropContext::is_device_lost()` / `device_lost_message()` — report whether the paired `wgpu::Device` has been lost (e.g. Windows TDR / `VK_ERROR_DEVICE_LOST`) along with the recorded driver reason.
- `InteropContext::wait_submission(index, timeout, what)` — bounded, panic-free submission wait that short-circuits when the device is already lost and converts `wgpu 30`'s fatal `Device::poll` panic into `Err(Error::Vulkan { code: ERROR_DEVICE_LOST })`.
- `Drop` guards (`SharedBuffer`, `SharedTexture`, `InteropSemaphore`) route through the same panic-free wait and skip polling while `std::thread::panicking()`, preventing double-panic aborts after a GPU reset.

## Shared Buffers (`buffer`)

`InteropContext::create_buffer(&SharedBufferDescriptor)` (or `SharedBuffer::create`) allocates an exportable `wgpu::Buffer` and imports it into CUDA as `ExternalMemory` + `cuda_core::RawDeviceBuffer`:

- Accessors: `wgpu_buffer()`, `cuda_buffer()`, `cu_deviceptr()`, `external_memory()`, and `size()`.
- Ownership handoff helpers: `release_to_cuda` and `acquire_from_cuda` coordinate queue/stream transitions.

## Shared Frame Ring (`frame_ring`)

`SharedFrameRing` wraps the standard multi-buffered real-time CUDA/OptiX -> `wgpu` presentation loop into one reusable, zero-per-frame-allocation primitive:

- Allocates `2..=8` 256-byte row-aligned `SharedBuffer` slots (`row_pitch * height` bytes each, validated via `validate_frame_ring_descriptor`) paired with a single monotonic timeline `InteropSemaphore` (with bounded `Drop` drain, `semaphore` dropped after `slots`, and `StagedSubmitGuard::verify_consumed` catching `wgpu::Queue::submit` validation/ErrorScope failures before committing timeline state).
- `acquire_for_cuda(&mut self, stream)` emits a GPU-side `wait_in_cuda` on that slot's prior `wgpu` consumption value and returns a `CudaWriteSlot`; `CudaWriteSlot::submit(stream)` signals the timeline semaphore and returns a `Copy` generation-tagged `FrameTicket`. Dropping an unsubmitted `CudaWriteSlot` leaves the ring cursor and timeline untouched.
- `copy_to_texture(ctx, ticket, dst)` (or the general `present_to_wgpu_with`) validates `FrameTicket::generation`, stages the CUDA wait and a new `wgpu`-done timeline signal around a single `wgpu::Queue::submit`, and rejects stale tickets from prior generations.
- `drain(ctx, timeout)` and `resize(ctx, width, height, format, timeout)` perform bounded, panic-free GPU waits, free old VRAM before allocating replacement slots (avoiding 2x peak VRAM), and bump `generation()`.

## Shared Textures and Formats (`texture`, `format`)

`InteropContext::create_texture(&SharedTextureDescriptor)` (or `SharedTexture::create`) creates a `wgpu::Texture` backed by exportable memory and imports it into CUDA as a `nv_cuda_ext::MipmappedArray`:

- Accessors: `wgpu_texture()`, `cuda_mipmapped_array()`, `cuda_level(level)`, `cuda_texture_object(tex_desc)` -> `TextureObject`, and `cuda_surface_object(level)` -> `nv_cuda_ext::SurfaceObject` (built with `SurfaceObject::from_level`, keeps the mipmapped array alive).
- Ownership handoff helpers: `release_to_cuda` and `acquire_from_cuda`.
- `format` provides an explicit `wgpu::TextureFormat` <-> CUDA/Vulkan/DXGI mapping table (`SUPPORTED_FORMATS`, `format_mapping`, `build_cuda_array_desc`) and 256-byte (`COPY_BYTES_PER_ROW_ALIGNMENT`) staging layout helpers (`aligned_row_pitch`, `aligned_staging_bytes`, `validate_copy_layout`).

## Timeline Semaphores (`sync`)

`InteropContext::create_semaphore(initial_value)` (or `InteropSemaphore::new`) creates a shared GPU timeline semaphore (Vulkan timeline semaphore or DX12 shared `ID3D12Fence`):

- **CUDA side**: `signal_from_cuda(stream, value)` and `wait_in_cuda(stream, value)`.
- **wgpu side**: `stage_wait_in_wgpu(queue, value)`, `stage_signal_in_wgpu(queue, value)`, `unstage_wait_in_wgpu`, `unstage_signal_in_wgpu`, and `signal_from_wgpu(queue, value)`.
- **Host side**: `completed_value()`, `signal_from_host(value)`, and `wait_on_host(value, timeout_ns)`.
