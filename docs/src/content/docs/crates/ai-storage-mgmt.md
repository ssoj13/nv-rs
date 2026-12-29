---
title: AI, Storage, Comms & Management
description: Safe Rust wrappers and raw sys bindings for cuDNN, nvCOMP, cuFile (GDS), NCCL, NVRTC, CUPTI, NVML, and NVAPI.
sidebar:
  order: 3
---

This layer covers deep learning primitives, GPU compression, GPUDirect Storage, multi-GPU collectives, runtime kernel compilation, profiling, and system/driver telemetry.

## Crate Overview

| Safe Crate | Raw Bindings | Platform Notes | Scope |
|---|---|---|---|
| `nv-cudnn` | `nv-cudnn-sys` | Windows & Linux | Deep neural network forward primitives |
| `nv-comp` | `nv-comp-sys` | Windows & Linux | Batched GPU compression and native Bitcomp |
| `nv-cufile` | `nv-cufile-sys` | Linux (`nv-cufile-sys`); `Error::Unsupported` on non-Linux | GPUDirect Storage (`cuFile`) |
| `nv-nccl` | `nv-nccl-sys` | Linux (`nv-nccl-sys`); `Error::Unsupported` on non-Linux | Collective and point-to-point GPU comms |
| `nv-rtc` | `nv-rtc-sys` | Windows & Linux | Runtime CUDA C++ compilation |
| `nv-cupti` | `nv-cupti-sys` | Windows & Linux | CUDA Profiling Tools Interface |
| `nv-ml` | `nv-ml-sys` | Windows & Linux | NVIDIA Management Library telemetry |
| `nv-api` | `nv-api-sys` | Windows (`#[cfg(windows)]`); `Error::UnsupportedPlatform` elsewhere | Windows driver, display, HDR/VRR, and DRS |

---

## `nv-cudnn` (`nv-cudnn-sys`)

Safe wrappers for cuDNN handles, tensor/layer descriptors, workspace budgeting, and forward neural-network primitives.

- **Handle & descriptors (`handle`, `descriptor`)**: `Handle`, `TensorDescriptor`, `FilterDescriptor`, `ConvolutionDescriptor`, `ActivationDescriptor`, `PoolingDescriptor`, `ConvFwdAlgo`, `ConvMode`, `ActivationMode`, `PoolingMode`, and `MathType`.
- **Forward operations (`ops`, `scratch`)**: `conv_forward` (`conv_forward_workspace_size`), `activation_forward`, `pooling_forward`, `softmax_forward` (`SoftmaxAlgo`, `SoftmaxMode`), and `batch_norm_forward_inference` (`BatchNormMode`, `derive_bn_tensor_desc`). Workspaces are sized up front against a caller-supplied byte budget before growing a reusable `Scratch` buffer.
- **Device buffer traits**: `DeviceSpan` and `DeviceSpanMut` are re-exported from `nv-cuda-ext`.

---

## `nv-comp` (`nv-comp-sys`)

Safe stream-ordered wrappers for NVIDIA nvCOMP 6 batched compression/decompression and native Bitcomp plans.

- **Batched async API (`batched`, `format`, `scratch`)**: `compress_batched_async`, `query_decompress_sizes_async`, and `decompress_batched_async` across `LZ4`, `Snappy`, `Zstd`, `Cascaded`, `Gdeflate`, and `Bitcomp`, with two-phase `temp_bytes` sizing, byte budgets, `Scratch`, and event-fenced `BatchStaging` tables.
- **Native Bitcomp (`bitcomp`)**: `BitcompPlan` (`BitcompAlgo`, `BitcompDataType`) for single-buffer lossless/lossy compression.
- **Stateful manager (`manager`)**: `CompressionManager` and self-describing `CompressedBuffer` / `CompressedLayout` built on top of the C batched APIs (since the upstream `nvcompManager` API is C++-only).

---

## `nv-cufile` (`nv-cufile-sys`)

Safe Rust wrappers for NVIDIA GPUDirect Storage (`cuFile`).

- **Platform constraint**: `nv-cufile-sys` exists only on Linux (`cfg(target_os = "linux")`). The `nv-cufile` crate compiles on both Windows and Linux; GDS-only entry points return `Error::Unsupported` on non-Linux hosts while types, status decoding (`CufileStatus`), and explicit `IoMode::PosixFallback` remain usable everywhere.
- **I/O policy & RAII (`handle`)**: `DriverSession` (`cuFileDriverOpen` / `cuFileDriverClose_v2`), `FileHandle`, `RegisteredBuffer`, `RegisteredStream`, and `AsyncIoSlot` for zero-steady-state-alloc stream-ordered async transfers. `IoMode::GdsOnly` never silently downgrades to host-staged POSIX I/O; `IoMode::PosixFallback` must be selected explicitly.
- **Device buffer traits**: `DeviceSpan` and `DeviceSpanMut` are re-exported from `nv-cuda-ext`.

---

## `nv-nccl` (`nv-nccl-sys`)

Safe Rust wrappers for NVIDIA NCCL collective and point-to-point GPU communication.

- **Platform constraint**: `nv-nccl-sys` exists only on Linux (`cfg(target_os = "linux")`). The `nv-nccl` crate compiles on both Windows and Linux; on non-Linux targets, runtime entry points return `Error::Unsupported` while types, serialization, and validation remain available.
- **Communicators & collectives (`comm`)**: `Comm` (`init_all`, `init_rank`), portable `UniqueId` tokens, `group` / `group_start` / `group_end` (`GroupGuard`) fusion, stream-ordered `all_reduce`, `all_reduce_in_place`, `broadcast`, `reduce`, `all_gather`, `reduce_scatter`, `send`, and `recv` (all taking `&Arc<Stream>`, keeping streams and operand `AllocationLease`s alive in thread-local `NCCL_GROUP` until outermost `ncclGroupEnd()`), plus async-error-aware teardown (`async_error`, `finalize`, `abort`, and abort-on-fault in `Drop`).
- **Device buffer traits**: `DeviceSpan` and `DeviceSpanMut` are re-exported from `nv-cuda-ext`.

---

## `nv-rtc` (`nv-rtc-sys`)

Safe wrapper over `nv-rtc-sys` for host-side runtime compilation of CUDA C++ source without requiring a CUDA context.

- **Compiler options (`options`)**: `CompileOptions` builder for `--gpu-architecture`, `--std`, macros, include paths, `MathMode::{Fast, StrictF32}`, debug/line-info, RDC, and LTO.
- **Programs & outputs (`program`)**: `Program` owns an `nvrtcProgram`, registers name expressions before compilation, compiles via `Program::compile` (capturing the build log on both success and failure), and retrieves PTX, CUBIN, LTO-IR, OptiX-IR, and lowered symbol names. Also exposes `version` and `supported_archs`.

---

## `nv-cupti` (`nv-cupti-sys`)

Safe wrapper over `nv-cupti-sys` for the CUDA Profiling Tools Interface (CUPTI).

- **Activity API (`activity`)**: `ActivityProfiler`, `ActivityKind`, `ActivityRecord`, and `AlignedBufferPool` register `cuptiActivityRegisterCallbacks` with `catch_unwind` trampolines backed by a reusable 8-byte-aligned buffer pool.
- **Callback API (`subscriber`)**: `Subscriber`, `CallbackDomain`, and `CallbackFn` wrap `cuptiSubscribe` / `cuptiUnsubscribe` with `catch_unwind` trampolines and callback name lookup.
- **Header scope & version gate**: In CUDA 13.3, `nv-cupti-sys` binds `cupti.h` (version, result strings, Activity API, Callback API); legacy `cupti_events.h` / `cupti_metrics.h` and `cupti_profiler_target.h` are not bound. Runtime loading gates on decoded CUDA major version (supporting both CUDA 13+ `xxyyzz` and pre-13 sequential `CUPTI_API_VERSION` values).

---

## `nv-ml` (`nv-ml-sys`)

Safe NVIDIA Management Library (NVML) wrapper over `nv-ml-sys` (used by `gpu-info-rs`).

- **Session (`session`)**: `Nvml` manages an `Arc`-shared NVML session (`nvmlInit_v2` / `nvmlShutdown` once when the last session and device drop), system version queries, and device enumeration by index, UUID, or `PciBusId`.
- **Telemetry (`device`, `types`)**: `Device` queries device identity, memory (`MemoryInfo`, `Bar1MemoryInfo`), utilization (`Utilization`, `CodecUtilization`), thermal/fan, power/energy, clocks (`ClockDomain`), ECC (`EccMode`, `EccCounterType`), running processes (`ProcessInfo`, `ProcessScratch`), PCIe link/throughput, and NVLink telemetry.

---

## `nv-api` (`nv-api-sys`)

Safe Windows NVAPI wrapper over `nv-api-sys` (`nvapi64.dll` via `nvapi_QueryInterface`).

- **Platform constraint**: Windows FFI calls live behind `#[cfg(windows)]`; on non-Windows targets, `NvApi::init()` and runtime queries return `Error::UnsupportedPlatform` while cross-platform types remain testable everywhere.
- **Session, GPUs & displays**: `NvApi` (`Arc`-shared `NvAPI_Initialize` / `NvAPI_Unload`), `PhysicalGpu` (WDDM and TCC GPUs, architecture, core count, VBIOS, memory, thermal sensors, tachometer, P-states, clocks, throttling reasons), `Display` (HDR capabilities and VRR / G-Sync Compatible status), Quadro Sync / G-Sync (`GSyncCapabilities`, `GSyncStatus`), and Driver Settings (`DrsSession`, `DrsProfileInfo`).
