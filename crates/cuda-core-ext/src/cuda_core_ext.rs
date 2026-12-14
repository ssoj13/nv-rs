//! CUDA driver features that `cuda-core` does not wrap yet, written in `cuda-core`'s style so
//! they can be offered upstream.
//!
//! **What.**
//! - [`external`] — memory and semaphores imported from Vulkan, D3D12 or another process
//!   (`cuImportExternalMemory`, `cuImportExternalSemaphore`): the CUDA side of CUDA <-> wgpu
//!   interop. Imported buffers become ordinary `cuda_core::RawDeviceBuffer`s.
//! - [`mod@array`] — CUDA arrays and mipmapped arrays, the storage textures and surfaces read from,
//!   with host <-> array copies.
//! - [`texture`] — texture objects (filtered reads; arrays, mipmapped arrays, pitched and linear
//!   buffers) and surface objects (writes).
//! - [`sparse`] — sparse (tiled) arrays: tile geometry, tile pools, mapping tiles.
//! - [`graph`] — explicit CUDA graphs (`cuGraphCreate`), CUDA 12.4/12.8 conditional nodes
//!   (`IF`/`IF-ELSE`/`WHILE`/`SWITCH`), RAII `cuStreamBeginCaptureToGraph` capture, and
//!   `GraphExec` (`upload`/`launch`/`update`).
//! - [`host`] — page-locking memory the caller already owns (`HostRegistration`), owned mapped
//!   pinned buffers (`MappedPinnedBuffer`, cached or write-combined `DEVICEMAP`), and managed
//!   (unified) memory (`ManagedBuffer`).
//! - [`driver`] — installed driver version and the current context's free and total memory.
//! - [`device_id`] — device UUID and Windows LUID, to pair a CUDA device with a Vulkan or DXGI
//!   adapter.
//! - [`green`] — green contexts: one GPU split into SM partitions with priority-validated streams.
//! - [`lease`] — keeps buffers allocated until work a native library queued on them completes.
//! - [`identity`] — the one context / stream identity rule (by value, not by `Arc`).
//! - [`scratch`] — the one reusable, budget-bounded, stream-ordered device workspace.
//! - [`span`] — the one `DeviceSpan` / `DeviceSpanMut` contract shared by `cudnn`, `nccl`, and
//!   `cufile`.
//! - [`media`] — 4:2:0 frame geometry, pitched 2D copies, PSNR and error-detail text shared by the
//!   video and image wrapper crates.
//! - [`teardown`] — the process-wide sink for native teardown failures in `Drop`.
//!
//! **Conventions (shared with `cuda-core`).** Every handle owns its driver object and destroys it
//! on drop; driver failures in drop are recorded on the owning `Context` (`Context::record_err`)
//! instead of panicking, and native library failures go to [`teardown`]. Fallible calls return
//! `DriverError`. Everything takes `&Arc<Context>`.
//!
//! **Used by** `nv-wgpu` (interop), `curand` (leases), every wrapper crate (identity, teardown;
//! scratch for `cublas`, `cudnn`, `cufft`, `cusolver`, `cusparse`, `nvcomp`; media helpers for
//! `nvenc`, `nvdec`, `nvofa`, `nvjpeg`) and render-rs.

pub mod array;
pub mod device_id;
pub mod driver;
pub mod external;
pub mod graph;
pub mod green;
pub mod host;
pub mod identity;
pub mod lease;
pub mod media;
pub mod scratch;
pub mod span;
pub mod sparse;
pub mod teardown;
pub mod texture;
pub mod transfer;

pub use array::{Array, ArrayDesc, ArrayFormat, MipmappedArray};
pub use device_id::{DeviceRef, Luid, device_luid, device_uuid};
pub use external::{ExternalMemory, ExternalSemaphore, MemoryHandle, SemaphoreHandle};
pub use graph::{
    CaptureGuard, CaptureMode, ConditionalHandle, ConditionalNode, ConditionalType, Graph,
    GraphExec, GraphNode, GraphUpdateStatus, PredicateMode, SlotPredicateKernels,
};
pub use green::{GreenContext, split_sms};
pub use host::{HostRegistration, ManagedBuffer, MappedPinnedBuffer};
pub use identity::{same_context, same_stream};
pub use lease::{Access, enqueue_leased};
pub use scratch::{Scratch, ScratchError};
pub use span::{DeviceSpan, DeviceSpanMut};
pub use sparse::{SparseProperties, TilePool, sparse_arrays_supported};
pub use teardown::{Drained, Library, TeardownError};
pub use texture::{AddressMode, FilterMode, SurfaceObject, TextureDesc, TextureObject};

use cuda_core::{Context, DriverError};

/// `CUDA_ERROR_INVALID_VALUE`, for arguments rejected before reaching the driver.
pub(crate) fn invalid_value() -> DriverError {
    DriverError(cuda_core::sys::cudaError_enum_CUDA_ERROR_INVALID_VALUE)
}

/// Runs a driver teardown call with `ctx` current; a failure is recorded on the context rather
/// than panicking in `Drop`.
pub(crate) fn teardown(ctx: &Context, f: impl FnOnce() -> cuda_core::sys::CUresult) {
    use cuda_core::IntoResult;
    if let Err(e) = ctx.bind_to_thread() {
        ctx.record_err(Err::<(), _>(e));
        return;
    }
    ctx.record_err(f().result());
}
