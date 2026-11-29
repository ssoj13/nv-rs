//! 100% scene-agnostic `csg-rs` host lifecycle, per-compound OptiX GAS cache, progress reporting,
//! and zero-churn GPU instance/material uploads.
//!
//! What: loads any registered [`csg_scene::SceneModule`] from [`csg_scenes::default_scene_registry`]
//! (`Gundo`, `GundoOSM`, `Marina del Rey`, `SF House of AI`, `Studio Asset Inspector`, or future
//! scenes), caches one non-compacted custom-primitive GAS per unique `GpuCompound` across split
//! SBT offsets (`8` RPN / `10` single-prim & `PURE_UNION` / `12` exact `FIRST_HIT_UNION` / `14`
//! smooth-Boolean SDF / `16` hardware RT-Core `RoadTerrainTile` sub-patch multi-AABB),
//! streams live build/upload/GAS milestones through [`CsgGpuHost::sync_with_rich_progress`], and
//! refreshes material palettes, articulated crowds, and Frenet traffic in-place with zero
//! steady-state GPU buffer reallocations.
//! Why: keeps `nv-demo` decoupled from scene-specific geometry, coordinates, or rails while
//! delivering smooth frame times across 10k-100k+ CSG instances and visible UI feedback during
//! heavy OSM/procedural scene builds.
//! How: maintains a bounded CPU `SceneBuilt` LRU cache, persistent grow-only VRAM pools
//! (`GrowDeviceBuffer`), dual pinned DMA staging buffers for `TrafficOnly` prefix streaming,
//! P41/P42 category filtering (`apply_semantic_filter`: hardware IAS visibility masks for semantic
//! and OSM classes + device partial bitset), `instance_obj_keys` for P42 logical object axes and
//! multi-part selection, and O(1) GPU pick resolution (`resolve_picked_csg`).
//! Uses: `csg_core`, `csg_actors`, `csg_scene`, `csg_scenes`, `cuda_core`, `cuda_bindings`,
//! `optix`, `crate::app_events`, `crate::pick`, `crate::sdg_export`, `crate::semantic_filter`.
//! Used by: `crate::renderer`, `crate::cuda_crowd`, `crate::ui`, `crate::main`.

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::marker::PhantomData;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use bytemuck::Pod;
use cuda_bindings as cu;
use cuda_core::{Context as CudaContext, DeviceBuffer, Stream};
use optix::{
    Aabb, Accel, BuildOptions, CustomPrimitives, DeviceContext, GeometryFlags, Instance, Keys,
    Scratch,
};

use csg_actors::{
    ArchetypeKind, CrowdSim, CsgRayOccluder, RayOccluder, SdgActorRecord, SdgCamera, SdgProjection,
    Vec3 as ActorVec3, extract_sdg_frame,
};
use csg_core::abi::{compound_flags, opcode, prim_flags, prim_kind};
use csg_core::math::{Aabb as CsgAabb, Mat3x4, Vec3};
use csg_core::road_tile::{RoadTileAuxLayout, morton2d};
use csg_core::{CompiledLibrary, CompoundId, GpuAabb, GpuCompound, GpuOp, GpuPrim, GpuRepeat};
use csg_scene::traffic::{TrafficVehicleId, hazard_state};
use csg_scene::traffic_gpu::{TRAFFIC_SLOTS_PER_VEHICLE, TrafficGpuScene};
use csg_scene::{
    AssemblyPart, AssetParamMap, CameraPose as CsgCameraPose, CameraView, DYNAMIC_INST_BIT,
    DetailTier, GpuInstance, GpuMaterial, InstanceProvenance, LodConfig, MAT_OVERRIDE_NONE,
    OBJECT_ID_NONE, OsmElemKind, OsmFeatureClass, PackedGpuScene, PackedInstanceSource, RailSpec,
    SHADOW_GUARD_MIN_DIAMETER, SceneBuildConfig, SceneBuilt, SceneCacheKey, SceneDescriptor,
    SceneDiskCache, SceneHints, SceneRegistry, SceneViewpoint, TimeOfDay, WorldScene,
    crowd_actor_mounts, default_orbit_mount, encode_dynamic_inst_id, encode_static_inst_id,
    find_crowd_actor_for_inst, inst_flags, is_dynamic_inst_id, kind_name,
    list_possess_targets_with_crowd, lookup_instance_and_assembly, part_role,
    resolve_possess_attach, resolve_possess_attach_vehicle, resolve_possess_pose_with_crowd,
};

use crate::app_events::{
    BuildEtaTracker, EnginePhase, PossessAdas, PossessInfo, SceneBuildProgress, SceneCacheStats,
    SceneLoadSource, SimTelemetry,
};
use crate::cuda_crowd::{CrowdLodParams, CudaCrowdBackend};
use crate::cuda_traffic::{
    CudaTrafficBackend, TRAFFIC_BIND_NON_IDENTITY, TrafficScatterBindingPod,
    compute_local_xform_from_world,
};
use crate::renderer::{CameraFrame, CameraProjection};
use crate::sdg_export::{ActiveCrowdBackend, ActiveTrafficBackend};
use crate::semantic_filter as sf;

/// SBT hit-group offset for general multi-op CSG RPN (`__intersection__csg` + `__closesthit__csg`,
/// paired with shadow hit group `CSG_SBT_OFFSET + 1` under `SBT_STRIDE = 2`).
pub const CSG_SBT_OFFSET: u32 = 8;

/// SBT hit-group offset for ultra-lean single-primitive & Multi-AABB `PURE_UNION` CSG
/// (`__intersection__csg_prim` + `__closesthit__csg`, paired with shadow hit group
/// `CSG_SBT_PRIM_OFFSET + 1` under `SBT_STRIDE = 2`).
pub const CSG_SBT_PRIM_OFFSET: u32 = 10;

/// SBT hit-group offset for Multi-AABB `FIRST_HIT_UNION` CSG (overlapping / touching parts):
/// `__intersection__csg_union_part` + `__closesthit__csg`, shadow group at `+ 1`. A separate group
/// because the exact per-part rule needs far more registers than `__intersection__csg_prim`.
pub const CSG_SBT_UNION_OFFSET: u32 = 12;

/// SBT hit-group offset for smooth-Boolean CSG compounds (`compound_flags::HAS_SMOOTH_BOOL`):
/// strict IEEE-754 FP32 `__intersection__csg_sdf` (in `csg_sdf.cu`) + `__closesthit__csg`, paired
/// with shadow hit group `CSG_SBT_SDF_OFFSET + 1` (15) under `SBT_STRIDE = 2`.
pub const CSG_SBT_SDF_OFFSET: u32 = 14;

/// SBT hit-group offset for hardware RT-Core adaptive `8x8` / `16x16`-cell sub-patch
/// `RoadTerrainTile` GASes (`__intersection__csg_road` + `__closesthit__csg`, paired with shadow
/// hit group `CSG_SBT_ROAD_OFFSET + 1` (17) under `SBT_STRIDE = 2`).
pub const CSG_SBT_ROAD_OFFSET: u32 = 16;

/// OptiX visibility mask bit for primary/bounce radiance, probe, and SDG rays (`bit 0`).
/// Mirrors `NV_VIS_MASK_RADIANCE` in `shaders/raytracer.cu`.
pub const VIS_MASK_RADIANCE: u8 = 0x01;

/// OptiX visibility mask bit for shadow rays (`bit 1`, cleared when `inst_flags::CAST_SHADOW` is
/// clear so hardware RT Cores skip non-shadow-casters in 0 SM cycles).
/// Mirrors `NV_VIS_MASK_SHADOW` in `shaders/raytracer.cu`.
pub const VIS_MASK_SHADOW: u8 = 0x02;

/// OptiX visibility mask bit for static scene geometry (`bit 2`, cleared on dynamic
/// `DYNAMIC`/`MOTION_BLUR`/`CROWD_BONE` instances so `__raygen__bake_sun_cols` skips cars and
/// pedestrians in hardware RT Cores). Mirrors `NV_VIS_MASK_STATIC` in `shaders/raytracer.cu`.
pub const VIS_MASK_STATIC: u8 = 0x04;

/// Computes the unfiltered OptiX visibility mask for a visible CSG instance from its `GpuInstance`
/// `flags`, partitioning the lower bits into radiance (`0x01`), shadow (`0x02`), and static
/// sun-column bake (`0x04`) while preserving `LINES_OCCLUDER_MASK` (`0x80`).
#[inline]
pub const fn csg_instance_base_mask(flags: u32) -> u8 {
    let mut mask = sf::LINES_OCCLUDER_MASK | VIS_MASK_RADIANCE;
    if (flags & inst_flags::CAST_SHADOW) != 0 {
        mask |= VIS_MASK_SHADOW;
    }
    if (flags & (inst_flags::DYNAMIC | inst_flags::MOTION_BLUR | inst_flags::CROWD_BONE)) == 0 {
        mask |= VIS_MASK_STATIC;
    }
    mask
}

/// Shift for standard `8x8`-cell (`32x32 m` on `4 m` tiles) sub-patches on hilly `RoadTerrainTile`
/// GASes (`113x113` -> `15x15 = 225` patches). Mirrors adaptive `shift = 3u/4u` in `raytracer.cu`.
const ROAD_PATCH_SHIFT_8: u32 = 3;

/// Cell stride for standard `8x8`-cell sub-patches (`1 << 3 = 8`).
#[cfg(test)]
const ROAD_PATCH_CELLS: u32 = 1 << ROAD_PATCH_SHIFT_8;

/// Shift for coarse `16x16`-cell (`64x64 m` on `4 m` tiles) sub-patches on flat coastal
/// `RoadTerrainTile` GASes (`y_max_eff - min_cell_ymin < 2.5 m`, e.g. Marina del Rey), cutting
/// BVH leaf count ~4x (`<= 8x8 = 64` patches) for grazing camera rays.
const ROAD_PATCH_SHIFT_16: u32 = 4;

/// Vertical relief threshold (m) below which a `RoadTerrainTile` uses `16x16`-cell sub-patches.
const ROAD_FLAT_RELIEF_THRESHOLD_M: f32 = 2.5;

/// High-bit tag in `CustomPrimitives::primitive_offset` selecting `16x16`-cell sub-patches on
/// `CSG_SBT_ROAD_OFFSET` (SBT 16/17). Mirrors `NV_ROAD_PATCH_16_BIT` in `shaders/raytracer.cu`.
const CSG_ROAD_PATCH_16_BIT: u32 = 1u32 << 31;

/// High-bit tag packed into `CustomPrimitives::primitive_offset` for Multi-AABB `FINITE_REPEAT`
/// leaves on `CSG_SBT_UNION_OFFSET` (SBT 12), leaving bit 31 clear for pure-prim `FirstHitUnion`
/// (`optixGetPrimitiveIndex() == global prim_idx`) with zero extra instructions on its fast path.
/// Mirrors `NV_CSG_LEAF_EXT_BIT` in `shaders/raytracer.cu`.
const CSG_LEAF_EXT_BIT: u32 = 1u32 << 31;

/// Bit 30 tag paired with [`CSG_LEAF_EXT_BIT`] indicating per-cell expanded repeat AABBs; clear
/// indicates 1 tight AABB per `FINITE_REPEAT` op. Mirrors `NV_CSG_LEAF_PER_CELL_BIT`.
const CSG_LEAF_PER_CELL_BIT: u32 = 1u32 << 30;

/// Maximum expanded per-cell repeat AABBs per compound GAS; larger or non-disjoint repeat grids
/// use 1 AABB per `FINITE_REPEAT` (`RepeatAabbMode::PerRepeat`) so GAS build memory stays bounded.
const MAX_REPEAT_CELL_AABBS: usize = 256;

/// OptiX instance flag disabling any-hit programs on opaque CSG instances.
const OPTIX_INST_DISABLE_ANYHIT: u32 = optix::INSTANCE_FLAG_DISABLE_ANYHIT;

/// Maximum cached `SceneBuilt` entries retained across scene/road-mode switches.
const SCENE_LRU_MAX_ENTRIES: usize = 4;

/// Maximum combined estimated CPU byte budget for the `SceneBuilt` LRU cache (`512 MiB`).
const SCENE_LRU_MAX_BYTES: usize = 512 * 1024 * 1024;

/// Maximum total resident GPU scene slots (active + cached) retained for `< 5 ms` hot switches
/// between two scenes (e.g. `GundoOSM <-> Marina del Rey`) with 0 H2D uploads and 0 GAS rebuilds.
const GPU_SCENE_CACHE_MAX_SLOTS: usize = 2;

/// Combined VRAM byte budget (`128 MiB`) across active + cached GPU scene GASes and static buffers.
const GPU_SCENE_CACHE_MAX_BYTES: usize = 128 * 1024 * 1024;

/// Half extent (m) of the local AABB given to an `UNBOUNDED` compound (ground, ocean). It must
/// exceed any camera-to-compound-origin distance plus the `CSG_VIEW_FAR_M` view range on the
/// largest maps; one oversized box costs nothing because every ray enters an unbounded
/// primitive anyway.
const UNBOUNDED_COMPOUND_HALF_EXTENT_M: f32 = 10_000.0;

/// Far plane / omnidirectional radius (m) of the CSG packing view.
const CSG_VIEW_FAR_M: f32 = 1500.0;

/// Maps a packed CSG compound id to `(gas_index, visible)`. Every packed slot must yield exactly
/// one OptiX instance, because the CUDA crowd scatter writes
/// `d_optix_instances[classic_count + packed_slot]`; a compound without a GAS (a partially failed
/// `spawn_crowd_stress`) becomes an invisible placeholder on GAS 0. `None` when no GAS exists.
#[inline]
const fn optix_slot_gas(cid: usize, gas_count: usize) -> Option<(usize, bool)> {
    if cid < gas_count {
        Some((cid, true))
    } else if gas_count > 0 {
        Some((0, false))
    } else {
        None
    }
}

/// Maps a 1-based `scene_idx` (`csg_mode`) to a registry index, rejecting out-of-range values
/// (for example a persisted index after the registry shrank) instead of loading another scene.
fn registry_index_for_scene(scene_idx: u32, reg_count: usize) -> Result<usize, String> {
    if reg_count == 0 {
        return Err("CSG SceneRegistry is empty".to_string());
    }
    let idx = (scene_idx as usize).checked_sub(1).ok_or_else(|| {
        "CSG scene index 0 is the classic stage, not a registry scene".to_string()
    })?;
    if idx >= reg_count {
        return Err(format!(
            "CSG scene index {scene_idx} is out of range (registry has {reg_count} scenes)"
        ));
    }
    Ok(idx)
}

/// How `FINITE_REPEAT` ops of a multi-AABB union or standalone repeat compound are represented
/// as OptiX custom-primitive AABBs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RepeatAabbMode {
    /// Every repeat's child fits strictly inside `(-half_cell, +half_cell)` and total cells across
    /// all repeats in the compound are `<= MAX_REPEAT_CELL_AABBS`: one tight AABB per cell.
    PerCell,
    /// One tight compound-local AABB per `FINITE_REPEAT` op (for large `> 256`-cell grids or
    /// touching/overlapping repeat cells). `first_repeat` is the base index for contiguous
    /// `PURE_UNION` repeat inputs.
    PerRepeat { first_repeat: u32 },
}

/// Validated compound-local geometry metadata for one `GpuRepeat` entry.
#[derive(Clone, Copy, Debug)]
struct RepeatGeomInfo {
    fwd_xform: Mat3x4,
    cell_size: [f32; 3],
    count: [u32; 3],
    child_min: Vec3,
    child_max: Vec3,
    cells_disjoint: bool,
    cell_count: usize,
}

impl RepeatGeomInfo {
    /// Exact tight compound-local AABB enclosing all `nx * ny * nz` copies of `child`.
    fn overall_aabb(&self) -> Aabb {
        let half_cell = Vec3::new(
            0.5 * self.cell_size[0],
            0.5 * self.cell_size[1],
            0.5 * self.cell_size[2],
        );
        let half_grid = Vec3::new(
            half_cell.x * self.count[0] as f32,
            half_cell.y * self.count[1] as f32,
            half_cell.z * self.count[2] as f32,
        );
        let inst_min = -half_grid + half_cell + self.child_min;
        let inst_max = half_grid - half_cell + self.child_max;
        sanitized_csg_aabb(self.fwd_xform.xform_aabb(CsgAabb::new(inst_min, inst_max)))
    }

    /// Appends one tight compound-local AABB per cell in `(iz * ny + iy) * nx + ix` order,
    /// matching `nv_csg_trace_repeat_cell` in `shaders/raytracer.cu`.
    fn push_cell_aabbs(&self, out: &mut Vec<Aabb>) {
        let [sx, sy, sz] = self.cell_size;
        let [nx, ny, nz] = self.count;
        let half_grid = Vec3::new(
            0.5 * sx * nx as f32,
            0.5 * sy * ny as f32,
            0.5 * sz * nz as f32,
        );
        out.reserve(self.cell_count);
        for iz in 0..nz {
            let cz = -half_grid.z + (iz as f32 + 0.5) * sz;
            for iy in 0..ny {
                let cy = -half_grid.y + (iy as f32 + 0.5) * sy;
                for ix in 0..nx {
                    let cx = -half_grid.x + (ix as f32 + 0.5) * sx;
                    let center = Vec3::new(cx, cy, cz);
                    let local = CsgAabb::new(center + self.child_min, center + self.child_max);
                    out.push(sanitized_csg_aabb(self.fwd_xform.xform_aabb(local)));
                }
            }
        }
    }
}

/// Extracts finite compound-local bounds and cell-disjointness for `lib.repeats[rep_idx]`.
fn repeat_geom_info(lib: &CompiledLibrary, rep_idx: u32) -> Option<RepeatGeomInfo> {
    let rep = lib.repeats.get(rep_idx as usize)?;
    let child = lib.compounds.get(rep.child_compound as usize)?;
    if (child.flags & (compound_flags::UNBOUNDED | compound_flags::HAS_SMOOTH_BOOL)) != 0 {
        return None;
    }
    let [nx, ny, nz] = rep.count;
    if nx == 0 || ny == 0 || nz == 0 {
        return None;
    }
    let cell_count = (nx as usize)
        .checked_mul(ny as usize)?
        .checked_mul(nz as usize)?;
    if cell_count == 0 {
        return None;
    }
    let sx = rep.cell_size[0].abs();
    let sy = rep.cell_size[1].abs();
    let sz = rep.cell_size[2].abs();
    if !sx.is_finite()
        || !sy.is_finite()
        || !sz.is_finite()
        || sx < 1.0e-5
        || sy < 1.0e-5
        || sz < 1.0e-5
    {
        return None;
    }
    let child_finite = (0..3).all(|j| {
        child.aabb_min[j].is_finite()
            && child.aabb_max[j].is_finite()
            && child.aabb_min[j] <= child.aabb_max[j]
    });
    if !child_finite {
        return None;
    }
    let fwd_xform = Mat3x4(rep.inv_xform).invert()?;
    if !fwd_xform.0.iter().all(|v| v.is_finite()) {
        return None;
    }
    let child_min = Vec3::from_arr(child.aabb_min);
    let child_max = Vec3::from_arr(child.aabb_max);
    let half_cell = Vec3::new(0.5 * sx, 0.5 * sy, 0.5 * sz);
    let half_grid = Vec3::new(
        half_cell.x * nx as f32,
        half_cell.y * ny as f32,
        half_cell.z * nz as f32,
    );
    let overall = fwd_xform.xform_aabb(CsgAabb::new(
        -half_grid + half_cell + child_min,
        half_grid - half_cell + child_max,
    ));
    if !overall.is_finite() || overall.is_empty() {
        return None;
    }
    let cells_disjoint = child_min.x > -half_cell.x
        && child_max.x < half_cell.x
        && child_min.y > -half_cell.y
        && child_max.y < half_cell.y
        && child_min.z > -half_cell.z
        && child_max.z < half_cell.z;
    Some(RepeatGeomInfo {
        fwd_xform,
        cell_size: [sx, sy, sz],
        count: [nx, ny, nz],
        child_min,
        child_max,
        cells_disjoint,
        cell_count,
    })
}

/// Validated header/layout metadata for partitioning a `SINGLE_PRIM` `ROAD_TERRAIN_TILE`
/// primitive into `patch_cols * patch_rows` tight `8x8` or `16x16`-cell hardware RT-Core
/// sub-patch AABBs.
#[derive(Clone, Copy, Debug)]
struct RoadTileSubPatchInfo {
    aux_offset: usize,
    layout: RoadTileAuxLayout,
    min_x: f32,
    min_z: f32,
    cell_x: f32,
    cell_z: f32,
    y_floor: f32,
    y_max_eff: f32,
    patch_shift: u32,
    patch_cols: u32,
    patch_rows: u32,
    fwd_xform: Option<Mat3x4>,
}

impl RoadTileSubPatchInfo {
    /// Emits `patch_cols * patch_rows` tight compound-local AABBs in `(pz * patch_cols + px)`
    /// row-major order, matching `__intersection__csg_road[_shadow]` in `shaders/raytracer.cu`.
    fn push_patch_aabbs(&self, aux_planes: &[[f32; 4]], out: &mut Vec<Aabb>) {
        let grid_nx = self.layout.grid_nx as u32;
        let grid_nz = self.layout.grid_nz as u32;
        let patch_cells = 1u32 << self.patch_shift;
        let cell_base = self.aux_offset + self.layout.cell_base;
        let min_y_hi = (self.y_floor + 0.1).min(self.y_max_eff);
        out.reserve((self.patch_cols as usize) * (self.patch_rows as usize));
        for pz in 0..self.patch_rows {
            let iz0 = pz * patch_cells;
            let iz1 = (iz0 + patch_cells).min(grid_nz);
            let z0 = self.min_z + (iz0 as f32) * self.cell_z;
            let z1 = self.min_z + (iz1 as f32) * self.cell_z;
            for px in 0..self.patch_cols {
                let ix0 = px * patch_cells;
                let ix1 = (ix0 + patch_cells).min(grid_nx);
                let x0 = self.min_x + (ix0 as f32) * self.cell_x;
                let x1 = self.min_x + (ix1 as f32) * self.cell_x;

                let mut raw_ymax = f32::NEG_INFINITY;
                for iz in iz0..iz1 {
                    for ix in ix0..ix1 {
                        let cell_idx = cell_base + (morton2d(ix, iz) as usize);
                        let cy = aux_planes
                            .get(cell_idx)
                            .map_or(self.y_max_eff, |w| w[1]);
                        if cy.is_finite() {
                            raw_ymax = raw_ymax.max(cy);
                        } else {
                            raw_ymax = self.y_max_eff;
                        }
                    }
                }
                let patch_ymax = if raw_ymax.is_finite() {
                    raw_ymax.clamp(min_y_hi, self.y_max_eff)
                } else {
                    self.y_max_eff
                };
                let local = CsgAabb::new(
                    Vec3::new(x0, self.y_floor, z0),
                    Vec3::new(x1, patch_ymax, z1),
                );
                let world = match self.fwd_xform {
                    Some(fwd) => fwd.xform_aabb(local),
                    None => local,
                };
                out.push(sanitized_csg_aabb(world));
            }
        }
    }
}

/// Decodes and validates a `ROAD_TERRAIN_TILE` primitive's `aux_planes` header and Morton cell
/// table for adaptive sub-patch multi-AABB GAS packing (`16x16` cells when tile relief
/// `y_max_eff - min_cell_ymin < 2.5 m`, else `8x8` cells). Returns `None` for non-road or
/// malformed tiles.
fn road_tile_sub_patch_info(lib: &CompiledLibrary, prim_idx: u32) -> Option<RoadTileSubPatchInfo> {
    let prim = lib.prims.get(prim_idx as usize)?;
    if prim.kind != prim_kind::ROAD_TERRAIN_TILE {
        return None;
    }
    let aux_offset = prim.aux_offset as usize;
    let aux_end = aux_offset.checked_add(prim.aux_count as usize)?;
    let aux = lib.aux_planes.get(aux_offset..aux_end)?;
    let layout = RoadTileAuxLayout::decode(aux)?;
    let aux0 = aux.first()?;
    let aux1 = aux.get(1)?;
    let [min_x, min_z, cell_x, cell_z] = *aux0;
    let [y_floor, _inv_lip, y_max_eff, _dims] = *aux1;
    if !min_x.is_finite()
        || !min_z.is_finite()
        || !cell_x.is_finite()
        || !cell_z.is_finite()
        || !y_floor.is_finite()
        || !y_max_eff.is_finite()
        || cell_x <= 1.0e-6
        || cell_z <= 1.0e-6
        || y_max_eff <= y_floor + 1.0e-6
    {
        return None;
    }
    let grid_nx = layout.grid_nx as u32;
    let grid_nz = layout.grid_nz as u32;
    let cell_base = aux_offset + layout.cell_base;
    let mut min_cell_ymin = f32::INFINITY;
    for iz in 0..grid_nz {
        for ix in 0..grid_nx {
            let cell_idx = cell_base + (morton2d(ix, iz) as usize);
            if let Some(w) = lib.aux_planes.get(cell_idx)
                && w[0].is_finite()
            {
                min_cell_ymin = min_cell_ymin.min(w[0]);
            }
        }
    }
    let patch_shift = if min_cell_ymin.is_finite()
        && (y_max_eff - min_cell_ymin) < ROAD_FLAT_RELIEF_THRESHOLD_M
    {
        ROAD_PATCH_SHIFT_16
    } else {
        ROAD_PATCH_SHIFT_8
    };
    let patch_cells = 1u32 << patch_shift;
    let patch_cols = grid_nx.div_ceil(patch_cells);
    let patch_rows = grid_nz.div_ceil(patch_cells);
    if patch_cols == 0 || patch_rows == 0 {
        return None;
    }
    let fwd_xform = if (prim.flags & prim_flags::IDENTITY) != 0 {
        None
    } else {
        let fwd = Mat3x4(prim.inv_xform).invert()?;
        if !fwd.0.iter().all(|v| v.is_finite()) {
            return None;
        }
        Some(fwd)
    };
    Some(RoadTileSubPatchInfo {
        aux_offset,
        layout,
        min_x,
        min_z,
        cell_x,
        cell_z,
        y_floor,
        y_max_eff,
        patch_shift,
        patch_cols,
        patch_rows,
        fwd_xform,
    })
}

/// OptiX GAS build strategy chosen for a compiled CSG compound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompoundGasPlan {
    /// Single primitive (`op_count == 1`, `PUSH_PRIM`) -> 1-AABB GAS with `primitive_offset = prim_idx`, SBT 10.
    SinglePrim { prim_idx: u32 },
    /// Standalone `ROAD_TERRAIN_TILE` (`op_count == 1`, `PUSH_PRIM`) -> `patch_cols * patch_rows`
    /// tight adaptive `8x8` (`primitive_offset = 0`) or `16x16`-cell (`primitive_offset =
    /// CSG_ROAD_PATCH_16_BIT`) sub-patch AABBs inside the SAME terrain GAS, SBT 16.
    RoadTileSubPatches {
        prim_idx: u32,
        grid_nx: u32,
        grid_nz: u32,
        patch_shift: u32,
        patch_cols: u32,
        patch_rows: u32,
    },
    /// Pure union of `count >= 2` contiguous finite primitives (no `FINITE_REPEAT`) -> `count`-AABB
    /// hardware BVH GAS with `primitive_offset = first_prim`, SBT 10.
    MultiAabbUnion { first_prim: u32, count: usize },
    /// Same GAS for a `FIRST_HIT_UNION` (overlapping / touching parts, no `FINITE_REPEAT`), SBT 12:
    /// the per-part program hides internal faces (`csg_union_part_hit`).
    FirstHitUnion { first_prim: u32, count: usize },
    /// Standalone `FINITE_REPEAT` (`op_count == 1`) with strictly disjoint cells (`2..=256`):
    /// per-cell tight AABB hardware BVH on SBT 12 (`primitive_offset = CSG_LEAF_EXT_BIT | CSG_LEAF_PER_CELL_BIT`).
    StandaloneRepeatCells { repeat_idx: u32, cell_count: usize },
    /// `PURE_UNION` containing `>= 1` `FINITE_REPEAT` (and `prim_count >= 0` contiguous `PUSH_PRIM`s).
    /// When `prim_count > 0`, builds ONE GAS with 2 build inputs (`sbt_offset = 10`: Input 0 = bare
    /// prims on ultra-lean SBT 10, Input 1 = repeat/cell leaves on SBT 12); when `prim_count == 0`,
    /// builds 1 input directly on SBT 12.
    PureUnionWithRepeats {
        first_prim: u32,
        prim_count: usize,
        repeat_mode: RepeatAabbMode,
        repeat_aabb_count: usize,
    },
    /// `FIRST_HIT_UNION` containing `>= 1` `FINITE_REPEAT` (and `>= 0` `PUSH_PRIM`s):
    /// single build input on SBT 12 packing all `PUSH_PRIM` and repeat/cell AABBs in `ops` order.
    FirstHitUnionWithRepeats {
        repeat_mode: RepeatAabbMode,
        total_aabb_count: usize,
    },
    /// Smooth-Boolean compound (`HAS_SMOOTH_BOOL`) -> 1-AABB GAS with `primitive_offset = 0`, SBT 14
    /// (`__intersection__csg_sdf` in strict-FP32 `csg_sdf.cu`).
    SmoothSdf,
    /// General RPN / `SUBTRACT` / `INTERSECT` -> 1-AABB GAS with `primitive_offset = 0`, SBT 8.
    GeneralRpn,
}

impl CompoundGasPlan {
    #[inline]
    const fn sbt_offset(self) -> u32 {
        match self {
            Self::SinglePrim { .. } | Self::MultiAabbUnion { .. } => CSG_SBT_PRIM_OFFSET,
            Self::RoadTileSubPatches { .. } => CSG_SBT_ROAD_OFFSET,
            Self::PureUnionWithRepeats { prim_count, .. } => {
                if prim_count > 0 {
                    CSG_SBT_PRIM_OFFSET
                } else {
                    CSG_SBT_UNION_OFFSET
                }
            }
            Self::FirstHitUnion { .. }
            | Self::StandaloneRepeatCells { .. }
            | Self::FirstHitUnionWithRepeats { .. } => CSG_SBT_UNION_OFFSET,
            Self::SmoothSdf => CSG_SBT_SDF_OFFSET,
            Self::GeneralRpn => CSG_SBT_OFFSET,
        }
    }
}

/// Returns `true` iff `mat` is strictly opaque (never refracts or transmits rays inside a solid):
/// neither `mat_flags::TRANSMISSIVE` nor `proc_kind::WATER` nor `proc_kind::GLASS`.
#[inline]
fn material_is_strictly_opaque(mat: &GpuMaterial) -> bool {
    (mat.flags & csg_scene::mat_flags::TRANSMISSIVE) == 0
        && mat.procedural_kind != csg_scene::proc_kind::WATER
        && mat.procedural_kind != csg_scene::proc_kind::GLASS
}

/// Inspects a compiled compound in `lib` and selects the fastest valid OptiX GAS strategy
/// (conservatively assuming materials may be transmissive when `materials` is not supplied).
#[cfg(test)]
fn compound_gas_plan(lib: &CompiledLibrary, comp: &GpuCompound) -> CompoundGasPlan {
    compound_gas_plan_with_materials(lib, comp, None)
}

/// Inspects a compiled compound in `lib` (and optional scene [`GpuMaterial`] table) and selects
/// the fastest valid OptiX GAS strategy.
///
/// - Smooth-Boolean compounds (`HAS_SMOOTH_BOOL`, carrying per-op `fillet_k` in `GpuOp::arg2`)
///   route unconditionally to [`CompoundGasPlan::SmoothSdf`] -> `CSG_SBT_SDF_OFFSET` (14) ->
///   strict-FP32 `__intersection__csg_sdf` -> `csg_bk_sdf_trace`, keeping the hard-Boolean
///   `spans` hit groups free of SDF stack/register pressure.
/// - Standalone `SINGLE_PRIM` `ROAD_TERRAIN_TILE` compounds route to
///   [`CompoundGasPlan::RoadTileSubPatches`] -> `CSG_SBT_ROAD_OFFSET` (16) -> hardware RT-Core
///   `8x8`-cell sub-patch BVH (`__intersection__csg_road[_shadow]`).
/// - Other standalone `SINGLE_PRIM` compounds — including P37 W1 sweep primitives (`SWEEP_SEG = 13`
///   and `SWEEP_TILE = 14`) — route directly to [`CompoundGasPlan::SinglePrim`] ->
///   `CSG_SBT_PRIM_OFFSET` (10) -> `__intersection__csg_prim` -> `csg_intersect_prim_idx`.
/// - Standalone `FINITE_REPEAT` compounds (`op_count == 1`, e.g. `city_bldg_win_8x4_*` and louver
///   arrays) whose child lies strictly inside its cell (`2..=256` cells) promote to
///   [`CompoundGasPlan::StandaloneRepeatCells`] (per-cell tight AABB hardware BVH on SBT 12),
///   skipping empty air between cells in RT Cores with zero 3D DDA loop.
/// - Eligible union compounds (`PURE_UNION` or `FIRST_HIT_UNION`, finite, non-smooth):
///   - Pure-prim unions (`M >= 2` contiguous `PUSH_PRIM`s, 0 repeats) build an `M`-AABB GAS on
///     lean SBT 10 (`MultiAabbUnion`) when `PURE_UNION` **or** every primitive's material in
///     `materials` is strictly opaque (zero transmission/water/glass, so no ray ever refracts
///     into the union interior and hardware `min t` across prims is exact), else SBT 12
///     (`FirstHitUnion`) for exact interior glass/water span cancellation.
///   - Unions containing `>= 1` `FINITE_REPEAT` (e.g. `mcc_crescent_tower` `PodiumColonnade` /
///     `WingFloors16`, `mcc_waterfront_promenade`, `mcc_fenced_tennis_court`) promote to
///     [`CompoundGasPlan::PureUnionWithRepeats`] (2-input GAS keeping bare prims on lean SBT 10
///     and repeat/cell leaves on SBT 12) or [`CompoundGasPlan::FirstHitUnionWithRepeats`] (1-input
///     GAS on SBT 12 with exact overlap handling), with 0 bytes added to `LaunchParams`.
fn compound_gas_plan_with_materials(
    lib: &CompiledLibrary,
    comp: &GpuCompound,
    materials: Option<&[GpuMaterial]>,
) -> CompoundGasPlan {
    if (comp.flags & compound_flags::HAS_SMOOTH_BOOL) != 0 {
        return CompoundGasPlan::SmoothSdf;
    }
    let op_start = comp.op_offset as usize;
    let op_end = op_start.saturating_add(comp.op_count as usize);
    let Some(ops) = lib.ops.get(op_start..op_end) else {
        return CompoundGasPlan::GeneralRpn;
    };

    if (comp.flags & compound_flags::SINGLE_PRIM) != 0
        && ops.len() == 1
        && ops[0].opcode == opcode::PUSH_PRIM
        && let Some(prim) = lib.prims.get(ops[0].arg0 as usize)
    {
        let prim_idx = ops[0].arg0;
        if prim.kind == prim_kind::ROAD_TERRAIN_TILE {
            if let Some(info) = road_tile_sub_patch_info(lib, prim_idx) {
                return CompoundGasPlan::RoadTileSubPatches {
                    prim_idx,
                    grid_nx: info.layout.grid_nx as u32,
                    grid_nz: info.layout.grid_nz as u32,
                    patch_shift: info.patch_shift,
                    patch_cols: info.patch_cols,
                    patch_rows: info.patch_rows,
                };
            }
            // Malformed road tile falls back to GeneralRpn (SBT 8), never SBT 10 (`CSG_SKIP_ROAD_TILE_IN_PRIM_IDX`).
            return CompoundGasPlan::GeneralRpn;
        }
        return CompoundGasPlan::SinglePrim { prim_idx };
    }

    if (comp.flags & compound_flags::UNBOUNDED) == 0
        && ops.len() == 1
        && ops[0].opcode == opcode::FINITE_REPEAT
        && let Some(info) = repeat_geom_info(lib, ops[0].arg0)
        && info.cells_disjoint
        && (2..=MAX_REPEAT_CELL_AABBS).contains(&info.cell_count)
    {
        return CompoundGasPlan::StandaloneRepeatCells {
            repeat_idx: ops[0].arg0,
            cell_count: info.cell_count,
        };
    }

    if (comp.flags & (compound_flags::PURE_UNION | compound_flags::FIRST_HIT_UNION)) != 0
        && (comp.flags & compound_flags::UNBOUNDED) == 0
    {
        let mut first_prim: Option<u32> = None;
        let mut prim_count: usize = 0;
        let mut prims_contiguous = true;
        let mut first_repeat: Option<u32> = None;
        let mut repeat_count: usize = 0;
        let mut repeats_contiguous = true;
        let mut all_cells_disjoint = true;
        let mut all_prims_opaque = materials.is_some();
        let mut total_repeat_cells: usize = 0;
        let mut eligible = true;
        for op in ops {
            match op.opcode {
                opcode::PUSH_PRIM => {
                    let pid = op.arg0;
                    if pid >= CSG_LEAF_PER_CELL_BIT {
                        eligible = false;
                        break;
                    }
                    let expected = match first_prim {
                        None => {
                            first_prim = Some(pid);
                            pid
                        }
                        Some(base) => base.wrapping_add(prim_count as u32),
                    };
                    if pid != expected {
                        prims_contiguous = false;
                    }
                    let Some(prim) = lib.prims.get(pid as usize) else {
                        eligible = false;
                        break;
                    };
                    // `raytracer.cu` defines `CSG_SKIP_ROAD_TILE_IN_PRIM_IDX` so SBT 10/11 and
                    // SBT 12 never link road-tile code; any multi-prim union containing a
                    // `ROAD_TERRAIN_TILE` falls back safely to GeneralRpn (SBT 8).
                    if prim.kind == prim_kind::ROAD_TERRAIN_TILE {
                        eligible = false;
                        break;
                    }
                    let finite_aabb = (0..3).all(|j| {
                        prim.aabb_min[j].is_finite()
                            && prim.aabb_max[j].is_finite()
                            && prim.aabb_min[j] <= prim.aabb_max[j]
                    });
                    if !finite_aabb {
                        eligible = false;
                        break;
                    }
                    if all_prims_opaque {
                        let mat_id = (prim.mat_sem & 0xFFFF) as usize;
                        all_prims_opaque = materials
                            .and_then(|mats| mats.get(mat_id))
                            .is_some_and(material_is_strictly_opaque);
                    }
                    prim_count += 1;
                }
                opcode::FINITE_REPEAT => {
                    let rid = op.arg0;
                    if rid >= CSG_LEAF_PER_CELL_BIT {
                        eligible = false;
                        break;
                    }
                    let Some(info) = repeat_geom_info(lib, rid) else {
                        eligible = false;
                        break;
                    };
                    let expected = match first_repeat {
                        None => {
                            first_repeat = Some(rid);
                            rid
                        }
                        Some(base) => base.wrapping_add(repeat_count as u32),
                    };
                    if rid != expected {
                        repeats_contiguous = false;
                    }
                    all_cells_disjoint &= info.cells_disjoint;
                    total_repeat_cells = total_repeat_cells.saturating_add(info.cell_count);
                    repeat_count += 1;
                }
                opcode::UNION | opcode::GUARD_AABB | opcode::PUSH_EMPTY => {}
                _ => {
                    eligible = false;
                    break;
                }
            }
        }
        if eligible {
            let is_pure = (comp.flags & compound_flags::PURE_UNION) != 0;
            if repeat_count == 0 {
                if prims_contiguous
                    && let Some(base) = first_prim
                    && prim_count >= 2
                    && base.saturating_add(prim_count as u32) < CSG_LEAF_PER_CELL_BIT
                {
                    return if is_pure || all_prims_opaque {
                        CompoundGasPlan::MultiAabbUnion {
                            first_prim: base,
                            count: prim_count,
                        }
                    } else {
                        CompoundGasPlan::FirstHitUnion {
                            first_prim: base,
                            count: prim_count,
                        }
                    };
                }
            } else {
                let repeat_choice = if all_cells_disjoint
                    && (1..=MAX_REPEAT_CELL_AABBS).contains(&total_repeat_cells)
                {
                    Some((RepeatAabbMode::PerCell, total_repeat_cells))
                } else if let Some(rep_base) = first_repeat
                    && (!is_pure || repeats_contiguous)
                    && rep_base.saturating_add(repeat_count as u32) < CSG_LEAF_PER_CELL_BIT
                {
                    Some((
                        RepeatAabbMode::PerRepeat {
                            first_repeat: rep_base,
                        },
                        repeat_count,
                    ))
                } else {
                    None
                };

                if let Some((repeat_mode, repeat_aabb_count)) = repeat_choice {
                    let total_aabb_count = prim_count.saturating_add(repeat_aabb_count);
                    if (2..CSG_LEAF_PER_CELL_BIT as usize).contains(&total_aabb_count) {
                        if is_pure {
                            if prim_count == 0
                                || (prims_contiguous
                                    && first_prim.is_some_and(|b| {
                                        b.saturating_add(prim_count as u32) < CSG_LEAF_PER_CELL_BIT
                                    }))
                            {
                                return CompoundGasPlan::PureUnionWithRepeats {
                                    first_prim: first_prim.unwrap_or(0),
                                    prim_count,
                                    repeat_mode,
                                    repeat_aabb_count,
                                };
                            }
                        } else {
                            return CompoundGasPlan::FirstHitUnionWithRepeats {
                                repeat_mode,
                                total_aabb_count,
                            };
                        }
                    }
                }
            }
        }
    }

    CompoundGasPlan::GeneralRpn
}

/// Counts `instances` by the OptiX evaluation path of their compound: `[single primitive,
/// pure-union multi-AABB, first-hit-union multi-AABB, general RPN]`. The path is the compound's
/// SBT offset (what the hardware actually invokes), SBT 10 split by `SINGLE_PRIM`; a compound
/// without a GAS slot counts as RPN.
fn evaluation_path_counts(
    instances: &[GpuInstance],
    sbt_offsets: &[u32],
    compounds: &[GpuCompound],
) -> [u32; 4] {
    let mut counts = [0u32; 4];
    for inst in instances {
        let cid = inst.compound_id as usize;
        let path = match sbt_offsets.get(cid) {
            Some(&CSG_SBT_PRIM_OFFSET) => {
                let single = compounds
                    .get(cid)
                    .is_some_and(|c| (c.flags & compound_flags::SINGLE_PRIM) != 0);
                usize::from(!single)
            }
            Some(&CSG_SBT_ROAD_OFFSET) => 0,
            Some(&CSG_SBT_UNION_OFFSET) => 2,
            _ => 3,
        };
        counts[path] = counts[path].saturating_add(1);
    }
    counts
}

/// OptiX `BuildOptions` for per-compound CSG custom-primitive GASes (`compact = false` eliminates
/// ~246 synchronous GPU compaction stalls on every scene or road-mode switch).
#[inline]
fn csg_gas_build_opts() -> BuildOptions {
    BuildOptions {
        prefer_fast_trace: true,
        compact: false,
        ..Default::default()
    }
}

/// Builds a non-degenerate, slightly padded OptiX custom-primitive AABB from a [`CsgAabb`].
#[inline]
fn sanitized_csg_aabb(aabb: CsgAabb) -> Aabb {
    let mut bmin = aabb.min.to_arr();
    let mut bmax = aabb.max.to_arr();
    for i in 0..3 {
        if !bmin[i].is_finite() || !bmax[i].is_finite() || bmin[i] > bmax[i] {
            bmin[i] = -0.01;
            bmax[i] = 0.01;
        } else {
            bmin[i] -= 1.0e-4;
            bmax[i] += 1.0e-4;
        }
    }
    Aabb {
        min: bmin,
        max: bmax,
    }
}

/// Builds a non-degenerate, slightly padded OptiX custom-primitive AABB for a single `GpuPrim`.
#[inline]
fn sanitized_prim_aabb(prim: &GpuPrim) -> Aabb {
    sanitized_csg_aabb(CsgAabb::new(
        Vec3::from_arr(prim.aabb_min),
        Vec3::from_arr(prim.aabb_max),
    ))
}

/// Sanitized, NaN-free equality key for [`LodConfig`] so any change to any distance, tier,
/// screen-pixel, force-LOD, hysteresis, or enabled setting triggers an immediate `FullRepack`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LodConfigKey {
    enabled: bool,
    force_lod: Option<u8>,
    lod_bias_bits: u32,
    lod1_dist_bits: u32,
    lod2_dist_bits: u32,
    meso_dist_bits: u32,
    micro_dist_bits: u32,
    min_screen_px_bits: u32,
    hysteresis_bits: u32,
}

#[inline]
fn sanitize_lod_config(cfg: LodConfig) -> LodConfig {
    let lod_bias = if cfg.lod_bias.is_finite() {
        cfg.lod_bias.clamp(0.25, 4.0)
    } else {
        1.0
    };
    let lod1_dist_m = if cfg.lod1_dist_m.is_finite() {
        cfg.lod1_dist_m.clamp(1.0, 5000.0)
    } else {
        80.0
    };
    let lod2_dist_m = if cfg.lod2_dist_m.is_finite() {
        cfg.lod2_dist_m.clamp(lod1_dist_m, 10_000.0)
    } else {
        220.0_f32.max(lod1_dist_m)
    };
    let meso_dist_m = if cfg.meso_dist_m.is_finite() {
        cfg.meso_dist_m.clamp(1.0, 10_000.0)
    } else {
        300.0
    };
    let micro_dist_m = if cfg.micro_dist_m.is_finite() {
        cfg.micro_dist_m.clamp(1.0, meso_dist_m)
    } else {
        35.0_f32.min(meso_dist_m)
    };
    let min_screen_px = if cfg.min_screen_px.is_finite() {
        cfg.min_screen_px.clamp(0.0, 64.0)
    } else {
        1.5
    };
    let hysteresis = if cfg.hysteresis.is_finite() {
        cfg.hysteresis.clamp(0.0, 0.45)
    } else {
        0.15
    };
    LodConfig {
        enabled: cfg.enabled,
        lod_bias,
        force_lod: cfg.force_lod.map(|v| v.min(2)),
        lod1_dist_m,
        lod2_dist_m,
        meso_dist_m,
        micro_dist_m,
        min_screen_px,
        hysteresis,
    }
}

impl LodConfigKey {
    #[inline]
    fn from_config(cfg: LodConfig) -> Self {
        let s = sanitize_lod_config(cfg);
        Self {
            enabled: s.enabled,
            force_lod: s.force_lod,
            lod_bias_bits: s.lod_bias.to_bits(),
            lod1_dist_bits: s.lod1_dist_m.to_bits(),
            lod2_dist_bits: s.lod2_dist_m.to_bits(),
            meso_dist_bits: s.meso_dist_m.to_bits(),
            micro_dist_bits: s.micro_dist_m.to_bits(),
            min_screen_px_bits: s.min_screen_px.to_bits(),
            hysteresis_bits: s.hysteresis.to_bits(),
        }
    }
}

/// Camera basis and viewport parameters driving live CSG frustum + distance/screen-space LOD culling.
#[derive(Clone, Copy, Debug)]
pub struct CsgCameraParams {
    /// World-space camera origin.
    pub eye: [f32; 3],
    /// Unit camera forward vector.
    pub fwd: [f32; 3],
    /// Unit camera up vector.
    pub up: [f32; 3],
    /// Render target width in pixels.
    pub viewport_w: u32,
    /// Render target height in pixels.
    pub viewport_h: u32,
    /// Vertical field of view in radians.
    pub vfov_rad: f32,
    /// Full distance, screen-space, detail-tier, and force-LOD configuration.
    pub lod_config: LodConfig,
    /// Use 360-degree omnidirectional packing (for `Fisheye180`, `Equirect360`, and `SlitCam`).
    pub omnidirectional: bool,
}

/// Bitflags packed into `LaunchParams::csg_flags`.
pub mod csg_flags {
    /// CSG scene is active and device pointers are valid.
    pub const ENABLED: u32 = 1 << 0;
    /// Night lighting mode (boosts emissive streetlights, headlights, beacons).
    pub const NIGHT: u32 = 1 << 1;
    /// Wet asphalt puddles enabled.
    pub const WET_ASPHALT: u32 = 1 << 2;
    /// Golden sunset lighting mode.
    pub const SUNSET: u32 = 1 << 3;
}

/// Active CSG scene telemetry reported back to the UI each frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CsgStats {
    /// Visible CSG instances submitted into the OptiX IAS this frame.
    pub visible_instances: u32,
    /// Total static + dynamic instances registered in the world.
    pub total_instances: u32,
    /// Unique compiled CSG compounds (and cached OptiX GASes).
    pub compounds: u32,
    /// Total compiled analytical primitives across all compounds.
    pub primitives: u32,
    /// Combined GPU memory footprint of the 8 CSG device buffers in bytes.
    pub gpu_bytes: u64,
    /// Active GPU memory footprint of the `aux_planes` buffer (DEM / road tiles / convex planes) in bytes.
    pub aux_planes_bytes: u64,
    /// Visible parts emitted at LOD 0 (full detail).
    pub lod0_count: u32,
    /// Visible parts emitted at LOD 1 (mid detail).
    pub lod1_count: u32,
    /// Visible parts emitted at LOD 2+ (coarse / auto-proxy silhouette).
    pub lod2_count: u32,
    /// Total instances/parts culled this frame (frustum + detail tier + screen-px + budget).
    pub culled_count: u32,
    /// Visible instances by OptiX evaluation path: `[single primitive, pure-union multi-AABB,
    /// first-hit-union multi-AABB (exact per-part rule), general RPN]` (`compound_gas_plan`; SBT
    /// offsets `10`, `10`, `12`, `8`).
    pub path_instances: [u32; 4],
}

/// Scene metadata delivered once to the UI thread whenever a new CSG scene finishes building.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneLoadedMetadata {
    /// Active `csg_mode` (`0 = Off`, `1..=N` = registry index + 1).
    pub scene_idx: u32,
    /// Active variant index (e.g. `Inspector` asset index).
    pub variant_idx: u32,
    /// Curated static camera viewpoints exported by the scene module.
    pub viewpoints: Vec<SceneViewpoint>,
    /// Collision-verified cinematic camera rails exported by the scene module.
    pub rails: Vec<RailSpec>,
    /// Named scene landmarks exported from `SceneHints` for `RailRig` `LookMode::Track`.
    pub landmarks: Vec<csg_scene::LandmarkHint>,
}

/// Device pointer bundle copied into `LaunchParams` each frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CsgDevicePointers {
    pub compounds: u64,
    pub ops: u64,
    pub prims: u64,
    pub aux_planes: u64,
    pub guard_aabbs: u64,
    pub repeats: u64,
    pub materials: u64,
    pub instances: u64,
    pub prev_xforms: u64,
    pub instance_count: u32,
    pub material_count: u32,
    pub compound_count: u32,
    /// Compounds `0..gas_count` own an OptiX GAS; an instance of any other compound is in the
    /// IAS with visibilityMask 0 (`optix_slot_gas`), so device-side overlays skip it too.
    pub gas_count: u32,
    /// Hidden-semantics mask the IAS and `sem_partial` were built for (`LaunchParams::
    /// hidden_semantics` of launches that trace the live IAS, so they agree with its masks).
    pub hidden_semantics: u64,
    /// Device partial bitset over the instance slots (`semantic_filter::fill_partial_bits`);
    /// 0 = every instance partial (per-hit reject).
    pub sem_partial: u64,
    /// Parallel per-slot P42 object key words (`(is_primary << 31) | (object_id & 0x7FFF_FFFF)`),
    /// aligned 1-to-1 with `instances` for `ovl_axes` single-triad-per-object axes and multi-part
    /// selection highlights (`0` when empty or unuploaded, triggering safe null fallback).
    pub instance_obj_keys: u64,
    /// Parallel per-slot packed procedural sign-text handles (`u32[instance_count]`), aligned
    /// 1-to-1 with `instances` (`0` when empty or unuploaded).
    pub instance_text: u64,
    /// Flat deduplicated ASCII byte pool for procedural street/highway signage (`u8[sign_text_len]`,
    /// `0` when empty).
    pub sign_text_bytes: u64,
    /// Byte length of [`Self::sign_text_bytes`].
    pub sign_text_len: u32,
}

/// Structural configuration key that triggers a full `WorldScene` + GAS rebuild.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CsgSceneKey {
    /// `0 = Off (Classic)`, `1..=registry.len()` maps to `registry.get_by_index(scene_idx - 1)`.
    pub scene_idx: u32,
    /// Scene-specific variant index (e.g. asset index for `Inspector`).
    pub variant_idx: u32,
    /// Deterministic world / asset seed.
    pub seed: u32,
    /// Active road surface representation (`0=Watertight 3D, 1=C1 Tangent, 2=Hybrid C1+SDF, 3=F-Rep Tile`).
    pub road_mode: u8,
    /// Ground-level kerb representation (`0=In-Tile F-Rep, 1=Sweep Tile`).
    pub ground_kerb_mode: u8,
    /// Opt-in per-class procedural inference for OSM-generated scenes (`SmartFill::OFF` = strictly source data).
    pub smart_fill: csg_scene::SmartFill,
    /// Canonical BLAKE3-64 hash of parametric asset overrides (`0` when empty).
    pub asset_params_hash: u64,
}

/// Returns descriptors for all registered pure-CSG scene modules in deterministic order.
pub fn default_scene_descriptors() -> Vec<SceneDescriptor> {
    csg_scenes::default_scene_registry().descriptors()
}

/// Maps UI `csg_time_of_day` (`0 = Day`, `1 = Sunset`, `2 = Night`) to [`TimeOfDay`].
pub const fn time_of_day_from_u32(v: u32) -> TimeOfDay {
    match v {
        0 => TimeOfDay::Day,
        2 => TimeOfDay::Night,
        _ => TimeOfDay::Sunset,
    }
}

/// Builds a non-degenerate, slightly padded OptiX custom-primitive AABB for a compiled compound.
fn sanitized_compound_aabb(comp: &GpuCompound) -> Aabb {
    if (comp.flags & compound_flags::UNBOUNDED) != 0 {
        let h = UNBOUNDED_COMPOUND_HALF_EXTENT_M;
        return Aabb {
            min: [-h, -h, -h],
            max: [h, h, h],
        };
    }
    let mut bmin = comp.aabb_min;
    let mut bmax = comp.aabb_max;
    for i in 0..3 {
        if !bmin[i].is_finite() || !bmax[i].is_finite() || bmin[i] > bmax[i] {
            bmin[i] = -0.01;
            bmax[i] = 0.01;
        } else {
            bmin[i] -= 1.0e-4;
            bmax[i] += 1.0e-4;
        }
    }
    Aabb {
        min: bmin,
        max: bmax,
    }
}

/// Result of [`CsgGpuHost::sync`], indicating how the OptiX IAS should be updated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CsgSyncResult {
    /// Neither CSG scene topology nor dynamic traffic changed this frame.
    Unchanged,
    /// Only the leading `dynamic_count` moving traffic instances changed transforms with
    /// identical instance count and compound topology (eligible for pinned DMA prefix update
    /// + in-place `OPTIX_BUILD_OPERATION_UPDATE`).
    TrafficOnly {
        /// Number of leading dynamic CSG instances updated at `0..dynamic_count`.
        dynamic_count: usize,
    },
    /// Scene topology, camera frustum, LODs, or instance count changed (requires full IAS upload).
    FullRepack,
}

/// Default pinned host staging capacity of each of the two CSG staging buffers (`2 MiB`, not the
/// `256 KiB` of `optix::InstanceBuffer`) = 32,768 `GpuInstance` records or 43,690
/// `[f32; 12]` previous-frame transforms) for zero-stall async DMA updates of `dynamic_instances[0..D]`
/// across 5x urban crowds (600-900+ actors / ~10k-15k+ bones).
const CSG_PINNED_STAGING_BYTES: usize = 2 * 1024 * 1024;

/// Hard upper cap for grow-on-demand pinned host staging (`16 MiB` = 262,144 `GpuInstance`s).
const CSG_PINNED_STAGING_MAX_BYTES: usize = 16 * 1024 * 1024;

/// Reusable grow-on-demand page-locked host staging buffer (`cuMemAllocHost_v2` / `cuMemFreeHost`).
///
/// Why: `cuMemcpyHtoDAsync` from pageable memory synchronises the stream first; uploads from
/// this block stay asynchronous. Shared with the overlay upload (`renderer::OverlayRig`).
pub(crate) struct PinnedStagingBuffer {
    ptr: *mut c_void,
    bytes: usize,
    ctx: Arc<CudaContext>,
}

// SAFETY: page-locked CUDA host memory is context-owned and not bound to a single OS thread;
// mutable access is exclusively serialized through `&mut CsgGpuHost`.
unsafe impl Send for PinnedStagingBuffer {}

impl PinnedStagingBuffer {
    /// Allocates `bytes` of page-locked host memory on `ctx`; `None` on failure.
    pub(crate) fn try_new(ctx: &Arc<CudaContext>, bytes: usize) -> Option<Self> {
        if bytes == 0 || ctx.bind_to_thread().is_err() {
            return None;
        }
        let mut ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: `ctx` is current on this thread and `ptr` is a valid out-pointer.
        let res = unsafe { cu::cuMemAllocHost_v2(&mut ptr, bytes) };
        if res == cu::cudaError_enum_CUDA_SUCCESS && !ptr.is_null() {
            Some(Self {
                ptr,
                bytes,
                ctx: ctx.clone(),
            })
        } else {
            None
        }
    }

    /// Start of the page-locked block (valid for its allocated size while `self` lives).
    pub(crate) fn as_mut_ptr(&mut self) -> *mut c_void {
        self.ptr
    }

    /// Ensures this page-locked staging buffer holds at least `needed_bytes`, growing power-of-two
    /// up to [`CSG_PINNED_STAGING_MAX_BYTES`] with zero cost once warm.
    fn ensure_capacity(&mut self, stream: &Arc<Stream>, needed_bytes: usize) -> bool {
        if needed_bytes <= self.bytes {
            return true;
        }
        if needed_bytes > CSG_PINNED_STAGING_MAX_BYTES {
            return false;
        }
        // Synchronize only on the rare cold growth edge so any in-flight async DMA reading the
        // previous host staging buffer finishes before `cuMemFreeHost`.
        if stream.synchronize().is_err() {
            return false;
        }
        let target = needed_bytes
            .next_power_of_two()
            .min(CSG_PINNED_STAGING_MAX_BYTES);
        if let Some(grown) = Self::try_new(&self.ctx, target) {
            *self = grown;
            true
        } else {
            false
        }
    }
}

impl Drop for PinnedStagingBuffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.ctx.bind_to_thread().is_ok() {
            // SAFETY: `self.ptr` was allocated via `cuMemAllocHost_v2` on `self.ctx`.
            let rc = unsafe { cu::cuMemFreeHost(self.ptr) };
            if rc != cu::cudaError_enum_CUDA_SUCCESS {
                eprintln!("nv-demo: PinnedStagingBuffer cuMemFreeHost failed ({rc:?})");
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

/// Persistent grow-only staging for batched OptiX custom-primitive GAS builds:
/// - `host` packs every compound's AABBs for a scene/stress batch into one contiguous slice,
/// - `batch_device` receives the entire batch in a single `cuMemcpyHtoDAsync_v2` upload (zero
///   per-compound PCIe HtoD staging stalls),
/// - `pool` holds one reusable exact-length `DeviceBuffer<Aabb>` per primitive count for Input 0,
/// - `repeat_pool` holds a disjoint reusable `DeviceBuffer<Aabb>` pool for Input 1 of 2-input
///   `PureUnionWithRepeats` GASes, populated via fast on-device `cuMemcpyDtoDAsync_v2`.
#[derive(Default)]
struct BatchedGasAabbStaging {
    host: Vec<Aabb>,
    batch_device: Option<DeviceBuffer<Aabb>>,
    pool: HashMap<usize, DeviceBuffer<Aabb>>,
    repeat_pool: HashMap<usize, DeviceBuffer<Aabb>>,
}

/// Grow-only typed GPU buffer backed by 256-byte-aligned `DeviceBuffer<u8>`, avoiding
/// steady-state CUDA allocations on per-frame updates and `RoadMode`/scene switches.
struct GrowDeviceBuffer<T: Pod> {
    buf: Option<DeviceBuffer<u8>>,
    cap_elems: usize,
    len_elems: usize,
    _marker: PhantomData<T>,
}

impl<T: Pod> Default for GrowDeviceBuffer<T> {
    fn default() -> Self {
        Self {
            buf: None,
            cap_elems: 0,
            len_elems: 0,
            _marker: PhantomData,
        }
    }
}

impl<T: Pod> GrowDeviceBuffer<T> {
    /// Uploads `items`. `len_elems` reaches `items.len()` only after the allocation and copy
    /// were enqueued; on any failure it stays `0`, so `device_ptr()` returns `0` and no consumer
    /// indexes past a smaller old allocation.
    fn upload(&mut self, stream: &Stream, items: &[T]) -> Result<(), String> {
        self.len_elems = 0;
        if items.is_empty() {
            return Ok(());
        }
        if items.len() > self.cap_elems {
            let new_cap = items.len().max(self.cap_elems.saturating_mul(2)).max(64);
            let new_bytes = new_cap
                .checked_mul(std::mem::size_of::<T>())
                .ok_or_else(|| "CSG grow buffer byte size overflow".to_string())?;
            let new_buf = DeviceBuffer::zeroed(stream, new_bytes)
                .map_err(|e| format!("CSG grow buffer alloc ({new_bytes} B) failed: {e}"))?;
            self.buf = Some(new_buf);
            self.cap_elems = new_cap;
        }
        if let Some(ref buf) = self.buf {
            let bytes: &[u8] = bytemuck::cast_slice(items);
            // SAFETY: `buf` holds at least `self.cap_elems * size_of::<T>() >= bytes.len()`
            // 256-byte-aligned device bytes (`cuMemAlloc`), `bytes` points to valid `Pod` host
            // storage that remains immutable until CUDA stages the pageable copy.
            let res = unsafe {
                cu::cuMemcpyHtoDAsync_v2(
                    buf.cu_deviceptr(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    stream.cu_stream(),
                )
            };
            if res != cu::cudaError_enum_CUDA_SUCCESS {
                return Err(format!("CSG cuMemcpyHtoDAsync_v2 failed ({res:?})"));
            }
            self.len_elems = items.len();
        }
        Ok(())
    }

    /// Streams a leading prefix `items` into `self.buf[0..items.len()]` using `pinned` staging
    /// memory (growing on demand up to `16 MiB`) so `cuMemcpyHtoDAsync_v2` executes as true
    /// asynchronous DMA with zero VRAM allocations and zero pageable-memory stalls.
    fn upload_prefix_pinned(
        &self,
        stream: &Arc<Stream>,
        pinned: Option<&mut PinnedStagingBuffer>,
        items: &[T],
    ) -> Result<(), String> {
        if items.is_empty() {
            return Ok(());
        }
        if items.len() > self.len_elems {
            return Err(format!(
                "CSG prefix upload ({}) exceeds active buffer length ({})",
                items.len(),
                self.len_elems
            ));
        }
        let Some(ref buf) = self.buf else {
            return Err("CSG prefix upload target buffer unallocated".to_string());
        };
        let bytes: &[u8] = bytemuck::cast_slice(items);
        if let Some(stage) = pinned
            && stage.ensure_capacity(stream, bytes.len())
        {
            // SAFETY: `bytes` is valid initialized `Pod` memory, `stage.ptr` holds at least
            // `bytes.len()` page-locked host bytes, and `buf` holds at least `bytes.len()` device bytes.
            let res = unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), stage.ptr.cast::<u8>(), bytes.len());
                cu::cuMemcpyHtoDAsync_v2(
                    buf.cu_deviceptr(),
                    stage.ptr,
                    bytes.len(),
                    stream.cu_stream(),
                )
            };
            if res != cu::cudaError_enum_CUDA_SUCCESS {
                return Err(format!("CSG pinned cuMemcpyHtoDAsync_v2 failed ({res:?})"));
            }
            return Ok(());
        }
        // SAFETY: `buf` holds at least `bytes.len()` device bytes; fallback pageable upload.
        let res = unsafe {
            cu::cuMemcpyHtoDAsync_v2(
                buf.cu_deviceptr(),
                bytes.as_ptr().cast(),
                bytes.len(),
                stream.cu_stream(),
            )
        };
        if res != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("CSG fallback prefix cuMemcpyHtoDAsync_v2 failed ({res:?})"));
        }
        Ok(())
    }

    fn device_ptr(&self) -> u64 {
        if self.len_elems == 0 {
            0
        } else {
            self.buf.as_ref().map_or(0, DeviceBuffer::cu_deviceptr)
        }
    }

    fn clear(&mut self) {
        self.len_elems = 0;
    }

    fn active_bytes(&self) -> usize {
        self.len_elems * std::mem::size_of::<T>()
    }

    fn allocated_bytes(&self) -> usize {
        self.buf.as_ref().map_or(0, DeviceBuffer::len)
    }
}

/// Owned static GPU state (per-compound OptiX GASes + compiled library buffers) for one cached
/// [`CsgSceneKey`], enabling `< 5 ms` hot switches between two scenes with zero H2D copies and
/// zero OptiX GAS rebuilds.
#[derive(Default)]
struct GpuSceneBundle {
    compound_gases: Vec<Arc<Accel>>,
    compound_sbt_offsets: Vec<u32>,
    compound_semantic_masks: Vec<u64>,
    compounds_buf: GrowDeviceBuffer<GpuCompound>,
    ops_buf: GrowDeviceBuffer<GpuOp>,
    prims_buf: GrowDeviceBuffer<GpuPrim>,
    aux_planes_buf: GrowDeviceBuffer<[f32; 4]>,
    guard_aabbs_buf: GrowDeviceBuffer<GpuAabb>,
    repeats_buf: GrowDeviceBuffer<GpuRepeat>,
    materials_buf: GrowDeviceBuffer<GpuMaterial>,
    sign_text_bytes_buf: GrowDeviceBuffer<u8>,
    static_gpu_bytes: usize,
}

impl GpuSceneBundle {
    /// Exact total VRAM bytes owned by this bundle (all OptiX GAS buffers + static device buffers).
    fn vram_bytes(&self) -> usize {
        let gas_bytes: usize = self.compound_gases.iter().map(|g| g.size_bytes()).sum();
        gas_bytes
            .saturating_add(self.compounds_buf.allocated_bytes())
            .saturating_add(self.ops_buf.allocated_bytes())
            .saturating_add(self.prims_buf.allocated_bytes())
            .saturating_add(self.aux_planes_buf.allocated_bytes())
            .saturating_add(self.guard_aabbs_buf.allocated_bytes())
            .saturating_add(self.repeats_buf.allocated_bytes())
            .saturating_add(self.materials_buf.allocated_bytes())
            .saturating_add(self.sign_text_bytes_buf.allocated_bytes())
    }
}

/// Bounded VRAM-budgeted LRU cache of inactive GPU scene bundles (front = most recently used).
///
/// Enforces both a maximum total resident slot count (`max_slots`, covering active + cached scenes)
/// and a strict VRAM byte budget (`max_bytes`) so eviction drops old GPU buffers cleanly before
/// uploading a 3rd scene.
struct GpuSceneLru<T> {
    entries: VecDeque<(CsgSceneKey, usize, T)>,
    max_slots: usize,
    max_bytes: usize,
}

impl<T> GpuSceneLru<T> {
    fn new(max_slots: usize, max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(max_slots),
            max_slots,
            max_bytes,
        }
    }

    fn total_bytes(&self) -> usize {
        self.entries.iter().map(|(_, b, _)| *b).sum()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    /// Inserts an inactive scene bundle at the MRU front, evicting LRU entries that exceed
    /// `max_slots` or `max_bytes`. Drops `value` immediately if it alone exceeds `max_bytes`.
    fn insert(&mut self, key: CsgSceneKey, bytes: usize, value: T) {
        if key.scene_idx == 0 || self.max_slots == 0 || bytes > self.max_bytes {
            return;
        }
        self.entries.retain(|(k, _, _)| *k != key);
        self.entries.push_front((key, bytes, value));
        while self.entries.len() > self.max_slots || self.total_bytes() > self.max_bytes {
            let _evicted = self.entries.pop_back();
        }
    }

    /// Pops and returns the cached bundle matching `key`, if present.
    fn take(&mut self, key: CsgSceneKey) -> Option<T> {
        let pos = self.entries.iter().position(|(k, _, _)| *k == key)?;
        self.entries.remove(pos).map(|(_, _, v)| v)
    }

    /// Evicts oldest cached bundles BEFORE allocating/uploading a new active scene so that
    /// `1 (active) + cached_len <= max_slots` and `incoming_bytes + cached_bytes <= max_bytes`.
    fn evict_for_active(&mut self, incoming_bytes: usize) {
        let max_inactive = self.max_slots.saturating_sub(1);
        while self.entries.len() > max_inactive {
            let _evicted = self.entries.pop_back();
        }
        while !self.entries.is_empty()
            && self.total_bytes().saturating_add(incoming_bytes) > self.max_bytes
        {
            let _evicted = self.entries.pop_back();
        }
    }
}

/// Serializable Synthetic Data Generation (SDG) frame ground-truth payload exported as JSON.
#[derive(Clone, Debug, serde::Serialize)]
pub struct SdgExportFrame {
    /// Active registered scene identifier (e.g. `"inspector"`, `"gundo"`, `"marina"`).
    pub scene_id: String,
    /// Active 1-based scene index (`csg_mode`).
    pub scene_idx: u32,
    /// Active variant index (e.g. `csg_scenes::ACTOR_SHOWCASE_VARIANT_IDX` for the 4-archetype actor showcase).
    pub variant_idx: u32,
    /// Render frame index at export time.
    pub frame_index: u32,
    /// Simulation clock in seconds at export time.
    pub time_s: f32,
    /// Exact optical sensor model and camera extrinsics/intrinsics.
    pub camera: SdgCamera,
    /// Extracted 2D/3D keypoints, tight bone-OBB bounding boxes, and ray-occluded visibility labels.
    pub actors: Vec<SdgActorRecord>,
}

/// Sentinel indicating a dynamic instance has no prior LOD history yet.
const PREV_LOD_NONE: u8 = u8::MAX;

#[inline]
fn csg_aabb_distance_sq(aabb: CsgAabb, p: Vec3) -> f32 {
    if aabb.is_empty() || !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite() {
        return f32::INFINITY;
    }
    if !aabb.is_finite() {
        return 0.0;
    }
    let dx = (aabb.min.x - p.x).max(0.0).max(p.x - aabb.max.x);
    let dy = (aabb.min.y - p.y).max(0.0).max(p.y - aabb.max.y);
    let dz = (aabb.min.z - p.z).max(0.0).max(p.z - aabb.max.z);
    dx * dx + dy * dy + dz * dz
}

#[inline]
fn xform_max_scale(m: Mat3x4) -> f32 {
    let a = &m.0;
    let c0 = a[0] * a[0] + a[4] * a[4] + a[8] * a[8];
    let c1 = a[1] * a[1] + a[5] * a[5] + a[9] * a[9];
    let c2 = a[2] * a[2] + a[6] * a[6] + a[10] * a[10];
    let max_sq = c0.max(c1).max(c2);
    if max_sq.is_finite() && max_sq > 0.0 {
        max_sq.sqrt()
    } else {
        1.0
    }
}

/// Packs ONLY `world.dynamic_instances()` against `view` into `out_insts` & `out_prev` with zero
/// iteration over static spatial chunks and zero static-tail topology hashing.
///
/// Mirrors `WorldScene::pack_visible` dynamic pass verbatim (honoring `LodConfig`, `min_screen_px`,
/// `DetailTier`, `select_lod_with_config`, and `AssemblyPart::active_proxy`) so `TrafficOnly` ticks
/// run in O(`dynamic_instances.len()`) — or O(`traffic_vehicles`) when `skip_crowd_bones` is
/// enabled for GPU-direct CUDA crowds.
fn pack_dynamic_prefix_only(
    world: &WorldScene,
    view: &CameraView,
    skip_crowd_bones: bool,
    dyn_prev_lods: &mut Vec<u8>,
    out_insts: &mut Vec<GpuInstance>,
    out_prev: &mut Vec<[f32; 12]>,
) {
    out_insts.clear();
    out_prev.clear();
    let dyn_slice = world.dynamic_instances();
    if dyn_prev_lods.len() != dyn_slice.len() {
        dyn_prev_lods.resize(dyn_slice.len(), PREV_LOD_NONE);
    }

    let fixed_bytes = world.fixed_gpu_bytes();
    let max_emit = world.budget.instance_budget(fixed_bytes);
    let lod_cfg = view.effective_lod_config();
    let max_radius = if view.max_radius.is_nan() {
        0.0
    } else {
        view.max_radius.max(0.0)
    };
    let max_radius_sq = if max_radius.is_finite() {
        max_radius * max_radius
    } else {
        f32::INFINITY
    };
    let shadow_radius = if view.shadow_guard_radius.is_finite() {
        view.shadow_guard_radius.max(0.0).min(max_radius)
    } else {
        0.0
    };
    let shadow_radius_sq = shadow_radius * shadow_radius;

    for (dyn_idx, (inst, prev_lod_slot)) in
        dyn_slice.iter().zip(dyn_prev_lods.iter_mut()).enumerate()
    {
        // The world's kind tag is the authority: `user_id` is an application id (some generators
        // derive it from OSM ids) and its numeric range does not identify crowd bones.
        let crowd_actor = world.crowd_actor_of_dynamic(dyn_idx);
        let is_crowd_bone = crowd_actor.is_some();
        if skip_crowd_bones && is_crowd_bone {
            continue;
        }
        if !inst.is_visible() {
            continue;
        }
        let Some(assembly) = world.assembly(inst.assembly_id) else {
            continue;
        };
        // csg-scene owns the per-actor visibility rule (frustum + draw radius on the actor's
        // bounds, honouring `set_crowd_culling`); a private copy here drifted once already.
        if crowd_actor.is_some_and(|actor| !world.crowd_actor_visible(actor, view)) {
            continue;
        }
        let world_aabb = inst.xform.xform_aabb(assembly.local_aabb);
        let dist_sq = csg_aabb_distance_sq(world_aabb, view.position);
        if !is_crowd_bone && max_radius_sq.is_finite() && dist_sq > max_radius_sq {
            continue;
        }
        let world_diam = world_aabb.diameter();
        let in_frustum = is_crowd_bone
            || view
                .frustum
                .is_none_or(|frustum| frustum.intersects_aabb(world_aabb));
        if !in_frustum {
            let keep_shadow = (inst.flags & inst_flags::CAST_SHADOW) != 0
                && shadow_radius_sq > 0.0
                && dist_sq <= shadow_radius_sq
                && (!world_diam.is_finite() || world_diam >= SHADOW_GUARD_MIN_DIAMETER);
            if !keep_shadow {
                continue;
            }
        }
        let center = if assembly.local_aabb.is_empty() || !assembly.local_aabb.is_finite() {
            inst.position()
        } else {
            inst.xform.xform_pt(assembly.local_aabb.center())
        };
        let dist = (center - view.position).len();
        let part_end = if is_crowd_bone {
            assembly.parts.len()
        } else {
            assembly.visible_part_end_with_config(dist, view.small_detail_cull_factor, &lod_cfg)
        };
        if part_end == 0 {
            continue;
        }
        // Same projection of the kind tag as `WorldScene::pack_visible` (`inst_flags::CROWD_BONE`).
        let packed_flags = inst_flags::with_crowd_bone(inst.flags, is_crowd_bone);

        let scale_max = xform_max_scale(inst.xform);
        let prev_lod = if *prev_lod_slot == PREV_LOD_NONE {
            None
        } else {
            Some(*prev_lod_slot as usize)
        };
        let min_px = if !is_crowd_bone
            && lod_cfg.enabled
            && view.small_detail_cull_factor.is_finite()
            && view.small_detail_cull_factor > 0.0
        {
            lod_cfg.sanitized_min_screen_px()
        } else {
            0.0
        };
        let mut recorded_lod: Option<usize> = None;
        let visible_parts = assembly.parts.get(..part_end).unwrap_or(&assembly.parts);
        for part in visible_parts {
            let part_diam = if part.local_aabb.is_finite() && !part.local_aabb.is_empty() {
                part.local_aabb.diameter() * scale_max * xform_max_scale(part.local_xform)
            } else {
                assembly.local_aabb.diameter() * scale_max
            };
            let proj_px = view.project_diameter_px(part_diam, dist);
            if min_px > 0.0 && part.tier != DetailTier::Macro && proj_px < min_px {
                continue;
            }
            let lod = part
                .lods
                .select_lod_with_config(dist, proj_px, prev_lod, &lod_cfg);
            if recorded_lod.is_none()
                && part.lods.num_levels() > 1
                && lod_cfg.enabled
                && lod_cfg.force_lod.is_none()
            {
                recorded_lod = Some(lod);
            }
            let active_proxy = part.active_proxy(lod);
            let compounds = part.lods.compounds_for_lod(lod);
            if active_proxy.is_none() && compounds.is_empty() {
                continue;
            }
            if let Some(proxy) = active_proxy {
                let part_world = inst.xform * proxy.box_local_xform;
                let part_prev = inst
                    .prev_xform
                    .map_or(part_world, |prev| prev * proxy.box_local_xform);
                let mat_ov = inst
                    .mat_override
                    .or(part.mat_override)
                    .or(proxy.dominant_mat)
                    .map_or(MAT_OVERRIDE_NONE, |m| m.0 as u32);
                if out_insts.len() < max_emit {
                    out_insts.push(GpuInstance {
                        xform: part_world.0,
                        compound_id: proxy.compound_id.0,
                        user_id: inst.user_id,
                        mat_override: mat_ov,
                        flags: packed_flags,
                    });
                    out_prev.push(part_prev.0);
                }
                continue;
            }
            let part_world = inst.xform * part.local_xform;
            let part_prev = inst
                .prev_xform
                .map_or(part_world, |prev| prev * part.local_xform);
            let mat_ov = inst
                .mat_override
                .or(part.mat_override)
                .map_or(MAT_OVERRIDE_NONE, |m| m.0 as u32);
            for &cid in compounds {
                if out_insts.len() >= max_emit {
                    continue;
                }
                out_insts.push(GpuInstance {
                    xform: part_world.0,
                    compound_id: cid.0,
                    user_id: inst.user_id,
                    mat_override: mat_ov,
                    flags: packed_flags,
                });
                out_prev.push(part_prev.0);
            }
        }
        if let Some(lod) = recorded_lod {
            *prev_lod_slot = u8::try_from(lod).unwrap_or(PREV_LOD_NONE - 1);
        } else if !lod_cfg.enabled || lod_cfg.force_lod.is_some() {
            // Same as upstream `emit_assembly_instance`: disabled or forced LODs drop the
            // hysteresis history so re-enabling auto LOD starts fresh.
            *prev_lod_slot = PREV_LOD_NONE;
        }
    }
}

/// Checks whether `packed` begins with the exact `GpuInstance` entries that `part` emits at `lod`
/// for `inst`, returning the consumed slot count on a match.
fn matches_packed_lod(
    part: &AssemblyPart,
    lod: usize,
    inst: &csg_scene::Instance,
    packed: &[GpuInstance],
) -> Option<usize> {
    if let Some(proxy) = part.active_proxy(lod) {
        let first = packed.first()?;
        let part_world = inst.xform * proxy.box_local_xform;
        return (first.compound_id == proxy.compound_id.0
            && first.user_id == inst.user_id
            && xform_to_bits(first.xform) == xform_to_bits(part_world.0))
        .then_some(1);
    }
    let compounds = part.lods.compounds_for_lod(lod);
    if compounds.is_empty() {
        return Some(0);
    }
    if packed.len() < compounds.len() {
        return None;
    }
    let expected_xf = xform_to_bits((inst.xform * part.local_xform).0);
    packed[..compounds.len()]
        .iter()
        .zip(compounds)
        .all(|(g, &cid)| {
            g.compound_id == cid.0
                && g.user_id == inst.user_id
                && xform_to_bits(g.xform) == expected_xf
        })
        .then_some(compounds.len())
}

/// Synchronizes `dyn_prev_lods` with the LODs that `WorldScene::pack_visible` just emitted into
/// `packed_dyn`, preserving LOD hysteresis across `FullRepack` -> `TrafficOnly` transitions.
///
/// Why: `WorldScene::dynamic_prev_lods` is private, while [`pack_dynamic_prefix_only`] maintains
/// its own hysteresis mirror (`self.dyn_prev_lods`). Wiping `dyn_prev_lods` to `PREV_LOD_NONE`
/// after `FullRepack` destroys hysteresis, so any dynamic vehicle inside a LOD deadband picks a
/// different LOD on the next `TrafficOnly` tick than `pack_visible` kept, failing
/// `same_dyn_topology` and causing endless `FullRepack` churn even on a stationary camera.
fn record_packed_dynamic_lods(
    world: &WorldScene,
    view: &CameraView,
    packed_dyn: &[GpuInstance],
    dyn_prev_lods: &mut Vec<u8>,
) {
    let dyn_slice = world.dynamic_instances();
    dyn_prev_lods.resize(dyn_slice.len(), PREV_LOD_NONE);
    let lod_cfg = view.effective_lod_config();
    if !lod_cfg.enabled || lod_cfg.force_lod.is_some() {
        dyn_prev_lods.fill(PREV_LOD_NONE);
        return;
    }

    let max_radius = if view.max_radius.is_nan() {
        0.0
    } else {
        view.max_radius.max(0.0)
    };
    let max_radius_sq = if max_radius.is_finite() {
        max_radius * max_radius
    } else {
        f32::INFINITY
    };
    let shadow_radius = if view.shadow_guard_radius.is_finite() {
        view.shadow_guard_radius.max(0.0).min(max_radius)
    } else {
        0.0
    };
    let shadow_radius_sq = shadow_radius * shadow_radius;
    let min_px = if view.small_detail_cull_factor.is_finite() && view.small_detail_cull_factor > 0.0
    {
        lod_cfg.sanitized_min_screen_px()
    } else {
        0.0
    };

    let mut cursor = 0usize;
    for (dyn_idx, (inst, prev_lod_slot)) in
        dyn_slice.iter().zip(dyn_prev_lods.iter_mut()).enumerate()
    {
        if !inst.is_visible() {
            continue;
        }
        let Some(assembly) = world.assembly(inst.assembly_id) else {
            continue;
        };
        let crowd_actor = world.crowd_actor_of_dynamic(dyn_idx);
        let is_crowd_bone = crowd_actor.is_some();
        if crowd_actor.is_some_and(|actor| !world.crowd_actor_visible(actor, view)) {
            continue;
        }
        let world_aabb = inst.xform.xform_aabb(assembly.local_aabb);
        let dist_sq = csg_aabb_distance_sq(world_aabb, view.position);
        if !is_crowd_bone && max_radius_sq.is_finite() && dist_sq > max_radius_sq {
            continue;
        }
        let world_diam = world_aabb.diameter();
        let in_frustum = is_crowd_bone
            || view
                .frustum
                .is_none_or(|frustum| frustum.intersects_aabb(world_aabb));
        if !in_frustum {
            let keep_shadow = (inst.flags & inst_flags::CAST_SHADOW) != 0
                && shadow_radius_sq > 0.0
                && dist_sq <= shadow_radius_sq
                && (!world_diam.is_finite() || world_diam >= SHADOW_GUARD_MIN_DIAMETER);
            if !keep_shadow {
                continue;
            }
        }
        let center = if assembly.local_aabb.is_empty() || !assembly.local_aabb.is_finite() {
            inst.position()
        } else {
            inst.xform.xform_pt(assembly.local_aabb.center())
        };
        let dist = (center - view.position).len();
        let part_end = if is_crowd_bone {
            assembly.parts.len()
        } else {
            assembly.visible_part_end_with_config(dist, view.small_detail_cull_factor, &lod_cfg)
        };
        if part_end == 0 {
            continue;
        }
        let scale_max = xform_max_scale(inst.xform);
        let prev_lod = if *prev_lod_slot == PREV_LOD_NONE {
            None
        } else {
            Some(*prev_lod_slot as usize)
        };
        let part_min_px = if is_crowd_bone { 0.0 } else { min_px };
        let mut recorded_lod: Option<usize> = None;
        let visible_parts = assembly.parts.get(..part_end).unwrap_or(&assembly.parts);
        for part in visible_parts {
            let part_diam = if part.local_aabb.is_finite() && !part.local_aabb.is_empty() {
                part.local_aabb.diameter() * scale_max * xform_max_scale(part.local_xform)
            } else {
                assembly.local_aabb.diameter() * scale_max
            };
            let proj_px = view.project_diameter_px(part_diam, dist);
            if part_min_px > 0.0 && part.tier != DetailTier::Macro && proj_px < part_min_px {
                continue;
            }
            let preferred = part
                .lods
                .select_lod_with_config(dist, proj_px, prev_lod, &lod_cfg);
            let rem = packed_dyn.get(cursor..).unwrap_or(&[]);
            // Longest matching tier wins (disambiguates when a coarser LOD is a compound prefix of
            // a finer LOD), breaking equal-length ties in favor of `preferred`.
            let (chosen_lod, consumed) = (0..part.lods.num_levels())
                .filter_map(|tier| {
                    matches_packed_lod(part, tier, inst, rem).map(|n| (tier, n))
                })
                .max_by_key(|&(tier, n)| (n, tier == preferred))
                .unwrap_or((preferred, 0));
            cursor = cursor.saturating_add(consumed).min(packed_dyn.len());
            if recorded_lod.is_none() && part.lods.num_levels() > 1 {
                recorded_lod = Some(chosen_lod);
            }
        }
        if let Some(lod) = recorded_lod {
            *prev_lod_slot = u8::try_from(lod).unwrap_or(PREV_LOD_NONE - 1);
        }
    }
}

/// Secondary OptiX custom-primitive build input (`sbtGASIndex = 1`, SBT +2) inside a 2-input GAS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BatchedGasInput {
    aabb_offset: usize,
    aabb_count: usize,
    primitive_offset: u32,
}

/// One compound's slice(s) inside a contiguous [`BatchedGasAabbStaging::host`] / `batch_device` buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BatchedGasEntry {
    aabb_offset: usize,
    aabb_count: usize,
    primitive_offset: u32,
    extra_input: Option<BatchedGasInput>,
    sbt_offset: u32,
}

/// Returns `true` if `cid` itself or any `FINITE_REPEAT` child compound it references carries a
/// live [`csg_scene::CompoundPrimTrack`].
fn compound_has_prim_track(
    lib: &CompiledLibrary,
    comp: &GpuCompound,
    cid: u32,
    scene_anim: Option<&csg_scene::SceneAnim>,
) -> bool {
    let Some(anim) = scene_anim else {
        return false;
    };
    if anim.has_prim_track(cid) {
        return true;
    }
    let op_start = comp.op_offset as usize;
    let op_end = op_start.saturating_add(comp.op_count as usize);
    let Some(ops) = lib.ops.get(op_start..op_end) else {
        return false;
    };
    for op in ops {
        if op.opcode == opcode::FINITE_REPEAT
            && let Some(rep) = lib.repeats.get(op.arg0 as usize)
            && anim.has_prim_track(rep.child_compound)
        {
            return true;
        }
    }
    false
}

/// Packs every compound in `compounds` into one contiguous `out_aabbs` array and returns the
/// parallel per-compound slice descriptors (`aabb_offset`, `aabb_count`, `primitive_offset`,
/// `extra_input`, `sbt_offset`) so the entire scene uploads in one `cuMemcpyHtoDAsync_v2` transfer.
///
/// Any compound (or repeat child) referenced by `scene_anim`'s [`csg_scene::CompoundPrimTrack`]s
/// stays on a single conservative compound-AABB GAS (`SmoothSdf` when `HAS_SMOOTH_BOOL`, else
/// `GeneralRpn`) so live animated operands never clip against static per-primitive/per-cell AABBs.
#[cfg(test)]
fn pack_compound_batch_aabbs(
    lib: &CompiledLibrary,
    compounds: &[GpuCompound],
    compound_base: u32,
    scene_anim: Option<&csg_scene::SceneAnim>,
    out_aabbs: &mut Vec<Aabb>,
) -> Vec<BatchedGasEntry> {
    pack_compound_batch_aabbs_with_materials(
        lib,
        compounds,
        compound_base,
        scene_anim,
        None,
        out_aabbs,
    )
}

fn pack_compound_batch_aabbs_with_materials(
    lib: &CompiledLibrary,
    compounds: &[GpuCompound],
    compound_base: u32,
    scene_anim: Option<&csg_scene::SceneAnim>,
    materials: Option<&[GpuMaterial]>,
    out_aabbs: &mut Vec<Aabb>,
) -> Vec<BatchedGasEntry> {
    out_aabbs.clear();
    let mut entries = Vec::with_capacity(compounds.len());
    for (local_idx, comp) in compounds.iter().enumerate() {
        let cid = compound_base.saturating_add(local_idx as u32);
        let plan = if compound_has_prim_track(lib, comp, cid, scene_anim) {
            if (comp.flags & compound_flags::HAS_SMOOTH_BOOL) != 0 {
                CompoundGasPlan::SmoothSdf
            } else {
                CompoundGasPlan::GeneralRpn
            }
        } else {
            compound_gas_plan_with_materials(lib, comp, materials)
        };
        let sbt_offset = plan.sbt_offset();
        let aabb_offset = out_aabbs.len();
        let (aabb_count, primitive_offset, extra_input) = match plan {
            CompoundGasPlan::MultiAabbUnion { first_prim, count }
            | CompoundGasPlan::FirstHitUnion { first_prim, count } => {
                let p0 = first_prim as usize;
                out_aabbs.reserve(count);
                for prim in &lib.prims[p0..p0 + count] {
                    out_aabbs.push(sanitized_prim_aabb(prim));
                }
                (count, first_prim, None)
            }
            CompoundGasPlan::StandaloneRepeatCells {
                repeat_idx,
                cell_count,
            } => {
                if let Some(info) = repeat_geom_info(lib, repeat_idx) {
                    info.push_cell_aabbs(out_aabbs);
                } else {
                    out_aabbs.push(sanitized_compound_aabb(comp));
                }
                (
                    cell_count,
                    CSG_LEAF_EXT_BIT | CSG_LEAF_PER_CELL_BIT,
                    None,
                )
            }
            CompoundGasPlan::PureUnionWithRepeats {
                first_prim,
                prim_count,
                repeat_mode,
                repeat_aabb_count,
            } => {
                let op_start = comp.op_offset as usize;
                let op_end = op_start.saturating_add(comp.op_count as usize);
                let ops = lib.ops.get(op_start..op_end).unwrap_or(&[]);
                let rep_prim_offset = match repeat_mode {
                    RepeatAabbMode::PerCell => CSG_LEAF_EXT_BIT | CSG_LEAF_PER_CELL_BIT,
                    RepeatAabbMode::PerRepeat { first_repeat } => {
                        CSG_LEAF_EXT_BIT | first_repeat
                    }
                };
                if prim_count > 0 {
                    let p0 = first_prim as usize;
                    out_aabbs.reserve(prim_count + repeat_aabb_count);
                    for prim in &lib.prims[p0..p0 + prim_count] {
                        out_aabbs.push(sanitized_prim_aabb(prim));
                    }
                    let rep_aabb_offset = out_aabbs.len();
                    for op in ops {
                        if op.opcode == opcode::FINITE_REPEAT
                            && let Some(info) = repeat_geom_info(lib, op.arg0)
                        {
                            match repeat_mode {
                                RepeatAabbMode::PerCell => info.push_cell_aabbs(out_aabbs),
                                RepeatAabbMode::PerRepeat { .. } => {
                                    out_aabbs.push(info.overall_aabb())
                                }
                            }
                        }
                    }
                    let emitted_rep = out_aabbs.len() - rep_aabb_offset;
                    (
                        prim_count,
                        first_prim,
                        Some(BatchedGasInput {
                            aabb_offset: rep_aabb_offset,
                            aabb_count: emitted_rep,
                            primitive_offset: rep_prim_offset,
                        }),
                    )
                } else {
                    out_aabbs.reserve(repeat_aabb_count);
                    for op in ops {
                        if op.opcode == opcode::FINITE_REPEAT
                            && let Some(info) = repeat_geom_info(lib, op.arg0)
                        {
                            match repeat_mode {
                                RepeatAabbMode::PerCell => info.push_cell_aabbs(out_aabbs),
                                RepeatAabbMode::PerRepeat { .. } => {
                                    out_aabbs.push(info.overall_aabb())
                                }
                            }
                        }
                    }
                    let emitted = out_aabbs.len() - aabb_offset;
                    (emitted, rep_prim_offset, None)
                }
            }
            CompoundGasPlan::FirstHitUnionWithRepeats {
                repeat_mode,
                total_aabb_count,
            } => {
                let op_start = comp.op_offset as usize;
                let op_end = op_start.saturating_add(comp.op_count as usize);
                let ops = lib.ops.get(op_start..op_end).unwrap_or(&[]);
                out_aabbs.reserve(total_aabb_count);
                for op in ops {
                    match op.opcode {
                        opcode::PUSH_PRIM => {
                            if let Some(prim) = lib.prims.get(op.arg0 as usize) {
                                out_aabbs.push(sanitized_prim_aabb(prim));
                            }
                        }
                        opcode::FINITE_REPEAT => {
                            if let Some(info) = repeat_geom_info(lib, op.arg0) {
                                match repeat_mode {
                                    RepeatAabbMode::PerCell => {
                                        info.push_cell_aabbs(out_aabbs)
                                    }
                                    RepeatAabbMode::PerRepeat { .. } => {
                                        out_aabbs.push(info.overall_aabb())
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let emitted = out_aabbs.len() - aabb_offset;
                let prim_off = match repeat_mode {
                    RepeatAabbMode::PerCell => CSG_LEAF_EXT_BIT | CSG_LEAF_PER_CELL_BIT,
                    RepeatAabbMode::PerRepeat { .. } => CSG_LEAF_EXT_BIT,
                };
                (emitted, prim_off, None)
            }
            CompoundGasPlan::SinglePrim { prim_idx } => {
                out_aabbs.push(sanitized_compound_aabb(comp));
                (1, prim_idx, None)
            }
            CompoundGasPlan::RoadTileSubPatches {
                prim_idx,
                grid_nx,
                grid_nz,
                patch_shift,
                patch_cols,
                patch_rows,
            } => {
                if let Some(info) = road_tile_sub_patch_info(lib, prim_idx)
                    && info.layout.grid_nx as u32 == grid_nx
                    && info.layout.grid_nz as u32 == grid_nz
                    && info.patch_shift == patch_shift
                    && info.patch_cols == patch_cols
                    && info.patch_rows == patch_rows
                {
                    info.push_patch_aabbs(&lib.aux_planes, out_aabbs);
                    let emitted = out_aabbs.len() - aabb_offset;
                    debug_assert_eq!(emitted, (patch_cols as usize) * (patch_rows as usize));
                    let prim_offset = if patch_shift == ROAD_PATCH_SHIFT_16 {
                        CSG_ROAD_PATCH_16_BIT
                    } else {
                        0
                    };
                    (emitted, prim_offset, None)
                } else {
                    out_aabbs.push(sanitized_compound_aabb(comp));
                    (1, 0, None)
                }
            }
            CompoundGasPlan::SmoothSdf | CompoundGasPlan::GeneralRpn => {
                out_aabbs.push(sanitized_compound_aabb(comp));
                (1, 0, None)
            }
        };
        entries.push(BatchedGasEntry {
            aabb_offset,
            aabb_count,
            primitive_offset,
            extra_input,
            sbt_offset,
        });
    }
    entries
}

/// Slice of compiled compounds and optional animation metadata submitted to
/// [`build_compound_gases_batched`].
struct CompoundGasBatch<'a> {
    lib: &'a CompiledLibrary,
    compounds: &'a [GpuCompound],
    compound_base: u32,
    scene_anim: Option<&'a csg_scene::SceneAnim>,
    materials: Option<&'a [GpuMaterial]>,
}

/// Builds non-compacted (`compact: false`, `GeometryFlags::DISABLE_ANYHIT`) OptiX custom-primitive
/// GASes for `batch.compounds`, packing all AABBs into one grow-only `batch_device` buffer
/// uploaded with a single `cuMemcpyHtoDAsync_v2` transfer instead of per-compound pageable HtoD
/// copies.
fn build_compound_gases_batched(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Arc<Stream>,
    scratch: &mut Scratch,
    staging: &mut BatchedGasAabbStaging,
    batch: CompoundGasBatch<'_>,
    on_built: &mut dyn FnMut(u32, u32),
) -> Result<(Vec<Arc<Accel>>, Vec<u32>), String> {
    let mut gases = Vec::with_capacity(batch.compounds.len());
    let mut sbt_offsets = Vec::with_capacity(batch.compounds.len());
    if batch.compounds.is_empty() {
        return Ok((gases, sbt_offsets));
    }

    let entries = pack_compound_batch_aabbs_with_materials(
        batch.lib,
        batch.compounds,
        batch.compound_base,
        batch.scene_anim,
        batch.materials,
        &mut staging.host,
    );
    let total_aabbs = staging.host.len();
    if total_aabbs == 0 {
        return Ok((gases, sbt_offsets));
    }

    // Grow the contiguous batched AABB buffer in power-of-two counts so repeated scene/road-mode
    // switches perform zero steady-state VRAM reallocations.
    let need_alloc = staging
        .batch_device
        .as_ref()
        .is_none_or(|b| b.len() < total_aabbs);
    if need_alloc {
        let cap = total_aabbs.max(64).next_power_of_two();
        let buf = DeviceBuffer::<Aabb>::zeroed(stream, cap)
            .map_err(|e| format!("CSG batched AABB staging alloc ({cap} boxes) failed: {e}"))?;
        staging.batch_device = Some(buf);
    }
    let batch_ptr = staging
        .batch_device
        .as_ref()
        .ok_or_else(|| "CSG batched AABB buffer missing".to_string())?
        .cu_deviceptr();

    let total_bytes = total_aabbs
        .checked_mul(std::mem::size_of::<Aabb>())
        .ok_or_else(|| "CSG batched AABB byte size overflow".to_string())?;
    // SAFETY: `batch_device` owns at least `total_aabbs` `Aabb`s (`total_bytes` bytes) on
    // `stream`, `staging.host` holds `total_aabbs` initialized plain-`f32` `Aabb`s, and the
    // caller synchronizes `stream` before `staging.host` is reused or dropped.
    let h2d = unsafe {
        cu::cuMemcpyHtoDAsync_v2(
            batch_ptr,
            staging.host.as_ptr().cast(),
            total_bytes,
            stream.cu_stream(),
        )
    };
    if h2d != cu::cudaError_enum_CUDA_SUCCESS {
        return Err(format!(
            "CSG batched AABB H2D copy ({total_aabbs} boxes) failed ({h2d:?})"
        ));
    }

    let build_opts = csg_gas_build_opts();
    let total_gases = entries.len() as u32;
    fn copy_slice<'a>(
        pool: &'a mut HashMap<usize, DeviceBuffer<Aabb>>,
        stream: &Stream,
        batch_ptr: u64,
        aabb_offset: usize,
        count: usize,
    ) -> Result<&'a DeviceBuffer<Aabb>, String> {
        let aabb_stride = std::mem::size_of::<Aabb>();
        let dst_buf: &'a DeviceBuffer<Aabb> = match pool.entry(count) {
            std::collections::hash_map::Entry::Occupied(slot) => slot.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(DeviceBuffer::<Aabb>::zeroed(stream, count).map_err(|e| {
                    format!("CSG AABB pool alloc ({count} prims) failed: {e}")
                })?)
            }
        };
        let byte_off = aabb_offset
            .checked_mul(aabb_stride)
            .ok_or_else(|| "CSG batched AABB byte offset overflow".to_string())?;
        let copy_bytes = count
            .checked_mul(aabb_stride)
            .ok_or_else(|| "CSG batched AABB copy size overflow".to_string())?;
        let src_ptr = batch_ptr
            .checked_add(byte_off as u64)
            .ok_or_else(|| "CSG batched AABB device pointer overflow".to_string())?;
        // SAFETY: `src_ptr..src_ptr + copy_bytes` lies within `batch_device` populated by the
        // preceding stream-ordered H2D transfer, `dst_buf` owns exactly `copy_bytes` device bytes
        // on `stream`, and the previous `Accel::custom` on `stream` finished reading `dst_buf`.
        let d2d = unsafe {
            cu::cuMemcpyDtoDAsync_v2(
                dst_buf.cu_deviceptr(),
                src_ptr,
                copy_bytes,
                stream.cu_stream(),
            )
        };
        if d2d != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!(
                "CSG batched AABB D2D slice copy ({count} prims) failed ({d2d:?})"
            ));
        }
        Ok(dst_buf)
    }
    for (idx, entry) in entries.iter().enumerate() {
        let count = entry.aabb_count;
        let dst_buf = copy_slice(&mut staging.pool, stream, batch_ptr, entry.aabb_offset, count)?;
        let input0 = CustomPrimitives {
            aabbs: Keys::One(dst_buf),
            flags: &[GeometryFlags::DISABLE_ANYHIT],
            sbt_offsets: None,
            primitive_offset: entry.primitive_offset,
        };
        let gas = if let Some(extra) = entry.extra_input {
            let extra_buf = copy_slice(
                &mut staging.repeat_pool,
                stream,
                batch_ptr,
                extra.aabb_offset,
                extra.aabb_count,
            )?;
            let input1 = CustomPrimitives {
                aabbs: Keys::One(extra_buf),
                flags: &[GeometryFlags::DISABLE_ANYHIT],
                sbt_offsets: None,
                primitive_offset: extra.primitive_offset,
            };
            Accel::custom(optix_ctx, stream, scratch, &[input0, input1], build_opts).map_err(
                |e| {
                    format!(
                        "CSG compound GAS build (#{idx}, {count}+{} prims) failed: {e}",
                        extra.aabb_count
                    )
                },
            )?
        } else {
            Accel::custom(optix_ctx, stream, scratch, &[input0], build_opts)
                .map_err(|e| format!("CSG compound GAS build (#{idx}, {count} prims) failed: {e}"))?
        };
        gases.push(gas);
        sbt_offsets.push(entry.sbt_offset);
        on_built((idx + 1) as u32, total_gases);
    }

    Ok((gases, sbt_offsets))
}

/// Selects the best crowd actor to poke along `(origin, forward)` using a 2-tier view cone:
/// - Tier 1 (in-frustum look ray, `dot >= 0.72` ≈ ±44°): strong angular preference
///   `dist * (1.0 + 10.0 * (1.0 - dot))` so an off-screen side pedestrian never steals a poke from
///   an actor directly under the crosshair.
/// - Tier 2 (wide forward hemisphere fallback, `dot > 0.30`): same angular score if Tier 1 is empty.
///
/// Skips culled actors (`dist > cull_dist_m`) and `exclude_actor` (the currently possessed actor).
fn select_poke_target(
    states: &[csg_actors::ActorStatePod],
    origin: [f32; 3],
    forward: [f32; 3],
    cull_dist_m: f32,
    exclude_actor: Option<usize>,
) -> Option<(usize, Vec3)> {
    const INNER_CONE_DOT: f32 = 0.72;
    const OUTER_CONE_DOT: f32 = 0.30;
    const ANGLE_WEIGHT: f32 = 10.0;

    let cam_pos = Vec3::new(origin[0], origin[1], origin[2]);
    let cam_fwd = {
        let f = Vec3::new(forward[0], forward[1], forward[2]);
        if f.len_sq() > 1e-6 { f.norm() } else { Vec3::Z }
    };
    let max_dist = if cull_dist_m.is_finite() && cull_dist_m > 0.0 {
        cull_dist_m
    } else {
        f32::INFINITY
    };

    let mut best_inner: Option<(usize, f32, Vec3)> = None;
    let mut best_outer: Option<(usize, f32, Vec3)> = None;
    for (idx, st) in states.iter().enumerate() {
        if Some(idx) == exclude_actor {
            continue;
        }
        let p = Vec3::new(st.pos_yaw[0], st.pos_yaw[1], st.pos_yaw[2]);
        let delta = p - cam_pos;
        let d2 = delta.len_sq();
        if !d2.is_finite() || d2 < 1e-6 {
            continue;
        }
        let dist = d2.sqrt();
        if dist > max_dist {
            continue;
        }
        let dot = delta.dot(cam_fwd) / dist;
        if !dot.is_finite() || dot <= OUTER_CONE_DOT {
            continue;
        }
        let score = dist * (1.0 + ANGLE_WEIGHT * (1.0 - dot));
        if dot >= INNER_CONE_DOT {
            if best_inner.is_none_or(|(_, best_s, _)| score < best_s) {
                best_inner = Some((idx, score, p));
            }
        } else if best_outer.is_none_or(|(_, best_s, _)| score < best_s) {
            best_outer = Some((idx, score, p));
        }
    }
    best_inner
        .or(best_outer)
        .map(|(idx, _, pos)| (idx, pos))
}

/// Converts `nv-demo` [`CameraProjection`] to [`SdgProjection`].
#[inline]
pub const fn to_sdg_projection(proj: CameraProjection) -> SdgProjection {
    match proj {
        CameraProjection::Pinhole => SdgProjection::Pinhole,
        CameraProjection::Fisheye180 => SdgProjection::Fisheye180,
        CameraProjection::Equirect360 => SdgProjection::Equirect360,
        CameraProjection::SlitCam => SdgProjection::SlitCam,
    }
}

/// Owns the active `SceneRegistry`, compiled `SceneBuilt` (world, traffic, crowd, hints),
/// bounded `SceneBuilt` LRU cache, batched per-compound OptiX GAS cache, and flat GPU buffers.
pub struct CsgGpuHost {
    registry: SceneRegistry,
    scene_key: CsgSceneKey,
    active_reg_idx: Option<usize>,
    scene: Option<SceneBuilt>,
    /// Most-recently-used `SceneBuilt` cache for instant scene / road-mode switches.
    scene_cache: VecDeque<(CsgSceneKey, SceneBuilt)>,
    /// Bounded 2-slot (`<= 128 MiB`) VRAM-budgeted LRU cache of inactive GPU scene bundles
    /// (per-compound OptiX GASes + static library buffers) for `< 5 ms` hot scene switches.
    gpu_scene_cache: GpuSceneLru<GpuSceneBundle>,
    /// BLAKE3-verified on-disk cache persisting compiled `SceneBuilt` worlds across restarts.
    disk_cache: SceneDiskCache,
    /// Provenance of the most recent scene load (`None` / `Built` / `MemoryHit` / `DiskHit`).
    last_load_source: SceneLoadSource,
    /// True if `spawn_crowd_stress` mutated `self.scene` (don't cache mutated stress grids).
    scene_mutated_stress: bool,
    crowd_frozen: bool,
    pending_metadata: Option<SceneLoadedMetadata>,
    packed: PackedGpuScene,
    /// Per-compound cached OptiX custom-primitive GASes (indexed by `compound_id`).
    compound_gases: Vec<Arc<Accel>>,
    /// Per-compound SBT hit-group offset (`CSG_SBT_PRIM_OFFSET` = 10 or `CSG_SBT_OFFSET` = 8).
    compound_sbt_offsets: Vec<u32>,
    /// Per-compound semantic class masks (`WorldScene::semantic_masks`, csg-rs P41; indexed by
    /// `compound_id`).
    compound_semantic_masks: Vec<u64>,
    compounds_buf: GrowDeviceBuffer<GpuCompound>,
    ops_buf: GrowDeviceBuffer<GpuOp>,
    prims_buf: GrowDeviceBuffer<GpuPrim>,
    aux_planes_buf: GrowDeviceBuffer<[f32; 4]>,
    guard_aabbs_buf: GrowDeviceBuffer<GpuAabb>,
    repeats_buf: GrowDeviceBuffer<GpuRepeat>,
    gas_aabb_staging: BatchedGasAabbStaging,
    materials_buf: GrowDeviceBuffer<GpuMaterial>,
    instances_buf: GrowDeviceBuffer<GpuInstance>,
    prev_xforms_buf: GrowDeviceBuffer<[f32; 12]>,
    /// Hidden-semantics mask the IAS visibility masks and `sem_partial_buf` describe
    /// (viewport category filter, [`Self::apply_semantic_filter`]).
    sem_hidden: u64,
    /// Hidden-OSM feature-class bitmask the IAS visibility masks and `sem_partial_buf` describe
    /// (viewport eye-filter OSM section, [`Self::apply_semantic_filter`]).
    osm_hidden: u32,
    /// The packed instances changed since `sem_partial_buf` was filled (recomputed lazily, only
    /// while something is hidden).
    sem_partial_stale: bool,
    /// Host copy of the partial bitset (`semantic_filter::fill_partial_bits`), reused.
    sem_partial_host: Vec<u32>,
    /// Device partial bitset; empty (device pointer 0 = every instance partial) when no slot is
    /// unaffected, so the intersection programs skip the bitset load entirely.
    sem_partial_buf: GrowDeviceBuffer<u32>,
    /// Host scratch for P42 per-slot object key words (`(is_primary << 31) | object_id`), reused.
    instance_obj_keys_host: Vec<u32>,
    /// Reusable per-`object_id` scratch table (`u32::MAX` when idle) ensuring O(visible) primary
    /// slot selection with zero steady-state allocations.
    obj_primary_slot_scratch: Vec<u32>,
    /// Parallel device array of P42 object key words (`u32[instance_count]`) read by `ovl_axes`.
    instance_obj_keys_buf: GrowDeviceBuffer<u32>,
    /// Parallel device array of packed procedural sign-text handles (`u32[instance_count]`).
    instance_text_buf: GrowDeviceBuffer<u32>,
    /// Static per-scene deduplicated ASCII byte pool for `CSG_PROC_SIGN_TEXT`.
    sign_text_bytes_buf: GrowDeviceBuffer<u8>,
    pinned_staging: Option<PinnedStagingBuffer>,
    pinned_prev_staging: Option<PinnedStagingBuffer>,
    prev_packed_len: usize,
    prev_dyn_sig: Vec<(u32, u32)>,
    prev_non_crowd_dyn_count: usize,
    crowd_at_dyn_tail: bool,
    dyn_packed_scratch: Vec<GpuInstance>,
    dyn_prev_scratch: Vec<[f32; 12]>,
    dyn_prev_lods: Vec<u8>,
    static_gpu_bytes: usize,
    last_mat_state: (u32, u32),
    last_pack_cam: [f32; 3],
    last_pack_fwd: [f32; 3],
    last_pack_cam_params: Option<CsgCameraParams>,
    last_pack_lod_key: Option<LodConfigKey>,
    last_pack_omni: bool,
    /// `gpu_crowd_active` mode used for the last completed `FullRepack`, so switching between
    /// CPU crowd culling and GPU-direct all-bone scatter forces an immediate full repack.
    last_pack_gpu_crowd: bool,
    last_traffic_bits: u32,
    ias_dirty: bool,
    traffic_dirty: bool,
    /// Active CSG scene telemetry reported back to the UI each frame.
    stats: CsgStats,
    /// Cached per-scene crowd/traffic topology summary (refreshed only on scene build or stress spawn).
    sim_summary: SceneSimSummary,
    /// Host wall duration (ms) of the latest CPU `SoaTrafficDriver::step` (`0.0` when paused).
    last_traffic_step_ms: f32,
    active_possess: Option<PossessInfo>,
    next_vehicle_cursor: usize,
    /// Maps active selection keys to their authoritative `WorldScene` [`csg_scene::TransformTarget`]
    /// so even ungrouped `user_id == 0` instances transform independently.
    gizmo_targets: std::collections::HashMap<u32, csg_scene::TransformTarget>,
    /// Lazy rest-state transforms recorded on the first gizmo edit of each selection key for `Reset`.
    gizmo_rest: std::collections::HashMap<u32, GizmoRestEntry>,
    /// Drag-start snapshot held while a CSG gizmo gesture is live (prevents cumulative FP drift).
    active_gizmo_drag: Option<ActiveCsgGizmoDrag>,
    /// Latest committed CSG gizmo edit generation echoed back to the UI.
    gizmo_edit_gen: u64,
}

#[derive(Clone, Debug)]
struct GizmoRestEntry {
    root_pivot: Option<(u32, csg_core::Mat3x4)>,
    members: Vec<(PackedInstanceSource, csg_core::Mat3x4)>,
}

#[derive(Clone, Debug)]
struct ActiveCsgGizmoDrag {
    key: u32,
    target: csg_scene::TransformTarget,
    start_pivot: csg_core::Mat3x4,
    start_pivot_inv: glam::Mat4,
    start_members: Vec<(PackedInstanceSource, csg_core::Mat3x4)>,
    packed_slots: Vec<(usize, usize)>,
}

#[inline]
fn mat3x4_to_glam_mat4(m: [f32; 12]) -> glam::Mat4 {
    glam::Mat4::from_cols(
        glam::Vec4::new(m[0], m[4], m[8], 0.0),
        glam::Vec4::new(m[1], m[5], m[9], 0.0),
        glam::Vec4::new(m[2], m[6], m[10], 0.0),
        glam::Vec4::new(m[3], m[7], m[11], 1.0),
    )
}

#[inline]
fn glam_mat4_to_mat3x4(m: glam::Mat4) -> csg_core::Mat3x4 {
    csg_core::Mat3x4([
        m.x_axis.x, m.y_axis.x, m.z_axis.x, m.w_axis.x,
        m.x_axis.y, m.y_axis.y, m.z_axis.y, m.w_axis.y,
        m.x_axis.z, m.y_axis.z, m.z_axis.z, m.w_axis.z,
    ])
}

/// Cached per-scene simulation counts computed once when a scene builds or spawns stress actors
/// so steady-state telemetry sampling stays O(traffic_vehicles) with zero heap allocations.
#[derive(Clone, Copy, Debug, Default)]
struct SceneSimSummary {
    crowd_archetypes: [u32; 4],
    crowd_dofs: u32,
    crowd_walkways: u32,
    crowd_skeleton_edges: u32,
    traffic_dyn_instances: u32,
}

fn compute_scene_sim_summary(scene: &SceneBuilt) -> SceneSimSummary {
    let mut crowd_archetypes = [0u32; 4];
    let mut crowd_dofs = 0u32;
    let mut crowd_skeleton_edges = 0u32;
    for desc in &scene.crowd.descs {
        if let Some(topo) = scene.crowd.topologies.get(desc.archetype_id as usize) {
            let slot = match topo.plan.archetype {
                ArchetypeKind::HumanHero | ArchetypeKind::HumanSculpted => 0,
                ArchetypeKind::HumanCrowd => 1,
                ArchetypeKind::RoadSignStickman => 2,
                ArchetypeKind::Quadruped | ArchetypeKind::QuadrupedSculpted => 3,
            };
            crowd_archetypes[slot] = crowd_archetypes[slot].saturating_add(1);
            crowd_dofs = crowd_dofs.saturating_add(topo.nv as u32);
        }
        if let Some(skel) = scene.crowd.archetype_skeleton(desc.archetype_id as usize) {
            let edges = skel
                .joints
                .iter()
                .enumerate()
                .filter(|&(k, j)| j.parent.is_some_and(|p| usize::from(p) < k))
                .count() as u32;
            crowd_skeleton_edges = crowd_skeleton_edges.saturating_add(edges);
        }
    }
    let crowd_walkways = scene.hints.walkways.len() as u32;
    let traffic_dyn_instances = scene
        .world
        .dynamic_instances()
        .len()
        .saturating_sub(scene.crowd_inst_ids.len()) as u32;
    SceneSimSummary {
        crowd_archetypes,
        crowd_dofs,
        crowd_walkways,
        crowd_skeleton_edges,
        traffic_dyn_instances,
    }
}

impl Default for CsgGpuHost {
    fn default() -> Self {
        Self::new()
    }
}

impl CsgGpuHost {
    /// Creates an empty host in `Off (Classic)` mode backed by [`csg_scenes::default_scene_registry`].
    pub fn new() -> Self {
        Self {
            registry: csg_scenes::default_scene_registry(),
            scene_key: CsgSceneKey::default(),
            active_reg_idx: None,
            scene: None,
            scene_cache: VecDeque::with_capacity(SCENE_LRU_MAX_ENTRIES),
            gpu_scene_cache: GpuSceneLru::new(GPU_SCENE_CACHE_MAX_SLOTS, GPU_SCENE_CACHE_MAX_BYTES),
            disk_cache: SceneDiskCache::default_cache(),
            last_load_source: SceneLoadSource::None,
            scene_mutated_stress: false,
            crowd_frozen: false,
            pending_metadata: None,
            packed: PackedGpuScene::new(),
            compound_gases: Vec::new(),
            compound_sbt_offsets: Vec::new(),
            compound_semantic_masks: Vec::new(),
            compounds_buf: GrowDeviceBuffer::default(),
            ops_buf: GrowDeviceBuffer::default(),
            prims_buf: GrowDeviceBuffer::default(),
            aux_planes_buf: GrowDeviceBuffer::default(),
            guard_aabbs_buf: GrowDeviceBuffer::default(),
            repeats_buf: GrowDeviceBuffer::default(),
            gas_aabb_staging: BatchedGasAabbStaging {
                host: Vec::with_capacity(512),
                batch_device: None,
                pool: HashMap::new(),
                repeat_pool: HashMap::new(),
            },
            materials_buf: GrowDeviceBuffer::default(),
            instances_buf: GrowDeviceBuffer::default(),
            prev_xforms_buf: GrowDeviceBuffer::default(),
            sem_hidden: 0,
            osm_hidden: 0,
            sem_partial_stale: true,
            sem_partial_host: Vec::new(),
            sem_partial_buf: GrowDeviceBuffer::default(),
            instance_obj_keys_host: Vec::new(),
            obj_primary_slot_scratch: Vec::new(),
            instance_obj_keys_buf: GrowDeviceBuffer::default(),
            instance_text_buf: GrowDeviceBuffer::default(),
            sign_text_bytes_buf: GrowDeviceBuffer::default(),
            pinned_staging: None,
            pinned_prev_staging: None,
            prev_packed_len: 0,
            prev_dyn_sig: Vec::new(),
            prev_non_crowd_dyn_count: 0,
            crowd_at_dyn_tail: false,
            dyn_packed_scratch: Vec::with_capacity(1024),
            dyn_prev_scratch: Vec::with_capacity(1024),
            dyn_prev_lods: Vec::with_capacity(1024),
            static_gpu_bytes: 0,
            last_mat_state: (u32::MAX, u32::MAX),
            last_pack_cam: [f32::NAN; 3],
            last_pack_fwd: [f32::NAN; 3],
            last_pack_cam_params: None,
            last_pack_lod_key: None,
            last_pack_omni: false,
            last_pack_gpu_crowd: false,
            last_traffic_bits: u32::MAX,
            ias_dirty: false,
            traffic_dirty: false,
            stats: CsgStats::default(),
            sim_summary: SceneSimSummary::default(),
            last_traffic_step_ms: 0.0,
            active_possess: None,
            next_vehicle_cursor: 0,
            gizmo_targets: std::collections::HashMap::new(),
            gizmo_rest: std::collections::HashMap::new(),
            active_gizmo_drag: None,
            gizmo_edit_gen: 0,
        }
    }

    /// Returns `true` when any registered CSG scene is loaded and active.
    pub fn is_active(&self) -> bool {
        self.scene_key.scene_idx != 0 && self.scene.is_some()
    }

    /// Returns the currently loaded [`CsgSceneKey`].
    pub fn scene_key(&self) -> CsgSceneKey {
        self.scene_key
    }

    /// Returns live on-disk scene cache entry count, total bytes, and latest hit/miss provenance.
    pub fn scene_cache_stats(&self) -> SceneCacheStats {
        let disk = self.disk_cache.stats();
        let last_hit = matches!(
            self.last_load_source,
            SceneLoadSource::MemoryHit | SceneLoadSource::DiskHit
        );
        SceneCacheStats {
            entries: disk.entries,
            total_bytes: disk.total_bytes,
            last_hit,
            last_source: self.last_load_source,
        }
    }

    /// Clears both the in-memory `SceneBuilt` LRU cache, the 2-slot GPU scene GAS cache, and the
    /// BLAKE3 on-disk scene cache, returning the refreshed [`SceneCacheStats`].
    pub fn clear_scene_cache(&mut self) -> SceneCacheStats {
        self.scene_cache.clear();
        self.gpu_scene_cache.clear();
        if let Err(err) = self.disk_cache.clear() {
            eprintln!("nv-demo: failed to clear CSG scene disk cache: {err}");
        }
        self.last_load_source = SceneLoadSource::None;
        self.scene_cache_stats()
    }

    /// Computes the finite world-space AABB `(min, max)` covering all bounded static geometry of
    /// the active CSG scene (excluding unbounded planes/ocean slabs `> 4000 m`), used to size the
    /// L1.2 Sun-Visibility column table and 3D macro-cell grid.
    pub fn static_world_bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        const MAX_FINITE_EXTENT_M: f32 = 4000.0;
        let scene = self.scene.as_ref()?;
        let world = &scene.world;
        let mut union = CsgAabb::EMPTY;
        let is_bounded = |b: CsgAabb| -> bool {
            b.is_finite()
                && !b.is_empty()
                && (b.max.x - b.min.x) <= MAX_FINITE_EXTENT_M
                && (b.max.y - b.min.y) <= MAX_FINITE_EXTENT_M
                && (b.max.z - b.min.z) <= MAX_FINITE_EXTENT_M
        };
        for chunk in world.chunks() {
            if is_bounded(chunk.bounds) {
                union = union.union(chunk.bounds);
            } else {
                for inst in chunk.instances() {
                    if !inst.is_visible() {
                        continue;
                    }
                    if let Some(asm) = world.assembly(inst.assembly_id) {
                        let b = inst.xform.xform_aabb(asm.local_aabb);
                        if is_bounded(b) {
                            union = union.union(b);
                        }
                    }
                }
            }
        }
        if union.is_empty() || !union.is_finite() {
            return None;
        }
        Some((
            [union.min.x, union.min.y, union.min.z],
            [union.max.x, union.max.y, union.max.z],
        ))
    }

    /// Collects all static visible CSG instances across the entire scene (independent of camera
    /// frustum culling and excluding all `DYNAMIC`/`MOTION_BLUR`/`CROWD_BONE` actors/vehicles)
    /// into parallel `(out_csg, out_optix)` arrays for the one-shot `__raygen__bake_sun_cols`
    /// OptiX column-span bake without disturbing the active frustum-culled IAS or GPU buffers.
    pub fn collect_static_sun_bake_instances(
        &mut self,
        out_csg: &mut Vec<GpuInstance>,
        out_optix: &mut Vec<Instance>,
    ) {
        out_csg.clear();
        out_optix.clear();
        if !self.is_active() {
            return;
        }
        let Some(ref mut scene) = self.scene else {
            return;
        };
        let gas_count = self.compound_gases.len();
        if gas_count == 0 {
            return;
        }
        let mut full_packed = PackedGpuScene::new();
        scene.world.pack_all(Vec3::ZERO, &mut full_packed);
        let slice = full_packed.instances_slice();
        out_csg.reserve(slice.len());
        out_optix.reserve(slice.len());
        for gpu_inst in slice {
            if out_csg.len() >= (1 << 24) {
                break;
            }
            if (gpu_inst.flags & inst_flags::VISIBLE) == 0 {
                continue;
            }
            if (gpu_inst.flags
                & (inst_flags::DYNAMIC | inst_flags::MOTION_BLUR | inst_flags::CROWD_BONE))
                != 0
            {
                continue;
            }
            let cid = gpu_inst.compound_id as usize;
            let Some((gas_idx, true)) = optix_slot_gas(cid, gas_count) else {
                continue;
            };
            let slot = out_csg.len() as u32;
            out_csg.push(*gpu_inst);
            let mut inst = Instance::new(&self.compound_gases[gas_idx]);
            inst.mask = csg_instance_base_mask(gpu_inst.flags);
            inst.id = slot;
            inst.sbt_offset = self
                .compound_sbt_offsets
                .get(cid)
                .copied()
                .unwrap_or(CSG_SBT_OFFSET);
            inst.flags = OPTIX_INST_DISABLE_ANYHIT;
            inst.transform = gpu_inst.xform;
            out_optix.push(inst);
        }
    }

    /// Returns the human-readable display name for 1-based `scene_idx` (`0` -> `"Classic"`).
    pub fn scene_display_name(&self, scene_idx: u32) -> &'static str {
        scene_idx
            .checked_sub(1)
            .and_then(|i| self.registry.get_by_index(i as usize))
            .map_or("Classic", |m| m.descriptor().name)
    }

    /// Returns `true` when the active scene has dynamic moving traffic actors (legacy or SoA).
    pub fn has_traffic(&self) -> bool {
        self.scene.as_ref().is_some_and(|s| !s.traffic.is_empty())
    }

    /// Returns `true` when the active scene has a lane-graph `SceneTraffic` driver eligible for
    /// `PlanKind::Traffic` v1 GPU simulation.
    pub fn has_lane_graph_traffic(&self) -> bool {
        self.scene
            .as_ref()
            .is_some_and(|s| s.traffic.has_lane_graph() && s.traffic.vehicle_count() > 0)
    }

    /// Returns `true` when the active scene has articulated crowd actors (pedestrians/animals).
    pub fn has_crowd(&self) -> bool {
        self.scene
            .as_ref()
            .is_some_and(|s| s.crowd.actor_count() > 0)
    }

    /// Returns `true` when the active scene declares real-time turntable or CSG Boolean operand
    /// animations (`WorldScene::scene_anim`).
    pub fn has_scene_anim(&self) -> bool {
        self.scene.as_ref().is_some_and(|s| s.world.has_scene_anim())
    }

    /// Evaluates the active scene's declarative [`csg_scene::SceneAnim`] tracks at `time_s`,
    /// marking dynamic instances dirty for TLAS `UPDATE` and streaming updated `GpuPrim`
    /// transforms asynchronously into `prims_buf` with zero GAS rebuilds.
    pub fn step_scene_anim(
        &mut self,
        stream: &Arc<Stream>,
        time_s: f32,
    ) -> Result<bool, String> {
        let Some(ref mut scene) = self.scene else {
            return Ok(false);
        };
        if !scene.world.has_scene_anim() {
            return Ok(false);
        }
        let dirty = scene.world.eval_scene_anim(time_s);
        if dirty.instances_dirty {
            self.traffic_dirty = true;
        }
        if dirty.prims_dirty {
            self.prims_buf.upload(stream, &scene.world.library.prims)?;
        }
        Ok(dirty.any())
    }

    /// Returns the latest CSG telemetry for the UI.
    pub fn stats(&self) -> CsgStats {
        self.stats
    }

    /// Samples a zero-allocation, `Copy` [`SimTelemetry`] snapshot of the active scene's Crowd,
    /// Locomotion, and Traffic state without triggering any blocking GPU readbacks.
    #[expect(
        clippy::too_many_arguments,
        reason = "aggregates live crowd and traffic backends, LOD policy, GPU camera flag, and stepping state in one pass"
    )]
    pub fn sample_sim_telemetry(
        &self,
        crowd_backend: ActiveCrowdBackend,
        crowd_step_ms: f32,
        crowd_lod: CrowdLodParams,
        cuda_crowd: Option<&CudaCrowdBackend>,
        traffic_backend: ActiveTrafficBackend,
        traffic_step_ms: f32,
        cuda_traffic: Option<&CudaTrafficBackend>,
        gpu_camera_active: bool,
        pose_frozen: bool,
        traffic_stepping: bool,
        sim_rate: f32,
    ) -> SimTelemetry {
        let Some(ref scene) = self.scene else {
            return SimTelemetry::default();
        };

        let crowd_actors = scene.crowd.actor_count() as u32;
        let crowd_bones = scene.crowd.bone_count() as u32;
        let crowd_joints = scene.crowd.world_joints.len() as u32;
        let (l1, l2, cull) = crowd_lod.resolve_dists();
        let crowd_lod_mode = if !crowd_lod.enabled {
            4u8
        } else {
            match crowd_lod.force_lod {
                Some(0) => 1u8,
                Some(1) => 2u8,
                Some(2..) => 3u8,
                None => 0u8,
            }
        };

        let (
            crowd_plan_version,
            crowd_kernel_count,
            crowd_strict_f32,
            crowd_obstacles,
            crowd_gpu_bytes,
            crowd_gpu_fault,
            crowd_ias_rebuilds,
            crowd_skeleton_edges,
        ) = if crowd_backend == ActiveCrowdBackend::Cuda
            && let Some(cc) = cuda_crowd
        {
            let gpu_edges = cc.skeleton_edges_device_ptr().1;
            (
                cc.plan_version(),
                cc.kernel_count(),
                cc.math_mode() == nvrtc::MathMode::StrictF32,
                cc.obstacle_count(),
                cc.gpu_bytes(),
                cc.last_fault(),
                cc.ias_rebuild_count(),
                if gpu_edges > 0 {
                    gpu_edges
                } else {
                    self.sim_summary.crowd_skeleton_edges
                },
            )
        } else {
            (0, 0, false, 0, 0, 0, 0, self.sim_summary.crowd_skeleton_edges)
        };

        let traffic_has_lane_graph = scene.traffic.has_lane_graph();
        let traffic_vehicles = scene.traffic.vehicle_count() as u32;
        let (
            traffic_plan_version,
            traffic_kernel_count,
            traffic_gpu_bytes,
            traffic_moving,
            traffic_avg_speed_mps,
            traffic_max_speed_mps,
            traffic_respawns,
            traffic_stale_releases,
            traffic_deadlock_relocations,
            traffic_aeb_active,
            traffic_yield_active,
            traffic_ias_rebuilds,
            effective_traffic_step_ms,
        ) = if traffic_backend == ActiveTrafficBackend::Cuda
            && let Some(ct) = cuda_traffic
        {
            let g = ct.last_globals();
            let f = ct.last_fleet_stats();
            (
                ct.plan_version(),
                ct.kernel_count(),
                ct.gpu_bytes(),
                f.moving,
                f.avg_speed_mps,
                f.max_speed_mps,
                u64::from(g.respawns),
                u64::from(g.stale_releases),
                u64::from(g.deadlock_relocations),
                g.aeb_active_count,
                g.yield_active_count,
                ct.ias_rebuild_count(),
                if traffic_stepping && !pose_frozen {
                    traffic_step_ms
                } else {
                    0.0
                },
            )
        } else {
            let mut moving = 0u32;
            let mut speed_sum = 0.0_f32;
            let mut speed_max = 0.0_f32;
            let mut counted = 0u32;
            if traffic_vehicles > 0 {
                scene.traffic.for_each_vehicle_xz(&mut |_, _, speed_mps, _| {
                    if speed_mps.is_finite() && speed_mps >= 0.0 {
                        counted = counted.saturating_add(1);
                        speed_sum += speed_mps;
                        if speed_mps > speed_max {
                            speed_max = speed_mps;
                        }
                        if speed_mps > 0.25 {
                            moving = moving.saturating_add(1);
                        }
                    }
                });
            }
            let avg_speed = if counted > 0 {
                speed_sum / counted as f32
            } else {
                0.0
            };
            let rt_stats = if traffic_vehicles > 0 {
                scene.traffic.runtime_stats()
            } else {
                Default::default()
            };
            let (mut aeb_cnt, mut yield_cnt) = (0u32, 0u32);
            if traffic_vehicles > 0 {
                for hz in scene.traffic.hazards() {
                    if hz.state == hazard_state::PED_AEB {
                        aeb_cnt = aeb_cnt.saturating_add(1);
                    } else if hz.state == hazard_state::PED_YIELD {
                        yield_cnt = yield_cnt.saturating_add(1);
                    }
                }
            }
            (
                0,
                0,
                0,
                moving,
                avg_speed,
                speed_max,
                rt_stats.respawns,
                rt_stats.stale_reservation_releases,
                rt_stats.deadlock_relocations,
                aeb_cnt,
                yield_cnt,
                0,
                if traffic_stepping && !pose_frozen {
                    if traffic_step_ms > 0.0 {
                        traffic_step_ms
                    } else {
                        self.last_traffic_step_ms
                    }
                } else {
                    0.0
                },
            )
        };

        SimTelemetry {
            crowd_backend,
            crowd_plan_version,
            crowd_kernel_count,
            crowd_strict_f32,
            crowd_actors,
            crowd_archetypes: self.sim_summary.crowd_archetypes,
            crowd_bones,
            crowd_joints,
            crowd_skeleton_edges,
            crowd_dofs: self.sim_summary.crowd_dofs,
            crowd_walkways: self.sim_summary.crowd_walkways,
            crowd_obstacles,
            crowd_step_ms,
            crowd_gpu_bytes,
            pose_frozen,
            sim_rate: if pose_frozen { 0.0 } else { sim_rate.max(0.0) },
            crowd_lod_dists_m: [l1, l2, cull],
            crowd_lod_mode,
            crowd_ground_misses: scene.world.crowd_nav.ground_misses(),
            crowd_gpu_fault,
            crowd_ias_rebuilds,
            gpu_camera_active,
            traffic_backend,
            traffic_plan_version,
            traffic_kernel_count,
            traffic_gpu_bytes,
            traffic_has_lane_graph,
            traffic_stepping: traffic_stepping && !pose_frozen && traffic_vehicles > 0,
            traffic_vehicles,
            traffic_moving,
            traffic_avg_speed_mps,
            traffic_max_speed_mps,
            traffic_dyn_instances: self.sim_summary.traffic_dyn_instances,
            traffic_step_ms: effective_traffic_step_ms,
            traffic_respawns,
            traffic_stale_releases,
            traffic_deadlock_relocations,
            traffic_aeb_active,
            traffic_yield_active,
            traffic_ias_rebuilds,
        }
    }

    /// Returns `true` if freshly built scene metadata is waiting to be sent to the UI thread.
    pub fn has_pending_metadata(&self) -> bool {
        self.pending_metadata.is_some()
    }

    /// Takes freshly built scene metadata (viewpoints + collision-verified rails) once per rebuild.
    pub fn take_loaded_metadata(&mut self) -> Option<SceneLoadedMetadata> {
        self.pending_metadata.take()
    }

    /// Returns references to the active `WorldScene` and `SceneHints`, if a CSG scene is loaded.
    pub fn world_and_hints(&self) -> Option<(&WorldScene, &SceneHints)> {
        self.scene.as_ref().map(|s| (&s.world, &s.hints))
    }

    /// Returns a reference to the active articulated crowd simulation, if a CSG scene is loaded.
    pub fn active_crowd(&self) -> Option<&CrowdSim> {
        self.scene.as_ref().map(|s| &s.crowd)
    }

    /// Returns a mutable reference to the active [`SceneBuilt`] for GPU crowd stepping/syncing.
    pub fn active_scene_mut(&mut self) -> Option<&mut SceneBuilt> {
        self.scene.as_mut()
    }

    /// Fills `out` with the OptiX `OptixTraversableHandle` (`u64`) for every cached compound GAS.
    pub fn fill_compound_gas_handles(&self, out: &mut Vec<u64>) {
        out.clear();
        out.reserve(self.compound_gases.len());
        for gas in &self.compound_gases {
            out.push(gas.handle());
        }
    }

    /// Returns the cached SBT hit-group offset (`CSG_SBT_PRIM_OFFSET` = 10 or `CSG_SBT_OFFSET`
    /// = 8) for every compound that has a GAS.
    pub fn compound_sbt_offsets(&self) -> &[u32] {
        &self.compound_sbt_offsets
    }

    /// Returns the per-compound semantic class masks (`WorldScene::semantic_masks`, csg-rs P41)
    /// for every compound in the active scene library, indexed by `compound_id`.
    #[expect(
        dead_code,
        reason = "accessor reserved for Wave B GPU semantic-mask consumers"
    )]
    pub fn compound_semantic_masks(&self) -> &[u64] {
        &self.compound_semantic_masks
    }

    /// Computes the exact 1:1 mapping `bone_slot_map[gidx] -> packed_instance_slot` (or `u32::MAX`
    /// when a bone is frustum/LOD-culled from `self.packed`) in O(`dyn_count + total_bones`) time.
    ///
    /// Uses `(user_id, compound_id, canonical_xform_bits)` matching along the strictly monotonic
    /// ascending `crowd_inst_ids` order so partial frustum culling, `-0.0` vs `+0.0` float signs,
    /// or identical adjacent bone materials can never cross-wire slots.
    pub fn fill_crowd_bone_slot_map(&self, out: &mut Vec<u32>) {
        out.clear();
        let Some(ref scene) = self.scene else {
            return;
        };
        let n_bones = scene.crowd.bone_count();
        if n_bones == 0 || scene.crowd_inst_ids.len() < n_bones {
            return;
        }
        out.resize(n_bones, u32::MAX);

        let slice = self.packed.instances_slice();
        let dyn_count = slice
            .iter()
            .take_while(|inst| (inst.flags & inst_flags::DYNAMIC) != 0)
            .count();

        let mut gidx = 0usize;
        for (slot, gpu_inst) in slice[..dyn_count].iter().enumerate() {
            // The packer derives this bit from the world's kind tag; `user_id` ranges are not
            // guaranteed unique across generators.
            if (gpu_inst.flags & inst_flags::CROWD_BONE) == 0 {
                continue;
            }
            let target_bits = xform_to_bits(gpu_inst.xform);
            let saved_gidx = gidx;
            let mut matched = false;
            while gidx < n_bones {
                let bone_inst_id = scene.crowd_inst_ids[gidx];
                let Some(world_inst) = scene.world.dynamic_instance(bone_inst_id) else {
                    gidx += 1;
                    continue;
                };
                // `WorldScene::pack_visible` emits the compound bound to `world_inst.assembly_id`.
                // After `sync_crowd_to_world`, a LOD2 actor's root bone switches its assembly to
                // `lod2_pawn_compound` (`bone_outs[gidx].compound_id`) while
                // `bones[gidx].compound_id` stays the LOD0 pelvis compound. Resolve from
                // `world_inst`'s assembly (falling back to `bone_outs` / `bones`) so cold-start,
                // LOD0/LOD1, and LOD2 pawn bones all match 1:1 instead of falling through to
                // `u32::MAX`.
                let expected_cid = scene
                    .world
                    .assembly(world_inst.assembly_id)
                    .and_then(|asm| asm.parts.first())
                    .and_then(|part| part.lods.compounds_for_lod(0).first())
                    .map(|cid| cid.0)
                    .unwrap_or_else(|| {
                        scene
                            .crowd
                            .bone_outs
                            .get(gidx)
                            .map(|b| b.compound_id)
                            .filter(|&cid| cid != 0)
                            .unwrap_or(scene.crowd.bones[gidx].compound_id)
                    });
                if world_inst.user_id == gpu_inst.user_id
                    && expected_cid == gpu_inst.compound_id
                    && xform_to_bits(world_inst.xform.0) == target_bits
                {
                    out[gidx] = slot as u32;
                    gidx += 1;
                    matched = true;
                    break;
                }
                gidx += 1;
            }
            if !matched {
                gidx = saved_gidx;
            }
        }
    }

    /// Fills `out` with per-packed-slot [`TrafficScatterBindingPod`] entries mapping every
    /// currently packed dynamic traffic body, sub-part, proxy, and wheel slot to its source row in
    /// `BufId::TrafficInstanceOuts` (`vehicle * 7 + slot`), recovering exact `local_xform` via
    /// `inv(world_inst.xform) * gpu_inst.xform`.
    pub fn fill_traffic_scatter_bindings(
        &self,
        gpu_scene: &TrafficGpuScene,
        out: &mut Vec<TrafficScatterBindingPod>,
    ) {
        out.clear();
        let Some(ref scene) = self.scene else {
            return;
        };
        if gpu_scene.descs.is_empty() {
            return;
        }
        let mut inst_to_out: HashMap<u32, u32> =
            HashMap::with_capacity(gpu_scene.descs.len() * TRAFFIC_SLOTS_PER_VEHICLE);
        for (v_idx, desc) in gpu_scene.descs.iter().enumerate() {
            let base = (v_idx * TRAFFIC_SLOTS_PER_VEHICLE) as u32;
            if desc.body_id != u32::MAX {
                inst_to_out.insert(desc.body_id, base);
            }
            let active_wheels = ((desc.wheel_bits & 0xFF) as usize).min(desc.wheel_ids.len());
            for (w_idx, &wid) in desc.wheel_ids.iter().take(active_wheels).enumerate() {
                if wid != u32::MAX {
                    inst_to_out.insert(wid, base + 1 + w_idx as u32);
                }
            }
        }

        let instances = self.packed.instances_slice();
        let sources = self.packed.packed_sources_slice();
        let dyn_world = scene.world.dynamic_instances();
        let count = instances.len().min(sources.len());
        out.reserve(inst_to_out.len());

        for slot in 0..count {
            let gpu_inst = &instances[slot];
            if (gpu_inst.flags & inst_flags::DYNAMIC) == 0 {
                break;
            }
            if (gpu_inst.flags & inst_flags::CROWD_BONE) != 0 {
                continue;
            }
            let Some(dyn_idx) = sources[slot].dynamic_index() else {
                continue;
            };
            let Some(inst_id) = scene.world.dynamic_instance_id(dyn_idx) else {
                continue;
            };
            let Some(&traffic_out_idx) = inst_to_out.get(&inst_id.0) else {
                continue;
            };
            let Some(world_inst) = dyn_world.get(dyn_idx) else {
                continue;
            };
            let (local_xform, non_ident) =
                compute_local_xform_from_world(world_inst.xform.0, gpu_inst.xform);
            out.push(TrafficScatterBindingPod {
                traffic_out_idx,
                packed_slot: slot as u32,
                flags: if non_ident {
                    TRAFFIC_BIND_NON_IDENTITY
                } else {
                    0
                },
                _pad: 0,
                local_xform,
            });
        }
    }

    /// Returns `true` if calling [`Self::sync`] with `(key, cam, gpu_crowd_active)` will trigger a
    /// full frustum repack (`camera_repack_needed` or scene rebuild).
    pub fn will_camera_repack(
        &self,
        key: CsgSceneKey,
        cam: CsgCameraParams,
        gpu_crowd_active: bool,
    ) -> bool {
        if key != self.scene_key {
            return true;
        }
        if key.scene_idx == 0 || self.scene.is_none() {
            return self.ias_dirty;
        }
        self.camera_repack_needed(cam, gpu_crowd_active)
    }

    /// The repack predicate shared by [`Self::will_camera_repack`] and [`Self::sync`]: a pending
    /// `ias_dirty`, a `gpu_crowd_active` mode transition (switching between CPU crowd culling and
    /// GPU-direct all-bone scatter), a viewport / FOV / LOD / projection change, `> 1 m` of camera
    /// travel or `> ~3.1°` of rotation (perspective only). It stays inside the `1.35x` padded
    /// frustum margin so objects near viewport edges never pop out prematurely.
    fn camera_repack_needed(&self, cam: CsgCameraParams, gpu_crowd_active: bool) -> bool {
        if self.ias_dirty || gpu_crowd_active != self.last_pack_gpu_crowd {
            return true;
        }
        let cam_dist_sq = (cam.eye[0] - self.last_pack_cam[0]).powi(2)
            + (cam.eye[1] - self.last_pack_cam[1]).powi(2)
            + (cam.eye[2] - self.last_pack_cam[2]).powi(2);
        let fwd_dot = cam.fwd[0] * self.last_pack_fwd[0]
            + cam.fwd[1] * self.last_pack_fwd[1]
            + cam.fwd[2] * self.last_pack_fwd[2];
        let lod_key = LodConfigKey::from_config(cam.lod_config);
        let viewport_or_fov_changed = self.last_pack_cam_params.is_none_or(|prev| {
            prev.viewport_w != cam.viewport_w
                || prev.viewport_h != cam.viewport_h
                || prev.vfov_rad.to_bits() != cam.vfov_rad.to_bits()
        });
        viewport_or_fov_changed
            || self.last_pack_lod_key != Some(lod_key)
            || cam.omnidirectional != self.last_pack_omni
            || !cam_dist_sq.is_finite()
            || cam_dist_sq > 1.0
            || (!cam.omnidirectional && (!fwd_dot.is_finite() || fwd_dot < 0.9985))
    }

    /// Returns `true` if calling [`Self::sync`] with `(key, cam, gpu_crowd_active)` will pack and
    /// upload instance buffers from CPU (`FullRepack` or `TrafficOnly`). Traffic moves only
    /// through [`Self::step_dynamic`], which sets `traffic_dirty`, so it must run first in the
    /// frame.
    pub fn will_upload_instances(
        &self,
        key: CsgSceneKey,
        cam: CsgCameraParams,
        gpu_crowd_active: bool,
    ) -> bool {
        if self.will_camera_repack(key, cam, gpu_crowd_active) {
            return true;
        }
        key.scene_idx != 0 && self.scene.is_some() && self.traffic_dirty
    }

    /// Applies `freeze_pose` transitions to `scene.crowd` and dynamic traffic motion history.
    /// Returns `true` if crowd freeze intents changed and must be re-uploaded to CUDA.
    ///
    /// The single implementation of the freeze transition; [`Self::step_dynamic`] calls it too.
    pub fn sync_freeze_pose(&mut self, freeze_pose: bool) -> bool {
        let Some(ref mut scene) = self.scene else {
            return false;
        };
        if freeze_pose == self.crowd_frozen {
            return false;
        }
        scene.set_crowd_frozen(freeze_pose);
        self.crowd_frozen = freeze_pose;
        if freeze_pose {
            scene.reset_crowd_motion_history();
            for inst in scene.world.dynamic_instances_mut() {
                inst.prev_xform = Some(inst.xform);
            }
            self.traffic_dirty = true;
        }
        true
    }

    /// Injects a balance poke impulse into either the visible crowd actor closest to the camera's
    /// look ray or all crowd actors along `forward`, returning a concise human-readable status.
    pub fn poke_crowd(
        &mut self,
        origin: [f32; 3],
        forward: [f32; 3],
        impulse_mag: f32,
        all: bool,
    ) -> Result<String, String> {
        let possessed_actor = self
            .scene
            .as_ref()
            .zip(self.active_possess.as_ref())
            .and_then(|(s, info)| find_crowd_actor_for_inst(&s.world, &s.crowd, info.inst_id));
        let Some(ref mut scene) = self.scene else {
            return Err("Load a CSG scene before poking crowd actors".to_string());
        };
        let count = scene.crowd.actor_count();
        if count == 0 {
            return Err("Active scene has no crowd actors to poke".to_string());
        }
        let mag = if impulse_mag.is_finite() {
            impulse_mag.clamp(0.25, 8.0)
        } else {
            1.8
        };
        let mut dir = Vec3::new(forward[0], 0.0, forward[2]);
        if dir.len_sq() < 1e-6 {
            dir = Vec3::Z;
        } else {
            dir = dir.norm();
        }
        let impulse = Vec3::new(dir.x * mag, 0.15 * mag, dir.z * mag);
        if all {
            scene.poke_crowd_all(impulse);
            Ok(format!("Poked all {count} crowd actors ({mag:.1} m/s)"))
        } else {
            let cull_dist_m = if scene.crowd.cull_dist_m.is_finite() && scene.crowd.cull_dist_m > 0.0
            {
                scene.crowd.cull_dist_m
            } else {
                180.0
            };
            let target = select_poke_target(
                &scene.crowd.states,
                origin,
                forward,
                cull_dist_m,
                possessed_actor,
            );
            if let Some((target_idx, center)) = target {
                let imp_a = csg_actors::Vec3::new(impulse.x, impulse.y, impulse.z);
                scene.crowd.poke_actor(target_idx, imp_a);
                // Apply an attenuated shockwave to immediate neighbors within 3.5 m (up to 8
                // nearby actors, excluding the possessed camera host) so dense crowds react
                // visibly around the targeted pedestrian.
                const SPLASH_RADIUS_M: f32 = 3.5;
                let mut nearby: Vec<(usize, f32)> = scene
                    .crowd
                    .states
                    .iter()
                    .enumerate()
                    .filter(|&(idx, _)| idx != target_idx && Some(idx) != possessed_actor)
                    .filter_map(|(idx, st)| {
                        let p = Vec3::new(st.pos_yaw[0], st.pos_yaw[1], st.pos_yaw[2]);
                        let d = (p - center).len_sq().sqrt();
                        (d.is_finite() && d <= SPLASH_RADIUS_M).then_some((idx, d))
                    })
                    .collect();
                nearby.sort_by(|a, b| a.1.total_cmp(&b.1));
                let mut extra = 0usize;
                for &(idx, d) in nearby.iter().take(8) {
                    let atten = (1.0 - 0.55 * (d / SPLASH_RADIUS_M)).clamp(0.45, 1.0);
                    let sub_imp = csg_actors::Vec3::new(
                        impulse.x * atten,
                        impulse.y * atten,
                        impulse.z * atten,
                    );
                    if scene.crowd.poke_actor(idx, sub_imp) {
                        extra += 1;
                    }
                }
                if extra > 0 {
                    Ok(format!(
                        "Poked crowd actor #{target_idx} (+{extra} nearby, {mag:.1} m/s)"
                    ))
                } else {
                    Ok(format!("Poked crowd actor #{target_idx} ({mag:.1} m/s)"))
                }
            } else {
                let cam_pos = Vec3::new(origin[0], origin[1], origin[2]);
                match scene.poke_crowd_nearest(cam_pos, impulse) {
                    Some(idx) => Ok(format!("Poked crowd actor #{idx} ({mag:.1} m/s)")),
                    None => Err("Failed to locate nearest crowd actor to poke".to_string()),
                }
            }
        }
    }

    /// Grows the active scene's crowd up to `target_count` walking articulated actors centered at
    /// `origin`, compiling and uploading any newly-registered 8-GAS `ActorGasBank` compounds
    /// automatically (`0` extra GASes if the scene already had an actor bank).
    pub fn spawn_crowd_stress(
        &mut self,
        optix_ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        scratch: &mut Scratch,
        target_count: usize,
        origin: [f32; 3],
    ) -> Result<usize, String> {
        let Some(ref mut scene) = self.scene else {
            return Err("Load a CSG scene before spawning a crowd stress grid".to_string());
        };
        let old_compound_count = scene.world.library.compounds.len();
        let added = scene
            .spawn_crowd_stress(target_count, Vec3::new(origin[0], origin[1], origin[2]))
            .map_err(|e| format!("Crowd stress spawn failed (GAS budget): {e}"))?;

        let new_compound_count = scene.world.library.compounds.len();
        // The scene is mutated from here on, so the bookkeeping below runs even when this GPU
        // part fails. New GASes are committed only all together; compounds left without one
        // become invisible placeholders that keep packed and OptiX slots aligned.
        let gpu_res = (|| -> Result<(), String> {
            if new_compound_count <= old_compound_count {
                return Ok(());
            }
            // Re-upload compiled library tables and build GASes only for newly added actor compounds.
            let lib = &scene.world.library;
            self.compounds_buf.upload(stream, &lib.compounds)?;
            self.ops_buf.upload(stream, &lib.ops)?;
            self.prims_buf.upload(stream, &lib.prims)?;
            self.aux_planes_buf.upload(stream, &lib.aux_planes)?;
            self.guard_aabbs_buf.upload(stream, &lib.guard_aabbs)?;
            self.repeats_buf.upload(stream, &lib.repeats)?;
            self.materials_buf
                .upload(stream, scene.world.materials.as_slice())?;
            self.static_gpu_bytes = self.compounds_buf.active_bytes()
                + self.ops_buf.active_bytes()
                + self.prims_buf.active_bytes()
                + self.aux_planes_buf.active_bytes()
                + self.guard_aabbs_buf.active_bytes()
                + self.repeats_buf.active_bytes();

            let (new_gases, new_sbt_offsets) = build_compound_gases_batched(
                optix_ctx,
                stream,
                scratch,
                &mut self.gas_aabb_staging,
                CompoundGasBatch {
                    lib,
                    compounds: &lib.compounds[old_compound_count..new_compound_count],
                    compound_base: old_compound_count as u32,
                    scene_anim: Some(&scene.world.scene_anim),
                    materials: Some(scene.world.materials.as_slice()),
                },
                &mut |_, _| {},
            )?;
            stream
                .synchronize()
                .map_err(|e| format!("CSG stress GAS sync failed: {e}"))?;
            self.compound_gases.extend(new_gases);
            self.compound_sbt_offsets.extend(new_sbt_offsets);
            self.compound_semantic_masks = scene.world.semantic_masks().to_vec();
            Ok(())
        })();

        if added > 0 {
            self.scene_mutated_stress = true;
            self.sim_summary = compute_scene_sim_summary(scene);
        }
        self.packed
            .reserve_instances(scene.world.total_instance_count().max(256));
        self.ias_dirty = true;
        self.traffic_dirty = true;
        gpu_res.map(|()| added)
    }

    /// Returns the active registered scene identifier (`"gundo_osm"`, `"inspector"`, `"classic"`, etc.).
    pub fn active_scene_id(&self) -> String {
        self.active_reg_idx
            .and_then(|idx| self.registry.get_by_index(idx))
            .map(|m| m.descriptor().id.to_string())
            .unwrap_or_else(|| {
                if self.scene_key.scene_idx == 0 {
                    "classic".to_string()
                } else {
                    "unknown".to_string()
                }
            })
    }

    /// Returns the number of articulated crowd actors in the active CSG scene.
    pub fn crowd_actor_count(&self) -> usize {
        self.scene
            .as_ref()
            .map_or(0, |s| s.crowd.actor_count())
    }

    /// Returns the currently packed GPU instance staging buffer.
    pub fn packed(&self) -> &PackedGpuScene {
        &self.packed
    }

    /// Returns `true` while `self.packed` (and the instance buffers uploaded from it) describes
    /// the same instances as the last IAS the renderer built. A repack outside the frame loop
    /// ([`Self::prepare_full_scene_for_probe`], scene rebuild, crowd stress spawn) sets
    /// `ias_dirty` until the next [`Self::sync`] and IAS rebuild.
    pub fn instances_match_ias(&self) -> bool {
        !self.ias_dirty
    }

    /// Packs the full scene omnidirectionally into `self.packed` for city-wide view scoring and,
    /// when `upload_gpu` is set (OptiX probing), uploads `self.instances_buf` from it; the CPU
    /// and WGPU probers read only the CPU pack. Marks `ias_dirty` so the next render frame
    /// restores frustum culling.
    pub fn prepare_full_scene_for_probe(
        &mut self,
        stream: &Arc<Stream>,
        upload_gpu: bool,
    ) -> Result<(), String> {
        let Some(ref mut scene) = self.scene else {
            return Err("Load a CSG scene before running Smart View".to_string());
        };
        let cam_pos = if self.last_pack_cam.iter().all(|v| v.is_finite()) {
            Vec3::new(
                self.last_pack_cam[0],
                self.last_pack_cam[1],
                self.last_pack_cam[2],
            )
        } else {
            Vec3::ZERO
        };
        scene.world.pack_all(cam_pos, &mut self.packed);
        self.ias_dirty = true;
        self.sem_partial_stale = true;
        // Drop live object keys and sign-text handles so probe packs never expose stale metadata.
        // Keep `sign_text_bytes_buf` intact since it is static per-scene data.
        self.instance_obj_keys_buf.clear();
        self.instance_text_buf.clear();
        if upload_gpu {
            self.instances_buf
                .upload(stream, self.packed.instances_slice())?;
            self.prev_xforms_buf
                .upload(stream, self.packed.motion_prev_xforms_slice())?;
        }
        Ok(())
    }

    /// Maps a GPU pick (primary-hit instance `key` + world hit point) to the scene instance it
    /// belongs to. The hit itself comes from the primary launch (`crate::pick`); this is a point
    /// lookup, not a ray query: candidates are the visible instances whose world bounds contain
    /// the point, the instance whose `user_id` equals the key wins (smallest bounds first, since
    /// generated OSM ids may repeat), and a crowd key resolves to its actor through the bone
    /// that carries it. Keys without a user id (`0xFF000000 | packed index`) fall back to the
    /// smallest containing instance.
    fn resolve_pick(&self, key: u32, pos: [f32; 3]) -> Option<PickTarget> {
        let scene = self.scene.as_ref()?;
        let world = &scene.world;
        let p = Vec3::new(pos[0], pos[1], pos[2]);
        // Bounds are conservative; the pad absorbs float error at surfaces and the CPU / GPU
        // crowd pose difference of one frame.
        let contains = |b: CsgAabb| {
            let b = b.pad(PICK_POINT_PAD_M);
            p.x >= b.min.x && p.y >= b.min.y && p.z >= b.min.z && p.x <= b.max.x && p.y <= b.max.y && p.z <= b.max.z
        };
        let volume = |b: CsgAabb| {
            let e = b.max - b.min;
            (e.x * e.y * e.z).abs()
        };
        let has_user_id = key & 0xFF00_0000 != 0xFF00_0000;
        let mut exact: Option<(f32, PickTarget)> = None;
        let mut mounted: Option<(f32, PickTarget)> = None;
        let mut any: Option<(f32, PickTarget)> = None;
        let mut consider = |vol: f32, t: PickTarget, user_id: u32| {
            if has_user_id && user_id == key && exact.as_ref().is_none_or(|(v, _)| vol < *v) {
                exact = Some((vol, t.clone()));
            }
            if !t.mounts.is_empty() && mounted.as_ref().is_none_or(|(v, _)| vol < *v) {
                mounted = Some((vol, t.clone()));
            }
            if any.as_ref().is_none_or(|(v, _)| vol < *v) {
                any = Some((vol, t));
            }
        };
        for (dyn_idx, inst) in world.dynamic_instances().iter().enumerate() {
            if !inst.is_visible() {
                continue;
            }
            let Some(asm) = world.assembly(inst.assembly_id) else {
                continue;
            };
            let inst_id = encode_dynamic_inst_id(dyn_idx);
            if let Some(actor) = find_crowd_actor_for_inst(world, &scene.crowd, inst_id) {
                // All bones of an actor share its user id: the key alone names the actor.
                if has_user_id && inst.user_id == key {
                    return Some(PickTarget {
                        inst_id,
                        name: crowd_actor_display_name(&scene.crowd, actor),
                        mounts: crowd_actor_mounts(),
                    });
                }
                continue;
            }
            let b = inst.xform.xform_aabb(asm.local_aabb);
            if contains(b) {
                let t = PickTarget { inst_id, name: asm.name.clone(), mounts: asm.camera_mounts.clone() };
                consider(volume(b), t, inst.user_id);
            }
        }
        let mut flat_idx = 0usize;
        for chunk in world.chunks() {
            let n = chunk.len();
            if contains(chunk.bounds) {
                for (i, inst) in chunk.instances().iter().enumerate() {
                    if !inst.is_visible() {
                        continue;
                    }
                    let Some(asm) = world.assembly(inst.assembly_id) else {
                        continue;
                    };
                    let b = inst.xform.xform_aabb(asm.local_aabb);
                    if contains(b) {
                        let t = PickTarget {
                            inst_id: encode_static_inst_id(flat_idx + i),
                            name: asm.name.clone(),
                            mounts: asm.camera_mounts.clone(),
                        };
                        consider(volume(b), t, inst.user_id);
                    }
                }
            }
            flat_idx += n;
        }
        let best = exact.or(any)?.1;
        // A click on a part without mounts (a wheel, a door) of a mounted body possesses the
        // body: the smallest mounted instance around the hit point.
        Some(if best.mounts.is_empty() { mounted.map_or(best, |(_, m)| m) } else { best })
    }

    /// Resolves a GPU-picked CSG packed instance slot into a [`crate::pick::PickedObject`]
    /// carrying its P42 logical selection key (`object_id` when grouped), human-readable label,
    /// and [`crate::pick::OsmProvenance`].
    ///
    /// Why: O(1) lookup via `PackedGpuScene::packed_sources` eliminates spatial AABB point scans
    /// and guarantees multi-part buildings, vehicles+wheels, and articulated crowd actors all
    /// resolve to one shared logical selection key and authoritative OSM metadata.
    pub fn resolve_picked_csg(
        &self,
        packed_slot: u32,
        part_id: u32,
        world_pos: [f32; 3],
    ) -> Option<crate::pick::PickedObject> {
        let scene = self.scene.as_ref()?;
        let slot = packed_slot as usize;
        let gpu_inst = self.packed.instances_slice().get(slot)?;
        let src = self
            .packed
            .packed_sources_slice()
            .get(slot)
            .copied()
            .unwrap_or(PackedInstanceSource::NONE);

        let (osm, object_id) = if let Some(prov) = scene.world.resolve_packed_provenance(src) {
            (
                Some(crate::pick::OsmProvenance {
                    source: prov.source,
                    kind: prov.kind,
                    elem_kind: prov.osm_elem,
                    osm_id: prov.osm_id,
                    object_id: prov.object_id,
                }),
                prov.object_id,
            )
        } else {
            let obj_id = self
                .packed
                .instance_object_ids_slice()
                .get(slot)
                .copied()
                .unwrap_or(OBJECT_ID_NONE);
            let prov_word = self
                .packed
                .instance_prov_slice()
                .get(slot)
                .copied()
                .unwrap_or(0);
            let osm = csg_scene::unpack_class(prov_word).map(|source| crate::pick::OsmProvenance {
                source,
                kind: csg_scene::unpack_kind(prov_word),
                elem_kind: OsmElemKind::None,
                osm_id: 0,
                object_id: obj_id,
            });
            (osm, obj_id)
        };

        let key = crate::pick::csg_selection_key(object_id, gpu_inst.user_id);
        let name = format_picked_csg_name(scene, src, osm, key);

        Some(crate::pick::PickedObject {
            key,
            name,
            part_id,
            world_pos,
            osm,
        })
    }

    /// Resolves a picked CSG slot into both [`crate::pick::PickedObject`] and its authoritative
    /// [`crate::gizmo_host::GizmoTargetSnapshot`], caching the exact [`csg_scene::TransformTarget`]
    /// so ungrouped `user_id == 0` instances transform independently.
    pub fn resolve_picked_csg_with_gizmo(
        &mut self,
        packed_slot: u32,
        part_id: u32,
        world_pos: [f32; 3],
    ) -> Option<(crate::pick::PickedObject, crate::gizmo_host::GizmoTargetSnapshot)> {
        let picked = self.resolve_picked_csg(packed_slot, part_id, world_pos)?;
        let scene = self.scene.as_ref()?;
        let slot = packed_slot as usize;
        let gpu_inst = self.packed.instances_slice().get(slot)?;
        let src = self
            .packed
            .packed_sources_slice()
            .get(slot)
            .copied()
            .unwrap_or(PackedInstanceSource::NONE);
        let object_id = picked
            .osm
            .map_or(OBJECT_ID_NONE, |o| o.object_id);
        let target = if object_id != OBJECT_ID_NONE {
            csg_scene::TransformTarget::Object(object_id)
        } else {
            csg_scene::TransformTarget::Instance(src)
        };
        let transformability = classify_csg_transformability(scene, gpu_inst, target, picked.osm);
        let pivot_mat = scene
            .world
            .target_pivot(target)
            .map_or(gpu_inst.xform, |m| m.0);
        let trs = crate::gizmo_host::mat3x4_to_gizmo_trs(pivot_mat);
        if transformability == crate::gizmo_host::Transformability::Editable {
            self.gizmo_targets.insert(picked.key, target);
        }
        let snap = crate::gizmo_host::GizmoTargetSnapshot {
            key: picked.key,
            label: picked.name.clone(),
            is_classic_fractal: false,
            transformability,
            translate: trs.translation.to_array(),
            rotation: trs.rotation.to_array(),
            scale: trs.scale.to_array(),
            edit_gen: self.gizmo_edit_gen,
        };
        Some((picked, snap))
    }

    /// Applies a live or committed 3D gizmo transform to a picked CSG scene object, mutating
    /// `WorldScene` authoritatively (including `ObjectRecord::root_pivot` and touched
    /// `SpatialChunk::bounds`) and patching visible GPU instance buffers in lockstep.
    pub fn apply_gizmo_transform(
        &mut self,
        stream: &Stream,
        key: u32,
        edit_gen: u64,
        target_mat: [f32; 12],
        commit: bool,
        cancelled: bool,
    ) -> Result<Option<crate::gizmo_host::GizmoTargetSnapshot>, String> {
        let Some(target) = self.gizmo_targets.get(&key).copied().or({
            if key & crate::pick::OBJECT_KEY_BIT != 0 {
                Some(csg_scene::TransformTarget::Object(
                    key & !crate::pick::OBJECT_KEY_BIT,
                ))
            } else {
                None
            }
        }) else {
            return Ok(None);
        };
        let Some(scene) = self.scene.as_mut() else {
            return Ok(None);
        };

        // Start drag snapshot on first live update (zero cumulative FP drift across frames).
        if self
            .active_gizmo_drag
            .as_ref()
            .is_none_or(|d| d.key != key)
        {
            let (pivot_opt, members) = scene.world.collect_target_xforms(target);
            let Some(start_pivot) = pivot_opt else {
                return Ok(None);
            };
            if members.is_empty() {
                return Ok(None);
            }
            let root_pivot_rest = match target {
                csg_scene::TransformTarget::Object(oid) => Some((oid, start_pivot)),
                csg_scene::TransformTarget::Instance(_) => None,
            };
            self.gizmo_rest.entry(key).or_insert_with(|| GizmoRestEntry {
                root_pivot: root_pivot_rest,
                members: members.clone(),
            });
            let packed_sources = self.packed.packed_sources_slice();
            let mut packed_slots = Vec::with_capacity(members.len());
            for (mi, &(src, _)) in members.iter().enumerate() {
                if let Some(slot) = packed_sources.iter().position(|&s| s == src) {
                    packed_slots.push((mi, slot));
                }
            }
            let start_pivot_inv = mat3x4_to_glam_mat4(start_pivot.0).inverse();
            if !start_pivot_inv.is_finite() {
                return Ok(None);
            }
            self.active_gizmo_drag = Some(ActiveCsgGizmoDrag {
                key,
                target,
                start_pivot,
                start_pivot_inv,
                start_members: members,
                packed_slots,
            });
        }

        let Some(drag) = self.active_gizmo_drag.as_ref() else {
            return Ok(None);
        };
        let (next_pivot, next_members): (csg_core::Mat3x4, Vec<(PackedInstanceSource, csg_core::Mat3x4)>) =
            if cancelled {
                (drag.start_pivot, drag.start_members.clone())
            } else {
                let delta = mat3x4_to_glam_mat4(target_mat) * drag.start_pivot_inv;
                if !delta.is_finite() {
                    return Ok(None);
                }
                let next_members = drag
                    .start_members
                    .iter()
                    .map(|&(src, m0)| (src, glam_mat4_to_mat3x4(delta * mat3x4_to_glam_mat4(m0.0))))
                    .collect();
                (csg_core::Mat3x4(target_mat), next_members)
            };

        let root_pivot_arg = match drag.target {
            csg_scene::TransformTarget::Object(oid) => Some((oid, next_pivot)),
            csg_scene::TransformTarget::Instance(_) => None,
        };
        scene
            .world
            .apply_target_xforms(root_pivot_arg, &next_members);

        // Patch visible packed slots in-place so OptiX IAS + `ovl_axes` update smoothly at 60 FPS.
        let mut patched_any = false;
        for &(mi, slot) in &drag.packed_slots {
            if let Some(&(_, xf)) = next_members.get(mi)
                && let Some(gpu_inst) = self.packed.instances.get_mut(slot)
            {
                gpu_inst.xform = xf.0;
                if let Some(prev) = self.packed.motion_prev_xforms.get_mut(slot) {
                    *prev = xf.0;
                }
                patched_any = true;
            }
        }
        if patched_any {
            self.instances_buf
                .upload(stream, self.packed.instances_slice())?;
            if self.packed.motion_prev_xforms.len() == self.packed.instances.len() {
                self.prev_xforms_buf
                    .upload(stream, self.packed.motion_prev_xforms_slice())?;
            }
        }
        self.ias_dirty = true;

        if commit {
            self.gizmo_edit_gen = edit_gen;
            self.active_gizmo_drag = None;
            // Force a clean repack on commit so any newly visible parts / chunk bounds stay synced.
            self.last_pack_cam = [f32::NAN; 3];
            let trs = crate::gizmo_host::mat3x4_to_gizmo_trs(next_pivot.0);
            return Ok(Some(crate::gizmo_host::GizmoTargetSnapshot {
                key,
                label: format!("Object #{key:#010x}"),
                is_classic_fractal: false,
                transformability: crate::gizmo_host::Transformability::Editable,
                translate: trs.translation.to_array(),
                rotation: trs.rotation.to_array(),
                scale: trs.scale.to_array(),
                edit_gen,
            }));
        }
        Ok(None)
    }

    /// Restores one gizmo-edited CSG object (`Some(key)`) or every edited CSG object (`None`)
    /// back to its original rest transforms recorded before the first drag.
    pub fn reset_gizmo_transforms(
        &mut self,
        key: Option<u32>,
    ) -> Option<crate::gizmo_host::GizmoTargetSnapshot> {
        let scene = self.scene.as_mut()?;
        self.active_gizmo_drag = None;
        let mut restored_pivot = None;
        if let Some(k) = key {
            if let Some(entry) = self.gizmo_rest.remove(&k) {
                scene
                    .world
                    .apply_target_xforms(entry.root_pivot, &entry.members);
                self.ias_dirty = true;
                self.last_pack_cam = [f32::NAN; 3];
                let mat = entry
                    .root_pivot
                    .map(|(_, m)| m.0)
                    .or_else(|| entry.members.first().map(|(_, m)| m.0))?;
                let trs = crate::gizmo_host::mat3x4_to_gizmo_trs(mat);
                self.gizmo_edit_gen = self.gizmo_edit_gen.saturating_add(1);
                restored_pivot = Some(crate::gizmo_host::GizmoTargetSnapshot {
                    key: k,
                    label: format!("Object #{k:#010x}"),
                    is_classic_fractal: false,
                    transformability: crate::gizmo_host::Transformability::Editable,
                    translate: trs.translation.to_array(),
                    rotation: trs.rotation.to_array(),
                    scale: trs.scale.to_array(),
                    edit_gen: self.gizmo_edit_gen,
                });
            }
        } else if !self.gizmo_rest.is_empty() {
            let entries: Vec<_> = self.gizmo_rest.drain().collect();
            for (_, entry) in entries {
                scene
                    .world
                    .apply_target_xforms(entry.root_pivot, &entry.members);
            }
            self.gizmo_edit_gen = self.gizmo_edit_gen.saturating_add(1);
            self.ias_dirty = true;
            self.last_pack_cam = [f32::NAN; 3];
        }
        restored_pivot
    }

    /// Reads the current world-space pivot snapshot for a previously resolved CSG gizmo `key`.
    pub fn snapshot_gizmo_target(
        &self,
        key: u32,
    ) -> Option<crate::gizmo_host::GizmoTargetSnapshot> {
        let scene = self.scene.as_ref()?;
        let target = self.gizmo_targets.get(&key).copied().or({
            if key & crate::pick::OBJECT_KEY_BIT != 0 {
                Some(csg_scene::TransformTarget::Object(
                    key & !crate::pick::OBJECT_KEY_BIT,
                ))
            } else {
                None
            }
        })?;
        let pivot = scene.world.target_pivot(target)?;
        let trs = crate::gizmo_host::mat3x4_to_gizmo_trs(pivot.0);
        Some(crate::gizmo_host::GizmoTargetSnapshot {
            key,
            label: format!("Object #{key:#010x}"),
            is_classic_fractal: false,
            transformability: crate::gizmo_host::Transformability::Editable,
            translate: trs.translation.to_array(),
            rotation: trs.rotation.to_array(),
            scale: trs.scale.to_array(),
            edit_gen: self.gizmo_edit_gen,
        })
    }

    /// The scene object behind a pick record, for the selection status (`crate::pick`).
    pub fn describe_pick(&self, rec: &crate::pick::PickRecordPod) -> crate::pick::PickedObject {
        let name = if !rec.is_csg() {
            match rec.inst_id {
                crate::gizmo_host::CLASSIC_FRACTAL_KEY => "Hero Fractal".to_string(),
                crate::gizmo_host::CLASSIC_SATELLITE_KEY => {
                    "Hero Fractal (Satellite Sphere)".to_string()
                }
                crate::gizmo_host::CLASSIC_FLOOR_KEY => "Stage Floor".to_string(),
                crate::gizmo_host::CLASSIC_NEON_KEY => "Neon Ring".to_string(),
                crate::gizmo_host::CLASSIC_OMM_KEY => "OMM Filigree Halo".to_string(),
                _ => "classic stage geometry".to_string(),
            }
        } else {
            self.resolve_pick(rec.inst_id, rec.world_pos)
                .map_or_else(|| format!("Object #{:#010x}", rec.inst_id), |t| t.name)
        };
        crate::pick::PickedObject {
            key: rec.inst_id,
            name,
            part_id: rec.part_id,
            world_pos: rec.world_pos,
            osm: None,
        }
    }

    /// Enters `Possess` mode on the object of a GPU pick (instance `key`, world hit point).
    /// Objects without explicit camera mounts get the default orbit mount around their bounds.
    pub fn possess_pick(&mut self, key: u32, pos: [f32; 3]) -> Result<PossessInfo, String> {
        if self.scene.is_none() {
            return Err("Load a CSG scene before picking an object to possess".to_string());
        }
        let target = self
            .resolve_pick(key, pos)
            .ok_or_else(|| "No possessable object under the cursor".to_string())?;
        let mounts = if target.mounts.is_empty() {
            let aabb = self
                .scene
                .as_ref()
                .and_then(|s| lookup_instance_and_assembly(&s.world, target.inst_id))
                .map_or(CsgAabb::EMPTY, |(_, asm)| asm.local_aabb);
            vec![default_orbit_mount(aabb)]
        } else {
            target.mounts
        };
        let info = PossessInfo {
            inst_id: target.inst_id,
            assembly_name: target.name,
            mounts,
            mount_idx: 0,
            is_dynamic: is_dynamic_inst_id(target.inst_id),
        };
        self.active_possess = Some(info.clone());
        Ok(info)
    }

    /// Possesses the next dynamic vehicle (prioritizing `Robotaxi`), articulated crowd actor, or
    /// mounted scene landmark.
    pub fn possess_next_vehicle(&mut self) -> Result<PossessInfo, String> {
        let Some(ref scene) = self.scene else {
            return Err("Load a CSG scene before possessing a vehicle".to_string());
        };
        let world = &scene.world;
        let mut targets = list_possess_targets_with_crowd(world, &scene.crowd, &scene.crowd_inst_ids);
        if targets.is_empty() {
            return Err("Active scene has no mounted vehicles, actors, or landmarks".to_string());
        }
        // Sort: dynamic Robotaxis first, then other dynamic vehicles & crowd actors, then static landmarks.
        targets.sort_by_key(|t| {
            let dyn_rank = if is_dynamic_inst_id(t.inst_id) { 0u8 } else { 1u8 };
            let robo_rank = if t.assembly_name.to_ascii_lowercase().contains("robotaxi") {
                0u8
            } else {
                1u8
            };
            (dyn_rank, robo_rank, t.inst_id)
        });
        let idx = self.next_vehicle_cursor % targets.len();
        self.next_vehicle_cursor = self.next_vehicle_cursor.wrapping_add(1);
        let chosen = targets.swap_remove(idx);
        let info = PossessInfo {
            inst_id: chosen.inst_id,
            assembly_name: chosen.assembly_name,
            mounts: chosen.mounts,
            mount_idx: 0,
            is_dynamic: is_dynamic_inst_id(chosen.inst_id),
        };
        self.active_possess = Some(info.clone());
        Ok(info)
    }

    /// Switches the active mount index on the currently possessed body.
    pub fn set_possess_mount(&mut self, mount_idx: usize) -> Option<PossessInfo> {
        let info = self.active_possess.as_mut()?;
        if info.mounts.is_empty() {
            return None;
        }
        info.mount_idx = mount_idx % info.mounts.len();
        Some(info.clone())
    }

    /// Detaches from any currently possessed body back to free camera.
    pub fn eject_possess(&mut self) -> bool {
        self.active_possess.take().is_some()
    }

    /// Returns `true` while actively possessing an object, moving vehicle, or articulated crowd actor.
    pub fn is_possessing(&self) -> bool {
        self.active_possess.is_some()
    }

    /// Returns `true` when the currently possessed body is an articulated [`CrowdSim`] actor.
    pub fn is_possessing_crowd(&self) -> bool {
        let (Some(scene), Some(info)) = (self.scene.as_ref(), self.active_possess.as_ref()) else {
            return false;
        };
        find_crowd_actor_for_inst(&scene.world, &scene.crowd, info.inst_id).is_some()
    }

    /// Resolves the live world-space camera pose of the possessed body (tracking moving traffic
    /// and articulated crowd actors).
    pub fn resolve_active_possess(
        &self,
        free_yaw: f32,
        free_pitch: f32,
        auto_level: bool,
    ) -> Option<CsgCameraPose> {
        let scene = self.scene.as_ref()?;
        let info = self.active_possess.as_ref()?;
        resolve_possess_pose_with_crowd(
            &scene.world,
            &scene.crowd,
            info.inst_id,
            info.mount_idx,
            free_yaw,
            free_pitch,
            Some(auto_level),
        )
    }

    /// Builds a GPU [`csg_scene::camera_gpu::PossessAttachPod`] and vertical FOV (degrees)
    /// when the currently possessed body is a crowd actor whose mount bone exists in
    /// `CrowdSim::bone_outs`, so `PlanKind::Camera` can compose the camera directly from
    /// `BufId::CrowdBoneOuts` on the GPU with zero host readback.
    pub fn active_possess_attach(
        &self,
        free_yaw: f32,
        free_pitch: f32,
        auto_level: bool,
    ) -> Option<(csg_scene::camera_gpu::PossessAttachPod, f32)> {
        let scene = self.scene.as_ref()?;
        let info = self.active_possess.as_ref()?;
        let attach =
            resolve_possess_attach(&scene.world, &scene.crowd, info.inst_id, info.mount_idx)?;
        if (attach.index as usize) >= scene.crowd.bone_outs.len() {
            return None;
        }
        let pod = attach.to_pod([0.0; 3], [free_yaw, free_pitch], auto_level)?;
        let vfov_deg = if info.mount_idx.min(1) == 0 { 78.0 } else { 60.0 };
        Some((pod, vfov_deg))
    }

    /// Returns the active [`TrafficVehicleId`] when currently possessing a dynamic lane-graph
    /// traffic vehicle body.
    pub fn possessed_traffic_vehicle_id(&self) -> Option<TrafficVehicleId> {
        let scene = self.scene.as_ref()?;
        let info = self.active_possess.as_ref()?;
        if !is_dynamic_inst_id(info.inst_id) {
            return None;
        }
        let dyn_idx = (info.inst_id & !DYNAMIC_INST_BIT) as usize;
        let body_id = scene.world.dynamic_instance_id(dyn_idx)?;
        scene.traffic.vehicle_of_body(body_id)
    }

    /// Returns `true` when the currently possessed body is a lane-graph traffic vehicle.
    pub fn is_possessing_traffic(&self) -> bool {
        self.possessed_traffic_vehicle_id().is_some()
    }

    /// Builds a GPU [`csg_scene::camera_gpu::PossessAttachPod`] and vertical FOV (degrees) when
    /// currently possessing a lane-graph traffic vehicle so `PlanKind::Camera` composes the camera
    /// directly from `BufId::TrafficInstanceOuts` in VRAM with zero host readback.
    pub fn active_possess_attach_vehicle(
        &self,
        free_yaw: f32,
        free_pitch: f32,
        auto_level: bool,
    ) -> Option<(csg_scene::camera_gpu::PossessAttachPod, f32)> {
        let scene = self.scene.as_ref()?;
        let info = self.active_possess.as_ref()?;
        let vehicle = self.possessed_traffic_vehicle_id()?;
        let attach = resolve_possess_attach_vehicle(
            &scene.world,
            &scene.traffic,
            vehicle,
            info.mount_idx,
        )?;
        let pod = attach.to_pod([0.0; 3], [free_yaw, free_pitch], auto_level)?;
        let vfov_deg = info
            .mounts
            .get(info.mount_idx)
            .or_else(|| info.mounts.first())
            .map_or(60.0, |m| {
                if m.vfov_deg.is_finite() {
                    m.vfov_deg.clamp(15.0, 140.0)
                } else {
                    60.0
                }
            });
        Some((pod, vfov_deg))
    }

    /// Samples the CPU [`PossessAdas`] telemetry snapshot for the currently possessed traffic
    /// vehicle (used when traffic runs on CPU or before GPU traffic has drained a pinned DMA).
    pub fn sample_cpu_possess_adas(&self) -> Option<PossessAdas> {
        let scene = self.scene.as_ref()?;
        let vehicle = self.possessed_traffic_vehicle_id()?;
        let hazards = scene.traffic.hazards();
        let pod = *hazards.get(vehicle.index() as usize)?;
        Some(PossessAdas::from_pod(pod))
    }

    /// Returns the flat device pointers for `LaunchParams`.
    pub fn device_pointers(&self) -> CsgDevicePointers {
        if !self.is_active() {
            return CsgDevicePointers::default();
        }
        let Some(ref scene) = self.scene else {
            return CsgDevicePointers::default();
        };
        let world = &scene.world;
        let instance_count = self.packed.len().min(self.instances_buf.len_elems) as u32;
        CsgDevicePointers {
            compounds: self.compounds_buf.device_ptr(),
            ops: self.ops_buf.device_ptr(),
            prims: self.prims_buf.device_ptr(),
            aux_planes: self.aux_planes_buf.device_ptr(),
            guard_aabbs: self.guard_aabbs_buf.device_ptr(),
            repeats: self.repeats_buf.device_ptr(),
            materials: self.materials_buf.device_ptr(),
            instances: self.instances_buf.device_ptr(),
            prev_xforms: self.prev_xforms_buf.device_ptr(),
            // Never more than were uploaded: after a failed upload the buffer reports 0.
            instance_count,
            material_count: world.materials.len() as u32,
            compound_count: world.library.compounds.len() as u32,
            gas_count: self.compound_gases.len() as u32,
            hidden_semantics: self.sem_hidden,
            // A stale bitset describes other slots: 0 makes every instance partial (exact).
            sem_partial: if self.sem_partial_stale { 0 } else { self.sem_partial_buf.device_ptr() },
            // Guard length so `ovl_axes` never reads past a failed/unbuilt upload (0 = null fallback).
            instance_obj_keys: if self.instance_obj_keys_buf.len_elems >= instance_count as usize {
                self.instance_obj_keys_buf.device_ptr()
            } else {
                0
            },
            // Guard length so `CSG_PROC_SIGN_TEXT` never reads past a failed/unbuilt upload.
            instance_text: if self.instance_text_buf.len_elems >= instance_count as usize {
                self.instance_text_buf.device_ptr()
            } else {
                0
            },
            sign_text_bytes: self.sign_text_bytes_buf.device_ptr(),
            sign_text_len: u32::try_from(self.sign_text_bytes_buf.len_elems).unwrap_or(u32::MAX),
        }
    }

    /// Hidden-semantics mask the IAS visibility masks are emitted with
    /// ([`Self::append_optix_instances`], [`Self::fill_dynamic_optix_instances`]).
    pub fn semantic_hidden(&self) -> u64 {
        self.sem_hidden
    }

    /// Hidden-OSM feature-class bitmask the IAS visibility masks and partial bitset are built for
    /// (viewport eye-filter OSM section, [`Self::apply_semantic_filter`]).
    pub fn osm_hidden(&self) -> u32 {
        self.osm_hidden
    }

    /// Applies the viewport category filter `(hidden_semantics, hidden_osm)` (call once per frame
    /// after [`Self::sync`]).
    ///
    /// Returns `true` when either mask changed, so the caller re-emits the IAS instances with the
    /// new visibility masks (an `UPDATE`, the instance count is unchanged). The device partial
    /// bitset is refilled only when either mask or the packed instances changed and
    /// `hidden_semantics != 0` (OSM hiding is whole-instance via IAS visibility mask, so with
    /// `hidden_semantics == 0` the device skips per-hit semantic rejection altogether).
    pub fn apply_semantic_filter(
        &mut self,
        stream: &Stream,
        hidden_semantics: u64,
        hidden_osm: u32,
    ) -> Result<bool, String> {
        let changed = hidden_semantics != self.sem_hidden || hidden_osm != self.osm_hidden;
        if changed {
            self.sem_hidden = hidden_semantics;
            self.osm_hidden = hidden_osm;
            self.sem_partial_stale = true;
        }
        if self.sem_partial_stale && hidden_semantics != 0 {
            let uploaded = self.packed.len().min(self.instances_buf.len_elems);
            let slots = &self.packed.instances_slice()[..uploaded];
            let prov = self
                .packed
                .instance_prov_slice()
                .get(..uploaded)
                .unwrap_or(self.packed.instance_prov_slice());
            let partial = sf::fill_partial_bits(
                slots,
                &self.compound_semantic_masks,
                prov,
                hidden_semantics,
                hidden_osm,
                &mut self.sem_partial_host,
            );
            // Not stale any more even if the upload fails: a failed upload leaves the buffer
            // empty (pointer 0 = every slot partial, exact), and is not retried every frame.
            self.sem_partial_stale = false;
            if partial == uploaded {
                // Every slot partial: pointer 0 says so without a per-invocation bitset load.
                self.sem_partial_buf.clear();
            } else {
                self.sem_partial_buf.upload(stream, &self.sem_partial_host)?;
            }
        }
        Ok(changed)
    }

    /// Advances dynamic 3D Frenet traffic and articulated crowd actors in-place before resolving
    /// possessed vehicle mounts so cameras lock to exact current-frame transforms.
    ///
    /// Applies [`CrowdLodParams`] (`enabled`, `force_lod`, `lod_bias`, `lod1/lod2/cull`) for the
    /// step while keeping the scene's nominal `1.0x` thresholds unmodified.
    /// Respects `freeze_pose` (pausing both traffic and crowd stepping so progressive path tracing
    /// can accumulate cleanly for Synthetic Data Generation captures).
    pub fn step_dynamic(
        &mut self,
        dt: f32,
        time_s: f32,
        cam_eye: [f32; 3],
        crowd_lod: CrowdLodParams,
        freeze_pose: bool,
        step_traffic: bool,
    ) -> bool {
        // Its "intents changed" result drives the CUDA re-upload; the renderer reads it from its
        // own `sync_freeze_pose` call earlier in the frame, which makes this one a no-op there.
        self.sync_freeze_pose(freeze_pose);
        let Some(ref mut scene) = self.scene else {
            return false;
        };
        if freeze_pose {
            self.last_traffic_step_ms = 0.0;
            return false;
        }

        let mut moved = false;
        let traffic_bits = time_s.to_bits();
        if step_traffic
            && !scene.traffic.is_empty()
            && traffic_bits != self.last_traffic_bits
            && let Some(reg_idx) = self.active_reg_idx
            && let Some(module) = self.registry.get_by_index(reg_idx)
        {
            let t_traffic = Instant::now();
            module.step_dynamic(&mut scene.world, &scene.traffic, time_s);
            self.last_traffic_step_ms = t_traffic.elapsed().as_secs_f32() * 1000.0;
            self.last_traffic_bits = traffic_bits;
            self.traffic_dirty = true;
            moved = true;
        } else if !step_traffic {
            self.last_traffic_step_ms = 0.0;
        }

        if scene.crowd.actor_count() > 0 && dt > 0.0 && dt.is_finite() {
            let orig = (
                scene.crowd.lod1_dist_m,
                scene.crowd.lod2_dist_m,
                scene.crowd.cull_dist_m,
            );
            let (l1, l2, cull) = crowd_lod.resolve_dists();
            scene.crowd.lod1_dist_m = l1;
            scene.crowd.lod2_dist_m = l2;
            scene.crowd.cull_dist_m = cull;
            scene.step_crowd(dt, time_s, Vec3::new(cam_eye[0], cam_eye[1], cam_eye[2]));
            scene.crowd.lod1_dist_m = orig.0;
            scene.crowd.lod2_dist_m = orig.1;
            scene.crowd.cull_dist_m = orig.2;
            self.traffic_dirty = true;
            moved = true;
        }

        moved
    }

    /// Re-evaluates CPU crowd LOD visibility against [`CrowdLodParams`] with zero actor motion
    /// (used when adjusting LOD settings while crowd simulation is paused or frozen).
    pub fn refresh_crowd_lod_cpu(
        &mut self,
        time_s: f32,
        cam_eye: [f32; 3],
        crowd_lod: CrowdLodParams,
    ) -> bool {
        let Some(ref mut scene) = self.scene else {
            return false;
        };
        if scene.crowd.actor_count() == 0 {
            return false;
        }
        let was_frozen = self.crowd_frozen;
        if !was_frozen {
            scene.set_crowd_frozen(true);
        }
        let orig = (
            scene.crowd.lod1_dist_m,
            scene.crowd.lod2_dist_m,
            scene.crowd.cull_dist_m,
        );
        let (l1, l2, cull) = crowd_lod.resolve_dists();
        scene.crowd.lod1_dist_m = l1;
        scene.crowd.lod2_dist_m = l2;
        scene.crowd.cull_dist_m = cull;
        scene.step_crowd(1.0 / 60.0, time_s, Vec3::new(cam_eye[0], cam_eye[1], cam_eye[2]));
        scene.crowd.lod1_dist_m = orig.0;
        scene.crowd.lod2_dist_m = orig.1;
        scene.crowd.cull_dist_m = orig.2;
        if !was_frozen {
            scene.set_crowd_frozen(false);
        }
        scene.reset_crowd_motion_history();
        self.traffic_dirty = true;
        true
    }

    /// Builds the SSOT [`SdgCamera`] matching `cam`, `projection`, and viewport `(width, height)`.
    pub fn build_sdg_camera(
        cam: &CameraFrame,
        projection: CameraProjection,
        width: u32,
        height: u32,
    ) -> SdgCamera {
        let vfov_rad = 2.0 * cam.tan_half_fov.max(0.05).atan();
        SdgCamera {
            projection: to_sdg_projection(projection),
            eye: ActorVec3::from_array(cam.eye),
            forward: ActorVec3::from_array(cam.fwd),
            up: ActorVec3::from_array(cam.up),
            vfov_rad,
            width: width.max(1),
            height: height.max(1),
        }
    }

    /// Extracts exact 2D/3D actor keypoints, tight bone-OBB bounding boxes, and occlusion labels
    /// using an explicit [`RayOccluder`] (CPU `CsgRayOccluder` or OptiX 9 hardware keypoint batch)
    /// and writes them atomically to `path` as pretty-printed JSON.
    pub fn export_sdg_json_with_occluder(
        &self,
        path: &Path,
        sdg_cam: SdgCamera,
        frame_index: u32,
        time_s: f32,
        occluder: &dyn RayOccluder,
    ) -> Result<usize, String> {
        let Some(ref scene) = self.scene else {
            return Err("Load a CSG scene before exporting SDG JSON".to_string());
        };
        let scene_id = self.active_scene_id();
        let actors = extract_sdg_frame(&scene.crowd, &sdg_cam, occluder);
        let actor_count = actors.len();
        let payload = SdgExportFrame {
            scene_id,
            scene_idx: self.scene_key.scene_idx,
            variant_idx: self.scene_key.variant_idx,
            frame_index,
            time_s,
            camera: sdg_cam,
            actors,
        };
        let json = serde_json::to_string_pretty(&payload)
            .map_err(|e| format!("SDG JSON serialize failed: {e}"))?;
        crate::sdg_export::write_bytes_atomic(path, json.as_bytes(), "json.tmp")?;
        Ok(actor_count)
    }

    /// Extracts exact 2D/3D actor keypoints, tight bone-OBB bounding boxes, and analytical CPU
    /// CSG ray-occluded visibility labels via [`csg_actors::extract_sdg_frame`] and writes them
    /// atomically to `path` as pretty-printed JSON. `sdg_cam` comes from
    /// [`Self::build_sdg_camera`], the single source of the export camera.
    pub fn export_sdg_json(
        &self,
        path: &Path,
        sdg_cam: SdgCamera,
        frame_index: u32,
        time_s: f32,
    ) -> Result<usize, String> {
        let Some(ref scene) = self.scene else {
            return Err("Load a CSG scene before exporting SDG JSON".to_string());
        };
        let visible_slice = self.packed.instances_slice();
        if visible_slice.is_empty() {
            let occluder = CsgRayOccluder::new(&scene.world.library, &scene.crowd.bone_outs);
            self.export_sdg_json_with_occluder(path, sdg_cam, frame_index, time_s, &occluder)
        } else {
            let world_insts: Vec<(CompoundId, Mat3x4, u32)> = visible_slice
                .iter()
                .map(|inst| (CompoundId(inst.compound_id), Mat3x4(inst.xform), inst.user_id))
                .collect();
            let occluder = CsgRayOccluder::from_instances(&scene.world.library, &world_insts);
            self.export_sdg_json_with_occluder(path, sdg_cam, frame_index, time_s, &occluder)
        }
    }

    /// Test convenience wrapper forwarding to [`Self::sync_with_progress`] with a no-op progress
    /// sink.
    #[cfg(test)]
    #[expect(
        clippy::too_many_arguments,
        reason = "coordinates scene key, material params, camera frustum, GPU-crowd flag, and OptiX resources cleanly"
    )]
    pub fn sync(
        &mut self,
        optix_ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        scratch: &mut Scratch,
        key: CsgSceneKey,
        wetness: f32,
        time_of_day: u32,
        cam: CsgCameraParams,
        gpu_crowd_active: bool,
    ) -> Result<CsgSyncResult, String> {
        self.sync_with_progress(
            optix_ctx,
            stream,
            scratch,
            key,
            wetness,
            time_of_day,
            cam,
            gpu_crowd_active,
            &mut |_, _, _, _| {},
        )
    }

    /// Rebuilds the CSG scene and per-compound GAS cache only when `key` changes,
    /// refreshes GPU materials in-place when `wetness` or `time_of_day` changes, and either
    /// streams only `dynamic_instances[0..D]` (or just non-crowd traffic vehicles when
    /// `gpu_crowd_active` is true) via the growable pinned staging buffers
    /// (`CsgSyncResult::TrafficOnly`) or repacks visible instances with live frustum +
    /// small-detail culling (`CsgSyncResult::FullRepack`).
    ///
    /// Invokes `on_progress(scene_name, stage, done, total)` before CPU scene generation, GPU
    /// buffer upload, and each OptiX GAS batch so the UI can animate live progress during heavy
    /// scene switches. Traffic is not stepped here: [`Self::step_dynamic`] is the only traffic
    /// step, so the Traffic toggle holds even while the crowd keeps the shared simulation clock
    /// moving.
    #[cfg(test)]
    #[expect(
        clippy::too_many_arguments,
        reason = "coordinates scene key, material params, camera frustum, GPU-crowd flag, OptiX resources, and progress sink"
    )]
    pub fn sync_with_progress(
        &mut self,
        optix_ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        scratch: &mut Scratch,
        key: CsgSceneKey,
        wetness: f32,
        time_of_day: u32,
        cam: CsgCameraParams,
        gpu_crowd_active: bool,
        on_progress: &mut dyn FnMut(&str, &str, u32, u32),
    ) -> Result<CsgSyncResult, String> {
        let empty_params = AssetParamMap::new();
        self.sync_with_rich_progress(
            optix_ctx,
            stream,
            scratch,
            key,
            &empty_params,
            wetness,
            time_of_day,
            cam,
            gpu_crowd_active,
            Instant::now(),
            &mut |progress| {
                on_progress(&progress.scene_name, &progress.stage, progress.done, progress.total);
            },
        )
    }

    /// Rebuilds the CSG scene and per-compound GAS cache only when `key` changes, streaming
    /// determinate [`SceneBuildProgress`] snapshots carrying macro step indices (`Step 1/3..3/3`),
    /// blended overall fraction (`0.0..=1.0`), and a 10-step moving-average ETA (`eta_secs`).
    #[expect(
        clippy::too_many_arguments,
        reason = "coordinates scene key, asset params, material params, camera frustum, GPU-crowd flag, OptiX resources, build clock, and rich progress sink"
    )]
    pub fn sync_with_rich_progress(
        &mut self,
        optix_ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        scratch: &mut Scratch,
        key: CsgSceneKey,
        asset_params: &AssetParamMap,
        wetness: f32,
        time_of_day: u32,
        cam: CsgCameraParams,
        gpu_crowd_active: bool,
        started_at: Instant,
        on_progress: &mut dyn FnMut(SceneBuildProgress),
    ) -> Result<CsgSyncResult, String> {
        if self.pinned_staging.is_none() {
            self.pinned_staging =
                PinnedStagingBuffer::try_new(optix_ctx.cuda(), CSG_PINNED_STAGING_BYTES);
        }
        if self.pinned_prev_staging.is_none() {
            self.pinned_prev_staging =
                PinnedStagingBuffer::try_new(optix_ctx.cuda(), CSG_PINNED_STAGING_BYTES);
        }

        let mut rebuilt_scene = false;
        if key != self.scene_key {
            self.rebuild_scene(
                optix_ctx,
                stream,
                scratch,
                key,
                asset_params,
                wetness,
                time_of_day,
                started_at,
                on_progress,
            )?;
            rebuilt_scene = true;
        }

        // Classic stage, or a scene whose rebuild failed: no CSG instances. One `FullRepack`
        // makes the renderer drop the old scene's instances from the IAS.
        if self.scene.is_none() {
            let dirty = self.ias_dirty || rebuilt_scene;
            self.ias_dirty = false;
            self.traffic_dirty = false;
            return Ok(if dirty {
                CsgSyncResult::FullRepack
            } else {
                CsgSyncResult::Unchanged
            });
        }

        // Fast in-place material palette refresh (zero GAS/scene rebuild!) via SceneModule.
        let mat_state = (wetness.clamp(0.0, 1.0).to_bits(), time_of_day);
        if mat_state != self.last_mat_state
            && let (Some(reg_idx), Some(scene)) = (self.active_reg_idx, self.scene.as_mut())
            && let Some(module) = self.registry.get_by_index(reg_idx)
        {
            let tod = time_of_day_from_u32(time_of_day);
            module.refresh_materials(&mut scene.world, wetness.clamp(0.0, 1.0), tod);
            self.materials_buf
                .upload(stream, scene.world.materials.as_slice())?;
            self.last_mat_state = mat_state;
        }

        // Distinguish camera/topology repacks from traffic-only frames.
        let lod_key = LodConfigKey::from_config(cam.lod_config);
        let camera_repack_needed =
            rebuilt_scene || self.camera_repack_needed(cam, gpu_crowd_active);
        let traffic_dirty = self.traffic_dirty;

        if (camera_repack_needed || traffic_dirty)
            && let Some(ref mut scene) = self.scene
        {
            // On traffic-only ticks (`!camera_repack_needed`), pack with the exact cached frustum
            // camera so static instance membership & LOD selection cannot drift out of sync with
            // the GPU IAS static tail.
            let pack_cam = if camera_repack_needed {
                cam
            } else {
                self.last_pack_cam_params.unwrap_or(cam)
            };
            let safe_lod_cfg = sanitize_lod_config(pack_cam.lod_config);
            let cam_view = if pack_cam.omnidirectional {
                CameraView::omnidirectional(
                    Vec3::new(pack_cam.eye[0], pack_cam.eye[1], pack_cam.eye[2]),
                    CSG_VIEW_FAR_M,
                    pack_cam.vfov_rad.clamp(0.15, 2.7),
                    (pack_cam.viewport_h.max(144)) as f32,
                )
            } else {
                let aspect = (pack_cam.viewport_w.max(1) as f32
                    / pack_cam.viewport_h.max(1) as f32)
                    .clamp(0.25, 4.0);
                // Pad frustum FOV by 35% so fast turns and wide architectural assemblies near
                // viewport edges never clip prematurely, while culling off-screen micro-instances.
                let padded_vfov = (pack_cam.vfov_rad * 1.35).clamp(0.15, 2.7);
                CameraView::perspective(
                    Vec3::new(pack_cam.eye[0], pack_cam.eye[1], pack_cam.eye[2]),
                    Vec3::new(pack_cam.fwd[0], pack_cam.fwd[1], pack_cam.fwd[2]),
                    Vec3::new(pack_cam.up[0], pack_cam.up[1], pack_cam.up[2]),
                    padded_vfov,
                    aspect,
                    [0.05, CSG_VIEW_FAR_M],
                    (pack_cam.viewport_h.max(144)) as f32,
                )
            }
            .with_lod_config(safe_lod_cfg);

            // W3.1: Static-tail vs dynamic-prefix split!
            // On `!camera_repack_needed` dynamic ticks, pack ONLY `world.dynamic_instances()`
            // (or ONLY non-crowd traffic vehicles when `gpu_crowd_active` scatters crowd bones
            // directly in VRAM) against the cached frustum camera, leaving the 10k-100k static
            // tail untouched in `self.packed.instances[D..]`.
            // P42 invariant: when `same_dyn_topology` succeeds, the exact same dynamic instances
            // stay in the exact same prefix slots `0..dyn_count` in deterministic order, so
            // `instance_prov`, `instance_object_ids`, `packed_sources`, and `instance_obj_keys_buf`
            // remain 1-to-1 aligned with `instances` without repacking or re-uploading metadata.
            let can_try_dyn_only = !camera_repack_needed
                && !self.prev_dyn_sig.is_empty()
                && self.prev_packed_len == self.packed.instances.len()
                && self.packed.motion_prev_xforms.len() == self.packed.instances.len()
                && self.packed.instance_prov.len() == self.packed.instances.len()
                && self.packed.instance_object_ids.len() == self.packed.instances.len()
                && self.packed.instance_text.len() == self.packed.instances.len()
                && self.packed.packed_sources.len() == self.packed.instances.len()
                && self.prev_xforms_buf.len_elems == self.packed.instances.len()
                && self.instance_obj_keys_buf.len_elems == self.packed.instances.len()
                && self.instance_text_buf.len_elems == self.packed.instances.len()
                && self.prev_dyn_sig.len() <= self.packed.instances.len();

            let mut handled_traffic_only = None;
            if can_try_dyn_only {
                let skip_crowd = gpu_crowd_active && self.crowd_at_dyn_tail;
                pack_dynamic_prefix_only(
                    &scene.world,
                    &cam_view,
                    skip_crowd,
                    &mut self.dyn_prev_lods,
                    &mut self.dyn_packed_scratch,
                    &mut self.dyn_prev_scratch,
                );
                let expected_sig: &[(u32, u32)] = if skip_crowd {
                    &self.prev_dyn_sig[..self.prev_non_crowd_dyn_count]
                } else {
                    &self.prev_dyn_sig
                };
                let dyn_count = self.dyn_packed_scratch.len();
                let same_dyn_topology = dyn_count == expected_sig.len()
                    && self.dyn_prev_scratch.len() == dyn_count
                    && self
                        .dyn_packed_scratch
                        .iter()
                        .zip(expected_sig)
                        .all(|(inst, &(cid, uid))| inst.compound_id == cid && inst.user_id == uid);
                if same_dyn_topology {
                    if dyn_count > 0 {
                        self.packed.instances[..dyn_count]
                            .copy_from_slice(&self.dyn_packed_scratch);
                        self.packed.motion_prev_xforms[..dyn_count]
                            .copy_from_slice(&self.dyn_prev_scratch);
                        self.instances_buf.upload_prefix_pinned(
                            stream,
                            self.pinned_staging.as_mut(),
                            &self.dyn_packed_scratch,
                        )?;
                        self.prev_xforms_buf.upload_prefix_pinned(
                            stream,
                            self.pinned_prev_staging.as_mut(),
                            &self.dyn_prev_scratch,
                        )?;
                    }
                    handled_traffic_only = Some(CsgSyncResult::TrafficOnly {
                        dynamic_count: dyn_count,
                    });
                }
            }

            let result = if let Some(fast_res) = handled_traffic_only {
                fast_res
            } else {
                if gpu_crowd_active {
                    mark_crowd_bones_visible(scene);
                }
                // GPU-direct scatter needs a packed slot for every bone wherever the camera
                // looks, and the CPU-side actor bounds that per-actor culling tests are not
                // advanced while the GPU steps the crowd. The CPU crowd path keeps culling.
                scene.world.set_crowd_culling(!gpu_crowd_active);
                scene.world.pack_visible(&cam_view, &mut self.packed);
                let slice = self.packed.instances_slice();
                let prev_slice = self.packed.motion_prev_xforms_slice();
                let dyn_count = slice
                    .iter()
                    .take_while(|inst| (inst.flags & inst_flags::DYNAMIC) != 0)
                    .count();
                self.instances_buf.upload(stream, slice)?;
                self.prev_xforms_buf.upload(stream, prev_slice)?;
                fill_instance_obj_keys(
                    &scene.world,
                    &self.packed,
                    &mut self.instance_obj_keys_host,
                    &mut self.obj_primary_slot_scratch,
                );
                self.instance_obj_keys_buf
                    .upload(stream, &self.instance_obj_keys_host)?;
                self.instance_text_buf
                    .upload(stream, self.packed.instance_text_slice())?;
                self.prev_packed_len = slice.len();
                self.prev_dyn_sig.clear();
                self.prev_dyn_sig.reserve(dyn_count);
                let mut first_crowd = dyn_count;
                let mut saw_crowd = false;
                let mut crowd_tail_contiguous = true;
                for (i, inst) in slice[..dyn_count].iter().enumerate() {
                    self.prev_dyn_sig.push((inst.compound_id, inst.user_id));
                    if (inst.flags & inst_flags::CROWD_BONE) != 0 {
                        if !saw_crowd {
                            first_crowd = i;
                            saw_crowd = true;
                        }
                    } else if saw_crowd {
                        crowd_tail_contiguous = false;
                    }
                }
                self.prev_non_crowd_dyn_count = first_crowd;
                self.crowd_at_dyn_tail = saw_crowd && crowd_tail_contiguous;
                record_packed_dynamic_lods(
                    &scene.world,
                    &cam_view,
                    &slice[..dyn_count],
                    &mut self.dyn_prev_lods,
                );
                self.sem_partial_stale = true;
                self.last_pack_gpu_crowd = gpu_crowd_active;
                CsgSyncResult::FullRepack
            };

            let gpu_bytes = self.static_gpu_bytes
                + self.materials_buf.active_bytes()
                + self.instances_buf.active_bytes()
                + self.prev_xforms_buf.active_bytes()
                + self.instance_obj_keys_buf.active_bytes()
                + self.instance_text_buf.active_bytes();
            let lod_stats = self.packed.lod_stats;
            let culled_count = lod_stats
                .total_culled()
                .saturating_add(u32::try_from(self.packed.stats.instances_culled_budget).unwrap_or(u32::MAX));
            self.stats = CsgStats {
                visible_instances: self.packed.len() as u32,
                total_instances: scene.world.total_instance_count() as u32,
                compounds: scene.world.library.compounds.len() as u32,
                primitives: scene.world.library.prims.len() as u32,
                gpu_bytes: gpu_bytes as u64,
                aux_planes_bytes: self.aux_planes_buf.active_bytes() as u64,
                lod0_count: lod_stats.lod0,
                lod1_count: lod_stats.lod1,
                lod2_count: lod_stats.lod2,
                culled_count,
                path_instances: evaluation_path_counts(
                    self.packed.instances_slice(),
                    &self.compound_sbt_offsets,
                    &scene.world.library.compounds,
                ),
            };
            if camera_repack_needed {
                self.last_pack_cam = cam.eye;
                self.last_pack_fwd = cam.fwd;
                self.last_pack_cam_params = Some(cam);
                self.last_pack_lod_key = Some(lod_key);
                self.last_pack_omni = cam.omnidirectional;
            }
            self.ias_dirty = false;
            self.traffic_dirty = false;
            return Ok(result);
        }

        Ok(CsgSyncResult::Unchanged)
    }

    /// Classifies packed slot `idx` against both the P42 OSM provenance mask (`hidden_osm`) and
    /// the semantic class mask (`hidden_semantics`). OSM hiding short-circuits directly to
    /// [`sf::InstanceFilter::Hidden`] so hidden OSM layers pay zero OptiX intersection cost.
    #[inline]
    fn classify_packed_slot(
        &self,
        idx: usize,
        gpu_inst: &GpuInstance,
        hidden_semantics: u64,
        hidden_osm: u32,
    ) -> sf::InstanceFilter {
        let prov_word = self
            .packed
            .instance_prov_slice()
            .get(idx)
            .copied()
            .unwrap_or(0);
        if sf::osm_prov_hidden(prov_word, hidden_osm) {
            return sf::InstanceFilter::Hidden;
        }
        let cm = self
            .compound_semantic_masks
            .get(gpu_inst.compound_id as usize)
            .copied()
            .unwrap_or(u64::MAX);
        sf::classify(sf::instance_semantic_mask(gpu_inst.flags, cm), hidden_semantics)
    }

    /// Fills `out_instances` with ONLY the leading `dynamic_count` moving CSG instances (`0..D`),
    /// avoiding a full 50k+ static instance rebuild on `CsgSyncResult::TrafficOnly` frames.
    ///
    /// Visibility masks follow both [`Self::semantic_hidden`] and [`Self::osm_hidden`] (a fully
    /// hidden instance leaves every render ray), as in [`Self::append_optix_instances`].
    pub fn fill_dynamic_optix_instances(
        &self,
        dynamic_count: usize,
        out_instances: &mut Vec<Instance>,
    ) {
        let hidden = self.sem_hidden;
        let hidden_osm = self.osm_hidden;
        out_instances.clear();
        if !self.is_active() {
            return;
        }
        let gas_count = self.compound_gases.len();
        let slice = self.packed.instances_slice();
        let count = dynamic_count
            .min(slice.len())
            .min(self.instances_buf.len_elems)
            .min(1 << 24);
        out_instances.reserve(count);
        for (idx, gpu_inst) in slice[..count].iter().enumerate() {
            let cid = gpu_inst.compound_id as usize;
            let Some((gas_idx, visible)) = optix_slot_gas(cid, gas_count) else {
                break;
            };
            let mut inst = Instance::new(&self.compound_gases[gas_idx]);
            inst.mask = if visible {
                sf::visibility_mask(
                    csg_instance_base_mask(gpu_inst.flags),
                    self.classify_packed_slot(idx, gpu_inst, hidden, hidden_osm),
                )
            } else {
                0
            };
            inst.id = idx as u32;
            inst.sbt_offset = self
                .compound_sbt_offsets
                .get(cid)
                .copied()
                .unwrap_or(CSG_SBT_OFFSET);
            inst.flags = OPTIX_INST_DISABLE_ANYHIT;
            inst.transform = gpu_inst.xform;
            out_instances.push(inst);
        }
    }

    /// Appends all visible CSG instances into `out_instances` using cached per-compound GASes.
    ///
    /// Each OptiX instance receives `id = csg_instance_index` (matching `params.csg_instances[id]`),
    /// `OPTIX_INSTANCE_FLAG_DISABLE_ANYHIT` for opaque RT traversal, and routes single-primitive &
    /// Multi-AABB `PURE_UNION` compounds to `CSG_SBT_PRIM_OFFSET` (`10`), Multi-AABB `FIRST_HIT_UNION`
    /// compounds to `CSG_SBT_UNION_OFFSET` (`12`), and general RPN compounds
    /// to `CSG_SBT_OFFSET` (`8`). Only instances present in `instances_buf` are appended, so a
    /// failed upload never leaves IAS instances indexing missing `csg_instances` entries.
    /// Visibility masks follow both `hidden` (`semantic_filter::classify`) and `hidden_osm`
    /// (`semantic_filter::osm_prov_hidden`): the live IAS passes
    /// `([Self::semantic_hidden], [Self::osm_hidden])`, while the city-wide probe IAS passes
    /// `(0, 0)` (it scores every class, like its launch).
    pub fn append_optix_instances(
        &self,
        out_instances: &mut Vec<Instance>,
        hidden: u64,
        hidden_osm: u32,
    ) {
        if !self.is_active() {
            return;
        }
        let gas_count = self.compound_gases.len();
        let uploaded = self.packed.len().min(self.instances_buf.len_elems);
        out_instances.reserve(uploaded);
        for (idx, gpu_inst) in self.packed.instances_slice()[..uploaded].iter().enumerate() {
            // OptiX `instanceId` is 24 bits (max 16,777,215).
            if idx >= (1 << 24) {
                break;
            }
            let cid = gpu_inst.compound_id as usize;
            let Some((gas_idx, visible)) = optix_slot_gas(cid, gas_count) else {
                break;
            };
            let mut inst = Instance::new(&self.compound_gases[gas_idx]);
            inst.mask = if visible {
                sf::visibility_mask(
                    csg_instance_base_mask(gpu_inst.flags),
                    self.classify_packed_slot(idx, gpu_inst, hidden, hidden_osm),
                )
            } else {
                0
            };
            inst.id = idx as u32;
            inst.sbt_offset = self
                .compound_sbt_offsets
                .get(cid)
                .copied()
                .unwrap_or(CSG_SBT_OFFSET);
            inst.flags = OPTIX_INST_DISABLE_ANYHIT;
            inst.transform = gpu_inst.xform;
            out_instances.push(inst);
        }
    }

    /// Inserts `scene` into the bounded LRU cache under `key`, evicting oldest entries when either
    /// entry count or estimated CPU byte budget is exceeded.
    fn cache_insert_scene(&mut self, key: CsgSceneKey, scene: SceneBuilt) {
        if key.scene_idx == 0 {
            return;
        }
        self.scene_cache.retain(|(k, _)| *k != key);
        self.scene_cache.push_front((key, scene));
        while self.scene_cache.len() > SCENE_LRU_MAX_ENTRIES {
            let _evicted = self.scene_cache.pop_back();
        }
        while self.scene_cache.len() > 1 {
            let total_bytes: usize = self
                .scene_cache
                .iter()
                .map(|(_, s)| s.world.estimated_cpu_bytes())
                .sum();
            if total_bytes <= SCENE_LRU_MAX_BYTES {
                break;
            }
            let _evicted = self.scene_cache.pop_back();
        }
    }

    /// Pops a cached `SceneBuilt` matching `key` from the LRU cache if present.
    fn cache_take_scene(&mut self, key: CsgSceneKey) -> Option<SceneBuilt> {
        let pos = self.scene_cache.iter().position(|(k, _)| *k == key)?;
        self.scene_cache.remove(pos).map(|(_, s)| s)
    }

    /// Moves the active scene's static GPU buffers and per-compound OptiX GASes into an owned
    /// [`GpuSceneBundle`] for insertion into the 2-slot VRAM LRU cache.
    fn take_active_gpu_bundle(&mut self) -> GpuSceneBundle {
        GpuSceneBundle {
            compound_gases: std::mem::take(&mut self.compound_gases),
            compound_sbt_offsets: std::mem::take(&mut self.compound_sbt_offsets),
            compound_semantic_masks: std::mem::take(&mut self.compound_semantic_masks),
            compounds_buf: std::mem::take(&mut self.compounds_buf),
            ops_buf: std::mem::take(&mut self.ops_buf),
            prims_buf: std::mem::take(&mut self.prims_buf),
            aux_planes_buf: std::mem::take(&mut self.aux_planes_buf),
            guard_aabbs_buf: std::mem::take(&mut self.guard_aabbs_buf),
            repeats_buf: std::mem::take(&mut self.repeats_buf),
            materials_buf: std::mem::take(&mut self.materials_buf),
            sign_text_bytes_buf: std::mem::take(&mut self.sign_text_bytes_buf),
            static_gpu_bytes: std::mem::take(&mut self.static_gpu_bytes),
        }
    }

    /// Restores a cached [`GpuSceneBundle`] into the active GPU slots in O(1) with zero H2D copies
    /// and zero OptiX GAS rebuilds.
    fn restore_gpu_bundle(&mut self, bundle: GpuSceneBundle) {
        self.compound_gases = bundle.compound_gases;
        self.compound_sbt_offsets = bundle.compound_sbt_offsets;
        self.compound_semantic_masks = bundle.compound_semantic_masks;
        self.compounds_buf = bundle.compounds_buf;
        self.ops_buf = bundle.ops_buf;
        self.prims_buf = bundle.prims_buf;
        self.aux_planes_buf = bundle.aux_planes_buf;
        self.guard_aabbs_buf = bundle.guard_aabbs_buf;
        self.repeats_buf = bundle.repeats_buf;
        self.materials_buf = bundle.materials_buf;
        self.sign_text_bytes_buf = bundle.sign_text_bytes_buf;
        self.static_gpu_bytes = bundle.static_gpu_bytes;
    }

    /// Exact total VRAM bytes currently owned by the active scene's GASes and static buffers.
    fn active_gpu_vram_bytes(&self) -> usize {
        let gas_bytes: usize = self.compound_gases.iter().map(|g| g.size_bytes()).sum();
        gas_bytes
            .saturating_add(self.compounds_buf.allocated_bytes())
            .saturating_add(self.ops_buf.allocated_bytes())
            .saturating_add(self.prims_buf.allocated_bytes())
            .saturating_add(self.aux_planes_buf.allocated_bytes())
            .saturating_add(self.guard_aabbs_buf.allocated_bytes())
            .saturating_add(self.repeats_buf.allocated_bytes())
            .saturating_add(self.materials_buf.allocated_bytes())
            .saturating_add(self.sign_text_bytes_buf.allocated_bytes())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal scene rebuild pipeline with explicit OptiX resources, asset params, build clock, and rich progress sink"
    )]
    fn rebuild_scene(
        &mut self,
        optix_ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        scratch: &mut Scratch,
        key: CsgSceneKey,
        asset_params: &AssetParamMap,
        wetness: f32,
        time_of_day: u32,
        started_at: Instant,
        on_progress: &mut dyn FnMut(SceneBuildProgress),
    ) -> Result<(), String> {
        // Synchronize before swapping/dropping old GASes / GPU buffers so no in-flight launch reads them.
        stream
            .synchronize()
            .map_err(|e| format!("CSG pre-rebuild sync failed: {e}"))?;

        let old_key = self.scene_key;
        let save_old_gpu = old_key.scene_idx != 0
            && !self.scene_mutated_stress
            && !self.compound_gases.is_empty();
        if let Some(old_scene) = self.scene.take()
            && old_key.scene_idx != 0
            && !self.scene_mutated_stress
        {
            self.cache_insert_scene(old_key, old_scene);
        }
        if save_old_gpu {
            let bundle = self.take_active_gpu_bundle();
            let vram_bytes = bundle.vram_bytes();
            self.gpu_scene_cache.insert(old_key, vram_bytes, bundle);
        } else {
            self.compound_gases.clear();
            self.compound_sbt_offsets.clear();
            self.compound_semantic_masks.clear();
            self.compounds_buf.clear();
            self.ops_buf.clear();
            self.prims_buf.clear();
            self.aux_planes_buf.clear();
            self.guard_aabbs_buf.clear();
            self.repeats_buf.clear();
            self.materials_buf.clear();
            self.sign_text_bytes_buf.clear();
            self.static_gpu_bytes = 0;
        }

        self.scene_key = key;
        self.active_reg_idx = None;
        self.scene_mutated_stress = false;
        self.crowd_frozen = false;
        self.instances_buf.clear();
        self.prev_xforms_buf.clear();
        self.instance_obj_keys_buf.clear();
        self.instance_text_buf.clear();
        self.instance_obj_keys_host.clear();
        self.obj_primary_slot_scratch.clear();
        self.sem_partial_stale = true;
        self.prev_packed_len = 0;
        self.prev_dyn_sig.clear();
        self.prev_non_crowd_dyn_count = 0;
        self.crowd_at_dyn_tail = false;
        self.dyn_prev_lods.clear();
        self.static_gpu_bytes = 0;
        self.stats = CsgStats::default();
        self.sim_summary = SceneSimSummary::default();
        self.last_traffic_step_ms = 0.0;
        self.last_mat_state = (u32::MAX, u32::MAX);
        self.last_pack_cam = [f32::NAN; 3];
        self.last_pack_fwd = [f32::NAN; 3];
        self.last_pack_cam_params = None;
        self.last_pack_lod_key = None;
        self.last_pack_omni = false;
        self.last_pack_gpu_crowd = false;
        self.active_possess = None;
        self.gizmo_targets.clear();
        self.gizmo_rest.clear();
        self.active_gizmo_drag = None;
        self.next_vehicle_cursor = 0;
        self.last_traffic_bits = u32::MAX;
        self.ias_dirty = true;
        self.traffic_dirty = false;

        if key.scene_idx == 0 {
            self.last_load_source = SceneLoadSource::None;
            self.pending_metadata = Some(SceneLoadedMetadata {
                scene_idx: 0,
                variant_idx: 0,
                viewpoints: Vec::new(),
                rails: Vec::new(),
                landmarks: Vec::new(),
            });
            return Ok(());
        }

        // From here on a failure leaves `scene = None` with `scene_key = key` committed: `sync`
        // then reports one `FullRepack` (dropping the old CSG instances from the IAS) and does
        // not retry every frame; selecting another scene and back retries, from the LRU cache
        // when the CPU build itself succeeded.
        let reg_idx = registry_index_for_scene(key.scene_idx, self.registry.len())?;
        let tod = time_of_day_from_u32(time_of_day);
        let road_mode = match key.road_mode {
            0 => csg_scene::RoadMode::Watertight3D,
            1 => csg_scene::RoadMode::TangentPlaneC1,
            3 => csg_scene::RoadMode::FRepTile,
            _ => csg_scene::RoadMode::HybridC1Sdf,
        };
        let ground_kerb_mode = match key.ground_kerb_mode {
            1 => csg_scene::GroundKerbMode::SweepTile,
            _ => csg_scene::GroundKerbMode::InTile,
        };
        let build_cfg = SceneBuildConfig {
            seed: u64::from(key.seed).max(1),
            wetness: wetness.clamp(0.0, 1.0),
            time_of_day: tod,
            variant_idx: key.variant_idx,
            road_mode,
            ground_kerb_mode,
            smart_fill: key.smart_fill,
            asset_params: asset_params.clone(),
            ..SceneBuildConfig::default()
        };

        let (scene_name, disk_key) = {
            let module = self
                .registry
                .get_by_index(reg_idx)
                .ok_or_else(|| format!("Scene index {reg_idx} not found in SceneRegistry"))?;
            (
                module.descriptor().name,
                SceneCacheKey::from_module(module, &build_cfg),
            )
        };

        let cached_built = if let Some(mem) = self.cache_take_scene(key) {
            self.last_load_source = SceneLoadSource::MemoryHit;
            Some(mem)
        } else if let Some(disk) = self.disk_cache.load(&disk_key) {
            self.last_load_source = SceneLoadSource::DiskHit;
            Some(disk)
        } else {
            self.last_load_source = SceneLoadSource::Built;
            None
        };
        let is_cached = self.scene_cache_stats().last_hit;
        let mut reporter = CsgBuildReporter::new(scene_name, is_cached, started_at, on_progress);
        let module = self
            .registry
            .get_by_index(reg_idx)
            .ok_or_else(|| format!("Scene index {reg_idx} not found in SceneRegistry"))?;
        let mut built = match cached_built {
            Some(mut cached) => {
                let stage = match self.last_load_source {
                    SceneLoadSource::DiskHit => "Restoring scene from disk cache",
                    _ => "Restoring cached CSG scene",
                };
                reporter.emit(1, stage, 0, 1);
                cached.set_crowd_frozen(false);
                reporter.emit(1, stage, 1, 1);
                cached
            }
            None => {
                reporter.emit(1, "Generating CSG scene", 0, 1);
                let built = module
                    .build_with_progress(&build_cfg, &mut |stage, done, total| {
                        reporter.emit(1, stage, done, total);
                    })
                    .map_err(|e| format!("CSG scene '{scene_name}' failed to build: {e}"))?;
                if reporter.max_overall() < csg_build_overall_fraction(false, 1, 1, 1) {
                    reporter.emit(1, "CSG scene generated", 1, 1);
                }
                if let Err(err) = self.disk_cache.store(&disk_key, &built) {
                    eprintln!(
                        "nv-demo: failed to persist CSG scene '{scene_name}' to disk cache: {err}"
                    );
                }
                built
            }
        };
        module.refresh_materials(&mut built.world, wetness.clamp(0.0, 1.0), tod);
        self.last_mat_state = (wetness.clamp(0.0, 1.0).to_bits(), time_of_day);

        if let Some(cached_gpu) = self.gpu_scene_cache.take(key)
            && cached_gpu.compound_gases.len() == built.world.library.compounds.len()
            && cached_gpu.compounds_buf.len_elems == built.world.library.compounds.len()
        {
            reporter.emit(2, "Restoring cached GPU scene buffers", 8, 8);
            self.restore_gpu_bundle(cached_gpu);
            // Refresh the tiny material palette in case wetness or time-of-day changed while cached.
            self.materials_buf
                .upload(stream, built.world.materials.as_slice())?;
            let total_gases = self.compound_gases.len().max(1) as u32;
            reporter.emit(3, "Restoring cached OptiX GAS", total_gases, total_gases);
        } else {
            // Estimate static library VRAM before allocating a 3rd scene so evicted GPU bundles
            // drop cleanly before new CUDA allocations run.
            let est_incoming = built.world.library.compounds.len() * std::mem::size_of::<GpuCompound>()
                + built.world.library.ops.len() * std::mem::size_of::<GpuOp>()
                + built.world.library.prims.len() * std::mem::size_of::<GpuPrim>()
                + built.world.library.aux_planes.len() * std::mem::size_of::<[f32; 4]>()
                + built.world.library.guard_aabbs.len() * std::mem::size_of::<GpuAabb>()
                + built.world.library.repeats.len() * std::mem::size_of::<GpuRepeat>()
                + built.world.materials.len() * std::mem::size_of::<GpuMaterial>()
                + built.world.sign_text.bytes().len();
            self.gpu_scene_cache.evict_for_active(est_incoming);
            if let Err(e) =
                self.upload_scene_gpu(optix_ctx, stream, scratch, &mut built, &mut reporter)
            {
                // Keep the CPU build for a cheap retry; `compound_gases` is still empty from above.
                self.cache_insert_scene(key, built);
                return Err(e);
            }
            // Clamp inactive cache against actual built GAS + static buffer VRAM.
            let actual_active_vram = self.active_gpu_vram_bytes();
            self.gpu_scene_cache.evict_for_active(actual_active_vram);
        }

        self.packed
            .reserve_instances(built.world.total_instance_count().max(256));
        built.reset_crowd_motion_history();
        self.active_reg_idx = Some(reg_idx);
        self.pending_metadata = Some(SceneLoadedMetadata {
            scene_idx: key.scene_idx,
            variant_idx: key.variant_idx,
            viewpoints: built.viewpoints.clone(),
            rails: built.rails.clone(),
            landmarks: built.hints.landmarks.clone(),
        });
        self.sim_summary = compute_scene_sim_summary(&built);
        self.last_traffic_step_ms = 0.0;
        self.scene = Some(built);
        Ok(())
    }

    /// Uploads `built`'s compiled library and materials and builds its per-compound GASes,
    /// committing `compound_gases` / `compound_sbt_offsets` / `compound_semantic_masks` only when
    /// every build succeeded.
    fn upload_scene_gpu(
        &mut self,
        optix_ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        scratch: &mut Scratch,
        built: &mut SceneBuilt,
        reporter: &mut CsgBuildReporter<'_>,
    ) -> Result<(), String> {
        reporter.emit(2, "Uploading CSG buffers to GPU", 0, 8);
        // Upload static compiled library buffers into persistent grow-only VRAM pools (zero
        // alloc/free churn across RoadMode toggles or scene rebuilds once warm).
        let lib = &built.world.library;
        // A compound the compiler refused is absent from the library, so its object would
        // otherwise vanish from the render without a trace.
        for issue in &lib.issues {
            eprintln!(
                "nv-demo: CSG compiler rejected geometry: {:?} (required {}, limit {})",
                issue.kind, issue.required, issue.limit
            );
        }
        self.compounds_buf.upload(stream, &lib.compounds)?;
        self.ops_buf.upload(stream, &lib.ops)?;
        self.prims_buf.upload(stream, &lib.prims)?;
        self.aux_planes_buf.upload(stream, &lib.aux_planes)?;
        reporter.emit(2, "Uploading CSG buffers to GPU", 4, 8);
        self.guard_aabbs_buf.upload(stream, &lib.guard_aabbs)?;
        self.repeats_buf.upload(stream, &lib.repeats)?;
        self.materials_buf
            .upload(stream, built.world.materials.as_slice())?;
        self.sign_text_bytes_buf
            .upload(stream, built.world.sign_text.bytes())?;
        reporter.emit(2, "Uploading CSG buffers to GPU", 8, 8);

        self.static_gpu_bytes = self.compounds_buf.active_bytes()
            + self.ops_buf.active_bytes()
            + self.prims_buf.active_bytes()
            + self.aux_planes_buf.active_bytes()
            + self.guard_aabbs_buf.active_bytes()
            + self.repeats_buf.active_bytes()
            + self.sign_text_bytes_buf.active_bytes();

        // Build one non-compacted (`compact: false`) OptiX custom-primitive GAS per compound:
        // - `MultiAabbUnion` -> M tight primitive AABBs with `primitive_offset = first_prim` (SBT 10)
        // - `FirstHitUnion` -> M tight primitive AABBs with `primitive_offset = first_prim` (SBT 12)
        // - `SinglePrim` -> 1 compound AABB with `primitive_offset = prim_idx` (SBT 10)
        // - `GeneralRpn` -> 1 compound AABB with `primitive_offset = 0` (SBT 8)
        let (gases, sbt_offsets) = if !lib.compounds.is_empty() {
            let total_gases = lib.compounds.len() as u32;
            let stride = if total_gases <= 64 { 4 } else { 8 };
            reporter.emit(3, "Building OptiX GAS", 0, total_gases);
            let res = build_compound_gases_batched(
                optix_ctx,
                stream,
                scratch,
                &mut self.gas_aabb_staging,
                CompoundGasBatch {
                    lib,
                    compounds: &lib.compounds,
                    compound_base: 0,
                    scene_anim: Some(&built.world.scene_anim),
                    materials: Some(built.world.materials.as_slice()),
                },
                &mut |done, total| {
                    if done == total || done.is_multiple_of(stride) {
                        reporter.emit(3, "Building OptiX GAS", done, total);
                    }
                },
            )?;
            stream
                .synchronize()
                .map_err(|e| format!("CSG GAS sync failed: {e}"))?;
            res
        } else {
            reporter.emit(3, "Building OptiX GAS", 1, 1);
            (Vec::new(), Vec::new())
        };

        self.compound_gases = gases;
        self.compound_sbt_offsets = sbt_offsets;
        self.compound_semantic_masks = built.world.semantic_masks().to_vec();
        Ok(())
    }
}

/// Number of macro steps reported during a CSG scene rebuild:
/// 1) CPU scene generation / cache restore, 2) GPU buffer upload, 3) OptiX GAS builds.
const CSG_BUILD_STEP_COUNT: u32 = 3;

/// Maps `(cached, step_idx, done, total)` into a monotonic overall `[0.0, 1.0]` build fraction.
///
/// Uncached builds weight CPU generation heavily (`0.00..=0.72`) because OSM/CSG compilation
/// dominates wall-clock time; cached restores shift weight onto GPU upload (`0.05..=0.20`) and
/// OptiX GAS builds (`0.20..=1.00`).
pub(crate) fn csg_build_overall_fraction(
    cached: bool,
    step_idx: u32,
    done: u32,
    total: u32,
) -> f32 {
    let (lo, hi) = match (cached, step_idx) {
        (false, 1) => (0.00_f32, 0.72_f32),
        (false, 2) => (0.72_f32, 0.78_f32),
        (false, _) => (0.78_f32, 1.00_f32),
        (true, 1) => (0.00_f32, 0.05_f32),
        (true, 2) => (0.05_f32, 0.20_f32),
        (true, _) => (0.20_f32, 1.00_f32),
    };
    let local = if total > 0 {
        (done.min(total) as f32) / (total as f32)
    } else {
        0.0
    };
    (lo + (hi - lo) * local).clamp(0.0, 1.0)
}

/// Streams determinate [`SceneBuildProgress`] snapshots across all 3 CSG rebuild steps while
/// maintaining a rolling 10-step moving-average ETA (`BuildEtaTracker`).
struct CsgBuildReporter<'a> {
    scene_name: &'a str,
    cached: bool,
    started_at: Instant,
    tracker: BuildEtaTracker,
    max_overall: f32,
    sink: &'a mut dyn FnMut(SceneBuildProgress),
}

impl<'a> CsgBuildReporter<'a> {
    fn new(
        scene_name: &'a str,
        cached: bool,
        started_at: Instant,
        sink: &'a mut dyn FnMut(SceneBuildProgress),
    ) -> Self {
        Self {
            scene_name,
            cached,
            started_at,
            tracker: BuildEtaTracker::new(started_at),
            max_overall: 0.0,
            sink,
        }
    }

    #[inline]
    fn max_overall(&self) -> f32 {
        self.max_overall
    }

    fn emit(&mut self, step_idx: u32, stage: &str, done: u32, total: u32) {
        self.emit_at(step_idx, stage, done, total, Instant::now());
    }

    fn emit_at(&mut self, step_idx: u32, stage: &str, done: u32, total: u32, now: Instant) {
        let raw = csg_build_overall_fraction(self.cached, step_idx, done, total);
        self.max_overall = self.max_overall.max(raw);
        let overall = self.max_overall;
        let eta = self.tracker.record(overall, 1.0, now);
        let progress = SceneBuildProgress::new(
            EnginePhase::BuildingCsgScene,
            self.scene_name,
            stage,
            done,
            total,
            self.started_at,
        )
        .with_step(step_idx, CSG_BUILD_STEP_COUNT)
        .with_overall(Some(overall))
        .with_eta(eta);
        (self.sink)(progress);
    }
}

/// Ensures every dynamic crowd bone instance in `scene.world` carries `inst_flags::VISIBLE` so
/// GPU-direct scatter (`scatter_crowd_to_csg_and_optix`) always receives a 1:1 packed slot.
#[inline]
fn mark_crowd_bones_visible(scene: &mut SceneBuilt) {
    for &inst_id in &scene.crowd_inst_ids {
        if let Some(inst) = scene.world.dynamic_instance_mut(inst_id) {
            inst.flags |= inst_flags::VISIBLE;
        }
    }
}

/// Canonical bit representation of a row-major 3x4 affine transform for deterministic bone-slot
/// matching (canonicalizes `-0.0` to `+0.0` so `xform * Mat3x4::IDENTITY` never mismatches).
#[inline]
fn xform_to_bits(xf: [f32; 12]) -> [u32; 12] {
    let mut out = [0u32; 12];
    for (dst, &v) in out.iter_mut().zip(&xf) {
        *dst = if v == 0.0 { 0.0f32 } else { v }.to_bits();
    }
    out
}

/// Bit 31 of each `instance_obj_keys` word marking the single authoritative primary packed slot
/// that emits the 3-axis orientation triad for its logical object in `ovl_axes`.
const OBJ_KEY_PRIMARY_BIT: u32 = 0x8000_0000;

/// Mask of the 31-bit logical `object_id` payload stored in `instance_obj_keys` (`0` = ungrouped).
const OBJ_KEY_ID_MASK: u32 = 0x7FFF_FFFF;

/// Looks up the raw P42 [`InstanceProvenance`] for a packed reverse-map entry in O(1).
#[inline]
fn packed_source_provenance(
    world: &WorldScene,
    src: PackedInstanceSource,
) -> Option<InstanceProvenance> {
    if let Some(dyn_idx) = src.dynamic_index() {
        return world.dynamic_provenance_at(dyn_idx);
    }
    if let Some((chunk_idx, local_idx)) = src.static_indices() {
        return world
            .chunks()
            .get(chunk_idx)?
            .provenance()
            .get(local_idx)
            .copied();
    }
    None
}

/// Looks up the source `WorldScene` [`csg_scene::Instance`] for a packed reverse-map entry in O(1).
#[inline]
fn packed_source_instance(
    world: &WorldScene,
    src: PackedInstanceSource,
) -> Option<&csg_scene::Instance> {
    if let Some(dyn_idx) = src.dynamic_index() {
        return world.dynamic_instances().get(dyn_idx);
    }
    if let Some((chunk_idx, local_idx)) = src.static_indices() {
        return world.chunks().get(chunk_idx)?.instances().get(local_idx);
    }
    None
}

/// Builds the parallel per-slot P42 `instance_obj_keys` array (`(is_primary << 31) | object_id`)
/// aligned 1-to-1 with `packed.instances_slice()`.
///
/// Why two linear passes with a reusable scratch table: guarantees that EVERY visible grouped
/// `object_id != OBJECT_ID_NONE` receives **exactly one** `OBJ_KEY_PRIMARY_BIT` slot (preferring
/// the first packed slot with `part_role::PRIMARY`, or promoting the first visible slot when the
/// primary part was frustum/LOD-culled) in O(`packed.len()`) time with zero steady-state heap
/// allocations. Ungrouped slots (`OBJECT_ID_NONE`) always carry `OBJ_KEY_PRIMARY_BIT`.
fn fill_instance_obj_keys(
    world: &WorldScene,
    packed: &PackedGpuScene,
    out: &mut Vec<u32>,
    primary_slot_scratch: &mut Vec<u32>,
) {
    let n = packed.len();
    out.clear();
    out.reserve(n);

    let obj_cap = world.objects().len();
    if primary_slot_scratch.len() < obj_cap {
        primary_slot_scratch.resize(obj_cap, u32::MAX);
    }

    let obj_ids = packed.instance_object_ids_slice();
    let sources = packed.packed_sources_slice();

    // Pass 1: record raw `object_id`s in `out` and choose the single winning primary slot per
    // grouped `object_id` in `primary_slot_scratch[obj_id]`:
    //   `u32::MAX`                   -> not yet seen in `packed`
    //   `slot` (bit 31 = 0)          -> first visible fallback slot (no `PRIMARY` seen yet)
    //   `slot | OBJ_KEY_PRIMARY_BIT` -> locked to the first visible `part_role::PRIMARY` slot
    for i in 0..n {
        let obj_id = obj_ids
            .get(i)
            .copied()
            .unwrap_or(OBJECT_ID_NONE)
            & OBJ_KEY_ID_MASK;
        if obj_id == OBJECT_ID_NONE {
            out.push(OBJ_KEY_PRIMARY_BIT);
            continue;
        }
        out.push(obj_id);
        let Some(slot_u32) = u32::try_from(i).ok().filter(|&v| v <= OBJ_KEY_ID_MASK) else {
            continue;
        };
        let is_role_primary = sources
            .get(i)
            .and_then(|&src| packed_source_provenance(world, src))
            .is_some_and(|p| p.part_role == part_role::PRIMARY);
        if let Some(entry) = primary_slot_scratch.get_mut(obj_id as usize) {
            if *entry == u32::MAX {
                *entry = slot_u32 | if is_role_primary { OBJ_KEY_PRIMARY_BIT } else { 0 };
            } else if is_role_primary && (*entry & OBJ_KEY_PRIMARY_BIT) == 0 {
                *entry = slot_u32 | OBJ_KEY_PRIMARY_BIT;
            }
        } else if is_role_primary
            && let Some(word) = out.last_mut()
        {
            *word |= OBJ_KEY_PRIMARY_BIT;
        }
    }

    // Pass 2: stamp `OBJ_KEY_PRIMARY_BIT` onto the single chosen slot of every visible grouped
    // object, then clear only the touched entries of `primary_slot_scratch` back to `u32::MAX`
    // so the next repack runs in O(visible_instances) rather than O(world.objects().len()).
    for (i, word) in out.iter_mut().enumerate() {
        let obj_id = *word & OBJ_KEY_ID_MASK;
        if obj_id == OBJECT_ID_NONE {
            continue;
        }
        if let Some(&entry) = primary_slot_scratch.get(obj_id as usize)
            && entry != u32::MAX
            && (entry & OBJ_KEY_ID_MASK) as usize == i
        {
            *word = obj_id | OBJ_KEY_PRIMARY_BIT;
        }
    }
    for &word in out.iter() {
        let obj_id = word & OBJ_KEY_ID_MASK;
        if obj_id != OBJECT_ID_NONE
            && let Some(entry) = primary_slot_scratch.get_mut(obj_id as usize)
        {
            *entry = u32::MAX;
        }
    }
}

/// Formats a concise, human-readable label for a picked CSG slot from its P42 provenance and
/// scene hierarchy without exposing street addresses.
/// Classifies whether a picked CSG target can be interactively transformed by the 3D gizmo,
/// returning an explicit read-only reason for simulation-driven or unbounded scene geometry.
fn classify_csg_transformability(
    scene: &SceneBuilt,
    gpu_inst: &GpuInstance,
    target: csg_scene::TransformTarget,
    osm: Option<crate::pick::OsmProvenance>,
) -> crate::gizmo_host::Transformability {
    use crate::gizmo_host::Transformability;

    if (gpu_inst.flags & csg_scene::inst_flags::CROWD_BONE) != 0 {
        return Transformability::ReadOnly("Crowd actor is simulation-driven");
    }
    if let Some(comp) = scene.world.library.compounds.get(gpu_inst.compound_id as usize)
        && (comp.flags & csg_core::abi::compound_flags::UNBOUNDED) != 0
    {
        return Transformability::ReadOnly("Infinite ground plane");
    }
    if let csg_scene::TransformTarget::Object(oid) = target
        && let Some(obj) = scene.world.objects().get(oid as usize)
    {
        match obj.pivot_source {
            csg_scene::ObjectPivotSource::CrowdActor { .. } => {
                return Transformability::ReadOnly("Crowd actor is simulation-driven");
            }
            csg_scene::ObjectPivotSource::TrafficVehicle { .. } => {
                return Transformability::ReadOnly("Traffic vehicle is simulation-driven");
            }
            csg_scene::ObjectPivotSource::Static | csg_scene::ObjectPivotSource::DynamicInstance(_) => {}
        }
    }
    if let Some(prov) = osm {
        match prov.source {
            OsmFeatureClass::DynamicActor => {
                return Transformability::ReadOnly("Crowd actor is simulation-driven");
            }
            OsmFeatureClass::DynamicVehicle => {
                return Transformability::ReadOnly("Traffic vehicle is simulation-driven");
            }
            OsmFeatureClass::DynamicRig => {
                return Transformability::ReadOnly("Animated rail rig");
            }
            _ => {}
        }
    }
    Transformability::Editable
}

fn format_picked_csg_name(
    scene: &SceneBuilt,
    src: PackedInstanceSource,
    osm: Option<crate::pick::OsmProvenance>,
    key: u32,
) -> String {
    if let Some(dyn_idx) = src.dynamic_index()
        && let Some(actor) =
            find_crowd_actor_for_inst(&scene.world, &scene.crowd, encode_dynamic_inst_id(dyn_idx))
    {
        return crowd_actor_display_name(&scene.crowd, actor);
    }
    let asm_name = packed_source_instance(&scene.world, src)
        .and_then(|inst| scene.world.assembly(inst.assembly_id))
        .map(|asm| asm.name.as_str())
        .filter(|name| !name.is_empty());
    if let Some(prov) = osm {
        match prov.source {
            OsmFeatureClass::Unknown => {
                if let Some(name) = asm_name {
                    return name.to_string();
                }
            }
            OsmFeatureClass::Procedural | OsmFeatureClass::Override => {
                if let Some(name) = asm_name {
                    return name.to_string();
                }
                let kn = kind_name(prov.source, prov.kind);
                return if kn == prov.source.label() {
                    kn.to_string()
                } else {
                    format!("{} ({kn})", prov.source.label())
                };
            }
            source => {
                let kn = kind_name(source, prov.kind);
                return if kn == source.label() {
                    kn.to_string()
                } else {
                    format!("{} ({kn})", source.label())
                };
            }
        }
    }
    asm_name
        .map(str::to_string)
        .unwrap_or_else(|| format!("Object #{key:#010x}"))
}

/// Metres a world bound is padded by when testing whether it contains a GPU pick point.
const PICK_POINT_PAD_M: f32 = 0.05;

/// The scene instance a GPU pick resolved to ([`CsgGpuHost::resolve_pick`]).
#[derive(Clone, Debug)]
struct PickTarget {
    /// Encoded possessable instance id (`DYNAMIC_INST_BIT` for moving instances).
    inst_id: u32,
    /// Assembly or crowd actor display name.
    name: String,
    /// Explicit camera mounts (empty: the default orbit mount is synthesised on possession).
    mounts: Vec<csg_scene::CameraMount>,
}

/// Human-readable display label matching `csg_scene::list_possess_targets_with_crowd`.
fn crowd_actor_display_name(crowd: &CrowdSim, actor_idx: usize) -> String {
    let prefix = match crowd.descs.get(actor_idx).map(|d| d.archetype_id) {
        Some(x) if x == ArchetypeKind::HumanHero as u32 => "sdg_mannequin",
        Some(x) if x == ArchetypeKind::HumanSculpted as u32 => "human_sculpted",
        Some(x) if x == ArchetypeKind::HumanCrowd as u32 => "pedestrian",
        Some(x) if x == ArchetypeKind::RoadSignStickman as u32 => "road_sign_stickman",
        Some(x) if x == ArchetypeKind::Quadruped as u32 => "quadruped_dog",
        Some(x) if x == ArchetypeKind::QuadrupedSculpted as u32 => "quadruped_sculpted",
        _ => "crowd_actor",
    };
    format!("{prefix}_{actor_idx}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Inspector's 4-archetype crowd showcase variant (its index moves when csg-rs adds kits).
    const SHOWCASE_VARIANT: u32 = csg_scenes::ACTOR_SHOWCASE_VARIANT_IDX as u32;

    #[test]
    fn scene_registry_exposes_all_scenes_and_variants() {
        let descs = default_scene_descriptors();
        let ids: Vec<&str> = descs.iter().map(|d| d.id).collect();
        // The scenes nv-demo relies on must be present in canonical simple -> complex order.
        for id in [
            "csg_basics",
            "inspector",
            "proving_ground_marina",
            "proving_ground_soma",
            "gundo",
            "gundo_osm",
            "marina",
            "sf_house_of_ai",
        ] {
            assert!(ids.contains(&id), "{id} missing from {ids:?}");
        }
        for pair in descs.windows(2) {
            assert!(
                pair[0].category <= pair[1].category,
                "scene registry category order regression: {} ({:?}) before {} ({:?})",
                pair[0].id,
                pair[0].category,
                pair[1].id,
                pair[1].category
            );
        }
        let inspector = descs.iter().find(|d| d.id == "inspector").expect("inspector");
        assert!(inspector.variant_labels.len() >= 45);
    }

    #[test]
    fn sanitized_compound_aabb_handles_thin_unbounded_and_nan() {
        let thin = GpuCompound {
            aabb_min: [0.0, 0.0, 0.0],
            aabb_max: [10.0, 0.0, 10.0],
            ..Default::default()
        };
        let a = sanitized_compound_aabb(&thin);
        assert!(a.min[1] < 0.0 && a.max[1] > 0.0);

        let unbounded = GpuCompound {
            flags: compound_flags::UNBOUNDED,
            aabb_min: [f32::NEG_INFINITY; 3],
            aabb_max: [f32::INFINITY; 3],
            ..Default::default()
        };
        let u = sanitized_compound_aabb(&unbounded);
        assert_eq!(u.min, [-UNBOUNDED_COMPOUND_HALF_EXTENT_M; 3]);
        assert_eq!(u.max, [UNBOUNDED_COMPOUND_HALF_EXTENT_M; 3]);
        // An unbounded ground must still cover a camera at the far end of the packing view from
        // a compound origin 1 km away (the old box ended at 1000 m).
        assert!(u.max[0] > 1000.0 + CSG_VIEW_FAR_M);

        let broken = GpuCompound {
            aabb_min: [f32::NAN, 5.0, 0.0],
            aabb_max: [1.0, 2.0, 3.0],
            ..Default::default()
        };
        let b = sanitized_compound_aabb(&broken);
        assert!(b.min.iter().all(|v| v.is_finite()));
        assert!(b.max.iter().all(|v| v.is_finite()));
        for i in 0..3 {
            assert!(b.min[i] < b.max[i]);
        }
    }

    #[test]
    fn all_city_scenes_pack_and_step_traffic_without_heap_churn() {
        let reg = csg_scenes::default_scene_registry();
        for scene_id in ["gundo", "gundo_osm", "marina", "sf_house_of_ai"] {
            let module = reg.get(scene_id).expect("scene registered");
            let mut built = module.build(&SceneBuildConfig::default()).expect("scene builds");
            assert!(
                built.world.total_instance_count() >= 100,
                "{scene_id}: expected rich instance count"
            );
            assert!(
                built.world.library.compounds.len() <= csg_scene::gas_ledger::MAX_GPU_COMPOUNDS,
                "{scene_id}: exceeded the {} GPU compound limit ({})",
                csg_scene::gas_ledger::MAX_GPU_COMPOUNDS,
                built.world.library.compounds.len()
            );
            assert!(!built.viewpoints.is_empty(), "{scene_id}: missing viewpoints");
            assert!(!built.rails.is_empty(), "{scene_id}: missing rails");

            let mut packed = PackedGpuScene::with_capacity(
                built.world.total_instance_count() * 2,
                built.world.library.compounds.len(),
            );
            let vp = &built.viewpoints[0];
            let cam = CameraView::omnidirectional(vp.eye, 1500.0, 1.0, 720.0);
            built.world.pack_visible(&cam, &mut packed);
            let cap_before = packed.instances.capacity();
            assert!(!packed.is_empty(), "{scene_id}: packed empty");

            for step in 1..=5 {
                module.step_dynamic(&mut built.world, &built.traffic, step as f32 * 0.1);
                built.world.pack_visible(&cam, &mut packed);
                assert_eq!(
                    packed.instances.capacity(),
                    cap_before,
                    "{scene_id}: steady-state heap realloc"
                );
            }
        }
    }

    #[test]
    fn sbt_routing_splits_single_prim_and_rpn_compounds() {
        // Production routing (`CompoundGasPlan::sbt_offset`), not a test-only copy of it.
        assert_eq!(
            CompoundGasPlan::SinglePrim { prim_idx: 3 }.sbt_offset(),
            CSG_SBT_PRIM_OFFSET
        );
        assert_eq!(
            CompoundGasPlan::MultiAabbUnion {
                first_prim: 0,
                count: 2
            }
            .sbt_offset(),
            CSG_SBT_PRIM_OFFSET
        );
        assert_eq!(CompoundGasPlan::SmoothSdf.sbt_offset(), CSG_SBT_SDF_OFFSET);
        assert_eq!(CSG_SBT_SDF_OFFSET, 14);
        assert_eq!(
            CompoundGasPlan::RoadTileSubPatches {
                prim_idx: 0,
                grid_nx: 16,
                grid_nz: 16,
                patch_shift: ROAD_PATCH_SHIFT_8,
                patch_cols: 2,
                patch_rows: 2,
            }
            .sbt_offset(),
            CSG_SBT_ROAD_OFFSET
        );
        assert_eq!(CSG_SBT_ROAD_OFFSET, 16);
        assert_eq!(CompoundGasPlan::GeneralRpn.sbt_offset(), CSG_SBT_OFFSET);
    }

    #[test]
    fn optix_slots_stay_aligned_when_a_compound_has_no_gas() {
        assert_eq!(optix_slot_gas(3, 5), Some((3, true)));
        // Missing GAS: invisible placeholder keeps `packed slot == OptiX slot` for the scatter.
        assert_eq!(optix_slot_gas(7, 5), Some((0, false)));
        assert_eq!(optix_slot_gas(0, 0), None);
    }

    #[test]
    fn out_of_range_scene_index_is_rejected_not_clamped() {
        assert_eq!(registry_index_for_scene(1, 5), Ok(0));
        assert_eq!(registry_index_for_scene(5, 5), Ok(4));
        assert!(registry_index_for_scene(6, 5).is_err());
        assert!(registry_index_for_scene(9, 5).is_err());
        assert!(registry_index_for_scene(0, 5).is_err());
        assert!(registry_index_for_scene(1, 0).is_err());
    }

    #[test]
    fn dynamic_prefix_packer_drops_lod_history_when_lod_is_disabled() {
        let reg = csg_scenes::default_scene_registry();
        let module = reg.get("gundo_osm").expect("gundo_osm registered");
        let built = module.build(&SceneBuildConfig::default()).expect("scene builds");
        let vp = built.viewpoints[0].clone();
        let fwd = (vp.target - vp.eye).norm();
        let view = CameraView::perspective(
            vp.eye,
            fwd,
            Vec3::Y,
            (vp.vfov_deg.to_radians() * 1.35).clamp(0.15, 2.7),
            16.0 / 9.0,
            [0.05, CSG_VIEW_FAR_M],
            720.0,
        )
        .with_lod_config(LodConfig {
            enabled: false,
            ..LodConfig::default()
        });
        let mut lods = vec![0u8; built.world.dynamic_instance_count()];
        let mut insts = Vec::new();
        let mut prev = Vec::new();
        pack_dynamic_prefix_only(&built.world, &view, false, &mut lods, &mut insts, &mut prev);
        assert!(!insts.is_empty(), "the viewpoint must see dynamic instances");
        assert!(
            lods.contains(&PREV_LOD_NONE),
            "emitted instances must reset their LOD history like upstream emit_assembly_instance"
        );
    }

    #[test]
    fn traffic_clock_alone_does_not_schedule_an_instance_upload() {
        let mut host = CsgGpuHost::new();
        let gundo_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "gundo")
            .expect("gundo registered");
        let module = host
            .registry
            .get_by_index(gundo_idx)
            .expect("gundo module");
        let built = module.build(&SceneBuildConfig::default()).expect("scene builds");
        let vp = built.viewpoints[0].clone();
        let fwd = (vp.target - vp.eye).norm();
        let key = CsgSceneKey {
            scene_idx: (gundo_idx + 1) as u32,
            variant_idx: 0,
            seed: 2026,
            road_mode: 2,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        host.scene_key = key;
        host.active_reg_idx = Some(gundo_idx);
        host.scene = Some(built);
        assert!(host.has_traffic());
        let cam = CsgCameraParams {
            eye: [vp.eye.x, vp.eye.y, vp.eye.z],
            fwd: [fwd.x, fwd.y, fwd.z],
            up: [0.0, 1.0, 0.0],
            viewport_w: 1280,
            viewport_h: 720,
            vfov_rad: vp.vfov_deg.to_radians(),
            lod_config: LodConfig::default(),
            omnidirectional: false,
        };
        host.last_pack_cam = cam.eye;
        host.last_pack_fwd = cam.fwd;
        host.last_pack_cam_params = Some(cam);
        host.last_pack_lod_key = Some(LodConfigKey::from_config(cam.lod_config));
        host.ias_dirty = false;
        host.traffic_dirty = false;

        // Traffic toggled off while the crowd advances the shared clock: `step_dynamic` skips
        // traffic, so nothing schedules an upload (the old predicate compared the clock bits and
        // `sync` then stepped the vehicles anyway).
        assert!(!host.step_dynamic(0.0, 4.25, cam.eye, CrowdLodParams::default(), false, false));
        assert!(!host.will_upload_instances(key, cam, false));
        // A real traffic step does.
        assert!(host.step_dynamic(0.0, 4.5, cam.eye, CrowdLodParams::default(), false, true));
        assert!(host.will_upload_instances(key, cam, false));
    }

    #[test]
    fn perspective_frustum_culling_prunes_offscreen_city_micro_instances() {
        let reg = csg_scenes::default_scene_registry();
        let module = reg.get("sf_house_of_ai").expect("sf_house_of_ai");
        let mut built = module.build(&SceneBuildConfig::default()).expect("scene builds");
        let vp = &built.viewpoints[0];
        let fwd = (vp.target - vp.eye).norm();
        let cam_persp = CameraView::perspective(
            vp.eye,
            fwd,
            Vec3::Y,
            (vp.vfov_deg.to_radians() * 1.28).clamp(0.15, 2.7),
            16.0 / 9.0,
            [0.05, 1500.0],
            720.0,
        );
        let mut packed = PackedGpuScene::with_capacity(
            built.world.total_instance_count() * 2,
            built.world.library.compounds.len(),
        );
        built.world.pack_visible(&cam_persp, &mut packed);
        assert!(!packed.is_empty(), "visible frustum must contain geometry");
        assert!(
            packed.stats.culled_instances > 0,
            "perspective frustum + small-detail culling must prune off-screen/far micro-instances"
        );
        assert!(
            packed.stats.single_prim_instances > 0,
            "city scenes must route single-prim instances to the lean SBT 10 hit group"
        );
    }

    #[test]
    fn crowd_step_dynamic_respects_freeze_pose_and_exports_sdg_json() {
        let mut host = CsgGpuHost::new();
        let inspector_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "inspector")
            .expect("inspector registered");
        let module = host
            .registry
            .get_by_index(inspector_idx)
            .expect("inspector module");
        let cfg = SceneBuildConfig {
            variant_idx: SHOWCASE_VARIANT, // 6-archetype actor crowd showcase
            ..SceneBuildConfig::default()
        };
        let mut built = module.build(&cfg).expect("scene builds");
        assert_eq!(built.crowd.actor_count(), 6, "6-archetype showcase has 6 actors");
        built.reset_crowd_motion_history();
        let vp = built.viewpoints[0].clone();
        let cam_eye = [vp.eye.x, vp.eye.y, vp.eye.z];

        host.scene_key = CsgSceneKey {
            scene_idx: (inspector_idx + 1) as u32,
            variant_idx: SHOWCASE_VARIANT,
            seed: 1,
            road_mode: 2,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        host.active_reg_idx = Some(inspector_idx);
        host.scene = Some(built);

        assert!(host.has_crowd());
        // Freeze Pose must prevent crowd stepping and set FREEZE_POSE flag.
        assert!(!host.step_dynamic(
            0.05,
            0.05,
            cam_eye,
            CrowdLodParams::default(),
            true,
            true
        ));
        assert!(host.crowd_frozen);

        // Unfreezing steps the crowd and populates motion_prev_xforms.
        assert!(host.step_dynamic(
            0.05,
            0.10,
            cam_eye,
            CrowdLodParams::default(),
            false,
            true
        ));
        assert!(!host.crowd_frozen);
        assert!(host.step_dynamic(
            0.05,
            0.15,
            cam_eye,
            CrowdLodParams::default(),
            false,
            true
        ));

        let fwd = (vp.target - vp.eye).norm();
        let right = fwd.cross(Vec3::Y).norm();
        let up = right.cross(fwd).norm();
        let cam_frame = CameraFrame {
            eye: cam_eye,
            fwd: [fwd.x, fwd.y, fwd.z],
            right: [right.x, right.y, right.z],
            up: [up.x, up.y, up.z],
            tan_half_fov: (0.5 * vp.vfov_deg.to_radians()).tan(),
        };
        let cam_view = CameraView::perspective(
            vp.eye,
            fwd,
            up,
            vp.vfov_deg.to_radians(),
            16.0 / 9.0,
            [0.05, 500.0],
            720.0,
        );
        host.scene
            .as_mut()
            .expect("scene")
            .world
            .pack_visible(&cam_view, &mut host.packed);
        assert_eq!(
            host.packed.instances_slice().len(),
            host.packed.motion_prev_xforms_slice().len(),
            "motion_prev_xforms must align 1:1 with visible instances"
        );
        assert!(
            host.packed
                .instances_slice()
                .iter()
                .any(|inst| (inst.flags & inst_flags::MOTION_BLUR) != 0),
            "stepped crowd bones must emit MOTION_BLUR flags for object optical flow"
        );

        let out_path = std::env::temp_dir().join("nv_demo_sdg_export_test.json");
        let sdg_cam =
            CsgGpuHost::build_sdg_camera(&cam_frame, CameraProjection::Pinhole, 1280, 720);
        let count = host
            .export_sdg_json(&out_path, sdg_cam, 7, 0.15)
            .expect("SDG JSON export");
        assert_eq!(count, 6, "all 6 showcase actors must be exported");
        let raw = std::fs::read_to_string(&out_path).expect("read exported SDG JSON");
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON");
        assert_eq!(parsed["scene_id"], "inspector");
        assert_eq!(parsed["actors"].as_array().map(Vec::len), Some(6));
        let _ = std::fs::remove_file(&out_path);

        // Transitioning freeze_pose false -> true must snap prev_xform = xform for all dynamic
        // instances and mark traffic_dirty so Motion AOV emits zero stale object optical flow.
        host.traffic_dirty = false;
        assert!(!host.step_dynamic(
            0.05,
            0.20,
            cam_eye,
            CrowdLodParams::default(),
            true,
            true
        ));
        assert!(host.crowd_frozen);
        assert!(
            host.traffic_dirty,
            "freeze_pose false -> true transition must schedule zero-motion upload"
        );
        host.scene
            .as_mut()
            .expect("scene")
            .world
            .pack_visible(&cam_view, &mut host.packed);
        for (inst, prev) in host
            .packed
            .instances_slice()
            .iter()
            .zip(host.packed.motion_prev_xforms_slice())
        {
            if (inst.flags & inst_flags::DYNAMIC) != 0 {
                assert_eq!(
                    inst.xform, *prev,
                    "frozen dynamic instance must have zero object optical flow (prev_xform == xform)"
                );
            }
        }
    }

    #[test]
    fn soa_city_traffic_detected_and_stepped_by_host() {
        let mut host = CsgGpuHost::new();
        let osm_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "gundo_osm")
            .expect("gundo_osm registered");
        let module = host
            .registry
            .get_by_index(osm_idx)
            .expect("gundo_osm module");
        let built = module.build(&SceneBuildConfig::default()).expect("scene builds");
        assert!(
            built.traffic.vehicle_count() > 0,
            "gundo_osm must exercise the SoA city traffic (vehicle_count > 0)"
        );
        let vp = built.viewpoints[0].clone();
        let cam_eye = [vp.eye.x, vp.eye.y, vp.eye.z];

        host.scene_key = CsgSceneKey {
            scene_idx: (osm_idx + 1) as u32,
            variant_idx: 0,
            seed: 1,
            road_mode: 2,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        host.active_reg_idx = Some(osm_idx);
        host.scene = Some(built);

        assert!(
            host.has_traffic(),
            "has_traffic() must detect SoA traffic even when legacy actors vec is empty"
        );
        let before: Vec<[f32; 12]> = host
            .scene
            .as_ref()
            .expect("scene")
            .world
            .dynamic_instances()
            .iter()
            .map(|i| i.xform.0)
            .collect();
        assert!(
            host.step_dynamic(0.0, 1.5, cam_eye, CrowdLodParams::default(), false, true),
            "step_dynamic must advance SoA city traffic"
        );
        let moved_any = host
            .scene
            .as_ref()
            .expect("scene")
            .world
            .dynamic_instances()
            .iter()
            .zip(&before)
            .any(|(inst, prev)| inst.xform.0 != *prev);
        assert!(moved_any, "SoA city traffic vehicles must move after step_dynamic");
    }

    #[test]
    fn ctrl_click_pick_possess_on_gundo_osm_moving_car_never_goes_underground() {
        let mut host = CsgGpuHost::new();
        let osm_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "gundo_osm")
            .expect("gundo_osm registered");
        let module = host
            .registry
            .get_by_index(osm_idx)
            .expect("gundo_osm module");
        let built = module.build(&SceneBuildConfig {
            road_mode: csg_scene::RoadMode::FRepTile,
            ..SceneBuildConfig::default()
        })
        .expect("scene builds");
        let vp = built.viewpoints[0].clone();
        host.scene_key = CsgSceneKey {
            scene_idx: (osm_idx + 1) as u32,
            variant_idx: 0,
            seed: 1,
            road_mode: 3,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        host.active_reg_idx = Some(osm_idx);
        host.scene = Some(built);

        // Advance SoA traffic so vehicles are actively moving at bluff elevation (~30-45 m).
        assert!(host.step_dynamic(
            0.05,
            1.5,
            [vp.eye.x, vp.eye.y, vp.eye.z],
            CrowdLodParams::default(),
            false,
            true
        ));

        let car_sample = {
            let scene = host.scene.as_ref().expect("scene");
            scene
                .world
                .dynamic_instances()
                .iter()
                .find_map(|inst| {
                    if !inst.is_visible() {
                        return None;
                    }
                    let asm = scene.world.assembly(inst.assembly_id)?;
                    if !asm.camera_mounts.is_empty() && inst.xform.0[7] > 20.0 {
                        Some((asm.name.clone(), inst.xform, asm.local_aabb, inst.user_id))
                    } else {
                        None
                    }
                })
                .expect("expected moving car at bluff elevation y > 20 m in gundo_osm")
        };
        let (car_name, car_xform, car_aabb, car_key) = car_sample;
        let car_pos = [car_xform.0[3], car_xform.0[7], car_xform.0[11]];
        let car_y = car_pos[1];
        // What the GPU pick record reports for a click on the car: its instance key (user id)
        // and a world point on it (the top centre of its bounds).
        let top = car_xform.xform_pt(Vec3::new(
            car_aabb.center().x,
            car_aabb.max.y,
            car_aabb.center().z,
        ));
        let info = host
            .possess_pick(car_key, [top.x, top.y, top.z])
            .expect("Ctrl+Click on moving car must pick the car");
        let pose = host
            .resolve_active_possess(0.0, 0.0, true)
            .expect("resolve possessed car pose");
        eprintln!(
            "target_car={car_name} car_y={car_y:.2} picked={} is_dyn={} mount0={} pose_eye=({:.2}, {:.2}, {:.2})",
            info.assembly_name,
            info.is_dynamic,
            info.mounts.first().map_or("none", |m| m.label.as_str()),
            pose.eye.x,
            pose.eye.y,
            pose.eye.z
        );
        assert!(info.is_dynamic, "picked instance must be dynamic, got {}", info.assembly_name);
        assert!(
            pose.eye.y >= car_y + 0.5 && pose.eye.y <= car_y + 6.0,
            "possessed camera eye.y={:.2} must be within [{:.2}, {:.2}] for {car_name}, never underground!",
            pose.eye.y,
            car_y + 0.5,
            car_y + 6.0
        );
    }

    #[test]
    fn crowd_possess_poke_and_stress_work_on_inspector_109() {
        let mut host = CsgGpuHost::new();
        let insp_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "inspector")
            .expect("inspector registered");
        let module = host.registry.get_by_index(insp_idx).expect("inspector module");
        let built = module.build(&SceneBuildConfig {
            variant_idx: SHOWCASE_VARIANT,
            ..SceneBuildConfig::default()
        })
        .expect("scene builds");
        assert_eq!(built.crowd.actor_count(), 6);
        let initial_compounds = built.world.library.compounds.len();

        host.scene_key = CsgSceneKey {
            scene_idx: (insp_idx + 1) as u32,
            variant_idx: SHOWCASE_VARIANT,
            seed: 2026,
            road_mode: 2,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        host.active_reg_idx = Some(insp_idx);
        host.scene = Some(built);

        // Step crowd once and verify bone_slot_map matches every visible bone exactly.
        assert!(host.step_dynamic(
            1.0 / 60.0,
            0.1,
            [0.0, 2.0, -8.0],
            CrowdLodParams::default(),
            false,
            false
        ));
        {
            let scene = host.scene.as_mut().expect("scene");
            scene.world.pack_all(Vec3::new(0.0, 2.0, -8.0), &mut host.packed);
        }
        let mut slot_map = Vec::new();
        host.fill_crowd_bone_slot_map(&mut slot_map);
        let crowd = host.active_crowd().expect("crowd");
        assert_eq!(slot_map.len(), crowd.bone_count());
        let mapped_visible = slot_map.iter().filter(|&&s| s != u32::MAX).count();
        assert!(
            mapped_visible >= 40,
            "expected >=40 visible bones mapped in the Inspector crowd showcase, got {mapped_visible}"
        );

        // Possess cycling finds all 4 crowd actors with eye_pov + over_shoulder mounts.
        let first = host
            .possess_next_vehicle()
            .expect("possess_next_vehicle must include crowd actors");
        assert!(host.is_possessing_crowd());
        assert_eq!(first.mounts.len(), 2);
        let pov = host
            .resolve_active_possess(0.0, 0.0, true)
            .expect("eye_pov pose");
        assert!(pov.eye.y > 0.2 && pov.eye.y < 2.5);
        let _ = host.set_possess_mount(1).expect("over_shoulder mount");
        let os = host
            .resolve_active_possess(0.0, 0.0, true)
            .expect("over_shoulder pose");
        assert!((os.eye - pov.eye).len() > 0.5);

        // Poke nearest actor sets MASK_IMPULSE on at least one actor.
        let msg = host
            .poke_crowd([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], 2.0, false)
            .expect("poke_crowd");
        assert!(msg.contains("Poked crowd actor"));
        assert!(
            host.active_crowd()
                .expect("crowd")
                .intents
                .iter()
                .any(|it| (it.flags & csg_actors::intent_flags::MASK_IMPULSE) != 0)
        );

        // Stress spawn grows cleanly reusing the existing 8-GAS bank (0 extra compounds).
        let scene = host.active_scene_mut().expect("scene");
        let added = scene
            .spawn_crowd_stress(64, Vec3::ZERO)
            .expect("spawn_crowd_stress 64");
        assert_eq!(added, 58);
        assert_eq!(scene.crowd.actor_count(), 64);
        assert_eq!(
            scene.world.library.compounds.len(),
            initial_compounds,
            "reusing existing 8-GAS ActorGasBank must add 0 compounds"
        );
    }

    #[test]
    fn poke_target_prefers_crosshair_actor_over_closer_offscreen_actor_and_skips_possessed_and_culled() {
        let mk_state = |x: f32, y: f32, z: f32| csg_actors::ActorStatePod {
            pos_yaw: [x, y, z, 0.0],
            ..csg_actors::ActorStatePod::default()
        };
        let states = [
            // #0: 2.0 m away, ~70 deg off-axis (off-screen side pedestrian; dot ≈ 0.34).
            mk_state(1.88, 0.9, 0.68),
            // #1: 5.0 m straight ahead dead center in crosshair (dot = 1.0).
            mk_state(0.0, 0.9, 5.0),
            // #2: 1.5 m straight ahead (possessed actor — must be excluded when exclude_actor=Some(2)).
            mk_state(0.0, 0.9, 1.5),
            // #3: 250 m straight ahead (beyond cull_dist_m = 180 m — must be skipped).
            mk_state(0.0, 0.9, 250.0),
        ];

        // With actor #2 possessed, crosshair actor #1 MUST win over closer off-screen actor #0.
        let picked = select_poke_target(&states, [0.0, 0.9, 0.0], [0.0, 0.0, 1.0], 180.0, Some(2));
        assert_eq!(
            picked.map(|(i, _)| i),
            Some(1),
            "actor dead-center in view must beat closer 70-deg off-screen actor"
        );

        // If only culled actor #3 is ahead (within 100 m cull), outer cone #0 is picked instead of culled #3.
        let picked_culled =
            select_poke_target(&[states[0], states[3]], [0.0, 0.9, 0.0], [0.0, 0.0, 1.0], 100.0, None);
        assert_eq!(
            picked_culled.map(|(i, _)| i),
            Some(0),
            "culled actor beyond cull_dist_m must never steal poke from visible actor"
        );
    }

    #[test]
    fn pack_compound_batch_aabbs_packs_single_multi_and_rpn_contiguously() {
        let mut lib = CompiledLibrary::new();
        let single_node = csg_core::CsgNode::box3(
            [1.0, 1.0, 1.0],
            csg_core::MaterialId(1),
            csg_core::semantic::BUILDING,
        );
        let _ = lib
            .compile_single(&single_node, csg_core::OptimizeConfig::default(), 0)
            .expect("single");

        let union_node = csg_core::CsgNode::box3(
            [1.0, 1.0, 1.0],
            csg_core::MaterialId(1),
            csg_core::semantic::BUILDING,
        )
        .union(
            csg_core::CsgNode::sphere(
                0.5,
                csg_core::MaterialId(2),
                csg_core::semantic::BUILDING,
            )
            .translated(5.0, 0.0, 0.0),
        );
        let _ = lib
            .compile_single(&union_node, csg_core::OptimizeConfig::default(), 0)
            .expect("pure union");

        let diff_node = csg_core::CsgNode::box3(
            [2.0, 2.0, 2.0],
            csg_core::MaterialId(1),
            csg_core::semantic::BUILDING,
        )
        .subtract(csg_core::CsgNode::sphere(
            1.0,
            csg_core::MaterialId(1),
            csg_core::semantic::BUILDING,
        ));
        let _ = lib
            .compile_single(&diff_node, csg_core::OptimizeConfig::default(), 0)
            .expect("rpn difference");

        let mut aabbs = Vec::new();
        let entries = pack_compound_batch_aabbs(&lib, &lib.compounds, 0, None, &mut aabbs);
        assert_eq!(entries.len(), 3);
        // Entry 0: SinglePrim -> 1 box at offset 0, SBT 10.
        assert_eq!(entries[0].aabb_offset, 0);
        assert_eq!(entries[0].aabb_count, 1);
        assert_eq!(entries[0].sbt_offset, CSG_SBT_PRIM_OFFSET);
        // Entry 1: MultiAabbUnion -> 2 boxes at offset 1, SBT 10.
        assert_eq!(entries[1].aabb_offset, 1);
        assert_eq!(entries[1].aabb_count, 2);
        assert_eq!(entries[1].sbt_offset, CSG_SBT_PRIM_OFFSET);
        // Entry 2: GeneralRpn -> 1 box at offset 3, SBT 8.
        assert_eq!(entries[2].aabb_offset, 3);
        assert_eq!(entries[2].aabb_count, 1);
        assert_eq!(entries[2].sbt_offset, CSG_SBT_OFFSET);
        assert_eq!(aabbs.len(), 4);
    }

    #[test]
    fn csg_gas_build_opts_disables_compaction_and_multi_aabb_plans_unions() {
        let opts = csg_gas_build_opts();
        assert!(!opts.compact, "CSG compound GAS builds must disable synchronous compaction");
        assert!(opts.prefer_fast_trace);

        let mut lib = CompiledLibrary::new();
        let single_node = csg_core::CsgNode::box3(
            [1.0, 1.0, 1.0],
            csg_core::MaterialId(1),
            csg_core::semantic::BUILDING,
        );
        let single_id = lib
            .compile_single(&single_node, csg_core::OptimizeConfig::default(), 0)
            .expect("single");
        assert!(matches!(
            compound_gas_plan(&lib, &lib.compounds[single_id.0 as usize]),
            CompoundGasPlan::SinglePrim { .. }
        ));

        // Box + sphere + cylinder at lateral offset `dx`: separated parts for `dx = 5`
        // (`PURE_UNION`), overlapping parts for `dx = 0.5` (`FIRST_HIT_UNION`).
        let three_parts = |dx: f32| {
            csg_core::CsgNode::box3(
                [1.0, 1.0, 1.0],
                csg_core::MaterialId(1),
                csg_core::semantic::BUILDING,
            )
            .union(
                csg_core::CsgNode::sphere(
                    0.75,
                    csg_core::MaterialId(2),
                    csg_core::semantic::BUILDING,
                )
                .translated(dx, 0.0, 0.0),
            )
            .union(
                csg_core::CsgNode::cylinder(
                    0.4,
                    1.2,
                    csg_core::MaterialId(3),
                    csg_core::semantic::BUILDING,
                )
                .translated(-dx, 0.2, 0.0),
            )
        };
        let union_id = lib
            .compile_single(&three_parts(5.0), csg_core::OptimizeConfig::default(), 0)
            .expect("pure union");
        let union_flags = lib.compounds[union_id.0 as usize].flags;
        assert_ne!(union_flags & compound_flags::PURE_UNION, 0, "flags {union_flags:#x}");
        let plan = compound_gas_plan(&lib, &lib.compounds[union_id.0 as usize]);
        assert!(
            matches!(plan, CompoundGasPlan::MultiAabbUnion { count: 3, .. }),
            "expected MultiAabbUnion with 3 prims, got {plan:?}"
        );
        assert_eq!(plan.sbt_offset(), CSG_SBT_PRIM_OFFSET);

        // Overlapping parts (`FIRST_HIT_UNION`) also go on the multi-AABB GAS, on their own hit
        // group whose per-part entry `csg_union_part_hit` hides internal faces (csg-rs `6e84ff6`).
        let overlap_id = lib
            .compile_single(&three_parts(0.5), csg_core::OptimizeConfig::default(), 0)
            .expect("overlapping union");
        let overlap_flags = lib.compounds[overlap_id.0 as usize].flags;
        assert_ne!(
            overlap_flags & compound_flags::FIRST_HIT_UNION,
            0,
            "flags {overlap_flags:#x}"
        );
        assert_eq!(overlap_flags & compound_flags::PURE_UNION, 0, "flags {overlap_flags:#x}");
        let overlap_plan = compound_gas_plan(&lib, &lib.compounds[overlap_id.0 as usize]);
        assert!(
            matches!(overlap_plan, CompoundGasPlan::FirstHitUnion { count: 3, .. }),
            "expected FirstHitUnion with 3 prims, got {overlap_plan:?}"
        );
        assert_eq!(overlap_plan.sbt_offset(), CSG_SBT_UNION_OFFSET);

        let sub_node = single_node.subtract(
            csg_core::CsgNode::sphere(0.5, csg_core::MaterialId(2), csg_core::semantic::WINDOW)
                .translated(0.0, 0.0, 0.8),
        );
        let sub_id = lib
            .compile_single(&sub_node, csg_core::OptimizeConfig::default(), 0)
            .expect("subtract");
        let sub_plan = compound_gas_plan(&lib, &lib.compounds[sub_id.0 as usize]);
        assert_eq!(sub_plan, CompoundGasPlan::GeneralRpn);
        assert_eq!(sub_plan.sbt_offset(), CSG_SBT_OFFSET);

        // Smooth-Boolean compound (`HAS_SMOOTH_BOOL`) routes to strict-FP32 SDF hit group (SBT 14)
        // with a single compound AABB GAS (`primitive_offset = 0`).
        let smooth_node = csg_core::CsgNode::sphere(
            0.8,
            csg_core::MaterialId(1),
            csg_core::semantic::BUILDING,
        )
        .smooth_union(
            csg_core::CsgNode::box3(
                [0.6, 0.6, 0.6],
                csg_core::MaterialId(2),
                csg_core::semantic::BUILDING,
            )
            .translated(0.5, 0.0, 0.0),
            0.25,
        );
        let smooth_id = lib
            .compile_single(&smooth_node, csg_core::OptimizeConfig::default(), 0)
            .expect("smooth union");
        let smooth_comp = &lib.compounds[smooth_id.0 as usize];
        assert_ne!(
            smooth_comp.flags & compound_flags::HAS_SMOOTH_BOOL,
            0,
            "smooth union must set HAS_SMOOTH_BOOL (flags {:#x})",
            smooth_comp.flags
        );
        let smooth_plan = compound_gas_plan(&lib, smooth_comp);
        assert_eq!(smooth_plan, CompoundGasPlan::SmoothSdf);
        assert_eq!(smooth_plan.sbt_offset(), CSG_SBT_SDF_OFFSET);
        let mut smooth_aabbs = Vec::new();
        let smooth_entries =
            pack_compound_batch_aabbs(&lib, &[*smooth_comp], 0, None, &mut smooth_aabbs);
        assert_eq!(smooth_entries.len(), 1);
        assert_eq!(smooth_entries[0].aabb_count, 1);
        assert_eq!(smooth_entries[0].primitive_offset, 0);
        assert_eq!(smooth_entries[0].sbt_offset, CSG_SBT_SDF_OFFSET);
        assert_eq!(smooth_aabbs.len(), 1);

        // Flight stats path counts follow the same plans: 1 single, 2 pure union, 1 first-hit
        // union, 1 RPN.
        let sbt: Vec<u32> = lib
            .compounds
            .iter()
            .map(|c| compound_gas_plan(&lib, c).sbt_offset())
            .collect();
        let inst = |cid: u32| GpuInstance {
            xform: [0.0; 12],
            compound_id: cid,
            user_id: 0,
            mat_override: 0,
            flags: 0,
        };
        let insts = [
            inst(single_id.0),
            inst(union_id.0),
            inst(union_id.0),
            inst(overlap_id.0),
            inst(sub_id.0),
        ];
        assert_eq!(
            evaluation_path_counts(&insts, &sbt, &lib.compounds),
            [1, 2, 1, 1]
        );
    }

    #[test]
    fn dynamic_prefix_packer_matches_full_pack_and_lru_cache_evicts_bounded() {
        let mut host = CsgGpuHost::new();
        let osm_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "gundo_osm")
            .expect("gundo_osm registered");
        let module = host
            .registry
            .get_by_index(osm_idx)
            .expect("gundo_osm module");
        let mut built = module.build(&SceneBuildConfig::default()).expect("scene builds");
        let vp = built.viewpoints[0].clone();
        let fwd = (vp.target - vp.eye).norm();
        let view = CameraView::perspective(
            vp.eye,
            fwd,
            Vec3::Y,
            (vp.vfov_deg.to_radians() * 1.35).clamp(0.15, 2.7),
            16.0 / 9.0,
            [0.05, 1500.0],
            720.0,
        );

        let mut full_packed = PackedGpuScene::new();
        built.world.pack_visible(&view, &mut full_packed);
        let full_dyn_count = full_packed
            .instances_slice()
            .iter()
            .take_while(|inst| (inst.flags & inst_flags::DYNAMIC) != 0)
            .count();

        let mut dyn_lods = Vec::new();
        let mut dyn_insts = Vec::new();
        let mut dyn_prev = Vec::new();
        pack_dynamic_prefix_only(
            &built.world,
            &view,
            false,
            &mut dyn_lods,
            &mut dyn_insts,
            &mut dyn_prev,
        );
        assert_eq!(dyn_insts.len(), full_dyn_count);
        assert_eq!(dyn_insts, full_packed.instances_slice()[..full_dyn_count]);
        assert_eq!(
            dyn_prev,
            full_packed.motion_prev_xforms_slice()[..full_dyn_count]
        );

        // Verify `skip_crowd_bones = true` emits strictly the non-crowd traffic prefix.
        let expected_non_crowd = full_packed.instances_slice()[..full_dyn_count]
            .iter()
            .filter(|inst| (inst.flags & inst_flags::CROWD_BONE) == 0)
            .count();
        let mut traffic_lods = Vec::new();
        let mut traffic_insts = Vec::new();
        let mut traffic_prev = Vec::new();
        pack_dynamic_prefix_only(
            &built.world,
            &view,
            true,
            &mut traffic_lods,
            &mut traffic_insts,
            &mut traffic_prev,
        );
        assert_eq!(traffic_insts.len(), expected_non_crowd);
        assert!(
            traffic_insts
                .iter()
                .all(|inst| (inst.flags & inst_flags::CROWD_BONE) == 0),
            "skip_crowd_bones must omit all GPU-scattered crowd bones"
        );

        // Verify LRU cache hit, metadata retention, and eviction bound.
        let key_a = CsgSceneKey {
            scene_idx: 1,
            variant_idx: 0,
            seed: 1,
            road_mode: 2,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        let vp_count = built.viewpoints.len();
        host.cache_insert_scene(key_a, built);
        let restored = host.cache_take_scene(key_a).expect("LRU cache hit");
        assert_eq!(restored.viewpoints.len(), vp_count);
        assert!(host.cache_take_scene(key_a).is_none());
    }

    #[test]
    fn lod_bias_change_triggers_repack_and_changes_gundo_visible_instances() {
        let mut host = CsgGpuHost::new();
        let gundo_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "gundo")
            .expect("gundo registered");
        let module = host
            .registry
            .get_by_index(gundo_idx)
            .expect("gundo module");
        let built = module.build(&SceneBuildConfig::default()).expect("scene builds");
        let vp = built.viewpoints[0].clone();
        let fwd = (vp.target - vp.eye).norm();

        let key = CsgSceneKey {
            scene_idx: (gundo_idx + 1) as u32,
            variant_idx: 0,
            seed: 2026,
            road_mode: 2,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        host.scene_key = key;
        host.active_reg_idx = Some(gundo_idx);
        host.scene = Some(built);

        let base_cam = CsgCameraParams {
            eye: [vp.eye.x, vp.eye.y, vp.eye.z],
            fwd: [fwd.x, fwd.y, fwd.z],
            up: [0.0, 1.0, 0.0],
            viewport_w: 1280,
            viewport_h: 720,
            vfov_rad: vp.vfov_deg.to_radians(),
            lod_config: LodConfig {
                lod_bias: 0.25,
                ..LodConfig::default()
            },
            omnidirectional: false,
        };

        // Prime cached pack state at `lod_bias = 0.25`.
        host.last_pack_cam = base_cam.eye;
        host.last_pack_fwd = base_cam.fwd;
        host.last_pack_cam_params = Some(base_cam);
        host.last_pack_lod_key = Some(LodConfigKey::from_config(base_cam.lod_config));
        host.last_pack_omni = false;
        host.ias_dirty = false;

        assert!(
            !host.will_camera_repack(key, base_cam, false),
            "unchanged camera and lod_config must not spuriously force FullRepack"
        );
        let high_cam = CsgCameraParams {
            lod_config: LodConfig {
                lod_bias: 4.0,
                ..LodConfig::default()
            },
            ..base_cam
        };
        assert!(
            host.will_camera_repack(key, high_cam, false),
            "changing lod_bias from 0.25 to 4.0 must always trigger FullRepack even when camera is stationary"
        );
        // Non-finite lod_bias must safely normalize to 1.0 and trigger repack from 0.25.
        let nan_cam = CsgCameraParams {
            lod_config: LodConfig {
                lod_bias: f32::NAN,
                ..LodConfig::default()
            },
            ..base_cam
        };
        assert!(host.will_camera_repack(key, nan_cam, false));

        // Pack Gundo at lod_bias = 0.25, 1.0, and 4.0 and verify visible instance count increases.
        let make_view = |bias: f32| {
            CameraView::perspective(
                vp.eye,
                fwd,
                Vec3::Y,
                (vp.vfov_deg.to_radians() * 1.35).clamp(0.15, 2.7),
                16.0 / 9.0,
                [0.05, 1500.0],
                720.0,
            )
            .with_lod_bias(bias)
        };
        let scene = host.scene.as_mut().expect("gundo scene");
        let mut packed_low = PackedGpuScene::new();
        let mut packed_mid = PackedGpuScene::new();
        let mut packed_high = PackedGpuScene::new();
        scene.world.pack_visible(&make_view(0.25), &mut packed_low);
        scene.world.pack_visible(&make_view(1.0), &mut packed_mid);
        scene.world.pack_visible(&make_view(4.0), &mut packed_high);

        assert!(
            !packed_low.is_empty(),
            "Gundo must retain primary terrain/buildings/roads even at lod_bias=0.25"
        );
        assert!(
            packed_low.len() < packed_high.len(),
            "Gundo visible packed instances must strictly increase from lod_bias=0.25 ({}) to 4.0 ({}) (mid 1.0 = {})",
            packed_low.len(),
            packed_high.len(),
            packed_mid.len()
        );
        assert!(
            packed_low.len() <= packed_mid.len() && packed_mid.len() <= packed_high.len(),
            "Gundo visible packed instances must be monotonic across 0.25 ({}) <= 1.0 ({}) <= 4.0 ({})",
            packed_low.len(),
            packed_mid.len(),
            packed_high.len()
        );
    }

    #[test]
    fn crowd_bone_slot_map_handles_neg_zero_and_all_slotted_bones() {
        assert_eq!(
            xform_to_bits([-0.0, 1.0, 0.0, -0.0, 0.0, 1.0, -0.0, 0.0, -0.0, 0.0, 1.0, -0.0]),
            xform_to_bits([0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]),
            "xform_to_bits must canonicalize -0.0 to +0.0 for deterministic bone slot mapping"
        );

        let mut host = CsgGpuHost::new();
        let insp_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "inspector")
            .expect("inspector registered");
        let module = host
            .registry
            .get_by_index(insp_idx)
            .expect("inspector module");
        let built = module.build(&SceneBuildConfig {
            variant_idx: SHOWCASE_VARIANT,
            ..SceneBuildConfig::default()
        })
        .expect("scene builds");
        host.scene_key = CsgSceneKey {
            scene_idx: (insp_idx + 1) as u32,
            variant_idx: SHOWCASE_VARIANT,
            seed: 1,
            road_mode: 2,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        host.active_reg_idx = Some(insp_idx);
        host.scene = Some(built);

        // Simulate low lod_bias culling all actors far from camera, then reviving for GPU scatter.
        assert!(host.refresh_crowd_lod_cpu(
            0.0,
            [0.0, 2.0, 500.0],
            CrowdLodParams {
                lod_bias: 0.25,
                ..CrowdLodParams::default()
            }
        ));
        {
            let scene = host.scene.as_mut().expect("scene");
            mark_crowd_bones_visible(scene);
            scene
                .world
                .pack_all(Vec3::new(0.0, 2.0, 500.0), &mut host.packed);
        }
        let mut slot_map = Vec::new();
        host.fill_crowd_bone_slot_map(&mut slot_map);
        let n_bones = host.active_crowd().expect("crowd").bone_count();
        assert_eq!(slot_map.len(), n_bones);
        let unmapped = slot_map.iter().filter(|&&s| s == u32::MAX).count();
        assert_eq!(
            unmapped, 0,
            "every crowd bone must stay mapped after mark_crowd_bones_visible so GPU scatter can revive culled actors"
        );
    }

    #[test]
    fn fill_crowd_bone_slot_map_matches_lod2_pawn_root_bones() {
        let mut host = CsgGpuHost::new();
        let marina_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "marina")
            .expect("marina registered");
        let module = host
            .registry
            .get_by_index(marina_idx)
            .expect("marina module");
        let built = module
            .build(&SceneBuildConfig::default())
            .expect("marina builds");
        let vp = built.viewpoints[0].clone();
        let fwd = (vp.target - vp.eye).norm();
        let key = CsgSceneKey {
            scene_idx: (marina_idx + 1) as u32,
            variant_idx: 0,
            seed: 2026,
            road_mode: 2,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        host.scene_key = key;
        host.active_reg_idx = Some(marina_idx);
        host.scene = Some(built);

        // Step with tight `lod2_dist_m = 10.0` so visible actors switch their root bone
        // (`bone_outs[gidx].compound_id` and `world_inst.assembly_id`) to `lod2_pawn_compound`
        // while `bones[gidx].compound_id` remains the LOD0 pelvis compound.
        let tight_lod = CrowdLodParams {
            lod1_dist_m: 5.0,
            lod2_dist_m: 10.0,
            cull_dist_m: 600.0,
            ..CrowdLodParams::default()
        };
        assert!(host.step_dynamic(
            1.0 / 60.0,
            1.0 / 60.0,
            [vp.eye.x, vp.eye.y, vp.eye.z],
            tight_lod,
            false,
            false,
        ));

        let cam_view = CameraView::perspective(
            vp.eye,
            fwd,
            Vec3::Y,
            (vp.vfov_deg.to_radians() * 1.35).clamp(0.15, 2.7),
            16.0 / 9.0,
            [0.05, CSG_VIEW_FAR_M],
            720.0,
        );
        let (n_bones, lod2_pawn_roots) = {
            let scene = host.scene.as_mut().expect("marina scene");
            let pawn_cid = scene
                .crowd
                .lod2_pawn_compound
                .expect("marina must define lod2_pawn_compound");
            let pawn_roots = scene
                .crowd
                .bones
                .iter()
                .zip(&scene.crowd.bone_outs)
                .filter(|(b, out)| out.compound_id == pawn_cid && b.compound_id != pawn_cid)
                .count();
            scene
                .sync_crowd_to_world()
                .expect("sync_crowd_to_world with LOD2 pawn assemblies");
            mark_crowd_bones_visible(scene);
            scene.world.set_crowd_culling(false);
            scene.world.pack_visible(&cam_view, &mut host.packed);
            (scene.crowd.bone_count(), pawn_roots)
        };
        assert!(
            lod2_pawn_roots > 0,
            "tight lod2_dist_m=10.0 must switch at least one actor root bone to lod2_pawn_compound"
        );

        let mut slot_map = Vec::new();
        host.fill_crowd_bone_slot_map(&mut slot_map);
        assert_eq!(slot_map.len(), n_bones);
        let unmatched = slot_map.iter().filter(|&&s| s == u32::MAX).count();
        assert_eq!(
            unmatched, 0,
            "all {n_bones} crowd bones (including {lod2_pawn_roots} LOD2 pawn roots) must map 1:1"
        );

        // Switching `gpu_crowd_active` from `false` -> `true` must force `FullRepack` even when
        // the camera is stationary, so a Frame 0 / Classic->CSG or CPU->CUDA switch never leaves
        // culled crowd bones unmapped.
        let cam = CsgCameraParams {
            eye: [vp.eye.x, vp.eye.y, vp.eye.z],
            fwd: [fwd.x, fwd.y, fwd.z],
            up: [0.0, 1.0, 0.0],
            viewport_w: 1280,
            viewport_h: 720,
            vfov_rad: vp.vfov_deg.to_radians(),
            lod_config: LodConfig::default(),
            omnidirectional: false,
        };
        host.last_pack_cam = cam.eye;
        host.last_pack_fwd = cam.fwd;
        host.last_pack_cam_params = Some(cam);
        host.last_pack_lod_key = Some(LodConfigKey::from_config(cam.lod_config));
        host.last_pack_omni = false;
        host.last_pack_gpu_crowd = false;
        host.ias_dirty = false;
        host.traffic_dirty = false;
        assert!(!host.will_camera_repack(key, cam, false));
        assert!(host.will_camera_repack(key, cam, true));
        assert!(host.will_upload_instances(key, cam, true));
        host.last_pack_gpu_crowd = true;
        assert!(!host.will_camera_repack(key, cam, true));
        assert!(host.will_camera_repack(key, cam, false));
    }

    #[test]
    fn lod_config_force_lod_disable_and_distance_sliders_trigger_repack_and_update_stats() {
        let mut host = CsgGpuHost::new();
        let gundo_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "gundo")
            .expect("gundo registered");
        let module = host
            .registry
            .get_by_index(gundo_idx)
            .expect("gundo module");
        let built = module.build(&SceneBuildConfig::default()).expect("scene builds");
        let vp = built.viewpoints[0].clone();
        let fwd = (vp.target - vp.eye).norm();

        let key = CsgSceneKey {
            scene_idx: (gundo_idx + 1) as u32,
            variant_idx: 0,
            seed: 2026,
            road_mode: 2,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        host.scene_key = key;
        host.active_reg_idx = Some(gundo_idx);
        host.scene = Some(built);

        let default_cfg = LodConfig::default();
        let base_cam = CsgCameraParams {
            eye: [vp.eye.x, vp.eye.y, vp.eye.z],
            fwd: [fwd.x, fwd.y, fwd.z],
            up: [0.0, 1.0, 0.0],
            viewport_w: 1280,
            viewport_h: 720,
            vfov_rad: vp.vfov_deg.to_radians(),
            lod_config: default_cfg,
            omnidirectional: false,
        };

        host.last_pack_cam = base_cam.eye;
        host.last_pack_fwd = base_cam.fwd;
        host.last_pack_cam_params = Some(base_cam);
        host.last_pack_lod_key = Some(LodConfigKey::from_config(default_cfg));
        host.last_pack_omni = false;
        host.ias_dirty = false;
        assert!(!host.will_camera_repack(key, base_cam, false));

        // Every individual LodConfig slider/toggle must trigger immediate FullRepack.
        let variants = [
            LodConfig { enabled: false, ..default_cfg },
            LodConfig { force_lod: Some(0), ..default_cfg },
            LodConfig { force_lod: Some(2), ..default_cfg },
            LodConfig { lod1_dist_m: 35.0, ..default_cfg },
            LodConfig { lod2_dist_m: 90.0, ..default_cfg },
            LodConfig { meso_dist_m: 80.0, ..default_cfg },
            LodConfig { micro_dist_m: 10.0, ..default_cfg },
            LodConfig { min_screen_px: 8.0, ..default_cfg },
            LodConfig { hysteresis: 0.30, ..default_cfg },
        ];
        for (idx, cfg) in variants.into_iter().enumerate() {
            let cam = CsgCameraParams {
                lod_config: cfg,
                ..base_cam
            };
            assert!(
                host.will_camera_repack(key, cam, false),
                "LodConfig variant #{idx} ({cfg:?}) must trigger immediate FullRepack"
            );
        }

        // Pack Gundo under Force LOD0, Force LOD2, LOD Disabled, and strict distance/tier cull
        // and verify `CsgStats` (`lod0_count`, `lod1_count`, `lod2_count`, `culled_count`).
        let pack_stats_for = |world: &mut WorldScene, cfg: LodConfig| -> CsgStats {
            let view = CameraView::perspective(
                vp.eye,
                fwd,
                Vec3::Y,
                (vp.vfov_deg.to_radians() * 1.35).clamp(0.15, 2.7),
                16.0 / 9.0,
                [0.05, 1500.0],
                720.0,
            )
            .with_lod_config(sanitize_lod_config(cfg));
            let mut packed = PackedGpuScene::new();
            world.pack_visible(&view, &mut packed);
            let ls = packed.lod_stats;
            CsgStats {
                visible_instances: packed.len() as u32,
                total_instances: world.total_instance_count() as u32,
                compounds: world.library.compounds.len() as u32,
                primitives: world.library.prims.len() as u32,
                gpu_bytes: 0,
                aux_planes_bytes: 0,
                lod0_count: ls.lod0,
                lod1_count: ls.lod1,
                lod2_count: ls.lod2,
                culled_count: ls
                    .total_culled()
                    .saturating_add(u32::try_from(packed.stats.instances_culled_budget).unwrap_or(u32::MAX)),
                path_instances: [0; 4],
            }
        };

        let world = &mut host.scene.as_mut().expect("gundo").world;
        let stats_force_lod0 = pack_stats_for(
            world,
            LodConfig {
                force_lod: Some(0),
                ..default_cfg
            },
        );
        let stats_force_lod2 = pack_stats_for(
            world,
            LodConfig {
                force_lod: Some(2),
                ..default_cfg
            },
        );
        let stats_disabled = pack_stats_for(
            world,
            LodConfig {
                enabled: false,
                meso_dist_m: 15.0,
                micro_dist_m: 5.0,
                min_screen_px: 12.0,
                ..default_cfg
            },
        );
        let stats_tight_cull = pack_stats_for(
            world,
            LodConfig {
                enabled: true,
                lod1_dist_m: 20.0,
                lod2_dist_m: 45.0,
                meso_dist_m: 40.0,
                micro_dist_m: 8.0,
                min_screen_px: 10.0,
                ..default_cfg
            },
        );

        assert!(
            stats_force_lod0.lod0_count > 0 && stats_force_lod0.lod2_count == 0,
            "Force LOD0 must emit only LOD0 parts, got {stats_force_lod0:?}"
        );
        assert!(
            stats_force_lod2.lod2_count > 0 && stats_force_lod2.lod0_count < stats_force_lod0.lod0_count,
            "Force LOD2 must push multi-LOD/auto-proxy parts into lod2_count: lod0={stats_force_lod0:?}, lod2={stats_force_lod2:?}"
        );
        assert!(
            stats_disabled.lod1_count == 0
                && stats_disabled.lod2_count == 0
                && stats_disabled.visible_instances > stats_tight_cull.visible_instances,
            "LOD disabled must bypass LOD reduction and tier/screen-px culling: disabled={stats_disabled:?}, tight={stats_tight_cull:?}"
        );
        assert!(
            stats_tight_cull.culled_count > stats_disabled.culled_count
                && (stats_tight_cull.lod1_count + stats_tight_cull.lod2_count) > 0,
            "tight distance/tier/screen-px sliders must increase culled_count and activate LOD1/LOD2: tight={stats_tight_cull:?}, disabled={stats_disabled:?}"
        );
    }

    /// Semantic ids that occur in the city scenes, counted per packed instance part (an
    /// instance override counts once, otherwise each distinct primitive semantic of the part's
    /// compound), plus the scenes' viewpoints (the ids the `--bench-views` sets reference).
    /// Asserts the csg-rs ABI invariant that every semantic id is below 64 (the bit width of the
    /// hidden-semantics mask). Prints a table: run with `--ignored --nocapture`.
    #[test]
    #[ignore = "builds the full city scenes (slow); diagnostic table for the semantics / views report"]
    fn city_scene_semantic_census_and_viewpoints() {
        let host = CsgGpuHost::new();
        for (idx, d) in host.registry.descriptors().iter().enumerate() {
            if !["gundo", "gundo_osm", "marina"].iter().any(|k| d.id.starts_with(k)) {
                continue;
            }
            let module = host.registry.get_by_index(idx).expect("module");
            let mut built = module.build(&SceneBuildConfig::default()).expect("scene builds");
            let mut packed = PackedGpuScene::new();
            built.world.pack_all(Vec3::new(0.0, 2.0, 0.0), &mut packed);
            let lib = &built.world.library;
            let mut counts = [0u64; 64];
            let mut seen = [false; 64];
            for gi in packed.instances_slice() {
                if let Some(sem) = inst_flags::semantic(gi.flags) {
                    assert!(sem.0 < 64, "{}: instance semantic {} >= 64", d.id, sem.0);
                    counts[sem.0 as usize] += 1;
                    continue;
                }
                let Some(comp) = lib.compounds.get(gi.compound_id as usize) else { continue };
                seen.fill(false);
                let start = comp.op_offset as usize;
                for op in lib.ops.get(start..start + comp.op_count as usize).unwrap_or(&[]) {
                    if op.opcode == opcode::PUSH_PRIM && let Some(prim) = lib.prims.get(op.arg0 as usize) {
                        let sem = (prim.mat_sem >> 16) as usize;
                        assert!(sem < 64, "{}: primitive semantic {sem} >= 64", d.id);
                        if !seen[sem] {
                            seen[sem] = true;
                            counts[sem] += 1;
                        }
                    }
                }
            }
            let row: Vec<String> =
                counts.iter().enumerate().filter(|(_, c)| **c > 0).map(|(i, c)| format!("{i}:{c}")).collect();
            eprintln!("SEMANTICS {} ({} parts): {}", d.id, packed.len(), row.join(" "));
            // Road parts (semantic 1) nearest each viewpoint target: street-level and grazing
            // cameras of the bench view sets are placed on them.
            let road_parts: Vec<(Vec3, Vec3)> = packed
                .instances_slice()
                .iter()
                .filter_map(|gi| {
                    let comp = lib.compounds.get(gi.compound_id as usize)?;
                    let start = comp.op_offset as usize;
                    let ops = lib.ops.get(start..start + comp.op_count as usize)?;
                    let road = ops.iter().any(|op| {
                        op.opcode == opcode::PUSH_PRIM
                            && lib.prims.get(op.arg0 as usize).is_some_and(|p| p.mat_sem >> 16 == 1)
                    });
                    let m = Mat3x4(gi.xform);
                    let b = m.xform_aabb(CsgAabb::new(
                        Vec3::new(comp.aabb_min[0], comp.aabb_min[1], comp.aabb_min[2]),
                        Vec3::new(comp.aabb_max[0], comp.aabb_max[1], comp.aabb_max[2]),
                    ));
                    (road && b.is_finite() && b.diameter() < 500.0).then_some((b.min, b.max))
                })
                .collect();
            for vp in &built.viewpoints {
                if let Some((lo, hi)) = road_parts.iter().min_by(|a, b| {
                    let d = |r: &(Vec3, Vec3)| ((r.0 + r.1) * 0.5 - vp.target).len();
                    d(a).total_cmp(&d(b))
                }) {
                    eprintln!(
                        "ROAD {} near {:?}: min ({:.1}, {:.1}, {:.1}) max ({:.1}, {:.1}, {:.1})",
                        d.id, vp.id, lo.x, lo.y, lo.z, hi.x, hi.y, hi.z
                    );
                }
            }
            for vp in &built.viewpoints {
                eprintln!(
                    "VIEWPOINT {} {:?} {:?} eye ({:.1}, {:.1}, {:.1}) target ({:.1}, {:.1}, {:.1}) fov {:.0}",
                    d.id, vp.id, vp.label, vp.eye.x, vp.eye.y, vp.eye.z, vp.target.x, vp.target.y, vp.target.z, vp.vfov_deg
                );
            }
            built.viewpoints.clear();
        }
    }

    #[test]
    fn record_packed_dynamic_lods_preserves_hysteresis_in_deadband() {
        let mut world = WorldScene::new(64.0);
        let box_a = csg_core::CsgNode::box3([2.0, 1.5, 4.0], csg_core::MaterialId(0), csg_core::ast::semantic::VEHICLE);
        let box_b = csg_core::CsgNode::box3([1.8, 0.8, 2.0], csg_core::MaterialId(0), csg_core::ast::semantic::VEHICLE);
        let cid_a = world
            .library
            .compile_single(&box_a, csg_core::OptimizeConfig::default(), 0)
            .expect("cid_a");
        let cid_b = world
            .library
            .compile_single(&box_b, csg_core::OptimizeConfig::default(), 0)
            .expect("cid_b");
        // LOD0 emits 2 compounds, LOD1 emits 1 compound so topology differs across tiers.
        let lods = csg_scene::LodSet::from_compiled(vec![vec![cid_a, cid_b], vec![cid_a]]);
        let asm_id = world.register_assembly(csg_scene::Assembly::from_lods(
            "veh_hyst",
            lods,
            &world.library,
        ));
        let inst_id = world.add_dynamic(
            csg_scene::Instance::dynamic(asm_id, Mat3x4::translate(Vec3::new(0.0, 0.0, 45.0)))
                .with_user_id(77),
        );

        let lod_cfg = LodConfig {
            enabled: true,
            force_lod: None,
            lod1_dist_m: 50.0,
            lod2_dist_m: 120.0,
            lod_bias: 1.0,
            hysteresis: 0.15,
            min_screen_px: 0.0,
            ..LodConfig::default()
        };
        let view = CameraView::omnidirectional(Vec3::ZERO, 500.0, 1.0, 720.0)
            .with_lod_config(lod_cfg);

        // Frame 0: vehicle at 45 m -> LOD0 (2 compounds).
        let mut packed = PackedGpuScene::new();
        world.pack_visible(&view, &mut packed);
        assert_eq!(packed.instances_slice().len(), 2);
        let mut dyn_prev_lods = Vec::new();
        record_packed_dynamic_lods(&world, &view, packed.instances_slice(), &mut dyn_prev_lods);
        assert_eq!(dyn_prev_lods, vec![0]);

        // Frame 1: move vehicle into the hysteresis deadband (50 < 53 < 50 * 1.15 = 57.5).
        // `pack_visible` keeps LOD0 (2 compounds) via hysteresis; `pack_dynamic_prefix_only` must
        // agree instead of dropping to LOD1 (1 compound) and forcing endless `FullRepack` churn.
        assert!(world.update_dynamic_xform(inst_id, Mat3x4::translate(Vec3::new(0.0, 0.0, 53.0))));
        world.pack_visible(&view, &mut packed);
        assert_eq!(packed.instances_slice().len(), 2, "pack_visible must keep LOD0 in deadband");

        // Even starting from a wiped mirror (e.g. LRU-cached scene), `record_packed_dynamic_lods`
        // recovers LOD0 from `packed` so the next `pack_dynamic_prefix_only` matches 1:1.
        dyn_prev_lods.clear();
        record_packed_dynamic_lods(&world, &view, packed.instances_slice(), &mut dyn_prev_lods);
        assert_eq!(dyn_prev_lods, vec![0]);

        let mut dyn_out = Vec::new();
        let mut dyn_prev = Vec::new();
        pack_dynamic_prefix_only(&world, &view, false, &mut dyn_prev_lods, &mut dyn_out, &mut dyn_prev);
        assert_eq!(dyn_out.len(), 2, "preserved hysteresis keeps LOD0 topology on TrafficOnly");
        assert_eq!(dyn_out[0].compound_id, cid_a.0);
        assert_eq!(dyn_out[1].compound_id, cid_b.0);

        // Contrast: wiping `dyn_prev_lods` to PREV_LOD_NONE reproduces the old mismatch (LOD1).
        let mut wiped = vec![PREV_LOD_NONE];
        pack_dynamic_prefix_only(&world, &view, false, &mut wiped, &mut dyn_out, &mut dyn_prev);
        assert_eq!(dyn_out.len(), 1, "wiped hysteresis drops to LOD1 inside the deadband");
    }

    #[test]
    fn active_possess_attach_matches_cpu_pose_and_skips_non_crowd() {
        let mut host = CsgGpuHost::new();
        let inspector_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "inspector")
            .expect("inspector registered");
        let module = host
            .registry
            .get_by_index(inspector_idx)
            .expect("inspector module");
        let cfg = SceneBuildConfig {
            variant_idx: csg_scenes::ACTOR_SHOWCASE_VARIANT_IDX as u32,
            ..SceneBuildConfig::default()
        };
        let mut built = module.build(&cfg).expect("showcase builds");
        built.reset_crowd_motion_history();
        host.scene_key = CsgSceneKey {
            scene_idx: (inspector_idx + 1) as u32,
            variant_idx: csg_scenes::ACTOR_SHOWCASE_VARIANT_IDX as u32,
            seed: 1,
            road_mode: 2,
            ground_kerb_mode: 0,
            smart_fill: csg_scene::SmartFill::OFF,
            asset_params_hash: 0,
        };
        host.active_reg_idx = Some(inspector_idx);
        host.scene = Some(built);

        assert!(
            host.active_possess_attach(0.0, 0.0, true).is_none(),
            "not possessing must return None"
        );
        let _info = host.possess_next_vehicle().expect("possess crowd actor");
        assert!(host.is_possessing_crowd());

        for mount_idx in 0..2 {
            let _ = host.set_possess_mount(mount_idx);
            let scene = host.scene.as_ref().expect("scene");
            let src = csg_scene::camera_gpu::CrowdBoneSource(&scene.crowd.bone_outs);
            for &auto_level in &[false, true] {
                for &(fyaw, fpitch) in &[(0.0f32, 0.0f32), (0.35, -0.2), (-0.8, 0.4)] {
                    let (pod, vfov_deg) = host
                        .active_possess_attach(fyaw, fpitch, auto_level)
                        .expect("crowd attach pod");
                    assert_eq!(pod.source, csg_scene::camera_gpu::ATTACH_CROWD_BONE);
                    let mode = csg_scene::camera_gpu::CameraModePod::possess(
                        vfov_deg,
                        csg_scene::camera_gpu::CAM_FLAG_RESET_HISTORY,
                    );
                    let rec = csg_scene::camera_gpu::compose_one(&mode, &pod, &src, None);
                    assert_eq!(rec.fault, csg_scene::camera_gpu::CAM_FAULT_NONE);
                    let cpu = host
                        .resolve_active_possess(fyaw, fpitch, auto_level)
                        .expect("cpu possess pose");
                    let (fwd, up) = csg_scene::camera_gpu::quat_forward_up(rec.q);
                    let rec_eye = Vec3::new(rec.eye[0], rec.eye[1], rec.eye[2]);
                    assert!((rec_eye - cpu.eye).len() < 1e-5, "eye mismatch: {rec_eye:?} vs {:?}", cpu.eye);
                    assert!((fwd - cpu.forward).len() < 1e-5, "fwd mismatch: {fwd:?} vs {:?}", cpu.forward);
                    assert!((up - cpu.up).len() < 1e-5, "up mismatch: {up:?} vs {:?}", cpu.up);
                    assert!((rec.vfov_deg - cpu.vfov_deg).abs() < 1e-5);
                }
            }
        }
        assert!(host.eject_possess());
        assert!(host.active_possess_attach(0.0, 0.0, true).is_none());

        // Non-crowd instance (static stage / non-actor body) must return None so CPU fallback runs.
        host.active_possess = Some(PossessInfo {
            inst_id: encode_static_inst_id(0),
            assembly_name: "static_stage".to_string(),
            mounts: Vec::new(),
            mount_idx: 0,
            is_dynamic: false,
        });
        assert!(!host.is_possessing_crowd());
        assert!(
            host.active_possess_attach(0.0, 0.0, true).is_none(),
            "non-crowd possessed body must return None from active_possess_attach"
        );
    }

    #[test]
    fn p42_instance_obj_keys_emits_one_primary_per_grouped_object_and_handles_culled_primary() {
        let reg = csg_scenes::default_scene_registry();
        let module = reg.get("marina").expect("marina registered");
        let mut built = module
            .build(&SceneBuildConfig::default())
            .expect("marina scene builds");
        let vp = &built.viewpoints[0];
        let mut packed = PackedGpuScene::new();
        built.world.pack_all(vp.eye, &mut packed);
        assert!(!packed.is_empty(), "marina must pack visible instances");

        let mut keys = Vec::new();
        let mut scratch = Vec::new();
        fill_instance_obj_keys(&built.world, &packed, &mut keys, &mut scratch);
        assert_eq!(keys.len(), packed.len());
        assert!(
            scratch.iter().all(|&entry| entry == u32::MAX),
            "scratch table must be fully reset to u32::MAX after fill_instance_obj_keys"
        );

        let mut per_obj: HashMap<u32, (usize, usize)> = HashMap::new();
        for (i, &word) in keys.iter().enumerate() {
            let expected_id = packed.instance_object_ids_slice()[i] & OBJ_KEY_ID_MASK;
            let got_id = word & OBJ_KEY_ID_MASK;
            let is_primary = (word & OBJ_KEY_PRIMARY_BIT) != 0;
            assert_eq!(got_id, expected_id);
            if expected_id == OBJECT_ID_NONE {
                assert!(is_primary, "ungrouped slot {i} must emit its own triad");
            } else {
                let entry = per_obj.entry(expected_id).or_insert((0, 0));
                entry.0 += 1;
                if is_primary {
                    entry.1 += 1;
                }
            }
        }
        let multi_part_objects = per_obj.values().filter(|&&(parts, _)| parts >= 2).count();
        assert!(
            multi_part_objects > 0,
            "marina must contain multi-part grouped objects (vehicles+wheels, crowd actors)"
        );
        for (obj_id, (parts, primaries)) in &per_obj {
            assert_eq!(
                *primaries, 1,
                "object_id {obj_id} ({parts} visible parts) must have exactly 1 primary triad slot"
            );
        }

        // Simulate a culled primary part: copy only non-PRIMARY slots of a multi-part object
        // into a synthetic `PackedGpuScene` and verify the first surviving part is promoted.
        let target_obj = per_obj
            .iter()
            .find_map(|(&obj_id, &(parts, _))| {
                if parts < 2 {
                    return None;
                }
                let non_prim = (0..packed.len())
                    .filter(|&i| {
                        (packed.instance_object_ids_slice()[i] & OBJ_KEY_ID_MASK) == obj_id
                            && packed_source_provenance(
                                &built.world,
                                packed.packed_sources_slice()[i],
                            )
                            .is_some_and(|p| p.part_role != part_role::PRIMARY)
                    })
                    .count();
                (non_prim >= 2).then_some(obj_id)
            })
            .expect("expected a multi-part object with >=2 non-primary parts (e.g. wheels or crowd bones)");

        let mut culled_packed = PackedGpuScene::new();
        for i in 0..packed.len() {
            let obj_id = packed.instance_object_ids_slice()[i] & OBJ_KEY_ID_MASK;
            if obj_id != target_obj {
                continue;
            }
            let src = packed.packed_sources_slice()[i];
            let is_prim = packed_source_provenance(&built.world, src)
                .is_some_and(|p| p.part_role == part_role::PRIMARY);
            if !is_prim {
                culled_packed.push_instance_with_prov(
                    packed.instances_slice()[i],
                    packed.motion_prev_xforms_slice()[i],
                    packed.instance_prov_slice()[i],
                    obj_id,
                    src,
                );
            }
        }
        assert!(culled_packed.len() >= 2);
        fill_instance_obj_keys(&built.world, &culled_packed, &mut keys, &mut scratch);
        assert_eq!(keys.len(), culled_packed.len());
        assert_eq!(
            keys.iter().filter(|&&w| (w & OBJ_KEY_PRIMARY_BIT) != 0).count(),
            1,
            "when PRIMARY part is culled, exactly one surviving slot must be promoted"
        );
        assert_ne!(
            keys[0] & OBJ_KEY_PRIMARY_BIT,
            0,
            "the first surviving visible slot must receive the promoted primary bit"
        );
    }

    #[test]
    fn resolve_picked_csg_returns_osm_provenance_and_object_keys_on_city_scenes() {
        for scene_id in ["gundo_osm", "marina"] {
            let mut host = CsgGpuHost::new();
            let reg_idx = host
                .registry
                .descriptors()
                .iter()
                .position(|d| d.id == scene_id)
                .expect("scene registered");
            let module = host
                .registry
                .get_by_index(reg_idx)
                .expect("scene module");
            let built = module
                .build(&SceneBuildConfig::default())
                .expect("scene builds");
            let vp_eye = built.viewpoints[0].eye;
            host.scene_key = CsgSceneKey {
                scene_idx: (reg_idx + 1) as u32,
                variant_idx: 0,
                seed: 1,
                road_mode: 2,
                ground_kerb_mode: 0,
                smart_fill: csg_scene::SmartFill::OFF,
                asset_params_hash: 0,
            };
            host.active_reg_idx = Some(reg_idx);
            host.scene = Some(built);

            {
                let scene = host.scene.as_mut().expect("scene");
                scene.world.pack_all(vp_eye, &mut host.packed);
            }
            assert!(
                host.resolve_picked_csg(u32::MAX, 0, [0.0; 3]).is_none(),
                "{scene_id}: out-of-range slot must return None"
            );

            let mut found_osm = false;
            let mut slots_by_obj: HashMap<u32, Vec<u32>> = HashMap::new();
            for slot in 0..host.packed.len() {
                let obj_id = host.packed.instance_object_ids_slice()[slot];
                if obj_id != OBJECT_ID_NONE {
                    slots_by_obj.entry(obj_id).or_default().push(slot as u32);
                }
                if !found_osm {
                    let picked = host
                        .resolve_picked_csg(slot as u32, 7, [1.0, 2.0, 3.0])
                        .expect("valid slot resolves");
                    if let Some(osm) = picked.osm
                        && osm.source != OsmFeatureClass::Unknown
                        && osm.elem_kind != OsmElemKind::None
                        && osm.osm_id != 0
                    {
                        assert!(!picked.name.is_empty(), "{scene_id}: picked name non-empty");
                        assert_eq!(picked.part_id, 7);
                        assert_eq!(picked.world_pos, [1.0, 2.0, 3.0]);
                        if osm.object_id != OBJECT_ID_NONE {
                            assert_eq!(
                                picked.key,
                                crate::pick::OBJECT_KEY_BIT | (osm.object_id & OBJ_KEY_ID_MASK)
                            );
                        }
                        found_osm = true;
                    }
                }
            }
            assert!(
                found_osm,
                "{scene_id}: expected at least one packed slot with non-Unknown OSM provenance and osm_id != 0"
            );

            // Multi-part grouped objects must share the exact same selection key across all parts.
            let (grouped_obj, slots) = slots_by_obj
                .iter()
                .find(|(_, v)| v.len() >= 2)
                .expect("expected at least one multi-part grouped object");
            let first = host
                .resolve_picked_csg(slots[0], 0, [0.0; 3])
                .expect("first part");
            let second = host
                .resolve_picked_csg(slots[1], 1, [0.0; 3])
                .expect("second part");
            assert_eq!(first.key, second.key, "{scene_id}: grouped object {grouped_obj} parts must share one key");
            assert_eq!(
                first.key,
                crate::pick::OBJECT_KEY_BIT | (*grouped_obj & OBJ_KEY_ID_MASK)
            );
        }
    }

    #[test]
    fn csg_build_reporter_streams_monotonic_steps_and_sma10_eta() {
        use std::time::Duration;

        for cached in [false, true] {
            let t0 = Instant::now();
            let mut events: Vec<SceneBuildProgress> = Vec::new();
            let mut sink = |p: SceneBuildProgress| events.push(p);
            let mut reporter = CsgBuildReporter::new("Gundo", cached, t0, &mut sink);

            reporter.emit_at(1, "Loading OSM", 0, 4, t0);
            reporter.emit_at(1, "Road network", 1, 4, t0 + Duration::from_secs(2));
            reporter.emit_at(1, "Buildings", 2, 4, t0 + Duration::from_secs(4));
            reporter.emit_at(1, "Crowd", 4, 4, t0 + Duration::from_secs(8));
            reporter.emit_at(2, "Uploading CSG buffers to GPU", 0, 8, t0 + Duration::from_secs(8));
            reporter.emit_at(2, "Uploading CSG buffers to GPU", 8, 8, t0 + Duration::from_secs(9));
            reporter.emit_at(3, "Building OptiX GAS", 0, 10, t0 + Duration::from_secs(9));
            reporter.emit_at(3, "Building OptiX GAS", 10, 10, t0 + Duration::from_secs(11));

            assert_eq!(events.len(), 8);
            let mut prev = 0.0_f32;
            for ev in &events {
                assert_eq!(ev.step_count, 3);
                assert!(ev.step_idx >= 1 && ev.step_idx <= 3);
                let frac = ev.overall_fraction.expect("overall fraction present");
                assert!(frac >= prev && frac <= 1.0, "non-monotonic frac {frac} < {prev}");
                prev = frac;
            }
            assert!(events[0].eta_secs.is_none(), "warm-up before 2 intervals");
            assert!(events[1].eta_secs.is_none(), "warm-up after 1 interval");
            assert!(
                events[2].eta_secs.is_some_and(|e| e > 0.0 && e.is_finite()),
                "ETA must activate once 2 intervals complete"
            );
            assert_eq!(events.last().expect("final").overall_fraction, Some(1.0));
            assert_eq!(events.last().expect("final").eta_secs, Some(0.0));
        }
    }

    #[test]
    fn host_scene_disk_cache_stats_and_clear_work_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "nv_demo_host_scene_cache_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut host = CsgGpuHost::new();
        host.disk_cache = SceneDiskCache::new(dir.clone(), csg_scene::SCENE_CACHE_DEFAULT_MAX_BYTES);

        let initial = host.scene_cache_stats();
        assert_eq!(initial.entries, 0);
        assert_eq!(initial.total_bytes, 0);
        assert!(!initial.last_hit);
        assert_eq!(initial.last_source, SceneLoadSource::None);

        let inspector_idx = host
            .registry
            .descriptors()
            .iter()
            .position(|d| d.id == "inspector")
            .expect("inspector registered");
        let module = host
            .registry
            .get_by_index(inspector_idx)
            .expect("inspector module");
        let cfg = SceneBuildConfig::default();
        let built = module.build(&cfg).expect("inspector scene builds");
        let disk_key = SceneCacheKey::from_module(module, &cfg);
        let bytes = host
            .disk_cache
            .store(&disk_key, &built)
            .expect("store inspector scene");
        assert!(bytes > 0);

        let reloaded = host
            .disk_cache
            .load(&disk_key)
            .expect("disk cache hit on inspector scene");
        assert_eq!(
            reloaded.world.library.compounds.len(),
            built.world.library.compounds.len()
        );
        host.last_load_source = SceneLoadSource::DiskHit;
        let hit_stats = host.scene_cache_stats();
        assert_eq!(hit_stats.entries, 1);
        assert_eq!(hit_stats.total_bytes, bytes);
        assert!(hit_stats.last_hit);
        assert_eq!(hit_stats.last_source, SceneLoadSource::DiskHit);

        let cleared = host.clear_scene_cache();
        assert_eq!(cleared.entries, 0);
        assert_eq!(cleared.total_bytes, 0);
        assert!(!cleared.last_hit);
        assert_eq!(cleared.last_source, SceneLoadSource::None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finite_repeat_union_and_standalone_compounds_promote_to_multi_aabb_bvh() {
        use csg_core::{CsgNode, MaterialId, OptimizeConfig, semantic};
        use csg_scene::scene_anim::{CompoundPrimTrack, PrimMotionKind, SceneAnim};

        let mat = MaterialId(1);
        let sem = semantic::BUILDING;
        let opt = OptimizeConfig::default();

        // A) PURE_UNION with 2 disjoint bare prims + 1x4x1 disjoint FINITE_REPEAT (4 cells).
        let mut lib_pure = CompiledLibrary::new();
        let pure_node = CsgNode::box3([0.5, 0.5, 0.5], mat, sem)
            .translated(-8.0, 0.0, 0.0)
            .union(CsgNode::box3([0.5, 0.5, 0.5], mat, sem).translated(8.0, 0.0, 0.0))
            .union(
                CsgNode::box3([0.4, 0.4, 0.4], mat, sem)
                    .repeat([2.0, 2.0, 2.0], [1, 4, 1]),
            );
        let pure_cid = lib_pure
            .compile_single(&pure_node, opt, 0)
            .expect("pure union with repeat compiles");
        let pure_comp = &lib_pure.compounds[pure_cid.0 as usize];
        assert_ne!(pure_comp.flags & compound_flags::PURE_UNION, 0);
        let pure_plan = compound_gas_plan(&lib_pure, pure_comp);
        assert!(
            matches!(
                pure_plan,
                CompoundGasPlan::PureUnionWithRepeats {
                    prim_count: 2,
                    repeat_mode: RepeatAabbMode::PerCell,
                    repeat_aabb_count: 4,
                    ..
                }
            ),
            "expected PureUnionWithRepeats(PerCell, 2 prims + 4 cells), got {pure_plan:?}"
        );
        assert_eq!(pure_plan.sbt_offset(), CSG_SBT_PRIM_OFFSET);

        let mut aabbs = Vec::new();
        let pure_entries = pack_compound_batch_aabbs(
            &lib_pure,
            std::slice::from_ref(pure_comp),
            pure_cid.0,
            None,
            &mut aabbs,
        );
        assert_eq!(pure_entries.len(), 1);
        assert_eq!(pure_entries[0].sbt_offset, CSG_SBT_PRIM_OFFSET);
        assert_eq!(pure_entries[0].aabb_count, 2);
        let extra = pure_entries[0]
            .extra_input
            .expect("2-input GAS must emit repeat input on SBT 12");
        assert_eq!(extra.aabb_count, 4);
        assert_eq!(extra.primitive_offset, CSG_LEAF_EXT_BIT | CSG_LEAF_PER_CELL_BIT);
        assert_eq!(aabbs.len(), 6);

        // B) FIRST_HIT_UNION with overlapping prim + 1x4x1 FINITE_REPEAT -> 1-input SBT 12 GAS.
        let mut lib_fhu = CompiledLibrary::new();
        let fhu_node = CsgNode::box3([1.0, 4.0, 1.0], mat, sem).union(
            CsgNode::box3([0.4, 0.4, 0.4], mat, sem).repeat([2.0, 2.0, 2.0], [1, 4, 1]),
        );
        let fhu_cid = lib_fhu
            .compile_single(&fhu_node, opt, 0)
            .expect("first-hit union with repeat compiles");
        let fhu_comp = &lib_fhu.compounds[fhu_cid.0 as usize];
        assert_ne!(fhu_comp.flags & compound_flags::FIRST_HIT_UNION, 0);
        let fhu_plan = compound_gas_plan(&lib_fhu, fhu_comp);
        assert_eq!(
            fhu_plan,
            CompoundGasPlan::FirstHitUnionWithRepeats {
                repeat_mode: RepeatAabbMode::PerCell,
                total_aabb_count: 5,
            }
        );
        assert_eq!(fhu_plan.sbt_offset(), CSG_SBT_UNION_OFFSET);
        let fhu_entries = pack_compound_batch_aabbs(
            &lib_fhu,
            std::slice::from_ref(fhu_comp),
            fhu_cid.0,
            None,
            &mut aabbs,
        );
        assert_eq!(fhu_entries[0].aabb_count, 5);
        assert_eq!(
            fhu_entries[0].primitive_offset,
            CSG_LEAF_EXT_BIT | CSG_LEAF_PER_CELL_BIT
        );
        assert!(fhu_entries[0].extra_input.is_none());
        assert_eq!(aabbs.len(), 5);

        // C) Standalone 1x4x8 = 32-cell FINITE_REPEAT (city_bldg_win_8x4 pattern) -> SBT 12.
        let mut lib_standalone = CompiledLibrary::new();
        let win_cell = CsgNode::box3([0.1, 0.6, 0.5], mat, semantic::WINDOW)
            .union(CsgNode::box3([0.12, 0.05, 0.55], mat, sem).translated(0.0, 0.62, 0.0));
        let standalone_node = win_cell.repeat([1.0, 3.0, 2.5], [1, 4, 8]);
        let standalone_cid = lib_standalone
            .compile_single(&standalone_node, opt, 0)
            .expect("standalone repeat compiles");
        let standalone_comp = &lib_standalone.compounds[standalone_cid.0 as usize];
        let standalone_plan = compound_gas_plan(&lib_standalone, standalone_comp);
        assert!(
            matches!(
                standalone_plan,
                CompoundGasPlan::StandaloneRepeatCells { cell_count: 32, .. }
            ),
            "expected StandaloneRepeatCells(32), got {standalone_plan:?}"
        );
        assert_eq!(standalone_plan.sbt_offset(), CSG_SBT_UNION_OFFSET);
        let standalone_entries = pack_compound_batch_aabbs(
            &lib_standalone,
            std::slice::from_ref(standalone_comp),
            standalone_cid.0,
            None,
            &mut aabbs,
        );
        assert_eq!(standalone_entries[0].aabb_count, 32);
        assert_eq!(
            standalone_entries[0].primitive_offset,
            CSG_LEAF_EXT_BIT | CSG_LEAF_PER_CELL_BIT
        );
        assert_eq!(aabbs.len(), 32);

        // D) > 256-cell FINITE_REPEAT inside PURE_UNION falls back to PerRepeat (still off RPN).
        let mut lib_big = CompiledLibrary::new();
        let big_node = CsgNode::box3([0.5, 0.5, 0.5], mat, sem)
            .translated(0.0, 0.0, 20.0)
            .union(CsgNode::box3([0.2, 0.2, 0.2], mat, sem).repeat([1.0, 1.0, 1.0], [20, 15, 1]));
        let big_cid = lib_big
            .compile_single(&big_node, opt, 0)
            .expect("large repeat union compiles");
        let big_comp = &lib_big.compounds[big_cid.0 as usize];
        let big_plan = compound_gas_plan(&lib_big, big_comp);
        assert!(
            matches!(
                big_plan,
                CompoundGasPlan::PureUnionWithRepeats {
                    prim_count: 1,
                    repeat_mode: RepeatAabbMode::PerRepeat { .. },
                    repeat_aabb_count: 1,
                    ..
                }
            ),
            "expected PerRepeat fallback for 300-cell repeat, got {big_plan:?}"
        );
        let big_entries = pack_compound_batch_aabbs(
            &lib_big,
            std::slice::from_ref(big_comp),
            big_cid.0,
            None,
            &mut aabbs,
        );
        let big_extra = big_entries[0].extra_input.expect("extra repeat input");
        assert_eq!(big_extra.aabb_count, 1);
        assert_ne!(big_extra.primitive_offset & CSG_LEAF_EXT_BIT, 0);
        assert_eq!(big_extra.primitive_offset & CSG_LEAF_PER_CELL_BIT, 0);

        // E) SUBTRACT with FINITE_REPEAT (r2_finite_repeat pattern) stays GeneralRpn (SBT 8).
        let mut lib_sub = CompiledLibrary::new();
        let sub_node = CsgNode::box3([5.0, 5.0, 5.0], mat, sem)
            .subtract(CsgNode::box3([0.4, 0.4, 0.4], mat, sem).repeat([2.0, 2.0, 2.0], [3, 3, 1]));
        let sub_cid = lib_sub
            .compile_single(&sub_node, opt, 0)
            .expect("subtract repeat compiles");
        let sub_comp = &lib_sub.compounds[sub_cid.0 as usize];
        assert_eq!(compound_gas_plan(&lib_sub, sub_comp), CompoundGasPlan::GeneralRpn);
        assert_eq!(CompoundGasPlan::GeneralRpn.sbt_offset(), CSG_SBT_OFFSET);

        // F) SceneAnim prim track on either union compound or repeat child forces GeneralRpn.
        let rep_child_cid = lib_pure.repeats[0].child_compound;
        for animated_cid in [pure_cid.0, rep_child_cid] {
            let anim = SceneAnim {
                instance_spins: Vec::new(),
                prim_tracks: vec![CompoundPrimTrack {
                    compound_id: animated_cid,
                    prim_indices: vec![0],
                    rest_inv_xforms: vec![Mat3x4::IDENTITY.0],
                    pivot_local: [0.0; 3],
                    motion: PrimMotionKind::Oscillate {
                        delta_local: [0.0, 1.0, 0.0],
                        speed_rad_s: 1.0,
                        phase_rad: 0.0,
                    },
                }],
            };
            let anim_entries = pack_compound_batch_aabbs(
                &lib_pure,
                std::slice::from_ref(pure_comp),
                pure_cid.0,
                Some(&anim),
                &mut aabbs,
            );
            assert_eq!(anim_entries[0].sbt_offset, CSG_SBT_OFFSET);
            assert_eq!(anim_entries[0].aabb_count, 1);
            assert!(anim_entries[0].extra_input.is_none());
        }
    }

    #[test]
    fn road_terrain_tile_promotes_to_sub_patch_multi_aabb_bvh() {
        use csg_core::road_tile::{RoadTerrainTileData, RoadTileCurve};
        use csg_core::{CsgNode, HeightGrid, MaterialId, OptimizeConfig, semantic};

        let grid_nx: u32 = 20;
        let grid_nz: u32 = 13;
        let cell_m: f32 = 4.0;
        let origin = [-40.0_f32, -26.0_f32];
        let vnx = grid_nx + 1;
        let vnz = grid_nz + 1;
        // Flat low valley on the west half (y = 1.0) rising to a hill on the east half (y = 12.0)
        // so sub-patches receive distinct tight vertical upper bounds strictly below `y_max_eff`.
        let mut heights = vec![1.0_f32; (vnx * vnz) as usize];
        for iz in 0..vnz {
            for ix in 0..vnx {
                if ix >= 14 {
                    heights[(iz * vnx + ix) as usize] = 12.0;
                }
            }
        }
        let dem = HeightGrid::new(origin, [cell_m, cell_m], vnx, vnz, heights);
        let road = RoadTileCurve::line([-30.0, 0.0], [10.0, 0.0], 1.2, 1.2, 3.5);
        let tile = RoadTerrainTileData::from_dem_and_curves(dem, -2.0, vec![road]);
        let y_floor = tile.y_floor;
        let y_max_eff = tile.y_max_eff;

        let mut lib = CompiledLibrary::new();
        let node = CsgNode::road_terrain_tile(tile, MaterialId(37), semantic::GROUND);
        let cid = lib
            .compile_single(&node, OptimizeConfig::default(), 0)
            .expect("road terrain tile compiles");
        let comp = &lib.compounds[cid.0 as usize];

        let expected_cols = grid_nx.div_ceil(ROAD_PATCH_CELLS);
        let expected_rows = grid_nz.div_ceil(ROAD_PATCH_CELLS);
        assert_eq!((expected_cols, expected_rows), (3, 2));
        let expected_patches = (expected_cols * expected_rows) as usize;

        let plan = compound_gas_plan(&lib, comp);
        assert_eq!(
            plan,
            CompoundGasPlan::RoadTileSubPatches {
                prim_idx: 0,
                grid_nx,
                grid_nz,
                patch_shift: ROAD_PATCH_SHIFT_8,
                patch_cols: expected_cols,
                patch_rows: expected_rows,
            }
        );
        assert_eq!(plan.sbt_offset(), CSG_SBT_ROAD_OFFSET);
        assert_eq!(CSG_SBT_ROAD_OFFSET, 16);

        let sbt = vec![plan.sbt_offset()];
        let road_inst = GpuInstance {
            xform: Mat3x4::IDENTITY.0,
            compound_id: cid.0,
            user_id: 0,
            mat_override: MAT_OVERRIDE_NONE,
            flags: inst_flags::VISIBLE,
        };
        assert_eq!(
            evaluation_path_counts(&[road_inst], &sbt, &lib.compounds),
            [1, 0, 0, 0],
            "SBT 16 road tiles must count in the single-prim/road path bucket"
        );

        let mut aabbs = Vec::new();
        let entries = pack_compound_batch_aabbs(
            &lib,
            std::slice::from_ref(comp),
            cid.0,
            None,
            &mut aabbs,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].sbt_offset, CSG_SBT_ROAD_OFFSET);
        assert_eq!(entries[0].primitive_offset, 0);
        assert_eq!(entries[0].aabb_count, expected_patches);
        assert!(entries[0].extra_input.is_none());
        assert_eq!(aabbs.len(), expected_patches);

        let mut union_min = [f32::INFINITY; 3];
        let mut union_max = [f32::NEG_INFINITY; 3];
        let mut saw_tight_valley_patch = false;
        for aabb in &aabbs {
            for axis in 0..3 {
                assert!(aabb.min[axis].is_finite() && aabb.max[axis].is_finite());
                assert!(aabb.min[axis] < aabb.max[axis]);
                union_min[axis] = union_min[axis].min(aabb.min[axis]);
                union_max[axis] = union_max[axis].max(aabb.max[axis]);
            }
            assert!(
                aabb.min[1] <= y_floor + 1.0e-3 && aabb.min[1] >= y_floor - 1.0e-3,
                "patch bottom {} must match y_floor {}",
                aabb.min[1],
                y_floor
            );
            assert!(
                aabb.max[1] <= y_max_eff + 2.0e-4,
                "patch ymax {} must stay <= tile.y_max_eff {}",
                aabb.max[1],
                y_max_eff
            );
            if aabb.max[1] < y_max_eff - 5.0 {
                saw_tight_valley_patch = true;
            }
        }
        assert!(
            saw_tight_valley_patch,
            "west valley sub-patches must have tight patch_ymax strictly below east hill y_max_eff ({y_max_eff})"
        );
        let tile_max_x = origin[0] + (grid_nx as f32) * cell_m;
        let tile_max_z = origin[1] + (grid_nz as f32) * cell_m;
        assert!(union_min[0] <= origin[0] && union_max[0] >= tile_max_x);
        assert!(union_min[2] <= origin[1] && union_max[2] >= tile_max_z);

        // Multi-prim PURE_UNION containing a RoadTerrainTile must never route to SBT 10/12
        // (because raytracer.cu compiles SBT 10/11 & 12 with CSG_SKIP_ROAD_TILE_IN_PRIM_IDX).
        let mut lib_union = CompiledLibrary::new();
        let small_dem = HeightGrid::new([0.0, 0.0], [4.0, 4.0], 3, 3, vec![0.0; 9]);
        let small_tile = RoadTerrainTileData::from_dem_and_curves(small_dem, -1.0, Vec::new());
        let union_with_road = CsgNode::road_terrain_tile(small_tile, MaterialId(37), semantic::GROUND)
            .union(
                CsgNode::box3([1.0, 1.0, 1.0], MaterialId(1), semantic::BUILDING)
                    .translated(40.0, 0.0, 0.0),
            );
        let ucid = lib_union
            .compile_single(&union_with_road, OptimizeConfig::default(), 0)
            .expect("union with road tile compiles");
        assert_eq!(
            compound_gas_plan(&lib_union, &lib_union.compounds[ucid.0 as usize]),
            CompoundGasPlan::GeneralRpn
        );
    }

    #[test]
    fn opaque_first_hit_union_promotes_to_sbt_10_while_transmissive_stays_sbt_12() {
        use csg_core::{CsgNode, MaterialId, OptimizeConfig, semantic};

        let mats = vec![
            GpuMaterial::default(),
            GpuMaterial::matte([0.7, 0.7, 0.7], 0.8),
            GpuMaterial::metal([0.8, 0.8, 0.85], 0.25),
            GpuMaterial::dielectric([0.9, 0.96, 1.0], 1.52, 0.02, [0.08, 0.04, 0.02]),
            GpuMaterial::matte([0.1, 0.3, 0.4], 0.05).with_procedural(csg_scene::proc_kind::WATER),
        ];
        let opt = OptimizeConfig::default();

        // Overlapping 3-part strictly opaque union (`FIRST_HIT_UNION`).
        let mut lib_opaque = CompiledLibrary::new();
        let opaque_node = CsgNode::box3([1.0, 1.0, 1.0], MaterialId(1), semantic::BUILDING)
            .union(
                CsgNode::sphere(0.8, MaterialId(2), semantic::BUILDING).translated(0.5, 0.0, 0.0),
            )
            .union(
                CsgNode::cylinder(0.4, 1.2, MaterialId(1), semantic::BUILDING)
                    .translated(-0.5, 0.2, 0.0),
            );
        let ocid = lib_opaque
            .compile_single(&opaque_node, opt, 0)
            .expect("opaque overlap compiles");
        let ocomp = &lib_opaque.compounds[ocid.0 as usize];
        assert_ne!(ocomp.flags & compound_flags::FIRST_HIT_UNION, 0);
        assert_eq!(ocomp.flags & compound_flags::PURE_UNION, 0);

        // Without material table: conservatively stays FirstHitUnion (SBT 12).
        assert_eq!(
            compound_gas_plan_with_materials(&lib_opaque, ocomp, None).sbt_offset(),
            CSG_SBT_UNION_OFFSET
        );
        // With material table confirming every prim is strictly opaque: promotes to MultiAabbUnion (SBT 10).
        let plan_opaque = compound_gas_plan_with_materials(&lib_opaque, ocomp, Some(&mats));
        assert!(
            matches!(plan_opaque, CompoundGasPlan::MultiAabbUnion { count: 3, .. }),
            "expected opaque FIRST_HIT_UNION -> MultiAabbUnion(3), got {plan_opaque:?}"
        );
        assert_eq!(plan_opaque.sbt_offset(), CSG_SBT_PRIM_OFFSET);

        let mut aabbs = Vec::new();
        let entries = pack_compound_batch_aabbs_with_materials(
            &lib_opaque,
            std::slice::from_ref(ocomp),
            ocid.0,
            None,
            Some(&mats),
            &mut aabbs,
        );
        assert_eq!(entries[0].sbt_offset, CSG_SBT_PRIM_OFFSET);
        assert_eq!(entries[0].aabb_count, 3);

        // Overlapping union containing ANY transmissive glass or water prim MUST stay on SBT 12.
        for bad_mat in [MaterialId(3), MaterialId(4)] {
            let mut lib_tx = CompiledLibrary::new();
            let tx_node = CsgNode::box3([1.0, 1.0, 1.0], MaterialId(1), semantic::BUILDING).union(
                CsgNode::box3([0.8, 0.8, 0.8], bad_mat, semantic::WINDOW).translated(0.4, 0.0, 0.0),
            );
            let tcid = lib_tx
                .compile_single(&tx_node, opt, 0)
                .expect("transmissive overlap compiles");
            let tcomp = &lib_tx.compounds[tcid.0 as usize];
            let tplan = compound_gas_plan_with_materials(&lib_tx, tcomp, Some(&mats));
            assert!(
                matches!(tplan, CompoundGasPlan::FirstHitUnion { count: 2, .. }),
                "mat {bad_mat:?} overlap must stay FirstHitUnion (SBT 12), got {tplan:?}"
            );
            assert_eq!(tplan.sbt_offset(), CSG_SBT_UNION_OFFSET);
        }
    }

    #[test]
    fn csg_instance_base_mask_partitions_radiance_shadow_static_and_preserves_lines() {
        let static_shadow = inst_flags::VISIBLE | inst_flags::CAST_SHADOW;
        let m_ss = csg_instance_base_mask(static_shadow);
        assert_eq!(
            m_ss,
            sf::LINES_OCCLUDER_MASK | VIS_MASK_RADIANCE | VIS_MASK_SHADOW | VIS_MASK_STATIC
        );
        // Hidden category keeps only 0x80 (`LINES_OCCLUDER_MASK`), clearing 0x07.
        assert_eq!(
            sf::visibility_mask(m_ss, sf::InstanceFilter::Hidden),
            sf::LINES_OCCLUDER_MASK
        );

        // Non-shadow-caster clears bit 0x02 so RT Cores skip it on shadow rays in 0 SM cycles.
        let static_noshadow = inst_flags::VISIBLE;
        let m_sn = csg_instance_base_mask(static_noshadow);
        assert_ne!(m_sn & VIS_MASK_RADIANCE, 0);
        assert_eq!(m_sn & VIS_MASK_SHADOW, 0);
        assert_ne!(m_sn & VIS_MASK_STATIC, 0);
        assert_ne!(m_sn & sf::LINES_OCCLUDER_MASK, 0);

        // Dynamic traffic/crowd instances clear bit 0x04 so `__raygen__bake_sun_cols` skips them.
        for dyn_flag in [
            inst_flags::DYNAMIC,
            inst_flags::MOTION_BLUR,
            inst_flags::CROWD_BONE,
        ] {
            let m_dyn = csg_instance_base_mask(inst_flags::VISIBLE | inst_flags::CAST_SHADOW | dyn_flag);
            assert_ne!(m_dyn & VIS_MASK_RADIANCE, 0);
            assert_ne!(m_dyn & VIS_MASK_SHADOW, 0);
            assert_eq!(m_dyn & VIS_MASK_STATIC, 0);
            assert_eq!(
                sf::visibility_mask(m_dyn, sf::InstanceFilter::Hidden),
                sf::LINES_OCCLUDER_MASK
            );
        }
    }

    #[test]
    fn flat_coastal_road_tile_promotes_to_16x16_sub_patches_with_high_bit_tag() {
        use csg_core::road_tile::{RoadTerrainTileData, RoadTileCurve};
        use csg_core::{CsgNode, HeightGrid, MaterialId, OptimizeConfig, semantic};

        let grid_nx: u32 = 36;
        let grid_nz: u32 = 20;
        let vnx = grid_nx + 1;
        let vnz = grid_nz + 1;
        // Flat coastal elevation (0.4..0.9 m -> relief < 2.5 m), matching Marina del Rey.
        let heights: Vec<f32> = (0..(vnx * vnz))
            .map(|i| 0.4 + 0.5 * ((i % 7) as f32 / 6.0))
            .collect();
        let dem = HeightGrid::new([-72.0, -40.0], [4.0, 4.0], vnx, vnz, heights);
        let road = RoadTileCurve::line([-60.0, 0.0], [60.0, 0.0], 0.6, 0.6, 3.5);
        let tile = RoadTerrainTileData::from_dem_and_curves(dem, -2.0, vec![road]);

        let mut lib = CompiledLibrary::new();
        let node = CsgNode::road_terrain_tile(tile, MaterialId(37), semantic::GROUND);
        let cid = lib
            .compile_single(&node, OptimizeConfig::default(), 0)
            .expect("flat coastal road tile compiles");
        let comp = &lib.compounds[cid.0 as usize];

        let expected_cols = grid_nx.div_ceil(1 << ROAD_PATCH_SHIFT_16);
        let expected_rows = grid_nz.div_ceil(1 << ROAD_PATCH_SHIFT_16);
        assert_eq!((expected_cols, expected_rows), (3, 2));

        let plan = compound_gas_plan(&lib, comp);
        assert_eq!(
            plan,
            CompoundGasPlan::RoadTileSubPatches {
                prim_idx: 0,
                grid_nx,
                grid_nz,
                patch_shift: ROAD_PATCH_SHIFT_16,
                patch_cols: expected_cols,
                patch_rows: expected_rows,
            }
        );

        let mut aabbs = Vec::new();
        let entries = pack_compound_batch_aabbs(
            &lib,
            std::slice::from_ref(comp),
            cid.0,
            None,
            &mut aabbs,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].sbt_offset, CSG_SBT_ROAD_OFFSET);
        assert_eq!(entries[0].primitive_offset, CSG_ROAD_PATCH_16_BIT);
        assert_eq!(entries[0].aabb_count, (expected_cols * expected_rows) as usize);
        assert_eq!(aabbs.len(), (expected_cols * expected_rows) as usize);
    }

    #[test]
    fn gpu_scene_lru_enforces_two_slots_vram_budget_and_pre_upload_eviction() {
        let mib = 1024 * 1024;
        let key_a = CsgSceneKey { scene_idx: 1, ..Default::default() };
        let key_b = CsgSceneKey { scene_idx: 2, ..Default::default() };
        let key_c = CsgSceneKey { scene_idx: 3, ..Default::default() };

        let mut cache: GpuSceneLru<&'static str> =
            GpuSceneLru::new(GPU_SCENE_CACHE_MAX_SLOTS, GPU_SCENE_CACHE_MAX_BYTES);

        // Switch A -> B: A is cached (40 MiB); B uploads (40 MiB) -> A stays cached.
        cache.insert(key_a, 40 * mib, "A");
        cache.evict_for_active(40 * mib);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.total_bytes(), 40 * mib);

        // Hot-switch B -> A: save B, take A -> cache hit with B retained.
        cache.insert(key_b, 40 * mib, "B");
        assert_eq!(cache.take(key_a), Some("A"));
        assert_eq!(cache.len(), 1);

        // Switch A -> C (3rd scene): save A (cache now holds [A, B]); before uploading C,
        // `evict_for_active` must evict B so at most 1 inactive + 1 active (= 2 slots) stay live.
        cache.insert(key_a, 40 * mib, "A");
        assert_eq!(cache.len(), 2);
        cache.evict_for_active(40 * mib);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.take(key_b), None, "LRU scene B must be evicted before uploading C");
        assert_eq!(cache.take(key_a), Some("A"), "MRU scene A stays resident");

        // VRAM budget check: 90 MiB incoming evicts an 50 MiB cached scene (90 + 50 > 128 MiB).
        cache.insert(key_c, 50 * mib, "C");
        cache.evict_for_active(90 * mib);
        assert_eq!(cache.len(), 0);
        assert_eq!(cache.total_bytes(), 0);
    }
}
