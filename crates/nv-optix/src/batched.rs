//! Safe batched multi-environment rigid-body instance packing, per-environment IAS arena
//! management, and tiled RGB-D / `LiDAR` / `OptiX` 9 SER sensor pipeline execution.
//!
//! **What.**
//! - [`PackedGeomTable`] and [`BatchedGeomDesc`] — uploads static per-geometry transforms,
//!   primitive parameters, and material attributes while retaining live [`Accel`] GAS handles so
//!   callers can never supply raw or unowned `OptixTraversableHandle`s.
//! - [`BatchedPoseInput`] — bounds-, alignment-, and context-checked device pose spans
//!   (`SplitTars` `xpos` + `xquat` or `Packed` `[px, py, pz, qw, qx, qy, qz, ..]`) backed by live
//!   [`cuda_core::RawDeviceBuffer`] allocations.
//! - [`InstancePackKernel`] — safe launcher for the vetted embedded `pack_optix_instances` CUDA
//!   kernel composing `body_pose * local_pose` directly into 80-byte `OptixInstance` records in
//!   VRAM and flagging invalid poses in `env_status`.
//! - [`IasArena`] — persistent 128-byte-aligned multi-environment uncompacted IAS slot arena paired
//!   with a reusable [`nv_cuda_ext::Scratch`] workspace and completion-bound [`UploadSlot`] queue
//!   for zero-allocation steady-state `OPTIX_BUILD_OPERATION_UPDATE` refits.
//! - [`BatchedSensorPipeline`] — safe, ABI-locked `OptiX` 9 camera (`DEPTH`, `NORMALS`,
//!   `INSTANCE_ID`, `SEMANTIC_ID`, `RGB`, packed `FP32`/`FP16` `RGBD`, 2D optical flow, GGX PBR +
//!   SER) and 3D `LiDAR` ray-tracing pipeline constructing its launch parameter block exclusively
//!   from leased [`DeviceBuffer`] / [`IasArena`] allocations.
//!
//! **Why.** Arbitrary user-compiled PTX requires `unsafe fn` [`Pipeline::launch`] because host code
//! cannot verify what pointers or types arbitrary device shaders dereference. Owning the vetted PTX
//! modules (`pack_instances.ptx` and `optix_programs.ptx`), C-ABI layout assertions, SBT program
//! group bindings, child GAS lifetimes, and `AllocationLease`s inside `optix` discharges every
//! host/device safety invariant by construction so downstream renderers (`tars-render-cuda`) run
//! under unconditional `#![forbid(unsafe_code)]`.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::{align_of, offset_of, size_of};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cuda_core::bytemuck::{self, Pod, Zeroable};
use cuda_core::completion::retain_until_complete;
use cuda_core::{
    AllocationLease, DeviceBuffer, DriverError, Function as CudaFunction, Module as CudaModule,
    RawDeviceBuffer, Stream, launch_kernel_on_stream,
};
use nv_cuda_ext::transfer::UploadSlot;
use nv_cuda_ext::{Access, Scratch as CudaScratch, same_context, same_stream};

use crate::accel::{BuildCall, Emit, accel_build, instance_array_input, same_ctx};
use crate::{
    Aabb, Accel, BuildOptions, DeviceContext, Error, HitGroup, LinkOptions, Module as OptixModule,
    ModuleOptions, Pipeline, PipelineOptions, ProgramGroup, Result, SbtRecord, ShaderBindingTable,
    StackSizes, sys,
};

/// Embedded CUDA PTX source for `pack_optix_instances` and `accum_env_cell_bounds`
/// (`.version <= 9.3`, `.target sm_75`).
pub const PACK_INSTANCES_PTX: &str = include_str!("device/pack_instances.ptx");

/// Maximum CUDA `gridDim.y` supported across compute capabilities for 2D instance packing.
const MAX_CUDA_GRID_Y: u32 = 65_535;

/// Hardware OptiX 9 maximum launch element count (`width * height * depth <= 2^30`).
const MAX_OPTIX_LAUNCH_ELEMENTS: u64 = 1 << 30;

/// Embedded `OptiX` 9.1 PTX bytes for batched camera and `LiDAR` raygen/hit/intersection programs
/// (`.version <= 9.3`, `.target sm_75`).
pub const SENSOR_PROGRAMS_PTX: &[u8] = include_bytes!("device/optix_programs.ptx");

/// Embedded `OptiX` 9.1 PTX text for ISA inspection tests.
pub const SENSOR_PROGRAMS_PTX_STR: &str = include_str!("device/optix_programs.ptx");

/// Constant-memory launch parameter symbol name in `optix_programs.cu`.
pub const LAUNCH_PARAMS_SYMBOL: &str = "params";

/// Number of 32-bit `OptiX` payload registers declared by [`BatchedSensorPipeline`].
pub const PIPELINE_PAYLOAD_WORDS: u32 = 8;

/// Number of 32-bit `OptiX` intersection attribute registers declared by [`BatchedSensorPipeline`].
pub const PIPELINE_ATTRIBUTE_WORDS: u32 = 4;

/// Exact byte size of one `OptixInstance` record (`80 B`, 16-byte aligned).
pub const OPTIX_INSTANCE_BYTES: usize = 80;

/// Required byte alignment (`4 B`) for the first `f32` pose record read on device.
pub const DEVICE_POSE_ALIGNMENT: u64 = 4;

/// Required byte alignment (`16 B`) for device output buffers and each planar subrange.
pub const DEVICE_OUTPUT_ALIGNMENT: u64 = 16;

/// Discriminant for split `xpos` + `xquat` pose inputs on device.
pub const POSE_LAYOUT_SPLIT_TARS: u32 = 0;

/// Discriminant for packed `[px, py, pz, qw, qx, qy, qz, ..]` pose inputs on device.
pub const POSE_LAYOUT_PACKED: u32 = 1;

/// Per-environment status bit set when any read rigid-body or mount pose is non-finite or has a
/// near-zero quaternion (`|q| <= 1e-12`).
pub const ENV_POSE_STATUS_INVALID_POSE: u32 = 1;

/// Geometry discriminant for triangle mesh primitives.
pub const GEOM_KIND_MESH: u32 = 0;
/// Geometry discriminant for analytical sphere primitives.
pub const GEOM_KIND_SPHERE: u32 = 1;
/// Geometry discriminant for analytical box primitives.
pub const GEOM_KIND_BOX: u32 = 2;
/// Geometry discriminant for analytical Z-aligned capsule primitives.
pub const GEOM_KIND_CAPSULE: u32 = 3;
/// Geometry discriminant for analytical infinite plane primitives.
pub const GEOM_KIND_PLANE: u32 = 4;

/// Camera channel bit enabling linear `f32` depth output (`4 B/pixel`).
pub const CHANNEL_DEPTH: u32 = 1 << 0;
/// Camera channel bit enabling world-space `[f32; 3]` normal output (`12 B/pixel`).
pub const CHANNEL_NORMALS: u32 = 1 << 1;
/// Camera channel bit enabling `u32` hit instance-ID output (`4 B/pixel`).
pub const CHANNEL_INSTANCE_ID: u32 = 1 << 2;
/// Camera channel bit enabling `u32` hit semantic-ID output (`4 B/pixel`).
pub const CHANNEL_SEMANTIC_ID: u32 = 1 << 3;
/// Camera channel bit enabling linear `[f32; 3]` RGB output (`12 B/pixel`).
pub const CHANNEL_RGB: u32 = 1 << 4;

/// Launch render flag enabling 1-spp Metallic-Roughness GGX PBR + hard shadow + IBL.
pub const RENDER_FLAG_PBR_MODE: u32 = 1 << 0;
/// Launch render flag enabling `OptiX` 9 SER (`optixTraverse`/`optixReorder`/`optixInvoke`).
pub const RENDER_FLAG_ENABLE_SER: u32 = 1 << 1;
/// Launch render flag enabling 2D screen-space optical-flow AOV output.
pub const RENDER_FLAG_OPTICAL_FLOW: u32 = 1 << 2;
/// Launch render flag enabling packed FP32 `RGBD` (`[f32; 4]` NHWC) output.
pub const RENDER_FLAG_RGBD_FP32: u32 = 1 << 3;
/// Launch render flag enabling packed FP16 `RGBD` (`[u16; 4]` NHWC) output.
pub const RENDER_FLAG_RGBD_FP16: u32 = 1 << 4;

/// Threads per 1D block for `pack_optix_instances`.
const PACK_BLOCK_THREADS: u32 = 128;

/// Hardware/OptiX 28-bit `OptixInstance::sbtOffset` limit (`OPTIX_DEVICE_PROPERTY_LIMIT_MAX_INSTANCE_SBT_OFFSET`).
const MAX_OPTIX_INSTANCE_SBT_OFFSET: u32 = (1 << 28) - 1;

/// Monotonic identifier source for [`PackedGeomTable`] pairing checks.
static NEXT_GEOM_TABLE_ID: AtomicU64 = AtomicU64::new(1);

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct RawGeomStatic {
    gas_handle: u64,
    body_id: u32,
    sbt_offset: u32,
    local_pos: [f32; 4],
    local_quat_wxyz: [f32; 4],
    prim_params: [f32; 4],
    base_color_roughness: [f32; 4],
    instance_id: u32,
    semantic_id: u32,
    geom_kind: u32,
    metallic: f32,
}

// SAFETY: `RawGeomStatic` is `#[repr(C, align(16))]` with 96 bytes of plain numeric fields and
// zero implicit padding (`8 + 4 + 4 + 16*4 + 4*4 = 96`).
unsafe impl Zeroable for RawGeomStatic {}
// SAFETY: every bit pattern of the fixed-size numeric fields is inhabited and padding-free.
unsafe impl Pod for RawGeomStatic {}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct RawHitGroupSbtData {
    geom_idx: u32,
    geom_kind: u32,
    instance_id: u32,
    semantic_id: u32,
    prim_params: [f32; 4],
}

// SAFETY: `RawHitGroupSbtData` is `#[repr(C, align(16))]` with 32 bytes of plain numeric fields
// and zero implicit padding (`4*4 + 16 = 32`).
unsafe impl Zeroable for RawHitGroupSbtData {}
// SAFETY: every bit pattern is valid and padding-free.
unsafe impl Pod for RawHitGroupSbtData {}

#[repr(C, align(16))]
#[derive(Clone, Copy, Default)]
struct RawOptixLaunchParams {
    env_ias_handles_ptr: u64,
    geoms_ptr: u64,
    pose_ptr_a: u64,
    pose_ptr_b: u64,
    pose_layout: u32,
    pose_stride_a: u32,
    pose_stride_b: u32,
    n_envs: u32,
    n_bodies: u32,
    n_geoms: u32,
    mount_body: u32,
    channels_mask: u32,
    width: u32,
    height: u32,
    tile_cols: u32,
    episode_id_lo: u32,
    sensor_local_pos: [f32; 4],
    sensor_local_quat_wxyz: [f32; 4],
    sensor_params_a: [f32; 4],
    sensor_params_b: [f32; 4],
    out_depth_or_range_ptr: u64,
    out_normals_ptr: u64,
    out_instance_id_ptr: u64,
    out_semantic_id_ptr: u64,
    out_rgb_ptr: u64,
    dr_seed: u64,
    light_dir_and_dr_enabled: [f32; 4],
    light_color_and_albedo_jitter: [f32; 4],
    light_ambient_and_rough_jitter: [f32; 4],
    dr_light_ranges: [f32; 4],
    dr_cam_and_noise: [f32; 4],
    dr_extra: [f32; 4],
    out_rgbd_fp32_ptr: u64,
    out_rgbd_fp16_ptr: u64,
    out_optical_flow_ptr: u64,
    prev_pose_ptr_a: u64,
    prev_pose_ptr_b: u64,
    prev_pose_layout: u32,
    prev_pose_stride_a: u32,
    prev_pose_stride_b: u32,
    render_flags: u32,
    episode_id_hi: u32,
    pad_r2_1: u32,
    out_env_status_ptr: u64,
    env_cell_params_ptr: u64,
    plane_indices_ptr: u64,
    n_planes: u32,
    n_tlas_geoms: u32,
    envs_per_tlas: u32,
    layers_per_cell: u32,
    grid_x: u32,
    grid_y: u32,
    grid_z: u32,
    pad_r4_0: u32,
    pad_r4_1: u64,
}

// SAFETY: `RawOptixLaunchParams` is `#[repr(C, align(16))]` with 416 bytes of explicit numeric and
// explicit padding fields and zero implicit padding.
unsafe impl Zeroable for RawOptixLaunchParams {}
// SAFETY: every bit pattern is valid and padding-free.
unsafe impl Pod for RawOptixLaunchParams {}

// Compile-time C-ABI layout lock matching `static_assert` guards in `pack_instances.cu` and
// `optix_programs.cu`.
const _: () = {
    assert!(size_of::<RawGeomStatic>() == 96);
    assert!(align_of::<RawGeomStatic>() == 16);
    assert!(offset_of!(RawGeomStatic, gas_handle) == 0);
    assert!(offset_of!(RawGeomStatic, body_id) == 8);
    assert!(offset_of!(RawGeomStatic, sbt_offset) == 12);
    assert!(offset_of!(RawGeomStatic, local_pos) == 16);
    assert!(offset_of!(RawGeomStatic, local_quat_wxyz) == 32);
    assert!(offset_of!(RawGeomStatic, prim_params) == 48);
    assert!(offset_of!(RawGeomStatic, base_color_roughness) == 64);
    assert!(offset_of!(RawGeomStatic, instance_id) == 80);
    assert!(offset_of!(RawGeomStatic, semantic_id) == 84);
    assert!(offset_of!(RawGeomStatic, geom_kind) == 88);
    assert!(offset_of!(RawGeomStatic, metallic) == 92);

    assert!(size_of::<RawHitGroupSbtData>() == 32);
    assert!(align_of::<RawHitGroupSbtData>() == 16);
    assert!(offset_of!(RawHitGroupSbtData, geom_idx) == 0);
    assert!(offset_of!(RawHitGroupSbtData, geom_kind) == 4);
    assert!(offset_of!(RawHitGroupSbtData, instance_id) == 8);
    assert!(offset_of!(RawHitGroupSbtData, semantic_id) == 12);
    assert!(offset_of!(RawHitGroupSbtData, prim_params) == 16);

    assert!(size_of::<RawOptixLaunchParams>() == 416);
    assert!(align_of::<RawOptixLaunchParams>() == 16);
    assert!(offset_of!(RawOptixLaunchParams, env_ias_handles_ptr) == 0);
    assert!(offset_of!(RawOptixLaunchParams, geoms_ptr) == 8);
    assert!(offset_of!(RawOptixLaunchParams, pose_ptr_a) == 16);
    assert!(offset_of!(RawOptixLaunchParams, pose_ptr_b) == 24);
    assert!(offset_of!(RawOptixLaunchParams, pose_layout) == 32);
    assert!(offset_of!(RawOptixLaunchParams, width) == 64);
    assert!(offset_of!(RawOptixLaunchParams, sensor_local_pos) == 80);
    assert!(offset_of!(RawOptixLaunchParams, out_depth_or_range_ptr) == 144);
    assert!(offset_of!(RawOptixLaunchParams, dr_seed) == 184);
    assert!(offset_of!(RawOptixLaunchParams, light_dir_and_dr_enabled) == 192);
    assert!(offset_of!(RawOptixLaunchParams, dr_extra) == 272);
    assert!(offset_of!(RawOptixLaunchParams, out_rgbd_fp32_ptr) == 288);
    assert!(offset_of!(RawOptixLaunchParams, out_rgbd_fp16_ptr) == 296);
    assert!(offset_of!(RawOptixLaunchParams, out_optical_flow_ptr) == 304);
    assert!(offset_of!(RawOptixLaunchParams, prev_pose_ptr_a) == 312);
    assert!(offset_of!(RawOptixLaunchParams, prev_pose_ptr_b) == 320);
    assert!(offset_of!(RawOptixLaunchParams, prev_pose_layout) == 328);
    assert!(offset_of!(RawOptixLaunchParams, prev_pose_stride_a) == 332);
    assert!(offset_of!(RawOptixLaunchParams, prev_pose_stride_b) == 336);
    assert!(offset_of!(RawOptixLaunchParams, render_flags) == 340);
    assert!(offset_of!(RawOptixLaunchParams, episode_id_hi) == 344);
    assert!(offset_of!(RawOptixLaunchParams, out_env_status_ptr) == 352);
    assert!(offset_of!(RawOptixLaunchParams, env_cell_params_ptr) == 360);
    assert!(offset_of!(RawOptixLaunchParams, plane_indices_ptr) == 368);
    assert!(offset_of!(RawOptixLaunchParams, n_planes) == 376);
    assert!(offset_of!(RawOptixLaunchParams, n_tlas_geoms) == 380);
    assert!(offset_of!(RawOptixLaunchParams, envs_per_tlas) == 384);
    assert!(offset_of!(RawOptixLaunchParams, layers_per_cell) == 388);
    assert!(offset_of!(RawOptixLaunchParams, grid_x) == 392);
    assert!(offset_of!(RawOptixLaunchParams, grid_y) == 396);
    assert!(offset_of!(RawOptixLaunchParams, grid_z) == 400);

    assert!(size_of::<sys::OptixInstance>() == OPTIX_INSTANCE_BYTES);
    assert!(offset_of!(sys::OptixInstance, transform) == 0);
    assert!(offset_of!(sys::OptixInstance, instanceId) == 48);
    assert!(offset_of!(sys::OptixInstance, sbtOffset) == 52);
    assert!(offset_of!(sys::OptixInstance, visibilityMask) == 56);
    assert!(offset_of!(sys::OptixInstance, flags) == 60);
    assert!(offset_of!(sys::OptixInstance, traversableHandle) == 64);
    assert!(offset_of!(sys::OptixInstance, pad) == 72);
};

/// Computes a near-cubic 3D spatial grid `(gx, gy, gz)` with `gx * gy * gz >= n_cells`.
fn compute_cell_grid_3d(n_cells: u32) -> (u32, u32, u32) {
    let n = n_cells.max(1);
    if n == 1 {
        return (1, 1, 1);
    }
    let mut gx = f64::from(n).cbrt().ceil().max(1.0) as u32;
    while u64::from(gx) * u64::from(gx) * u64::from(gx) < u64::from(n) {
        gx += 1;
    }
    while gx > 1 && u64::from(gx - 1) * u64::from(gx - 1) * u64::from(gx - 1) >= u64::from(n) {
        gx -= 1;
    }
    let rem_yz = n.div_ceil(gx);
    let mut gy = f64::from(rem_yz).sqrt().ceil().max(1.0) as u32;
    while u64::from(gy) * u64::from(gy) < u64::from(rem_yz) {
        gy += 1;
    }
    let gz = n.div_ceil(gx * gy);
    debug_assert!(u64::from(gx) * u64::from(gy) * u64::from(gz) >= u64::from(n));
    (gx, gy, gz)
}

/// Computes the conservative object-space bounding-sphere radius of `aabb` around `(0, 0, 0)`.
fn aabb_bounding_radius(aabb: Aabb) -> Result<f32> {
    let coords = [
        aabb.min[0],
        aabb.min[1],
        aabb.min[2],
        aabb.max[0],
        aabb.max[1],
        aabb.max[2],
    ];
    if !coords.iter().all(|v| v.is_finite()) {
        return Err(Error::Invalid("finite GAS reported non-finite AABB bounds"));
    }
    let mx = aabb.min[0].abs().max(aabb.max[0].abs());
    let my = aabb.min[1].abs().max(aabb.max[1].abs());
    let mz = aabb.min[2].abs().max(aabb.max[2].abs());
    let r2 = mx * mx + my * my + mz * mz;
    if !r2.is_finite() {
        return Err(Error::Invalid("finite GAS bounding radius overflowed f32"));
    }
    Ok(r2.sqrt())
}

const fn align_up_usize(value: usize, align: usize) -> Option<usize> {
    if align <= 1 {
        return Some(value);
    }
    let rem = value % align;
    if rem == 0 {
        Some(value)
    } else {
        value.checked_add(align - rem)
    }
}

fn check_local_pose(pos: [f32; 3], quat_wxyz: [f32; 4]) -> Result<()> {
    if !pos.iter().all(|v| v.is_finite()) || !quat_wxyz.iter().all(|v| v.is_finite()) {
        return Err(Error::Invalid("local pose contains non-finite components"));
    }
    let norm2 = quat_wxyz[0] * quat_wxyz[0]
        + quat_wxyz[1] * quat_wxyz[1]
        + quat_wxyz[2] * quat_wxyz[2]
        + quat_wxyz[3] * quat_wxyz[3];
    if !norm2.is_finite() || norm2 <= 1e-24 {
        return Err(Error::Invalid(
            "local orientation quaternion has zero length",
        ));
    }
    Ok(())
}

/// Runs `enqueue` on `stream` while holding stack-allocated `AllocationLease`s for every `Some`
/// buffer entry and executing `retain_extra(stream)` before returning (zero heap allocations on
/// the lease array).
fn enqueue_leased_stack_with_retention<const N: usize>(
    stream: &Stream,
    buffers: [Option<(&RawDeviceBuffer, Access)>; N],
    retain_extra: impl FnOnce(&Stream) -> std::result::Result<(), DriverError>,
    enqueue: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let mut leases: [Option<AllocationLease>; N] = std::array::from_fn(|_| None);
    for (slot, entry) in leases.iter_mut().zip(buffers) {
        if let Some((buf, access)) = entry {
            *slot = Some(buf.acquire(stream, access == Access::Write, false)?);
        }
    }
    stream.context().bind_to_thread()?;
    let submitted = enqueue();
    let mut retained: std::result::Result<(), DriverError> = Ok(());
    for lease in leases.into_iter().flatten() {
        if let Err(err) = lease.retain_until_complete(stream) {
            retained = retained.and(Err(err));
        }
    }
    if let Err(err) = retain_extra(stream) {
        retained = retained.and(Err(err));
    }
    submitted.and(retained.map_err(Error::from))
}

fn map_scratch_err(err: nv_cuda_ext::ScratchError) -> Error {
    match err {
        nv_cuda_ext::ScratchError::Driver(d) => Error::Driver(d),
        nv_cuda_ext::ScratchError::Budget {
            requested,
            available,
        } => Error::Budget {
            requested,
            available,
        },
        nv_cuda_ext::ScratchError::WrongStream => {
            Error::Invalid("scratch used on a different stream than it was created for")
        }
        nv_cuda_ext::ScratchError::Misaligned { .. } => {
            Error::Invalid("CUDA allocator returned scratch memory below OptiX alignment")
        }
    }
}

/// Drains `stream` on `Drop` even when `stream.context()` carries a pending sticky error, then
/// restores the sticky error (or records any new synchronization failure).
fn drain_stream_on_drop(stream: &Stream) {
    let ctx = stream.context();
    let earlier = ctx.check_err();
    let synced = stream.synchronize();
    ctx.record_err(earlier.and(synced));
}

/// Reusable stream-ordered pinned upload queue wrapping [`UploadSlot`].
struct UploadQueue {
    stream: Arc<Stream>,
    slots: VecDeque<UploadSlot>,
}

impl UploadQueue {
    fn new(stream: &Arc<Stream>, initial_sizes: &[usize]) -> Result<Self> {
        let mut slots = VecDeque::with_capacity(initial_sizes.len());
        for &bytes in initial_sizes {
            if bytes > 0 {
                slots.push_back(UploadSlot::new(stream, bytes)?);
            }
        }
        Ok(Self {
            stream: Arc::clone(stream),
            slots,
        })
    }

    fn upload_async<T: Pod>(&mut self, destination: &DeviceBuffer<T>, source: &[T]) -> Result<()> {
        if self.slots.back().is_some_and(UploadSlot::is_poisoned) {
            return Err(Error::Invalid(
                "previous async upload has no completion event",
            ));
        }
        if source.len() != destination.len() {
            return Err(Error::Invalid("host and device buffer lengths differ"));
        }
        let bytes = size_of_val(source);
        if bytes == 0 {
            return Ok(());
        }
        if self.slots.is_empty() {
            self.slots.push_back(UploadSlot::new(&self.stream, bytes)?);
        }
        if !self.slots[0].try_reclaim()? {
            for _ in 0..self.slots.len() {
                self.slots.push_front(UploadSlot::new(&self.stream, bytes)?);
            }
        }
        self.slots.rotate_left(1);
        self.slots
            .back_mut()
            .ok_or(Error::Invalid("empty upload queue"))?
            .upload(destination, source)?;
        Ok(())
    }
}

impl Drop for UploadQueue {
    fn drop(&mut self) {
        drain_stream_on_drop(&self.stream);
    }
}

/// Static per-geometry descriptor for [`PackedGeomTable::upload`].
///
/// Borrows a live [`Accel`] GAS handle so callers cannot forge an unowned
/// `OptixTraversableHandle`.
#[derive(Clone, Copy)]
pub struct BatchedGeomDesc<'a> {
    /// Shared geometry acceleration structure backing this geometry.
    pub gas: &'a Arc<Accel>,
    /// Owning rigid-body index (`0..n_bodies`).
    pub body_id: u32,
    /// Static local translation `[px, py, pz]` relative to `body_id`.
    pub local_pos: [f32; 3],
    /// Static local unit orientation quaternion `[qw, qx, qy, qz]` relative to `body_id`.
    pub local_quat_wxyz: [f32; 4],
    /// Primitive-specific parameters (`sphere: [r,0,0,0]`, `box: [hx,hy,hz,0]`,
    /// `capsule: [r,hl,0,0]`, `plane: [nx,ny,nz,dist]`, `mesh: [sx,sy,sz,0]`).
    pub prim_params: [f32; 4],
    /// Linear base color `[r, g, b]` and roughness `[w]`.
    pub base_color_roughness: [f32; 4],
    /// Hit instance identifier (`0` reserved for miss).
    pub instance_id: u32,
    /// Semantic class identifier (`0` reserved for miss).
    pub semantic_id: u32,
    /// Primitive kind discriminant (`GEOM_KIND_MESH..=GEOM_KIND_PLANE`).
    pub geom_kind: u32,
    /// Metallic factor in `[0.0, 1.0]`.
    pub metallic: f32,
}

/// Device-resident table of validated static geometries paired with retained child [`Accel`] GASes.
pub struct PackedGeomTable {
    id: u64,
    ctx: Arc<DeviceContext>,
    stream: Arc<Stream>,
    n_bodies: u32,
    n_geoms: u32,
    n_tlas_geoms: u32,
    n_planes: u32,
    canonical_sbt_offsets: bool,
    max_sbt_offset: u32,
    d_geoms: DeviceBuffer<u8>,
    d_tlas_geom_indices: Option<DeviceBuffer<u32>>,
    d_tlas_geom_radii: Option<DeviceBuffer<f32>>,
    d_plane_indices: Option<DeviceBuffer<u32>>,
    sbt_entries: Vec<(u32, RawHitGroupSbtData)>,
    children: Arc<[Arc<Accel>]>,
}

impl PackedGeomTable {
    /// Validates and uploads `geoms` (assigning canonical `sbt_offset = geom_idx`) onto `stream`,
    /// retaining every child [`Accel`] GAS for the table's lifetime.
    pub fn upload(
        ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        n_bodies: u32,
        geoms: &[BatchedGeomDesc<'_>],
    ) -> Result<Self> {
        Self::upload_inner(ctx, stream, n_bodies, geoms, None)
    }

    /// Like [`Self::upload`], using explicit `sbt_offsets` (length `== geoms.len()`) for custom
    /// caller-managed pipelines that trace an [`IasArena`].
    pub fn upload_with_sbt_offsets(
        ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        n_bodies: u32,
        geoms: &[BatchedGeomDesc<'_>],
        sbt_offsets: &[u32],
    ) -> Result<Self> {
        if sbt_offsets.len() != geoms.len() {
            return Err(Error::Invalid("sbt_offsets length must match geoms length"));
        }
        Self::upload_inner(ctx, stream, n_bodies, geoms, Some(sbt_offsets))
    }

    fn upload_inner(
        ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        n_bodies: u32,
        geoms: &[BatchedGeomDesc<'_>],
        custom_sbt: Option<&[u32]>,
    ) -> Result<Self> {
        same_ctx(stream, ctx)?;
        if n_bodies == 0 {
            return Err(Error::Invalid("n_bodies must be at least 1"));
        }
        if geoms.is_empty() {
            return Err(Error::Invalid(
                "PackedGeomTable requires at least 1 geometry",
            ));
        }
        let n_geoms = u32::try_from(geoms.len())
            .map_err(|_| Error::Invalid("too many geometries in PackedGeomTable"))?;

        let mut raw_records = Vec::with_capacity(geoms.len());
        let mut sbt_entries = Vec::with_capacity(geoms.len());
        let mut children: Vec<Arc<Accel>> = Vec::new();
        let mut gas_radii: Vec<f32> = Vec::new();
        let mut tlas_geom_indices: Vec<u32> = Vec::new();
        let mut tlas_geom_radii: Vec<f32> = Vec::new();
        let mut plane_indices: Vec<u32> = Vec::new();
        let mut d_aabb = DeviceBuffer::<Aabb>::zeroed(stream, 1)?;
        let mut max_sbt_offset = 0u32;

        for (idx, g) in geoms.iter().enumerate() {
            let geom_idx = idx as u32;
            if !Arc::ptr_eq(g.gas.context(), ctx) {
                return Err(Error::Invalid(
                    "geometry GAS belongs to another OptiX device context",
                ));
            }
            if !same_stream(g.gas.build_stream(), stream) {
                return Err(Error::Invalid(
                    "geometry GAS was built on a different CUDA stream",
                ));
            }
            if g.body_id >= n_bodies {
                return Err(Error::Invalid("geometry body_id exceeds n_bodies"));
            }
            if g.geom_kind > GEOM_KIND_PLANE {
                return Err(Error::Invalid("unrecognized geometry kind discriminant"));
            }
            check_local_pose(g.local_pos, g.local_quat_wxyz)?;

            // Reject nested IASes (`Item::Instances` / `Item::InstancePointers`) and motion GASes
            // (`keys != 1`) unconditionally so `IasArena` never violates single-level instancing
            // or static motion options.
            let gas_sbt = g.gas.validate_leaf_static_gas()?;
            if custom_sbt.is_none() {
                g.gas.validate_sensor_pipeline_gas(g.geom_kind)?;
            }

            let child_slot = if let Some(pos) = children.iter().position(|c| Arc::ptr_eq(c, g.gas))
            {
                pos
            } else {
                let pos = children.len();
                children.push(Arc::clone(g.gas));
                let radius = if g.geom_kind == GEOM_KIND_PLANE {
                    0.0
                } else {
                    // SAFETY: `g.gas` is retained in `children` (and borrowed immutably, so it
                    // cannot be refitted) and `d_aabb` stays alive across the synchronous
                    // `to_host_vec(stream)` readback immediately below.
                    unsafe { g.gas.emit(stream, Emit::Aabbs(&mut d_aabb)) }?;
                    let box_host = d_aabb.to_host_vec(stream)?;
                    aabb_bounding_radius(box_host[0])?
                };
                gas_radii.push(radius);
                pos
            };

            if g.geom_kind == GEOM_KIND_PLANE {
                plane_indices.push(geom_idx);
            } else {
                let local_r = (g.local_pos[0] * g.local_pos[0]
                    + g.local_pos[1] * g.local_pos[1]
                    + g.local_pos[2] * g.local_pos[2])
                    .sqrt();
                let body_r = local_r + gas_radii[child_slot];
                if !body_r.is_finite() {
                    return Err(Error::Invalid("geometry bounding radius overflowed f32"));
                }
                tlas_geom_indices.push(geom_idx);
                tlas_geom_radii.push(body_r);
            }

            let sbt_offset = custom_sbt.map_or(geom_idx, |s| s[idx]);
            if sbt_offset > MAX_OPTIX_INSTANCE_SBT_OFFSET {
                return Err(Error::Invalid(
                    "geometry sbt_offset exceeds OptiX 28-bit instance sbtOffset limit",
                ));
            }
            let last_sbt = sbt_offset.checked_add(gas_sbt - 1).ok_or(Error::Invalid(
                "geometry sbt_offset + GAS SBT records overflows u32",
            ))?;
            max_sbt_offset = max_sbt_offset.max(last_sbt);

            raw_records.push(RawGeomStatic {
                gas_handle: g.gas.handle(),
                body_id: g.body_id,
                sbt_offset,
                local_pos: [g.local_pos[0], g.local_pos[1], g.local_pos[2], 0.0],
                local_quat_wxyz: g.local_quat_wxyz,
                prim_params: g.prim_params,
                base_color_roughness: g.base_color_roughness,
                instance_id: g.instance_id,
                semantic_id: g.semantic_id,
                geom_kind: g.geom_kind,
                metallic: g.metallic,
            });
            sbt_entries.push((
                g.geom_kind,
                RawHitGroupSbtData {
                    geom_idx,
                    geom_kind: g.geom_kind,
                    instance_id: g.instance_id,
                    semantic_id: g.semantic_id,
                    prim_params: g.prim_params,
                },
            ));
        }

        let d_geoms = DeviceBuffer::from_host(stream, bytemuck::cast_slice(&raw_records))?;
        if !d_geoms.cu_deviceptr().is_multiple_of(16) {
            return Err(Error::Invalid(
                "CUDA allocator returned a geometry table below 16-byte alignment",
            ));
        }

        let n_tlas_geoms = u32::try_from(tlas_geom_indices.len())
            .map_err(|_| Error::Invalid("too many finite geometries in PackedGeomTable"))?;
        let n_planes = u32::try_from(plane_indices.len())
            .map_err(|_| Error::Invalid("too many plane geometries in PackedGeomTable"))?;
        let d_tlas_geom_indices = if tlas_geom_indices.is_empty() {
            None
        } else {
            Some(DeviceBuffer::from_host(stream, &tlas_geom_indices)?)
        };
        let d_tlas_geom_radii = if tlas_geom_radii.is_empty() {
            None
        } else {
            Some(DeviceBuffer::from_host(stream, &tlas_geom_radii)?)
        };
        let d_plane_indices = if plane_indices.is_empty() {
            None
        } else {
            Some(DeviceBuffer::from_host(stream, &plane_indices)?)
        };

        Ok(Self {
            id: NEXT_GEOM_TABLE_ID.fetch_add(1, Ordering::Relaxed),
            ctx: Arc::clone(ctx),
            stream: Arc::clone(stream),
            n_bodies,
            n_geoms,
            n_tlas_geoms,
            n_planes,
            canonical_sbt_offsets: custom_sbt.is_none(),
            max_sbt_offset,
            d_geoms,
            d_tlas_geom_indices,
            d_tlas_geom_radii,
            d_plane_indices,
            sbt_entries,
            children: children.into(),
        })
    }

    /// Unique runtime identifier for verifying table pairing across [`IasArena`] and
    /// [`BatchedSensorPipeline`].
    #[inline]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Owning `OptiX` device context.
    #[inline]
    pub fn context(&self) -> &Arc<DeviceContext> {
        &self.ctx
    }

    /// Upload/build CUDA stream shared with all retained child GASes.
    #[inline]
    pub fn stream(&self) -> &Arc<Stream> {
        &self.stream
    }

    /// Number of rigid bodies per environment validated against `body_id`.
    #[inline]
    pub const fn n_bodies(&self) -> u32 {
        self.n_bodies
    }

    /// Number of static geometries per environment (`>= 1`).
    #[inline]
    pub const fn n_geoms(&self) -> u32 {
        self.n_geoms
    }

    /// Number of finite (TLAS-instanced) geometries per environment.
    #[inline]
    pub const fn n_tlas_geoms(&self) -> u32 {
        self.n_tlas_geoms
    }

    /// Number of analytical infinite plane geometries per environment.
    #[inline]
    pub const fn n_planes(&self) -> u32 {
        self.n_planes
    }

    /// Maximum `sbt_offset` referenced by any geometry in this table.
    #[inline]
    pub const fn max_sbt_offset(&self) -> u32 {
        self.max_sbt_offset
    }

    /// Whether `sbt_offset == geom_idx` for every geometry (required by [`BatchedSensorPipeline`]).
    #[inline]
    pub const fn has_canonical_sbt_offsets(&self) -> bool {
        self.canonical_sbt_offsets
    }

    /// Device buffer holding `n_geoms * 96` bytes of static geometry records.
    #[inline]
    pub fn buffer(&self) -> &DeviceBuffer<u8> {
        &self.d_geoms
    }
}

/// Validated, lease-backed device rigid-body pose span covering `n_envs * n_bodies` poses.
#[derive(Clone, Copy, Debug)]
pub struct BatchedPoseInput<'a> {
    raw_a: &'a RawDeviceBuffer,
    raw_b: Option<&'a RawDeviceBuffer>,
    ptr_a: u64,
    ptr_b: u64,
    layout: u32,
    stride_a: u32,
    stride_b: u32,
    n_envs: u32,
    n_bodies: u32,
}

impl<'a> BatchedPoseInput<'a> {
    /// Builds a validated split `xpos` (`>= 3` floats/body) + `xquat` (`>= 4` floats/body) device
    /// pose view from live [`RawDeviceBuffer`] owners.
    #[expect(
        clippy::too_many_arguments,
        reason = "split xpos + xquat buffers, float offsets, float strides, and (n_envs, n_bodies)"
    )]
    pub fn split(
        xpos: &'a RawDeviceBuffer,
        xpos_offset_floats: usize,
        xpos_stride_floats: u32,
        xquat: &'a RawDeviceBuffer,
        xquat_offset_floats: usize,
        xquat_stride_floats: u32,
        n_envs: u32,
        n_bodies: u32,
    ) -> Result<Self> {
        if !same_context(xpos.context(), xquat.context()) {
            return Err(Error::Invalid(
                "split xpos and xquat buffers belong to different CUDA contexts",
            ));
        }
        let records = checked_pose_records(n_envs, n_bodies)?;
        let ptr_a = check_pose_region(xpos, xpos_offset_floats, xpos_stride_floats, 3, records)?;
        let ptr_b = check_pose_region(xquat, xquat_offset_floats, xquat_stride_floats, 4, records)?;
        Ok(Self {
            raw_a: xpos,
            raw_b: Some(xquat),
            ptr_a,
            ptr_b,
            layout: POSE_LAYOUT_SPLIT_TARS,
            stride_a: xpos_stride_floats,
            stride_b: xquat_stride_floats,
            n_envs,
            n_bodies,
        })
    }

    /// Convenience wrapper around [`Self::split`] accepting typed [`DeviceBuffer`]s.
    #[expect(
        clippy::too_many_arguments,
        reason = "split xpos + xquat typed buffers, float offsets, float strides, and (n_envs, n_bodies)"
    )]
    pub fn split_buffers<X, Q>(
        xpos: &'a DeviceBuffer<X>,
        xpos_offset_floats: usize,
        xpos_stride_floats: u32,
        xquat: &'a DeviceBuffer<Q>,
        xquat_offset_floats: usize,
        xquat_stride_floats: u32,
        n_envs: u32,
        n_bodies: u32,
    ) -> Result<Self> {
        Self::split(
            xpos.storage(),
            xpos_offset_floats,
            xpos_stride_floats,
            xquat.storage(),
            xquat_offset_floats,
            xquat_stride_floats,
            n_envs,
            n_bodies,
        )
    }

    /// Builds a validated packed `[px, py, pz, qw, qx, qy, qz, ..]` (`>= 7` floats/body) device
    /// pose view from a live [`RawDeviceBuffer`] owner.
    pub fn packed(
        poses: &'a RawDeviceBuffer,
        offset_floats: usize,
        stride_floats: u32,
        n_envs: u32,
        n_bodies: u32,
    ) -> Result<Self> {
        let records = checked_pose_records(n_envs, n_bodies)?;
        let ptr_a = check_pose_region(poses, offset_floats, stride_floats, 7, records)?;
        Ok(Self {
            raw_a: poses,
            raw_b: None,
            ptr_a,
            ptr_b: 0,
            layout: POSE_LAYOUT_PACKED,
            stride_a: stride_floats,
            stride_b: 0,
            n_envs,
            n_bodies,
        })
    }

    /// Convenience wrapper around [`Self::packed`] accepting a typed [`DeviceBuffer`].
    pub fn packed_buffer<T>(
        poses: &'a DeviceBuffer<T>,
        offset_floats: usize,
        stride_floats: u32,
        n_envs: u32,
        n_bodies: u32,
    ) -> Result<Self> {
        Self::packed(
            poses.storage(),
            offset_floats,
            stride_floats,
            n_envs,
            n_bodies,
        )
    }

    /// Owning CUDA context of the pose allocation(s).
    #[inline]
    pub fn context(&self) -> &Arc<cuda_core::Context> {
        self.raw_a.context()
    }

    /// Number of environments covered by this pose input (`>= 1`).
    #[inline]
    pub const fn n_envs(&self) -> u32 {
        self.n_envs
    }

    /// Number of rigid bodies per environment (`>= 1`).
    #[inline]
    pub const fn n_bodies(&self) -> u32 {
        self.n_bodies
    }

    /// Pose layout discriminant (`POSE_LAYOUT_SPLIT_TARS` or `POSE_LAYOUT_PACKED`).
    #[inline]
    pub const fn layout(&self) -> u32 {
        self.layout
    }

    /// Validated device addresses `(ptr_a, ptr_b)`.
    #[inline]
    pub const fn record_ptrs(&self) -> (u64, u64) {
        (self.ptr_a, self.ptr_b)
    }

    /// Validated `f32` record strides `(stride_a, stride_b)`.
    #[inline]
    pub const fn strides(&self) -> (u32, u32) {
        (self.stride_a, self.stride_b)
    }

    fn aliases_allocation(&self, id: usize) -> bool {
        self.raw_a.allocation_id() == id || self.raw_b.is_some_and(|b| b.allocation_id() == id)
    }
}

fn checked_pose_records(n_envs: u32, n_bodies: u32) -> Result<usize> {
    if n_envs == 0 || n_bodies == 0 {
        return Err(Error::Invalid("n_envs and n_bodies must be at least 1"));
    }
    usize::try_from(n_envs)
        .ok()
        .zip(usize::try_from(n_bodies).ok())
        .and_then(|(e, b)| e.checked_mul(b))
        .ok_or(Error::Invalid("n_envs * n_bodies overflows usize"))
}

fn check_pose_region(
    raw: &RawDeviceBuffer,
    offset_floats: usize,
    stride_floats: u32,
    min_stride: u32,
    records: usize,
) -> Result<u64> {
    if stride_floats < min_stride {
        return Err(Error::Invalid(
            "pose stride is shorter than one pose record",
        ));
    }
    let stride =
        usize::try_from(stride_floats).map_err(|_| Error::Invalid("pose stride overflow"))?;
    let end_floats = records
        .checked_mul(stride)
        .and_then(|n| n.checked_add(offset_floats))
        .ok_or(Error::Invalid("pose span float count overflow"))?;
    let cap_floats = raw.len_bytes() / size_of::<f32>();
    if end_floats > cap_floats {
        return Err(Error::Invalid("pose span exceeds device buffer capacity"));
    }
    let byte_off = offset_floats
        .checked_mul(size_of::<f32>())
        .and_then(|b| u64::try_from(b).ok())
        .ok_or(Error::Invalid("pose byte offset overflow"))?;
    let start = raw
        .cu_deviceptr()
        .checked_add(byte_off)
        .ok_or(Error::Invalid("pose device pointer overflow"))?;
    if start == 0 || !start.is_multiple_of(DEVICE_POSE_ALIGNMENT) {
        return Err(Error::Invalid(
            "pose start address is null or not 4-byte aligned",
        ));
    }
    Ok(start)
}

/// Safe, contract-checked CUDA launcher for the embedded `pack_optix_instances` and
/// `accum_env_cell_bounds` PTX kernels.
pub struct InstancePackKernel {
    ctx: Arc<DeviceContext>,
    module: Arc<CudaModule>,
    func_bounds: CudaFunction,
    func_pack: CudaFunction,
}

impl InstancePackKernel {
    /// Loads the embedded `pack_optix_instances` and `accum_env_cell_bounds` PTX kernels onto
    /// `ctx.cuda()`.
    pub fn new(ctx: &Arc<DeviceContext>) -> Result<Self> {
        let module = ctx.cuda().load_module_from_ptx_src(PACK_INSTANCES_PTX)?;
        let func_bounds = module.load_function("accum_env_cell_bounds")?;
        let func_pack = module.load_function("pack_optix_instances")?;
        Ok(Self {
            ctx: Arc::clone(ctx),
            module,
            func_bounds,
            func_pack,
        })
    }

    /// Owning `OptiX` device context.
    #[inline]
    pub fn context(&self) -> &Arc<DeviceContext> {
        &self.ctx
    }

    /// Packs `poses.n_envs() * geoms.n_tlas_geoms()` 80-byte `OptixInstance` records directly into
    /// `instances_out` on `stream` (`0 B` D2H), optionally computing dynamic 3D cell bounds in
    /// `cell_params` when `grid.0 * grid.1 * grid.2 > 1`, and flagging any invalid environment pose
    /// in `env_status`.
    #[expect(
        clippy::too_many_arguments,
        reason = "stream, geom table, poses, instance buffer, optional cell params, layout params, and status buffer"
    )]
    pub fn pack_instances(
        &self,
        stream: &Stream,
        geoms: &PackedGeomTable,
        poses: BatchedPoseInput<'_>,
        instances_out: &mut DeviceBuffer<u8>,
        cell_params: Option<&mut DeviceBuffer<u32>>,
        envs_per_tlas: u32,
        layers_per_cell: u32,
        grid: (u32, u32, u32),
        env_status: &mut DeviceBuffer<u32>,
    ) -> Result<()> {
        same_ctx(stream, &self.ctx)?;
        if !Arc::ptr_eq(geoms.context(), &self.ctx) {
            return Err(Error::Invalid(
                "PackedGeomTable belongs to another OptiX device context",
            ));
        }
        if !same_context(poses.context(), self.ctx.cuda())
            || !same_context(instances_out.context(), self.ctx.cuda())
            || !same_context(env_status.context(), self.ctx.cuda())
        {
            return Err(Error::Invalid(
                "pose, instance, or status buffer belongs to another CUDA context",
            ));
        }
        if poses.n_bodies() != geoms.n_bodies() {
            return Err(Error::Invalid(
                "pose n_bodies does not match PackedGeomTable",
            ));
        }
        if layers_per_cell == 0 || grid.0 == 0 || grid.1 == 0 || grid.2 == 0 {
            return Err(Error::Invalid(
                "layers_per_cell and grid dimensions must be >= 1",
            ));
        }

        let n_envs = poses.n_envs();
        let n_bodies = poses.n_bodies();
        let n_tlas_geoms = geoms.n_tlas_geoms();
        if n_tlas_geoms == 0 {
            return Ok(());
        }
        let (Some(d_tlas_indices), Some(d_tlas_radii)) = (
            geoms.d_tlas_geom_indices.as_ref(),
            geoms.d_tlas_geom_radii.as_ref(),
        ) else {
            return Err(Error::Invalid("missing TLAS geom index/radius tables"));
        };

        let total_instances = u64::from(n_envs) * u64::from(n_tlas_geoms);
        let required_inst_bytes = usize::try_from(total_instances)
            .ok()
            .and_then(|n| n.checked_mul(OPTIX_INSTANCE_BYTES))
            .ok_or(Error::Invalid("OptixInstance byte count overflow"))?;
        if instances_out.len() < required_inst_bytes {
            return Err(Error::Invalid(
                "instances_out buffer is smaller than n_envs * n_tlas_geoms * 80 bytes",
            ));
        }
        if !instances_out
            .cu_deviceptr()
            .is_multiple_of(u64::from(sys::OPTIX_INSTANCE_BYTE_ALIGNMENT))
        {
            return Err(Error::Invalid(
                "instances_out buffer is below OPTIX_INSTANCE_BYTE_ALIGNMENT (16 B)",
            ));
        }
        if env_status.len() < n_envs as usize {
            return Err(Error::Invalid("env_status buffer is shorter than n_envs"));
        }

        let use_grid = grid.0 > 1 || grid.1 > 1 || grid.2 > 1;
        let mut cell_params = match (use_grid, cell_params) {
            (true, Some(cp)) => {
                if !same_context(cp.context(), self.ctx.cuda()) {
                    return Err(Error::Invalid(
                        "cell_params buffer belongs to another CUDA context",
                    ));
                }
                if cp.len() < 4 || !cp.cu_deviceptr().is_multiple_of(16) {
                    return Err(Error::Invalid(
                        "cell_params buffer must hold at least 4 u32 words and be 16-byte aligned",
                    ));
                }
                Some(cp)
            }
            (true, None) => {
                return Err(Error::Invalid(
                    "multi-cell spatial grid requires cell_params device buffer",
                ));
            }
            (false, _) => None,
        };

        let out_id = instances_out.storage().allocation_id();
        let status_id = env_status.storage().allocation_id();
        let geoms_id = geoms.d_geoms.storage().allocation_id();
        let idx_id = d_tlas_indices.storage().allocation_id();
        let rad_id = d_tlas_radii.storage().allocation_id();
        let cell_id = cell_params.as_ref().map(|c| c.storage().allocation_id());
        if out_id == status_id
            || out_id == geoms_id
            || status_id == geoms_id
            || out_id == idx_id
            || out_id == rad_id
            || status_id == idx_id
            || status_id == rad_id
            || cell_id.is_some_and(|cid| {
                cid == out_id
                    || cid == status_id
                    || cid == geoms_id
                    || cid == idx_id
                    || cid == rad_id
                    || poses.aliases_allocation(cid)
            })
            || poses.aliases_allocation(out_id)
            || poses.aliases_allocation(status_id)
        {
            return Err(Error::Invalid(
                "output, cell_params, or status buffer aliases another buffer in pack_instances",
            ));
        }

        let grid_x = n_tlas_geoms.div_ceil(PACK_BLOCK_THREADS);
        let grid_y = n_envs.min(MAX_CUDA_GRID_Y);

        let mut cell_params_ptr = cell_params.as_ref().map_or(0u64, |c| c.cu_deviceptr());
        let mut instances_out_ptr = instances_out.cu_deviceptr();
        let mut geoms_ptr = geoms.d_geoms.cu_deviceptr();
        let mut tlas_idx_ptr = d_tlas_indices.cu_deviceptr();
        let mut tlas_rad_ptr = d_tlas_radii.cu_deviceptr();
        let mut pose_ptr_a = poses.ptr_a;
        let mut pose_ptr_b = poses.ptr_b;
        let mut pose_layout = poses.layout;
        let mut pose_stride_a = poses.stride_a;
        let mut pose_stride_b = poses.stride_b;
        let mut n_envs_arg = n_envs;
        let mut n_bodies_arg = n_bodies;
        let mut n_tlas_geoms_arg = n_tlas_geoms;
        let mut envs_per_tlas_arg = envs_per_tlas;
        let mut layers_per_cell_arg = layers_per_cell;
        let mut gx_arg = grid.0;
        let mut gy_arg = grid.1;
        let mut gz_arg = grid.2;
        let mut env_status_ptr = env_status.cu_deviceptr();

        let module = &self.module;
        if let Some(cp) = cell_params.as_deref_mut() {
            cp.zero_async(stream)?;
            let leases = [
                Some((poses.raw_a, Access::Read)),
                poses.raw_b.map(|b| (b, Access::Read)),
                Some((geoms.d_geoms.storage(), Access::Read)),
                Some((d_tlas_indices.storage(), Access::Read)),
                Some((d_tlas_radii.storage(), Access::Read)),
                Some((cp.storage(), Access::Write)),
            ];
            enqueue_leased_stack_with_retention(
                stream,
                leases,
                |s| retain_until_complete(Arc::clone(module), s),
                || {
                    let mut bounds_params: [*mut c_void; 12] = [
                        (&raw mut cell_params_ptr).cast::<c_void>(),
                        (&raw mut geoms_ptr).cast::<c_void>(),
                        (&raw mut tlas_idx_ptr).cast::<c_void>(),
                        (&raw mut tlas_rad_ptr).cast::<c_void>(),
                        (&raw mut pose_ptr_a).cast::<c_void>(),
                        (&raw mut pose_ptr_b).cast::<c_void>(),
                        (&raw mut pose_layout).cast::<c_void>(),
                        (&raw mut pose_stride_a).cast::<c_void>(),
                        (&raw mut pose_stride_b).cast::<c_void>(),
                        (&raw mut n_envs_arg).cast::<c_void>(),
                        (&raw mut n_bodies_arg).cast::<c_void>(),
                        (&raw mut n_tlas_geoms_arg).cast::<c_void>(),
                    ];
                    // SAFETY: `accum_env_cell_bounds` takes exact `(u64*6, u32*6)` args matching
                    // `bounds_params`; all buffers hold active completion leases on `stream` and
                    // `self.module` is retained until completion.
                    unsafe {
                        launch_kernel_on_stream(
                            &self.func_bounds,
                            (grid_x, grid_y, 1),
                            (PACK_BLOCK_THREADS, 1, 1),
                            0,
                            stream,
                            &mut bounds_params,
                        )
                    }?;
                    Ok(())
                },
            )?;
        }

        let cell_raw = cell_params.as_ref().map(|c| (c.storage(), Access::Read));
        let leases = [
            Some((poses.raw_a, Access::Read)),
            poses.raw_b.map(|b| (b, Access::Read)),
            Some((geoms.d_geoms.storage(), Access::Read)),
            Some((d_tlas_indices.storage(), Access::Read)),
            cell_raw,
            Some((instances_out.storage(), Access::Write)),
            Some((env_status.storage(), Access::Write)),
        ];

        enqueue_leased_stack_with_retention(
            stream,
            leases,
            |s| retain_until_complete(Arc::clone(module), s),
            || {
                let mut kernel_params: [*mut c_void; 18] = [
                    (&raw mut instances_out_ptr).cast::<c_void>(),
                    (&raw mut geoms_ptr).cast::<c_void>(),
                    (&raw mut tlas_idx_ptr).cast::<c_void>(),
                    (&raw mut cell_params_ptr).cast::<c_void>(),
                    (&raw mut pose_ptr_a).cast::<c_void>(),
                    (&raw mut pose_ptr_b).cast::<c_void>(),
                    (&raw mut pose_layout).cast::<c_void>(),
                    (&raw mut pose_stride_a).cast::<c_void>(),
                    (&raw mut pose_stride_b).cast::<c_void>(),
                    (&raw mut n_envs_arg).cast::<c_void>(),
                    (&raw mut n_bodies_arg).cast::<c_void>(),
                    (&raw mut n_tlas_geoms_arg).cast::<c_void>(),
                    (&raw mut envs_per_tlas_arg).cast::<c_void>(),
                    (&raw mut layers_per_cell_arg).cast::<c_void>(),
                    (&raw mut gx_arg).cast::<c_void>(),
                    (&raw mut gy_arg).cast::<c_void>(),
                    (&raw mut gz_arg).cast::<c_void>(),
                    (&raw mut env_status_ptr).cast::<c_void>(),
                ];
                // SAFETY: `pack_optix_instances` takes exact `(u64*6, u32*11, u64)` arguments
                // matching `kernel_params`; every buffer's context, alignment, non-aliasing, and
                // byte capacity were verified above, every `g.body_id < n_bodies` and
                // `tlas_geom_indices[s] < n_geoms` was verified at `PackedGeomTable::upload`, all
                // allocations hold active completion leases on `stream`, and `self.module` is
                // retained until `stream` completes.
                unsafe {
                    launch_kernel_on_stream(
                        &self.func_pack,
                        (grid_x, grid_y, 1),
                        (PACK_BLOCK_THREADS, 1, 1),
                        0,
                        stream,
                        &mut kernel_params,
                    )
                }?;
                Ok(())
            },
        )
    }
}

/// Persistent multi-environment uncompacted TLAS arena supporting zero-allocation per-step refits
/// (`OPTIX_BUILD_OPERATION_UPDATE`).
///
/// Queries the device's `visibility_mask_bits` and `max_instances_per_ias` at creation so up to
/// `max_instances_per_ias / n_tlas_geoms` environments share **one single TLAS** via a 3D spatial
/// grid combined with hardware visibility-mask layers (zero hardcoded environment limits).
/// Scenes with only analytical infinite planes (`n_tlas_geoms == 0`) allocate no TLAS storage.
pub struct IasArena {
    /// Drop first so in-flight handle-table uploads drain before IAS/instance allocations drop.
    uploads: UploadQueue,
    ctx: Arc<DeviceContext>,
    stream: Arc<Stream>,
    geoms_id: u64,
    n_envs: u32,
    n_geoms: u32,
    n_tlas_geoms: u32,
    envs_per_tlas: u32,
    layers_per_cell: u32,
    cell_grid: (u32, u32, u32),
    max_sbt_offset: u32,
    allow_update: bool,
    build_flags: u32,
    motion: sys::OptixMotionOptions,
    slot_bytes: usize,
    min_output_bytes: usize,
    temp_build_bytes: usize,
    temp_update_bytes: usize,
    d_instances: Option<DeviceBuffer<u8>>,
    d_ias_arena: Option<DeviceBuffer<u8>>,
    d_ias_handles: Option<DeviceBuffer<u64>>,
    d_cell_params: Option<DeviceBuffer<u32>>,
    ias_temp: CudaScratch,
    handles: Vec<u64>,
    instances_packed: bool,
    ready: bool,
    build_count: u64,
    update_count: u64,
    _children: Arc<[Arc<Accel>]>,
}

impl IasArena {
    /// Pre-allocates the contiguous `OptixInstance` array, 128-byte-aligned TLAS slot arena,
    /// reusable 128-byte-aligned scratch workspace, optional 16-byte dynamic cell-bounds record,
    /// and device handle table for `(n_envs, geoms, opts)`.
    ///
    /// Rejects `opts.compact` (arena slots require uncompacted fixed-stride storage).
    pub fn new(
        ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        n_envs: u32,
        geoms: &PackedGeomTable,
        opts: BuildOptions,
    ) -> Result<Self> {
        same_ctx(stream, ctx)?;
        if !Arc::ptr_eq(geoms.context(), ctx) {
            return Err(Error::Invalid(
                "PackedGeomTable belongs to another OptiX device context",
            ));
        }
        if !same_stream(geoms.stream(), stream) {
            return Err(Error::Invalid(
                "PackedGeomTable was uploaded on a different stream than IasArena",
            ));
        }
        if n_envs == 0 {
            return Err(Error::Invalid("IasArena requires n_envs >= 1"));
        }
        if opts.compact {
            return Err(Error::Invalid(
                "IasArena requires uncompacted BuildOptions (compact: false)",
            ));
        }
        if opts.motion_keys != 1 {
            return Err(Error::Invalid(
                "IasArena requires static instances (motion_keys: 1)",
            ));
        }

        let vis_bits = ctx.visibility_mask_bits()?;
        if vis_bits == 0 {
            return Err(Error::Invalid(
                "OptiX device reported 0 visibility mask bits",
            ));
        }
        // Use pure hardware visibility-mask isolation (zero spatial shift) when all envs fit in
        // one cell. Above that, give every env its own disjoint 3D cell (`layers_per_cell = 1`) —
        // measured 13.6% faster end-to-end at 16,384 envs (TLAS refit drops from ~1.9 ms to <0.1 ms)
        // because BVH leaves never overlap across environments.
        let vis_max = vis_bits.min(31);
        let layers_per_cell = if n_envs <= vis_max { vis_max } else { 1 };
        let n_geoms = geoms.n_geoms();
        let n_tlas_geoms = geoms.n_tlas_geoms();

        if n_tlas_geoms == 0 {
            return Ok(Self {
                uploads: UploadQueue::new(stream, &[])?,
                ctx: Arc::clone(ctx),
                stream: Arc::clone(stream),
                geoms_id: geoms.id(),
                n_envs,
                n_geoms,
                n_tlas_geoms: 0,
                envs_per_tlas: n_envs,
                layers_per_cell,
                cell_grid: (1, 1, 1),
                max_sbt_offset: geoms.max_sbt_offset(),
                allow_update: opts.allow_update,
                build_flags: opts.flags(),
                motion: sys::OptixMotionOptions::default(),
                slot_bytes: 0,
                min_output_bytes: 0,
                temp_build_bytes: 0,
                temp_update_bytes: 0,
                d_instances: None,
                d_ias_arena: None,
                d_ias_handles: None,
                d_cell_params: None,
                ias_temp: CudaScratch::new(stream),
                handles: Vec::new(),
                instances_packed: true,
                ready: true,
                build_count: 0,
                update_count: 0,
                _children: Arc::clone(&geoms.children),
            });
        }

        let max_insts_per_ias = ctx.max_instances_per_ias()?;
        if max_insts_per_ias == 0 {
            return Err(Error::Invalid(
                "OptiX device reported max_instances_per_ias == 0",
            ));
        }
        let max_envs_raw = max_insts_per_ias / n_tlas_geoms;
        if max_envs_raw == 0 {
            return Err(Error::Invalid(
                "single environment geometry count exceeds OptiX max_instances_per_ias",
            ));
        }
        let max_envs_aligned = if max_envs_raw >= layers_per_cell {
            (max_envs_raw / layers_per_cell) * layers_per_cell
        } else {
            max_envs_raw
        };
        let envs_per_tlas = n_envs.min(max_envs_aligned);
        let n_groups = n_envs.div_ceil(envs_per_tlas);
        let n_cells = envs_per_tlas.div_ceil(layers_per_cell);
        let cell_grid = compute_cell_grid_3d(n_cells);

        let total_instances = usize::try_from(n_envs)
            .ok()
            .and_then(|e| {
                usize::try_from(n_tlas_geoms)
                    .ok()
                    .and_then(|g| e.checked_mul(g))
            })
            .ok_or(Error::Invalid("n_envs * n_tlas_geoms overflows usize"))?;
        let inst_bytes = total_instances
            .checked_mul(OPTIX_INSTANCE_BYTES)
            .ok_or(Error::Invalid("OptixInstance buffer byte size overflow"))?;

        let d_instances = DeviceBuffer::<u8>::zeroed(stream, inst_bytes)?;
        if !d_instances
            .cu_deviceptr()
            .is_multiple_of(u64::from(sys::OPTIX_INSTANCE_BYTE_ALIGNMENT))
        {
            return Err(Error::Invalid(
                "CUDA allocator returned instance buffer below 16-byte alignment",
            ));
        }

        let max_group_insts = envs_per_tlas
            .checked_mul(n_tlas_geoms)
            .ok_or(Error::Invalid("envs_per_tlas * n_tlas_geoms overflows u32"))?;

        let sizes = Accel::instance_sizes(ctx, &d_instances, max_group_insts, opts)?;
        let accel_align = sys::OPTIX_ACCEL_BUFFER_BYTE_ALIGNMENT as usize;
        let slot_bytes = align_up_usize(sizes.output.max(1), accel_align)
            .ok_or(Error::Invalid("TLAS slot_bytes overflow"))?;
        let arena_bytes = (n_groups as usize)
            .checked_mul(slot_bytes)
            .ok_or(Error::Invalid("TLAS arena_bytes overflow"))?;

        let d_ias_arena = DeviceBuffer::<u8>::zeroed(stream, arena_bytes)?;
        if !d_ias_arena
            .cu_deviceptr()
            .is_multiple_of(u64::from(sys::OPTIX_ACCEL_BUFFER_BYTE_ALIGNMENT))
        {
            return Err(Error::Invalid(
                "CUDA allocator returned IAS arena below OPTIX_ACCEL_BUFFER_BYTE_ALIGNMENT (128 B)",
            ));
        }

        let mut ias_temp = CudaScratch::new(stream);
        let peak_temp = sizes.temp.max(sizes.temp_update).max(1);
        ias_temp
            .reserve_aligned(stream, peak_temp, accel_align, opts.budget)
            .map_err(map_scratch_err)?;

        let d_ias_handles = DeviceBuffer::<u64>::zeroed(stream, n_groups as usize)?;
        let uploads = UploadQueue::new(stream, &[d_ias_handles.num_bytes()])?;
        let d_cell_params = if n_cells > 1 {
            let cp = DeviceBuffer::<u32>::zeroed(stream, 4)?;
            if !cp.cu_deviceptr().is_multiple_of(16) {
                return Err(Error::Invalid(
                    "CUDA allocator returned EnvCellParams below 16-byte alignment",
                ));
            }
            Some(cp)
        } else {
            None
        };

        Ok(Self {
            uploads,
            ctx: Arc::clone(ctx),
            stream: Arc::clone(stream),
            geoms_id: geoms.id(),
            n_envs,
            n_geoms,
            n_tlas_geoms,
            envs_per_tlas,
            layers_per_cell,
            cell_grid,
            max_sbt_offset: geoms.max_sbt_offset(),
            allow_update: opts.allow_update,
            build_flags: opts.flags(),
            motion: sys::OptixMotionOptions::default(),
            slot_bytes,
            min_output_bytes: sizes.output,
            temp_build_bytes: sizes.temp.max(1),
            temp_update_bytes: sizes.temp_update.max(1),
            d_instances: Some(d_instances),
            d_ias_arena: Some(d_ias_arena),
            d_ias_handles: Some(d_ias_handles),
            d_cell_params,
            ias_temp,
            handles: vec![0; n_groups as usize],
            instances_packed: false,
            ready: false,
            build_count: 0,
            update_count: 0,
            _children: Arc::clone(&geoms.children),
        })
    }

    /// Packs `OptixInstance` records from `poses` into the arena's instance buffer and executes a
    /// full `OPTIX_BUILD_OPERATION_BUILD` (first step, after failure, or when `force_rebuild`) or
    /// in-place `OPTIX_BUILD_OPERATION_UPDATE` across the TLAS slot(s) on `stream`.
    pub fn pack_and_build(
        &mut self,
        packer: &InstancePackKernel,
        stream: &Stream,
        geoms: &PackedGeomTable,
        poses: BatchedPoseInput<'_>,
        env_status: &mut DeviceBuffer<u32>,
        force_rebuild: bool,
    ) -> Result<()> {
        if !same_stream(stream, &self.stream) {
            return Err(Error::Invalid(
                "IasArena used on a different stream than it was created for",
            ));
        }
        if geoms.id() != self.geoms_id {
            return Err(Error::Invalid(
                "PackedGeomTable does not match the table this IasArena was sized for",
            ));
        }
        if poses.n_envs() != self.n_envs {
            return Err(Error::Invalid("pose n_envs does not match IasArena n_envs"));
        }
        if self.n_tlas_geoms == 0 {
            self.ready = true;
            return Ok(());
        }
        let d_instances = self
            .d_instances
            .as_mut()
            .ok_or(Error::Invalid("IasArena missing instance buffer"))?;
        packer.pack_instances(
            stream,
            geoms,
            poses,
            d_instances,
            self.d_cell_params.as_mut(),
            self.envs_per_tlas,
            self.layers_per_cell,
            self.cell_grid,
            env_status,
        )?;
        self.instances_packed = true;
        self.build_or_update_packed(stream, force_rebuild)
    }

    /// Rebuilds or updates all TLAS slots from the most recently packed `OptixInstance` array on
    /// `stream`.
    pub fn build_or_update_packed(&mut self, stream: &Stream, force_rebuild: bool) -> Result<()> {
        if !same_stream(stream, &self.stream) {
            return Err(Error::Invalid(
                "IasArena used on a different stream than it was created for",
            ));
        }
        if self.n_tlas_geoms == 0 {
            self.ready = true;
            return Ok(());
        }
        if !self.instances_packed {
            return Err(Error::Invalid(
                "IasArena instances have not been packed yet (call pack_and_build first)",
            ));
        }

        let (Some(d_instances), Some(d_ias_arena), Some(d_ias_handles)) = (
            self.d_instances.as_ref(),
            self.d_ias_arena.as_ref(),
            self.d_ias_handles.as_ref(),
        ) else {
            return Err(Error::Invalid("IasArena missing TLAS buffers"));
        };

        let do_update = self.ready && self.allow_update && !force_rebuild;
        let operation = if do_update {
            sys::OptixBuildOperation_OPTIX_BUILD_OPERATION_UPDATE
        } else {
            sys::OptixBuildOperation_OPTIX_BUILD_OPERATION_BUILD
        };
        let temp_needed = if do_update {
            self.temp_update_bytes
        } else {
            self.temp_build_bytes
        };
        let accel_align = sys::OPTIX_ACCEL_BUFFER_BYTE_ALIGNMENT as usize;
        let (temp_ptr, temp_cap) = self
            .ias_temp
            .reserve_aligned(stream, temp_needed, accel_align, None)
            .map_err(map_scratch_err)?;
        if temp_cap < temp_needed
            || temp_ptr == 0
            || !temp_ptr.is_multiple_of(u64::from(sys::OPTIX_ACCEL_BUFFER_BYTE_ALIGNMENT))
        {
            return Err(Error::Invalid(
                "IAS temp scratch failed alignment or capacity invariant",
            ));
        }

        let accel_opts = sys::OptixAccelBuildOptions {
            buildFlags: self.build_flags,
            operation,
            motionOptions: self.motion,
        };
        let call_name = if do_update {
            "optixAccelBuild(IasArena update)"
        } else {
            "optixAccelBuild(IasArena build)"
        };

        let inst_env_bytes = (self.n_tlas_geoms as usize)
            .checked_mul(OPTIX_INSTANCE_BYTES)
            .ok_or(Error::Invalid("per-env instance byte stride overflow"))?;
        if self.slot_bytes < self.min_output_bytes || !self.slot_bytes.is_multiple_of(accel_align) {
            return Err(Error::Invalid(
                "TLAS slot_bytes failed OptiX output size or 128-B alignment invariant",
            ));
        }

        // Invalidate readiness before the first slot mutation so any partial build or failed table
        // upload forces a full rebuild and unconditional table upload on the next attempt.
        let mut changed = !std::mem::take(&mut self.ready);

        let inst_base = d_instances.cu_deviceptr();
        let inst_total = d_instances.len();
        let arena_base = d_ias_arena.cu_deviceptr();
        let arena_total = d_ias_arena.len();
        let slot_bytes = self.slot_bytes;
        let n_envs = self.n_envs as usize;
        let envs_per_tlas = self.envs_per_tlas as usize;
        let n_tlas_geoms = self.n_tlas_geoms;
        let ctx = &self.ctx;
        let handles = &mut self.handles;

        let children = &self._children;
        let leases = [
            Some((d_instances.storage(), Access::Read)),
            Some((d_ias_arena.storage(), Access::Write)),
        ];

        enqueue_leased_stack_with_retention(
            stream,
            leases,
            |s| retain_until_complete(Arc::clone(children), s),
            || {
                for (group_idx, previous) in handles.iter_mut().enumerate() {
                    let env_start = group_idx
                        .checked_mul(envs_per_tlas)
                        .ok_or(Error::Invalid("group env_start overflow"))?;
                    let group_envs = n_envs
                        .checked_sub(env_start)
                        .ok_or(Error::Invalid("group env_start exceeds n_envs"))?
                        .min(envs_per_tlas);
                    let group_insts = u32::try_from(group_envs)
                        .ok()
                        .and_then(|e| e.checked_mul(n_tlas_geoms))
                        .ok_or(Error::Invalid("group instance count overflows u32"))?;
                    let group_inst_bytes = group_envs
                        .checked_mul(inst_env_bytes)
                        .ok_or(Error::Invalid("group instance byte size overflow"))?;
                    let inst_off = env_start
                        .checked_mul(inst_env_bytes)
                        .ok_or(Error::Invalid("group instance offset overflow"))?;
                    if inst_off
                        .checked_add(group_inst_bytes)
                        .is_none_or(|end| end > inst_total)
                    {
                        return Err(Error::Invalid("group instance slice exceeds d_instances"));
                    }
                    let out_off = group_idx
                        .checked_mul(slot_bytes)
                        .ok_or(Error::Invalid("group IAS slot offset overflow"))?;
                    if out_off
                        .checked_add(slot_bytes)
                        .is_none_or(|end| end > arena_total)
                    {
                        return Err(Error::Invalid("group IAS slot exceeds d_ias_arena"));
                    }

                    let env_inst_ptr = inst_base + inst_off as u64;
                    let env_out_ptr = arena_base + out_off as u64;
                    if !env_inst_ptr.is_multiple_of(u64::from(sys::OPTIX_INSTANCE_BYTE_ALIGNMENT))
                        || !env_out_ptr
                            .is_multiple_of(u64::from(sys::OPTIX_ACCEL_BUFFER_BYTE_ALIGNMENT))
                    {
                        return Err(Error::Invalid(
                            "group instance or IAS slot pointer violated alignment",
                        ));
                    }

                    let inputs = [instance_array_input(
                        sys::OptixBuildInputType_OPTIX_BUILD_INPUT_TYPE_INSTANCES,
                        env_inst_ptr,
                        group_insts,
                    )];
                    let prev_handle = if do_update { *previous } else { 0 };
                    // SAFETY: `env_inst_ptr` addresses `group_insts` 16-byte-aligned `OptixInstance`
                    // records populated on `stream` from validated child GAS handles kept alive in
                    // `self._children`, isolated per environment via 3D spatial cells and hardware
                    // `visibilityMask`; `temp_ptr` and `env_out_ptr` are 128-byte-aligned ranges
                    // meeting `optixAccelComputeMemoryUsage` sizes, and both device buffers hold
                    // active completion leases on `stream`.
                    let handle = unsafe {
                        accel_build(
                            ctx,
                            stream,
                            BuildCall {
                                call: call_name,
                                opts: &accel_opts,
                                inputs: &inputs,
                                temp: (temp_ptr, temp_cap),
                                out: (env_out_ptr, slot_bytes),
                                emit: None,
                                handle: prev_handle,
                            },
                        )
                    }?;
                    changed |= handle != *previous;
                    *previous = handle;
                }
                Ok(())
            },
        )?;

        if changed {
            self.uploads.upload_async(d_ias_handles, &self.handles)?;
        }
        self.ready = true;
        if do_update {
            self.update_count = self.update_count.saturating_add(1);
        } else {
            self.build_count = self.build_count.saturating_add(1);
        }
        Ok(())
    }

    /// Owning `OptiX` device context.
    #[inline]
    pub fn context(&self) -> &Arc<DeviceContext> {
        &self.ctx
    }

    /// Bound CUDA stream.
    #[inline]
    pub fn stream(&self) -> &Arc<Stream> {
        &self.stream
    }

    /// ID of the [`PackedGeomTable`] this arena was created for.
    #[inline]
    pub const fn geoms_id(&self) -> u64 {
        self.geoms_id
    }

    /// Number of environments (`>= 1`).
    #[inline]
    pub const fn n_envs(&self) -> u32 {
        self.n_envs
    }

    /// Total geometries per environment (finite + analytical planes).
    #[inline]
    pub const fn n_geoms(&self) -> u32 {
        self.n_geoms
    }

    /// Finite TLAS-instanced geometries per environment.
    #[inline]
    pub const fn n_tlas_geoms(&self) -> u32 {
        self.n_tlas_geoms
    }

    /// Maximum environments packed into one TLAS group (derived from device `max_instances_per_ias`).
    #[inline]
    pub const fn envs_per_tlas(&self) -> u32 {
        self.envs_per_tlas
    }

    /// Hardware visibility-mask layers packed per 3D spatial cell.
    #[inline]
    pub const fn layers_per_cell(&self) -> u32 {
        self.layers_per_cell
    }

    /// 3D spatial cell grid dimensions `(grid_x, grid_y, grid_z)`.
    #[inline]
    pub const fn cell_grid(&self) -> (u32, u32, u32) {
        self.cell_grid
    }

    /// Maximum SBT offset referenced by any instance in this arena.
    #[inline]
    pub const fn max_sbt_offset(&self) -> u32 {
        self.max_sbt_offset
    }

    /// 128-byte-aligned byte stride between TLAS slots.
    #[inline]
    pub const fn slot_bytes(&self) -> usize {
        self.slot_bytes
    }

    /// Whether a complete TLAS build sweep and handle-table upload have succeeded.
    #[inline]
    pub const fn is_ready(&self) -> bool {
        self.ready
    }

    /// Total `OPTIX_BUILD_OPERATION_BUILD` sweeps completed.
    #[inline]
    pub const fn build_count(&self) -> u64 {
        self.build_count
    }

    /// Total `OPTIX_BUILD_OPERATION_UPDATE` sweeps completed.
    #[inline]
    pub const fn update_count(&self) -> u64 {
        self.update_count
    }

    /// Number of TLAS slots (`1` for typical scenes; `ceil(n_envs / envs_per_tlas)` when exceeding
    /// hardware `max_instances_per_ias`; `0` for plane-only scenes).
    #[inline]
    pub const fn n_groups(&self) -> usize {
        self.handles.len()
    }

    /// Device table of `n_groups()` `OptixTraversableHandle`s (present when `n_tlas_geoms > 0`).
    #[inline]
    pub fn handles_buffer(&self) -> Option<&DeviceBuffer<u64>> {
        self.d_ias_handles.as_ref()
    }

    /// Host mirror of the most recently built `OptixTraversableHandle`s.
    #[inline]
    pub fn host_handles(&self) -> &[u64] {
        &self.handles
    }
}

/// Scene lighting and on-device visual domain-randomization parameters for
/// [`BatchedSensorPipeline`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SceneLightDrDesc {
    /// Deterministic PRNG seed.
    pub dr_seed: u64,
    /// `[light_dir.x, light_dir.y, light_dir.z, dr_enabled ? 1.0 : 0.0]`.
    pub light_dir_and_dr_enabled: [f32; 4],
    /// `[light_color.r, light_color.g, light_color.b, albedo_jitter]`.
    pub light_color_and_albedo_jitter: [f32; 4],
    /// `[ambient.r, ambient.g, ambient.b, roughness_jitter]`.
    pub light_ambient_and_rough_jitter: [f32; 4],
    /// `[light_intensity_min, light_intensity_max, ambient_min, ambient_max]`.
    pub dr_light_ranges: [f32; 4],
    /// `[light_dir_jitter_rad, camera_pos_jitter_m, camera_rot_jitter_rad, fov_jitter_rad]`.
    pub dr_cam_and_noise: [f32; 4],
    /// `[depth_noise_std_m, 0.0, 0.0, 0.0]`.
    pub dr_extra: [f32; 4],
}

/// Scalar camera dispatch parameters for [`BatchedSensorPipeline::launch_camera`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraLaunchDesc {
    /// Mounted rigid-body index (`0..n_bodies`).
    pub mount_body: u32,
    /// Per-environment camera width in pixels (`>= 1`).
    pub width: u32,
    /// Per-environment camera height in pixels (`>= 1`).
    pub height: u32,
    /// Tile grid column count (`>= 1`).
    pub tile_cols: u32,
    /// 64-bit episode counter salt for deterministic `VisualDrConfig` randomization.
    pub episode_id: u64,
    /// Camera mount local translation `[px, py, pz]`.
    pub sensor_local_pos: [f32; 3],
    /// Camera mount local unit quaternion `[qw, qx, qy, qz]`.
    pub sensor_local_quat_wxyz: [f32; 4],
    /// Vertical field of view in radians.
    pub fov_y_rad: f32,
    /// Near clip distance in metres.
    pub near: f32,
    /// Far clip distance in metres.
    pub far: f32,
    /// Aspect ratio (`width / height`).
    pub aspect: f32,
    /// Enable 1-spp GGX PBR + hard shadow + procedural sky IBL (`RENDER_FLAG_PBR_MODE`).
    pub pbr_mode: bool,
    /// Enable `OptiX` 9 SER reordering when `pbr_mode` is `true` (`RENDER_FLAG_ENABLE_SER`).
    pub enable_ser: bool,
    /// Scene lighting and domain randomization scalars.
    pub light_dr: SceneLightDrDesc,
}

/// 16-byte-aligned byte offsets of enabled output planes inside `output` for
/// [`BatchedSensorPipeline::launch_camera`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CameraPlaneOffsets {
    /// `f32` linear depth (`total_pixels * 4` bytes).
    pub depth: Option<usize>,
    /// `[f32; 3]` world-space normals (`total_pixels * 12` bytes).
    pub normals: Option<usize>,
    /// `u32` hit instance IDs (`total_pixels * 4` bytes).
    pub instance_id: Option<usize>,
    /// `u32` hit semantic IDs (`total_pixels * 4` bytes).
    pub semantic_id: Option<usize>,
    /// `[f32; 3]` linear RGB (`total_pixels * 12` bytes).
    pub rgb: Option<usize>,
    /// `[f32; 4]` packed FP32 `RGBD` NHWC (`total_pixels * 16` bytes).
    pub rgbd_fp32: Option<usize>,
    /// `[u16; 4]` packed FP16 `RGBD` NHWC (`total_pixels * 8` bytes).
    pub rgbd_fp16: Option<usize>,
    /// `[f32; 2]` 2D optical flow `[du, dv]` (`total_pixels * 8` bytes).
    pub optical_flow: Option<usize>,
}

/// Scalar 3D `LiDAR` dispatch parameters for [`BatchedSensorPipeline::launch_lidar`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LidarLaunchDesc {
    /// Mounted rigid-body index (`0..n_bodies`).
    pub mount_body: u32,
    /// Horizontal azimuth ray bins (`>= 1`).
    pub azimuth_bins: u32,
    /// Vertical elevation channels (`>= 1`).
    pub channels: u32,
    /// 64-bit episode counter salt.
    pub episode_id: u64,
    /// Sensor mount local translation `[px, py, pz]`.
    pub sensor_local_pos: [f32; 3],
    /// Sensor mount local unit quaternion `[qw, qx, qy, qz]`.
    pub sensor_local_quat_wxyz: [f32; 4],
    /// Minimum elevation angle in radians.
    pub min_elevation_rad: f32,
    /// Maximum elevation angle in radians.
    pub max_elevation_rad: f32,
    /// Minimum azimuth angle in radians.
    pub min_azimuth_rad: f32,
    /// Maximum azimuth angle in radians.
    pub max_azimuth_rad: f32,
    /// Minimum valid hit range in metres.
    pub min_range: f32,
    /// Maximum ray range in metres.
    pub max_range: f32,
    /// Scene lighting and domain randomization scalars.
    pub light_dr: SceneLightDrDesc,
}

/// 16-byte-aligned byte offsets of `ranges` and `instance_id` planes inside `output` for
/// [`BatchedSensorPipeline::launch_lidar`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LidarPlaneOffsets {
    /// Byte offset of `f32` ranges (`total_rays * 4` bytes).
    pub ranges_offset: usize,
    /// Byte offset of `u32` hit instance IDs (`total_rays * 4` bytes).
    pub instance_id_offset: usize,
}

fn validate_non_overlapping_planes(
    base_ptr: u64,
    buf_len: usize,
    total_elems: usize,
    specs: &[(Option<usize>, usize)],
) -> Result<[u64; 8]> {
    if base_ptr == 0 || !base_ptr.is_multiple_of(DEVICE_OUTPUT_ALIGNMENT) {
        return Err(Error::Invalid(
            "output device buffer must be non-null and 16-byte aligned",
        ));
    }
    if specs.len() > 8 {
        return Err(Error::Invalid("at most 8 output planes supported"));
    }
    let mut ptrs = [0u64; 8];
    let mut active_ranges: [Option<Range<usize>>; 8] = std::array::from_fn(|_| None);

    for (idx, &(opt_off, elem_bytes)) in specs.iter().enumerate() {
        let Some(off) = opt_off else {
            continue;
        };
        if !(off as u64).is_multiple_of(DEVICE_OUTPUT_ALIGNMENT) {
            return Err(Error::Invalid(
                "output plane offset must be 16-byte aligned",
            ));
        }
        let plane_bytes = total_elems
            .checked_mul(elem_bytes)
            .ok_or(Error::Invalid("output plane byte size overflow"))?;
        let end = off
            .checked_add(plane_bytes)
            .ok_or(Error::Invalid("output plane end offset overflow"))?;
        if end > buf_len {
            return Err(Error::Invalid(
                "output plane exceeds output DeviceBuffer byte capacity",
            ));
        }
        let range = off..end;
        if !range.is_empty() {
            for prev in active_ranges[..idx].iter().flatten() {
                if !prev.is_empty() && prev.start < range.end && range.start < prev.end {
                    return Err(Error::Invalid(
                        "enabled output planes overlap inside output",
                    ));
                }
            }
        }
        active_ranges[idx] = Some(range);
        ptrs[idx] = base_ptr
            .checked_add(off as u64)
            .ok_or(Error::Invalid("output plane device pointer overflow"))?;
    }
    Ok(ptrs)
}

/// Safe, ABI-locked `OptiX` 9 batched sensor pipeline (`__raygen__camera` and `__raygen__lidar`).
///
/// Taking `&mut self` on launches statically excludes concurrent multi-thread launches of the
/// underlying `OptixPipeline`, and `Drop` drains `stream` before `optixPipelineDestroy` runs.
pub struct BatchedSensorPipeline {
    uploads: UploadQueue,
    ctx: Arc<DeviceContext>,
    stream: Arc<Stream>,
    geoms_id: Option<u64>,
    n_bodies: Option<u32>,
    n_geoms: u32,
    pipeline: Pipeline,
    sbt_camera: ShaderBindingTable,
    sbt_lidar: ShaderBindingTable,
    d_launch_params: DeviceBuffer<u8>,
}

struct SceneBindings<'a> {
    stream: &'a Stream,
    ias: Option<&'a IasArena>,
    geoms: Option<&'a PackedGeomTable>,
    poses: BatchedPoseInput<'a>,
    prev_poses: Option<BatchedPoseInput<'a>>,
    mount_body: u32,
    output: &'a DeviceBuffer<u8>,
    env_status: &'a DeviceBuffer<u32>,
}

struct SceneBindingPtrs {
    env_ias_handles_ptr: u64,
    geoms_ptr: u64,
    env_cell_params_ptr: u64,
    plane_indices_ptr: u64,
    n_planes: u32,
    n_tlas_geoms: u32,
    envs_per_tlas: u32,
    layers_per_cell: u32,
    cell_grid: (u32, u32, u32),
}

impl BatchedSensorPipeline {
    /// Compiles and links the embedded `OptiX` 9 sensor PTX module, configures stack sizes, and
    /// uploads typed camera and `LiDAR` SBTs matching `geoms` (`None` for an empty `0`-geometry
    /// scene).
    pub fn new(
        ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        geoms: Option<&PackedGeomTable>,
    ) -> Result<Self> {
        same_ctx(stream, ctx)?;
        if let Some(g) = geoms {
            if !Arc::ptr_eq(g.context(), ctx) {
                return Err(Error::Invalid(
                    "PackedGeomTable belongs to another OptiX device context",
                ));
            }
            if !same_stream(g.stream(), stream) {
                return Err(Error::Invalid(
                    "PackedGeomTable was uploaded on a different stream than BatchedSensorPipeline",
                ));
            }
            if !g.has_canonical_sbt_offsets() {
                return Err(Error::Invalid(
                    "BatchedSensorPipeline requires canonical PackedGeomTable::upload SBT offsets",
                ));
            }
        }

        let mut pipe_opts = PipelineOptions::new(
            LAUNCH_PARAMS_SYMBOL,
            size_of::<RawOptixLaunchParams>(),
            PIPELINE_PAYLOAD_WORDS,
        )?;
        pipe_opts.attribute_values = PIPELINE_ATTRIBUTE_WORDS;
        pipe_opts.single_level_instancing = true;
        pipe_opts.primitive_types =
            (sys::OptixPrimitiveTypeFlags_OPTIX_PRIMITIVE_TYPE_FLAGS_TRIANGLE
                | sys::OptixPrimitiveTypeFlags_OPTIX_PRIMITIVE_TYPE_FLAGS_CUSTOM)
                as u32;

        let (optix_module, _compile_log) = OptixModule::new(
            ctx,
            &ModuleOptions::default(),
            &pipe_opts,
            SENSOR_PROGRAMS_PTX,
        )?;

        let rg_camera = ProgramGroup::raygen(&optix_module, "__raygen__camera")?;
        let rg_lidar = ProgramGroup::raygen(&optix_module, "__raygen__lidar")?;
        let miss = ProgramGroup::miss(&optix_module, "__miss__primary")?;
        let miss_shadow = ProgramGroup::miss(&optix_module, "__miss__shadow")?;
        let hg_tri = ProgramGroup::hit_group(
            ctx,
            HitGroup {
                closest_hit: Some((&optix_module, "__closesthit__tri")),
                any_hit: None,
                intersection: None,
            },
        )?;
        let make_custom_hg = |is_entry: &str| -> Result<Arc<ProgramGroup>> {
            ProgramGroup::hit_group(
                ctx,
                HitGroup {
                    closest_hit: Some((&optix_module, "__closesthit__custom")),
                    any_hit: None,
                    intersection: Some((&optix_module, is_entry)),
                },
            )
        };
        let hg_sphere = make_custom_hg("__intersection__sphere")?;
        let hg_box = make_custom_hg("__intersection__box")?;
        let hg_capsule = make_custom_hg("__intersection__capsule")?;
        let hg_plane = make_custom_hg("__intersection__plane")?;

        let all_groups = [
            rg_camera.clone(),
            rg_lidar.clone(),
            miss.clone(),
            miss_shadow.clone(),
            hg_tri.clone(),
            hg_sphere.clone(),
            hg_box.clone(),
            hg_capsule.clone(),
            hg_plane.clone(),
        ];

        let link = LinkOptions {
            max_trace_depth: 2,
            max_cc_depth: 0,
            max_dc_depth_from_state: 0,
            max_dc_depth_from_traversal: 0,
            max_graph_depth: 2,
        };
        let (pipeline, _link_log) = Pipeline::new(ctx, &pipe_opts, link, &all_groups)?;

        let mut stack_sizes = StackSizes::default();
        for group in &all_groups {
            stack_sizes.accumulate(group, Some(&pipeline))?;
        }
        let computed_stack = stack_sizes.compute(2, 0, 0)?;
        pipeline.set_stack(computed_stack, 2)?;

        let mut hit_records: Vec<SbtRecord<RawHitGroupSbtData>> =
            Vec::with_capacity(geoms.map_or(1, |g| g.sbt_entries.len()));
        if let Some(g) = geoms {
            for &(geom_kind, sbt_data) in &g.sbt_entries {
                let group = match geom_kind {
                    GEOM_KIND_MESH => &hg_tri,
                    GEOM_KIND_SPHERE => &hg_sphere,
                    GEOM_KIND_BOX => &hg_box,
                    GEOM_KIND_CAPSULE => &hg_capsule,
                    GEOM_KIND_PLANE => &hg_plane,
                    _ => return Err(Error::Invalid("unrecognized geometry kind in SBT build")),
                };
                hit_records.push(SbtRecord::new(group, sbt_data)?);
            }
        } else {
            hit_records.push(SbtRecord::new(&hg_tri, RawHitGroupSbtData::default())?);
        }

        let rg_cam_rec = SbtRecord::new(&rg_camera, 0u32)?;
        let rg_lidar_rec = SbtRecord::new(&rg_lidar, 0u32)?;
        let miss_rec = [
            SbtRecord::new(&miss, 0u32)?,
            SbtRecord::new(&miss_shadow, 0u32)?,
        ];

        let sbt_camera = ShaderBindingTable::new(stream, &rg_cam_rec, &miss_rec, &hit_records)?;
        let sbt_lidar = ShaderBindingTable::new(stream, &rg_lidar_rec, &miss_rec, &hit_records)?;
        if !pipeline.owns_sbt(&sbt_camera) || !pipeline.owns_sbt(&sbt_lidar) {
            return Err(Error::Invalid(
                "SBT record program-group provenance check failed",
            ));
        }

        let d_launch_params =
            DeviceBuffer::<u8>::zeroed(stream, size_of::<RawOptixLaunchParams>())?;
        let uploads = UploadQueue::new(stream, &[d_launch_params.num_bytes()])?;

        Ok(Self {
            uploads,
            ctx: Arc::clone(ctx),
            stream: Arc::clone(stream),
            geoms_id: geoms.map(PackedGeomTable::id),
            n_bodies: geoms.map(PackedGeomTable::n_bodies),
            n_geoms: geoms.map_or(0, PackedGeomTable::n_geoms),
            pipeline,
            sbt_camera,
            sbt_lidar,
            d_launch_params,
        })
    }

    fn check_scene_bindings(&self, b: SceneBindings<'_>) -> Result<SceneBindingPtrs> {
        let SceneBindings {
            stream,
            ias,
            geoms,
            poses,
            prev_poses,
            mount_body,
            output,
            env_status,
        } = b;
        if !same_stream(stream, &self.stream) {
            return Err(Error::Invalid(
                "BatchedSensorPipeline launched on a different stream than it was created for",
            ));
        }
        if !same_context(poses.context(), self.ctx.cuda())
            || !same_context(output.context(), self.ctx.cuda())
            || !same_context(env_status.context(), self.ctx.cuda())
        {
            return Err(Error::Invalid(
                "pose, output, or status buffer belongs to another CUDA context",
            ));
        }
        let n_envs = poses.n_envs();
        let n_bodies = poses.n_bodies();
        if let Some(expected_bodies) = self.n_bodies
            && n_bodies != expected_bodies
        {
            return Err(Error::Invalid(
                "pose n_bodies does not match PackedGeomTable",
            ));
        }
        if mount_body >= n_bodies {
            return Err(Error::Invalid("sensor mount_body index exceeds n_bodies"));
        }
        if env_status.len() < n_envs as usize {
            return Err(Error::Invalid("env_status buffer is shorter than n_envs"));
        }
        if let Some(prev) = prev_poses {
            if !same_context(prev.context(), self.ctx.cuda()) {
                return Err(Error::Invalid(
                    "prev_poses buffer belongs to another CUDA context",
                ));
            }
            if prev.n_envs() != n_envs || prev.n_bodies() != n_bodies {
                return Err(Error::Invalid(
                    "prev_poses dimensions do not match current poses",
                ));
            }
        }

        let out_id = output.storage().allocation_id();
        let status_id = env_status.storage().allocation_id();
        if out_id == status_id
            || poses.aliases_allocation(out_id)
            || poses.aliases_allocation(status_id)
            || prev_poses
                .is_some_and(|p| p.aliases_allocation(out_id) || p.aliases_allocation(status_id))
        {
            return Err(Error::Invalid(
                "output or status buffer aliases an input buffer in sensor launch",
            ));
        }

        match (self.geoms_id, geoms, ias) {
            (None, None, None) => Ok(SceneBindingPtrs {
                env_ias_handles_ptr: 0,
                geoms_ptr: 0,
                env_cell_params_ptr: 0,
                plane_indices_ptr: 0,
                n_planes: 0,
                n_tlas_geoms: 0,
                envs_per_tlas: n_envs,
                layers_per_cell: 1,
                cell_grid: (1, 1, 1),
            }),
            (Some(expected_id), Some(g), Some(a)) => {
                if g.id() != expected_id || a.geoms_id() != expected_id {
                    return Err(Error::Invalid(
                        "PackedGeomTable or IasArena does not match this BatchedSensorPipeline",
                    ));
                }
                if !same_stream(a.stream(), stream) {
                    return Err(Error::Invalid(
                        "IasArena belongs to a different stream than BatchedSensorPipeline",
                    ));
                }
                if a.n_envs() != n_envs {
                    return Err(Error::Invalid(
                        "IasArena n_envs does not match poses n_envs",
                    ));
                }
                if !a.is_ready() {
                    return Err(Error::Invalid(
                        "IasArena has not completed an IAS build sweep before launch",
                    ));
                }
                if a.n_tlas_geoms() > 0 && a.max_sbt_offset() >= self.sbt_camera.hitgroup_count() {
                    return Err(Error::Invalid(
                        "IAS SBT offset exceeds pipeline hitgroup count",
                    ));
                }
                let g_id = g.d_geoms.storage().allocation_id();
                let h_id = a
                    .d_ias_handles
                    .as_ref()
                    .map(|b| b.storage().allocation_id());
                let cp_id = a
                    .d_cell_params
                    .as_ref()
                    .map(|b| b.storage().allocation_id());
                let pi_id = g
                    .d_plane_indices
                    .as_ref()
                    .map(|b| b.storage().allocation_id());
                if out_id == g_id
                    || status_id == g_id
                    || h_id.is_some_and(|id| out_id == id || status_id == id)
                    || cp_id.is_some_and(|id| out_id == id || status_id == id)
                    || pi_id.is_some_and(|id| out_id == id || status_id == id)
                {
                    return Err(Error::Invalid(
                        "output or status buffer aliases PackedGeomTable or IasArena buffers",
                    ));
                }
                let env_ias_handles_ptr = if a.n_tlas_geoms() > 0 {
                    a.d_ias_handles
                        .as_ref()
                        .ok_or(Error::Invalid("IasArena missing handles buffer"))?
                        .cu_deviceptr()
                } else {
                    0
                };
                Ok(SceneBindingPtrs {
                    env_ias_handles_ptr,
                    geoms_ptr: g.d_geoms.cu_deviceptr(),
                    env_cell_params_ptr: a
                        .d_cell_params
                        .as_ref()
                        .map_or(0, DeviceBuffer::cu_deviceptr),
                    plane_indices_ptr: g
                        .d_plane_indices
                        .as_ref()
                        .map_or(0, DeviceBuffer::cu_deviceptr),
                    n_planes: g.n_planes(),
                    n_tlas_geoms: g.n_tlas_geoms(),
                    envs_per_tlas: a.envs_per_tlas(),
                    layers_per_cell: a.layers_per_cell(),
                    cell_grid: a.cell_grid(),
                })
            }
            _ => Err(Error::Invalid(
                "non-empty BatchedSensorPipeline requires matching Some(ias) and Some(geoms); empty requires None",
            )),
        }
    }

    /// Validates all buffer spans, alignments, and non-overlap invariants, uploads the 368-byte
    /// launch parameters via a completion-bound [`UploadSlot`], and launches `__raygen__camera` on
    /// `stream` with completion leases covering all read and write allocations.
    #[expect(
        clippy::too_many_arguments,
        reason = "binds stream, optional IAS/geoms, current/prev poses, camera desc, planes, output, and status"
    )]
    pub fn launch_camera(
        &mut self,
        stream: &Stream,
        ias: Option<&IasArena>,
        geoms: Option<&PackedGeomTable>,
        poses: BatchedPoseInput<'_>,
        prev_poses: Option<BatchedPoseInput<'_>>,
        desc: &CameraLaunchDesc,
        planes: &CameraPlaneOffsets,
        output: &mut DeviceBuffer<u8>,
        env_status: &mut DeviceBuffer<u32>,
    ) -> Result<()> {
        check_local_pose(desc.sensor_local_pos, desc.sensor_local_quat_wxyz)?;
        if desc.width == 0 || desc.height == 0 || desc.tile_cols == 0 {
            return Err(Error::Invalid(
                "camera width, height, and tile_cols must be >= 1",
            ));
        }
        if !desc.fov_y_rad.is_finite()
            || desc.fov_y_rad <= 0.0
            || desc.fov_y_rad >= core::f32::consts::PI
            || !desc.near.is_finite()
            || !desc.far.is_finite()
            || !desc.aspect.is_finite()
            || desc.near <= 0.0
            || desc.far <= desc.near
            || desc.aspect <= 0.0
        {
            return Err(Error::Invalid("invalid camera frustum parameters"));
        }

        let sb = self.check_scene_bindings(SceneBindings {
            stream,
            ias,
            geoms,
            poses,
            prev_poses,
            mount_body: desc.mount_body,
            output,
            env_status,
        })?;

        let n_envs = poses.n_envs();
        let per_env = (desc.width as usize)
            .checked_mul(desc.height as usize)
            .ok_or(Error::Invalid("camera width * height overflow"))?;
        let total_pixels = (n_envs as usize)
            .checked_mul(per_env)
            .ok_or(Error::Invalid("camera total_pixels overflow"))?;
        if u64::from(desc.width) * u64::from(desc.height) * u64::from(n_envs)
            > MAX_OPTIX_LAUNCH_ELEMENTS
        {
            return Err(Error::Invalid(
                "camera launch dimensions exceed OptiX 2^30 element limit",
            ));
        }

        let ptrs = validate_non_overlapping_planes(
            output.cu_deviceptr(),
            output.len(),
            total_pixels,
            &[
                (planes.depth, size_of::<f32>()),
                (planes.normals, size_of::<[f32; 3]>()),
                (planes.instance_id, size_of::<u32>()),
                (planes.semantic_id, size_of::<u32>()),
                (planes.rgb, size_of::<[f32; 3]>()),
                (planes.rgbd_fp32, size_of::<[f32; 4]>()),
                (planes.rgbd_fp16, size_of::<[u16; 4]>()),
                (planes.optical_flow, size_of::<[f32; 2]>()),
            ],
        )?;

        let mut channels_mask = 0u32;
        if ptrs[0] != 0 {
            channels_mask |= CHANNEL_DEPTH;
        }
        if ptrs[1] != 0 {
            channels_mask |= CHANNEL_NORMALS;
        }
        if ptrs[2] != 0 {
            channels_mask |= CHANNEL_INSTANCE_ID;
        }
        if ptrs[3] != 0 {
            channels_mask |= CHANNEL_SEMANTIC_ID;
        }
        if ptrs[4] != 0 {
            channels_mask |= CHANNEL_RGB;
        }

        let mut render_flags = 0u32;
        if desc.pbr_mode {
            render_flags |= RENDER_FLAG_PBR_MODE;
            if desc.enable_ser {
                render_flags |= RENDER_FLAG_ENABLE_SER;
            }
        }
        if ptrs[5] != 0 {
            render_flags |= RENDER_FLAG_RGBD_FP32;
        }
        if ptrs[6] != 0 {
            render_flags |= RENDER_FLAG_RGBD_FP16;
        }
        if ptrs[7] != 0 {
            render_flags |= RENDER_FLAG_OPTICAL_FLOW;
        }

        let (prev_ptr_a, prev_ptr_b, prev_layout, prev_stride_a, prev_stride_b) = match prev_poses {
            Some(p) => (p.ptr_a, p.ptr_b, p.layout, p.stride_a, p.stride_b),
            None => (0, 0, 0, 0, 0),
        };

        let params = RawOptixLaunchParams {
            env_ias_handles_ptr: sb.env_ias_handles_ptr,
            geoms_ptr: sb.geoms_ptr,
            pose_ptr_a: poses.ptr_a,
            pose_ptr_b: poses.ptr_b,
            pose_layout: poses.layout,
            pose_stride_a: poses.stride_a,
            pose_stride_b: poses.stride_b,
            n_envs,
            n_bodies: poses.n_bodies(),
            n_geoms: self.n_geoms,
            mount_body: desc.mount_body,
            channels_mask,
            width: desc.width,
            height: desc.height,
            tile_cols: desc.tile_cols,
            episode_id_lo: desc.episode_id as u32,
            sensor_local_pos: [
                desc.sensor_local_pos[0],
                desc.sensor_local_pos[1],
                desc.sensor_local_pos[2],
                0.0,
            ],
            sensor_local_quat_wxyz: desc.sensor_local_quat_wxyz,
            sensor_params_a: [desc.fov_y_rad, desc.near, desc.far, desc.aspect],
            sensor_params_b: [0.0; 4],
            out_depth_or_range_ptr: ptrs[0],
            out_normals_ptr: ptrs[1],
            out_instance_id_ptr: ptrs[2],
            out_semantic_id_ptr: ptrs[3],
            out_rgb_ptr: ptrs[4],
            dr_seed: desc.light_dr.dr_seed,
            light_dir_and_dr_enabled: desc.light_dr.light_dir_and_dr_enabled,
            light_color_and_albedo_jitter: desc.light_dr.light_color_and_albedo_jitter,
            light_ambient_and_rough_jitter: desc.light_dr.light_ambient_and_rough_jitter,
            dr_light_ranges: desc.light_dr.dr_light_ranges,
            dr_cam_and_noise: desc.light_dr.dr_cam_and_noise,
            dr_extra: desc.light_dr.dr_extra,
            out_rgbd_fp32_ptr: ptrs[5],
            out_rgbd_fp16_ptr: ptrs[6],
            out_optical_flow_ptr: ptrs[7],
            prev_pose_ptr_a: prev_ptr_a,
            prev_pose_ptr_b: prev_ptr_b,
            prev_pose_layout: prev_layout,
            prev_pose_stride_a: prev_stride_a,
            prev_pose_stride_b: prev_stride_b,
            render_flags,
            episode_id_hi: (desc.episode_id >> 32) as u32,
            pad_r2_1: 0,
            out_env_status_ptr: env_status.cu_deviceptr(),
            env_cell_params_ptr: sb.env_cell_params_ptr,
            plane_indices_ptr: sb.plane_indices_ptr,
            n_planes: sb.n_planes,
            n_tlas_geoms: sb.n_tlas_geoms,
            envs_per_tlas: sb.envs_per_tlas,
            layers_per_cell: sb.layers_per_cell,
            grid_x: sb.cell_grid.0,
            grid_y: sb.cell_grid.1,
            grid_z: sb.cell_grid.2,
            pad_r4_0: 0,
            pad_r4_1: 0,
        };

        self.uploads
            .upload_async(&self.d_launch_params, bytemuck::bytes_of(&params))?;

        let leases = [
            Some((self.d_launch_params.storage(), Access::Read)),
            Some((poses.raw_a, Access::Read)),
            poses.raw_b.map(|b| (b, Access::Read)),
            prev_poses.map(|p| (p.raw_a, Access::Read)),
            prev_poses.and_then(|p| p.raw_b).map(|b| (b, Access::Read)),
            geoms.map(|g| (g.d_geoms.storage(), Access::Read)),
            geoms
                .and_then(|g| g.d_plane_indices.as_ref())
                .map(|b| (b.storage(), Access::Read)),
            ias.and_then(|a| a.d_ias_handles.as_ref())
                .map(|b| (b.storage(), Access::Read)),
            ias.and_then(|a| a.d_ias_arena.as_ref())
                .map(|b| (b.storage(), Access::Read)),
            ias.and_then(|a| a.d_cell_params.as_ref())
                .map(|b| (b.storage(), Access::Read)),
            Some((output.storage(), Access::Write)),
            Some((env_status.storage(), Access::Write)),
        ];

        let pipeline = &self.pipeline;
        let d_params = &self.d_launch_params;
        let sbt = &self.sbt_camera;
        enqueue_leased_stack_with_retention(
            stream,
            leases,
            |s| match ias {
                Some(a) => retain_until_complete(Arc::clone(&a._children), s),
                None => Ok(()),
            },
            || {
                // SAFETY: `d_params` holds the verified 416-byte `RawOptixLaunchParams` matching
                // `SENSOR_PROGRAMS_PTX`; `sbt_camera` was built from `self.pipeline`'s program
                // groups; every TLAS handle in `d_ias_handles` points into `d_ias_arena` with
                // retained child GASes; every input/output span was checked for context, 16-B
                // alignment, capacity, and non-overlap, and all referenced allocations hold
                // completion leases on `stream`; `&mut self` prevents concurrent launches and
                // `Self::drop` drains `self.stream` before `optixPipelineDestroy`.
                unsafe { pipeline.launch(stream, d_params, sbt, [desc.width, desc.height, n_envs]) }
            },
        )
    }

    /// Validates all buffer spans, alignments, and non-overlap invariants, uploads the 368-byte
    /// launch parameters, and launches `__raygen__lidar` on `stream` with completion leases
    /// covering all read and write allocations.
    #[expect(
        clippy::too_many_arguments,
        reason = "binds stream, optional IAS/geoms, poses, lidar desc, planes, output, and status"
    )]
    pub fn launch_lidar(
        &mut self,
        stream: &Stream,
        ias: Option<&IasArena>,
        geoms: Option<&PackedGeomTable>,
        poses: BatchedPoseInput<'_>,
        desc: &LidarLaunchDesc,
        planes: &LidarPlaneOffsets,
        output: &mut DeviceBuffer<u8>,
        env_status: &mut DeviceBuffer<u32>,
    ) -> Result<()> {
        check_local_pose(desc.sensor_local_pos, desc.sensor_local_quat_wxyz)?;
        if desc.azimuth_bins == 0 || desc.channels == 0 {
            return Err(Error::Invalid(
                "LiDAR azimuth_bins and channels must be >= 1",
            ));
        }
        if !desc.min_elevation_rad.is_finite()
            || !desc.max_elevation_rad.is_finite()
            || desc.min_elevation_rad < -core::f32::consts::FRAC_PI_2
            || desc.max_elevation_rad > core::f32::consts::FRAC_PI_2
            || desc.max_elevation_rad < desc.min_elevation_rad
            || !desc.min_azimuth_rad.is_finite()
            || !desc.max_azimuth_rad.is_finite()
            || desc.max_azimuth_rad <= desc.min_azimuth_rad
            || !desc.min_range.is_finite()
            || !desc.max_range.is_finite()
            || desc.min_range < 0.0
            || desc.max_range <= desc.min_range
        {
            return Err(Error::Invalid("invalid LiDAR angular or range bounds"));
        }

        let sb = self.check_scene_bindings(SceneBindings {
            stream,
            ias,
            geoms,
            poses,
            prev_poses: None,
            mount_body: desc.mount_body,
            output,
            env_status,
        })?;

        let n_envs = poses.n_envs();
        let per_env = (desc.channels as usize)
            .checked_mul(desc.azimuth_bins as usize)
            .ok_or(Error::Invalid("LiDAR channels * azimuth_bins overflow"))?;
        let total_rays = (n_envs as usize)
            .checked_mul(per_env)
            .ok_or(Error::Invalid("LiDAR total_rays overflow"))?;
        if u64::from(desc.azimuth_bins) * u64::from(desc.channels) * u64::from(n_envs)
            > MAX_OPTIX_LAUNCH_ELEMENTS
        {
            return Err(Error::Invalid(
                "LiDAR launch dimensions exceed OptiX 2^30 element limit",
            ));
        }

        let ptrs = validate_non_overlapping_planes(
            output.cu_deviceptr(),
            output.len(),
            total_rays,
            &[
                (Some(planes.ranges_offset), size_of::<f32>()),
                (Some(planes.instance_id_offset), size_of::<u32>()),
            ],
        )?;

        let params = RawOptixLaunchParams {
            env_ias_handles_ptr: sb.env_ias_handles_ptr,
            geoms_ptr: sb.geoms_ptr,
            pose_ptr_a: poses.ptr_a,
            pose_ptr_b: poses.ptr_b,
            pose_layout: poses.layout,
            pose_stride_a: poses.stride_a,
            pose_stride_b: poses.stride_b,
            n_envs,
            n_bodies: poses.n_bodies(),
            n_geoms: self.n_geoms,
            mount_body: desc.mount_body,
            channels_mask: 0,
            width: desc.azimuth_bins,
            height: desc.channels,
            tile_cols: 1,
            episode_id_lo: desc.episode_id as u32,
            sensor_local_pos: [
                desc.sensor_local_pos[0],
                desc.sensor_local_pos[1],
                desc.sensor_local_pos[2],
                0.0,
            ],
            sensor_local_quat_wxyz: desc.sensor_local_quat_wxyz,
            sensor_params_a: [
                desc.min_elevation_rad,
                desc.max_elevation_rad,
                desc.min_azimuth_rad,
                desc.max_azimuth_rad,
            ],
            sensor_params_b: [desc.min_range, desc.max_range, 0.0, 0.0],
            out_depth_or_range_ptr: ptrs[0],
            out_normals_ptr: 0,
            out_instance_id_ptr: ptrs[1],
            out_semantic_id_ptr: 0,
            out_rgb_ptr: 0,
            dr_seed: desc.light_dr.dr_seed,
            light_dir_and_dr_enabled: desc.light_dr.light_dir_and_dr_enabled,
            light_color_and_albedo_jitter: desc.light_dr.light_color_and_albedo_jitter,
            light_ambient_and_rough_jitter: desc.light_dr.light_ambient_and_rough_jitter,
            dr_light_ranges: desc.light_dr.dr_light_ranges,
            dr_cam_and_noise: desc.light_dr.dr_cam_and_noise,
            dr_extra: desc.light_dr.dr_extra,
            out_rgbd_fp32_ptr: 0,
            out_rgbd_fp16_ptr: 0,
            out_optical_flow_ptr: 0,
            prev_pose_ptr_a: 0,
            prev_pose_ptr_b: 0,
            prev_pose_layout: 0,
            prev_pose_stride_a: 0,
            prev_pose_stride_b: 0,
            render_flags: 0,
            episode_id_hi: (desc.episode_id >> 32) as u32,
            pad_r2_1: 0,
            out_env_status_ptr: env_status.cu_deviceptr(),
            env_cell_params_ptr: sb.env_cell_params_ptr,
            plane_indices_ptr: sb.plane_indices_ptr,
            n_planes: sb.n_planes,
            n_tlas_geoms: sb.n_tlas_geoms,
            envs_per_tlas: sb.envs_per_tlas,
            layers_per_cell: sb.layers_per_cell,
            grid_x: sb.cell_grid.0,
            grid_y: sb.cell_grid.1,
            grid_z: sb.cell_grid.2,
            pad_r4_0: 0,
            pad_r4_1: 0,
        };

        self.uploads
            .upload_async(&self.d_launch_params, bytemuck::bytes_of(&params))?;

        let leases = [
            Some((self.d_launch_params.storage(), Access::Read)),
            Some((poses.raw_a, Access::Read)),
            poses.raw_b.map(|b| (b, Access::Read)),
            geoms.map(|g| (g.d_geoms.storage(), Access::Read)),
            geoms
                .and_then(|g| g.d_plane_indices.as_ref())
                .map(|b| (b.storage(), Access::Read)),
            ias.and_then(|a| a.d_ias_handles.as_ref())
                .map(|b| (b.storage(), Access::Read)),
            ias.and_then(|a| a.d_ias_arena.as_ref())
                .map(|b| (b.storage(), Access::Read)),
            ias.and_then(|a| a.d_cell_params.as_ref())
                .map(|b| (b.storage(), Access::Read)),
            Some((output.storage(), Access::Write)),
            Some((env_status.storage(), Access::Write)),
            None,
            None,
        ];

        let pipeline = &self.pipeline;
        let d_params = &self.d_launch_params;
        let sbt = &self.sbt_lidar;
        let dims = [desc.azimuth_bins, desc.channels, n_envs];
        enqueue_leased_stack_with_retention(
            stream,
            leases,
            |s| match ias {
                Some(a) => retain_until_complete(Arc::clone(&a._children), s),
                None => Ok(()),
            },
            || {
                // SAFETY: `d_params` holds the verified 416-byte `RawOptixLaunchParams` matching
                // `SENSOR_PROGRAMS_PTX`; `sbt_lidar` was built from `self.pipeline`'s program
                // groups; all output/status/pose/IAS spans were checked and hold active completion
                // leases on `stream`; `&mut self` excludes concurrent launches and `Self::drop`
                // drains `stream`.
                unsafe { pipeline.launch(stream, d_params, sbt, dims) }
            },
        )
    }
}

impl Drop for BatchedSensorPipeline {
    fn drop(&mut self) {
        // Drain all queued launches on `self.stream` before `self.pipeline` runs
        // `optixPipelineDestroy` and before `self.sbt_*` / `self.d_launch_params` free.
        drain_stream_on_drop(&self.stream);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Aabb, CustomPrimitives, GeometryFlags, Indices, Instance, Keys, Radii, SbtOffsets,
        Scratch as OptixScratch, Spheres, TriangleMesh,
    };
    use cuda_core::Context as CudaContext;

    #[test]
    fn embedded_ptx_isa_stays_at_or_below_9_3_and_plane_validator_catches_overlap() {
        for (name, ptx) in [
            ("optix_programs.ptx", SENSOR_PROGRAMS_PTX_STR),
            ("pack_instances.ptx", PACK_INSTANCES_PTX),
        ] {
            let ver = ptx
                .lines()
                .map(str::trim)
                .find(|l| l.starts_with(".version "))
                .expect("missing .version");
            let (maj, min) = ver
                .trim_start_matches(".version ")
                .trim()
                .split_once('.')
                .unwrap();
            let major: u32 = maj.parse().unwrap();
            let minor: u32 = min.parse().unwrap();
            assert!(
                (major, minor) <= (9, 3),
                "{name} version {major}.{minor} > 9.3"
            );
        }

        // Valid non-overlapping 16-B aligned planes.
        let ptrs = validate_non_overlapping_planes(
            0x2000,
            64,
            4,
            &[(Some(0), 4), (None, 12), (Some(16), 4)],
        )
        .unwrap();
        assert_eq!(ptrs[0], 0x2000);
        assert_eq!(ptrs[1], 0);
        assert_eq!(ptrs[2], 0x2010);

        // Overlapping planes rejected.
        assert!(
            validate_non_overlapping_planes(0x2000, 64, 4, &[(Some(0), 8), (Some(16), 4)]).is_err()
        );
        // Misaligned plane offset rejected.
        assert!(validate_non_overlapping_planes(0x2000, 64, 4, &[(Some(8), 4)]).is_err());
        // Out-of-bounds plane rejected.
        assert!(validate_non_overlapping_planes(0x2000, 20, 4, &[(Some(16), 4)]).is_err());
        // Zero / NaN local pose rejected.
        assert!(check_local_pose([0.0; 3], [0.0; 4]).is_err());
        assert!(check_local_pose([f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0]).is_err());
        assert!(check_local_pose([0.0; 3], [1.0, 0.0, 0.0, 0.0]).is_ok());
    }

    #[test]
    #[ignore = "requires CUDA and OptiX 9 GPU"]
    fn gpu_batched_packer_ias_arena_and_sensor_pipeline_camera_and_lidar() {
        let cuda_ctx = CudaContext::new(0).expect("CUDA context");
        let stream = cuda_ctx.new_stream().expect("CUDA stream");
        let optix_ctx = DeviceContext::new(&cuda_ctx, None, 0, false).expect("OptiX context");

        // Build one analytical sphere GAS (radius 0.5) at body 1 (`n_bodies = 2`: body 0 camera mount, body 1 target sphere).
        let mut gas_scratch = OptixScratch::new(&stream);
        let aabb = Aabb {
            min: [-0.5, -0.5, -0.5],
            max: [0.5, 0.5, 0.5],
        };
        let d_aabb = DeviceBuffer::from_host(&stream, &[aabb]).expect("upload AABB");
        let custom = CustomPrimitives {
            flags: &[GeometryFlags::DISABLE_ANYHIT],
            ..CustomPrimitives::new(&d_aabb)
        };
        let sphere_gas = Accel::custom(
            &optix_ctx,
            &stream,
            &mut gas_scratch,
            &[custom],
            BuildOptions::default(),
        )
        .expect("build sphere GAS");

        let geoms = PackedGeomTable::upload(
            &optix_ctx,
            &stream,
            2,
            &[BatchedGeomDesc {
                gas: &sphere_gas,
                body_id: 1,
                local_pos: [0.0, 0.0, 0.0],
                local_quat_wxyz: [1.0, 0.0, 0.0, 0.0],
                prim_params: [0.5, 0.0, 0.0, 0.0],
                base_color_roughness: [0.8, 0.2, 0.1, 0.5],
                instance_id: 42,
                semantic_id: 7,
                geom_kind: GEOM_KIND_SPHERE,
                metallic: 0.0,
            }],
        )
        .expect("upload PackedGeomTable");

        let packer = InstancePackKernel::new(&optix_ctx).expect("InstancePackKernel");
        let mut ias_arena = IasArena::new(
            &optix_ctx,
            &stream,
            2,
            &geoms,
            BuildOptions {
                compact: false,
                allow_update: true,
                ..BuildOptions::default()
            },
        )
        .expect("allocate IasArena");
        let mut pipeline = BatchedSensorPipeline::new(&optix_ctx, &stream, Some(&geoms))
            .expect("link BatchedSensorPipeline");

        // 2 environments x 2 bodies:
        // Env 0: camera mount at origin, sphere at (0, 0, -2) directly in front of camera (-Z) AND +X LiDAR?
        // Let's place sphere at (0, 0, -2.0) in Env 0 (hit by camera looking -Z!) and (3.0, 0.0, 0.0) in Env 1 (missed by camera, hit by LiDAR along +X!).
        let xpos = [
            // Env 0: body 0, body 1
            [0.0f32, 0.0, 0.0, 0.0],
            [0.0, 0.0, -2.0, 0.0],
            // Env 1: body 0, body 1
            [0.0, 0.0, 0.0, 0.0],
            [3.0, 0.0, 0.0, 0.0],
        ];
        let xquat = [[1.0f32, 0.0, 0.0, 0.0]; 4];
        let d_xpos = DeviceBuffer::from_host(&stream, &xpos).expect("xpos");
        let mut d_xquat = DeviceBuffer::from_host(&stream, &xquat).expect("xquat");
        let mut d_status = DeviceBuffer::<u32>::zeroed(&stream, 2).expect("status");

        let pose_view =
            BatchedPoseInput::split_buffers(&d_xpos, 0, 4, &d_xquat, 0, 4, 2, 2).expect("poses");

        // Launch before IAS build must be rejected cleanly.
        let mut d_cam_out = DeviceBuffer::<u8>::zeroed(&stream, 256).expect("cam out");
        let cam_desc = CameraLaunchDesc {
            mount_body: 0,
            width: 3,
            height: 3,
            tile_cols: 2,
            episode_id: 1,
            sensor_local_pos: [0.0, 0.0, 0.0],
            sensor_local_quat_wxyz: [1.0, 0.0, 0.0, 0.0],
            fov_y_rad: 1.0,
            near: 0.1,
            far: 10.0,
            aspect: 1.0,
            pbr_mode: false,
            enable_ser: false,
            light_dr: SceneLightDrDesc {
                light_dir_and_dr_enabled: [0.0, 0.0, 1.0, 0.0],
                light_color_and_albedo_jitter: [1.0, 1.0, 1.0, 0.0],
                light_ambient_and_rough_jitter: [0.2, 0.2, 0.2, 0.0],
                ..SceneLightDrDesc::default()
            },
        };
        let cam_planes = CameraPlaneOffsets {
            depth: Some(0),
            instance_id: Some(80), // 2 * 9 * 4 = 72 -> aligned to 80
            ..CameraPlaneOffsets::default()
        };
        assert!(
            pipeline
                .launch_camera(
                    &stream,
                    Some(&ias_arena),
                    Some(&geoms),
                    pose_view,
                    None,
                    &cam_desc,
                    &cam_planes,
                    &mut d_cam_out,
                    &mut d_status,
                )
                .is_err(),
            "must reject unbuilt IasArena"
        );

        // Step 1: Initial BUILD (`build_count == 1, update_count == 0`).
        ias_arena
            .pack_and_build(&packer, &stream, &geoms, pose_view, &mut d_status, false)
            .expect("initial pack_and_build");
        assert!(ias_arena.is_ready());
        assert_eq!(ias_arena.build_count(), 1);
        assert_eq!(ias_arena.update_count(), 0);

        pipeline
            .launch_camera(
                &stream,
                Some(&ias_arena),
                Some(&geoms),
                pose_view,
                None,
                &cam_desc,
                &cam_planes,
                &mut d_cam_out,
                &mut d_status,
            )
            .expect("launch_camera");

        let raw_cam = d_cam_out.to_host_vec(&stream).expect("read cam");
        let depths: &[f32] = bytemuck::cast_slice(&raw_cam[0..72]);
        let insts: &[u32] = bytemuck::cast_slice(&raw_cam[80..152]);
        // Env 0 center pixel (index 4) hits sphere at z = -2.0 with radius 0.5 -> depth ~ 1.5, id = 42.
        assert!(
            (depths[4] - 1.5).abs() < 1e-3,
            "env0 center depth={}",
            depths[4]
        );
        assert_eq!(insts[4], 42);
        // Env 1 center pixel (index 9 + 4 = 13) misses -> depth = far (10.0), id = 0.
        assert_eq!(depths[13], 10.0);
        assert_eq!(insts[13], 0);
        assert_eq!(d_status.to_host_vec(&stream).unwrap(), [0, 0]);

        // LiDAR sweep (4 azimuth bins: 0, pi/2, pi, 3pi/2; 1 channel at elev 0 -> bin 0 shoots +X!).
        let lidar_desc = LidarLaunchDesc {
            mount_body: 0,
            azimuth_bins: 4,
            channels: 1,
            episode_id: 1,
            sensor_local_pos: [0.0, 0.0, 0.0],
            sensor_local_quat_wxyz: [1.0, 0.0, 0.0, 0.0],
            min_elevation_rad: 0.0,
            max_elevation_rad: 0.0,
            min_azimuth_rad: 0.0,
            max_azimuth_rad: core::f32::consts::TAU,
            min_range: 0.1,
            max_range: 20.0,
            light_dr: SceneLightDrDesc::default(),
        };
        // 2 envs * 4 rays = 8 rays -> 32 bytes ranges @ 0, 32 bytes instance_id @ 32.
        let mut d_lidar_out = DeviceBuffer::<u8>::zeroed(&stream, 64).expect("lidar out");
        pipeline
            .launch_lidar(
                &stream,
                Some(&ias_arena),
                Some(&geoms),
                pose_view,
                &lidar_desc,
                &LidarPlaneOffsets {
                    ranges_offset: 0,
                    instance_id_offset: 32,
                },
                &mut d_lidar_out,
                &mut d_status,
            )
            .expect("launch_lidar");
        let raw_lidar = d_lidar_out.to_host_vec(&stream).expect("read lidar");
        let l_ranges: &[f32] = bytemuck::cast_slice(&raw_lidar[0..32]);
        let l_insts: &[u32] = bytemuck::cast_slice(&raw_lidar[32..64]);
        // Env 1 azimuth bin 0 (+X) hits sphere at x=3.0, radius 0.5 -> range ~ 2.5, id = 42.
        assert!(
            (l_ranges[4] - 2.5).abs() < 1e-3,
            "env1 +X range={}",
            l_ranges[4]
        );
        assert_eq!(l_insts[4], 42);

        // Step 2: In-place UPDATE (`build_count == 1, update_count == 1`) with an invalid pose in Env 1.
        let bad_xquat = [
            [1.0f32, 0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 0.0], // Invalid zero quaternion on Env 1 body 1!
        ];
        d_xquat.copy_from_host(&stream, &bad_xquat).unwrap();
        let bad_view =
            BatchedPoseInput::split_buffers(&d_xpos, 0, 4, &d_xquat, 0, 4, 2, 2).unwrap();
        ias_arena
            .pack_and_build(&packer, &stream, &geoms, bad_view, &mut d_status, false)
            .expect("in-place IAS update");
        assert_eq!(ias_arena.build_count(), 1);
        assert_eq!(ias_arena.update_count(), 1);
        assert_eq!(
            d_status.to_host_vec(&stream).unwrap(),
            [0, ENV_POSE_STATUS_INVALID_POSE]
        );

        // Frustum & LiDAR angular guards (Finding 3):
        let valid_view =
            BatchedPoseInput::split_buffers(&d_xpos, 0, 4, &d_xquat, 0, 4, 2, 2).unwrap();
        for bad_fov in [
            0.0f32,
            -0.5,
            core::f32::consts::PI,
            3.5,
            f32::NAN,
            f32::INFINITY,
        ] {
            let mut bad_cam = cam_desc;
            bad_cam.fov_y_rad = bad_fov;
            assert!(
                matches!(
                    pipeline.launch_camera(
                        &stream,
                        Some(&ias_arena),
                        Some(&geoms),
                        valid_view,
                        None,
                        &bad_cam,
                        &cam_planes,
                        &mut d_cam_out,
                        &mut d_status,
                    ),
                    Err(Error::Invalid(_))
                ),
                "must reject fov_y_rad={bad_fov}"
            );
        }
        for (min_el, max_el, min_az, max_az) in [
            (-1.7f32, 0.0, 0.0, core::f32::consts::TAU),
            (0.0, 1.7, 0.0, core::f32::consts::TAU),
            (0.3, -0.3, 0.0, core::f32::consts::TAU),
            (0.0, 0.0, 1.0, 1.0),
            (0.0, 0.0, 2.0, 1.0),
        ] {
            let mut bad_lidar = lidar_desc;
            bad_lidar.min_elevation_rad = min_el;
            bad_lidar.max_elevation_rad = max_el;
            bad_lidar.min_azimuth_rad = min_az;
            bad_lidar.max_azimuth_rad = max_az;
            assert!(
                matches!(
                    pipeline.launch_lidar(
                        &stream,
                        Some(&ias_arena),
                        Some(&geoms),
                        valid_view,
                        &bad_lidar,
                        &LidarPlaneOffsets {
                            ranges_offset: 0,
                            instance_id_offset: 32,
                        },
                        &mut d_lidar_out,
                        &mut d_status,
                    ),
                    Err(Error::Invalid(_))
                ),
                "must reject lidar angles ({min_el}, {max_el}, {min_az}, {max_az})"
            );
        }
    }

    #[test]
    #[ignore = "requires CUDA and OptiX 9 GPU"]
    fn gpu_batched_validates_gas_shapes_motion_keys_and_random_vertex_access() {
        let cuda_ctx = CudaContext::new(0).expect("CUDA context");
        let stream = cuda_ctx.new_stream().expect("CUDA stream");
        let optix_ctx = DeviceContext::new(&cuda_ctx, None, 0, false).expect("OptiX context");
        let mut scratch = OptixScratch::new(&stream);

        // Front-facing triangle centered on -Z (`z = 0` in mesh frame, placed at `z = -2.0` on body 1).
        let verts: [[f32; 3]; 3] = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]];
        let indices: [[u32; 3]; 1] = [[0, 1, 2]];
        let d_verts = DeviceBuffer::from_host(&stream, &verts).expect("verts");
        let d_indices = DeviceBuffer::from_host(&stream, &indices).expect("indices");
        let tri_input = TriangleMesh {
            indices: Some(Indices::U32(&d_indices)),
            flags: &[GeometryFlags::DISABLE_ANYHIT],
            ..TriangleMesh::new(&d_verts)
        };

        // 1. Triangle GAS WITHOUT `random_vertex_access` must be rejected for `GEOM_KIND_MESH`.
        let tri_no_rva = Accel::triangles(
            &optix_ctx,
            &stream,
            &mut scratch,
            &[tri_input],
            BuildOptions {
                random_vertex_access: false,
                ..BuildOptions::default()
            },
        )
        .expect("build tri_no_rva");

        fn make_desc(gas: &Arc<Accel>, geom_kind: u32) -> BatchedGeomDesc<'_> {
            BatchedGeomDesc {
                gas,
                body_id: 1,
                local_pos: [0.0, 0.0, 0.0],
                local_quat_wxyz: [1.0, 0.0, 0.0, 0.0],
                prim_params: [1.0, 1.0, 1.0, 0.0],
                base_color_roughness: [0.7, 0.7, 0.7, 0.5],
                instance_id: 9,
                semantic_id: 3,
                geom_kind,
                metallic: 0.0,
            }
        }

        assert!(matches!(
            PackedGeomTable::upload(
                &optix_ctx,
                &stream,
                2,
                &[make_desc(&tri_no_rva, GEOM_KIND_MESH)]
            ),
            Err(Error::Invalid(_))
        ));

        // 2. Triangle GAS WITH `random_vertex_access: true` is accepted for `GEOM_KIND_MESH`,
        //    but rejected when paired with `GEOM_KIND_SPHERE`.
        let tri_valid = Accel::triangles(
            &optix_ctx,
            &stream,
            &mut scratch,
            &[tri_input],
            BuildOptions {
                random_vertex_access: true,
                ..BuildOptions::default()
            },
        )
        .expect("build tri_valid");

        assert!(matches!(
            PackedGeomTable::upload(
                &optix_ctx,
                &stream,
                2,
                &[make_desc(&tri_valid, GEOM_KIND_SPHERE)]
            ),
            Err(Error::Invalid(_))
        ));

        // 3. Multi-input triangle GAS (`shape.len() == 2`) must be rejected.
        let tri_multi_input = Accel::triangles(
            &optix_ctx,
            &stream,
            &mut scratch,
            &[tri_input, tri_input],
            BuildOptions {
                random_vertex_access: true,
                ..BuildOptions::default()
            },
        )
        .expect("build tri_multi_input");
        assert!(matches!(
            PackedGeomTable::upload(
                &optix_ctx,
                &stream,
                2,
                &[make_desc(&tri_multi_input, GEOM_KIND_MESH)]
            ),
            Err(Error::Invalid(_))
        ));

        // 4. Custom AABB GAS paired with `GEOM_KIND_MESH` must be rejected.
        let aabb = Aabb {
            min: [-0.5, -0.5, -0.5],
            max: [0.5, 0.5, 0.5],
        };
        let d_aabb = DeviceBuffer::from_host(&stream, &[aabb]).expect("aabb");
        let custom_single = Accel::custom(
            &optix_ctx,
            &stream,
            &mut scratch,
            &[CustomPrimitives {
                flags: &[GeometryFlags::DISABLE_ANYHIT],
                ..CustomPrimitives::new(&d_aabb)
            }],
            BuildOptions::default(),
        )
        .expect("custom_single");
        assert!(matches!(
            PackedGeomTable::upload(
                &optix_ctx,
                &stream,
                2,
                &[make_desc(&custom_single, GEOM_KIND_MESH)]
            ),
            Err(Error::Invalid(_))
        ));

        // 5. Multi-SBT custom GAS (`sbt == 2`) must be rejected by canonical `upload`, and when
        //    uploaded via `upload_with_sbt_offsets(&[5])` must report `max_sbt_offset == 6`.
        let d_two_aabbs = DeviceBuffer::from_host(&stream, &[aabb, aabb]).expect("two aabbs");
        let d_sbt_ix = DeviceBuffer::from_host(&stream, &[0u32, 1u32]).expect("sbt offsets");
        let custom_multi_sbt = Accel::custom(
            &optix_ctx,
            &stream,
            &mut scratch,
            &[CustomPrimitives {
                flags: &[GeometryFlags::DISABLE_ANYHIT, GeometryFlags::DISABLE_ANYHIT],
                sbt_offsets: Some(SbtOffsets::U32(&d_sbt_ix)),
                ..CustomPrimitives::new(&d_two_aabbs)
            }],
            BuildOptions::default(),
        )
        .expect("custom_multi_sbt");
        assert!(matches!(
            PackedGeomTable::upload(
                &optix_ctx,
                &stream,
                2,
                &[make_desc(&custom_multi_sbt, GEOM_KIND_SPHERE)]
            ),
            Err(Error::Invalid(_))
        ));
        let custom_tbl = PackedGeomTable::upload_with_sbt_offsets(
            &optix_ctx,
            &stream,
            2,
            &[make_desc(&custom_multi_sbt, GEOM_KIND_SPHERE)],
            &[5],
        )
        .expect("custom sbt table");
        assert_eq!(custom_tbl.max_sbt_offset(), 6);

        // 6. Built-in `Spheres` GAS (`Item::Sphere`) must be rejected.
        let d_center = DeviceBuffer::from_host(&stream, &[[0.0f32, 0.0, 0.0]]).expect("center");
        let d_radius = DeviceBuffer::from_host(&stream, &[0.5f32]).expect("radius");
        let builtin_spheres = Accel::spheres(
            &optix_ctx,
            &stream,
            &mut scratch,
            &[Spheres::new(&d_center, Radii::Single(Keys::One(&d_radius)))],
            BuildOptions::default(),
        )
        .expect("builtin_spheres");
        assert!(matches!(
            PackedGeomTable::upload(
                &optix_ctx,
                &stream,
                2,
                &[make_desc(&builtin_spheres, GEOM_KIND_SPHERE)]
            ),
            Err(Error::Invalid(_))
        ));

        // 7. Motion GAS (`motion_keys == 2`) must be rejected by BOTH `upload` and `upload_with_sbt_offsets`.
        let motion_keys = [&d_aabb, &d_aabb];
        let motion_gas = Accel::custom(
            &optix_ctx,
            &stream,
            &mut scratch,
            &[CustomPrimitives {
                aabbs: Keys::Motion(&motion_keys),
                flags: &[GeometryFlags::DISABLE_ANYHIT],
                sbt_offsets: None,
                primitive_offset: 0,
            }],
            BuildOptions {
                motion_keys: 2,
                ..BuildOptions::default()
            },
        )
        .expect("motion_gas");
        assert!(matches!(
            PackedGeomTable::upload(
                &optix_ctx,
                &stream,
                2,
                &[make_desc(&motion_gas, GEOM_KIND_SPHERE)]
            ),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            PackedGeomTable::upload_with_sbt_offsets(
                &optix_ctx,
                &stream,
                2,
                &[make_desc(&motion_gas, GEOM_KIND_SPHERE)],
                &[0],
            ),
            Err(Error::Invalid(_))
        ));

        // 8. Nested IAS (`Item::Instances`) must be rejected by BOTH `upload` and `upload_with_sbt_offsets`.
        let nested_ias = Accel::instances(
            &optix_ctx,
            &stream,
            &mut scratch,
            &[Instance::new(Arc::clone(&custom_single))],
            BuildOptions::default(),
        )
        .expect("nested_ias");
        assert!(matches!(
            PackedGeomTable::upload(
                &optix_ctx,
                &stream,
                2,
                &[make_desc(&nested_ias, GEOM_KIND_SPHERE)]
            ),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            PackedGeomTable::upload_with_sbt_offsets(
                &optix_ctx,
                &stream,
                2,
                &[make_desc(&nested_ias, GEOM_KIND_SPHERE)],
                &[0],
            ),
            Err(Error::Invalid(_))
        ));

        // 9. Valid `tri_valid` + `GEOM_KIND_MESH` traces end-to-end through `BatchedSensorPipeline`.
        let mesh_geoms = PackedGeomTable::upload(
            &optix_ctx,
            &stream,
            2,
            &[make_desc(&tri_valid, GEOM_KIND_MESH)],
        )
        .expect("upload valid mesh table");
        let packer = InstancePackKernel::new(&optix_ctx).expect("packer");
        let mut ias = IasArena::new(
            &optix_ctx,
            &stream,
            1,
            &mesh_geoms,
            BuildOptions {
                compact: false,
                allow_update: false,
                ..BuildOptions::default()
            },
        )
        .expect("ias");
        let mut pipe =
            BatchedSensorPipeline::new(&optix_ctx, &stream, Some(&mesh_geoms)).expect("pipe");
        let xpos = [[0.0f32, 0.0, 0.0, 0.0], [0.0, 0.0, -2.0, 0.0]];
        let xquat = [[1.0f32, 0.0, 0.0, 0.0]; 2];
        let d_xpos = DeviceBuffer::from_host(&stream, &xpos).unwrap();
        let d_xquat = DeviceBuffer::from_host(&stream, &xquat).unwrap();
        let mut d_status = DeviceBuffer::<u32>::zeroed(&stream, 1).unwrap();
        let poses = BatchedPoseInput::split_buffers(&d_xpos, 0, 4, &d_xquat, 0, 4, 1, 2).unwrap();
        ias.pack_and_build(&packer, &stream, &mesh_geoms, poses, &mut d_status, false)
            .expect("pack_and_build mesh");
        let mut d_out = DeviceBuffer::<u8>::zeroed(&stream, 64).unwrap();
        pipe.launch_camera(
            &stream,
            Some(&ias),
            Some(&mesh_geoms),
            poses,
            None,
            &CameraLaunchDesc {
                mount_body: 0,
                width: 1,
                height: 1,
                tile_cols: 1,
                episode_id: 0,
                sensor_local_pos: [0.0, 0.0, 0.0],
                sensor_local_quat_wxyz: [1.0, 0.0, 0.0, 0.0],
                fov_y_rad: 1.0,
                near: 0.1,
                far: 10.0,
                aspect: 1.0,
                pbr_mode: false,
                enable_ser: false,
                light_dr: SceneLightDrDesc::default(),
            },
            &CameraPlaneOffsets {
                depth: Some(0),
                instance_id: Some(16),
                ..CameraPlaneOffsets::default()
            },
            &mut d_out,
            &mut d_status,
        )
        .expect("launch_camera mesh");
        let raw = d_out.to_host_vec(&stream).unwrap();
        let depth = f32::from_ne_bytes(raw[0..4].try_into().unwrap());
        let inst_id = u32::from_ne_bytes(raw[16..20].try_into().unwrap());
        assert!((depth - 2.0).abs() < 1e-3, "mesh hit depth={depth}");
        assert_eq!(inst_id, 9);
    }

    #[test]
    #[ignore = "requires CUDA and OptiX 9 GPU"]
    fn gpu_packer_drop_while_stream_in_flight_retains_module_and_buffers_until_completion() {
        const DELAY_PTX: &str = "\
.version 8.3
.target sm_75
.address_size 64
.visible .entry delay_ns(.param .u64 p_ns) {
    .reg .pred %p;
    .reg .u64 %start, %now, %elapsed, %limit;
    ld.param.u64 %limit, [p_ns];
    mov.u64 %start, %globaltimer;
$L_spin:
    mov.u64 %now, %globaltimer;
    sub.u64 %elapsed, %now, %start;
    setp.lt.u64 %p, %elapsed, %limit;
    @%p bra $L_spin;
    ret;
}
";
        let cuda_ctx = CudaContext::new(0).expect("CUDA context");
        let stream = cuda_ctx.new_stream().expect("CUDA stream");
        let optix_ctx = DeviceContext::new(&cuda_ctx, None, 0, false).expect("OptiX context");

        let delay_mod = cuda_ctx
            .load_module_from_ptx_src(DELAY_PTX)
            .expect("delay PTX");
        let delay_fn = delay_mod.load_function("delay_ns").expect("delay_ns");

        let mut scratch = OptixScratch::new(&stream);
        let aabb = Aabb {
            min: [-0.5, -0.5, -0.5],
            max: [0.5, 0.5, 0.5],
        };
        let d_aabb = DeviceBuffer::from_host(&stream, &[aabb]).expect("aabb");
        let sphere_gas = Accel::custom(
            &optix_ctx,
            &stream,
            &mut scratch,
            &[CustomPrimitives {
                flags: &[GeometryFlags::DISABLE_ANYHIT],
                ..CustomPrimitives::new(&d_aabb)
            }],
            BuildOptions::default(),
        )
        .expect("sphere GAS");
        let expected_handle = sphere_gas.handle();

        let geoms = PackedGeomTable::upload(
            &optix_ctx,
            &stream,
            2,
            &[BatchedGeomDesc {
                gas: &sphere_gas,
                body_id: 1,
                local_pos: [0.0, 0.0, 0.0],
                local_quat_wxyz: [1.0, 0.0, 0.0, 0.0],
                prim_params: [0.5, 0.0, 0.0, 0.0],
                base_color_roughness: [0.5, 0.5, 0.5, 0.5],
                instance_id: 7,
                semantic_id: 1,
                geom_kind: GEOM_KIND_SPHERE,
                metallic: 0.0,
            }],
        )
        .expect("geoms");

        let packer = InstancePackKernel::new(&optix_ctx).expect("packer");
        let d_xpos =
            DeviceBuffer::from_host(&stream, &[[0.0f32, 0.0, 0.0, 0.0], [1.25, -0.5, -2.0, 0.0]])
                .expect("xpos");
        let d_xquat =
            DeviceBuffer::from_host(&stream, &[[1.0f32, 0.0, 0.0, 0.0]; 2]).expect("xquat");
        let mut d_instances =
            DeviceBuffer::<u8>::zeroed(&stream, OPTIX_INSTANCE_BYTES).expect("instances");
        let mut d_status = DeviceBuffer::<u32>::zeroed(&stream, 1).expect("status");

        // Ensure all prior setup transfers are complete before queueing the 250 ms GPU hold.
        stream.synchronize().expect("sync setup");

        let mut hold_ns: u64 = 250_000_000; // 250 ms on GPU `%globaltimer`
        let mut delay_params: [*mut c_void; 1] = [(&raw mut hold_ns).cast::<c_void>()];
        // SAFETY: `delay_ns` takes one `u64` parameter and touches no memory; `delay_mod` stays
        // alive across `stream.synchronize()` below.
        unsafe {
            launch_kernel_on_stream(
                &delay_fn,
                (1, 1, 1),
                (1, 1, 1),
                0,
                &stream,
                &mut delay_params,
            )
        }
        .expect("launch delay_ns");

        assert!(
            !stream.query().expect("query before pack"),
            "stream must be busy inside delay_ns"
        );

        {
            let pose_view =
                BatchedPoseInput::split_buffers(&d_xpos, 0, 4, &d_xquat, 0, 4, 1, 2).unwrap();
            packer
                .pack_instances(
                    &stream,
                    &geoms,
                    pose_view,
                    &mut d_instances,
                    None,
                    1,
                    8,
                    (1, 1, 1),
                    &mut d_status,
                )
                .expect("enqueue pack_instances behind delay_ns");
        }
        // Drop `packer` AND all input buffers while `pack_optix_instances` is still queued behind
        // `delay_ns` on `stream` (Finding 2 regression proof).
        drop(packer);
        drop(geoms);
        drop(d_xpos);
        drop(d_xquat);

        assert!(
            !stream.query().expect("query after drop"),
            "stream must still be in flight after InstancePackKernel and input buffers dropped"
        );

        stream
            .synchronize()
            .expect("pack_optix_instances must complete cleanly after InstancePackKernel drop");

        let raw_inst = d_instances
            .to_host_vec(&stream)
            .expect("read packed OptixInstance");
        assert_eq!(raw_inst.len(), OPTIX_INSTANCE_BYTES);
        let tx = f32::from_ne_bytes(raw_inst[12..16].try_into().unwrap());
        let ty = f32::from_ne_bytes(raw_inst[28..32].try_into().unwrap());
        let tz = f32::from_ne_bytes(raw_inst[44..48].try_into().unwrap());
        let vis_mask = u32::from_ne_bytes(raw_inst[56..60].try_into().unwrap());
        let handle = u64::from_ne_bytes(raw_inst[64..72].try_into().unwrap());
        assert!((tx - 1.25).abs() < 1e-6);
        assert!((ty - (-0.5)).abs() < 1e-6);
        assert!((tz - (-2.0)).abs() < 1e-6);
        assert_eq!(vis_mask, 1); // 1u << (env_id & 7) for env_id = 0
        assert_eq!(handle, expected_handle);
        assert_eq!(d_status.to_host_vec(&stream).unwrap(), [0]);
    }
}
