//! CUDA GPU column-span baker for `csg-scene` R0 [`csg_scene::voxel_volume::VoxelVolume`].
//!
//! **What.** Implements [`GpuVoxelBaker`], which compiles and disk-caches `csg-scene`'s
//! `shaders/voxel_bake.cuh` (`voxel_bake_trace_columns` and `voxel_bake_merge_columns`) via NVRTC
//! and executes the two-pass analytical CSG column-span bake on a dedicated CUDA stream before
//! feeding the unpacked spans into [`csg_scene::voxel_volume::VoxelVolume::from_baked_columns`].
//! **Why.** Baking a full city scene (such as Gundo) on CPU takes ~2 s, stalling Flight Lab
//! auto-planning on cache misses. Offloading the per-column vertical CSG ray trace and exact 1D
//! event-sweep merge to CUDA cuts the bake to ~265 ms while checking GPU overflow counters so any
//! capacity overflow falls back cleanly to exact CPU `VoxelVolume::build` without silent
//! truncation.
//! **How.** [`GpuVoxelBaker::new`] acquires `CudaContext::new(0)`, creates a dedicated CUDA
//! [`cuda_core::Stream`], loads the NVRTC-compiled `CUmodule` through
//! [`crate::gpu_export::load_ptx_cached`] (< 5 ms warm startup), and resolves both kernel
//! entry points via [`crate::frame_plan_runner::load_cuda_fn`].
//! [`GpuVoxelBaker::bake_voxel_volume`] flattens `world` via
//! [`csg_scene::voxel_volume::VoxelBakeInput::from_world`], uploads all input tables (allocating
//! a 1-element zeroed dummy buffer whenever a table is empty so every device pointer is non-null),
//! zeroes only the count/overflow buffers with `cuMemsetD8Async`, launches both passes on
//! `self.stream`, synchronizes once, rejects any non-zero overflow counter, and downloads and
//! unpacks the merged spans into a complete [`csg_scene::voxel_volume::VoxelVolume`].
//! **Uses.** `bytemuck`, `csg_device`, `csg_scene`, `cuda_bindings`, `cuda_core`,
//! `crate::frame_plan_runner::load_cuda_fn`, `crate::gpu_export::load_ptx_cached`.
//! **Used by.** `crate::flight::oracle`.

use std::ffi::c_void;
use std::sync::Arc;

use bytemuck::Pod;
use csg_scene::WorldScene;
use csg_scene::voxel_volume::{
    ColumnSpanPod, VoxelBakeInput, VoxelVolume, VoxelVolumeConfig, voxel_bake_cuh_source,
};
use cuda_bindings as cu;
use cuda_core::{Context as CudaContext, DeviceBuffer, Stream};

use crate::frame_plan_runner::load_cuda_fn;
use crate::gpu_export::load_ptx_cached;

/// CUDA threads per block for both linear 1-thread-per-column voxel bake kernels.
const BLOCK_SIZE: u32 = 128;

/// Target NVRTC virtual architecture shared across `nv-demo` compute kernels.
const NVRTC_ARCH: &str = "compute_75";

/// Upper bound (128 MiB) on per-strip GPU scratch memory (`raw_spans + raw_counts + coord_buf +
/// out_spans + out_counts`) during Z-strip voxel baking so large city worlds never spike VRAM.
const MAX_STRIP_SCRATCH_BYTES: usize = 128 * 1024 * 1024;
/// Minimum strip scratch budget (8 MiB) used when free VRAM is tight so at least one row runs.
const MIN_STRIP_SCRATCH_BYTES: usize = 8 * 1024 * 1024;
/// Granularity (1 MiB) for large buffer growth so multi-megabyte buffers never double in size.
const LARGE_GROW_ALIGN_BYTES: usize = 1024 * 1024;

/// Computes a bounded allocation size for `GrowVoxelBuf`: powers of two below 1 MiB, then 1 MiB
/// alignment so multi-megabyte allocations never double (preventing 4.1 GiB -> 8 GiB OOM spikes).
#[inline]
fn grow_alloc_bytes(bytes: usize) -> usize {
    if bytes < LARGE_GROW_ALIGN_BYTES {
        bytes.max(256).next_power_of_two()
    } else {
        bytes
            .checked_add(LARGE_GROW_ALIGN_BYTES - 1)
            .map_or(bytes, |n| n & !(LARGE_GROW_ALIGN_BYTES - 1))
    }
}

/// Computes the per-column VRAM footprint of all five strip scratch buffers
/// (`raw_spans`, `raw_counts`, `coord_buf`, `out_spans`, `out_counts`).
fn strip_scratch_bytes_per_col(raw_cap: usize, out_cap: usize) -> Result<usize, String> {
    let raw_span_b = checked_bytes::<ColumnSpanPod>(raw_cap, "raw_spans/col")?;
    let coord_elems = raw_cap
        .checked_mul(2)
        .ok_or_else(|| "GPU voxel bake coord_buf/col overflow".to_string())?;
    let coord_b = checked_bytes::<f32>(coord_elems, "coord_buf/col")?;
    let out_span_b = checked_bytes::<ColumnSpanPod>(out_cap, "out_spans/col")?;
    let counts_b = checked_bytes::<u32>(2, "counts/col")?;
    raw_span_b
        .checked_add(coord_b)
        .and_then(|v| v.checked_add(out_span_b))
        .and_then(|v| v.checked_add(counts_b))
        .ok_or_else(|| "GPU voxel bake per-column scratch byte size overflow".to_string())
}

/// Chooses the number of Z-rows (`1..=nz`) baked per GPU strip so the five per-column scratch
/// buffers fit inside `budget_bytes` (`<= min(free_vram / 8, 128 MiB)`).
#[inline]
fn compute_strip_nz(nx: usize, nz: usize, bytes_per_col: usize, budget_bytes: usize) -> usize {
    if nx == 0 || nz == 0 || bytes_per_col == 0 {
        return 1;
    }
    let max_cols = (budget_bytes / bytes_per_col).max(nx);
    (max_cols / nx).clamp(1, nz)
}

/// Queries live free CUDA device memory on the currently bound context and derives a safe scratch
/// budget (`min(free / 8, 128 MiB)`, floored at `8 MiB`).
fn query_strip_scratch_budget_bytes() -> Result<usize, String> {
    let mut free: usize = 0;
    let mut total: usize = 0;
    // SAFETY: caller bound `self.cuda` to the current thread; `free` and `total` are valid out-ptrs.
    let rc = unsafe { cu::cuMemGetInfo_v2(&raw mut free, &raw mut total) };
    if rc != cu::cudaError_enum_CUDA_SUCCESS {
        return Err(format!("cuMemGetInfo_v2 failed ({rc:?})"));
    }
    Ok((free / 8).clamp(MIN_STRIP_SCRATCH_BYTES, MAX_STRIP_SCRATCH_BYTES))
}

/// Appends one unpacked Z-strip's `(strip_offsets, strip_spans)` into the full-volume CSR buffers
/// `(all_offsets, all_spans)`, rebasing offsets by the current total span count.
fn append_unpacked_strip(
    all_offsets: &mut Vec<u32>,
    all_spans: &mut Vec<csg_scene::voxel_volume::ColumnSpan>,
    strip_offsets: &[u32],
    strip_spans: Vec<csg_scene::voxel_volume::ColumnSpan>,
) -> Result<(), String> {
    if strip_offsets.is_empty() {
        return Ok(());
    }
    let base = u32::try_from(all_spans.len()).map_err(|_| {
        format!(
            "GPU voxel bake total span count {} overflows u32",
            all_spans.len()
        )
    })?;
    if all_offsets.is_empty() {
        all_offsets.push(0);
    }
    for &off in &strip_offsets[1..] {
        let rebased = base.checked_add(off).ok_or_else(|| {
            format!("GPU voxel bake column offset overflow (base={base}, strip_off={off})")
        })?;
        all_offsets.push(rebased);
    }
    all_spans.extend(strip_spans);
    Ok(())
}

/// Persistent grow-only VRAM buffer for [`GpuVoxelBaker`], eliminating per-bake `cuMemAllocAsync`
/// / `cuMemFreeAsync` churn across repeated Flight Lab voxel bakes.
#[derive(Default)]
struct GrowVoxelBuf {
    buf: Option<DeviceBuffer<u8>>,
    cap_bytes: usize,
}

impl GrowVoxelBuf {
    /// Ensures at least `bytes` (`>= 1`) of device memory are allocated (dropping the prior buffer
    /// first on growth so peak VRAM never doubles) and returns the non-null device pointer.
    fn ensure_uninit(
        &mut self,
        stream: &Arc<Stream>,
        label: &str,
        bytes: usize,
    ) -> Result<u64, String> {
        if bytes == 0 {
            return Err(format!(
                "GPU voxel bake '{label}' allocation size must be > 0"
            ));
        }
        if bytes > self.cap_bytes || self.buf.is_none() {
            let alloc_bytes = grow_alloc_bytes(bytes);
            // Release old allocation first so reallocation does not transiently double VRAM use;
            // callers synchronize `stream` at the end of every bake/strip before growing.
            self.buf = None;
            self.cap_bytes = 0;
            // SAFETY: every byte read by kernels or host readbacks from this buffer is written
            // first on `stream` via `cuMemcpyHtoDAsync_v2`, `cuMemsetD8Async`, or kernel outputs,
            // and `bake_voxel_volume` / `Drop` synchronize `stream` before reallocation or drop.
            let new_buf = unsafe { DeviceBuffer::<u8>::uninitialized_async(stream, alloc_bytes) }
                .map_err(|e| format!("CUDA alloc '{label}' ({alloc_bytes} B) failed: {e}"))?;
            self.buf = Some(new_buf);
            self.cap_bytes = alloc_bytes;
        }
        self.buf
            .as_ref()
            .map(DeviceBuffer::cu_deviceptr)
            .ok_or_else(|| format!("GPU voxel bake '{label}' device buffer missing"))
    }

    /// Uploads `slice` asynchronously into this persistent buffer (or zeroes a 1-element dummy
    /// region when `slice` is empty so every kernel pointer remains non-null).
    fn upload_or_dummy<T: Pod>(
        &mut self,
        stream: &Arc<Stream>,
        label: &str,
        slice: &[T],
    ) -> Result<u64, String> {
        if slice.is_empty() {
            let dummy_bytes = std::mem::size_of::<T>().max(1);
            let ptr = self.ensure_uninit(stream, label, dummy_bytes)?;
            self.memset_zero_async(stream, label, dummy_bytes)?;
            return Ok(ptr);
        }
        let bytes: &[u8] = bytemuck::cast_slice(slice);
        let ptr = self.ensure_uninit(stream, label, bytes.len())?;
        // SAFETY: `ptr` owns at least `bytes.len()` 256-byte-aligned device bytes on `stream`,
        // and `bytes` points to valid initialized `Pod` host memory live across the copy.
        let rc = unsafe {
            cu::cuMemcpyHtoDAsync_v2(ptr, bytes.as_ptr().cast(), bytes.len(), stream.cu_stream())
        };
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("cuMemcpyHtoDAsync_v2('{label}') failed ({rc:?})"));
        }
        Ok(ptr)
    }

    /// Asynchronously zeroes the first `bytes` of this persistent buffer on `stream`.
    fn memset_zero_async(
        &self,
        stream: &Stream,
        label: &str,
        bytes: usize,
    ) -> Result<(), String> {
        if bytes > self.cap_bytes {
            return Err(format!(
                "GPU voxel bake '{label}' memset size {bytes} B exceeds capacity {} B",
                self.cap_bytes
            ));
        }
        let ptr = self
            .buf
            .as_ref()
            .map(DeviceBuffer::cu_deviceptr)
            .ok_or_else(|| format!("GPU voxel bake '{label}' buffer not allocated"))?;
        // SAFETY: `ptr` owns at least `bytes` valid device bytes on `stream`.
        let rc = unsafe { cu::cuMemsetD8Async(ptr, 0u8, bytes, stream.cu_stream()) };
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("cuMemsetD8Async('{label}') failed ({rc:?})"));
        }
        Ok(())
    }

    /// Downloads a single `u32` after `stream` has been synchronized.
    fn download_u32(&self, label: &str) -> Result<u32, String> {
        let size = std::mem::size_of::<u32>();
        if size > self.cap_bytes {
            return Err(format!(
                "GPU voxel bake '{label}' download exceeds capacity {} B",
                self.cap_bytes
            ));
        }
        let ptr = self
            .buf
            .as_ref()
            .map(DeviceBuffer::cu_deviceptr)
            .ok_or_else(|| format!("GPU voxel bake '{label}' buffer not allocated"))?;
        let mut val = 0u32;
        // SAFETY: caller synchronized `stream`, `ptr` owns >= 4 device bytes, and `val` is writable.
        let rc = unsafe { cu::cuMemcpyDtoH_v2((&raw mut val).cast(), ptr, size) };
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("cuMemcpyDtoH_v2('{label}') failed ({rc:?})"));
        }
        Ok(val)
    }

    /// Downloads `count` elements of `T: Pod` into reusable host scratch `out` after `stream` sync.
    fn download_into<T: Pod>(
        &self,
        label: &str,
        count: usize,
        out: &mut Vec<T>,
    ) -> Result<(), String> {
        let bytes = checked_bytes::<T>(count, label)?;
        out.resize(count, T::zeroed());
        if bytes == 0 {
            return Ok(());
        }
        if bytes > self.cap_bytes {
            return Err(format!(
                "GPU voxel bake '{label}' download size {bytes} B exceeds capacity {} B",
                self.cap_bytes
            ));
        }
        let ptr = self
            .buf
            .as_ref()
            .map(DeviceBuffer::cu_deviceptr)
            .ok_or_else(|| format!("GPU voxel bake '{label}' buffer not allocated"))?;
        let raw: &mut [u8] = bytemuck::cast_slice_mut(out.as_mut_slice());
        // SAFETY: caller synchronized `stream`, `ptr` owns >= `raw.len()` device bytes, and `raw`
        // points to `raw.len()` writable `Pod` host bytes.
        let rc = unsafe { cu::cuMemcpyDtoH_v2(raw.as_mut_ptr().cast(), ptr, raw.len()) };
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("cuMemcpyDtoH_v2('{label}') failed ({rc:?})"));
        }
        Ok(())
    }
}

/// All 18 persistent grow-only VRAM buffers and reusable host readback scratch vectors owned by
/// [`GpuVoxelBaker`], eliminating per-bake GPU allocation/free churn once warm.
#[derive(Default)]
struct VoxelBakeBuffers {
    grid: GrowVoxelBuf,
    items: GrowVoxelBuf,
    unbounded: GrowVoxelBuf,
    tile_starts: GrowVoxelBuf,
    tile_items: GrowVoxelBuf,
    compounds: GrowVoxelBuf,
    ops: GrowVoxelBuf,
    prims: GrowVoxelBuf,
    aux: GrowVoxelBuf,
    guards: GrowVoxelBuf,
    repeats: GrowVoxelBuf,
    raw_spans: GrowVoxelBuf,
    raw_counts: GrowVoxelBuf,
    coords: GrowVoxelBuf,
    out_spans: GrowVoxelBuf,
    out_counts: GrowVoxelBuf,
    raw_overflow: GrowVoxelBuf,
    out_overflow: GrowVoxelBuf,
    host_out_spans: Vec<ColumnSpanPod>,
    host_out_counts: Vec<u32>,
}

/// Reusable CUDA driver baker executing `csg-scene`'s two-pass `voxel_bake.cuh` kernels.
///
/// Why: holding the primary CUDA context, a dedicated stream, the disk-cached `CUmodule`, and all
/// 18 grow-only VRAM buffers across Auto-Plan jobs amortizes NVRTC compilation to < 5 ms and
/// eliminates steady-state VRAM alloc/free churn while keeping the background
/// `"nv-flight-planner"` thread isolated from the OptiX render stream.
pub struct GpuVoxelBaker {
    // Dropped before `stream` and `cuda` (and after `Drop::drop` synchronizes `self.stream`).
    buffers: VoxelBakeBuffers,
    cuda: Arc<CudaContext>,
    stream: Arc<Stream>,
    module: cu::CUmodule,
    trace_fn: cu::CUfunction,
    merge_fn: cu::CUfunction,
}

// SAFETY: `CUmodule` and `CUfunction` belong to `self.cuda`, `Arc<CudaContext>` and `Arc<Stream>`
// are `Send`, every method binds `self.cuda` to the calling thread before invoking CUDA driver
// APIs, and `Drop` binds `self.cuda` before unloading `self.module`.
unsafe impl Send for GpuVoxelBaker {}

impl GpuVoxelBaker {
    /// Initializes CUDA context 0, creates a dedicated stream, compiles or loads the cached
    /// `voxel_bake.cuh` PTX module, and resolves `voxel_bake_trace_columns` and
    /// `voxel_bake_merge_columns`.
    ///
    /// Why: fails with a descriptive `String` on machines without a CUDA driver, GPU, or NVRTC
    /// runtime so [`crate::flight::oracle`] can fall back transparently to CPU
    /// [`VoxelVolume::build`].
    ///
    /// # Errors
    /// Returns an error if CUDA context/stream initialization, NVRTC compilation, PTX module
    /// loading, or kernel symbol lookup fails.
    pub fn new() -> Result<Self, String> {
        let cuda = CudaContext::new(0)
            .map_err(|e| format!("CUDA context 0 initialization failed: {e}"))?;
        cuda.bind_to_thread()
            .map_err(|e| format!("CUDA bind_to_thread failed: {e}"))?;
        let stream = cuda
            .new_stream()
            .map_err(|e| format!("CUDA voxel bake stream creation failed: {e}"))?;

        let src = voxel_bake_cuh_source(csg_device::CSG_EVAL_CUH);
        let module = load_ptx_cached(&src, "voxel_bake.cu", NVRTC_ARCH, &[], &[], |ptx| {
            let mut m: cu::CUmodule = std::ptr::null_mut();
            // SAFETY: `ptx` is a NUL-terminated PTX image produced by NVRTC or the verified disk
            // cache, and `cuda` is bound to the current thread.
            let rc = unsafe { cu::cuModuleLoadData(&mut m, ptx.as_ptr().cast()) };
            if rc != cu::cudaError_enum_CUDA_SUCCESS || m.is_null() {
                return Err(format!("cuModuleLoadData(voxel_bake.cu) failed ({rc:?})"));
            }
            Ok(m)
        })?;

        let trace_fn = match load_cuda_fn(module, "voxel_bake_trace_columns") {
            Ok(f) => f,
            Err(err) => {
                unload_module_best_effort(module, "init error");
                return Err(err);
            }
        };
        let merge_fn = match load_cuda_fn(module, "voxel_bake_merge_columns") {
            Ok(f) => f,
            Err(err) => {
                unload_module_best_effort(module, "init error");
                return Err(err);
            }
        };

        Ok(Self {
            buffers: VoxelBakeBuffers::default(),
            cuda,
            stream,
            module,
            trace_fn,
            merge_fn,
        })
    }

    /// Bakes a complete [`VoxelVolume`] for `world` using CUDA for the per-column CSG ray trace
    /// and deterministic 1D event-sweep merge, then builds the sparse ESDF bricks via
    /// [`VoxelVolume::from_baked_columns`].
    ///
    /// Why: keeps column-span semantics bit-identical to CPU `VoxelVolume::build` while detecting
    /// any GPU raw-span, retrace, or merged-span overflow explicitly via device counters so callers
    /// fall back to exact CPU baking rather than accepting truncated geometry.
    ///
    /// # Errors
    /// Returns an error if `world` produces an empty grid, CUDA allocation/transfer/launch fails,
    /// any GPU span overflow counter is non-zero, or column unpacking/volume assembly fails.
    pub fn bake_voxel_volume(
        &mut self,
        world: &WorldScene,
        cfg: &VoxelVolumeConfig,
    ) -> Result<VoxelVolume, String> {
        self.cuda
            .bind_to_thread()
            .map_err(|e| format!("CUDA bind_to_thread failed before voxel bake: {e}"))?;
        let budget = query_strip_scratch_budget_bytes()?;
        self.bake_voxel_volume_with_budget(world, cfg, budget)
    }

    /// Internal entry point for [`Self::bake_voxel_volume`] parameterized by `scratch_budget_bytes`
    /// so tests can force multi-strip baking on small synthetic scenes and verify bit-identity.
    fn bake_voxel_volume_with_budget(
        &mut self,
        world: &WorldScene,
        cfg: &VoxelVolumeConfig,
        scratch_budget_bytes: usize,
    ) -> Result<VoxelVolume, String> {
        self.cuda
            .bind_to_thread()
            .map_err(|e| format!("CUDA bind_to_thread failed before voxel bake: {e}"))?;

        let input = VoxelBakeInput::from_world(world, cfg);
        let nx = input.grid.col_nx as usize;
        let nz = input.grid.col_nz as usize;
        let total_cols = nx
            .checked_mul(nz)
            .ok_or_else(|| format!("GPU voxel bake column count overflow ({nx} x {nz})"))?;
        if total_cols == 0 || !input.bounds.is_finite() || input.bounds.is_empty() {
            return Err("GPU voxel bake received empty world bounds or zero columns".to_string());
        }

        let raw_cap = input.grid.raw_cap as usize;
        let out_cap = input.grid.out_cap as usize;
        if raw_cap == 0 || out_cap == 0 {
            return Err(format!(
                "GPU voxel bake received zero span capacity (raw_cap={raw_cap}, out_cap={out_cap})"
            ));
        }

        let lib = &world.library;
        let mut compound_count = u32::try_from(lib.compounds.len()).map_err(|_| {
            format!(
                "GPU voxel bake compound count {} overflows u32",
                lib.compounds.len()
            )
        })?;

        // Upload static world tables once; only the 64 B `VoxelBakeGridPod` updates per Z-strip.
        let mut p_items = self
            .buffers
            .items
            .upload_or_dummy(&self.stream, "items", &input.items)?;
        let mut p_unbounded = self.buffers.unbounded.upload_or_dummy(
            &self.stream,
            "unbounded_items",
            &input.unbounded_items,
        )?;
        let mut p_tile_starts = self.buffers.tile_starts.upload_or_dummy(
            &self.stream,
            "tile_starts",
            &input.tile_starts,
        )?;
        let mut p_tile_items = self.buffers.tile_items.upload_or_dummy(
            &self.stream,
            "tile_items",
            &input.tile_items,
        )?;

        let mut p_compounds =
            self.buffers
                .compounds
                .upload_or_dummy(&self.stream, "compounds", &lib.compounds)?;
        let mut p_ops = self
            .buffers
            .ops
            .upload_or_dummy(&self.stream, "ops", &lib.ops)?;
        let mut p_prims = self
            .buffers
            .prims
            .upload_or_dummy(&self.stream, "prims", &lib.prims)?;
        let mut p_aux = self
            .buffers
            .aux
            .upload_or_dummy(&self.stream, "aux_planes", &lib.aux_planes)?;
        let mut p_guards = self
            .buffers
            .guards
            .upload_or_dummy(&self.stream, "guard_aabbs", &lib.guard_aabbs)?;
        let mut p_repeats = self
            .buffers
            .repeats
            .upload_or_dummy(&self.stream, "repeats", &lib.repeats)?;

        // Partition `0..nz` into Z-strips sized to fit `scratch_budget_bytes` so large city scenes
        // (e.g. Marina del Rey) stay well within GPU VRAM instead of allocating multi-GiB scratch.
        let bytes_per_col = strip_scratch_bytes_per_col(raw_cap, out_cap)?;
        let strip_nz = compute_strip_nz(nx, nz, bytes_per_col, scratch_budget_bytes);
        let max_strip_cols = nx.checked_mul(strip_nz).ok_or_else(|| {
            format!("GPU voxel bake strip column count overflow ({nx} x {strip_nz})")
        })?;
        let max_raw_spans_elems = max_strip_cols
            .checked_mul(raw_cap)
            .ok_or_else(|| "GPU voxel bake raw_spans element count overflow".to_string())?;
        let max_coord_elems = max_raw_spans_elems
            .checked_mul(2)
            .ok_or_else(|| "GPU voxel bake coord_buf element count overflow".to_string())?;
        let max_out_spans_elems = max_strip_cols
            .checked_mul(out_cap)
            .ok_or_else(|| "GPU voxel bake out_spans element count overflow".to_string())?;

        let max_raw_spans_bytes =
            checked_bytes::<ColumnSpanPod>(max_raw_spans_elems, "raw_spans")?;
        let max_raw_counts_bytes = checked_bytes::<u32>(max_strip_cols, "raw_counts")?;
        let max_coord_bytes = checked_bytes::<f32>(max_coord_elems, "coord_buf")?;
        let max_out_spans_bytes =
            checked_bytes::<ColumnSpanPod>(max_out_spans_elems, "out_spans")?;
        let max_out_counts_bytes = checked_bytes::<u32>(max_strip_cols, "out_counts")?;
        let u32_bytes = std::mem::size_of::<u32>();

        let mut p_raw_spans =
            self.buffers
                .raw_spans
                .ensure_uninit(&self.stream, "raw_spans", max_raw_spans_bytes)?;
        let mut p_raw_counts =
            self.buffers
                .raw_counts
                .ensure_uninit(&self.stream, "raw_counts", max_raw_counts_bytes)?;
        let mut p_coords =
            self.buffers
                .coords
                .ensure_uninit(&self.stream, "coord_buf", max_coord_bytes)?;
        let mut p_out_spans =
            self.buffers
                .out_spans
                .ensure_uninit(&self.stream, "out_spans", max_out_spans_bytes)?;
        let mut p_out_counts =
            self.buffers
                .out_counts
                .ensure_uninit(&self.stream, "out_counts", max_out_counts_bytes)?;
        let mut p_raw_overflow = self.buffers.raw_overflow.ensure_uninit(
            &self.stream,
            "overflow_count",
            u32_bytes,
        )?;
        let mut p_out_overflow = self.buffers.out_overflow.ensure_uninit(
            &self.stream,
            "out_overflow_count",
            u32_bytes,
        )?;

        let mut all_col_offsets = Vec::with_capacity(total_cols + 1);
        all_col_offsets.push(0u32);
        let mut all_spans = Vec::new();

        for z0 in (0..nz).step_by(strip_nz) {
            let cur_nz = (nz - z0).min(strip_nz);
            let cur_cols = nx * cur_nz;
            let cur_cols_u32 = u32::try_from(cur_cols).map_err(|_| {
                format!("GPU voxel bake strip column count {cur_cols} overflows u32")
            })?;
            let cur_counts_bytes = checked_bytes::<u32>(cur_cols, "strip_counts")?;
            let cur_out_spans_elems = cur_cols * out_cap;

            // Shift only `col_origin_z` and `col_nz`; `tile_origin_z` stays at the full-world tile
            // grid origin so every column looks up the exact same spatial tile as a single launch.
            let mut strip_grid = input.grid;
            strip_grid.col_origin_z =
                input.grid.col_origin_z + (z0 as f32) * input.grid.col_step_m;
            strip_grid.col_nz = cur_nz as u32;
            let grid_slice = [strip_grid];
            let mut p_grid = self
                .buffers
                .grid
                .upload_or_dummy(&self.stream, "grid", &grid_slice)?;

            self.buffers
                .raw_counts
                .memset_zero_async(&self.stream, "raw_counts", cur_counts_bytes)?;
            self.buffers
                .out_counts
                .memset_zero_async(&self.stream, "out_counts", cur_counts_bytes)?;
            self.buffers
                .raw_overflow
                .memset_zero_async(&self.stream, "overflow_count", u32_bytes)?;
            self.buffers.out_overflow.memset_zero_async(
                &self.stream,
                "out_overflow_count",
                u32_bytes,
            )?;

            let blocks = cur_cols_u32.div_ceil(BLOCK_SIZE);

            let mut trace_args: [*mut c_void; 15] = [
                (&raw mut p_grid).cast(),
                (&raw mut p_items).cast(),
                (&raw mut p_unbounded).cast(),
                (&raw mut p_tile_starts).cast(),
                (&raw mut p_tile_items).cast(),
                (&raw mut p_compounds).cast(),
                (&raw mut p_ops).cast(),
                (&raw mut p_prims).cast(),
                (&raw mut p_aux).cast(),
                (&raw mut p_guards).cast(),
                (&raw mut p_repeats).cast(),
                (&raw mut compound_count).cast(),
                (&raw mut p_raw_spans).cast(),
                (&raw mut p_raw_counts).cast(),
                (&raw mut p_raw_overflow).cast(),
            ];

            // SAFETY: `self.trace_fn` is `voxel_bake_trace_columns` from `voxel_bake.cuh`, which
            // accepts these exact 15 parameters. Every pointer targets a live, non-null device
            // buffer sized for `cur_cols <= max_strip_cols`, `trace_args` points into live stack
            // variables for the call duration, and `self.stream` is synchronized before readback.
            let rc_trace = unsafe {
                cu::cuLaunchKernel(
                    self.trace_fn,
                    blocks,
                    1,
                    1,
                    BLOCK_SIZE,
                    1,
                    1,
                    0,
                    self.stream.cu_stream(),
                    trace_args.as_mut_ptr(),
                    std::ptr::null_mut(),
                )
            };
            if rc_trace != cu::cudaError_enum_CUDA_SUCCESS {
                sync_stream_on_error(&self.stream, "voxel_bake_trace_columns launch error");
                return Err(format!(
                    "cuLaunchKernel(voxel_bake_trace_columns) failed ({rc_trace:?})"
                ));
            }

            let mut merge_args: [*mut c_void; 7] = [
                (&raw mut p_grid).cast(),
                (&raw mut p_raw_spans).cast(),
                (&raw mut p_raw_counts).cast(),
                (&raw mut p_coords).cast(),
                (&raw mut p_out_spans).cast(),
                (&raw mut p_out_counts).cast(),
                (&raw mut p_out_overflow).cast(),
            ];

            // SAFETY: `self.merge_fn` is `voxel_bake_merge_columns` from `voxel_bake.cuh`, ordered
            // strictly after `voxel_bake_trace_columns` on `self.stream`. Every buffer is live and
            // sized for `cur_cols <= max_strip_cols`, and `self.stream` is synchronized below.
            let rc_merge = unsafe {
                cu::cuLaunchKernel(
                    self.merge_fn,
                    blocks,
                    1,
                    1,
                    BLOCK_SIZE,
                    1,
                    1,
                    0,
                    self.stream.cu_stream(),
                    merge_args.as_mut_ptr(),
                    std::ptr::null_mut(),
                )
            };
            if rc_merge != cu::cudaError_enum_CUDA_SUCCESS {
                sync_stream_on_error(&self.stream, "voxel_bake_merge_columns launch error");
                return Err(format!(
                    "cuLaunchKernel(voxel_bake_merge_columns) failed ({rc_merge:?})"
                ));
            }

            self.stream
                .synchronize()
                .map_err(|e| format!("CUDA voxel bake stream synchronize failed: {e}"))?;

            let raw_ovf = self.buffers.raw_overflow.download_u32("overflow_count")?;
            let out_ovf = self
                .buffers
                .out_overflow
                .download_u32("out_overflow_count")?;
            if raw_ovf > 0 || out_ovf > 0 {
                return Err(format!(
                    "GPU voxel bake overflow (raw={raw_ovf}, merged={out_ovf})"
                ));
            }

            self.buffers.out_spans.download_into(
                "out_spans",
                cur_out_spans_elems,
                &mut self.buffers.host_out_spans,
            )?;
            self.buffers.out_counts.download_into(
                "out_counts",
                cur_cols,
                &mut self.buffers.host_out_counts,
            )?;

            let (strip_offsets, strip_spans) = VoxelVolume::unpack_gpu_baked_columns(
                &self.buffers.host_out_spans,
                &self.buffers.host_out_counts,
                out_cap,
            )
            .map_err(|e| format!("GPU voxel bake column unpack failed: {e}"))?;
            append_unpacked_strip(
                &mut all_col_offsets,
                &mut all_spans,
                &strip_offsets,
                strip_spans,
            )?;
        }

        VoxelVolume::from_baked_columns(
            input.bounds,
            None,
            nx,
            nz,
            all_col_offsets,
            all_spans,
            *cfg,
        )
        .map_err(|e| format!("GPU voxel volume construction failed: {e}"))
    }
}

impl Drop for GpuVoxelBaker {
    fn drop(&mut self) {
        if !self.module.is_null() && self.cuda.bind_to_thread().is_ok() {
            if let Err(err) = self.stream.synchronize() {
                eprintln!("nv-demo: GpuVoxelBaker stream synchronize on drop failed ({err})");
            }
            unload_module_best_effort(self.module, "drop");
            self.module = std::ptr::null_mut();
        }
    }
}

/// Unloads a loaded `CUmodule` on an error or drop path without panicking.
fn unload_module_best_effort(module: cu::CUmodule, context: &str) {
    // SAFETY: `module` was created via `cuModuleLoadData` on the currently bound CUDA context and
    // is unloaded at most once.
    let rc = unsafe { cu::cuModuleUnload(module) };
    if rc != cu::cudaError_enum_CUDA_SUCCESS {
        eprintln!("nv-demo: GpuVoxelBaker cuModuleUnload({context}) failed ({rc:?})");
    }
}

/// Synchronizes `stream` before dropping local device allocations on a mid-bake error path.
fn sync_stream_on_error(stream: &Stream, context: &str) {
    if let Err(err) = stream.synchronize() {
        eprintln!("nv-demo: GpuVoxelBaker stream synchronize after {context} failed ({err})");
    }
}

/// Computes `count * size_of::<T>()` with explicit overflow checking.
fn checked_bytes<T>(count: usize, label: &str) -> Result<usize, String> {
    count.checked_mul(std::mem::size_of::<T>()).ok_or_else(|| {
        format!(
            "GPU voxel bake '{label}' byte size overflow ({count} x {} B)",
            std::mem::size_of::<T>()
        )
    })
}

#[cfg(test)]
mod tests {
    use csg_core::{CsgNode, Mat3x4, MaterialId, SemanticId, Vec3, semantic};
    use csg_scene::voxel_volume::{COARSE_VOXEL_M, VoxelVolume, VoxelVolumeConfig};
    use csg_scene::{Assembly, Instance, WorldScene, inst_flags};

    use super::GpuVoxelBaker;

    fn add_box(
        world: &mut WorldScene,
        name: &str,
        min: Vec3,
        max: Vec3,
        sem: SemanticId,
    ) {
        let half = (max - min) * 0.5;
        let center = (min + max) * 0.5;
        let node = CsgNode::box3([half.x, half.y, half.z], MaterialId(1), sem);
        let lods = world.library.compile_lods(&node, &[0.0]);
        let asm = Assembly::from_compiled(name, lods, &world.library);
        let id = world.register_assembly(asm);
        let mut inst = Instance::new(id, Mat3x4::translate(center));
        inst.flags = inst_flags::DEFAULT_STATIC;
        world.add_static(inst);
    }

    #[test]
    #[ignore = "requires CUDA runtime"]
    fn gpu_voxel_baker_matches_cpu_voxel_volume_on_synthetic_scene() {
        let mut world = WorldScene::new(32.0);
        add_box(
            &mut world,
            "ground",
            Vec3::new(0.0, -4.0, 0.0),
            Vec3::new(24.0, 0.0, 24.0),
            semantic::GROUND,
        );
        add_box(
            &mut world,
            "road",
            Vec3::new(8.0, -1.0, 0.0),
            Vec3::new(16.0, 1.0, 24.0),
            semantic::ROAD,
        );
        add_box(
            &mut world,
            "building_west",
            Vec3::new(1.0, 0.0, 4.0),
            Vec3::new(7.0, 12.0, 20.0),
            semantic::BUILDING,
        );
        add_box(
            &mut world,
            "building_east",
            Vec3::new(17.0, 0.0, 4.0),
            Vec3::new(23.0, 10.0, 20.0),
            semantic::BUILDING,
        );
        add_box(
            &mut world,
            "water",
            Vec3::new(24.0, -4.0, 0.0),
            Vec3::new(36.0, 0.0, 24.0),
            semantic::WATER,
        );
        add_box(
            &mut world,
            "bridge",
            Vec3::new(24.0, 6.0, 8.0),
            Vec3::new(36.0, 7.0, 16.0),
            semantic::ROAD,
        );

        let mut baker = GpuVoxelBaker::new().expect("GpuVoxelBaker::new must succeed with CUDA");

        // 1. Coarse axis-aligned build: GPU and CPU spans and ESDF must match bit-for-bit,
        //    including identical BLAKE3 hashes.
        let coarse_cfg = VoxelVolumeConfig {
            ceiling_margin_m: 12.0,
            adaptive_refinement: false,
            ..VoxelVolumeConfig::default()
        };
        let cpu_coarse = VoxelVolume::build(&world, None, coarse_cfg);
        let gpu_coarse = baker
            .bake_voxel_volume(&world, &coarse_cfg)
            .expect("GPU coarse voxel bake must succeed");

        assert_eq!(gpu_coarse.bounds(), cpu_coarse.bounds());
        assert_eq!(gpu_coarse.grid_dims(), cpu_coarse.grid_dims());
        assert_eq!(
            gpu_coarse.hash(),
            cpu_coarse.hash(),
            "axis-aligned GPU and CPU VoxelVolumes must yield identical BLAKE3 hashes"
        );

        let (nx, ny, nz) = cpu_coarse.grid_dims();
        let b = cpu_coarse.bounds();
        for iz in 0..nz {
            let z = b.min.z + (iz as f32 + 0.5) * COARSE_VOXEL_M;
            for ix in 0..nx {
                let x = b.min.x + (ix as f32 + 0.5) * COARSE_VOXEL_M;
                assert_eq!(
                    gpu_coarse.column_spans(x, z),
                    cpu_coarse.column_spans(x, z),
                    "column_spans mismatch at ({ix}, {iz})"
                );
            }
        }

        for iz in (0..nz).step_by(2) {
            for iy in (0..ny).step_by(2) {
                for ix in (0..nx).step_by(2) {
                    let p = Vec3::new(
                        b.min.x + ix as f32 + 0.37,
                        b.min.y + iy as f32 + 0.61,
                        b.min.z + iz as f32 + 0.23,
                    );
                    let diff = (gpu_coarse.distance(p) - cpu_coarse.distance(p)).abs();
                    assert!(
                        diff < 1.0e-4,
                        "distance mismatch at {p:?}: gpu={} cpu={} (diff={diff})",
                        gpu_coarse.distance(p),
                        cpu_coarse.distance(p)
                    );
                }
            }
        }

        // 2. Default adaptive config (exact config used by CsgSceneOracle): bounds, column_spans,
        //    and ESDF distance must match cleanly.
        let default_cfg = VoxelVolumeConfig::default();
        let cpu_def = VoxelVolume::build(&world, None, default_cfg);
        let gpu_def = baker
            .bake_voxel_volume(&world, &default_cfg)
            .expect("GPU default adaptive voxel bake must succeed");
        assert_eq!(gpu_def.bounds(), cpu_def.bounds());
        for iz in 0..nz {
            let z = cpu_def.bounds().min.z + (iz as f32 + 0.5) * COARSE_VOXEL_M;
            for ix in 0..nx {
                let x = cpu_def.bounds().min.x + (ix as f32 + 0.5) * COARSE_VOXEL_M;
                assert_eq!(
                    gpu_def.column_spans(x, z),
                    cpu_def.column_spans(x, z),
                    "adaptive column_spans mismatch at ({ix}, {iz})"
                );
            }
        }
        for iz in (0..nz).step_by(3) {
            for iy in (0..18).step_by(3) {
                for ix in (0..nx).step_by(3) {
                    let p = Vec3::new(
                        cpu_def.bounds().min.x + ix as f32 + 0.25,
                        cpu_def.bounds().min.y + iy as f32 + 0.5,
                        cpu_def.bounds().min.z + iz as f32 + 0.75,
                    );
                    let diff = (gpu_def.distance(p) - cpu_def.distance(p)).abs();
                    assert!(
                        diff < 1.0e-3,
                        "adaptive distance mismatch at {p:?}: gpu={} cpu={} (diff={diff})",
                        gpu_def.distance(p),
                        cpu_def.distance(p)
                    );
                }
            }
        }

        // 3. Forced multi-strip baking (tiny budget => multiple Z-strips) must stay bit-identical
        //    to both single-strip GPU and CPU `VoxelVolume::build`.
        let gpu_striped = baker
            .bake_voxel_volume_with_budget(&world, &default_cfg, 64 * 1024)
            .expect("multi-strip GPU voxel bake must succeed");
        assert_eq!(gpu_striped.bounds(), cpu_def.bounds());
        for iz in 0..nz {
            let z = cpu_def.bounds().min.z + (iz as f32 + 0.5) * COARSE_VOXEL_M;
            for ix in 0..nx {
                let x = cpu_def.bounds().min.x + (ix as f32 + 0.5) * COARSE_VOXEL_M;
                assert_eq!(
                    gpu_striped.column_spans(x, z),
                    cpu_def.column_spans(x, z),
                    "multi-strip column_spans mismatch at ({ix}, {iz})"
                );
            }
        }
    }

    #[test]
    fn strip_budget_caps_large_city_scratch_and_avoids_pow2_doubling() {
        use super::{
            LARGE_GROW_ALIGN_BYTES, MAX_STRIP_SCRATCH_BYTES, append_unpacked_strip,
            compute_strip_nz, grow_alloc_bytes, strip_scratch_bytes_per_col,
        };
        use csg_scene::voxel_volume::{ColumnSpan, VoxelClass};

        // Large allocations align to 1 MiB instead of doubling (4.1 GiB must NOT become 8 GiB).
        let four_point_one_gib = 4 * 1024 * 1024 * 1024 + 100 * 1024 * 1024;
        assert_eq!(grow_alloc_bytes(four_point_one_gib), four_point_one_gib);
        assert_eq!(
            grow_alloc_bytes(LARGE_GROW_ALIGN_BYTES + 1),
            2 * LARGE_GROW_ALIGN_BYTES
        );
        assert_eq!(grow_alloc_bytes(300), 512);

        // Marina-del-Rey-scale grid (~1600x1600 cols, raw_cap=256, out_cap=64) stays <= 128 MiB.
        let bpc = strip_scratch_bytes_per_col(256, 64).expect("per-col bytes");
        let strip_nz = compute_strip_nz(1600, 1600, bpc, MAX_STRIP_SCRATCH_BYTES);
        assert!(
            (1..1600).contains(&strip_nz),
            "expected chunked strips, got {strip_nz}"
        );
        assert!(
            1600 * strip_nz * bpc <= MAX_STRIP_SCRATCH_BYTES,
            "strip scratch exceeded 128 MiB budget"
        );

        // Verify multi-strip CSR offset rebasing.
        let s0 = ColumnSpan { y0: 0.0, y1: 1.0, class: VoxelClass::Ground };
        let s1 = ColumnSpan { y0: 1.0, y1: 5.0, class: VoxelClass::Building };
        let s2 = ColumnSpan { y0: 0.0, y1: 2.0, class: VoxelClass::Road };
        let mut offsets = vec![0u32];
        let mut spans = Vec::new();
        append_unpacked_strip(&mut offsets, &mut spans, &[0, 1, 2], vec![s0, s1]).unwrap();
        append_unpacked_strip(&mut offsets, &mut spans, &[0, 0, 1], vec![s2]).unwrap();
        assert_eq!(offsets, vec![0, 1, 2, 2, 3]);
        assert_eq!(spans, vec![s0, s1, s2]);
    }
}
