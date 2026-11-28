//! Host manager for `nv-demo`'s runtime GPU ray-tracing caches (L1.1 Radiance Hash Cache and
//! L1.2 Coarse Analytical Sun-Visibility Cache).
//!
//! What: owns the device-resident VRAM buffers for the multi-resolution world-space radiance hash
//! table (`2^19` slots = `20 MiB`: `rc_keys`, `rc_resolved`, `rc_accum`), the static `512x512`
//! 2D column-span table (`2 MiB`, `sun_cols`), the `256x32x256` 2-bit macro-cell sun-visibility
//! grid (`512 KiB`, `sun_vis`), the `128 B` [`NvCacheDescPod`] device descriptor (`d_desc`), and
//! the NVRTC maintenance kernels (`rc_resolve_kernel`, `sun_vis_sweep_kernel`).
//!
//! Why: decouples bounce-1+ diffuse GI radiance caching and coarse analytical sun-visibility
//! shadow culling from OptiX pipeline code while keeping `LaunchParams` at exactly `752 B` (single
//! `cache_desc_ptr: u64` hook at offset `712`), zero steady-state allocations, and zero mid-frame
//! host synchronization.
//!
//! How: compiles `shaders/cache_desc.cuh` + `shaders/cache_kernels.cu` once via
//! [`crate::gpu_export::load_ptx_cached`]; stages `128 B` descriptor updates through a pinned host
//! buffer (`PinnedHostBuffer` + `Event`) onto `stream`; runs `sun_vis_sweep_kernel` only when
//! `sun_dir` moves by `> 0.05°` or after `sun_cols` is freshly baked; adapts `rc_resolve_kernel`
//! EMA `alpha_min` (`0.05` steady vs `0.35` during smooth `TodTransition`, full `cuMemsetD32Async`
//! reset on discrete sky/sun/wetness jumps).
//!
//! Uses: `bytemuck`, `cuda_bindings`, `cuda_core`, `crate::gpu_export::load_ptx_cached`.
//! Used by: `crate::renderer`.

use std::ffi::c_void;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use cuda_bindings as cu;
use cuda_core::{
    Context as CudaContext, DeviceBuffer, Event, Function, Module, PinnedHostBuffer, Stream,
    launch_kernel_on_stream,
};

/// Shared 128-byte CUDA cache descriptor & inline helper header (`shaders/cache_desc.cuh`).
/// Exported so `renderer.rs` includes its bytes in `raytracer.cu`'s PTX cache key.
pub const CACHE_DESC_CUH: &str = include_str!("../shaders/cache_desc.cuh");

/// Combined standalone NVRTC source for `cache_kernels.cu` (`cache_desc.cuh` prepended so NVRTC
/// compiles with zero filesystem include paths and hashes both files in `ptx_cache_v1`).
const CACHE_KERNELS_CU: &str = concat!(
    include_str!("../shaders/cache_desc.cuh"),
    "\n",
    include_str!("../shaders/cache_kernels.cu")
);

/// Feature bit in [`NvCacheDescPod::rc_flags`] enabling L1.1 radiance hash probing/updating.
pub const CACHE_FLAG_RC: u32 = 1;
/// Feature bit in [`NvCacheDescPod::rc_flags`] enabling L1.2 sun-visibility grid queries.
pub const CACHE_FLAG_SUN_VIS: u32 = 2;

/// Number of L1.1 radiance hash slots (`2^19 = 524,288` slots = `20 MiB` VRAM).
pub const RC_CAPACITY: usize = 1 << 19;
/// Bitmask for L1.1 power-of-two slot indexing (`524,287`).
pub const RC_CAPACITY_MASK: u32 = (RC_CAPACITY as u32) - 1;
/// Default finest world-space radiance cell size near the camera (meters).
pub const RC_BASE_CELL_M: f32 = 0.25;
/// Untouched frame threshold after which `rc_resolve_kernel` evicts a stale radiance slot.
const RC_MAX_AGE: u32 = 120;
/// Steady-state EMA floor for radiance hash updates.
const RC_ALPHA_STEADY: f32 = 0.05;
/// Accelerated EMA floor during smooth TOD crossfades (`sky_blend in (0, 1)`).
const RC_ALPHA_TOD_FADE: f32 = 0.35;

/// Horizontal resolution of the L1.2 static 2D column-span table (`512 x 512`, `2.0 MiB`).
pub const SUN_COL_DIM: u32 = 512;
/// Horizontal macro-cell resolution of the L1.2 2-bit sun-visibility grid (`256 x 256`).
pub const SUN_GRID_XZ: u32 = 256;
/// Vertical macro-cell resolution of the L1.2 2-bit sun-visibility grid (`32`).
pub const SUN_GRID_Y: u32 = 32;
/// Total `u32` words in `sun_vis` (`256 * 32 * 256 / 16 = 131,072` words = `512 KiB`).
pub const SUN_VIS_WORDS: usize =
    ((SUN_GRID_XZ as usize) * (SUN_GRID_Y as usize) * (SUN_GRID_XZ as usize)) / 16;
/// Packed 16-cell `u32` word encoding `NV_SUN_VIS_BOUNDARY (2)` for every macro-cell.
const SUN_VIS_BOUNDARY_WORD: u32 = 0xAAAA_AAAA;

/// Cosine threshold for a `> 0.05°` sun direction change (`cos(0.05°) ≈ 0.999999619`).
const SUN_SWEEP_COS_THRESHOLD: f32 = 0.999_999_62;
/// Cosine threshold for a discrete sun jump invalidating the radiance hash (`~1.8°`).
const RC_RESET_SUN_COS_THRESHOLD: f32 = 0.9995;
/// Discrete wetness jump invalidating the radiance hash.
const RC_RESET_WETNESS_DELTA: f32 = 0.08;

/// Exact 128-byte device cache descriptor matching `struct __align__(16) NvCacheDesc` in
/// `shaders/cache_desc.cuh`.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct NvCacheDescPod {
    pub rc_keys_ptr: u64,
    pub rc_resolved_ptr: u64,
    pub rc_accum_ptr: u64,
    pub rc_capacity_mask: u32,
    pub rc_flags: u32,
    pub rc_base_cell_m: f32,
    pub rc_pixel_angle: f32,
    pub rc_cam_x: f32,
    pub rc_cam_y: f32,
    pub rc_cam_z: f32,
    pub rc_frame_idx: u32,
    pub sun_cols_ptr: u64,
    pub sun_vis_ptr: u64,
    pub sun_origin_x: f32,
    pub sun_origin_y: f32,
    pub sun_origin_z: f32,
    pub sun_cell_xz: f32,
    pub sun_cell_y: f32,
    pub sun_col_cell_xz: f32,
    pub sun_col_y_top: f32,
    pub sun_col_y_min: f32,
    pub sun_grid_xz: u32,
    pub sun_grid_y: u32,
    pub sun_col_dim: u32,
    pub _pad0: u32,
    pub _pad1: u32,
    pub _pad2: u32,
}

const _: () = assert!(std::mem::size_of::<NvCacheDescPod>() == 128);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_keys_ptr) == 0);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_resolved_ptr) == 8);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_accum_ptr) == 16);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_capacity_mask) == 24);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_flags) == 28);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_base_cell_m) == 32);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_pixel_angle) == 36);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_cam_x) == 40);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_cam_y) == 44);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_cam_z) == 48);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, rc_frame_idx) == 52);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_cols_ptr) == 56);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_vis_ptr) == 64);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_origin_x) == 72);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_origin_y) == 76);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_origin_z) == 80);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_cell_xz) == 84);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_cell_y) == 88);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_col_cell_xz) == 92);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_col_y_top) == 96);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_col_y_min) == 100);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_grid_xz) == 104);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_grid_y) == 108);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, sun_col_dim) == 112);
const _: () = assert!(std::mem::offset_of!(NvCacheDescPod, _pad2) == 124);

/// Per-frame inputs consumed by [`GpuRayCache::prepare_frame`].
#[derive(Clone, Copy, Debug)]
pub struct CacheFrameInput {
    pub cam_pos: [f32; 3],
    pub pixel_angle: f32,
    pub frame_idx: u32,
    pub sun_dir: [f32; 3],
    pub sky_mode: u32,
    pub sky_blend: f32,
    pub wetness: f32,
    pub enable_rc: bool,
    pub enable_sun_vis: bool,
}

/// Sanitized L1.2 sun-grid origin, cell extents, and downward bake range derived from scene bounds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SunGridBounds {
    pub origin: [f32; 3],
    pub cell_xz: f32,
    pub cell_y: f32,
    pub col_cell_xz: f32,
    pub col_y_top: f32,
    pub col_y_min: f32,
}

/// Computes sanitized L1.2 macro-grid and column-span geometry covering `[scene_min, scene_max]`.
///
/// Clamps XZ span to `[64 m, 4096 m]` (`cell_xz in [0.25 m, 16.0 m]`) and Y span to `[16 m, 512 m]`
/// (`cell_y in [0.5 m, 16.0 m]`), falling back cleanly to a `1024 x 128 x 1024 m` centered box on
/// non-finite or inverted input bounds.
#[must_use]
pub fn compute_sun_grid_bounds(scene_min: [f32; 3], scene_max: [f32; 3]) -> SunGridBounds {
    let valid = scene_min.iter().all(|v| v.is_finite())
        && scene_max.iter().all(|v| v.is_finite())
        && scene_min[0] <= scene_max[0]
        && scene_min[1] <= scene_max[1]
        && scene_min[2] <= scene_max[2];

    let (min_v, max_v) = if valid {
        (scene_min, scene_max)
    } else {
        ([-512.0, -16.0, -512.0], [512.0, 112.0, 512.0])
    };

    let dx = (max_v[0] - min_v[0]).max(0.0);
    let dy = (max_v[1] - min_v[1]).max(0.0);
    let dz = (max_v[2] - min_v[2]).max(0.0);

    let span_xz = (dx.max(dz) + 16.0).clamp(64.0, 4096.0);
    let cell_xz = (span_xz / (SUN_GRID_XZ as f32)).clamp(0.25, 16.0);
    let total_xz = cell_xz * (SUN_GRID_XZ as f32);

    let cx = 0.5 * (min_v[0] + max_v[0]);
    let cz = 0.5 * (min_v[2] + max_v[2]);
    let origin_x = cx - 0.5 * total_xz;
    let origin_z = cz - 0.5 * total_xz;

    let span_y = (dy + 8.0).clamp(16.0, 512.0);
    let cell_y = (span_y / (SUN_GRID_Y as f32)).clamp(0.5, 16.0);
    let origin_y = min_v[1] - 2.0;
    let grid_top_y = origin_y + cell_y * (SUN_GRID_Y as f32);

    SunGridBounds {
        origin: [origin_x, origin_y, origin_z],
        cell_xz,
        cell_y,
        col_cell_xz: cell_xz * 0.5,
        col_y_top: (max_v[1] + 16.0).max(grid_top_y + 8.0),
        col_y_min: origin_y - 16.0,
    }
}

/// Normalizes a raw sun direction vector into a finite unit vector (fallback `[0.45, 0.72, 0.52]`).
#[inline]
fn normalize_sun_dir(raw: [f32; 3]) -> [f32; 3] {
    if raw.iter().all(|v| v.is_finite()) {
        let len_sq = raw[0] * raw[0] + raw[1] * raw[1] + raw[2] * raw[2];
        if len_sq > 1.0e-10 {
            let inv = len_sq.sqrt().recip();
            return [raw[0] * inv, raw[1] * inv, raw[2] * inv];
        }
    }
    let fb = [0.45_f32, 0.72_f32, 0.52_f32];
    let inv = (fb[0] * fb[0] + fb[1] * fb[1] + fb[2] * fb[2]).sqrt().recip();
    [fb[0] * inv, fb[1] * inv, fb[2] * inv]
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Persistent GPU host manager for the L1.1 radiance hash cache and L1.2 sun-visibility grid.
pub struct GpuRayCache {
    rc_keys: DeviceBuffer<u64>,
    rc_resolved: DeviceBuffer<[u32; 4]>,
    rc_accum: DeviceBuffer<[u32; 4]>,
    sun_cols: DeviceBuffer<[u32; 2]>,
    sun_vis: DeviceBuffer<u32>,
    d_desc: DeviceBuffer<u8>,
    desc_stage: PinnedHostBuffer<u8>,
    desc_done: Event,
    fn_rc_resolve: Function,
    fn_sun_vis_sweep: Function,
    _module: Arc<Module>,
    _cuda: Arc<CudaContext>,
    desc: NvCacheDescPod,
    sun_cols_baked: bool,
    sun_vis_dirty: bool,
    last_sun_dir: Option<[f32; 3]>,
    last_sky_mode: Option<u32>,
    last_wetness: Option<f32>,
    current_alpha_min: f32,
    rc_active_this_frame: bool,
}

impl GpuRayCache {
    /// Compiles `cache_kernels.cu` via disk-cached NVRTC and allocates all persistent L1.1 + L1.2
    /// VRAM buffers (`~22.5 MiB` total) on `stream`.
    pub fn new(ctx: &Arc<CudaContext>, stream: &Arc<Stream>) -> Result<Self, String> {
        let module = crate::gpu_export::load_ptx_cached(
            CACHE_KERNELS_CU,
            "cache_kernels.cu",
            "compute_75",
            &[],
            &[],
            |ptx| {
                ctx.load_module_from_image(ptx)
                    .map_err(|e| format!("cuModuleLoadData(cache_kernels) failed: {e}"))
            },
        )?;
        let fn_rc_resolve = module
            .load_function("rc_resolve_kernel")
            .map_err(|e| format!("load_function rc_resolve_kernel failed: {e}"))?;
        let fn_sun_vis_sweep = module
            .load_function("sun_vis_sweep_kernel")
            .map_err(|e| format!("load_function sun_vis_sweep_kernel failed: {e}"))?;

        let sun_col_elems = (SUN_COL_DIM as usize) * (SUN_COL_DIM as usize);
        let desc_bytes = std::mem::size_of::<NvCacheDescPod>();

        // SAFETY: `rc_keys`, `rc_resolved`, `rc_accum`, `sun_vis`, and `d_desc` are initialized
        // on `stream` via `cuMemsetD32Async` / async upload below before any kernel or raygen
        // reads them; `sun_cols` is written by `__raygen__bake_sun_cols` before `sun_vis_sweep_kernel`.
        let (rc_keys, rc_resolved, rc_accum, sun_cols, sun_vis, d_desc) = unsafe {
            (
                DeviceBuffer::<u64>::uninitialized_async(stream, RC_CAPACITY)
                    .map_err(|e| format!("alloc rc_keys failed: {e}"))?,
                DeviceBuffer::<[u32; 4]>::uninitialized_async(stream, RC_CAPACITY)
                    .map_err(|e| format!("alloc rc_resolved failed: {e}"))?,
                DeviceBuffer::<[u32; 4]>::uninitialized_async(stream, RC_CAPACITY)
                    .map_err(|e| format!("alloc rc_accum failed: {e}"))?,
                DeviceBuffer::<[u32; 2]>::uninitialized_async(stream, sun_col_elems)
                    .map_err(|e| format!("alloc sun_cols failed: {e}"))?,
                DeviceBuffer::<u32>::uninitialized_async(stream, SUN_VIS_WORDS)
                    .map_err(|e| format!("alloc sun_vis failed: {e}"))?,
                DeviceBuffer::<u8>::uninitialized_async(stream, desc_bytes)
                    .map_err(|e| format!("alloc d_desc failed: {e}"))?,
            )
        };

        let desc_stage = PinnedHostBuffer::zeroed(ctx, desc_bytes)
            .map_err(|e| format!("alloc NvCacheDesc pinned staging failed: {e}"))?;
        let desc_done = ctx
            .new_event_with_flags(None)
            .map_err(|e| format!("create NvCacheDesc upload event failed: {e}"))?;

        let default_bounds = compute_sun_grid_bounds([-512.0, -16.0, -512.0], [512.0, 112.0, 512.0]);
        let desc = NvCacheDescPod {
            rc_keys_ptr: rc_keys.cu_deviceptr(),
            rc_resolved_ptr: rc_resolved.cu_deviceptr(),
            rc_accum_ptr: rc_accum.cu_deviceptr(),
            rc_capacity_mask: RC_CAPACITY_MASK,
            rc_flags: 0,
            rc_base_cell_m: RC_BASE_CELL_M,
            rc_pixel_angle: 1.0e-3,
            rc_cam_x: 0.0,
            rc_cam_y: 0.0,
            rc_cam_z: 0.0,
            rc_frame_idx: 0,
            sun_cols_ptr: sun_cols.cu_deviceptr(),
            sun_vis_ptr: sun_vis.cu_deviceptr(),
            sun_origin_x: default_bounds.origin[0],
            sun_origin_y: default_bounds.origin[1],
            sun_origin_z: default_bounds.origin[2],
            sun_cell_xz: default_bounds.cell_xz,
            sun_cell_y: default_bounds.cell_y,
            sun_col_cell_xz: default_bounds.col_cell_xz,
            sun_col_y_top: default_bounds.col_y_top,
            sun_col_y_min: default_bounds.col_y_min,
            sun_grid_xz: SUN_GRID_XZ,
            sun_grid_y: SUN_GRID_Y,
            sun_col_dim: SUN_COL_DIM,
            _pad0: 0,
            _pad1: 0,
            _pad2: 0,
        };

        let mut cache = Self {
            rc_keys,
            rc_resolved,
            rc_accum,
            sun_cols,
            sun_vis,
            d_desc,
            desc_stage,
            desc_done,
            fn_rc_resolve,
            fn_sun_vis_sweep,
            _module: module,
            _cuda: ctx.clone(),
            desc,
            sun_cols_baked: false,
            sun_vis_dirty: true,
            last_sun_dir: None,
            last_sky_mode: None,
            last_wetness: None,
            current_alpha_min: RC_ALPHA_STEADY,
            rc_active_this_frame: false,
        };
        cache.desc.sun_cols_ptr = cache.sun_cols_ptr();
        cache.reset_radiance(stream)?;
        cache.reset_sun_vis_boundary(stream)?;
        cache.upload_desc(stream)?;
        Ok(cache)
    }

    /// Configures L1.2 sun-visibility world bounds for a newly loaded scene, resets the L1.1
    /// radiance cache, marks the `512x512` column-span table dirty for re-bake, and uploads the
    /// updated [`NvCacheDescPod`] so `__raygen__bake_sun_cols` can launch immediately.
    pub fn configure_scene_bounds(
        &mut self,
        stream: &Arc<Stream>,
        scene_min: [f32; 3],
        scene_max: [f32; 3],
    ) -> Result<(), String> {
        let bounds = compute_sun_grid_bounds(scene_min, scene_max);
        self.desc.sun_origin_x = bounds.origin[0];
        self.desc.sun_origin_y = bounds.origin[1];
        self.desc.sun_origin_z = bounds.origin[2];
        self.desc.sun_cell_xz = bounds.cell_xz;
        self.desc.sun_cell_y = bounds.cell_y;
        self.desc.sun_col_cell_xz = bounds.col_cell_xz;
        self.desc.sun_col_y_top = bounds.col_y_top;
        self.desc.sun_col_y_min = bounds.col_y_min;
        self.desc.sun_cols_ptr = self.sun_cols_ptr();
        self.desc.rc_flags = 0;

        self.sun_cols_baked = false;
        self.sun_vis_dirty = true;
        self.last_sun_dir = None;
        self.rc_active_this_frame = false;

        self.reset_radiance(stream)?;
        self.reset_sun_vis_boundary(stream)?;
        self.upload_desc(stream)?;
        Ok(())
    }

    /// Returns `true` when the `512x512` static column-span table needs an OptiX
    /// `__raygen__bake_sun_cols` pass before L1.2 sun visibility can activate.
    #[must_use]
    pub const fn needs_sun_col_bake(&self) -> bool {
        !self.sun_cols_baked
    }

    /// Marks the `512x512` static column-span table freshly baked and schedules a `sun_vis_sweep`
    /// on the next [`Self::prepare_frame`].
    pub fn mark_sun_cols_baked(&mut self) {
        self.sun_cols_baked = true;
        self.sun_vis_dirty = true;
    }

    /// Device pointer to the `512x512` `uint2` (`4 x f16`) column-span buffer (`sun_cols_ptr`).
    #[must_use]
    pub fn sun_cols_ptr(&self) -> u64 {
        self.sun_cols.cu_deviceptr()
    }

    /// Device pointer to the `128 B` [`NvCacheDescPod`] (`Params::cache_desc_ptr`).
    #[must_use]
    pub fn desc_ptr(&self) -> u64 {
        self.d_desc.cu_deviceptr()
    }

    /// Prepares both caches for the upcoming OptiX render launch on `stream` and returns the
    /// device pointer to [`NvCacheDescPod`] (`0` when both caches are disabled).
    ///
    /// - Handles TOD crossfade EMA acceleration (`0.35` when `sky_blend in (0, 1)`) and discrete
    ///   sun/sky/wetness radiance cache resets (`cuMemsetD32Async`).
    /// - Runs `sun_vis_sweep_kernel` (`< 0.4 ms`) only when `sun_dir` moved `> 0.05°` or after a
    ///   fresh column-span bake.
    /// - Uploads the `128 B` [`NvCacheDescPod`] asynchronously via pinned staging (zero host sync).
    pub fn prepare_frame(
        &mut self,
        stream: &Arc<Stream>,
        input: &CacheFrameInput,
    ) -> Result<u64, String> {
        let sun_vis_on = input.enable_sun_vis && self.sun_cols_baked;
        if !input.enable_rc && !sun_vis_on {
            self.rc_active_this_frame = false;
            return Ok(0);
        }

        let sun = normalize_sun_dir(input.sun_dir);
        let safe_blend = if input.sky_blend.is_finite() {
            input.sky_blend.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let safe_wetness = if input.wetness.is_finite() {
            input.wetness.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let in_tod_fade = safe_blend > 1.0e-4 && safe_blend < 0.9999;
        self.current_alpha_min = if in_tod_fade {
            RC_ALPHA_TOD_FADE
        } else {
            RC_ALPHA_STEADY
        };

        if input.enable_rc && !in_tod_fade {
            let sun_jumped = self
                .last_sun_dir
                .is_some_and(|prev| dot3(sun, prev) < RC_RESET_SUN_COS_THRESHOLD);
            let sky_jumped = self
                .last_sky_mode
                .is_some_and(|prev| prev != input.sky_mode);
            let wetness_jumped = self
                .last_wetness
                .is_some_and(|prev| (safe_wetness - prev).abs() > RC_RESET_WETNESS_DELTA);
            if sun_jumped || sky_jumped || wetness_jumped {
                self.reset_radiance(stream)?;
            }
        }

        let mut flags = 0u32;
        if input.enable_rc {
            flags |= CACHE_FLAG_RC;
        }
        if sun_vis_on {
            flags |= CACHE_FLAG_SUN_VIS;
        }
        self.desc.rc_flags = flags;
        self.desc.rc_pixel_angle = if input.pixel_angle.is_finite() && input.pixel_angle > 0.0 {
            input.pixel_angle.clamp(1.0e-5, 0.25)
        } else {
            1.0e-3
        };
        self.desc.rc_cam_x = if input.cam_pos[0].is_finite() {
            input.cam_pos[0]
        } else {
            0.0
        };
        self.desc.rc_cam_y = if input.cam_pos[1].is_finite() {
            input.cam_pos[1]
        } else {
            0.0
        };
        self.desc.rc_cam_z = if input.cam_pos[2].is_finite() {
            input.cam_pos[2]
        } else {
            0.0
        };
        self.desc.rc_frame_idx = input.frame_idx;

        self.upload_desc(stream)?;

        let sun_moved_sweep = self
            .last_sun_dir
            .is_none_or(|prev| dot3(sun, prev) < SUN_SWEEP_COS_THRESHOLD);
        if sun_vis_on && (self.sun_vis_dirty || sun_moved_sweep) {
            self.launch_sun_vis_sweep(stream, sun)?;
            self.sun_vis_dirty = false;
            self.last_sun_dir = Some(sun);
        } else if !sun_vis_on {
            self.last_sun_dir = Some(sun);
        }

        self.last_sky_mode = Some(input.sky_mode);
        self.last_wetness = Some(safe_wetness);
        self.rc_active_this_frame = input.enable_rc;
        Ok(self.desc_ptr())
    }

    /// Launches `rc_resolve_kernel` on `stream` immediately after OptiX RT to merge frame
    /// radiance accumulations and age/evict stale slots (zero host sync).
    pub fn resolve_after_rt(&mut self, stream: &Arc<Stream>) -> Result<(), String> {
        if !self.rc_active_this_frame {
            return Ok(());
        }
        let mut desc_arg = self.desc;
        let mut alpha_arg = self.current_alpha_min;
        let mut max_age_arg = RC_MAX_AGE;
        let mut args: [*mut c_void; 3] = [
            (&raw mut desc_arg).cast(),
            (&raw mut alpha_arg).cast(),
            (&raw mut max_age_arg).cast(),
        ];
        let grid_x = (RC_CAPACITY as u32).div_ceil(256);
        // SAFETY: `fn_rc_resolve` takes `(NvCacheDesc, float, unsigned int)`; all buffers referenced
        // by `desc_arg` (`rc_keys`, `rc_resolved`, `rc_accum`) are owned by `self` and stay live on
        // `stream` through the frame fence, and `args` remain valid through the launch call.
        unsafe {
            launch_kernel_on_stream(
                &self.fn_rc_resolve,
                (grid_x, 1, 1),
                (256, 1, 1),
                0,
                stream,
                &mut args,
            )
            .map_err(|e| format!("launch rc_resolve_kernel failed: {e}"))?;
        }
        Ok(())
    }

    /// Asynchronously clears all L1.1 radiance hash buffers (`rc_keys`, `rc_resolved`, `rc_accum`)
    /// on `stream` via `cuMemsetD32Async` (`< 0.05 ms`, zero host sync).
    pub fn reset_radiance(&mut self, stream: &Arc<Stream>) -> Result<(), String> {
        let cs = stream.cu_stream();
        // SAFETY: each device buffer is owned by `self` with exact `u32` word counts
        // (`RC_CAPACITY * 2` for `u64`, `RC_CAPACITY * 4` for `[u32; 4]`) on the bound context.
        unsafe {
            let rc_k = cu::cuMemsetD32Async(self.rc_keys.cu_deviceptr(), 0, RC_CAPACITY * 2, cs);
            if rc_k != cu::cudaError_enum_CUDA_SUCCESS {
                return Err(format!("cuMemsetD32Async(rc_keys) failed: {rc_k:?}"));
            }
            let rc_r =
                cu::cuMemsetD32Async(self.rc_resolved.cu_deviceptr(), 0, RC_CAPACITY * 4, cs);
            if rc_r != cu::cudaError_enum_CUDA_SUCCESS {
                return Err(format!("cuMemsetD32Async(rc_resolved) failed: {rc_r:?}"));
            }
            let rc_a = cu::cuMemsetD32Async(self.rc_accum.cu_deviceptr(), 0, RC_CAPACITY * 4, cs);
            if rc_a != cu::cudaError_enum_CUDA_SUCCESS {
                return Err(format!("cuMemsetD32Async(rc_accum) failed: {rc_a:?}"));
            }
        }
        Ok(())
    }

    /// Fills `sun_vis` with `NV_SUN_VIS_BOUNDARY` (`0xAAAA_AAAA`) on `stream`.
    fn reset_sun_vis_boundary(&mut self, stream: &Arc<Stream>) -> Result<(), String> {
        // SAFETY: `sun_vis` holds exactly `SUN_VIS_WORDS` `u32` elements owned by `self`.
        let rc = unsafe {
            cu::cuMemsetD32Async(
                self.sun_vis.cu_deviceptr(),
                SUN_VIS_BOUNDARY_WORD,
                SUN_VIS_WORDS,
                stream.cu_stream(),
            )
        };
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("cuMemsetD32Async(sun_vis) failed: {rc:?}"));
        }
        Ok(())
    }

    /// Launches `sun_vis_sweep_kernel` on `stream` with zero atomics (`(8, 32, 1)` x `(32, 8, 1)`).
    fn launch_sun_vis_sweep(&self, stream: &Arc<Stream>, sun: [f32; 3]) -> Result<(), String> {
        let mut desc_arg = self.desc;
        let mut sx = sun[0];
        let mut sy = sun[1];
        let mut sz = sun[2];
        let mut args: [*mut c_void; 4] = [
            (&raw mut desc_arg).cast(),
            (&raw mut sx).cast(),
            (&raw mut sy).cast(),
            (&raw mut sz).cast(),
        ];
        // SAFETY: `fn_sun_vis_sweep` takes `(NvCacheDesc, float, float, float)`; `sun_cols`
        // (`512x512` `uint2`) and `sun_vis` (`131,072` `u32`) are owned by `self` and stay live
        // on `stream` through the frame fence. `SUN_GRID_XZ == 256` is an exact multiple of 32 & 8.
        unsafe {
            launch_kernel_on_stream(
                &self.fn_sun_vis_sweep,
                (SUN_GRID_XZ / 32, SUN_GRID_XZ / 8, 1),
                (32, 8, 1),
                0,
                stream,
                &mut args,
            )
            .map_err(|e| format!("launch sun_vis_sweep_kernel failed: {e}"))?;
        }
        Ok(())
    }

    /// Asynchronously uploads the `128 B` [`NvCacheDescPod`] via pinned staging onto `stream`.
    fn upload_desc(&mut self, stream: &Arc<Stream>) -> Result<(), String> {
        self.desc_done
            .synchronize()
            .map_err(|e| format!("NvCacheDesc staging sync failed: {e}"))?;
        let raw = bytemuck::bytes_of(&self.desc);
        if self.d_desc.len() != raw.len() || self.desc_stage.as_slice().len() != raw.len() {
            return Err("NvCacheDesc buffer size mismatch".to_string());
        }
        self.desc_stage.as_mut_slice().copy_from_slice(raw);
        // SAFETY: `desc_stage` is page-locked memory owned by `self`; we wait on `desc_done`
        // before mutating it again and in `Drop` before freeing it.
        let res = unsafe {
            self.d_desc
                .copy_from_host_async_unchecked(stream, self.desc_stage.as_slice())
        }
        .map_err(|e| format!("NvCacheDesc upload failed: {e}"))
        .and_then(|()| {
            self.desc_done
                .record(stream)
                .map_err(|e| format!("NvCacheDesc event record failed: {e}"))
        });
        if let Err(err) = res {
            stream
                .synchronize()
                .map_err(|s| format!("{err}; stream sync failed: {s}"))?;
            return Err(err);
        }
        Ok(())
    }
}

impl Drop for GpuRayCache {
    fn drop(&mut self) {
        if let Err(err) = self.desc_done.synchronize() {
            eprintln!("nv-demo: GpuRayCache drop desc_done sync failed: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv_cache_desc_abi_matches_cuda_header() {
        assert_eq!(std::mem::size_of::<NvCacheDescPod>(), 128);
        assert_eq!(std::mem::align_of::<NvCacheDescPod>(), 16);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_keys_ptr), 0);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_resolved_ptr), 8);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_accum_ptr), 16);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_capacity_mask), 24);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_flags), 28);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_base_cell_m), 32);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_pixel_angle), 36);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_cam_x), 40);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_cam_y), 44);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_cam_z), 48);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, rc_frame_idx), 52);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_cols_ptr), 56);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_vis_ptr), 64);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_origin_x), 72);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_origin_y), 76);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_origin_z), 80);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_cell_xz), 84);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_cell_y), 88);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_col_cell_xz), 92);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_col_y_top), 96);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_col_y_min), 100);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_grid_xz), 104);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_grid_y), 108);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, sun_col_dim), 112);
        assert_eq!(std::mem::offset_of!(NvCacheDescPod, _pad2), 124);

        // Ensure zero FP64 (`double`) tokens in both shader sources.
        for (name, src) in [
            ("cache_desc.cuh", CACHE_DESC_CUH),
            ("cache_kernels.cu", CACHE_KERNELS_CU),
        ] {
            for line in src.lines() {
                let code = line.split("//").next().unwrap_or("");
                assert!(
                    !code.contains("double"),
                    "FP64 `double` token forbidden in {name}: {line}"
                );
            }
        }
    }

    #[test]
    fn compute_sun_grid_bounds_clamps_and_covers_scene() {
        // City-scale bounds (~1008 m wide, 120 m tall) -> ~4.0 m XZ cells, ~4.0 m Y cells.
        let city = compute_sun_grid_bounds([-504.0, 0.0, -504.0], [504.0, 120.0, 504.0]);
        assert!((city.cell_xz - 4.0).abs() < 1e-4);
        assert!((city.col_cell_xz - 2.0).abs() < 1e-4);
        assert!((city.cell_y - 4.0).abs() < 1e-4);
        assert!((city.origin[0] - (-512.0)).abs() < 1e-4);
        assert!((city.origin[2] - (-512.0)).abs() < 1e-4);
        assert!((city.origin[1] - (-2.0)).abs() < 1e-4);
        assert!(city.col_y_top >= 136.0);
        assert!(city.col_y_min <= -18.0);

        // Tiny Studio Asset Inspector bounds clamp to >= 64 m XZ (0.25 m cells) and >= 16 m Y.
        let tiny = compute_sun_grid_bounds([-2.0, 0.0, -2.0], [2.0, 3.0, 2.0]);
        assert!((tiny.cell_xz - 0.25).abs() < 1e-5);
        assert!((tiny.col_cell_xz - 0.125).abs() < 1e-5);
        assert!((tiny.cell_y - 0.5).abs() < 1e-5);

        // Huge bounds clamp cleanly to 4096 m XZ (16 m cells) and 512 m Y (16 m cells).
        let huge = compute_sun_grid_bounds([-20_000.0, -100.0, -20_000.0], [20_000.0, 5000.0, 20_000.0]);
        assert!((huge.cell_xz - 16.0).abs() < 1e-5);
        assert!((huge.cell_y - 16.0).abs() < 1e-5);

        // Non-finite or inverted bounds fall back safely to finite defaults.
        let bad = compute_sun_grid_bounds([f32::NAN, 10.0, 0.0], [0.0, 0.0, 10.0]);
        assert!(bad.origin.iter().all(|v| v.is_finite()));
        assert!(bad.cell_xz.is_finite() && bad.cell_xz >= 0.25);
        assert!(bad.cell_y.is_finite() && bad.cell_y >= 0.5);
    }

    #[test]
    #[ignore = "requires local NVIDIA GPU + CUDA driver + NVRTC"]
    fn gpu_ray_cache_initializes_and_runs_both_kernels_on_gpu() {
        let ctx = CudaContext::new(0).expect("CUDA context on device 0");
        let stream = ctx.new_stream().expect("CUDA stream");
        let mut cache = GpuRayCache::new(&ctx, &stream).expect("init GpuRayCache");
        assert!(cache.needs_sun_col_bake());
        assert_ne!(cache.sun_cols_ptr(), 0);
        assert_ne!(cache.desc_ptr(), 0);

        cache
            .configure_scene_bounds(&stream, [-500.0, 0.0, -500.0], [500.0, 100.0, 500.0])
            .expect("configure_scene_bounds");
        assert!(cache.needs_sun_col_bake());

        // Zero sun_cols (all 0.0 m flat ground) and mark baked to exercise sun_vis_sweep_kernel.
        // SAFETY: `sun_cols` owns `512 * 512 * 2` `u32` words on `stream`.
        unsafe {
            let rc = cu::cuMemsetD32Async(
                cache.sun_cols_ptr(),
                0,
                (SUN_COL_DIM as usize) * (SUN_COL_DIM as usize) * 2,
                stream.cu_stream(),
            );
            assert_eq!(rc, cu::cudaError_enum_CUDA_SUCCESS);
        }
        cache.mark_sun_cols_baked();
        assert!(!cache.needs_sun_col_bake());

        let ptr = cache
            .prepare_frame(
                &stream,
                &CacheFrameInput {
                    cam_pos: [0.0, 20.0, 0.0],
                    pixel_angle: 1.0e-3,
                    frame_idx: 1,
                    sun_dir: [0.45, 0.72, 0.52],
                    sky_mode: 0,
                    sky_blend: 0.0,
                    wetness: 0.0,
                    enable_rc: true,
                    enable_sun_vis: true,
                },
            )
            .expect("prepare_frame");
        assert_eq!(ptr, cache.desc_ptr());

        cache.resolve_after_rt(&stream).expect("resolve_after_rt");
        stream.synchronize().expect("sync stream");
    }
}
