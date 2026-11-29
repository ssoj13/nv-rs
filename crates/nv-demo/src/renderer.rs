//! Asynchronous OptiX 9 path-tracing worker thread communicating with the 60 Hz UI via `appbus`.
//!
//! What: compiles and hot-reloads `raytracer.cu` + `tonemap.cu`, owns the [`OptixRig`] GPU state
//! (uncompacted persistent IAS, `CsgGpuHost`, `GpuFramePlan` crowd/camera backends, OptiX AI
//! denoiser, cuFFT bloom, GPU overlays, 32 B GPU pick rig, IS counters, SDG burst/JSON export),
//! and publishes live [`SceneBuildProgress`] snapshots during startup compile, shader reload,
//! CSG scene rebuilds, and IAS builds.
//! Why: isolates all CUDA/OptiX compilation, scene construction, and ray-tracing work from the
//! winit/`egui` presentation thread so UI interaction and progress animation stay responsive at
//! 60 Hz with a single end-of-frame stream fence per rendered frame.
//! How: waits on [`AppBus::render_wake`], consumes coalesced [`crate::app_events::RenderStateSnapshot`] + discrete
//! [`RenderControl`] commands, executes one uninterrupted GPU stream burst per frame
//! (`IAS/Crowd/Camera/Ocean -> OptiX RT (752 B LaunchParams) -> Denoiser -> Bloom -> Tonemap/Overlay`),
//! and emits [`RenderEvent`]s (`FrameReady`, `PhaseChanged`, `SceneMetaUpdated`, `Fatal`, etc.).
//! Uses: `optix`, `cuda_core`, `cuda_bindings`, `appbus`, `csg_scene`, `crate::app_events`,
//! `crate::csg_scene_host`, `crate::cuda_crowd`, `crate::cuda_camera`, `crate::cuda_ocean`,
//! `crate::fft_bloom`, `crate::gpu_export`, `crate::overlay`, `crate::pick`, `crate::profiler`,
//! `crate::semantic_filter`, `crate::wireframe`.
//! Used by: `crate::main`, `crate::ui`, `crate::persist`, `crate::bench`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, c_void};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use appbus::downcast_event;
use bytemuck::{Pod, Zeroable};
use cuda_bindings as cu;
use cuda_core::{Context as CudaContext, DeviceBuffer, Stream};
use optix::{
    Aabb, Accel, AovType, BuildOptions, CustomPrimitives, Denoiser, DenoiserModel, DenoiserOptions,
    DeviceContext, GeometryFlags, Guides, HitGroup, Image, Instance, InstanceBuffer, Layer,
    LinkOptions, MicromapCount, MicromapDesc, MicromapFormat, MicromapIndices, MicromapOptions,
    MicromapUse, Module, ModuleOptions, OpacityMicromapArray, Params as DenoiserParams, Pipeline,
    PipelineOptions, ProgramGroup, SbtRecord, Scratch, ShaderBindingTable, StackSizes,
    TriangleMesh, micro_to_base_bary,
};

use crate::app_events::{
    AppBus, EnginePhase, ExvRecordTelemetry, OceanMode, OceanParams, PossessAdas, PossessInfo,
    RenderControl, RenderEvent, SceneBuildProgress, SimTelemetry, SmartViewResult,
    fast_preview_budget,
};
use crate::csg_scene_host::{
    CsgCameraParams, CsgGpuHost, CsgSceneKey, CsgStats, CsgSyncResult, SdgExportFrame, csg_flags,
};
use crate::cuda_cache::{CacheFrameInput, GpuRayCache, SUN_COL_DIM};
use crate::cuda_camera::GpuCameraComposer;
use crate::cuda_crowd::{CrowdLodParams, CudaCrowdBackend, GpuScatterTarget};
use crate::cuda_ocean::{CudaOcean, pack_ocean_uniforms};
use crate::cuda_traffic::{CudaTrafficBackend, TrafficScatterBindingPod, TrafficScatterTarget};
use crate::exv_export::{
    ExvClipMetadata, ExvFrameBuffers, ExvProfile, ExvRecorder, ExvRouting, build_exv_meta,
    hybrid_temp_mp4_path,
};
use crate::fft_bloom::FftBloomPass;
use crate::gpu_export::{
    SourcePixelFormat, VideoProfile, VideoRecorder, save_jpeg_from_rgba8,
};
use crate::profiler::GpuPassProfiler;
use crate::semantic_filter as sf;
use crate::sdg_export::{
    ActiveCrowdBackend, ActiveSdgOccluder, ActiveTrafficBackend, CrowdBackend, SdgBurstFrameEntry,
    SdgBurstManifest, SdgExrFrame, SdgOccluderBackend, TrafficBackend, write_sdg_exr_atomic,
    write_sdg_manifest_atomic,
};
use csg_actors::{
    CsgRayOccluder, KeypointVis, RayOccluder, SdgCamera, Vec3 as ActorVec3, extract_sdg_frame,
};
use csg_scene::camera_gpu::{
    CAM_FAULT_NONE, CAM_FLAG_RESET_HISTORY, CameraModePod, CameraRecordPod, quat_forward_up,
};
use csg_scene::traffic_gpu::TRAFFIC_SLOTS_PER_VEHICLE;
use csg_scene::{
    CpuViewProber, PackedGpuScene, ProbeBackendKind, ProbeSample, SmartViewSelector,
    ViewCandidate, ViewProbeBackend, ViewScore, WgpuViewProber, WorldScene, score_probe_grid,
};

#[cfg(has_embedded_ptx)]
const EMBEDDED_RAYTRACER_PTX: &str = concat!(
    include_str!(concat!(env!("OUT_DIR"), "/raytracer.ptx")),
    "\0"
);
#[cfg(has_embedded_ptx)]
const EMBEDDED_CSG_SDF_PTX: &str = concat!(
    include_str!(concat!(env!("OUT_DIR"), "/csg_sdf.ptx")),
    "\0"
);
#[cfg(has_embedded_ptx)]
const EMBEDDED_TONEMAP_PTX: &str =
    concat!(include_str!(concat!(env!("OUT_DIR"), "/tonemap.ptx")), "\0");

#[cfg(not(has_embedded_ptx))]
const RAYTRACER_CU: &str = include_str!("../shaders/raytracer.cu");
#[cfg(not(has_embedded_ptx))]
const CSG_SDF_CU: &str = include_str!("../shaders/csg_sdf.cu");
#[cfg(not(has_embedded_ptx))]
// NVRTC has no include path here: the overlay record header is prepended, and tonemap.cu skips
// its `#include "overlay_segment.cuh"` when the header guard is already defined.
const TONEMAP_CU: &str = concat!(
    include_str!("../shaders/overlay_segment.cuh"),
    include_str!("../shaders/tonemap.cu")
);

/// Directory holding `nv-demo` `.cu`/`.cuh` shaders (`launch_params.cuh`, `raytracer.cu`, `csg_sdf.cu`).
const SHADERS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/shaders");

/// Embedded fallback contents of `launch_params.cuh` for PTX cache hashing.
const LAUNCH_PARAMS_CUH: &str = include_str!("../shaders/launch_params.cuh");

/// Absolute path of `launch_params.cuh` read for PTX cache invalidation during `ReloadShader`.
const LAUNCH_PARAMS_CUH_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/launch_params.cuh");

/// Absolute path of `cache_desc.cuh` read for PTX cache invalidation during `ReloadShader`.
const CACHE_DESC_CUH_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/cache_desc.cuh");

/// Absolute path of the ray-tracing shader read by `ReloadShader`, independent of the working
/// directory the binary was launched from.
const RAYTRACER_CU_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/raytracer.cu");

/// Absolute path of the strict-FP32 smooth-Boolean SDF intersection shader read by `ReloadShader`.
const CSG_SDF_CU_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/csg_sdf.cu");

/// One DLSS quality preset: the persisted/UI `id` (`DemoSettings::dlss_quality`), its label, and the
/// NGX mode it selects.
pub struct DlssQualityMode {
    pub id: u32,
    pub label: &'static str,
    pub ngx: ngx::DlssPerfQuality,
}

/// The selectable DLSS presets in UI cycle order (id `4`, `UltraQuality`, is unsupported by the DLSS
/// 3.x+ runtime and absent).
pub const DLSS_QUALITY_MODES: [DlssQualityMode; 5] = [
    DlssQualityMode { id: 0, label: "Ultra Perf", ngx: ngx::DlssPerfQuality::UltraPerformance },
    DlssQualityMode { id: 1, label: "Performance", ngx: ngx::DlssPerfQuality::MaxPerf },
    DlssQualityMode { id: 2, label: "Balanced", ngx: ngx::DlssPerfQuality::Balanced },
    DlssQualityMode { id: 3, label: "Quality", ngx: ngx::DlssPerfQuality::MaxQuality },
    DlssQualityMode { id: 5, label: "DLAA", ngx: ngx::DlssPerfQuality::Dlaa },
];

/// Steps `current` forward (`delta > 0`) or backward (`delta < 0`) through `all`, visiting only
/// items for which `is_available` returns `true` and wrapping around cleanly even when unavailable
/// entries sit in the middle of the list.
///
/// Returns `current` unchanged when `delta == 0`, `all` is empty, or no entry is available.
pub fn step_available<T: Copy + PartialEq>(
    all: &[T],
    current: T,
    delta: i32,
    is_available: impl Fn(T) -> bool,
) -> T {
    if delta == 0 || all.is_empty() {
        return current;
    }
    let len = all.len() as i32;
    let dir = delta.signum();
    let steps = delta.unsigned_abs() as usize;
    let mut idx = all
        .iter()
        .position(|&v| v == current)
        .map(|i| i as i32)
        .unwrap_or(if dir > 0 { len - 1 } else { 0 });
    let mut resolved = current;
    for _ in 0..steps {
        let mut found = false;
        for _ in 0..all.len() {
            idx = (idx + dir).rem_euclid(len);
            let cand = all[idx as usize];
            if is_available(cand) {
                resolved = cand;
                found = true;
                break;
            }
        }
        if !found {
            return current;
        }
    }
    resolved
}

/// Active AI denoising / upscaling mode (SSOT over `DemoSettings::{denoiser_on, dlss_on, dlss_rr_on}`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AiMode {
    /// Raw path tracing without AI denoising or upscaling.
    #[default]
    Off,
    /// OptiX built-in AI denoiser.
    Optix,
    /// NVIDIA DLSS Super Resolution upscaler (`nvngx_dlss.dll`).
    DlssSr,
    /// NVIDIA DLSS Ray Reconstruction denoiser + upscaler (`nvngx_dlssd.dll`).
    DlssRr,
}

/// Runtime availability of optional NGX AI modes on the active GPU/driver/runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiCapabilities {
    /// `true` when DLSS Super Resolution (`SuperSampling.Available`) is usable.
    pub dlss_sr: bool,
    /// `true` when DLSS Ray Reconstruction (`SuperSamplingDenoising.Available`) is usable.
    pub dlss_rr: bool,
}

impl AiCapabilities {
    /// Returns `true` if `mode` can be activated on this host (`Off` and `Optix` are always supported).
    #[inline]
    pub const fn supports(self, mode: AiMode) -> bool {
        match mode {
            AiMode::Off | AiMode::Optix => true,
            AiMode::DlssSr => self.dlss_sr,
            AiMode::DlssRr => self.dlss_rr,
        }
    }
}

impl AiMode {
    /// Canonical UI cycle order for the `AI` button.
    pub const ALL: [Self; 4] = [Self::Off, Self::Optix, Self::DlssSr, Self::DlssRr];

    /// Short UI button label.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Optix => "OptiX",
            Self::DlssSr => "DLSS SR",
            Self::DlssRr => "DLSS RR",
        }
    }

    /// Steps to the next (`delta > 0`) or previous (`delta < 0`) mode supported by `caps`.
    #[inline]
    pub fn step(self, delta: i32, caps: AiCapabilities) -> Self {
        step_available(&Self::ALL, self, delta, |m| caps.supports(m))
    }
}

/// Index of `Quality` in [`DLSS_QUALITY_MODES`], used for an unknown persisted id.
pub const DLSS_QUALITY_DEFAULT_IDX: usize = 3;

/// Index into [`DLSS_QUALITY_MODES`] of preset `id`; an unknown id selects `Quality`.
pub fn dlss_quality_index(id: u32) -> usize {
    DLSS_QUALITY_MODES
        .iter()
        .position(|m| m.id == id)
        .unwrap_or(DLSS_QUALITY_DEFAULT_IDX)
}

pub const DEFAULT_W: u32 = 896;
pub const DEFAULT_H: u32 = 512;

/// Aligns width to a multiple of 64 (256-byte `wgpu` row alignment) and height to even.
pub fn align_render_size(vp_w: f32, vp_h: f32, scale: f32) -> (u32, u32) {
    let w = ((vp_w * scale).round() as i32).clamp(256, 3840) as u32;
    let h = ((vp_h * scale).round() as i32).clamp(144, 2160) as u32;
    let w_aligned = (w & !63).max(256);
    let h_aligned = (h & !1).max(144);
    (w_aligned, h_aligned)
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LaunchParams {
    out_color_f32: u64,
    out_albedo_f32: u64,
    out_normal_f32: u64,
    handle: u64,
    width: u32,
    height: u32,
    frame_index: u32,
    spp: u32,
    cam_pos: [f32; 4],
    cam_forward: [f32; 4],
    cam_right: [f32; 4],
    cam_up: [f32; 4],
    sun_dir: [f32; 4],
    fractal_p0: [f32; 4],
    fractal_p1: [f32; 4],
    fractal_p2: [f32; 4],
    fractal_p3: [f32; 4],
    /// `env_params` slots `0..4` of the crossfade source sky `sky_mode_from` (zero outside a fade).
    env_from_lo: [f32; 4],
    fractal_r0: [f32; 4],
    fractal_r1: [f32; 4],
    time: f32,
    enable_shadows: u32,
    fractal_kind: u32,
    bounces: u32,
    floor_params: [f32; 4],
    /// `[sky_intensity, unread, horizon_haze, sky_mode]`; `raytracer.cu` never reads `[1]`.
    sky_params: [f32; 4],
    accum_count: u32,
    enable_ser: u32,
    sky_mode_from: u32,
    sky_blend: f32,
    out_motion_f32: u64,
    out_depth_f32: u64,
    prev_cam_pos: [f32; 4],
    prev_cam_forward: [f32; 4],
    prev_cam_right: [f32; 4],
    prev_cam_up: [f32; 4],
    /// `env_params` slots `4..8` of the crossfade source sky `sky_mode_from` (zero outside a fade).
    env_from_hi: [f32; 4],
    /// `[ior, absorption, roughness, unread]`; `raytracer.cu` never reads `[3]`.
    glass_params: [f32; 4],
    aov_mode: u32,
    jitter_x: f32,
    jitter_y: f32,
    /// Pixel whose primary ray writes the pick record, `x | y << 16`; [`crate::pick::PICK_NONE`]
    /// = no pick this launch.
    pick_px: u32,
    env_params: [f32; 8],
    out_diffuse_albedo_f32: u64,
    out_spec_albedo_f32: u64,
    csg_compounds: u64,
    csg_ops: u64,
    csg_prims: u64,
    csg_aux_planes: u64,
    csg_guard_aabbs: u64,
    csg_repeats: u64,
    csg_materials: u64,
    csg_instances: u64,
    csg_instance_count: u32,
    csg_material_count: u32,
    csg_compound_count: u32,
    csg_flags: u32,
    csg_wetness: f32,
    csg_traffic_time: f32,
    camera_projection: u32,
    probe_grid_wh: u32,
    probe_candidates: u64,
    probe_samples: u64,
    csg_prev_xforms: u64,
    out_semantic_u32: u64,
    out_instance_u32: u64,
    sdg_ray_queries: u64,
    sdg_ray_results: u64,
    sdg_ray_count: u32,
    /// Valid entries of `classic_motion`.
    classic_motion_count: u32,
    /// Device pointer to `[f32; 12]` row-major 3x4 "current world -> previous world" transforms,
    /// one per classic (non-CSG) IAS instance, indexed by bits `16..24` of its instance id
    /// ([`ClassicMotion`]); `0` disables classic object motion.
    classic_motion: u64,
    /// Device pointer to one `NvPickRecord` (`crate::pick::PickRecordPod`), written by the raygen
    /// thread of `pick_px`; `0` = no pick buffer.
    pick_record: u64,
    /// Device pointer to the intersection counters (`crate::is_counters`, `IS_WORDS` u64);
    /// `0` = counting off for the whole launch (one uniform branch per call site).
    is_counters: u64,
    /// Semantic ids not rendered (bit `s` = id `s`; `crate::semantic_filter`); `0` = all shown.
    hidden_semantics: u64,
    /// Device bitset over the CSG instance slots: bit set = the instance is partially hidden and
    /// its intersection program rejects per hit; clear = unaffected, the reject test is skipped
    /// (`semantic_filter::fill_partial_bits`). `0` = every instance partial. Read only while
    /// `hidden_semantics != 0`.
    csg_sem_partial: u64,
    /// Parallel per-slot packed procedural sign-text handles (`u32[csg_instance_count]`),
    /// `0` when empty or unuploaded.
    csg_instance_text: u64,
    /// Flat deduplicated ASCII byte pool for `CSG_PROC_SIGN_TEXT` (`u8[csg_sign_text_len]`),
    /// `0` when empty.
    csg_sign_text_bytes: u64,
    /// Byte length of [`Self::csg_sign_text_bytes`].
    csg_sign_text_len: u32,
    /// Explicit 16-byte alignment padding (`0`).
    _pad_sign_text: u32,
    /// Device pointer to 3-cascade 256x256 packed cuFFT ocean tiles (`float4[3 * 256 * 256]`),
    /// `0` when analytical fallback is active or before initialization.
    ocean_cascades_ptr: u64,
    /// Device pointer to 128-byte `NvCacheDesc` (L1.1 World-Space Radiance Hash Cache +
    /// L1.2 Sun-Visibility Cache), `0` when caches are disabled.
    cache_desc_ptr: u64,
    /// `[wind_speed_mps, wind_dir_rad, choppiness, swell]`.
    ocean_params_a: [f32; 4],
    /// `[foam_amount, clarity_depth_m, cascade_dim, use_cufft_flag]`.
    ocean_params_b: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<LaunchParams>() == 752);
const _: () = assert!(std::mem::offset_of!(LaunchParams, ocean_params_b) == 736);
const _: () = assert!(std::mem::offset_of!(LaunchParams, ocean_params_a) == 720);
const _: () = assert!(std::mem::offset_of!(LaunchParams, cache_desc_ptr) == 712);
const _: () = assert!(std::mem::offset_of!(LaunchParams, ocean_cascades_ptr) == 704);
const _: () = assert!(std::mem::offset_of!(LaunchParams, csg_sign_text_len) == 696);
const _: () = assert!(std::mem::offset_of!(LaunchParams, csg_sign_text_bytes) == 688);
const _: () = assert!(std::mem::offset_of!(LaunchParams, csg_instance_text) == 680);
const _: () = assert!(std::mem::offset_of!(LaunchParams, csg_sem_partial) == 672);
const _: () = assert!(std::mem::offset_of!(LaunchParams, hidden_semantics) == 664);
const _: () = assert!(std::mem::offset_of!(LaunchParams, is_counters) == 656);
const _: () = assert!(std::mem::offset_of!(LaunchParams, pick_px) == 428);
const _: () = assert!(std::mem::offset_of!(LaunchParams, pick_record) == 648);
const _: () = assert!(std::mem::offset_of!(LaunchParams, csg_prev_xforms) == 592);
const _: () = assert!(std::mem::offset_of!(LaunchParams, out_semantic_u32) == 600);
const _: () = assert!(std::mem::offset_of!(LaunchParams, out_instance_u32) == 608);
const _: () = assert!(std::mem::offset_of!(LaunchParams, sdg_ray_queries) == 616);
const _: () = assert!(std::mem::offset_of!(LaunchParams, sdg_ray_results) == 624);
const _: () = assert!(std::mem::offset_of!(LaunchParams, sdg_ray_count) == 632);
const _: () = assert!(std::mem::offset_of!(LaunchParams, classic_motion_count) == 636);
const _: () = assert!(std::mem::offset_of!(LaunchParams, classic_motion) == 640);
const _: () = assert!(std::mem::offset_of!(LaunchParams, env_from_lo) == 192);
const _: () = assert!(std::mem::offset_of!(LaunchParams, env_from_hi) == 384);

/// Most orbiting glass spheres the classic stage instances.
const MAX_SATELLITES: usize = 24;
/// Classic IAS instances: floor, fractal, up to [`MAX_SATELLITES`] spheres, neon, OMM halo.
const CLASSIC_MOTION_SLOTS: usize = MAX_SATELLITES + 4;
/// Bytes of the device classic motion table (`[f32; 12]` per slot).
const CLASSIC_MOTION_BYTES: usize = CLASSIC_MOTION_SLOTS * std::mem::size_of::<[f32; 12]>();
/// Bit position of the classic slot index inside a classic instance id (`raytracer.cu` reads bits
/// `16..24`; bits `0..8` are the slot kind, `8..16` the sphere hue).
const CLASSIC_SLOT_SHIFT: u32 = 16;
const _: () = assert!(CLASSIC_MOTION_SLOTS <= 0xFF);

const IDENTITY_3X4: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];

/// Row-major 3x4 object-to-world transforms of the classic IAS instances, in IAS order, keyed by
/// their instance ids; one snapshot per rendered frame feeds the classic object motion (GPU:D03).
#[derive(Clone, Copy, Debug, PartialEq)]
struct ClassicXforms {
    len: usize,
    ids: [u32; CLASSIC_MOTION_SLOTS],
    xforms: [[f32; 12]; CLASSIC_MOTION_SLOTS],
}

impl Default for ClassicXforms {
    fn default() -> Self {
        Self {
            len: 0,
            ids: [0; CLASSIC_MOTION_SLOTS],
            xforms: [IDENTITY_3X4; CLASSIC_MOTION_SLOTS],
        }
    }
}

impl ClassicXforms {
    /// Snapshot of `classic` (the classic prefix of the IAS instance list, at most
    /// [`CLASSIC_MOTION_SLOTS`] long by construction in [`build_ias_into`]).
    fn capture(classic: &[Instance]) -> Self {
        let mut out = Self::default();
        for (slot, inst) in classic.iter().take(CLASSIC_MOTION_SLOTS).enumerate() {
            out.ids[slot] = inst.id;
            out.xforms[slot] = inst.transform;
        }
        out.len = classic.len().min(CLASSIC_MOTION_SLOTS);
        out
    }

    /// Fills `out[..n]` with the "current world -> previous world" transform of each current
    /// instance (`prev * self^-1`) and returns `n`. An instance whose slot in `prev` holds a
    /// different id (the instance list changed) or whose current transform is singular gets the
    /// identity, i.e. no object motion, which is the most that can be said without history.
    fn motion_to(&self, prev: &Self, out: &mut [[f32; 12]; CLASSIC_MOTION_SLOTS]) -> u32 {
        let same_layout = prev.len == self.len;
        for (slot, row) in out.iter_mut().enumerate().take(self.len) {
            *row = if same_layout && prev.ids[slot] == self.ids[slot] {
                let cur = affine_from_rows(&self.xforms[slot]);
                if cur.matrix3.determinant().abs() > 1e-12 {
                    rows_from_affine(&(affine_from_rows(&prev.xforms[slot]) * cur.inverse()))
                } else {
                    IDENTITY_3X4
                }
            } else {
                IDENTITY_3X4
            };
        }
        self.len as u32
    }
}

fn affine_from_rows(m: &[f32; 12]) -> glam::Affine3A {
    glam::Affine3A::from_cols(
        glam::Vec3A::new(m[0], m[4], m[8]),
        glam::Vec3A::new(m[1], m[5], m[9]),
        glam::Vec3A::new(m[2], m[6], m[10]),
        glam::Vec3A::new(m[3], m[7], m[11]),
    )
}

fn rows_from_affine(a: &glam::Affine3A) -> [f32; 12] {
    let (x, y, z, t) = (a.matrix3.x_axis, a.matrix3.y_axis, a.matrix3.z_axis, a.translation);
    [x.x, y.x, z.x, t.x, x.y, y.y, z.y, t.y, x.z, y.z, z.z, t.z]
}

/// Bytes of one [`LaunchUpload`] block: `LaunchParams`, then the classic motion table.
const LAUNCH_UPLOAD_BYTES: usize = std::mem::size_of::<LaunchParams>() + CLASSIC_MOTION_BYTES;

/// Page-locked staging for the per-launch uploads (`LaunchParams` and the classic motion table),
/// so they are stream-ordered `cuMemcpyHtoDAsync` copies instead of `copy_from_host`, which
/// synchronises the stream on every call.
///
/// The block is rewritten only after `done` (recorded behind the last copies out of it) has
/// completed. With one render launch per frame behind the frame fence that wait returns at once;
/// it blocks only when a second upload (probe / SDG launch, shutter subframe) arrives before the
/// stream reached the first one's copy.
struct LaunchUpload {
    host: cuda_core::PinnedHostBuffer<u8>,
    done: cuda_core::Event,
}

impl LaunchUpload {
    fn new(cuda: &Arc<CudaContext>) -> Result<Self, String> {
        let host = cuda_core::PinnedHostBuffer::zeroed(cuda, LAUNCH_UPLOAD_BYTES)
            .map_err(|e| format!("LaunchParams pinned staging alloc failed: {e}"))?;
        let done = cuda
            .new_event_with_flags(None)
            .map_err(|e| format!("LaunchParams upload event creation failed: {e}"))?;
        Ok(Self { host, done })
    }

    /// Enqueues `lp -> params_dst` and, when given, `classic -> classic_dst` on `stream`.
    fn upload(
        &mut self,
        stream: &Stream,
        lp: &LaunchParams,
        params_dst: &mut DeviceBuffer<u8>,
        classic: Option<(&[[f32; 12]; CLASSIC_MOTION_SLOTS], &mut DeviceBuffer<u8>)>,
    ) -> Result<(), String> {
        self.done
            .synchronize()
            .map_err(|e| format!("LaunchParams staging wait failed: {e}"))?;
        let queued = self.enqueue(stream, lp, params_dst, classic).and_then(|()| {
            self.done
                .record(stream)
                .map_err(|e| format!("LaunchParams upload event record failed: {e}"))
        });
        if let Err(e) = queued {
            // `done` does not cover what was queued, so the next upload could not wait for it:
            // drain the stream before the staging block can be rewritten.
            stream
                .synchronize()
                .map_err(|s| format!("{e}; stream sync failed: {s}"))?;
            return Err(e);
        }
        Ok(())
    }

    fn enqueue(
        &mut self,
        stream: &Stream,
        lp: &LaunchParams,
        params_dst: &mut DeviceBuffer<u8>,
        classic: Option<(&[[f32; 12]; CLASSIC_MOTION_SLOTS], &mut DeviceBuffer<u8>)>,
    ) -> Result<(), String> {
        const LP: usize = std::mem::size_of::<LaunchParams>();
        // `copy_from_host_async_unchecked` panics on a length mismatch; report it instead.
        if params_dst.len() != LP
            || classic
                .as_ref()
                .is_some_and(|(_, dst)| dst.len() != CLASSIC_MOTION_BYTES)
        {
            return Err("launch upload destination has the wrong size".to_string());
        }
        self.host.as_mut_slice()[..LP].copy_from_slice(bytemuck::bytes_of(lp));
        // SAFETY: `host[..LP]` is page-locked memory owned by `self`; `upload` does not rewrite
        // it before `done`, recorded behind this copy, has completed (or the stream drained),
        // and `Drop` waits for `done` before freeing it.
        unsafe { params_dst.copy_from_host_async_unchecked(stream, &self.host.as_slice()[..LP]) }
            .map_err(|e| format!("LaunchParams upload failed: {e}"))?;
        if let Some((table, classic_dst)) = classic {
            self.host.as_mut_slice()[LP..].copy_from_slice(bytemuck::cast_slice(table));
            // SAFETY: as above, for the classic table bytes `host[LP..]`.
            unsafe {
                classic_dst.copy_from_host_async_unchecked(stream, &self.host.as_slice()[LP..])
            }
            .map_err(|e| format!("classic motion table upload failed: {e}"))?;
        }
        Ok(())
    }
}

impl Drop for LaunchUpload {
    fn drop(&mut self) {
        // The copies out of the staging block must have read it before it is freed.
        self.host.context().record_err(self.done.synchronize());
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
struct GpuSdgRayQuery {
    origin_tmin: [f32; 4],
    dir_tmax: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<GpuSdgRayQuery>() == 32);

/// Optical sensor projection model for primary ray generation (the GPU pick uses the same rays).
#[repr(u32)]
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum CameraProjection {
    /// Standard rectilinear pinhole perspective camera.
    #[default]
    Pinhole = 0,
    /// 180-degree equidistant automotive fisheye inscribed in the viewport.
    Fisheye180 = 1,
    /// 360 x 180 equirectangular panoramic camera (ideal for Robotaxi Roof LiDAR).
    Equirect360 = 2,
    /// 360-degree cylindrical slit-scan / pushbroom panorama (vertical lines remain straight).
    SlitCam = 3,
}

impl CameraProjection {
    /// All supported optical sensor projections in UI order.
    pub const ALL: [Self; 4] = [
        Self::Pinhole,
        Self::Fisheye180,
        Self::Equirect360,
        Self::SlitCam,
    ];

    /// Short UI label for toolbar and HUD badges.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pinhole => "Pinhole",
            Self::Fisheye180 => "Fisheye 180°",
            Self::Equirect360 => "360° Equirect",
            Self::SlitCam => "360° Slit",
        }
    }

    /// Returns `true` when this projection can observe geometry outside a narrow forward frustum.
    #[inline]
    pub const fn is_omnidirectional(self) -> bool {
        !matches!(self, Self::Pinhole)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
struct GpuProbeCandidate {
    eye: [f32; 4],
    forward: [f32; 4],
    right: [f32; 4],
    up: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<GpuProbeCandidate>() == 64);

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EnvSettings {
    // Day Sky (0) & Sunset (1)
    pub cloud_cover: f32,
    pub cloud_density: f32,
    // Studio Softbox (2)
    pub softbox_power: f32,
    pub softbox_softness: f32,
    // Deep Nebula (3)
    pub nebula_density: f32,
    pub nebula_contrast: f32,
    pub nebula_dust: f32,
    pub nebula_scale: f32,
    // Starfield (Deep Nebula & Offscreen Colonies)
    pub star_density: f32,
    pub star_brightness: f32,
    // Cyber Grid (4)
    pub grid_glow: f32,
    pub grid_density: f32,
    // Elevated (5)
    pub elev_cloud_cover: f32,
    pub elev_fog: f32,
    // Unprogress (6)
    pub city_fog: f32,
    pub city_windows: f32,
    // Offscreen Colonies (7)
    pub colony_glow: f32,
    pub planet_limb: f32,
}

impl Default for EnvSettings {
    fn default() -> Self {
        Self {
            cloud_cover: 0.45,
            cloud_density: 1.0,
            softbox_power: 1.0,
            softbox_softness: 0.14,
            nebula_density: 1.15,
            nebula_contrast: 1.45,
            nebula_dust: 1.35,
            nebula_scale: 1.65,
            star_density: 1.0,
            star_brightness: 1.35,
            grid_glow: 1.0,
            grid_density: 12.0,
            elev_cloud_cover: 0.48,
            elev_fog: 1.0,
            city_fog: 1.0,
            city_windows: 1.0,
            colony_glow: 1.2,
            planet_limb: 1.0,
        }
    }
}

impl EnvSettings {
    pub fn pack(&self, sky_mode: u32) -> [f32; 8] {
        match sky_mode {
            0 | 1 => [
                self.cloud_cover,
                self.cloud_density,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
            2 => [
                self.softbox_power,
                self.softbox_softness,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
            3 => [
                self.nebula_density,
                self.nebula_contrast,
                self.nebula_dust,
                self.nebula_scale,
                self.star_density,
                self.star_brightness,
                0.0,
                0.0,
            ],
            4 => [
                self.grid_glow,
                self.grid_density,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
            5 => [
                self.elev_cloud_cover,
                self.elev_fog,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
            6 => [
                self.city_fog,
                self.city_windows,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
            7 => [
                self.star_density,
                self.star_brightness,
                self.colony_glow,
                self.planet_limb,
                0.0,
                0.0,
                0.0,
                0.0,
            ],
            _ => [0.0; 8],
        }
    }

    /// Packs the two parameter blocks of a sky crossfade from `from_mode` to `to_mode`:
    /// `(env_params, env_from)`.
    ///
    /// `sky_color` in `raytracer.cu` evaluates `sky_mode_from` with `env_from` and `sky_mode` with
    /// `env_params`, so every pair of modes fades with each sky's own parameters. Outside the fade
    /// window (the same test as `sky_color`) only the target is evaluated and `env_from` is zero.
    pub fn pack_crossfade(&self, from_mode: u32, to_mode: u32, blend: f32) -> ([f32; 8], [f32; 8]) {
        let fading = blend > 1e-4 && blend < 0.9999 && from_mode != to_mode;
        let from = if fading {
            self.pack(from_mode)
        } else {
            [0.0; 8]
        };
        (self.pack(to_mode), from)
    }
}

/// Selects whether still captures (PNG/JPEG) and MP4 recordings capture only the 3D viewport
/// or the entire application window (3D viewport + docked egui UI).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum CaptureSource {
    /// Capture only the 3D rendered viewport (zero-copy CUDA/DLSS fast path).
    #[default]
    Viewport,
    /// Capture the entire application window including docked egui UI panels and toolbar.
    FullWindow,
}

fn default_csg_road_mode() -> u8 {
    2
}

fn default_csg_ground_kerb_mode() -> u8 {
    0
}

fn default_tod_transition_enabled() -> bool {
    true
}

fn default_tod_transition_secs() -> f32 {
    2.0
}

fn default_csg_lod_enabled() -> bool {
    true
}

fn default_csg_force_lod() -> u32 {
    0
}

fn default_csg_lod1_dist_m() -> f32 {
    80.0
}

fn default_csg_lod2_dist_m() -> f32 {
    220.0
}

fn default_csg_meso_dist_m() -> f32 {
    300.0
}

fn default_csg_micro_dist_m() -> f32 {
    35.0
}

fn default_csg_min_screen_px() -> f32 {
    1.5
}

fn default_csg_lod_hysteresis() -> f32 {
    0.15
}

fn default_csg_crowd_lod1_m() -> f32 {
    22.0
}

fn default_csg_crowd_lod2_m() -> f32 {
    75.0
}

fn default_csg_crowd_cull_m() -> f32 {
    180.0
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DemoSettings {
    pub fractal_kind: u32,
    // Fractal Transform
    /// World-space translation `[x, y, z]` of the Hero Fractal in meters.
    pub fractal_translate: [f32; 3],
    /// Uniform Hero Fractal scale factor (`0.05..=50.0`, default `1.0`).
    pub obj_scale: f32,
    /// Hero Fractal X-axis rotation in degrees (`-180.0..=180.0`).
    pub rot_x: f32,
    /// Hero Fractal Y-axis rotation in degrees (`-180.0..=180.0`).
    pub rot_y: f32,
    /// Hero Fractal Z-axis rotation in degrees (`-180.0..=180.0`).
    pub rot_z: f32,
    // Mandelbulb
    pub bulb_power: f32,
    pub bulb_bailout: f32,
    pub bulb_iter: u32,
    pub bulb_julia: bool,
    pub bulb_c: [f32; 3],
    pub bulb_theta_mult: f32,
    pub bulb_phi_mult: f32,
    pub bulb_theta_phase: f32,
    pub bulb_phi_phase: f32,
    // Mandelbox
    pub box_scale: f32,
    pub box_fold: f32,
    pub box_min_r: f32,
    pub box_fixed_r: f32,
    pub box_iter: u32,
    pub box_bailout: f32,
    pub box_fold_mult: f32,
    pub box_iter_rot: f32,
    // KIFS Octahedron
    pub kifs_scale: f32,
    pub kifs_rot1: f32,
    pub kifs_rot2: f32,
    pub kifs_offset: [f32; 3],
    pub kifs_iter: u32,
    pub kifs_bailout: f32,
    pub kifs_thickness: f32,
    pub kifs_z_bias: f32,
    // Detail & Shading
    pub detail_eps: f32,
    pub fudge: f32,
    pub norm_eps: f32,
    pub march_steps: u32,
    pub bounces: u32,
    pub metallic: f32,
    pub trap_scale: f32,
    pub palette_shift: f32,
    pub sun_intensity: f32,
    pub sun_azimuth: f32,
    pub sun_elevation: f32,
    // Sky & Floor
    pub sky_mode: u32,
    /// Transient source `sky_mode` during smooth `TodTransition` crossfade (not persisted).
    #[serde(skip)]
    pub sky_mode_from: u32,
    /// Transient `[0, 1]` crossfade factor from `sky_mode_from` to `sky_mode` (0 = no blend).
    #[serde(skip)]
    pub sky_blend: f32,
    pub sky_intensity: f32,
    pub horizon_haze: f32,
    pub floor_roughness: f32,
    pub floor_scratch: f32,
    pub floor_scale: f32,
    pub floor_metallic: f32,
    // Rendering & Lens
    pub roughness: f32,
    pub exposure: f32,
    pub aperture: f32,
    pub focus_dist: f32,
    pub spp: u32,
    pub max_accum: u32,
    pub aov_mode: u32,
    /// Viewport display mode (`DEMO:VIEWS`): shaded CSG render or hidden-line wireframe.
    pub display_mode: crate::wireframe::DisplayMode,
    /// Wireframe silhouette stroke width in screen pixels (creases are thinner).
    pub wire_line_px: f32,
    /// Shared overlay visibility state (`overlay.rs`): one filter for every overlay provider.
    pub overlay: crate::overlay::OverlayFilter,
    /// Semantic ids not rendered (`crate::semantic_filter`, toolbar eye dropdown): bit `s` hides
    /// id `s` from every ray type. Persisted; a change resets the accumulation.
    pub hidden_semantics: u64,
    /// OSM / source feature classes not rendered (`crate::semantic_filter`, toolbar eye dropdown):
    /// bit `osm_class_bit(cls)` hides every CSG instance whose P42 provenance carries `cls` from
    /// every render ray. Persisted; a change resets the accumulation.
    #[serde(default)]
    pub hidden_osm_classes: u32,
    /// A video recording is running (set by `main.rs` every frame, not persisted): with
    /// `overlay.in_captures == false` the overlay is left out of the frames it records.
    #[serde(skip)]
    pub capture_active: bool,
    /// Count intersection-program invocations per hit group (`is_counters.rs`; debug flag from
    /// `--is-counters` or the Flight stats toggle, not persisted). Counted frames are slower.
    #[serde(skip)]
    pub is_counters: bool,
    pub render_scale: f32,
    pub denoiser_on: bool,
    pub temporal_denoise: bool,
    pub ser_on: bool,
    pub omm_mode: u32,
    pub shadows_on: bool,
    pub auto_rotate: bool,
    pub spin_speed: f32,
    // Multi-instance Scene (Glass Satellite + Neon Accent)
    pub sat_on: bool,
    pub sat_orbit: bool,
    pub sat_count: u32,
    pub sat_seed: u32,
    pub sat_size_min: f32,
    pub sat_size_max: f32,
    pub sat_orbit_min: f32,
    pub sat_orbit_max: f32,
    pub sat_height_min: f32,
    pub sat_height_max: f32,
    pub sat_speed_min: f32,
    pub sat_speed_max: f32,
    pub sat_bob_amp_min: f32,
    pub sat_bob_amp_max: f32,
    pub sat_bob_freq_min: f32,
    pub sat_bob_freq_max: f32,
    pub sat_hue_spread: f32,
    pub glass_ior: f32,
    pub glass_absorb: f32,
    pub glass_roughness: f32,
    pub glass_analytic: bool,
    pub sat_u_segs: u32,
    pub sat_v_segs: u32,
    pub neon_on: bool,
    // FFT Bloom (cuFFT)
    pub bloom_on: bool,
    pub bloom_threshold: f32,
    pub bloom_intensity: f32,
    pub bloom_blades: u32,
    // A/B Split Comparison
    pub split_on: bool,
    pub split_x: f32,
    pub right_is_aov: u32,
    // DLSS Super Resolution & Ray Reconstruction (NGX)
    pub dlss_on: bool,
    pub dlss_rr_on: bool,
    pub dlss_quality: u32,
    pub dlss_sharpness: f32,
    // Display & Video Export (HDR scRGB viewport + MP4 Match/SDR/PQ10 + Timing)
    pub hdr_display: bool,
    /// `0 = Match View`, `1 = SDR H.264`, `2 = PQ10 HDR10 HEVC`.
    pub record_video_mode: u32,
    /// Multi-AOV compressed `.exv` stream recording profile (`Compact`, `Hybrid`, `Lossless`, `Fast`).
    #[serde(default)]
    pub exv_profile: ExvProfile,
    /// EXV Media Router configuration: enabled AOV/metadata layers (`ExvLayerMask`) and linear
    /// Beauty source (`OptixDenoised` vs `RawLinear`).
    #[serde(default)]
    pub exv_routing: ExvRouting,
    pub record_fixed_fps: bool,
    /// Capture target for PNG/JPEG stills and MP4 video recording.
    pub capture_source: CaptureSource,
    /// Cinematic gimbal camera smoothing time constant in seconds (`0.0` = instant/off).
    pub cam_smooth_tau: f32,
    /// Global simulation & animation time scale (`TIME_SCALE_MIN..=TIME_SCALE_MAX`, `1.0` = real-time).
    pub time_scale: f32,
    /// 180-degree shutter motion-blur subframe count in Smooth 60 recording (`1` = Off, `2`, `4`).
    pub record_shutter_subframes: u32,
    // Per-environment procedural parameters (persisted in PersistedState)
    pub env: EnvSettings,
    // Render-time analytical CSG world (`csg-scenes` SceneRegistry)
    /// `0 = Off (Classic)`, `1..=N` selects registered scene index `csg_mode - 1` (`Gundo`, `Marina del Rey`, `SF House of AI`, `Inspector`).
    pub csg_mode: u32,
    /// Selected variant index within the active scene (e.g. `Inspector` asset index).
    pub csg_asset_idx: u32,
    /// Deterministic procedural seed for CSG scenes.
    pub csg_seed: u32,
    /// `0 = Day`, `1 = Sunset`, `2 = Night`.
    pub csg_time_of_day: u32,
    /// Smoothly interpolate sky/sun parameters when switching Day / Sunset / Night.
    #[serde(default = "default_tod_transition_enabled")]
    pub tod_transition_enabled: bool,
    /// Duration in seconds for smooth Day / Sunset / Night transitions (`0.1..=15.0`).
    #[serde(default = "default_tod_transition_secs")]
    pub tod_transition_secs: f32,
    /// Coastal road & concrete wetness (`0.0..=1.0`).
    pub csg_wetness: f32,
    /// Animate highway traffic & spinning wheels in `Gundo`.
    pub csg_traffic_on: bool,
    /// Traffic simulation speed multiplier (`0.0..=3.0`).
    pub csg_traffic_speed: f32,
    /// Freeze dynamic traffic & crowd poses for clean multi-spp accumulation and SDG capture.
    pub csg_freeze_pose: bool,
    /// Keep the classic foreground fractal & stage floor visible inside CSG modes.
    pub csg_show_fractal: bool,
    /// Master distance & screen-space LOD / culling toggle (`false` renders full LOD0 everywhere).
    #[serde(default = "default_csg_lod_enabled")]
    pub csg_lod_enabled: bool,
    /// Optional forced LOD tier (`0 = Auto`, `1 = LOD0`, `2 = LOD1`, `3 = LOD2`).
    #[serde(default = "default_csg_force_lod")]
    pub csg_force_lod: u32,
    /// Distance/SSE LOD detail multiplier (`0.25..=4.0`).
    pub csg_lod_bias: f32,
    /// Base LOD0 -> LOD1 transition distance in meters (`10..=500`, default `80.0`).
    #[serde(default = "default_csg_lod1_dist_m")]
    pub csg_lod1_dist_m: f32,
    /// Base LOD1 -> LOD2 / proxy transition distance in meters (`30..=1200`, default `220.0`).
    #[serde(default = "default_csg_lod2_dist_m")]
    pub csg_lod2_dist_m: f32,
    /// Base `DetailTier::Meso` cull distance in meters (`30..=1200`, default `300.0`).
    #[serde(default = "default_csg_meso_dist_m")]
    pub csg_meso_dist_m: f32,
    /// Base `DetailTier::Micro` cull distance in meters (`5..=200`, default `35.0`).
    #[serde(default = "default_csg_micro_dist_m")]
    pub csg_micro_dist_m: f32,
    /// Minimum projected screen-space pixel diameter before culling (`0.0..=16.0`, default `1.5`).
    #[serde(default = "default_csg_min_screen_px")]
    pub csg_min_screen_px: f32,
    /// Fractional hysteresis deadband around LOD switching boundaries (`0.0..=0.45`, default `0.15`).
    #[serde(default = "default_csg_lod_hysteresis")]
    pub csg_lod_hysteresis: f32,
    /// Base crowd LOD0 -> LOD1 transition distance in meters (`5..=120`, default `22.0`).
    #[serde(default = "default_csg_crowd_lod1_m")]
    pub csg_crowd_lod1_m: f32,
    /// Base crowd LOD1 -> LOD2 transition distance in meters (`20..=300`, default `75.0`).
    #[serde(default = "default_csg_crowd_lod2_m")]
    pub csg_crowd_lod2_m: f32,
    /// Base crowd visibility cull distance in meters (`40..=600`, default `180.0`).
    #[serde(default = "default_csg_crowd_cull_m")]
    pub csg_crowd_cull_m: f32,
    /// Road geometry representation (`0 = Watertight 3D`, `1 = C1 Tangent`, `2 = Hybrid C1+SDF`, `3 = F-Rep Tile`).
    #[serde(default = "default_csg_road_mode")]
    pub csg_road_mode: u8,
    /// Ground-level kerb representation (`0 = In-Tile F-Rep`, `1 = Sweep Tile`).
    #[serde(default = "default_csg_ground_kerb_mode")]
    pub csg_ground_kerb_mode: u8,
    /// Opt-in procedural inference per object class for OSM-generated scenes (`SmartFill::OFF` = strictly source data).
    #[serde(default)]
    pub csg_smart_fill: csg_scene::SmartFill,
    /// Active optical sensor projection (`Pinhole`, `Fisheye180`, `Equirect360`, `SlitCam`).
    pub camera_projection: CameraProjection,
    /// Active primary-ray view scoring backend (`Auto`, `Optix`, `Wgpu`, `Cpu`).
    pub probe_backend: ProbeBackendKind,
    /// Articulated crowd simulation compute backend (`Auto`, `Cpu`, `Cuda`).
    pub crowd_backend: CrowdBackend,
    /// Lane-graph traffic simulation compute backend (`Auto`, `Cpu`, `Cuda`).
    #[serde(default)]
    pub traffic_backend: TrafficBackend,
    /// SDG keypoint occlusion raycasting backend (`Auto`, `Cpu`, `Optix`).
    pub sdg_occluder_backend: SdgOccluderBackend,
    /// Interactive poke impulse strength (`0.5..=4.0`, default `1.8`).
    pub poke_impulse: f32,
    /// Number of frames captured by `Export SDG Burst` (`16`, `30`, or `60`).
    pub sdg_burst_frames: u32,
}

impl DemoSettings {
    /// The `aov_mode` the raygen runs with: the selected AOV in `Csg` display mode, the
    /// wireframe G-buffer pass in `Wireframe` mode. Every "is this the beauty pass" decision
    /// (denoiser, bloom, DLSS, captures) reads this, never `aov_mode` directly.
    pub const fn launch_aov_mode(&self) -> u32 {
        match self.display_mode {
            crate::wireframe::DisplayMode::Csg => self.aov_mode,
            crate::wireframe::DisplayMode::Wireframe => crate::wireframe::AOV_WIREFRAME,
        }
    }
}

impl Default for DemoSettings {
    fn default() -> Self {
        Self {
            fractal_kind: 0,
            fractal_translate: [0.0, 0.0, 0.0],
            obj_scale: 1.0,
            rot_x: 0.0,
            rot_y: 0.0,
            rot_z: 0.0,
            bulb_power: 8.0,
            bulb_bailout: 8.0,
            bulb_iter: 24,
            bulb_julia: false,
            bulb_c: [-0.2, 0.6, 0.2],
            bulb_theta_mult: 0.68,
            bulb_phi_mult: 1.0,
            bulb_theta_phase: 15.0,
            bulb_phi_phase: 40.0,
            box_scale: -2.0,
            box_fold: 1.0,
            box_min_r: 0.5,
            box_fixed_r: 1.0,
            box_iter: 18,
            box_bailout: 64.0,
            box_fold_mult: 2.0,
            box_iter_rot: 0.0,
            kifs_scale: 3.0,
            kifs_rot1: 0.0,
            kifs_rot2: 0.0,
            kifs_offset: [1.0, 1.0, 1.0],
            kifs_iter: 14,
            kifs_bailout: 16.0,
            kifs_thickness: 0.05,
            kifs_z_bias: 0.5,
            detail_eps: 0.00004,
            fudge: 1.0,
            norm_eps: 0.00008,
            march_steps: 512,
            bounces: 4,
            metallic: 0.96,
            trap_scale: 0.30,
            palette_shift: 0.0,
            sun_intensity: 1.45,
            sun_azimuth: 32.0,
            sun_elevation: 48.0,
            sky_mode: 0,
            sky_mode_from: 0,
            sky_blend: 0.0,
            sky_intensity: 0.78,
            horizon_haze: 1.0,
            floor_roughness: 0.22,
            floor_scratch: 0.65,
            floor_scale: 1.5,
            floor_metallic: 0.85,
            roughness: 0.28,
            exposure: 0.92,
            aperture: 0.0,
            focus_dist: 3.2,
            spp: 1,
            max_accum: 256,
            aov_mode: 0,
            display_mode: crate::wireframe::DisplayMode::Csg,
            wire_line_px: crate::wireframe::WIRE_LINE_PX_DEFAULT,
            overlay: crate::overlay::OverlayFilter::default(),
            hidden_semantics: 0,
            hidden_osm_classes: 0,
            capture_active: false,
            is_counters: false,
            render_scale: 1.0,
            denoiser_on: false,
            temporal_denoise: false,
            ser_on: true,
            omm_mode: 0,
            shadows_on: true,
            auto_rotate: false,
            spin_speed: 0.45,
            sat_on: true,
            sat_orbit: true,
            sat_count: 19,
            sat_seed: 700,
            sat_size_min: 0.060,
            sat_size_max: 0.725,
            sat_orbit_min: 3.25,
            sat_orbit_max: 4.50,
            sat_height_min: -0.45,
            sat_height_max: 0.85,
            sat_speed_min: -1.20,
            sat_speed_max: 1.60,
            sat_bob_amp_min: 0.04,
            sat_bob_amp_max: 0.22,
            sat_bob_freq_min: 0.80,
            sat_bob_freq_max: 2.80,
            sat_hue_spread: 0.35,
            glass_ior: 1.52,
            glass_absorb: 0.45,
            glass_roughness: 0.02,
            glass_analytic: true,
            sat_u_segs: 24,
            sat_v_segs: 36,
            neon_on: true,
            bloom_on: false,
            bloom_threshold: 1.25,
            bloom_intensity: 0.35,
            bloom_blades: 6,
            split_on: false,
            split_x: 0.5,
            right_is_aov: 0,
            dlss_on: false,
            dlss_rr_on: false,
            dlss_quality: 3,
            dlss_sharpness: 0.35,
            hdr_display: false,
            record_video_mode: 0,
            exv_profile: ExvProfile::default(),
            exv_routing: ExvRouting::default(),
            record_fixed_fps: false,
            capture_source: CaptureSource::Viewport,
            cam_smooth_tau: 0.0,
            time_scale: 1.0,
            record_shutter_subframes: 1,
            env: EnvSettings::default(),
            csg_mode: 0,
            csg_asset_idx: 13,
            csg_seed: 1337,
            csg_time_of_day: 1,
            tod_transition_enabled: default_tod_transition_enabled(),
            tod_transition_secs: default_tod_transition_secs(),
            csg_wetness: 0.38,
            csg_traffic_on: true,
            csg_traffic_speed: 1.0,
            csg_freeze_pose: false,
            csg_show_fractal: false,
            csg_lod_enabled: default_csg_lod_enabled(),
            csg_force_lod: default_csg_force_lod(),
            csg_lod_bias: 1.0,
            csg_lod1_dist_m: default_csg_lod1_dist_m(),
            csg_lod2_dist_m: default_csg_lod2_dist_m(),
            csg_meso_dist_m: default_csg_meso_dist_m(),
            csg_micro_dist_m: default_csg_micro_dist_m(),
            csg_min_screen_px: default_csg_min_screen_px(),
            csg_lod_hysteresis: default_csg_lod_hysteresis(),
            csg_crowd_lod1_m: default_csg_crowd_lod1_m(),
            csg_crowd_lod2_m: default_csg_crowd_lod2_m(),
            csg_crowd_cull_m: default_csg_crowd_cull_m(),
            csg_road_mode: default_csg_road_mode(),
            csg_ground_kerb_mode: default_csg_ground_kerb_mode(),
            csg_smart_fill: csg_scene::SmartFill::OFF,
            camera_projection: CameraProjection::Pinhole,
            probe_backend: ProbeBackendKind::Auto,
            crowd_backend: CrowdBackend::Auto,
            traffic_backend: TrafficBackend::Auto,
            sdg_occluder_backend: SdgOccluderBackend::Auto,
            poke_impulse: 1.8,
            sdg_burst_frames: 16,
        }
    }
}

/// Slowest `DemoSettings::time_scale` the UI offers and every consumer honours.
pub const TIME_SCALE_MIN: f32 = 0.05;
/// Fastest `DemoSettings::time_scale`.
pub const TIME_SCALE_MAX: f32 = 2.0;
/// Most 180-degree shutter subframes per recorded frame.
pub const SHUTTER_SUBFRAMES_MAX: u32 = 4;

impl DemoSettings {
    /// Resolves the active [`AiMode`] from the mutually exclusive persisted flags
    /// (`dlss_rr_on` > `dlss_on` > `denoiser_on` > `Off`).
    #[inline]
    pub const fn ai_mode(&self) -> AiMode {
        if self.dlss_rr_on {
            AiMode::DlssRr
        } else if self.dlss_on {
            AiMode::DlssSr
        } else if self.denoiser_on {
            AiMode::Optix
        } else {
            AiMode::Off
        }
    }

    /// Applies `mode` onto the persisted boolean flags, enforcing strict mutual exclusion.
    #[inline]
    pub fn set_ai_mode(&mut self, mode: AiMode) {
        self.denoiser_on = mode == AiMode::Optix;
        self.dlss_on = mode == AiMode::DlssSr;
        self.dlss_rr_on = mode == AiMode::DlssRr;
    }

    /// `time_scale` clamped to `TIME_SCALE_MIN..=TIME_SCALE_MAX` (a hand-edited config cannot stall
    /// or race the simulation).
    #[inline]
    pub fn clamped_time_scale(&self) -> f32 {
        self.time_scale.clamp(TIME_SCALE_MIN, TIME_SCALE_MAX)
    }

    /// `record_shutter_subframes` clamped to `1..=SHUTTER_SUBFRAMES_MAX`.
    #[inline]
    pub fn shutter_subframes(&self) -> u32 {
        self.record_shutter_subframes.clamp(1, SHUTTER_SUBFRAMES_MAX)
    }

    /// Builds the unified [`csg_scene::LodConfig`] driving static/dynamic CSG LODs and culling.
    #[inline]
    pub fn csg_lod_config(&self) -> csg_scene::LodConfig {
        csg_scene::LodConfig {
            enabled: self.csg_lod_enabled,
            lod_bias: self.csg_lod_bias,
            force_lod: CrowdLodParams::decode_force_lod(self.csg_force_lod),
            lod1_dist_m: self.csg_lod1_dist_m,
            lod2_dist_m: self.csg_lod2_dist_m,
            meso_dist_m: self.csg_meso_dist_m,
            micro_dist_m: self.csg_micro_dist_m,
            min_screen_px: self.csg_min_screen_px,
            hysteresis: self.csg_lod_hysteresis,
        }
    }

    /// Builds the unified [`CrowdLodParams`] driving both CPU (`CrowdSim`) and CUDA crowd LODs.
    #[inline]
    pub fn crowd_lod_params(&self) -> CrowdLodParams {
        CrowdLodParams {
            enabled: self.csg_lod_enabled,
            force_lod: CrowdLodParams::decode_force_lod(self.csg_force_lod),
            lod_bias: self.csg_lod_bias,
            lod1_dist_m: self.csg_crowd_lod1_m,
            lod2_dist_m: self.csg_crowd_lod2_m,
            cull_dist_m: self.csg_crowd_cull_m,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraFrame {
    pub eye: [f32; 3],
    pub fwd: [f32; 3],
    pub right: [f32; 3],
    pub up: [f32; 3],
    pub tan_half_fov: f32,
}

/// Output-resolution overlay layer shared with the display (`main.rs` `OverlayLayer`): one
/// premultiplied linear RGBA16F buffer per shared frame index, `width x height` = the DLSS output.
///
/// Why: under DLSS the display is the upscaled image; lines composited into the render-resolution
/// input would be upscaled and temporally smeared (SR) or lost (RR, whose input is the untonemapped
/// colour). The overlay is rasterised at the output resolution instead and blended after DLSS and
/// the tonemap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverlayOutPtrs {
    /// Device pointers, indexed by the shared buffer index of the frame.
    pub ptrs: [u64; 2],
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
}

/// Double-buffered CUDA device pointers for optional DLSS Ray Reconstruction FP16 AOV buffers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DlssRrBufferPtrs {
    pub hdr_color: [u64; 2],
    pub diffuse_albedo: [u64; 2],
    pub spec_albedo: [u64; 2],
    pub normal_rough: [u64; 2],
}

#[derive(Clone, Debug)]
pub struct FrameReady {
    pub buf_idx: usize,
    pub gen_id: u64,
    pub accum_count: u32,
    pub total_samples: u32,
    pub jitter: [f32; 2],
    /// Hardware **RT Cores (OptiX)** pass duration in milliseconds.
    pub rt_ms: f32,
    /// Hardware **Tensor Cores (OptiX AI Denoiser)** pass duration in milliseconds.
    pub denoise_ms: f32,
    /// Hardware **cuFFT 2D Bloom** pass duration in milliseconds.
    pub bloom_ms: f32,
    /// Hardware **Tonemap / HDR / DLSS-RR Pack** pass duration in milliseconds.
    pub tonemap_ms: f32,
    /// Hardware **CUDA Compute** total (`IAS/Traffic + cuFFT + Tonemap`) in milliseconds.
    pub cuda_compute_ms: f32,
    pub ser_supported: bool,
    pub csg_stats: CsgStats,
    pub fast_preview: bool,
    /// Resolved world camera basis when actively possessing a body (synced back to UI for picking & Eject).
    pub possess_camera: Option<CameraFrame>,
    /// Live ADAS / driving-state telemetry when possessing a dynamic traffic vehicle (32 B async DMA).
    pub possess_adas: Option<PossessAdas>,
    /// Exact world camera basis that rendered this frame (consumed by DLSS-RR `WorldToView` / `ViewToClip`).
    pub rendered_camera: CameraFrame,
    /// Live zero-allocation snapshot of Crowd, Locomotion, and Traffic simulation telemetry.
    pub sim_telemetry: SimTelemetry,
    /// Live zero-allocation snapshot of multi-AOV `.exv` stream recording progress.
    pub exv_record: ExvRecordTelemetry,
    /// The frame's timings and launch state, the same sample the perf CSV records.
    pub perf: crate::perf_log::PerfSample,
    /// Live `auto_rotate` spin angle in degrees applied to Hero Fractal + satellite spheres.
    pub fractal_spin_deg: f32,
}

struct TonemapKernel {
    cuda: Arc<CudaContext>,
    module: cu::CUmodule,
    func: cu::CUfunction,
    scrgb_func: cu::CUfunction,
    /// `wire_classify` / `wire_smooth` / `wire_faces`: wireframe G-buffer contours and faces.
    wire_classify: cu::CUfunction,
    wire_smooth: cu::CUfunction,
    wire_faces: cu::CUfunction,
    /// Contour provider kernel: appends wireframe contour segments to the overlay list.
    wire_emit: cu::CUfunction,
    /// Overlay raster (`overlay.rs`): segments -> per-pixel coverage.
    ovl_splat: cu::CUfunction,
    /// Object axes provider: device CSG instances -> axis (and selection bounds) segments.
    ovl_axes: cu::CUfunction,
    /// Actor skeleton provider: device `WorldJoints` + skeleton edge table -> bone / joint segments.
    ovl_skeletons: cu::CUfunction,
    /// Vehicle ADAS corridor & pedestrian hazard tether provider (`ovl_adas`).
    ovl_adas: cu::CUfunction,
    /// Pedestrian safety-zone & vehicle-OBB avoidance provider (`ovl_ped_safety`).
    ovl_ped_safety: cu::CUfunction,
    /// Overlay composite: coverage -> tonemapped RGBA8 / scRGB outputs.
    ovl_composite: cu::CUfunction,
    pack_rr_func: cu::CUfunction,
}

impl Drop for TonemapKernel {
    fn drop(&mut self) {
        if !self.module.is_null() && self.cuda.bind_to_thread().is_ok() {
            // SAFETY: `self.module` was loaded via `cuModuleLoadData` on `self.cuda`.
            let rc = unsafe { cu::cuModuleUnload(self.module) };
            if rc != cu::cudaError_enum_CUDA_SUCCESS {
                eprintln!("nv-demo: TonemapKernel cuModuleUnload failed ({rc:?})");
            }
            self.module = std::ptr::null_mut();
        }
    }
}

struct OptixRig {
    stream: Arc<Stream>,
    _optix_ctx: Arc<DeviceContext>,
    _scratch: Scratch,
    /// Classic showcase & OMM GASes, built lazily only when `!csg_mode || csg_show_fractal`.
    classic_gases: Option<ClassicStageGases>,
    /// Minimal 1-AABB fallback GAS built lazily only if an empty IAS is ever needed while
    /// `classic_gases` is uninitialized.
    empty_dummy_gas: Option<Arc<Accel>>,
    ias: Option<Arc<Accel>>,
    d_optix_instances: InstanceBuffer,
    ias_classic_count: usize,
    pipeline: Pipeline,
    sbt: ShaderBindingTable,
    probe_sbt: ShaderBindingTable,
    sdg_sbt: ShaderBindingTable,
    sun_bake_sbt: ShaderBindingTable,
    ser_supported: bool,
    denoiser: Option<Denoiser>,
    /// Model actually running (`false` after a `TemporalAov` -> `Aov` downgrade).
    denoiser_is_temporal: bool,
    /// `settings.temporal_denoise` the current denoiser (or failed attempt) was created for.
    denoiser_requested_temporal: bool,
    /// Creation or invocation failed for the current request; not retried until the request
    /// changes or the viewport is resized.
    denoiser_failed: bool,
    temporal_has_prev: bool,
    /// A lazy AOV allocation failed; lazy allocations stay off until the next resize.
    lazy_alloc_failed: bool,
    color_f32: DeviceBuffer<[f32; 4]>,
    albedo_f32: DeviceBuffer<[f32; 4]>,
    diffuse_albedo_f32: Option<DeviceBuffer<[f32; 4]>>,
    spec_albedo_f32: Option<DeviceBuffer<[f32; 4]>>,
    normal_f32: DeviceBuffer<[f32; 4]>,
    denoised_f32: Option<DeviceBuffer<[f32; 4]>>,
    prev_denoised_f32: Option<DeviceBuffer<[f32; 4]>>,
    motion_f32: Option<DeviceBuffer<[f32; 2]>>,
    depth_f32: Option<DeviceBuffer<f32>>,
    semantic_u32: Option<DeviceBuffer<u32>>,
    /// Wireframe contour classes (2 bits per lattice edge) and the second vertex buffer of the
    /// smoothing ping-pong (`albedo_f32` is the first); allocated only in Wireframe mode.
    wire_cls_u32: Option<DeviceBuffer<u32>>,
    wire_pos_f32: Option<DeviceBuffer<[f32; 4]>>,
    /// Overlay device buffers (`overlay.rs`), created on first use, rebuilt on resize.
    overlay: Option<OverlayRig>,
    instance_u32: Option<DeviceBuffer<u32>>,
    params_buf: DeviceBuffer<u8>,
    /// Device copy of the classic motion table (`LaunchParams::classic_motion`).
    classic_motion_buf: DeviceBuffer<u8>,
    /// Pinned staging for `params_buf` / `classic_motion_buf` uploads.
    launch_upload: LaunchUpload,
    /// Classic instance transforms of the current IAS ([`build_ias_into`]).
    classic_xforms: ClassicXforms,
    tonemap: TonemapKernel,
    /// cuFFT bloom pass, or why it could not be created (reported when Bloom is requested).
    bloom: Result<FftBloomPass, String>,
    gpu_profiler: Option<GpuPassProfiler>,
    /// Non-fatal init problems (profiler, initial CSG scene), reported once after init.
    init_warnings: Vec<String>,
    csg_host: CsgGpuHost,
    ias_instances_scratch: Vec<Instance>,
    ias_dyn_scratch: Vec<Instance>,
    probe_candidates_buf: Option<DeviceBuffer<u8>>,
    probe_samples_buf: Option<DeviceBuffer<u8>>,
    probe_candidates_host: Vec<GpuProbeCandidate>,
    probe_samples_host: Vec<ProbeSample>,
    sdg_queries_buf: Option<DeviceBuffer<u8>>,
    sdg_results_buf: Option<DeviceBuffer<u8>>,
    sdg_queries_host: Vec<GpuSdgRayQuery>,
    sdg_results_host: Vec<u32>,
    cpu_prober: CpuViewProber,
    wgpu_prober: Option<WgpuViewProber>,
    cuda_crowd: Option<Result<CudaCrowdBackend, String>>,
    cuda_traffic: Option<Result<CudaTrafficBackend, String>>,
    cuda_camera: Option<Result<GpuCameraComposer, String>>,
    cuda_ocean: Option<Result<CudaOcean, String>>,
    /// Runtime L1.1 radiance hash + L1.2 sun-visibility cache (`None` if init failed).
    ray_cache: Option<GpuRayCache>,
    /// Scene key whose static world bounds were last configured on [`Self::ray_cache`].
    ray_cache_scene_key: CsgSceneKey,
    crowd_slot_map_host: Vec<u32>,
    crowd_gas_handles_host: Vec<u64>,
    traffic_bindings_host: Vec<TrafficScatterBindingPod>,
}

/// OptiX include directory ([`crate::optix_sdk::include_dir`], the discovery `build.rs` uses too)
/// and the digest of its whole header set.
struct OptixHeaders {
    include: String,
    digest: [u8; 16],
}

/// Resolves the OptiX SDK once per process. The digest keys the PTX cache on the header bytes, so an
/// in-place SDK update recompiles. Failures are not cached: fixing `OPTIX_ROOT` and hot-reloading
/// works without a restart.
fn optix_headers() -> Result<&'static OptixHeaders, String> {
    static HEADERS: OnceLock<OptixHeaders> = OnceLock::new();
    if let Some(headers) = HEADERS.get() {
        return Ok(headers);
    }
    let include = crate::optix_sdk::include_dir()?;
    let digest = crate::gpu_export::dir_content_digest(&include)?;
    Ok(HEADERS.get_or_init(|| OptixHeaders {
        include: include.to_string_lossy().into_owned(),
        digest,
    }))
}

fn find_cuda_include() -> Option<String> {
    for var in ["CUDA_PATH", "CUDA_HOME", "CUDA_ROOT"] {
        if let Ok(root) = std::env::var(var) {
            let p = std::path::PathBuf::from(root).join("include");
            if p.is_dir() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    let linux_inc = std::path::Path::new("/usr/local/cuda/include");
    if linux_inc.is_dir() {
        return Some(linux_inc.to_string_lossy().into_owned());
    }
    None
}

/// OptiX instance flag disabling any-hit programs on opaque classic instances.
const OPTIX_INST_DISABLE_ANYHIT: u32 = optix::INSTANCE_FLAG_DISABLE_ANYHIT;

/// Pure helper clamping `accum_count` before a `SaveJpeg` capture without discarding converged
/// samples when `max_accum == 0` (infinite accumulation).
#[inline]
const fn clamp_accum_for_jpeg(accum_count: u32, max_accum: u32) -> u32 {
    if max_accum > 0 {
        let cap = max_accum.saturating_sub(1);
        if accum_count < cap { accum_count } else { cap }
    } else {
        accum_count
    }
}

/// Returns `true` when DLSS-RR owns the viewport display output and no consumer needs the CUDA
/// RGBA8 / HDR tonemap passes (`aov_mode == 0 && !split_on && pending_jpeg.is_none()`).
#[inline]
const fn should_skip_cuda_tonemap(
    dlss_rr_on: bool,
    has_rr_ptrs: bool,
    aov_mode: u32,
    split_on: bool,
    has_pending_jpeg: bool,
) -> bool {
    dlss_rr_on && has_rr_ptrs && aov_mode == 0 && !split_on && !has_pending_jpeg
}

/// Returns `true` when the OptiX denoiser must be (re)created this frame.
///
/// The comparison is against the *requested* model, not the running one: after a
/// `TemporalAov` -> `Aov` downgrade the running model differs from the request forever, and
/// comparing against it would rebuild the denoiser every frame. A failed request is not retried
/// until the request changes (or a resize clears `failed`).
#[inline]
const fn denoiser_needs_create(
    has_denoiser: bool,
    failed: bool,
    requested_temporal: bool,
    want_temporal: bool,
) -> bool {
    if requested_temporal != want_temporal {
        true
    } else {
        !has_denoiser && !failed
    }
}

/// Returns `true` when multi-AOV SDG capture (either a multi-frame OpenEXR burst or live `.exv`
/// stream recording) needs `depth_f32`, `motion_f32`, `semantic_u32`, and `instance_u32` allocated
/// and populated by the raygen shader.
#[inline]
const fn sdg_aovs_required(burst_active: bool, exv_active: bool) -> bool {
    burst_active || exv_active
}

/// Returns `true` when the OptiX AI denoiser pass is active for the interactive viewport display
/// (`settings` and `has_rr_ptrs`: beauty pass only, with DLSS SR/RR off and not in Wireframe mode).
#[inline]
const fn will_run_optix_denoiser(settings: &DemoSettings, has_rr_ptrs: bool) -> bool {
    let launch_aov = settings.launch_aov_mode();
    let wireframe = launch_aov == crate::wireframe::AOV_WIREFRAME;
    let rr_export = !wireframe && (settings.dlss_rr_on || has_rr_ptrs);
    let dlss_any = !wireframe && (settings.dlss_on || rr_export);
    settings.denoiser_on && !dlss_any && launch_aov == 0
}

/// Returns `true` when the OptiX AI denoiser should run on this frame — either for the viewport
/// display ([`will_run_optix_denoiser`]) or to produce clean denoised linear Beauty for an `.exv`
/// frame being captured (`recording_exv_this_frame && settings.exv_routing.beauty_source.is_denoised()`),
/// regardless of whether the viewport AI display mode is `Off`, `OptiX`, `DLSS SR`, or `DLSS RR`.
///
/// Single source of truth shared between the per-frame render loop (`will_run_denoiser`) and
/// `.exv` clip header metadata (`ExvClipMetadata::beauty_denoised`). Never runs on non-Beauty
/// AOVs or Wireframe passes (where `albedo_f32`/`normal_f32` hold non-PBR guide data).
#[inline]
const fn should_run_optix_denoiser_for_frame(
    settings: &DemoSettings,
    has_rr_ptrs: bool,
    recording_exv_this_frame: bool,
) -> bool {
    if settings.launch_aov_mode() != 0 {
        return false;
    }
    will_run_optix_denoiser(settings, has_rr_ptrs)
        || (recording_exv_this_frame && settings.exv_routing.beauty_source.is_denoised())
}

/// Returns `true` when DLSS sub-pixel jitter runs this frame. Jitter restarts accumulation every
/// frame, and an SDG burst needs `target_accum` accumulated samples per frame, so a burst renders
/// unjittered.
#[inline]
const fn dlss_jitter_active(dlss_any: bool, aov_mode: u32, burst_active: bool) -> bool {
    dlss_any && aov_mode == 0 && !burst_active
}

/// Returns `(spin, orbit)`: whether the classic-stage fractal spin and the satellite orbit
/// advance this frame. Both restart accumulation every frame, so both pause during an SDG burst.
#[inline]
fn classic_animation(settings: &DemoSettings, burst_active: bool) -> (bool, bool) {
    let show_classic = settings.csg_mode == 0 || settings.csg_show_fractal;
    let spin = show_classic && settings.auto_rotate && !burst_active;
    let orbit = show_classic
        && settings.sat_on
        && settings.sat_orbit
        && settings.sat_count > 0
        && !burst_active;
    (spin, orbit)
}

/// Whether the render launch about to run becomes the motion-history reference (`prev_camera`
/// and the classic instance poses) for the next one.
///
/// Shutter subframes (`!publish_frame`) share the history of their published frame. During an SDG
/// burst a frame accumulates over several launches, so the history moves only when a burst frame
/// completes (done next to the burst bookkeeping): every accumulated launch of burst frame `N`
/// and its exported motion AOV then refer to burst frame `N - 1`.
fn commits_motion_history(publish_frame: bool, burst_active: bool) -> bool {
    publish_frame && !burst_active
}

/// Returns `true` when a crowd LOD change on a non-stepping frame is applied by the CUDA crowd
/// backend. Explicit `Cuda` always uses it (it never downgrades to the CPU); `Auto` uses it only
/// for a frozen crowd and otherwise re-evaluates on the CPU.
#[inline]
const fn crowd_lod_refresh_on_cuda(backend: CrowdBackend, freeze_now: bool) -> bool {
    match backend {
        CrowdBackend::Cuda => true,
        CrowdBackend::Auto => freeze_now,
        CrowdBackend::Cpu => false,
    }
}

/// Build options for the throwaway Smart View probe IAS (`compact = false`: compaction would add
/// an allocation and a synchronous stall for a structure that lives for one probe launch).
fn probe_ias_build_opts() -> BuildOptions {
    BuildOptions {
        prefer_fast_trace: true,
        compact: false,
        ..Default::default()
    }
}

/// Looks up kernel `name` in the loaded tonemap `module`.
fn cu_module_function(module: cu::CUmodule, name: &CStr) -> Result<cu::CUfunction, String> {
    let mut func: cu::CUfunction = std::ptr::null_mut();
    // SAFETY: `module` was loaded by `cuModuleLoadData` on the current context, `name` is
    // NUL-terminated and `func` is a valid out-pointer.
    let res = unsafe { cu::cuModuleGetFunction(&mut func, module, name.as_ptr()) };
    if res != cu::cudaError_enum_CUDA_SUCCESS {
        return Err(format!(
            "cuModuleGetFunction({}) failed ({res:?})",
            name.to_string_lossy()
        ));
    }
    Ok(func)
}

/// Returns the current `launch_params.cuh` bytes (from disk when present so `ReloadShader`
/// invalidates the PTX cache on header edits, else the embedded copy).
fn launch_params_cache_blob() -> Vec<u8> {
    std::fs::read(LAUNCH_PARAMS_CUH_PATH)
        .unwrap_or_else(|_| LAUNCH_PARAMS_CUH.as_bytes().to_vec())
}

/// Returns the current `cache_desc.cuh` bytes (from disk when present so `ReloadShader`
/// invalidates `raytracer.ptx` on header edits, else the embedded copy).
fn cache_desc_cache_blob() -> Vec<u8> {
    std::fs::read(CACHE_DESC_CUH_PATH)
        .unwrap_or_else(|_| crate::cuda_cache::CACHE_DESC_CUH.as_bytes().to_vec())
}

/// Include directories and extra PTX cache-key blobs (OptiX header-set digest, the CSG evaluator
/// text `csg_device::CSG_EVAL_CUH`, `launch_params.cuh`, and `cache_desc.cuh`) for compiling
/// `raytracer.cu`.
fn raytracer_ptx_inputs() -> Result<(Vec<String>, Vec<Vec<u8>>), String> {
    let optix = optix_headers()?;
    let mut include_dirs = Vec::with_capacity(4);
    include_dirs.push(optix.include.clone());
    if let Some(p) = find_cuda_include() {
        include_dirs.push(p);
    }
    include_dirs.push(csg_device::csg_eval_cuh_dir().to_string());
    include_dirs.push(SHADERS_DIR.to_string());
    Ok((
        include_dirs,
        vec![
            optix.digest.to_vec(),
            csg_device::CSG_EVAL_CUH.as_bytes().to_vec(),
            launch_params_cache_blob(),
            cache_desc_cache_blob(),
        ],
    ))
}

/// Include directories and extra PTX cache-key blobs (OptiX header-set digest, `CSG_PRELUDE_CUH`,
/// `CSG_BK_SDF_CUH`, and `launch_params.cuh`) for compiling strict-FP32 `csg_sdf.cu`.
fn csg_sdf_ptx_inputs() -> Result<(Vec<String>, Vec<Vec<u8>>), String> {
    let optix = optix_headers()?;
    let mut include_dirs = Vec::with_capacity(4);
    include_dirs.push(optix.include.clone());
    if let Some(p) = find_cuda_include() {
        include_dirs.push(p);
    }
    include_dirs.push(csg_device::csg_eval_cuh_dir().to_string());
    include_dirs.push(SHADERS_DIR.to_string());
    Ok((
        include_dirs,
        vec![
            optix.digest.to_vec(),
            csg_device::CSG_PRELUDE_CUH.as_bytes().to_vec(),
            csg_device::CSG_BK_SDF_CUH.as_bytes().to_vec(),
            launch_params_cache_blob(),
        ],
    ))
}

/// Compiles `raytracer.cu` (`rt_src`, fast-math) and `csg_sdf.cu` (`sdf_src`, strict IEEE-754
/// FP32) through the PTX cache and builds the OptiX pipeline from both modules. A cached image
/// that OptiX rejects is evicted and recompiled once ([`load_ptx_cached`] /
/// [`load_ptx_cached_with_math`]).
///
/// [`load_ptx_cached`]: crate::gpu_export::load_ptx_cached
/// [`load_ptx_cached_with_math`]: crate::gpu_export::load_ptx_cached_with_math
fn raytracer_pipeline_from_source(
    rt_src: &str,
    sdf_src: &str,
    optix_ctx: &Arc<DeviceContext>,
    stream: &Stream,
) -> Result<OptixPipelineSet, String> {
    let (rt_incs, rt_blobs) = raytracer_ptx_inputs()?;
    let rt_blob_refs: Vec<&[u8]> = rt_blobs.iter().map(Vec::as_slice).collect();
    let (sdf_incs, sdf_blobs) = csg_sdf_ptx_inputs()?;
    let sdf_blob_refs: Vec<&[u8]> = sdf_blobs.iter().map(Vec::as_slice).collect();
    crate::gpu_export::load_ptx_cached(
        rt_src,
        "raytracer.cu",
        "compute_75",
        &rt_incs,
        &rt_blob_refs,
        |rt_ptx| {
            crate::gpu_export::load_ptx_cached_with_math(
                sdf_src,
                "csg_sdf.cu",
                "compute_75",
                &sdf_incs,
                &sdf_blob_refs,
                nvrtc::MathMode::StrictF32,
                |sdf_ptx| build_optix_pipeline(optix_ctx, stream, rt_ptx, sdf_ptx),
            )
        },
    )
}

/// Compiles both `raytracer.cu` and `csg_sdf.cu` OptiX `Module`s concurrently via
/// `Module::with_tasks` on a single shared scoped worker pool, falling back cleanly to
/// `Module::new` if task-based compilation is unavailable.
fn compile_optix_modules_pair_parallel(
    optix_ctx: &Arc<DeviceContext>,
    mod_opts: &ModuleOptions<'_>,
    pipe_opts: &PipelineOptions,
    rt_ptx: &[u8],
    sdf_ptx: &[u8],
) -> Result<(Arc<Module>, Arc<Module>), String> {
    let rt_start = Module::with_tasks(optix_ctx, mod_opts, pipe_opts, rt_ptx);
    let sdf_start = Module::with_tasks(optix_ctx, mod_opts, pipe_opts, sdf_ptx);
    let ((rt_pending, rt_first), (sdf_pending, sdf_first)) = match (rt_start, sdf_start) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(optix::Error::Unavailable(_)), _) | (_, Err(optix::Error::Unavailable(_))) => {
            let (rt_mod, _) = Module::new(optix_ctx, mod_opts, pipe_opts, rt_ptx)
                .map_err(|e| format!("Module::new(raytracer): {e}"))?;
            let (sdf_mod, _) = Module::new(optix_ctx, mod_opts, pipe_opts, sdf_ptx)
                .map_err(|e| format!("Module::new(csg_sdf): {e}"))?;
            return Ok((rt_mod, sdf_mod));
        }
        (Err(e), _) => return Err(format!("Module::with_tasks(raytracer): {e}")),
        (_, Err(e)) => return Err(format!("Module::with_tasks(csg_sdf): {e}")),
    };

    let worker_count = thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    let queue_state = Mutex::new((
        VecDeque::from([(0usize, rt_first), (1usize, sdf_first)]),
        0usize,
        false,
    ));
    let queue_cv = Condvar::new();
    let pendings = [&rt_pending, &sdf_pending];

    thread::scope(|scope| {
        for _ in 0..worker_count {
            let state_ref = &queue_state;
            let cv_ref = &queue_cv;
            let pendings_ref = &pendings;
            scope.spawn(move || {
                loop {
                    let (mod_idx, mut task) = {
                        let mut guard = state_ref
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        loop {
                            if guard.2 {
                                return;
                            }
                            if let Some(item) = guard.0.pop_front() {
                                guard.1 += 1;
                                break item;
                            }
                            if guard.1 == 0 {
                                return;
                            }
                            guard = cv_ref
                                .wait(guard)
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                        }
                    };

                    let exec_res = task.execute(8);
                    let mut guard = state_ref
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.1 = guard.1.saturating_sub(1);
                    match exec_res {
                        Ok(more) => {
                            for next in more {
                                guard.0.push_back((mod_idx, next));
                            }
                        }
                        Err(_) => {
                            guard.2 = true;
                            guard.0.clear();
                            for pending_ref in pendings_ref {
                                if let Err(cancel_err) = pending_ref.cancel(false) {
                                    eprintln!(
                                        "nv-demo: OptiX parallel compile cancel warning: {cancel_err}"
                                    );
                                }
                            }
                        }
                    }
                    cv_ref.notify_all();
                }
            });
        }
    });

    let (rt_mod, _) = rt_pending
        .finish()
        .map_err(|e| format!("PendingModule::finish(raytracer): {e}"))?;
    let (sdf_mod, _) = sdf_pending
        .finish()
        .map_err(|e| format!("PendingModule::finish(csg_sdf): {e}"))?;
    Ok((rt_mod, sdf_mod))
}

/// Render, probe, SDG, and sun-column bake pipelines of one compiled `raytracer.cu`:
/// `(pipeline, render SBT, probe SBT, SDG SBT, sun-bake SBT, per-kind stack needs)`.
type OptixPipelineSet = (
    Pipeline,
    ShaderBindingTable,
    ShaderBindingTable,
    ShaderBindingTable,
    ShaderBindingTable,
    StackSizes,
);

/// `optixTrace` recursion of `raytracer.cu`: only raygen programs trace (bounces and shadow rays
/// are loops in raygen), so hit programs never nest a trace.
const PIPELINE_MAX_TRACE_DEPTH: u32 = 1;

/// Traversable graph depth: one IAS over GASes (`single_level_instancing`).
const PIPELINE_MAX_GRAPH_DEPTH: u32 = 2;

/// Sizes the pipeline stack from the linked programs' own needs (`optixUtilComputeStackSizes`
/// with [`PIPELINE_MAX_TRACE_DEPTH`], no callables): continuation stack
/// `css_rg + max(css_ch, css_ms, css_is + css_ah)` of the programs actually linked. The CSG
/// evaluator's span stack (`csg_eval.cuh` caps `CSG_MAX_SPANS` / `CSG_MAX_STACK`) is not part
/// of it: it is per-thread local memory of the evaluator functions (`__local_depot`), which the
/// driver sizes from the module, so a cap change needs no stack constant here.
fn size_pipeline_stack(
    pipeline: &Pipeline,
    groups: &[Arc<ProgramGroup>],
) -> Result<StackSizes, String> {
    let mut needs = StackSizes::default();
    for group in groups {
        needs
            .accumulate(group, Some(pipeline))
            .map_err(|e| format!("optixProgramGroupGetStackSize: {e}"))?;
    }
    let stack = needs
        .compute(PIPELINE_MAX_TRACE_DEPTH, 0, 0)
        .map_err(|e| format!("pipeline stack size: {e}"))?;
    pipeline
        .set_stack(stack, PIPELINE_MAX_GRAPH_DEPTH)
        .map_err(|e| format!("optixPipelineSetStackSize: {e}"))?;
    Ok(needs)
}

fn build_optix_pipeline(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Stream,
    rt_ptx: &[u8],
    sdf_ptx: &[u8],
) -> Result<OptixPipelineSet, String> {
    let mut opts = PipelineOptions::new("params", std::mem::size_of::<LaunchParams>(), 8)
        .map_err(|e| format!("PipelineOptions: {e}"))?;
    opts.attribute_values = 5;
    opts.single_level_instancing = true;
    opts.primitive_types =
        (optix::sys::OptixPrimitiveTypeFlags_OPTIX_PRIMITIVE_TYPE_FLAGS_CUSTOM
            | optix::sys::OptixPrimitiveTypeFlags_OPTIX_PRIMITIVE_TYPE_FLAGS_TRIANGLE) as u32;
    opts.opacity_micromaps = true;
    let mod_opts = ModuleOptions::default();
    let (module, csg_sdf_module) =
        compile_optix_modules_pair_parallel(optix_ctx, &mod_opts, &opts, rt_ptx, sdf_ptx)?;

    let raygen =
        ProgramGroup::raygen(&module, "__raygen__render").map_err(|e| format!("raygen: {e}"))?;
    let raygen_probe = ProgramGroup::raygen(&module, "__raygen__score_views")
        .map_err(|e| format!("raygen_probe: {e}"))?;
    let raygen_sdg = ProgramGroup::raygen(&module, "__raygen__sdg_keypoints")
        .map_err(|e| format!("raygen_sdg: {e}"))?;
    let raygen_sun_bake = ProgramGroup::raygen(&module, "__raygen__bake_sun_cols")
        .map_err(|e| format!("raygen_sun_bake: {e}"))?;
    let miss = ProgramGroup::miss(&module, "__miss__miss").map_err(|e| format!("miss: {e}"))?;
    let miss_shadow =
        ProgramGroup::miss(&module, "__miss__shadow").map_err(|e| format!("miss_shadow: {e}"))?;

    // Paired `[primary, shadow]` hit groups (`SBT_STRIDE = 2`, 18 records total):
    // 0,1: Floor/Mesh/Neon | 2,3: Fractal | 4,5: Sphere | 6,7: OMM | 8,9: CSG RPN |
    // 10,11: CSG Prim/pure-union Multi-AABB | 12,13: CSG first-hit-union Multi-AABB |
    // 14,15: CSG smooth-Boolean strict-FP32 SDF (`csg_sdf.cu`) |
    // 16,17: CSG RoadTerrainTile 8x8-cell sub-patch Multi-AABB
    let hit_floor = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__hit")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_floor: {e}"))?;
    let hit_floor_shadow = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__shadow")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_floor_shadow: {e}"))?;
    let hit_fractal = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__fractal")),
            intersection: Some((&module, "__intersection__fractal")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_fractal: {e}"))?;
    let hit_fractal_shadow = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__shadow")),
            intersection: Some((&module, "__intersection__fractal_shadow")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_fractal_shadow: {e}"))?;
    let hit_sphere = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__fractal")),
            intersection: Some((&module, "__intersection__sphere")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_sphere: {e}"))?;
    let hit_sphere_shadow = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__shadow")),
            intersection: Some((&module, "__intersection__sphere_shadow")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_sphere_shadow: {e}"))?;
    let hit_omm = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__hit")),
            any_hit: Some((&module, "__anyhit__omm")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_omm: {e}"))?;
    let hit_omm_shadow = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__shadow")),
            any_hit: Some((&module, "__anyhit__omm")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_omm_shadow: {e}"))?;
    let hit_csg = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__csg")),
            intersection: Some((&module, "__intersection__csg")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_csg: {e}"))?;
    let hit_csg_shadow = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__shadow")),
            intersection: Some((&module, "__intersection__csg_shadow")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_csg_shadow: {e}"))?;
    let hit_csg_prim = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__csg")),
            intersection: Some((&module, "__intersection__csg_prim")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_csg_prim: {e}"))?;
    let hit_csg_prim_shadow = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__shadow")),
            intersection: Some((&module, "__intersection__csg_prim_shadow")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_csg_prim_shadow: {e}"))?;
    // FIRST_HIT_UNION multi-AABB GASes: own programs, so the heavier exact per-part rule
    // (csg-rs `csg_union_part_hit`, ~193 registers) does not tax the single-primitive group.
    let hit_csg_union = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__csg")),
            intersection: Some((&module, "__intersection__csg_union_part")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_csg_union: {e}"))?;
    let hit_csg_union_shadow = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__shadow")),
            intersection: Some((&module, "__intersection__csg_union_part_shadow")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_csg_union_shadow: {e}"))?;
    // Smooth-Boolean compounds (`HAS_SMOOTH_BOOL`, SBT 14 & 15): strict IEEE-754 FP32 SDF
    // sphere-tracing intersection programs isolated in `csg_sdf_module`, paired with the main
    // module's `__closesthit__csg` and `__closesthit__shadow`.
    let hit_csg_sdf = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__csg")),
            intersection: Some((&csg_sdf_module, "__intersection__csg_sdf")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_csg_sdf: {e}"))?;
    let hit_csg_sdf_shadow = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__shadow")),
            intersection: Some((&csg_sdf_module, "__intersection__csg_sdf_shadow")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_csg_sdf_shadow: {e}"))?;
    // Hardware RT-Core 8x8-cell sub-patch RoadTerrainTile GASes (SBT 16 & 17): dedicated
    // intersection programs linking ONLY `csg_intersect_road_terrain_patch_direct`, keeping SBT
    // 10/11 free of road-tile register pressure and SBT 16/17 free of unrelated curve/torus code.
    let hit_csg_road = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__csg")),
            intersection: Some((&module, "__intersection__csg_road")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_csg_road: {e}"))?;
    let hit_csg_road_shadow = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__shadow")),
            intersection: Some((&module, "__intersection__csg_road_shadow")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_csg_road_shadow: {e}"))?;

    let groups = [
        raygen.clone(),
        raygen_probe.clone(),
        raygen_sdg.clone(),
        raygen_sun_bake.clone(),
        miss.clone(),
        miss_shadow.clone(),
        hit_floor.clone(),
        hit_floor_shadow.clone(),
        hit_fractal.clone(),
        hit_fractal_shadow.clone(),
        hit_sphere.clone(),
        hit_sphere_shadow.clone(),
        hit_omm.clone(),
        hit_omm_shadow.clone(),
        hit_csg.clone(),
        hit_csg_shadow.clone(),
        hit_csg_prim.clone(),
        hit_csg_prim_shadow.clone(),
        hit_csg_union.clone(),
        hit_csg_union_shadow.clone(),
        hit_csg_sdf.clone(),
        hit_csg_sdf_shadow.clone(),
        hit_csg_road.clone(),
        hit_csg_road_shadow.clone(),
    ];
    let (pipeline, _) = Pipeline::new(
        optix_ctx,
        &opts,
        LinkOptions {
            max_trace_depth: PIPELINE_MAX_TRACE_DEPTH,
            max_graph_depth: PIPELINE_MAX_GRAPH_DEPTH,
            ..LinkOptions::default()
        },
        &groups,
    )
    .map_err(|e| format!("Pipeline::new: {e}"))?;
    let stack_needs = size_pipeline_stack(&pipeline, &groups)?;

    let miss_recs = [
        SbtRecord::new(&miss, 0u32).map_err(|e| format!("sbt miss0: {e}"))?,
        SbtRecord::new(&miss_shadow, 0u32).map_err(|e| format!("sbt miss1: {e}"))?,
    ];
    let hit_recs = [
        SbtRecord::new(&hit_floor, 0u32).map_err(|e| format!("sbt hit0: {e}"))?,
        SbtRecord::new(&hit_floor_shadow, 0u32).map_err(|e| format!("sbt hit1: {e}"))?,
        SbtRecord::new(&hit_fractal, 0u32).map_err(|e| format!("sbt hit2: {e}"))?,
        SbtRecord::new(&hit_fractal_shadow, 0u32).map_err(|e| format!("sbt hit3: {e}"))?,
        SbtRecord::new(&hit_sphere, 0u32).map_err(|e| format!("sbt hit4: {e}"))?,
        SbtRecord::new(&hit_sphere_shadow, 0u32).map_err(|e| format!("sbt hit5: {e}"))?,
        SbtRecord::new(&hit_omm, 0u32).map_err(|e| format!("sbt hit6: {e}"))?,
        SbtRecord::new(&hit_omm_shadow, 0u32).map_err(|e| format!("sbt hit7: {e}"))?,
        SbtRecord::new(&hit_csg, 0u32).map_err(|e| format!("sbt hit8: {e}"))?,
        SbtRecord::new(&hit_csg_shadow, 0u32).map_err(|e| format!("sbt hit9: {e}"))?,
        SbtRecord::new(&hit_csg_prim, 0u32).map_err(|e| format!("sbt hit10: {e}"))?,
        SbtRecord::new(&hit_csg_prim_shadow, 0u32).map_err(|e| format!("sbt hit11: {e}"))?,
        SbtRecord::new(&hit_csg_union, 0u32).map_err(|e| format!("sbt hit12: {e}"))?,
        SbtRecord::new(&hit_csg_union_shadow, 0u32).map_err(|e| format!("sbt hit13: {e}"))?,
        SbtRecord::new(&hit_csg_sdf, 0u32).map_err(|e| format!("sbt hit14: {e}"))?,
        SbtRecord::new(&hit_csg_sdf_shadow, 0u32).map_err(|e| format!("sbt hit15: {e}"))?,
        SbtRecord::new(&hit_csg_road, 0u32).map_err(|e| format!("sbt hit16: {e}"))?,
        SbtRecord::new(&hit_csg_road_shadow, 0u32).map_err(|e| format!("sbt hit17: {e}"))?,
    ];
    let sbt = ShaderBindingTable::new(
        stream,
        &SbtRecord::new(&raygen, 0u32).map_err(|e| format!("sbt raygen: {e}"))?,
        &miss_recs,
        &hit_recs,
    )
    .map_err(|e| format!("SBT::new: {e}"))?;
    let probe_sbt = ShaderBindingTable::new(
        stream,
        &SbtRecord::new(&raygen_probe, 0u32).map_err(|e| format!("sbt probe raygen: {e}"))?,
        &miss_recs,
        &hit_recs,
    )
    .map_err(|e| format!("probe SBT::new: {e}"))?;
    let sdg_sbt = ShaderBindingTable::new(
        stream,
        &SbtRecord::new(&raygen_sdg, 0u32).map_err(|e| format!("sbt sdg raygen: {e}"))?,
        &miss_recs,
        &hit_recs,
    )
    .map_err(|e| format!("sdg SBT::new: {e}"))?;
    let sun_bake_sbt = ShaderBindingTable::new(
        stream,
        &SbtRecord::new(&raygen_sun_bake, 0u32)
            .map_err(|e| format!("sbt sun-bake raygen: {e}"))?,
        &miss_recs,
        &hit_recs,
    )
    .map_err(|e| format!("sun-bake SBT::new: {e}"))?;

    Ok((pipeline, sbt, probe_sbt, sdg_sbt, sun_bake_sbt, stack_needs))
}

/// Creates the OptiX AI denoiser and returns `(denoiser, is_temporal, downgrade_reason)`.
///
/// A `TemporalAov` request falls back to `Aov` when the driver rejects it; `downgrade_reason`
/// then says why, so the caller reports which model actually runs.
fn create_denoiser(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Arc<Stream>,
    width: u32,
    height: u32,
    temporal: bool,
) -> Result<(Denoiser, bool, Option<String>), String> {
    let mut downgrade = None;
    if temporal {
        match Denoiser::new(
            optix_ctx,
            stream,
            DenoiserOptions {
                model: DenoiserModel::TemporalAov,
                albedo: true,
                normal: true,
                ..Default::default()
            },
            width,
            height,
        ) {
            Ok(d) => return Ok((d, true, None)),
            Err(e) => {
                downgrade = Some(format!(
                    "Temporal denoiser unavailable ({e}); running the non-temporal Aov denoiser"
                ));
            }
        }
    }
    let d = Denoiser::new(
        optix_ctx,
        stream,
        DenoiserOptions {
            model: DenoiserModel::Aov,
            albedo: true,
            normal: true,
            ..Default::default()
        },
        width,
        height,
    )
    .map_err(|e| format!("Aov denoiser creation failed: {e}"))?;
    Ok((d, false, downgrade))
}

fn build_uv_sphere(stacks: u32, slices: u32) -> Vec<[f32; 3]> {
    use std::f32::consts::{PI, TAU};
    let mut tris = Vec::with_capacity((stacks * slices * 6) as usize);
    let pt = |i: u32, j: u32| -> [f32; 3] {
        let phi = PI * (i as f32 / stacks as f32);
        let theta = TAU * (j as f32 / slices as f32);
        let s = phi.sin();
        [s * theta.cos(), phi.cos(), s * theta.sin()]
    };
    for i in 0..stacks {
        for j in 0..slices {
            let p00 = pt(i, j);
            let p10 = pt(i + 1, j);
            let p11 = pt(i + 1, j + 1);
            let p01 = pt(i, j + 1);
            if i > 0 {
                tris.extend_from_slice(&[p00, p11, p01]);
            }
            if i + 1 < stacks {
                tris.extend_from_slice(&[p00, p10, p11]);
            }
        }
    }
    tris
}

fn build_sphere_mesh_gas(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Arc<Stream>,
    scratch: &mut Scratch,
    u_segs: u32,
    v_segs: u32,
) -> Result<Arc<Accel>, String> {
    let sphere_tris = build_uv_sphere(v_segs.max(4), u_segs.max(4));
    let sphere_verts = DeviceBuffer::from_host(stream, &sphere_tris)
        .map_err(|e| format!("glass mesh vertex upload failed: {e}"))?;
    // `compact = false`: the mesh is rebuilt on every "Sat U/V segs" slider tick, and compaction
    // would add an allocation and a synchronous stall to each tick.
    let tri_build_opts = BuildOptions {
        prefer_fast_trace: true,
        compact: false,
        ..Default::default()
    };
    Accel::triangles(
        optix_ctx,
        stream,
        scratch,
        &[TriangleMesh {
            flags: &[GeometryFlags::DISABLE_ANYHIT],
            ..TriangleMesh::new(&sphere_verts)
        }],
        tri_build_opts,
    )
    .map_err(|e| format!("glass mesh GAS build failed: {e}"))
}

fn build_torus_ring(major_r: f32, minor_r: f32, segs: u32, tube_segs: u32) -> Vec<[f32; 3]> {
    use std::f32::consts::TAU;
    let mut tris = Vec::with_capacity((segs * tube_segs * 6) as usize);
    let pt = |i: u32, j: u32| -> [f32; 3] {
        let u = TAU * (i as f32 / segs as f32);
        let v = TAU * (j as f32 / tube_segs as f32);
        let r = major_r + minor_r * v.cos();
        [r * u.cos(), minor_r * v.sin(), r * u.sin()]
    };
    for i in 0..segs {
        for j in 0..tube_segs {
            let p00 = pt(i, j);
            let p10 = pt(i + 1, j);
            let p11 = pt(i + 1, j + 1);
            let p01 = pt(i, j + 1);
            tris.extend_from_slice(&[p00, p10, p11, p00, p11, p01]);
        }
    }
    tris
}

/// Exact 1-Lipschitz 2D SDF for the perforated filigree halo band; matches `filigree_sdf` in
/// `shaders/raytracer.cu` bit-for-bit. `<= 0` is solid metal, `> 0` is transparent cutout.
fn filigree_sdf(u: f32, v: f32) -> f32 {
    let d_border = v.min(1.0 - v) - 0.06;
    let s1 = u * 2.0 + v * 2.0;
    let f1 = s1 - s1.floor();
    let d_diag1 = ((f1 - 0.5).abs() - 0.075) * 0.353_553_38;
    let s2 = u * 2.0 - v * 2.0 + 4.0;
    let f2 = s2 - s2.floor();
    let d_diag2 = ((f2 - 0.5).abs() - 0.075) * 0.353_553_38;
    let dx = u - 0.5;
    let dy = v - 0.5;
    let d_ring = ((dx * dx + dy * dy).sqrt() - 0.30).abs() - 0.042;
    let cu = u.min(1.0 - u);
    let cv = v.min(1.0 - v);
    let d_corner = ((cu * cu + cv * cv).sqrt() - 0.22).abs() - 0.036;
    d_border.min(d_diag1.min(d_diag2).min(d_ring.min(d_corner)))
}

/// Builds a cylindrical filigree halo band (`segs` quads = `2 * segs` triangles).
/// Even triangles `(p00, p10, p11)` have UVs `(0,0)-(1,0)-(1,1)`; odd triangles `(p00, p11, p01)`
/// have UVs `(0,0)-(1,1)-(0,1)` so all quads share just two opacity micromaps.
fn build_filigree_band_tris(radius: f32, half_h: f32, segs: u32) -> Vec<[f32; 3]> {
    use std::f32::consts::TAU;
    let mut tris = Vec::with_capacity((segs * 6) as usize);
    for i in 0..segs {
        let a0 = TAU * (i as f32 / segs as f32);
        let a1 = TAU * ((i + 1) as f32 / segs as f32);
        let p00 = [radius * a0.cos(), -half_h, radius * a0.sin()];
        let p10 = [radius * a1.cos(), -half_h, radius * a1.sin()];
        let p11 = [radius * a1.cos(), half_h, radius * a1.sin()];
        let p01 = [radius * a0.cos(), half_h, radius * a0.sin()];
        tris.extend_from_slice(&[p00, p10, p11, p00, p11, p01]);
    }
    tris
}

/// Bakes 2 shared 4-state opacity micromaps (`[even, odd]`) at subdivision `level` using
/// 1-Lipschitz SDF circumradius bounds so OMM and Any-Hit are pixel-identical.
fn bake_filigree_omm_bytes(level: u32) -> Result<Vec<u8>, String> {
    const STATE_TRANSPARENT: u8 = 0;
    const STATE_OPAQUE: u8 = 1;
    const STATE_UNKNOWN_TRANSPARENT: u8 = 2;
    const STATE_UNKNOWN_OPAQUE: u8 = 3;

    let micro_count = 1u32 << (2 * level);
    let bytes_per_map = ((micro_count as usize) * 2).div_ceil(8);
    let mut bytes = vec![0u8; bytes_per_map * 2];

    for (map_idx, odd) in [false, true].into_iter().enumerate() {
        let map_slice = &mut bytes[map_idx * bytes_per_map..(map_idx + 1) * bytes_per_map];
        for idx in 0..micro_count {
            let barys = micro_to_base_bary(idx, level)
                .map_err(|e| format!("micro_to_base_bary({idx}, {level}) failed: {e}"))?;
            let uvs: [[f32; 2]; 3] = barys.map(|[b1, b2]| {
                if odd {
                    [b1, b1 + b2]
                } else {
                    [b1 + b2, b2]
                }
            });
            let uc = (uvs[0][0] + uvs[1][0] + uvs[2][0]) * (1.0 / 3.0);
            let vc = (uvs[0][1] + uvs[1][1] + uvs[2][1]) * (1.0 / 3.0);
            let mut rad = 0.0f32;
            for [u, v] in uvs {
                let du = u - uc;
                let dv = v - vc;
                rad = rad.max((du * du + dv * dv).sqrt());
            }
            // Small safety margin covers f32 rounding so opaque/transparent claims are exact.
            let margin = rad * 1.02 + 1.0e-5;
            let d = filigree_sdf(uc, vc);
            let state = if d <= -margin {
                STATE_OPAQUE
            } else if d > margin {
                STATE_TRANSPARENT
            } else if d <= 0.0 {
                STATE_UNKNOWN_OPAQUE
            } else {
                STATE_UNKNOWN_TRANSPARENT
            };
            map_slice[(idx / 4) as usize] |= state << ((idx % 4) * 2);
        }
    }
    Ok(bytes)
}

/// Builds both the hardware OMM GAS and the unaccelerated Any-Hit GAS over the same filigree halo
/// geometry so toggling `OMM` vs `Any-Hit` is a fair, zero-overhead benchmark comparison.
fn build_omm_gases(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Arc<Stream>,
    scratch: &mut Scratch,
) -> Result<(Arc<Accel>, Arc<Accel>), String> {
    const OMM_SEGS: u32 = 24;
    const OMM_LEVEL: u32 = 5;
    let tris = build_filigree_band_tris(2.15, 0.45, OMM_SEGS);
    let tri_count = (tris.len() / 3) as u32;
    let verts = DeviceBuffer::from_host(stream, &tris)
        .map_err(|e| format!("OMM vertex upload failed: {e}"))?;

    let omm_bytes = bake_filigree_omm_bytes(OMM_LEVEL)?;
    let per_map_bytes = (omm_bytes.len() / 2) as u32;
    let omm_data = DeviceBuffer::from_host(stream, &omm_bytes)
        .map_err(|e| format!("OMM data upload failed: {e}"))?;
    let descs = [
        MicromapDesc::new(0, OMM_LEVEL as u16, MicromapFormat::FourState),
        MicromapDesc::new(per_map_bytes, OMM_LEVEL as u16, MicromapFormat::FourState),
    ];
    let omm_array = OpacityMicromapArray::build(
        optix_ctx,
        stream,
        scratch,
        &omm_data,
        &descs,
        MicromapOptions::default(),
    )
    .map_err(|e| format!("OpacityMicromapArray build failed: {e}"))?;

    let indices_host: Vec<i16> = (0..tri_count).map(|i| (i & 1) as i16).collect();
    let indices_buf = DeviceBuffer::from_host(stream, &indices_host)
        .map_err(|e| format!("OMM index upload failed: {e}"))?;
    let usage = [MicromapCount {
        count: tri_count,
        level: OMM_LEVEL,
        format: MicromapFormat::FourState,
    }];
    let build_opts = BuildOptions {
        prefer_fast_trace: true,
        random_vertex_access: true,
        ..Default::default()
    };

    // SAFETY: every index in `indices_buf` is `0` or `1` (both valid micromaps of `omm_array`
    // at `OMM_LEVEL` / `FourState`), and `usage` counts all `tri_count` references.
    let omm_use = unsafe {
        MicromapUse::indexed(&omm_array, MicromapIndices::I16(&indices_buf), 0, &usage)
    };
    let omm_gas = Accel::triangles(
        optix_ctx,
        stream,
        scratch,
        &[TriangleMesh {
            flags: &[GeometryFlags::NONE],
            micromap: Some(omm_use),
            ..TriangleMesh::new(&verts)
        }],
        build_opts,
    )
    .map_err(|e| format!("OMM GAS build failed: {e}"))?;

    let omm_anyhit_gas = Accel::triangles(
        optix_ctx,
        stream,
        scratch,
        &[TriangleMesh {
            flags: &[GeometryFlags::NONE],
            ..TriangleMesh::new(&verts)
        }],
        build_opts,
    )
    .map_err(|e| format!("OMM any-hit GAS build failed: {e}"))?;

    Ok((omm_gas, omm_anyhit_gas))
}

#[derive(Clone, Copy)]
struct SceneGas<'a> {
    floor: &'a Arc<Accel>,
    fractal: &'a Arc<Accel>,
    glass_analytic: &'a Arc<Accel>,
    glass_mesh: &'a Arc<Accel>,
    neon: &'a Arc<Accel>,
    omm: &'a Arc<Accel>,
    omm_anyhit: &'a Arc<Accel>,
}

/// Owned OptiX GAS bundle for the Classic showcase stage (floor, fractal, analytic + mesh glass
/// satellites, neon ring, hardware OMM + Any-Hit filigree halos). Built lazily on first demand so
/// pure-CSG startup skips `bake_filigree_omm_bytes` and all 7 classic GAS builds.
struct ClassicStageGases {
    floor_gas: Arc<Accel>,
    fractal_gas: Arc<Accel>,
    glass_analytic_gas: Arc<Accel>,
    glass_mesh_gas: Arc<Accel>,
    glass_mesh_segs: (u32, u32),
    neon_gas: Arc<Accel>,
    omm_gas: Arc<Accel>,
    omm_anyhit_gas: Arc<Accel>,
}

impl ClassicStageGases {
    fn build(
        optix_ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        scratch: &mut Scratch,
        sat_u_segs: u32,
        sat_v_segs: u32,
    ) -> Result<Self, String> {
        let floor_verts = DeviceBuffer::from_host(
            stream,
            &[
                [-15.0f32, -1.35, -15.0],
                [15.0, -1.35, -15.0],
                [15.0, -1.35, 15.0],
                [-15.0, -1.35, -15.0],
                [15.0, -1.35, 15.0],
                [-15.0, -1.35, 15.0],
            ],
        )
        .map_err(|e| format!("floor vertex upload failed: {e}"))?;
        let tri_build_opts = BuildOptions {
            random_vertex_access: true,
            ..BuildOptions::default()
        };
        let floor_gas = Accel::triangles(
            optix_ctx,
            stream,
            scratch,
            &[TriangleMesh {
                flags: &[GeometryFlags::DISABLE_ANYHIT],
                ..TriangleMesh::new(&floor_verts)
            }],
            tri_build_opts,
        )
        .map_err(|e| format!("floor GAS build failed: {e}"))?;

        let aabb_buf = DeviceBuffer::from_host(
            stream,
            &[Aabb {
                min: [-1.85, -1.85, -1.85],
                max: [1.85, 1.85, 1.85],
            }],
        )
        .map_err(|e| format!("fractal AABB upload failed: {e}"))?;
        let fractal_gas = Accel::custom(
            optix_ctx,
            stream,
            scratch,
            &[CustomPrimitives::new(&aabb_buf)],
            BuildOptions::default(),
        )
        .map_err(|e| format!("fractal GAS build failed: {e}"))?;

        let sphere_aabb_buf = DeviceBuffer::from_host(
            stream,
            &[Aabb {
                min: [-1.0, -1.0, -1.0],
                max: [1.0, 1.0, 1.0],
            }],
        )
        .map_err(|e| format!("sphere AABB upload failed: {e}"))?;
        let glass_analytic_gas = Accel::custom(
            optix_ctx,
            stream,
            scratch,
            &[CustomPrimitives::new(&sphere_aabb_buf)],
            BuildOptions::default(),
        )
        .map_err(|e| format!("glass analytic GAS build failed: {e}"))?;

        let glass_mesh_segs = (sat_u_segs, sat_v_segs);
        let glass_mesh_gas =
            build_sphere_mesh_gas(optix_ctx, stream, scratch, sat_u_segs, sat_v_segs)?;

        let ring_tris = build_torus_ring(1.95, 0.045, 72, 14);
        let ring_verts = DeviceBuffer::from_host(stream, &ring_tris)
            .map_err(|e| format!("neon ring vertex upload failed: {e}"))?;
        let neon_gas = Accel::triangles(
            optix_ctx,
            stream,
            scratch,
            &[TriangleMesh {
                flags: &[GeometryFlags::DISABLE_ANYHIT],
                ..TriangleMesh::new(&ring_verts)
            }],
            tri_build_opts,
        )
        .map_err(|e| format!("neon GAS build failed: {e}"))?;

        let (omm_gas, omm_anyhit_gas) = build_omm_gases(optix_ctx, stream, scratch)?;
        Ok(Self {
            floor_gas,
            fractal_gas,
            glass_analytic_gas,
            glass_mesh_gas,
            glass_mesh_segs,
            neon_gas,
            omm_gas,
            omm_anyhit_gas,
        })
    }

    fn as_scene_gas(&self) -> SceneGas<'_> {
        SceneGas {
            floor: &self.floor_gas,
            fractal: &self.fractal_gas,
            glass_analytic: &self.glass_analytic_gas,
            glass_mesh: &self.glass_mesh_gas,
            neon: &self.neon_gas,
            omm: &self.omm_gas,
            omm_anyhit: &self.omm_anyhit_gas,
        }
    }
}

fn ensure_classic_gases<'a>(
    slot: &'a mut Option<ClassicStageGases>,
    optix_ctx: &Arc<DeviceContext>,
    stream: &Arc<Stream>,
    scratch: &mut Scratch,
    sat_u_segs: u32,
    sat_v_segs: u32,
) -> Result<&'a mut ClassicStageGases, String> {
    if slot.is_none() {
        *slot = Some(ClassicStageGases::build(
            optix_ctx, stream, scratch, sat_u_segs, sat_v_segs,
        )?);
    }
    slot.as_mut()
        .ok_or_else(|| "Classic stage GAS bundle missing after init".to_string())
}

fn ensure_empty_dummy_gas<'a>(
    slot: &'a mut Option<Arc<Accel>>,
    optix_ctx: &Arc<DeviceContext>,
    stream: &Arc<Stream>,
    scratch: &mut Scratch,
) -> Result<&'a Arc<Accel>, String> {
    if slot.is_none() {
        let aabb_buf = DeviceBuffer::from_host(
            stream,
            &[Aabb {
                min: [-0.01, -0.01, -0.01],
                max: [0.01, 0.01, 0.01],
            }],
        )
        .map_err(|e| format!("empty dummy AABB upload failed: {e}"))?;
        let gas = Accel::custom(
            optix_ctx,
            stream,
            scratch,
            &[CustomPrimitives::new(&aabb_buf)],
            BuildOptions {
                compact: false,
                ..BuildOptions::default()
            },
        )
        .map_err(|e| format!("empty dummy GAS build failed: {e}"))?;
        *slot = Some(gas);
    }
    slot.as_ref()
        .ok_or_else(|| "Empty dummy GAS missing after init".to_string())
}

/// Builds the row-major 3x4 OptiX TLAS instance transform `T * R_z * R_y * R_x * S`
/// for the Hero Fractal.
///
/// - `translate`: world-space position `[tx, ty, tz]` in meters (non-finite components default to `0.0`).
/// - `rotate_deg`: Euler angles `[rx, ry, rz]` in degrees applied in `R_z * R_y * R_x` order
///   (non-finite components default to `0.0`).
/// - `scale`: uniform object-to-world scale clamped to `0.05..=50.0` (non-finite defaults to `1.0`).
pub fn fractal_instance_transform(
    translate: [f32; 3],
    rotate_deg: [f32; 3],
    scale: f32,
) -> [f32; 12] {
    let tx = if translate[0].is_finite() { translate[0] } else { 0.0 };
    let ty = if translate[1].is_finite() { translate[1] } else { 0.0 };
    let tz = if translate[2].is_finite() { translate[2] } else { 0.0 };
    let rx = if rotate_deg[0].is_finite() {
        rotate_deg[0].to_radians()
    } else {
        0.0
    };
    let ry = if rotate_deg[1].is_finite() {
        rotate_deg[1].to_radians()
    } else {
        0.0
    };
    let rz = if rotate_deg[2].is_finite() {
        rotate_deg[2].to_radians()
    } else {
        0.0
    };
    let s = if scale.is_finite() {
        scale.clamp(0.05, 50.0)
    } else {
        1.0
    };
    let lin = glam::Mat3::from_rotation_z(rz)
        * glam::Mat3::from_rotation_y(ry)
        * glam::Mat3::from_rotation_x(rx)
        * s;
    [
        lin.x_axis.x,
        lin.y_axis.x,
        lin.z_axis.x,
        tx,
        lin.x_axis.y,
        lin.y_axis.y,
        lin.z_axis.y,
        ty,
        lin.x_axis.z,
        lin.y_axis.z,
        lin.z_axis.z,
        tz,
    ]
}

/// Composes two row-major 3x4 affine transforms (`parent * child`).
///
/// Maps local points as `parent(child(x))` so satellite spheres inherit the exact
/// Hero Fractal TRS matrix (`T * R_z * R_y * R_x * S`) in OptiX TLAS space.
#[inline]
pub fn compose_affine_3x4(parent: [f32; 12], child: [f32; 12]) -> [f32; 12] {
    [
        parent[0] * child[0] + parent[1] * child[4] + parent[2] * child[8],
        parent[0] * child[1] + parent[1] * child[5] + parent[2] * child[9],
        parent[0] * child[2] + parent[1] * child[6] + parent[2] * child[10],
        parent[0] * child[3] + parent[1] * child[7] + parent[2] * child[11] + parent[3],
        parent[4] * child[0] + parent[5] * child[4] + parent[6] * child[8],
        parent[4] * child[1] + parent[5] * child[5] + parent[6] * child[9],
        parent[4] * child[2] + parent[5] * child[6] + parent[6] * child[10],
        parent[4] * child[3] + parent[5] * child[7] + parent[6] * child[11] + parent[7],
        parent[8] * child[0] + parent[9] * child[4] + parent[10] * child[8],
        parent[8] * child[1] + parent[9] * child[5] + parent[10] * child[9],
        parent[8] * child[2] + parent[9] * child[6] + parent[10] * child[10],
        parent[8] * child[3] + parent[9] * child[7] + parent[10] * child[11] + parent[11],
    ]
}

/// Fractal shape fields of `LaunchParams`: every launch whose IAS can contain the fractal must
/// carry them, or `__intersection__fractal` marches a different shape (GPU:D21).
#[derive(Clone, Copy, Debug, PartialEq)]
struct FractalLaunch {
    kind: u32,
    /// `fractal_p0..p3`.
    p: [[f32; 4]; 4],
    /// `[detail_eps, fudge, normal_eps, march_steps]`.
    r0: [f32; 4],
    /// `[metallic, trap_scale, palette_shift, sun_intensity]`.
    r1: [f32; 4],
}

impl FractalLaunch {
    fn from_settings(s: &DemoSettings) -> Self {
        let p = match s.fractal_kind {
            1 => [
                [
                    s.box_scale,
                    s.box_bailout,
                    s.box_fold,
                    s.box_min_r,
                ],
                [s.box_fixed_r, 0.0, s.box_iter as f32, 0.0],
                [0.0; 4],
                [
                    s.box_fold_mult,
                    s.box_iter_rot.to_radians(),
                    0.0,
                    0.0,
                ],
            ],
            2 => [
                [s.kifs_scale, s.kifs_bailout, 0.0, 0.0],
                [
                    s.kifs_rot1.to_radians(),
                    s.kifs_rot2.to_radians(),
                    s.kifs_iter as f32,
                    0.0,
                ],
                [
                    s.kifs_offset[0],
                    s.kifs_offset[1],
                    s.kifs_offset[2],
                    0.0,
                ],
                [s.kifs_thickness, s.kifs_z_bias, 0.0, 0.0],
            ],
            _ => [
                [
                    s.bulb_power,
                    s.bulb_bailout,
                    if s.bulb_julia { 1.0 } else { 0.0 },
                    0.0,
                ],
                [0.0, 0.0, s.bulb_iter as f32, 0.0],
                [
                    s.bulb_c[0],
                    s.bulb_c[1],
                    s.bulb_c[2],
                    0.0,
                ],
                [
                    s.bulb_theta_mult,
                    s.bulb_phi_mult,
                    s.bulb_theta_phase.to_radians(),
                    s.bulb_phi_phase.to_radians(),
                ],
            ],
        };
        Self {
            kind: s.fractal_kind,
            p,
            r0: [s.detail_eps, s.fudge, s.norm_eps, s.march_steps as f32],
            r1: [s.metallic, s.trap_scale, s.palette_shift, s.sun_intensity],
        }
    }
}

fn splitmix32(mut x: u32) -> f32 {
    x = x.wrapping_add(0x9E37_79B9);
    x = (x ^ (x >> 16)).wrapping_mul(0x85EB_CA6B);
    x = (x ^ (x >> 13)).wrapping_mul(0xC2B2_AE35);
    x ^= x >> 16;
    (x >> 8) as f32 * (1.0 / 16_777_216.0)
}

/// OptiX build options for the persistent top-level IAS (`ALLOW_UPDATE` enables zero-churn
/// in-place `OPTIX_BUILD_OPERATION_UPDATE` on traffic-only frames; `compact = false` is required
/// by `Accel::instances_into`).
fn ias_build_opts() -> BuildOptions {
    BuildOptions {
        allow_update: true,
        prefer_fast_trace: true,
        compact: false,
        ..Default::default()
    }
}

/// Classic-stage IAS inputs and comparison key in one value: the IAS is rebuilt exactly when this
/// changes, and [`build_ias_into`] reads everything it needs from it, so the key and the build
/// cannot drift apart. `Hidden` ignores satellite and fractal parameters completely when
/// `!show_classic`, so CSG scenes incur zero spurious 50k-instance IAS rebuilds.
#[derive(Clone, Copy, Debug, PartialEq)]
enum IasClassicState {
    Hidden,
    Visible {
        sat_on: bool,
        glass_analytic: bool,
        /// Glass mesh segment counts; `0` while the mesh GAS is not referenced (sats off or analytic).
        sat_u_segs: u32,
        sat_v_segs: u32,
        sat_count: u32,
        sat_seed: u32,
        neon_on: bool,
        omm_mode: u32,
        sat_size: [f32; 2],
        sat_orbit: [f32; 2],
        sat_height: [f32; 2],
        sat_speed: [f32; 2],
        sat_bob_amp: [f32; 2],
        sat_bob_freq: [f32; 2],
        sat_hue_spread: f32,
        /// Satellite orbit phase; `0` while no satellite is visible so a running orbit clock does
        /// not rebuild the IAS.
        sat_angle: f32,
        fractal_transform: [f32; 12],
    },
}

/// Instance flags of a classic stage instance of slot kind `kind` (`id & 0xFF`): the semantic
/// override field (bits 16..24 = id + 1), the same rule CSG instances use. Only the floor has a
/// class (GROUND); the showcase objects (fractal, glass spheres, neon, OMM halo) have none in
/// csg-core, so they are UNKNOWN (matches `classic_semantic_id` in raytracer.cu).
fn classic_instance_flags(kind: u32) -> u32 {
    let sem = if kind == 0 { csg_core::ast::semantic::GROUND } else { csg_core::ast::semantic::UNKNOWN };
    csg_scene::inst_flags::with_semantic(0, Some(sem)).unwrap_or(0)
}

/// Computes the classic-stage IAS state, guarding `sat_angle` and `fractal_transform` strictly
/// behind `show_classic` (`csg_mode == 0 || csg_show_fractal`).
fn compute_ias_classic_state(
    settings: &DemoSettings,
    spin_angle: f32,
    sat_angle: f32,
) -> IasClassicState {
    let show_classic = settings.csg_mode == 0 || settings.csg_show_fractal;
    if !show_classic {
        return IasClassicState::Hidden;
    }
    let fractal_transform = fractal_instance_transform(
        settings.fractal_translate,
        [
            settings.rot_x,
            settings.rot_y + spin_angle.to_degrees(),
            settings.rot_z,
        ],
        settings.obj_scale,
    );
    let sat_angle = if settings.sat_on && settings.sat_count > 0 {
        sat_angle
    } else {
        0.0
    };
    // Segment counts select the glass mesh GAS, which the IAS references only for visible
    // non-analytic satellites; keying them otherwise rebuilds the IAS on every slider tick.
    let (sat_u_segs, sat_v_segs) = if settings.sat_on && !settings.glass_analytic {
        (settings.sat_u_segs, settings.sat_v_segs)
    } else {
        (0, 0)
    };
    IasClassicState::Visible {
        sat_on: settings.sat_on,
        glass_analytic: settings.glass_analytic,
        sat_u_segs,
        sat_v_segs,
        sat_count: settings.sat_count,
        sat_seed: settings.sat_seed,
        neon_on: settings.neon_on,
        omm_mode: settings.omm_mode,
        sat_size: [settings.sat_size_min, settings.sat_size_max],
        sat_orbit: [settings.sat_orbit_min, settings.sat_orbit_max],
        sat_height: [settings.sat_height_min, settings.sat_height_max],
        sat_speed: [settings.sat_speed_min, settings.sat_speed_max],
        sat_bob_amp: [settings.sat_bob_amp_min, settings.sat_bob_amp_max],
        sat_bob_freq: [settings.sat_bob_freq_min, settings.sat_bob_freq_max],
        sat_hue_spread: settings.sat_hue_spread,
        sat_angle,
        fractal_transform,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "coordinates persistent IAS buffer, scratch, GAS handles, and scene state with zero alloc"
)]
fn build_ias_into(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Arc<Stream>,
    scratch: &mut Scratch,
    d_instances: &mut InstanceBuffer,
    target_ias: &mut Option<Arc<Accel>>,
    gas: Option<SceneGas<'_>>,
    empty_dummy_gas: &mut Option<Arc<Accel>>,
    csg_host: &CsgGpuHost,
    instances: &mut Vec<Instance>,
    state: &IasClassicState,
    hidden: u64,
    hidden_osm: u32,
    force_rebuild: bool,
) -> Result<ClassicXforms, String> {
    instances.clear();
    if let (
        IasClassicState::Visible {
            sat_on,
            glass_analytic,
            sat_count,
            sat_seed,
            neon_on,
            omm_mode,
            sat_size,
            sat_orbit,
            sat_height,
            sat_speed,
            sat_bob_amp,
            sat_bob_freq,
            sat_hue_spread,
            sat_angle,
            fractal_transform,
            ..
        },
        Some(gas),
    ) = (*state, gas)
    {
        let count = (sat_count as usize).min(MAX_SATELLITES);
        let mut i0 = Instance::new(gas.floor);
        i0.id = 0;
        i0.sbt_offset = 0;
        i0.flags = OPTIX_INST_DISABLE_ANYHIT;
        instances.push(i0);

        let mut i1 = Instance::new(gas.fractal);
        i1.id = 1;
        i1.sbt_offset = 2;
        i1.flags = OPTIX_INST_DISABLE_ANYHIT;
        i1.transform = fractal_transform;
        instances.push(i1);

        if sat_on && count > 0 {
            let (glass_gas, sbt_off) = if glass_analytic {
                (gas.glass_analytic, 4)
            } else {
                (gas.glass_mesh, 0)
            };
            let s_min = sat_size[0]
                .min(sat_size[1])
                .max(0.001);
            let s_max = sat_size[0]
                .max(sat_size[1])
                .max(0.001);
            let o_min = sat_orbit[0].min(sat_orbit[1]);
            let o_max = sat_orbit[0].max(sat_orbit[1]);
            let h_min = sat_height[0].min(sat_height[1]);
            let h_max = sat_height[0].max(sat_height[1]);
            let v_min = sat_speed[0].min(sat_speed[1]);
            let v_max = sat_speed[0].max(sat_speed[1]);
            let a_min = sat_bob_amp[0].min(sat_bob_amp[1]);
            let a_max = sat_bob_amp[0].max(sat_bob_amp[1]);
            let f_min = sat_bob_freq[0].min(sat_bob_freq[1]);
            let f_max = sat_bob_freq[0].max(sat_bob_freq[1]);
            let hue_spread = sat_hue_spread.clamp(0.0, 1.0);

            for idx in 0..count {
                let base = sat_seed
                    .wrapping_mul(747_796_405)
                    .wrapping_add((idx as u32).wrapping_mul(2_891_336_453));
                let u0 = splitmix32(base ^ 0x1111_1111);
                let u1 = splitmix32(base ^ 0x2222_2222);
                let u2 = splitmix32(base ^ 0x3333_3333);
                let u3 = splitmix32(base ^ 0x4444_4444);
                let u4 = splitmix32(base ^ 0x5555_5555);
                let u5 = splitmix32(base ^ 0x6666_6666);
                let u6 = splitmix32(base ^ 0x7777_7777);
                let u7 = splitmix32(base ^ 0x8888_8888);
                let u8 = splitmix32(base ^ 0x9999_9999);

                let r = s_min + (s_max - s_min) * u0;
                // Stratify orbital radii across the band with seeded jitter so spheres stay spaced.
                let t_orbit = (idx as f32 + 0.15 + 0.70 * u1) / (count as f32);
                let orbit_r = o_min + (o_max - o_min) * t_orbit;
                let height = h_min + (h_max - h_min) * u2;
                let phase0 = u3 * std::f32::consts::TAU;
                let speed = v_min + (v_max - v_min) * u4;
                let angle = phase0 + sat_angle * speed;
                let bob_amp = a_min + (a_max - a_min) * u5;
                let bob_freq = f_min + (f_max - f_min) * u6;
                let bob_phase = u7 * std::f32::consts::TAU;
                let bob = (sat_angle * bob_freq + bob_phase).sin() * 0.7
                    + (sat_angle * bob_freq * 0.63 + bob_phase * 1.7).cos() * 0.3;
                let px = orbit_r * angle.cos();
                let py = height + bob_amp * bob;
                let pz = orbit_r * angle.sin();
                let hue = (0.48 + (u8 - 0.5) * hue_spread).rem_euclid(1.0);
                let hue_byte = (hue * 255.0).round().clamp(0.0, 255.0) as u32;

                let mut inst = Instance::new(glass_gas);
                inst.id = 2 | (hue_byte << 8);
                inst.sbt_offset = sbt_off;
                inst.flags = OPTIX_INST_DISABLE_ANYHIT;
                // Parent each orbiting sphere under the Hero Fractal TRS matrix.
                let sat_local = [r, 0.0, 0.0, px, 0.0, r, 0.0, py, 0.0, 0.0, r, pz];
                inst.transform = compose_affine_3x4(fractal_transform, sat_local);
                instances.push(inst);
            }
        }

        if neon_on {
            let mut i3 = Instance::new(gas.neon);
            i3.id = 3;
            i3.sbt_offset = 0;
            i3.flags = OPTIX_INST_DISABLE_ANYHIT;
            i3.transform = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.24, 0.0, 0.0, 1.0, 0.0];
            instances.push(i3);
        }

        if omm_mode == 1 || omm_mode == 2 {
            let omm_accel = if omm_mode == 1 {
                gas.omm
            } else {
                gas.omm_anyhit
            };
            let mut i4 = Instance::new(omm_accel);
            i4.id = 4;
            i4.sbt_offset = 6;
            // OMM / filigree relies on `__anyhit__omm` for unknown micro-triangles; keep flags = 0.
            i4.flags = 0;
            instances.push(i4);
        }
    }

    // Bits 16..24 of a classic id name its slot in the classic motion table. Classic instances go
    // through the same category-filter rule as CSG instances (`semantic_filter::classify` on
    // their override flags); their class is exact, so they are hidden or unaffected, never partial.
    // Clear `VIS_MASK_STATIC` so classic showcase objects never bake into CSG static sun columns.
    for (slot, inst) in instances.iter_mut().enumerate() {
        let m = sf::instance_semantic_mask(classic_instance_flags(inst.id & 0xFF), u64::MAX);
        let base_mask = inst.mask & !crate::csg_scene_host::VIS_MASK_STATIC;
        inst.mask = sf::visibility_mask(base_mask, sf::classify(m, hidden));
        inst.id |= (slot as u32) << CLASSIC_SLOT_SHIFT;
    }
    let classic = ClassicXforms::capture(instances);
    csg_host.append_optix_instances(instances, hidden, hidden_osm);

    if instances.is_empty() {
        let dummy_accel = match gas {
            Some(g) => g.floor,
            None => ensure_empty_dummy_gas(empty_dummy_gas, optix_ctx, stream, scratch)?,
        };
        let mut dummy = Instance::new(dummy_accel);
        dummy.mask = 0;
        dummy.flags = OPTIX_INST_DISABLE_ANYHIT;
        instances.push(dummy);
    }

    d_instances
        .upload_all(stream, instances)
        .map_err(|e| format!("IAS instance upload failed: {e}"))?;
    // SAFETY: all ray-tracing launches on `stream` are strictly ordered before this build.
    // `Ok(bool)` only says whether OptiX updated or rebuilt. Without `force_rebuild` (only the
    // visibility masks changed) OptiX updates in place when the instance count is unchanged.
    unsafe {
        Accel::instances_into(
            optix_ctx,
            stream,
            scratch,
            d_instances,
            ias_build_opts(),
            force_rebuild,
            target_ias,
        )
    }
    .map_err(|e| format!("IAS build failed: {e}"))?;
    Ok(classic)
}

#[cfg(has_embedded_ptx)]
fn tonemap_ptx() -> Result<Vec<u8>, String> {
    Ok(EMBEDDED_TONEMAP_PTX.as_bytes().to_vec())
}

#[cfg(not(has_embedded_ptx))]
fn tonemap_ptx() -> Result<Vec<u8>, String> {
    crate::gpu_export::compile_ptx_cached(TONEMAP_CU, "tonemap.cu", "compute_75", &[], &[])
        .map_err(|e| format!("tonemap.cu PTX: {e}"))
}

/// 64-byte C-ABI parameter block mirroring `OvlPedSafetyParams` in `shaders/tonemap.cu`.
///
/// Populated once from `csg_scene::crowd_gpu::crowd_steer_cuh_defines()` so `ovl_ped_safety`
/// stays 100% SSOT with `csg-rs` crowd steering without requiring `csg-scene` in `build.rs`.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug)]
struct PedSafetyParamsPod {
    body_radius_m: f32,
    brake_lookahead_m: f32,
    brake_half_width_m: f32,
    veh_half_width_m: f32,
    veh_min_half_len_m: f32,
    veh_broadphase_pad_m: f32,
    veh_avoid_margin_m: f32,
    veh_stop_dist_m: f32,
    veh_contact_pad_m: f32,
    veh_into_contact_dot: f32,
    level_tolerance_m: f32,
    coincident_dist_m: f32,
    intent_yield_stop_flag: u32,
    _pad: [u32; 3],
}

const _: () = assert!(std::mem::size_of::<PedSafetyParamsPod>() == 64);

fn parse_crowd_define_f32(defs: &str, name: &str) -> Result<f32, String> {
    let prefix = format!("#define CROWD_K_{name} (");
    let line = defs
        .lines()
        .find(|l| l.starts_with(&prefix))
        .ok_or_else(|| format!("missing CROWD_K_{name} in crowd_steer_cuh_defines()"))?;
    let raw = line[prefix.len()..]
        .trim_end_matches(')')
        .trim_end_matches('f');
    raw.parse::<f32>()
        .map_err(|e| format!("invalid CROWD_K_{name}='{raw}': {e}"))
}

fn parse_crowd_define_u32(defs: &str, name: &str) -> Result<u32, String> {
    let prefix = format!("#define CROWD_K_{name} (");
    let line = defs
        .lines()
        .find(|l| l.starts_with(&prefix))
        .ok_or_else(|| format!("missing CROWD_K_{name} in crowd_steer_cuh_defines()"))?;
    let raw = line[prefix.len()..]
        .trim_end_matches(')')
        .trim_end_matches('u');
    raw.parse::<u32>()
        .map_err(|e| format!("invalid CROWD_K_{name}='{raw}': {e}"))
}

fn ped_safety_params() -> Result<PedSafetyParamsPod, String> {
    static CACHED: std::sync::OnceLock<Result<PedSafetyParamsPod, String>> =
        std::sync::OnceLock::new();
    CACHED
        .get_or_init(|| {
            let defs = csg_scene::crowd_gpu::crowd_steer_cuh_defines();
            Ok(PedSafetyParamsPod {
                body_radius_m: parse_crowd_define_f32(&defs, "BODY_RADIUS_M")?,
                brake_lookahead_m: parse_crowd_define_f32(&defs, "BRAKE_LOOKAHEAD_M")?,
                brake_half_width_m: parse_crowd_define_f32(&defs, "BRAKE_HALF_WIDTH_M")?,
                veh_half_width_m: parse_crowd_define_f32(&defs, "VEHICLE_HALF_WIDTH_M")?,
                veh_min_half_len_m: parse_crowd_define_f32(&defs, "VEHICLE_MIN_HALF_LEN_M")?,
                veh_broadphase_pad_m: parse_crowd_define_f32(&defs, "VEHICLE_BROADPHASE_PAD_M")?,
                veh_avoid_margin_m: parse_crowd_define_f32(&defs, "VEHICLE_AVOID_MARGIN_M")?,
                veh_stop_dist_m: parse_crowd_define_f32(&defs, "VEHICLE_STOP_DIST_M")?,
                veh_contact_pad_m: parse_crowd_define_f32(&defs, "VEHICLE_CONTACT_PAD_M")?,
                veh_into_contact_dot: parse_crowd_define_f32(&defs, "VEHICLE_INTO_CONTACT_DOT")?,
                level_tolerance_m: parse_crowd_define_f32(&defs, "LEVEL_TOLERANCE_M")?,
                coincident_dist_m: parse_crowd_define_f32(&defs, "COINCIDENT_DIST_M")?,
                intent_yield_stop_flag: parse_crowd_define_u32(&defs, "INTENT_YIELD_STOP")?,
                _pad: [0; 3],
            })
        })
        .clone()
}

#[cfg(has_embedded_ptx)]
fn initial_pipeline(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Stream,
) -> Result<OptixPipelineSet, String> {
    build_optix_pipeline(
        optix_ctx,
        stream,
        EMBEDDED_RAYTRACER_PTX.as_bytes(),
        EMBEDDED_CSG_SDF_PTX.as_bytes(),
    )
}

#[cfg(not(has_embedded_ptx))]
fn initial_pipeline(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Stream,
) -> Result<OptixPipelineSet, String> {
    raytracer_pipeline_from_source(RAYTRACER_CU, CSG_SDF_CU, optix_ctx, stream)
}

fn init_optix(
    cuda: &Arc<CudaContext>,
    initial_settings: &DemoSettings,
    bus: &AppBus,
) -> Result<OptixRig, String> {
    cuda.bind_to_thread()
        .map_err(|e| format!("CUDA bind_to_thread before OptiX init failed: {e}"))?;
    let stream = cuda.default_stream();
    let log_level = std::env::var("NV_DEMO_OPTIX_LOG_LEVEL")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(3)
        .min(4);
    let captured_logs = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sink_logs = Arc::clone(&captured_logs);
    let log_sink: Box<optix::LogFn> = Box::new(move |level, tag, msg| {
        let line = format!("[OptiX L{level} {tag}] {msg}");
        if level <= 3 {
            eprintln!("{line}");
        }
        if let Ok(mut guard) = sink_logs.lock() {
            if guard.len() >= 64 {
                guard.remove(0);
            }
            guard.push(line);
        }
    });
    let optix_ctx = DeviceContext::new(cuda, Some(log_sink), log_level, false).map_err(|e| {
        // A poisoned log mutex still holds the lines captured before the panic that poisoned it.
        let details = captured_logs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .join("\n");
        let cache_hint = matches!(e, optix::Error::Optix { code: 7999, .. })
            .then_some(
                "\nHint: OPTIX_ERROR_INTERNAL_ERROR (7999) is commonly caused by a locked or corrupt \
                 %LOCALAPPDATA%\\NVIDIA\\OptixCache database. Clear OptixCache or run with \
                 OPTIX_CACHE_MAXSIZE=0.",
            )
            .unwrap_or("");
        format!("OptiX DeviceContext failed: {e}{cache_hint}\nOptiX log:\n{details}")
    })?;
    // Configure an isolated per-app OptiX disk cache directory unless the user overrode it via env.
    let env_cache_path_set = std::env::var_os("OPTIX_CACHE_PATH").is_some_and(|v| !v.is_empty());
    let env_cache_disabled = std::env::var("OPTIX_CACHE_MAXSIZE")
        .ok()
        .is_some_and(|v| v.trim() == "0");
    if !env_cache_path_set && !env_cache_disabled {
        let optix_cache_dir = crate::gpu_export::nv_demo_cache_dir("optix_cache");
        if std::fs::create_dir_all(&optix_cache_dir).is_ok()
            && let Err(e) = optix_ctx.set_cache_location(&optix_cache_dir)
        {
            eprintln!(
                "nv-demo: failed to set isolated OptiX cache '{}': {e}",
                optix_cache_dir.display()
            );
        }
    }
    if !env_cache_disabled
        && let Err(e) = optix_ctx.set_cache_sizes(64 * 1024 * 1024, 256 * 1024 * 1024)
    {
        eprintln!("nv-demo: failed to set OptiX cache database sizes: {e}");
    }
    let ser_supported = optix_ctx.shader_reordering().unwrap_or(false);
    let mut scratch = Scratch::new(&stream);

    let tm_ptx = tonemap_ptx()?;
    let mut cu_mod: cu::CUmodule = std::ptr::null_mut();
    // SAFETY: `tm_ptx` is NUL-terminated PTX compiled by NVRTC on the current context.
    let res = unsafe { cu::cuModuleLoadData(&mut cu_mod, tm_ptx.as_ptr().cast()) };
    if res != cu::cudaError_enum_CUDA_SUCCESS {
        return Err(format!("cuModuleLoadData(tonemap) failed ({res:?})"));
    }
    // Owned from here on, so an early return below unloads the module in `Drop`.
    let mut tonemap = TonemapKernel {
        cuda: cuda.clone(),
        module: cu_mod,
        func: std::ptr::null_mut(),
        scrgb_func: std::ptr::null_mut(),
        wire_classify: std::ptr::null_mut(),
        wire_smooth: std::ptr::null_mut(),
        wire_faces: std::ptr::null_mut(),
        wire_emit: std::ptr::null_mut(),
        ovl_splat: std::ptr::null_mut(),
        ovl_axes: std::ptr::null_mut(),
        ovl_skeletons: std::ptr::null_mut(),
        ovl_adas: std::ptr::null_mut(),
        ovl_ped_safety: std::ptr::null_mut(),
        ovl_composite: std::ptr::null_mut(),
        pack_rr_func: std::ptr::null_mut(),
    };
    tonemap.func = cu_module_function(tonemap.module, c"tonemap_f32_to_rgba8")?;
    tonemap.scrgb_func = cu_module_function(tonemap.module, c"tonemap_f32_to_scrgb_f16")?;
    tonemap.wire_classify = cu_module_function(tonemap.module, c"wire_classify")?;
    tonemap.wire_smooth = cu_module_function(tonemap.module, c"wire_smooth")?;
    tonemap.wire_faces = cu_module_function(tonemap.module, c"wire_faces")?;
    tonemap.wire_emit = cu_module_function(tonemap.module, c"wire_emit")?;
    tonemap.ovl_splat = cu_module_function(tonemap.module, c"ovl_splat")?;
    tonemap.ovl_axes = cu_module_function(tonemap.module, c"ovl_axes")?;
    tonemap.ovl_skeletons = cu_module_function(tonemap.module, c"ovl_skeletons")?;
    tonemap.ovl_adas = cu_module_function(tonemap.module, c"ovl_adas")?;
    tonemap.ovl_ped_safety = cu_module_function(tonemap.module, c"ovl_ped_safety")?;
    tonemap.ovl_composite = cu_module_function(tonemap.module, c"ovl_composite")?;
    tonemap.pack_rr_func = cu_module_function(tonemap.module, c"pack_dlss_rr_aovs_f16")?;

    let (pipeline, sbt, probe_sbt, sdg_sbt, sun_bake_sbt, _stack_needs) =
        initial_pipeline(&optix_ctx, &stream).map_err(|e| format!("OptiX pipeline: {e}"))?;

    // Defer Classic/OMM GAS creation (`bake_filigree_omm_bytes` + 7 classic GASes) until Classic
    // mode or `csg_show_fractal` is actually active, shaving cold CSG startup latency.
    let initial_classic = compute_ias_classic_state(initial_settings, 0.0, 0.0);
    let mut classic_gases: Option<ClassicStageGases> = None;
    let mut empty_dummy_gas: Option<Arc<Accel>> = None;
    if matches!(initial_classic, IasClassicState::Visible { .. }) {
        ensure_classic_gases(
            &mut classic_gases,
            &optix_ctx,
            &stream,
            &mut scratch,
            initial_settings.sat_u_segs,
            initial_settings.sat_v_segs,
        )?;
    }

    let mut init_warnings = Vec::new();
    let mut csg_host = CsgGpuHost::new();
    let initial_asset_params = csg_scene::AssetParamMap::new();
    let initial_csg_key = CsgSceneKey {
        scene_idx: initial_settings.csg_mode,
        variant_idx: initial_settings.csg_asset_idx,
        seed: initial_settings.csg_seed,
        road_mode: initial_settings.csg_road_mode.min(3),
        ground_kerb_mode: initial_settings.csg_ground_kerb_mode.min(1),
        smart_fill: initial_settings.csg_smart_fill,
        asset_params_hash: initial_asset_params.content_hash(),
    };
    let initial_gpu_crowd = initial_settings.csg_mode > 0
        && !initial_settings.csg_freeze_pose
        && initial_settings.crowd_backend != CrowdBackend::Cpu;
    let init_csg_started = Instant::now();
    let init_scene_name = csg_host.scene_display_name(initial_csg_key.scene_idx);
    if initial_csg_key.scene_idx != 0 {
        bus.publish_build_progress(Some(SceneBuildProgress::new(
            EnginePhase::BuildingCsgScene,
            init_scene_name,
            "Generating CSG scene...",
            0,
            0,
            init_csg_started,
        )));
        bus.emit_render_event(RenderEvent::PhaseChanged(EnginePhase::BuildingCsgScene));
    }
    if let Err(err) = csg_host.sync_with_rich_progress(
        &optix_ctx,
        &stream,
        &mut scratch,
        initial_csg_key,
        &initial_asset_params,
        initial_settings.csg_wetness,
        initial_settings.csg_time_of_day,
        CsgCameraParams {
            eye: [0.0, 2.0, -5.0],
            fwd: [0.0, 0.0, 1.0],
            up: [0.0, 1.0, 0.0],
            viewport_w: DEFAULT_W,
            viewport_h: DEFAULT_H,
            vfov_rad: std::f32::consts::FRAC_PI_3,
            lod_config: initial_settings.csg_lod_config(),
            omnidirectional: initial_settings.camera_projection.is_omnidirectional(),
        },
        initial_gpu_crowd,
        init_csg_started,
        &mut |progress| {
            bus.publish_build_progress(Some(progress));
        },
    ) {
        init_warnings.push(format!("Initial CSG scene sync failed: {err}"));
    }
    let mut ias_instances_scratch = Vec::with_capacity(4096);
    let ias_dyn_scratch = Vec::with_capacity(1024);
    let mut d_optix_instances = InstanceBuffer::new(&optix_ctx, &stream);
    let mut ias: Option<Arc<Accel>> = None;

    if initial_csg_key.scene_idx != 0 {
        bus.publish_build_progress(Some(SceneBuildProgress::new(
            EnginePhase::UpdatingIas,
            init_scene_name,
            "Building OptiX IAS...",
            0,
            0,
            init_csg_started,
        )));
        bus.emit_render_event(RenderEvent::PhaseChanged(EnginePhase::UpdatingIas));
    }
    let classic_xforms = build_ias_into(
        &optix_ctx,
        &stream,
        &mut scratch,
        &mut d_optix_instances,
        &mut ias,
        classic_gases.as_ref().map(ClassicStageGases::as_scene_gas),
        &mut empty_dummy_gas,
        &csg_host,
        &mut ias_instances_scratch,
        &initial_classic,
        // The first frame's `apply_semantic_filter` applies the saved masks (one UPDATE).
        csg_host.semantic_hidden(),
        csg_host.osm_hidden(),
        true,
    )?;

    let n = (DEFAULT_W * DEFAULT_H) as usize;
    let color_f32 =
        DeviceBuffer::zeroed(&stream, n).map_err(|e| format!("color_f32 alloc failed: {e}"))?;
    let albedo_f32 =
        DeviceBuffer::zeroed(&stream, n).map_err(|e| format!("albedo_f32 alloc failed: {e}"))?;
    let normal_f32 =
        DeviceBuffer::zeroed(&stream, n).map_err(|e| format!("normal_f32 alloc failed: {e}"))?;
    let params_buf = DeviceBuffer::zeroed(&stream, std::mem::size_of::<LaunchParams>())
        .map_err(|e| format!("LaunchParams buffer alloc failed: {e}"))?;
    let classic_motion_buf = DeviceBuffer::zeroed(&stream, CLASSIC_MOTION_BYTES)
        .map_err(|e| format!("classic motion table alloc failed: {e}"))?;
    let launch_upload = LaunchUpload::new(cuda)?;
    let bloom = FftBloomPass::new(cuda);
    let gpu_profiler = match GpuPassProfiler::new(cuda) {
        Ok(p) => Some(p),
        Err(e) => {
            init_warnings.push(format!(
                "GPU pass profiler unavailable ({e}); RT / Tensor / CUDA timings read 0 ms"
            ));
            None
        }
    };
    let mut ray_cache = match GpuRayCache::new(cuda, &stream) {
        Ok(c) => Some(c),
        Err(e) => {
            init_warnings.push(format!(
                "GPU ray cache unavailable ({e}); continuing uncached"
            ));
            None
        }
    };
    let mut ray_cache_scene_key = CsgSceneKey::default();
    if csg_host.is_active()
        && let Some(ref mut rc) = ray_cache
    {
        let (bmin, bmax) = csg_host
            .static_world_bounds()
            .unwrap_or(([-512.0, -16.0, -512.0], [512.0, 112.0, 512.0]));
        if let Err(e) = rc.configure_scene_bounds(&stream, bmin, bmax) {
            init_warnings.push(format!("GPU ray cache scene-bounds setup failed: {e}"));
        } else {
            ray_cache_scene_key = csg_host.scene_key();
        }
    }
    stream
        .synchronize()
        .map_err(|e| format!("OptiX init stream sync failed: {e}"))?;

    Ok(OptixRig {
        stream,
        _optix_ctx: optix_ctx,
        _scratch: scratch,
        classic_gases,
        empty_dummy_gas,
        ias,
        d_optix_instances,
        ias_classic_count: classic_xforms.len,
        pipeline,
        sbt,
        probe_sbt,
        sdg_sbt,
        sun_bake_sbt,
        ser_supported,
        denoiser: None,
        denoiser_is_temporal: initial_settings.temporal_denoise,
        denoiser_requested_temporal: initial_settings.temporal_denoise,
        denoiser_failed: false,
        temporal_has_prev: false,
        lazy_alloc_failed: false,
        color_f32,
        albedo_f32,
        diffuse_albedo_f32: None,
        spec_albedo_f32: None,
        normal_f32,
        denoised_f32: None,
        prev_denoised_f32: None,
        motion_f32: None,
        depth_f32: None,
        semantic_u32: None,
        wire_cls_u32: None,
        wire_pos_f32: None,
        overlay: None,
        instance_u32: None,
        params_buf,
        classic_motion_buf,
        launch_upload,
        classic_xforms,
        tonemap,
        bloom,
        gpu_profiler,
        init_warnings,
        csg_host,
        ias_instances_scratch,
        ias_dyn_scratch,
        probe_candidates_buf: None,
        probe_samples_buf: None,
        probe_candidates_host: Vec::with_capacity(128),
        probe_samples_host: Vec::with_capacity(128 * 192),
        sdg_queries_buf: None,
        sdg_results_buf: None,
        sdg_queries_host: Vec::with_capacity(256),
        sdg_results_host: Vec::with_capacity(256),
        cpu_prober: CpuViewProber::new(),
        wgpu_prober: None,
        cuda_crowd: None,
        cuda_traffic: None,
        cuda_camera: None,
        cuda_ocean: None,
        ray_cache,
        ray_cache_scene_key,
        crowd_slot_map_host: Vec::with_capacity(1024),
        crowd_gas_handles_host: Vec::with_capacity(256),
        traffic_bindings_host: Vec::with_capacity(512),
    })
}

/// Runs the one-shot `512x512` OptiX analytical column-span bake (`__raygen__bake_sun_cols`)
/// whenever a CSG scene is active and `rig.ray_cache` needs fresh static sun columns.
///
/// Builds a static-only full-city throwaway IAS (excluding `DYNAMIC`/`MOTION_BLUR`/`CROWD_BONE`
/// and independent of camera frustum culling) so turning the camera 180 degrees never hits unbaked
/// city quadrants and moving cars/pedestrians never bake into the static column table.
fn maybe_bake_sun_cols(rig: &mut OptixRig) -> Result<(), String> {
    if !rig.csg_host.is_active() {
        return Ok(());
    }
    let scene_key = rig.csg_host.scene_key();
    let needs_config = rig.ray_cache_scene_key != scene_key;
    let needs_bake = match rig.ray_cache.as_mut() {
        Some(rc) => {
            if needs_config {
                let (bmin, bmax) = rig
                    .csg_host
                    .static_world_bounds()
                    .unwrap_or(([-512.0, -16.0, -512.0], [512.0, 112.0, 512.0]));
                rc.configure_scene_bounds(&rig.stream, bmin, bmax)?;
                rig.ray_cache_scene_key = scene_key;
            }
            rc.needs_sun_col_bake()
        }
        None => return Ok(()),
    };
    if !needs_bake {
        return Ok(());
    }

    let mut bake_csg = Vec::new();
    let mut bake_optix = Vec::new();
    rig.csg_host
        .collect_static_sun_bake_instances(&mut bake_csg, &mut bake_optix);
    if bake_optix.is_empty() {
        if let Some(ref mut rc) = rig.ray_cache {
            rc.mark_sun_cols_baked();
        }
        return Ok(());
    }

    let bake_csg_bytes: &[u8] = bytemuck::cast_slice(&bake_csg);
    let bake_csg_buf = DeviceBuffer::from_host(&rig.stream, bake_csg_bytes)
        .map_err(|e| format!("sun-bake CSG instance upload failed: {e}"))?;
    let bake_ias = Accel::instances(
        &rig._optix_ctx,
        &rig.stream,
        &mut rig._scratch,
        &bake_optix,
        probe_ias_build_opts(),
    )
    .map_err(|e| format!("sun-bake static IAS build failed: {e}"))?;

    let csg_ptrs = rig.csg_host.device_pointers();
    let cache_desc_ptr = rig.ray_cache.as_ref().map_or(0, GpuRayCache::desc_ptr);
    let bake_lp = LaunchParams {
        handle: bake_ias.handle(),
        pick_px: crate::pick::PICK_NONE,
        csg_compounds: csg_ptrs.compounds,
        csg_ops: csg_ptrs.ops,
        csg_prims: csg_ptrs.prims,
        csg_aux_planes: csg_ptrs.aux_planes,
        csg_guard_aabbs: csg_ptrs.guard_aabbs,
        csg_repeats: csg_ptrs.repeats,
        csg_materials: csg_ptrs.materials,
        csg_instances: bake_csg_buf.cu_deviceptr(),
        csg_instance_count: bake_csg.len() as u32,
        csg_material_count: csg_ptrs.material_count,
        csg_compound_count: csg_ptrs.compound_count,
        cache_desc_ptr,
        ..LaunchParams::zeroed()
    };

    rig.launch_upload
        .upload(&rig.stream, &bake_lp, &mut rig.params_buf, None)?;
    // SAFETY: `params_buf` holds valid `LaunchParams`, `bake_ias` and `bake_csg_buf` remain alive
    // until `rig.stream.synchronize()` completes right below, and `sun_cols` has `512x512` slots.
    unsafe {
        rig.pipeline.launch(
            &rig.stream,
            &rig.params_buf,
            &rig.sun_bake_sbt,
            [SUN_COL_DIM, SUN_COL_DIM, 1],
        )
    }
    .map_err(|e| format!("OptiX __raygen__bake_sun_cols launch failed: {e}"))?;
    rig.stream
        .synchronize()
        .map_err(|e| format!("sun-bake stream sync failed: {e}"))?;
    if let Some(ref mut rc) = rig.ray_cache {
        rc.mark_sun_cols_baked();
    }
    Ok(())
}

/// Lazily initializes and advances `rig.cuda_ocean` (3-cascade JONSWAP/TMA `cuFFT` ocean
/// synthesizer) on `rig.stream`, caching initialization failures so broken cuFFT environments
/// fall back to analytical waves without per-frame retries or allocations.
fn step_cuda_ocean<'a>(
    rig: &'a mut OptixRig,
    cuda: &Arc<CudaContext>,
    time_s: f32,
    params: OceanParams,
) -> Result<u64, std::borrow::Cow<'a, str>> {
    if rig.cuda_ocean.is_none() {
        rig.cuda_ocean = Some(CudaOcean::new(cuda, &rig.stream));
    }
    match rig.cuda_ocean.as_mut() {
        Some(Ok(ocean)) => ocean
            .step(&rig.stream, time_s, params)
            .map_err(std::borrow::Cow::Owned),
        Some(Err(e)) => Err(std::borrow::Cow::Borrowed(e.as_str())),
        None => Err(std::borrow::Cow::Borrowed(
            "CUDA ocean backend uninitialized",
        )),
    }
}

/// Lazily initializes `rig.cuda_traffic` (`PlanKind::Traffic` v1) once on first use, caching
/// either the compiled NVRTC backend or the diagnostic failure string so failed builds are not
/// retried every frame.
fn ensure_cuda_traffic<'a>(
    rig: &'a mut OptixRig,
    cuda: &Arc<CudaContext>,
) -> Result<&'a mut CudaTrafficBackend, &'a str> {
    if rig.cuda_traffic.is_none() {
        rig.cuda_traffic = Some(CudaTrafficBackend::new(cuda));
    }
    match rig.cuda_traffic.as_mut() {
        Some(Ok(ct)) => Ok(ct),
        Some(Err(e)) => Err(e.as_str()),
        None => Err("CUDA traffic backend uninitialized"),
    }
}

/// Lazily initializes `rig.cuda_crowd` once on first use, caching either the compiled NVRTC
/// backend or the diagnostic failure string so failed builds are not retried every frame.
///
/// The error borrows the cached string: the `Auto` fallback calls this every moving frame, and
/// cloning the message there would allocate per frame.
fn ensure_cuda_crowd<'a>(
    rig: &'a mut OptixRig,
    cuda: &Arc<CudaContext>,
) -> Result<&'a mut CudaCrowdBackend, &'a str> {
    if rig.cuda_crowd.is_none() {
        rig.cuda_crowd = Some(CudaCrowdBackend::new(cuda));
    }
    match rig.cuda_crowd.as_mut() {
        Some(Ok(cc)) => Ok(cc),
        Some(Err(e)) => Err(e.as_str()),
        None => Err("CUDA crowd backend uninitialized"),
    }
}

/// Lazily initializes `rig.cuda_camera` (`PlanKind::Camera` v1, single camera slot) once on first
/// use, caching either the compiled NVRTC composer or the diagnostic failure string so failed
/// builds are not retried every frame.
///
/// The error borrows the cached string so fallback frames do not allocate per frame.
fn ensure_cuda_camera<'a>(
    rig: &'a mut OptixRig,
    cuda: &Arc<CudaContext>,
) -> Result<&'a mut GpuCameraComposer, &'a str> {
    if rig.cuda_camera.is_none() {
        rig.cuda_camera = Some(GpuCameraComposer::new(cuda, 1));
    }
    match rig.cuda_camera.as_mut() {
        Some(Ok(cam)) => Ok(cam),
        Some(Err(e)) => Err(e.as_str()),
        None => Err("CUDA camera composer uninitialized"),
    }
}

/// Reads the RGBA8 display buffer `src` (`w * h` pixels, stream already synchronised) into
/// `buf` (reused) and writes it as a PNG, for the benchmark's frame sequence.
fn write_display_png(src: u64, w: u32, h: u32, path: &std::path::Path, buf: &mut Vec<u8>) -> Result<(), String> {
    let n = w as usize * h as usize * 4;
    buf.resize(n, 0);
    // SAFETY: the caller synchronised the stream; `src` holds `w * h` RGBA8 pixels and `buf`
    // exactly `n` bytes.
    let rc = unsafe { cu::cuMemcpyDtoH_v2(buf.as_mut_ptr().cast(), src, n) };
    if rc != cu::cudaError_enum_CUDA_SUCCESS {
        return Err(format!("display readback failed ({rc:?})"));
    }
    let file = std::fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut wr| wr.write_image_data(buf))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Emits an overlay status line when it changes (not every frame), and keeps the new one.
fn report_overlay_status(bus: &AppBus, prev: &mut Option<String>, now: Option<String>) {
    if now != *prev
        && let Some(msg) = &now
    {
        bus.emit_render_event(RenderEvent::StatusMessage(format!("Overlay: {msg}")));
    }
    *prev = now;
}

/// Launches one CUDA kernel on `rig.stream` over `w x h` pixels in 16x16 blocks.
///
/// # Safety
/// `args` must match the kernel's parameter list, and every device pointer among them must stay
/// valid until the stream reaches the end-of-frame fence.
unsafe fn launch_px_kernel(
    rig: &OptixRig,
    func: cu::CUfunction,
    w: u32,
    h: u32,
    args: &mut [*mut c_void],
    name: &str,
) -> Result<(), String> {
    // SAFETY: forwarded to the caller (argument list and pointer lifetimes).
    let res = unsafe {
        cu::cuLaunchKernel(
            func,
            w.div_ceil(16),
            h.div_ceil(16),
            1,
            16,
            16,
            1,
            0,
            rig.stream.cu_stream(),
            args.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    };
    if res == cu::cudaError_enum_CUDA_SUCCESS {
        Ok(())
    } else {
        Err(format!("{name} cuLaunchKernel failed ({res:?})"))
    }
}

/// Wireframe contour pass (`wireframe.rs`, `tonemap.cu`): classify the lattice edges of the
/// `normal_f32` G-buffer, smooth the contour vertices (Laplacian, `WIRE_SMOOTH_STEPS` passes
/// ping-ponging `albedo_f32` <-> `wire_pos_f32`, ending in `albedo_f32`, where `wire_emit` reads
/// them for the overlay), then shade the faces into `color_f32`. Stream-ordered after the raygen launch; no allocation.
fn launch_wireframe(
    rig: &OptixRig,
    w: u32,
    h: u32,
    accum_count: u32,
) -> Result<(), String> {
    use crate::wireframe as wf;
    let (Some(cls), Some(pos_b)) = (rig.wire_cls_u32.as_ref(), rig.wire_pos_f32.as_ref()) else {
        // `ensure_lazy_aovs` already reported the allocation failure; faces and lines stay off
        // until the next resize retries it.
        return Ok(());
    };
    let (mut w, mut h) = (w, h);
    let mut gbuf = rig.normal_f32.cu_deviceptr();
    let mut cls_ptr = cls.cu_deviceptr();
    let mut pos_a = rig.albedo_f32.cu_deviceptr();
    let pos_b = pos_b.cu_deviceptr();
    let mut depth_thr = wf::WIRE_DEPTH_THRESHOLD;
    let mut crease_cos = wf::WIRE_CREASE_COS;
    // SAFETY: `wire_classify(const float4*, unsigned*, float4*, u32, u32, f32, f32)`; all
    // buffers hold `w * h` elements and live until the end-of-frame fence.
    unsafe {
        launch_px_kernel(
            rig,
            rig.tonemap.wire_classify,
            w,
            h,
            &mut [
                (&raw mut gbuf).cast(),
                (&raw mut cls_ptr).cast(),
                (&raw mut pos_a).cast(),
                (&raw mut w).cast(),
                (&raw mut h).cast(),
                (&raw mut depth_thr).cast(),
                (&raw mut crease_cos).cast(),
            ],
            "wire_classify",
        )?;
    }
    for step in 0..wf::WIRE_SMOOTH_STEPS {
        let mut lambda = wf::WIRE_SMOOTH_LAMBDA;
        let (mut src, mut dst) = if step % 2 == 0 { (pos_a, pos_b) } else { (pos_b, pos_a) };
        // SAFETY: `wire_smooth(const unsigned*, const float4*, float4*, u32, u32, f32)`; `src`
        // and `dst` are distinct `w * h` float4 buffers alive until the end-of-frame fence.
        unsafe {
            launch_px_kernel(
                rig,
                rig.tonemap.wire_smooth,
                w,
                h,
                &mut [
                    (&raw mut cls_ptr).cast(),
                    (&raw mut src).cast(),
                    (&raw mut dst).cast(),
                    (&raw mut w).cast(),
                    (&raw mut h).cast(),
                    (&raw mut lambda).cast(),
                ],
                "wire_smooth",
            )?;
        }
    }
    let mut out = rig.color_f32.cu_deviceptr();
    let mut accum = accum_count;
    // SAFETY: `wire_faces(const float4*, float4*, u32, u32, u32)`; both buffers hold `w * h`
    // float4 and live until the end-of-frame fence.
    unsafe {
        launch_px_kernel(
            rig,
            rig.tonemap.wire_faces,
            w,
            h,
            &mut [
                (&raw mut gbuf).cast(),
                (&raw mut out).cast(),
                (&raw mut w).cast(),
                (&raw mut h).cast(),
                (&raw mut accum).cast(),
            ],
            "wire_faces",
        )
    }
}

/// Device side of the overlay renderer (`overlay.rs`): the segment list with its counter, the
/// per-pixel coverage, the coverage history (temporal stabilisation), the style table, the
/// device camera and the pinned staging block for the one small per-frame upload.
///
/// Why one struct: all of it is sized by the frame, created together on first use and dropped
/// together on resize, so no buffer can be stale against another.
struct OverlayRig {
    /// `[OverlaySegmentPod; seg_cap]` as raw words (64 bytes, asserted in overlay.rs).
    segs: DeviceBuffer<[u32; 16]>,
    seg_cap: u32,
    /// `[appended, dropped, unprojectable, unsupported kind]`: GPU providers append with `atomicAdd`.
    counter: DeviceBuffer<u32>,
    /// Per pixel `coverage << 24 | style` (max wins), cleared every frame.
    cov: DeviceBuffer<u32>,
    /// Stabilised coverage of the previous / current frame (ping-pong, same packing as `cov`).
    hist: [DeviceBuffer<u32>; 2],
    /// Which `hist` buffer holds the previous frame.
    hist_prev: usize,
    /// `hist[hist_prev]` holds a frame of this size and camera history (false after creation).
    hist_valid: bool,
    /// `[GpuStyle; MAX_STYLES]`.
    styles: DeviceBuffer<[u32; 8]>,
    /// One `GpuOverlayCamera`.
    camera: DeviceBuffer<[u32; 20]>,
    /// Selection keys (`[u32; MAX_SELECTED]`): Selected-scope filter of `ovl_splat` and the
    /// highlight test of the GPU providers.
    sel: DeviceBuffer<u32>,
    /// Page-locked staging (`OverlayStaging` layout): rewritten only after the previous frame's
    /// end-of-frame fence, so a DMA never reads a half-written block; the counter readback of
    /// frame N is read at frame N + 1, after that fence, so reporting never stalls.
    staging: crate::csg_scene_host::PinnedStagingBuffer,
    /// Last fault counts reported, so a status line is emitted only on change.
    reported: [u32; 3],
}

/// Device side of the GPU pick (`pick.rs`): the 32-byte record the primary launch writes, its
/// pinned readback slot and the event that tells the next frame the copy finished.
///
/// Why an event and pinned memory: the record is read on the following frame with a
/// non-blocking `cuEventQuery`, so picking never adds a stream synchronisation.
struct PickRig {
    ctx: Arc<CudaContext>,
    /// `NvPickRecord` as 8 words.
    record: DeviceBuffer<u32>,
    staging: crate::csg_scene_host::PinnedStagingBuffer,
    done: cu::CUevent,
}

impl PickRig {
    fn new(rig: &OptixRig) -> Result<Self, String> {
        let record = DeviceBuffer::zeroed(&rig.stream, 8).map_err(|e| format!("pick record allocation failed: {e}"))?;
        let staging = crate::csg_scene_host::PinnedStagingBuffer::try_new(&rig.tonemap.cuda, 32)
            .ok_or("pick pinned staging allocation failed")?;
        let mut done: cu::CUevent = std::ptr::null_mut();
        // SAFETY: the render context is current on this thread (`PinnedStagingBuffer::try_new`
        // bound it); `done` is a valid out-pointer. Timing is not needed.
        let rc = unsafe { cu::cuEventCreate(&mut done, cu::CUevent_flags_enum_CU_EVENT_DISABLE_TIMING) };
        if rc != cu::cudaError_enum_CUDA_SUCCESS || done.is_null() {
            return Err(format!("pick cuEventCreate failed ({rc:?})"));
        }
        Ok(Self { ctx: rig.tonemap.cuda.clone(), record, staging, done })
    }

    /// Marks the record unwritten (all ones, so its frame tag can match no launch) before the
    /// launch that carries a pick.
    fn arm(&self, stream: &Stream) -> Result<(), String> {
        // SAFETY: `record` holds 8 words and lives until the end-of-frame fence.
        let rc = unsafe { cu::cuMemsetD32Async(self.record.cu_deviceptr(), u32::MAX, 8, stream.cu_stream()) };
        if rc == cu::cudaError_enum_CUDA_SUCCESS {
            Ok(())
        } else {
            Err(format!("pick record reset failed ({rc:?})"))
        }
    }

    /// Queues the record copy into pinned memory and the completion event after the launch.
    fn readback(&mut self, stream: &Stream) -> Result<(), String> {
        // SAFETY: 32 bytes from the 8-word record into the 32-byte pinned block, ordered after the
        // launch on `stream`; the block is read only after `done` completed.
        let rc = unsafe { cu::cuMemcpyDtoHAsync_v2(self.staging.as_mut_ptr(), self.record.cu_deviceptr(), 32, stream.cu_stream()) };
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("pick record readback failed ({rc:?})"));
        }
        // SAFETY: `done` is a live event of this context, `stream` is live.
        let rc = unsafe { cu::cuEventRecord(self.done, stream.cu_stream()) };
        if rc == cu::cudaError_enum_CUDA_SUCCESS {
            Ok(())
        } else {
            Err(format!("pick event record failed ({rc:?})"))
        }
    }

    /// The read-back record once the copy completed (`None` while it is still in flight).
    fn poll(&mut self) -> Result<Option<crate::pick::PickRecordPod>, String> {
        // SAFETY: `done` is a live event of this context.
        let rc = unsafe { cu::cuEventQuery(self.done) };
        if rc == cu::cudaError_enum_CUDA_ERROR_NOT_READY {
            return Ok(None);
        }
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("pick cuEventQuery failed ({rc:?})"));
        }
        // SAFETY: the copy into the 32-byte pinned block completed (event done).
        Ok(Some(unsafe { std::ptr::read_unaligned(self.staging.as_mut_ptr().cast::<crate::pick::PickRecordPod>()) }))
    }
}

impl Drop for PickRig {
    fn drop(&mut self) {
        if !self.done.is_null() && self.ctx.bind_to_thread().is_ok() {
            // SAFETY: `done` was created by `cuEventCreate` on `self.ctx`, now current.
            let rc = unsafe { cu::cuEventDestroy_v2(self.done) };
            if rc != cu::cudaError_enum_CUDA_SUCCESS {
                eprintln!("nv-demo: pick cuEventDestroy failed ({rc:?})");
            }
        }
    }
}

/// Device side of the intersection counters (`is_counters.rs`): the striped `u64` buffer the
/// launch increments, its pinned readback block and the completion event.
///
/// Why the same event pattern as the pick: the counts are read on the next frame with a
/// non-blocking `cuEventQuery`, so counting never adds a stream synchronisation.
struct IsCounterRig {
    ctx: Arc<CudaContext>,
    words: DeviceBuffer<u64>,
    staging: crate::csg_scene_host::PinnedStagingBuffer,
    done: cu::CUevent,
    /// A counted launch's readback has not been consumed yet (the next launch is not counted).
    in_flight: bool,
}

impl IsCounterRig {
    const BYTES: usize = crate::is_counters::IS_WORDS * 8;

    fn new(rig: &OptixRig) -> Result<Self, String> {
        let words = DeviceBuffer::zeroed(&rig.stream, crate::is_counters::IS_WORDS)
            .map_err(|e| format!("counter allocation failed: {e}"))?;
        let staging = crate::csg_scene_host::PinnedStagingBuffer::try_new(&rig.tonemap.cuda, Self::BYTES)
            .ok_or("counter pinned staging allocation failed")?;
        let mut done: cu::CUevent = std::ptr::null_mut();
        // SAFETY: the render context is current (bound by `PinnedStagingBuffer::try_new`).
        let rc = unsafe { cu::cuEventCreate(&mut done, cu::CUevent_flags_enum_CU_EVENT_DISABLE_TIMING) };
        if rc != cu::cudaError_enum_CUDA_SUCCESS || done.is_null() {
            return Err(format!("counter cuEventCreate failed ({rc:?})"));
        }
        Ok(Self { ctx: rig.tonemap.cuda.clone(), words, staging, done, in_flight: false })
    }

    /// Zeroes the counters before a counted launch.
    fn arm(&self, stream: &Stream) -> Result<(), String> {
        // SAFETY: `words` holds `IS_WORDS` u64 = `2 * IS_WORDS` u32 and lives until the fence.
        let rc = unsafe {
            cu::cuMemsetD32Async(self.words.cu_deviceptr(), 0, crate::is_counters::IS_WORDS * 2, stream.cu_stream())
        };
        if rc == cu::cudaError_enum_CUDA_SUCCESS {
            Ok(())
        } else {
            Err(format!("counter reset failed ({rc:?})"))
        }
    }

    /// Queues the copy into pinned memory and the completion event after the counted launch.
    fn readback(&mut self, stream: &Stream) -> Result<(), String> {
        // SAFETY: `BYTES` from the counter buffer into the `BYTES` pinned block, ordered after
        // the launch; the block is read only after `done` completed.
        let rc = unsafe {
            cu::cuMemcpyDtoHAsync_v2(self.staging.as_mut_ptr(), self.words.cu_deviceptr(), Self::BYTES, stream.cu_stream())
        };
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("counter readback failed ({rc:?})"));
        }
        // SAFETY: `done` is a live event of this context, `stream` is live.
        let rc = unsafe { cu::cuEventRecord(self.done, stream.cu_stream()) };
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("counter event record failed ({rc:?})"));
        }
        self.in_flight = true;
        Ok(())
    }

    /// The summed counts once the copy completed (`None` while still in flight).
    fn poll(&mut self) -> Result<Option<crate::is_counters::IsCounts>, String> {
        // SAFETY: `done` is a live event of this context.
        let rc = unsafe { cu::cuEventQuery(self.done) };
        if rc == cu::cudaError_enum_CUDA_ERROR_NOT_READY {
            return Ok(None);
        }
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("counter cuEventQuery failed ({rc:?})"));
        }
        self.in_flight = false;
        // SAFETY: the copy into the `BYTES` pinned block completed (event done).
        let words = unsafe {
            std::ptr::read_unaligned(self.staging.as_mut_ptr().cast::<[u64; crate::is_counters::IS_WORDS]>())
        };
        Ok(Some(crate::is_counters::IsCounts::from_stripes(&words)))
    }
}

impl Drop for IsCounterRig {
    fn drop(&mut self) {
        if !self.done.is_null() && self.ctx.bind_to_thread().is_ok() {
            // SAFETY: `done` was created by `cuEventCreate` on `self.ctx`, now current.
            let rc = unsafe { cu::cuEventDestroy_v2(self.done) };
            if rc != cu::cudaError_enum_CUDA_SUCCESS {
                eprintln!("nv-demo: counter cuEventDestroy failed ({rc:?})");
            }
        }
    }
}

/// Largest CPU-provider segment count per frame (CPU providers draw small sets only).
const OVERLAY_CPU_SEG_MAX: usize = 16_384;
/// Weight of the new frame in the overlay coverage history (exponential, like a TAA resolve).
const OVERLAY_TEMPORAL_BLEND: f32 = 0.25;

/// Byte offsets inside the overlay staging block.
struct OverlayStaging;
impl OverlayStaging {
    const STYLES: usize = 0;
    const CAMERA: usize = crate::overlay::MAX_STYLES * 32;
    const SEL: usize = Self::CAMERA + 128;
    const SEGS: usize = Self::SEL + crate::overlay::MAX_SELECTED * 4;
    const COUNTER: usize = Self::SEGS + OVERLAY_CPU_SEG_MAX * 64;
    const BYTES: usize = Self::COUNTER + 16;
}

impl OverlayRig {
    fn new(rig: &OptixRig, n_px: usize) -> Result<Self, String> {
        use crate::overlay as ov;
        let seg_cap = ((n_px as f32 * ov::SEGS_PER_PIXEL) as usize).max(4096) + OVERLAY_CPU_SEG_MAX;
        let s = &rig.stream;
        let err = |what: &str, e: &dyn std::fmt::Display| format!("overlay {what} allocation failed: {e}");
        Ok(Self {
            segs: DeviceBuffer::zeroed(s, seg_cap).map_err(|e| err("segment", &e))?,
            seg_cap: seg_cap as u32,
            counter: DeviceBuffer::zeroed(s, ov::COUNTER_WORDS).map_err(|e| err("counter", &e))?,
            cov: DeviceBuffer::zeroed(s, n_px).map_err(|e| err("coverage", &e))?,
            hist: [
                DeviceBuffer::zeroed(s, n_px).map_err(|e| err("history", &e))?,
                DeviceBuffer::zeroed(s, n_px).map_err(|e| err("history", &e))?,
            ],
            hist_prev: 0,
            hist_valid: false,
            styles: DeviceBuffer::zeroed(s, ov::MAX_STYLES).map_err(|e| err("style", &e))?,
            camera: DeviceBuffer::zeroed(s, 1).map_err(|e| err("camera", &e))?,
            sel: DeviceBuffer::zeroed(s, ov::MAX_SELECTED).map_err(|e| err("selection", &e))?,
            staging: crate::csg_scene_host::PinnedStagingBuffer::try_new(
                &rig.tonemap.cuda,
                OverlayStaging::BYTES,
            )
            .ok_or_else(|| format!("overlay pinned staging ({} B) allocation failed", OverlayStaging::BYTES))?,
            reported: [0; 3],
        })
    }
}

/// Per-frame inputs of [`run_overlay`] that come from the render loop.
struct OverlayFrame<'a> {
    w: u32,
    h: u32,
    camera: CameraFrame,
    projection: CameraProjection,
    filter: crate::overlay::OverlayFilter,
    /// Selection keys (primary-hit instance key space).
    selected: &'a [u32],
    /// Device CSG scene of this frame (instance and compound records for the axes provider).
    csg: crate::csg_scene_host::CsgDevicePointers,
    /// RGBA8 display target of this frame.
    dst8: u64,
    /// scRGB display target of this frame (0 when HDR is off).
    dst16: u64,
    /// Primary-hit view depth (0 when not allocated: depth-tested styles then draw unconditionally).
    depth: u64,
    /// Backward motion in pixels (0 when not allocated: no temporal stabilisation).
    motion: u64,
    /// Size of `depth` and `motion` (the render resolution; smaller than `w x h` when the
    /// overlay is drawn at the DLSS output resolution).
    src_w: u32,
    src_h: u32,
    /// Output-resolution overlay layer (premultiplied linear RGBA16F, `w x h`) blended by the
    /// display pass after DLSS; 0 = blend into `dst8` / `dst16` here.
    dst_ovl: u64,
    /// The camera jumped (scene switch, snap): the coverage history must not be reused.
    history_cut: bool,
    /// The wireframe contour G-buffer and smoothed vertices exist this frame.
    wire: bool,
    /// Contour silhouette width (`DemoSettings::wire_line_px`).
    wire_line_px: f32,
    /// Cached sampled flight path overlay data (`None` when disabled or no track is active).
    flight_path: Option<&'a crate::overlay::FlightPathOverlayData>,
    /// Cached scene viewpoint and Flight Lab camera frustums (`None` when disabled or empty).
    frustum_overlay: Option<&'a crate::overlay::FrustumOverlayData>,
}

/// The overlay pass (`overlay.rs`): providers fill `list`, CPU primitives, styles and the camera
/// go up in one async upload, GPU sources append on the device, then the raster and the
/// stabilised composite run on `rig.stream` after the tonemap. Returns the status line
/// (unsupported primitives, or a device fault counted in the previous frame).
fn run_overlay(
    rig: &mut OptixRig,
    list: &mut crate::overlay::OverlayList,
    contours: &mut crate::overlay::ContourProvider,
    axes: &mut crate::overlay::AxesProvider,
    f: &OverlayFrame<'_>,
) -> Result<Option<String>, String> {
    use crate::overlay::{self as ov, OverlayProvider};
    let ctx = ov::OverlayCtx {
        camera: f.camera,
        projection: f.projection,
        width: f.w,
        height: f.h,
        filter: f.filter,
        selected: f.selected,
        depth_available: f.depth != 0,
    };
    list.clear();
    if !f.filter.enabled {
        return Ok(None);
    }
    contours.wireframe = f.wire;
    contours.line_px = f.wire_line_px;
    contours.emit(&ctx, list);
    axes.emit(&ctx, list);
    if rig.csg_host.has_crowd() {
        let mut skeletons = ov::SkeletonProvider;
        skeletons.emit(&ctx, list);
        let mut ped_safety = ov::PedSafetyProvider;
        ped_safety.emit(&ctx, list);
    }
    if rig.csg_host.has_lane_graph_traffic() {
        let mut adas = ov::AdasProvider;
        adas.emit(&ctx, list);
    }
    if let Some(data) = f.flight_path {
        let mut flight = ov::FlightPathProvider { data };
        flight.emit(&ctx, list);
    }
    if let Some(data) = f.frustum_overlay {
        let mut frustums = ov::FrustumProvider { data };
        frustums.emit(&ctx, list);
    }
    let n_cpu = list.flatten(&ctx).len().min(OVERLAY_CPU_SEG_MAX);
    if n_cpu == 0 && list.gpu_sources().is_empty() {
        if let Some(o) = rig.overlay.as_mut() {
            o.hist_valid = false;
        }
        if f.dst_ovl != 0 {
            // Nothing to draw: the output layer must still not show last frame's lines.
            // SAFETY: `dst_ovl` holds `w * h` 8-byte texels until the end-of-frame fence.
            let rc = unsafe {
                cu::cuMemsetD32Async(f.dst_ovl, 0, 2 * f.w as usize * f.h as usize, rig.stream.cu_stream())
            };
            if rc != cu::cudaError_enum_CUDA_SUCCESS {
                return Err(format!("overlay layer clear failed ({rc:?})"));
            }
        }
        return Ok(list.status.map(str::to_owned));
    }
    let n_px = f.w as usize * f.h as usize;
    if rig.overlay.as_ref().is_none_or(|o| o.cov.len() != n_px) {
        rig.overlay = Some(OverlayRig::new(rig, n_px)?);
    }
    let Some(o) = rig.overlay.as_mut() else {
        return Err("overlay buffers missing after allocation".into());
    };
    // Faults counted on the device last frame (read back at its end; that fence has passed).
    let stage = o.staging.as_mut_ptr().cast::<u8>();
    let mut fault = None;
    // SAFETY: `COUNTER` + 16 bytes lie inside the staging block (`OverlayStaging::BYTES`); the
    // DMA that wrote them completed at the previous end-of-frame fence.
    let counts = unsafe { std::ptr::read_unaligned(stage.add(OverlayStaging::COUNTER).cast::<[u32; 4]>()) };
    let faults = [counts[1], counts[2], counts[3]];
    if faults != o.reported {
        o.reported = faults;
        fault = if faults[0] > 0 {
            Some(ov::OverlayFault::Overflow(faults[0]))
        } else if faults[1] > 0 {
            Some(ov::OverlayFault::Unprojectable(faults[1]))
        } else if faults[2] > 0 {
            Some(ov::OverlayFault::UnsupportedKind(faults[2]))
        } else {
            None
        };
    }
    let (segs_ptr, counter_ptr, cov_ptr, styles_ptr, cam_ptr, sel_ptr, seg_cap) = (
        o.segs.cu_deviceptr(),
        o.counter.cu_deviceptr(),
        o.cov.cu_deviceptr(),
        o.styles.cu_deviceptr(),
        o.camera.cu_deviceptr(),
        o.sel.cu_deviceptr(),
        o.seg_cap,
    );
    let temporal = f.filter.temporal && f.motion != 0;
    let hist_in = if temporal && o.hist_valid && !f.history_cut {
        o.hist[o.hist_prev].cu_deviceptr()
    } else {
        0
    };
    let hist_out = if temporal { o.hist[1 - o.hist_prev].cu_deviceptr() } else { 0 };
    if temporal {
        o.hist_prev = 1 - o.hist_prev;
        o.hist_valid = true;
    } else {
        o.hist_valid = false;
    }
    let n_styles = list.styles().len();
    let n_sel = f.selected.len().min(ov::MAX_SELECTED);
    let cam = f.camera;
    let gcam = ov::GpuOverlayCamera {
        eye: cam.eye,
        tan_half_fov: cam.tan_half_fov,
        fwd: cam.fwd,
        aspect: f.w as f32 / f.h.max(1) as f32,
        right: cam.right,
        pinhole: u32::from(f.projection == CameraProjection::Pinhole),
        up: cam.up,
        sel_count: n_sel as u32,
        radius: if f.filter.scope == ov::OverlayScope::WithinRadius { f.filter.radius_m } else { 0.0 },
        min_px: f.filter.min_screen_px,
        scope_selected: u32::from(f.filter.scope == ov::OverlayScope::Selected),
        axes_min_px: f.filter.axes_min_px.clamp(*ov::AXES_MIN_PX_RANGE.start(), *ov::AXES_MIN_PX_RANGE.end()),
    };
    // SAFETY: the staging block holds `OverlayStaging::BYTES` (styles, camera, CPU segments,
    // counter); `n_styles <= MAX_STYLES`, `n_cpu <= OVERLAY_CPU_SEG_MAX`; the previous frame's
    // DMAs from / to it finished at its end-of-frame fence.
    unsafe {
        std::ptr::copy_nonoverlapping(
            list.styles().as_ptr().cast::<u8>(),
            stage.add(OverlayStaging::STYLES),
            n_styles * 32,
        );
        std::ptr::copy_nonoverlapping(
            std::ptr::from_ref(&gcam).cast::<u8>(),
            stage.add(OverlayStaging::CAMERA),
            std::mem::size_of::<ov::GpuOverlayCamera>(),
        );
        std::ptr::copy_nonoverlapping(
            f.selected.as_ptr().cast::<u8>(),
            stage.add(OverlayStaging::SEL),
            n_sel * 4,
        );
        std::ptr::copy_nonoverlapping(
            list.flatten(&ctx).as_ptr().cast::<u8>(),
            stage.add(OverlayStaging::SEGS),
            n_cpu * 64,
        );
    }
    let cs = rig.stream.cu_stream();
    let host = |off: usize| -> *const c_void {
        // SAFETY: every offset used below is inside the staging block.
        unsafe { stage.add(off).cast::<c_void>() }
    };
    // SAFETY: destinations hold at least the copied byte counts; sources are the pinned block;
    // every operation is ordered on `rig.stream` before the kernels below.
    let rcs = unsafe {
        [
            cu::cuMemcpyHtoDAsync_v2(styles_ptr, host(OverlayStaging::STYLES), n_styles * 32, cs),
            cu::cuMemcpyHtoDAsync_v2(cam_ptr, host(OverlayStaging::CAMERA), 80, cs),
            if n_sel > 0 {
                cu::cuMemcpyHtoDAsync_v2(sel_ptr, host(OverlayStaging::SEL), n_sel * 4, cs)
            } else {
                cu::cudaError_enum_CUDA_SUCCESS
            },
            if n_cpu > 0 {
                cu::cuMemcpyHtoDAsync_v2(segs_ptr, host(OverlayStaging::SEGS), n_cpu * 64, cs)
            } else {
                cu::cudaError_enum_CUDA_SUCCESS
            },
            cu::cuMemsetD32Async(counter_ptr, n_cpu as u32, 1, cs),
            cu::cuMemsetD32Async(counter_ptr + 4, 0, ov::COUNTER_WORDS - 1, cs),
            cu::cuMemsetD32Async(cov_ptr, 0, n_px, cs),
        ]
    };
    if let Some(rc) = rcs.iter().find(|&&rc| rc != cu::cudaError_enum_CUDA_SUCCESS) {
        return Err(format!("overlay upload failed ({rc:?})"));
    }
    let (mut w, mut h) = (f.w, f.h);
    let mut segs = segs_ptr;
    let mut counter = counter_ptr;
    let mut cap = seg_cap;
    for src in list.gpu_sources() {
        match *src {
            ov::GpuSource::Contours { silhouette, crease } => {
                let (Some(cls), true) = (rig.wire_cls_u32.as_ref(), f.wire) else {
                    continue;
                };
                let mut gbuf = rig.normal_f32.cu_deviceptr();
                let mut cls_ptr = cls.cu_deviceptr();
                // `launch_wireframe` ends its smoothing passes in `albedo_f32`.
                let mut pos = rig.albedo_f32.cu_deviceptr();
                let (mut s_sil, mut s_cr) = (silhouette.0, crease.0);
                let mut tan_half_fov = cam.tan_half_fov;
                // SAFETY: `wire_emit(const float4*, const unsigned*, const float4*,
                // NvOverlaySegment*, unsigned*, u32, u32, u32, u32, u32, f32)`; all buffers
                // live until the end-of-frame fence; the kernel bounds writes by `cap`.
                unsafe {
                    launch_px_kernel(
                        rig,
                        rig.tonemap.wire_emit,
                        w,
                        h,
                        &mut [
                            (&raw mut gbuf).cast(),
                            (&raw mut cls_ptr).cast(),
                            (&raw mut pos).cast(),
                            (&raw mut segs).cast(),
                            (&raw mut counter).cast(),
                            (&raw mut cap).cast(),
                            (&raw mut w).cast(),
                            (&raw mut h).cast(),
                            (&raw mut s_sil).cast(),
                            (&raw mut s_cr).cast(),
                            (&raw mut tan_half_fov).cast(),
                        ],
                        "wire_emit",
                    )?;
                }
            }
            ov::GpuSource::Axes { x, y, z, bounds, axis_px } => {
                let mut inst_count = f.csg.instance_count;
                if inst_count == 0 || f.csg.instances == 0 || f.csg.compounds == 0 {
                    continue;
                }
                let mut insts = f.csg.instances;
                let mut comps = f.csg.compounds;
                let mut comp_count = f.csg.compound_count;
                let mut gas_count = f.csg.gas_count;
                let mut cam_dev = cam_ptr;
                let mut sel_dev = sel_ptr;
                let (mut sx, mut sy, mut sz, mut sb) = (x.0, y.0, z.0, bounds.0);
                let mut len_px = axis_px;
                let mut obj_keys_ptr = f.csg.instance_obj_keys;
                let mut args: [*mut c_void; 17] = [
                    (&raw mut insts).cast(),
                    (&raw mut inst_count).cast(),
                    (&raw mut comps).cast(),
                    (&raw mut comp_count).cast(),
                    (&raw mut gas_count).cast(),
                    (&raw mut cam_dev).cast(),
                    (&raw mut sel_dev).cast(),
                    (&raw mut segs).cast(),
                    (&raw mut counter).cast(),
                    (&raw mut cap).cast(),
                    (&raw mut h).cast(),
                    (&raw mut sx).cast(),
                    (&raw mut sy).cast(),
                    (&raw mut sz).cast(),
                    (&raw mut sb).cast(),
                    (&raw mut len_px).cast(),
                    (&raw mut obj_keys_ptr).cast(),
                ];
                // SAFETY: `ovl_axes(const float4*, u32, const float4*, u32, u32, const OvlCamera*,
                // const unsigned*, NvOverlaySegment*, unsigned*, u32, u32, u32, u32, u32, u32,
                // f32, const unsigned*)`; the instance / compound / `instance_obj_keys` buffers
                // hold `inst_count` / `comp_count` / `inst_count` records (csg-device layouts;
                // `obj_keys_ptr` may be 0 when unavailable) and live in `CsgGpuHost` until the
                // end-of-frame fence; writes are bounded by `cap`.
                let rc = unsafe {
                    cu::cuLaunchKernel(
                        rig.tonemap.ovl_axes,
                        inst_count.div_ceil(128),
                        1,
                        1,
                        128,
                        1,
                        1,
                        0,
                        cs,
                        args.as_mut_ptr(),
                        std::ptr::null_mut(),
                    )
                };
                if rc != cu::cudaError_enum_CUDA_SUCCESS {
                    return Err(format!("ovl_axes cuLaunchKernel failed ({rc:?})"));
                }
            }
            ov::GpuSource::Skeletons {
                style_bone,
                style_joint,
            } => {
                // Skip cleanly when the GPU crowd backend has not been initialized yet (e.g.
                // paused on startup) or has no device-resident joints/edges yet.
                let Some(Ok(cc)) = rig.cuda_crowd.as_ref() else {
                    continue;
                };
                let (mut world_joints, mut joint_count) = cc.world_joints_device_ptr();
                let (mut edges, mut edge_count) = cc.skeleton_edges_device_ptr();
                if world_joints == 0 || edges == 0 || joint_count == 0 || edge_count == 0 {
                    continue;
                }
                let mut cam_dev = cam_ptr;
                let mut sel_dev = sel_ptr;
                let (mut sb, mut sj) = (style_bone.0, style_joint.0);
                let mut args: [*mut c_void; 11] = [
                    (&raw mut world_joints).cast(),
                    (&raw mut joint_count).cast(),
                    (&raw mut edges).cast(),
                    (&raw mut edge_count).cast(),
                    (&raw mut cam_dev).cast(),
                    (&raw mut sel_dev).cast(),
                    (&raw mut segs).cast(),
                    (&raw mut counter).cast(),
                    (&raw mut cap).cast(),
                    (&raw mut sb).cast(),
                    (&raw mut sj).cast(),
                ];
                // SAFETY: `ovl_skeletons(const float4*, u32, const NvSkeletonEdge*, u32,
                // const OvlCamera*, const unsigned*, NvOverlaySegment*, unsigned*, u32, u32, u32)`;
                // `world_joints` (`joint_count` float4s) and `edges` (`edge_count` edge records)
                // stay alive inside `rig.cuda_crowd` on `rig.stream` until the end-of-frame fence;
                // writes into `segs` are bounded by `cap` via `nv_overlay_push`.
                let rc = unsafe {
                    cu::cuLaunchKernel(
                        rig.tonemap.ovl_skeletons,
                        edge_count.div_ceil(128),
                        1,
                        1,
                        128,
                        1,
                        1,
                        0,
                        cs,
                        args.as_mut_ptr(),
                        std::ptr::null_mut(),
                    )
                };
                if rc != cu::cudaError_enum_CUDA_SUCCESS {
                    return Err(format!("ovl_skeletons cuLaunchKernel failed ({rc:?})"));
                }
            }
            ov::GpuSource::Adas {
                style_cruise,
                style_yield,
                style_aeb,
                style_tether,
            } => {
                // Skip cleanly when GPU traffic is not active or has no device-resident poses yet.
                let Some(Ok(ct)) = rig.cuda_traffic.as_ref() else {
                    continue;
                };
                let (mut outs_ptr, mut veh_count) = ct.instance_outs_device_ptr();
                let (mut hazards_ptr, hz_count) = ct.hazards_device_ptr();
                if outs_ptr == 0 || hazards_ptr == 0 || veh_count == 0 || hz_count < veh_count {
                    continue;
                }
                let (mut crowd_states_ptr, mut crowd_count) = rig
                    .cuda_crowd
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .map_or((0u64, 0u32), CudaCrowdBackend::states_device_ptr);
                let (sel_keys_raw, sel_keys_count) = ct.vehicle_sel_keys_device_ptr();
                let mut veh_sel_keys_ptr = if sel_keys_count >= veh_count {
                    sel_keys_raw
                } else {
                    0u64
                };
                let mut slots_per_veh = TRAFFIC_SLOTS_PER_VEHICLE as u32;
                let mut cam_dev = cam_ptr;
                let mut sel_dev = sel_ptr;
                let (mut sc, mut sy, mut sa, mut st) =
                    (style_cruise.0, style_yield.0, style_aeb.0, style_tether.0);
                let mut args: [*mut c_void; 16] = [
                    (&raw mut outs_ptr).cast(),
                    (&raw mut hazards_ptr).cast(),
                    (&raw mut crowd_states_ptr).cast(),
                    (&raw mut veh_count).cast(),
                    (&raw mut slots_per_veh).cast(),
                    (&raw mut crowd_count).cast(),
                    (&raw mut cam_dev).cast(),
                    (&raw mut sel_dev).cast(),
                    (&raw mut segs).cast(),
                    (&raw mut counter).cast(),
                    (&raw mut cap).cast(),
                    (&raw mut sc).cast(),
                    (&raw mut sy).cast(),
                    (&raw mut sa).cast(),
                    (&raw mut st).cast(),
                    (&raw mut veh_sel_keys_ptr).cast(),
                ];
                // SAFETY: `ovl_adas` matches the 16-parameter ABI in `shaders/tonemap.cu`;
                // `outs_ptr` (`veh_count * 7` pods), `hazards_ptr` (`veh_count` pods), optional
                // `crowd_states_ptr` (`crowd_count` pods), and optional `veh_sel_keys_ptr`
                // (`veh_count` u32 P42 keys) stay alive on `rig.stream` until the end-of-frame
                // fence, and segment appends are bounded by `cap`.
                let rc = unsafe {
                    cu::cuLaunchKernel(
                        rig.tonemap.ovl_adas,
                        veh_count.div_ceil(128),
                        1,
                        1,
                        128,
                        1,
                        1,
                        0,
                        cs,
                        args.as_mut_ptr(),
                        std::ptr::null_mut(),
                    )
                };
                if rc != cu::cudaError_enum_CUDA_SUCCESS {
                    return Err(format!("ovl_adas cuLaunchKernel failed ({rc:?})"));
                }
            }
            ov::GpuSource::PedSafety {
                style_clear,
                style_yield,
                style_stop,
                style_tether,
                style_veh_box,
            } => {
                // Skip cleanly when GPU crowd is not active or has no device-resident states yet.
                let Some(Ok(cc)) = rig.cuda_crowd.as_ref() else {
                    continue;
                };
                let (mut crowd_states_ptr, mut crowd_count) = cc.states_device_ptr();
                if crowd_states_ptr == 0 || crowd_count == 0 {
                    continue;
                }
                let (intents_raw, intents_count) = cc.intents_device_ptr();
                let mut crowd_intents_ptr = if intents_count >= crowd_count {
                    intents_raw
                } else {
                    0u64
                };
                let (sel_keys_raw, sel_keys_count) = cc.actor_sel_keys_device_ptr();
                let mut actor_sel_keys_ptr = if sel_keys_count >= crowd_count {
                    sel_keys_raw
                } else {
                    0u64
                };
                let (mut vehicles_ptr, mut vehicle_count) = rig
                    .cuda_traffic
                    .as_ref()
                    .and_then(|r| r.as_ref().ok())
                    .map(CudaTrafficBackend::crowd_vehicles_device_ptr)
                    .filter(|&(ptr, n)| ptr != 0 && n > 0)
                    .unwrap_or_else(|| cc.fallback_vehicles_device_ptr());
                let mut cam_dev = cam_ptr;
                let mut sel_dev = sel_ptr;
                let (mut sc, mut sy, mut ss, mut st, mut sv) = (
                    style_clear.0,
                    style_yield.0,
                    style_stop.0,
                    style_tether.0,
                    style_veh_box.0,
                );
                let mut ped_params = ped_safety_params()?;
                let mut args: [*mut c_void; 17] = [
                    (&raw mut crowd_states_ptr).cast(),
                    (&raw mut crowd_intents_ptr).cast(),
                    (&raw mut vehicles_ptr).cast(),
                    (&raw mut actor_sel_keys_ptr).cast(),
                    (&raw mut crowd_count).cast(),
                    (&raw mut vehicle_count).cast(),
                    (&raw mut cam_dev).cast(),
                    (&raw mut sel_dev).cast(),
                    (&raw mut segs).cast(),
                    (&raw mut counter).cast(),
                    (&raw mut cap).cast(),
                    (&raw mut sc).cast(),
                    (&raw mut sy).cast(),
                    (&raw mut ss).cast(),
                    (&raw mut st).cast(),
                    (&raw mut sv).cast(),
                    (&raw mut ped_params).cast(),
                ];
                // SAFETY: `ovl_ped_safety` matches the 17-parameter ABI in `shaders/tonemap.cu`;
                // `crowd_states_ptr`, optional `crowd_intents_ptr`, optional `vehicles_ptr`, and
                // optional `actor_sel_keys_ptr` remain live on `rig.stream` until the end-of-frame
                // fence, `ped_params` is a 64 B `#[repr(C, align(16))]` by-value kernel parameter,
                // and segment appends are bounded by `cap`.
                let rc = unsafe {
                    cu::cuLaunchKernel(
                        rig.tonemap.ovl_ped_safety,
                        crowd_count.div_ceil(128),
                        1,
                        1,
                        128,
                        1,
                        1,
                        0,
                        cs,
                        args.as_mut_ptr(),
                        std::ptr::null_mut(),
                    )
                };
                if rc != cu::cudaError_enum_CUDA_SUCCESS {
                    return Err(format!("ovl_ped_safety cuLaunchKernel failed ({rc:?})"));
                }
            }
        }
    }
    let mut styles = styles_ptr;
    let mut style_count = n_styles as u32;
    let mut cam_dev = cam_ptr;
    let mut sel_dev = sel_ptr;
    let mut depth = f.depth;
    let (mut src_w, mut src_h) = (f.src_w, f.src_h);
    let mut cov = cov_ptr;
    let mut splat_args: [*mut c_void; 13] = [
        (&raw mut segs).cast(),
        (&raw mut counter).cast(),
        (&raw mut cap).cast(),
        (&raw mut styles).cast(),
        (&raw mut style_count).cast(),
        (&raw mut cam_dev).cast(),
        (&raw mut sel_dev).cast(),
        (&raw mut depth).cast(),
        (&raw mut src_w).cast(),
        (&raw mut src_h).cast(),
        (&raw mut cov).cast(),
        (&raw mut w).cast(),
        (&raw mut h).cast(),
    ];
    // Grid-stride over the device-side count (never read back before the draw): a fixed grid,
    // each block one segment at a time.
    let blocks = seg_cap.clamp(1, 8192);
    // SAFETY: `ovl_splat(const NvOverlaySegment*, unsigned*, u32, const OvlStyle*, u32, const
    // OvlCamera*, const unsigned*, const float*, u32, u32, unsigned*, u32, u32)`; `sel` holds
    // `MAX_SELECTED` words; `depth` is 0 or a `src_w * src_h` float buffer; all live until the fence.
    let rc = unsafe {
        cu::cuLaunchKernel(
            rig.tonemap.ovl_splat,
            blocks,
            1,
            1,
            128,
            1,
            1,
            0,
            cs,
            splat_args.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    };
    if rc != cu::cudaError_enum_CUDA_SUCCESS {
        return Err(format!("ovl_splat cuLaunchKernel failed ({rc:?})"));
    }
    let (mut dst8, mut dst16, mut dst_ovl) = (f.dst8, f.dst16, f.dst_ovl);
    let (mut h_in, mut h_out, mut motion) = (hist_in, hist_out, if temporal { f.motion } else { 0 });
    let mut blend = OVERLAY_TEMPORAL_BLEND;
    // SAFETY: `ovl_composite(const unsigned*, const unsigned*, unsigned*, const float2*, u32, u32,
    // f32, const OvlStyle*, u32, uchar4*, ushort4*, ushort4*, u32, u32)`; history / targets are 0
    // or `w * h` buffers, motion is 0 or `src_w * src_h`, `h_in != h_out`; all live until the
    // end-of-frame fence.
    unsafe {
        launch_px_kernel(
            rig,
            rig.tonemap.ovl_composite,
            f.w,
            f.h,
            &mut [
                (&raw mut cov).cast(),
                (&raw mut h_in).cast(),
                (&raw mut h_out).cast(),
                (&raw mut motion).cast(),
                (&raw mut src_w).cast(),
                (&raw mut src_h).cast(),
                (&raw mut blend).cast(),
                (&raw mut styles).cast(),
                (&raw mut style_count).cast(),
                (&raw mut dst8).cast(),
                (&raw mut dst16).cast(),
                (&raw mut dst_ovl).cast(),
                (&raw mut w).cast(),
                (&raw mut h).cast(),
            ],
            "ovl_composite",
        )?;
    }
    // Fault counters back to the pinned block; read next frame after the end-of-frame fence.
    // SAFETY: 16 bytes from the 4-word counter into the staging tail (16 bytes reserved).
    let rc = unsafe {
        cu::cuMemcpyDtoHAsync_v2(
            stage.add(OverlayStaging::COUNTER).cast(),
            counter_ptr,
            ov::COUNTER_WORDS * 4,
            cs,
        )
    };
    if rc != cu::cudaError_enum_CUDA_SUCCESS {
        return Err(format!("overlay counter readback failed ({rc:?})"));
    }
    Ok(match fault {
        Some(ov::OverlayFault::Overflow(n)) => Some(format!(
            "{n} segments dropped at the device capacity ({seg_cap}); OverlayFault::Overflow"
        )),
        Some(ov::OverlayFault::Unprojectable(n)) => Some(format!(
            "{n} world-space segments need the Pinhole lens; OverlayFault::Unprojectable"
        )),
        Some(ov::OverlayFault::UnsupportedKind(n)) => Some(format!(
            "{n} records of an unknown kind; OverlayFault::UnsupportedKind"
        )),
        None => list.status.map(str::to_owned),
    })
}

/// Lazily allocated per-pixel buffers requested by this frame's features.
#[derive(Clone, Copy, Debug, Default)]
struct LazyAovNeeds {
    motion: bool,
    depth: bool,
    rr_albedo: bool,
    denoised: bool,
    prev_denoised: bool,
    sdg_ids: bool,
    wire: bool,
}

/// Allocates `slot` once with `n` zeroed elements, naming the buffer in the error.
fn alloc_lazy<T: cuda_core::DeviceCopy>(
    slot: &mut Option<DeviceBuffer<T>>,
    stream: &Stream,
    n: usize,
    label: &str,
) -> Result<(), String> {
    if slot.is_none() {
        *slot = Some(
            DeviceBuffer::zeroed(stream, n)
                .map_err(|e| format!("{label} allocation ({n} px) failed: {e}"))?,
        );
    }
    Ok(())
}

/// Allocates every lazy AOV buffer `needs` asks for, stopping at the first failure.
fn ensure_lazy_aovs(rig: &mut OptixRig, needs: LazyAovNeeds, n_px: usize) -> Result<(), String> {
    if needs.motion {
        alloc_lazy(&mut rig.motion_f32, &rig.stream, n_px, "motion_f32")?;
    }
    if needs.depth {
        alloc_lazy(&mut rig.depth_f32, &rig.stream, n_px, "depth_f32")?;
    }
    if needs.rr_albedo {
        let s = &rig.stream;
        alloc_lazy(&mut rig.diffuse_albedo_f32, s, n_px, "diffuse_albedo_f32")?;
        alloc_lazy(&mut rig.spec_albedo_f32, s, n_px, "spec_albedo_f32")?;
    }
    if needs.denoised {
        alloc_lazy(&mut rig.denoised_f32, &rig.stream, n_px, "denoised_f32")?;
    }
    if needs.prev_denoised {
        let s = &rig.stream;
        alloc_lazy(&mut rig.prev_denoised_f32, s, n_px, "prev_denoised_f32")?;
    }
    if needs.sdg_ids {
        alloc_lazy(&mut rig.semantic_u32, &rig.stream, n_px, "semantic_u32")?;
        alloc_lazy(&mut rig.instance_u32, &rig.stream, n_px, "instance_u32")?;
    }
    if needs.wire {
        alloc_lazy(&mut rig.wire_cls_u32, &rig.stream, n_px, "wire_cls_u32")?;
        alloc_lazy(&mut rig.wire_pos_f32, &rig.stream, n_px, "wire_pos_f32")?;
    }
    Ok(())
}

/// Runs the OptiX denoiser from `rig.color_f32` into `rig.denoised_f32` on `rig.stream` and
/// returns the denoised pointer, or `None` when no denoiser or output buffer exists.
fn run_denoiser(rig: &mut OptixRig, width: u32, height: u32) -> Result<Option<u64>, String> {
    let (Some(denoiser), Some(denoised_buf)) = (rig.denoiser.as_mut(), rig.denoised_f32.as_ref())
    else {
        return Ok(None);
    };
    let flow = if rig.denoiser_is_temporal {
        let motion = rig
            .motion_f32
            .as_ref()
            .ok_or_else(|| "temporal denoiser has no motion buffer".to_string())?;
        Some(Image::new(motion, width, height).map_err(|e| format!("denoiser flow image: {e}"))?)
    } else {
        None
    };
    let guides = Guides {
        albedo: Some(
            Image::new(&rig.albedo_f32, width, height)
                .map_err(|e| format!("denoiser albedo image: {e}"))?,
        ),
        normal: Some(
            Image::new(&rig.normal_f32, width, height)
                .map_err(|e| format!("denoiser normal image: {e}"))?,
        ),
        flow,
        ..Default::default()
    };
    let previous = if rig.denoiser_is_temporal {
        let prev_buf = if rig.temporal_has_prev
            && let Some(ref prev_d) = rig.prev_denoised_f32
        {
            prev_d
        } else {
            &rig.color_f32
        };
        Some(
            Image::new(prev_buf, width, height)
                .map_err(|e| format!("denoiser previous image: {e}"))?,
        )
    } else {
        None
    };
    let layer = Layer {
        input: Image::new(&rig.color_f32, width, height)
            .map_err(|e| format!("denoiser input image: {e}"))?,
        output: Image::new(denoised_buf, width, height)
            .map_err(|e| format!("denoiser output image: {e}"))?,
        previous,
        aov: AovType::Beauty,
    };
    // SAFETY: all denoiser input/output/guide images outlive the end-of-frame fence.
    unsafe { denoiser.invoke(&rig.stream, &guides, &[layer], DenoiserParams::default()) }
        .map_err(|e| format!("denoiser invoke failed: {e}"))?;
    if rig.denoiser_is_temporal
        && let Some(ref prev_d) = rig.prev_denoised_f32
    {
        // SAFETY: `denoised_buf` and `prev_d` have identical byte size on `rig.stream`.
        let cp_res = unsafe {
            cu::cuMemcpyDtoDAsync_v2(
                prev_d.cu_deviceptr(),
                denoised_buf.cu_deviceptr(),
                denoised_buf.num_bytes(),
                rig.stream.cu_stream(),
            )
        };
        if cp_res != cu::cudaError_enum_CUDA_SUCCESS {
            rig.temporal_has_prev = false;
            return Err(format!("temporal history copy failed ({cp_res:?})"));
        }
        rig.temporal_has_prev = true;
    }
    Ok(Some(denoised_buf.cu_deviceptr()))
}

/// Pulls GPU-stepped crowd poses (`states`, `bone_outs`, `prev_xforms`, `world_joints`) back into
/// `rig.csg_host`'s CPU `CrowdSim` (and optionally `WorldScene`) whenever CPU consumers need fresh
/// geometry (camera repack, `Ctrl+Click` picking, `SpawnCrowdStress`, or SDG JSON export).
fn sync_cuda_crowd_to_cpu(rig: &mut OptixRig, sync_to_world: bool) -> Result<(), String> {
    let Some(Ok(cc)) = rig.cuda_crowd.as_mut() else {
        return Ok(());
    };
    if !cc.cpu_bones_stale() {
        return Ok(());
    }
    let Some(scene) = rig.csg_host.active_scene_mut() else {
        return Ok(());
    };
    cc.sync_cpu_snapshot(&rig.stream, scene, sync_to_world)
}

/// Pulls GPU-stepped traffic poses (`TrafficInstanceOuts`) back into `rig.csg_host`'s CPU
/// `WorldScene` dynamic instances on demand (before `FullRepack`, `Freeze Pose`, `ExportSdgJson`,
/// or CPU pick/possess fallback).
fn sync_cuda_traffic_to_cpu(rig: &mut OptixRig) -> Result<(), String> {
    let Some(Ok(ct)) = rig.cuda_traffic.as_mut() else {
        return Ok(());
    };
    if !ct.cpu_world_stale() {
        return Ok(());
    }
    let Some(scene) = rig.csg_host.active_scene_mut() else {
        return Ok(());
    };
    ct.sync_cpu_world_snapshot(&rig.stream, scene)
}

/// Hardware OptiX 9 primary-ray [`ViewProbeBackend`] launching `__raygen__score_views`
/// across our existing split-SBT `hit_csg` / `hit_csg_prim` IAS with zero steady-state reallocations.
struct OptixViewProber<'a> {
    pipeline: &'a Pipeline,
    probe_sbt: &'a ShaderBindingTable,
    stream: &'a Arc<Stream>,
    params_buf: &'a mut DeviceBuffer<u8>,
    launch_upload: &'a mut LaunchUpload,
    ias_handle: u64,
    csg_ptrs: crate::csg_scene_host::CsgDevicePointers,
    candidates_buf: &'a mut Option<DeviceBuffer<u8>>,
    samples_buf: &'a mut Option<DeviceBuffer<u8>>,
    host_candidates: &'a mut Vec<GpuProbeCandidate>,
    host_samples: &'a mut Vec<ProbeSample>,
}

impl ViewProbeBackend for OptixViewProber<'_> {
    fn kind(&self) -> ProbeBackendKind {
        ProbeBackendKind::Optix
    }

    fn probe_views(
        &mut self,
        _world: &WorldScene,
        _packed: &PackedGpuScene,
        candidates: &[ViewCandidate],
        grid_w: u32,
        grid_h: u32,
    ) -> Result<Vec<ViewScore>, String> {
        if grid_w == 0 || grid_h == 0 {
            return Err("OptiX probe grid dimensions must be non-zero".to_string());
        }
        if candidates.is_empty() {
            return Ok(Vec::new());
        }
        let rays_per_view = (grid_w as usize)
            .checked_mul(grid_h as usize)
            .ok_or_else(|| "OptiX probe ray count overflow".to_string())?;
        let total_rays = rays_per_view
            .checked_mul(candidates.len())
            .ok_or_else(|| "OptiX probe total ray count overflow".to_string())?;
        let aspect = grid_w as f32 / grid_h as f32;

        self.host_candidates.clear();
        self.host_candidates.reserve(candidates.len());
        for c in candidates {
            let fwd = if c.forward.len_sq() > 1e-10 {
                c.forward.norm()
            } else {
                csg_core::Vec3::Z
            };
            let up_ref = if c.up.len_sq() > 1e-10 {
                c.up.norm()
            } else {
                csg_core::Vec3::Y
            };
            let right_raw = fwd.cross(up_ref);
            let right = if right_raw.len_sq() > 1e-10 {
                right_raw.norm()
            } else {
                let alt = fwd.cross(csg_core::Vec3::X);
                if alt.len_sq() > 1e-10 {
                    alt.norm()
                } else {
                    fwd.cross(csg_core::Vec3::Z).norm()
                }
            };
            let up = right.cross(fwd).norm();
            let vfov_rad = if c.vfov_deg.is_finite() {
                c.vfov_deg.clamp(20.0, 110.0).to_radians()
            } else {
                55.0f32.to_radians()
            };
            let tan_half_fov = (0.5 * vfov_rad).tan();
            self.host_candidates.push(GpuProbeCandidate {
                eye: [c.eye.x, c.eye.y, c.eye.z, 0.0],
                forward: [fwd.x, fwd.y, fwd.z, aspect],
                right: [right.x, right.y, right.z, 0.0],
                up: [up.x, up.y, up.z, tan_half_fov],
            });
        }

        let cand_bytes_len = self.host_candidates.len() * std::mem::size_of::<GpuProbeCandidate>();
        if self
            .candidates_buf
            .as_ref()
            .is_none_or(|b| b.num_bytes() < cand_bytes_len)
        {
            let cap_bytes = cand_bytes_len
                .next_power_of_two()
                .max(64 * std::mem::size_of::<GpuProbeCandidate>());
            *self.candidates_buf = Some(
                DeviceBuffer::zeroed(self.stream, cap_bytes)
                    .map_err(|e| format!("OptiX probe candidates alloc failed: {e}"))?,
            );
        }
        let samp_bytes_len = total_rays * std::mem::size_of::<ProbeSample>();
        if self
            .samples_buf
            .as_ref()
            .is_none_or(|b| b.num_bytes() < samp_bytes_len)
        {
            let cap_bytes = samp_bytes_len
                .next_power_of_two()
                .max(4096 * std::mem::size_of::<ProbeSample>());
            *self.samples_buf = Some(
                DeviceBuffer::zeroed(self.stream, cap_bytes)
                    .map_err(|e| format!("OptiX probe samples alloc failed: {e}"))?,
            );
        }
        let cand_buf = self
            .candidates_buf
            .as_mut()
            .ok_or_else(|| "probe candidates buffer missing".to_string())?;
        let samp_buf = self
            .samples_buf
            .as_ref()
            .ok_or_else(|| "probe samples buffer missing".to_string())?;

        // Upload only the active candidates slice into the reusable device buffer.
        let cand_bytes: &[u8] = bytemuck::cast_slice(self.host_candidates.as_slice());
        // SAFETY: `cand_buf` holds `>= host_candidates.len()` `GpuProbeCandidate` elements on `self.stream`,
        // and `host_candidates` remains live through `self.stream.synchronize()`.
        let h2d = unsafe {
            cu::cuMemcpyHtoDAsync_v2(
                cand_buf.cu_deviceptr(),
                cand_bytes.as_ptr().cast(),
                cand_bytes.len(),
                self.stream.cu_stream(),
            )
        };
        if h2d != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("OptiX probe candidate upload failed ({h2d:?})"));
        }

        let lp = LaunchParams {
            handle: self.ias_handle,
            csg_compounds: self.csg_ptrs.compounds,
            csg_ops: self.csg_ptrs.ops,
            csg_prims: self.csg_ptrs.prims,
            csg_aux_planes: self.csg_ptrs.aux_planes,
            csg_guard_aabbs: self.csg_ptrs.guard_aabbs,
            csg_repeats: self.csg_ptrs.repeats,
            csg_materials: self.csg_ptrs.materials,
            csg_instances: self.csg_ptrs.instances,
            csg_instance_count: self.csg_ptrs.instance_count,
            csg_material_count: self.csg_ptrs.material_count,
            csg_compound_count: self.csg_ptrs.compound_count,
            csg_flags: csg_flags::ENABLED,
            probe_grid_wh: (grid_h << 16) | (grid_w & 0xFFFF),
            probe_candidates: cand_buf.cu_deviceptr(),
            probe_samples: samp_buf.cu_deviceptr(),
            ..LaunchParams::zeroed()
        };
        self.launch_upload
            .upload(self.stream, &lp, self.params_buf, None)
            .map_err(|e| format!("OptiX probe: {e}"))?;

        // SAFETY: `params_buf` matches `Params` layout; `cand_buf` and `samp_buf` are sized for
        // `candidates.len() * grid_w * grid_h` and stay alive through `stream.synchronize()`.
        unsafe {
            self.pipeline.launch(
                self.stream,
                self.params_buf,
                self.probe_sbt,
                [grid_w, grid_h, candidates.len() as u32],
            )
        }
        .map_err(|e| format!("OptiX __raygen__score_views launch failed: {e}"))?;
        self.stream
            .synchronize()
            .map_err(|e| format!("OptiX probe sync failed: {e}"))?;

        self.host_samples.resize(total_rays, ProbeSample::MISS);
        let samp_bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut self.host_samples[..total_rays]);
        // SAFETY: `samp_buf` holds `>= total_rays` `ProbeSample` elements and GPU execution has synced.
        let d2h = unsafe {
            cu::cuMemcpyDtoH_v2(
                samp_bytes.as_mut_ptr().cast(),
                samp_buf.cu_deviceptr(),
                samp_bytes.len(),
            )
        };
        if d2h != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("OptiX probe readback failed ({d2h:?})"));
        }

        let mut scores = Vec::with_capacity(candidates.len());
        for (i, cand) in candidates.iter().enumerate() {
            let start = i * rays_per_view;
            let slice = &self.host_samples[start..start + rays_per_view];
            scores.push(score_probe_grid(
                slice,
                grid_w,
                grid_h,
                cand.target_sem,
                ProbeBackendKind::Optix,
            ));
        }
        Ok(scores)
    }
}

/// Evaluates `candidates` on the exact requested `ProbeBackendKind` (`Auto` selects `Optix`;
/// explicit `Optix`, `Wgpu`, and `Cpu` never silently downgrade).
fn score_views_on_rig(
    rig: &mut OptixRig,
    backend: ProbeBackendKind,
    candidates: &[ViewCandidate],
    grid_w: u32,
    grid_h: u32,
) -> Result<Vec<ViewScore>, String> {
    sync_cuda_crowd_to_cpu(rig, true)?;
    sync_cuda_traffic_to_cpu(rig)?;
    // Every backend scores the full CPU pack; only OptiX reads the device instance buffers.
    let optix_probe = matches!(backend, ProbeBackendKind::Auto | ProbeBackendKind::Optix);
    rig.csg_host
        .prepare_full_scene_for_probe(&rig.stream, optix_probe)?;
    match backend {
        ProbeBackendKind::Auto | ProbeBackendKind::Optix => {
            // Build an omnidirectional CSG-only IAS for accurate city-wide OptiX probing.
            rig.ias_instances_scratch.clear();
            rig.csg_host
                .append_optix_instances(&mut rig.ias_instances_scratch, 0, 0);
            if rig.ias_instances_scratch.is_empty() {
                return Err("Active CSG scene has zero instances to probe".to_string());
            }
            let probe_ias = Accel::instances(
                &rig._optix_ctx,
                &rig.stream,
                &mut rig._scratch,
                &rig.ias_instances_scratch,
                probe_ias_build_opts(),
            )
            .map_err(|e| format!("OptiX probe IAS build failed: {e}"))?;
            let csg_ptrs = rig.csg_host.device_pointers();
            let (world, _) = rig
                .csg_host
                .world_and_hints()
                .ok_or_else(|| "No active CSG scene".to_string())?;
            let packed = rig.csg_host.packed();
            let mut prober = OptixViewProber {
                pipeline: &rig.pipeline,
                probe_sbt: &rig.probe_sbt,
                stream: &rig.stream,
                params_buf: &mut rig.params_buf,
                launch_upload: &mut rig.launch_upload,
                ias_handle: probe_ias.handle(),
                csg_ptrs,
                candidates_buf: &mut rig.probe_candidates_buf,
                samples_buf: &mut rig.probe_samples_buf,
                host_candidates: &mut rig.probe_candidates_host,
                host_samples: &mut rig.probe_samples_host,
            };
            prober.probe_views(world, packed, candidates, grid_w, grid_h)
        }
        ProbeBackendKind::Wgpu => {
            if rig.wgpu_prober.is_none() {
                rig.wgpu_prober = Some(WgpuViewProber::try_headless()?);
            }
            let prober = rig
                .wgpu_prober
                .as_mut()
                .ok_or_else(|| "WGPU ViewProber unavailable".to_string())?;
            let (world, _) = rig
                .csg_host
                .world_and_hints()
                .ok_or_else(|| "No active CSG scene".to_string())?;
            let packed = rig.csg_host.packed();
            prober.probe_views(world, packed, candidates, grid_w, grid_h)
        }
        ProbeBackendKind::Cpu => {
            let (world, _) = rig
                .csg_host
                .world_and_hints()
                .ok_or_else(|| "No active CSG scene".to_string())?;
            let packed = rig.csg_host.packed();
            rig.cpu_prober
                .probe_views(world, packed, candidates, grid_w, grid_h)
        }
    }
}

/// Lookup key matching one `(actor_user_id, target_xyz_bits)` keypoint visibility ray.
type SdgRayKey = (u32, u32, u32, u32);

/// Hardware OptiX 9 batched [`RayOccluder`] populated by a single 1D `__raygen__sdg_keypoints`
/// launch across all in-frame actor joints.
struct OptixBatchedOccluder {
    /// Maps `(actor_user_id, target_x_bits, target_y_bits, target_z_bits)` -> blocking `user_id`
    /// (`u32::MAX` = unobstructed line of sight).
    results: HashMap<SdgRayKey, u32>,
}

impl OptixBatchedOccluder {
    fn from_pairs(keys: &[SdgRayKey], blockers: &[u32]) -> Self {
        let mut results = HashMap::with_capacity(keys.len());
        for (&k, &uid) in keys.iter().zip(blockers.iter()) {
            results.insert(k, uid);
        }
        Self { results }
    }
}

impl RayOccluder for OptixBatchedOccluder {
    fn test_visibility(
        &self,
        _eye: ActorVec3,
        target: ActorVec3,
        _joint_radius: f32,
        actor_user_id: u32,
    ) -> KeypointVis {
        let key = (
            actor_user_id,
            target.x.to_bits(),
            target.y.to_bits(),
            target.z.to_bits(),
        );
        match self.results.get(&key).copied() {
            None | Some(u32::MAX) => KeypointVis::Visible,
            Some(uid) if uid == actor_user_id => KeypointVis::SelfOccluded,
            Some(_) => KeypointVis::OccludedWorld,
        }
    }
}

/// Runs a single batched OptiX 9 `__raygen__sdg_keypoints` launch across all in-frame crowd
/// keypoints against the live scene IAS with zero steady-state GPU reallocations.
fn trace_sdg_occluder_optix(
    rig: &mut OptixRig,
    sdg_cam: &SdgCamera,
    fractal: &FractalLaunch,
) -> Result<OptixBatchedOccluder, String> {
    let ias_handle = rig
        .ias
        .as_ref()
        .map(|a| a.handle())
        .filter(|&h| h != 0)
        .ok_or_else(|| "OptiX IAS unavailable for hardware SDG keypoint occlusion".to_string())?;
    // Blocker ids are indices into `csg_instances`; after a repack without an IAS rebuild (for
    // example Smart View earlier in the same command batch) they would name the wrong instances.
    if !rig.csg_host.instances_match_ias() {
        return Err(
            "CSG instances were repacked after the last IAS build; OptiX occlusion is available \
             again after the next rendered frame"
                .to_string(),
        );
    }
    let crowd = rig
        .csg_host
        .active_crowd()
        .ok_or_else(|| "Load a CSG scene before running OptiX SDG keypoint occlusion".to_string())?;

    rig.sdg_queries_host.clear();
    let mut keys: Vec<SdgRayKey> = Vec::with_capacity(crowd.world_joints.len());
    let w = sdg_cam.width as f32;
    let h = sdg_cam.height as f32;
    let eye = sdg_cam.eye;

    for desc in &crowd.descs {
        let topo = &crowd.topologies[desc.archetype_id as usize];
        let b0 = desc.bone_offset as usize;
        for li in 0..topo.joints.len() {
            let jw = crowd.world_joints[b0 + li];
            let p3 = ActorVec3::new(jw[0], jw[1], jw[2]);
            let Some(p2) = sdg_cam.project_point(p3) else {
                continue;
            };
            if p2[0] < 0.0 || p2[0] >= w || p2[1] < 0.0 || p2[1] >= h {
                continue;
            }
            let delta = p3 - eye;
            let dist = delta.len();
            let tmin = 1e-3_f32;
            let tmax = dist - jw[3].max(0.01) - 1e-3;
            if !dist.is_finite() || !tmax.is_finite() || tmax <= tmin {
                continue;
            }
            let inv_dist = 1.0 / dist;
            rig.sdg_queries_host.push(GpuSdgRayQuery {
                origin_tmin: [eye.x, eye.y, eye.z, tmin],
                dir_tmax: [
                    delta.x * inv_dist,
                    delta.y * inv_dist,
                    delta.z * inv_dist,
                    tmax,
                ],
            });
            keys.push((
                desc.user_id,
                p3.x.to_bits(),
                p3.y.to_bits(),
                p3.z.to_bits(),
            ));
        }
    }

    let query_count = rig.sdg_queries_host.len();
    if query_count == 0 {
        return Ok(OptixBatchedOccluder {
            results: HashMap::new(),
        });
    }

    let q_bytes_len = query_count * std::mem::size_of::<GpuSdgRayQuery>();
    if rig
        .sdg_queries_buf
        .as_ref()
        .is_none_or(|b| b.num_bytes() < q_bytes_len)
    {
        let cap_bytes = q_bytes_len
            .next_power_of_two()
            .max(256 * std::mem::size_of::<GpuSdgRayQuery>());
        rig.sdg_queries_buf = Some(
            DeviceBuffer::zeroed(&rig.stream, cap_bytes)
                .map_err(|e| format!("OptiX SDG ray query buffer alloc failed: {e}"))?,
        );
    }
    let r_bytes_len = query_count * std::mem::size_of::<u32>();
    if rig
        .sdg_results_buf
        .as_ref()
        .is_none_or(|b| b.num_bytes() < r_bytes_len)
    {
        let cap_bytes = r_bytes_len
            .next_power_of_two()
            .max(256 * std::mem::size_of::<u32>());
        rig.sdg_results_buf = Some(
            DeviceBuffer::zeroed(&rig.stream, cap_bytes)
                .map_err(|e| format!("OptiX SDG ray result buffer alloc failed: {e}"))?,
        );
    }

    let q_ptr = rig
        .sdg_queries_buf
        .as_ref()
        .ok_or_else(|| "SDG query buffer missing".to_string())?
        .cu_deviceptr();
    let r_ptr = rig
        .sdg_results_buf
        .as_ref()
        .ok_or_else(|| "SDG result buffer missing".to_string())?
        .cu_deviceptr();

    let q_bytes: &[u8] = bytemuck::cast_slice(&rig.sdg_queries_host);
    // SAFETY: `sdg_queries_buf` holds `>= q_bytes.len()` bytes on `rig.stream`, and
    // `sdg_queries_host` stays live through `rig.stream.synchronize()`.
    let h2d = unsafe {
        cu::cuMemcpyHtoDAsync_v2(
            q_ptr,
            q_bytes.as_ptr().cast(),
            q_bytes.len(),
            rig.stream.cu_stream(),
        )
    };
    if h2d != cu::cudaError_enum_CUDA_SUCCESS {
        return Err(format!("OptiX SDG query upload failed ({h2d:?})"));
    }

    let csg_ptrs = rig.csg_host.device_pointers();
    let lp = LaunchParams {
        handle: ias_handle,
        csg_compounds: csg_ptrs.compounds,
        csg_ops: csg_ptrs.ops,
        csg_prims: csg_ptrs.prims,
        csg_aux_planes: csg_ptrs.aux_planes,
        csg_guard_aabbs: csg_ptrs.guard_aabbs,
        csg_repeats: csg_ptrs.repeats,
        csg_materials: csg_ptrs.materials,
        csg_instances: csg_ptrs.instances,
        csg_instance_count: csg_ptrs.instance_count,
        csg_material_count: csg_ptrs.material_count,
        csg_compound_count: csg_ptrs.compound_count,
        csg_flags: csg_flags::ENABLED,
        sdg_ray_queries: q_ptr,
        sdg_ray_results: r_ptr,
        sdg_ray_count: query_count as u32,
        // The live IAS carries the category filter's visibility masks; the occlusion rays use
        // the same per-hit rule so a hidden class never occludes a keypoint.
        hidden_semantics: csg_ptrs.hidden_semantics,
        csg_sem_partial: csg_ptrs.sem_partial,
        // The live IAS can hold the fractal; without its shape the occlusion rays would march a
        // different (zero-parameter) fractal than the frame shows (GPU:D21).
        fractal_kind: fractal.kind,
        fractal_p0: fractal.p[0],
        fractal_p1: fractal.p[1],
        fractal_p2: fractal.p[2],
        fractal_p3: fractal.p[3],
        fractal_r0: fractal.r0,
        fractal_r1: fractal.r1,
        ..LaunchParams::zeroed()
    };
    rig.launch_upload
        .upload(&rig.stream, &lp, &mut rig.params_buf, None)
        .map_err(|e| format!("OptiX SDG: {e}"))?;

    // SAFETY: `params_buf` matches `Params` layout; `sdg_queries_buf` and `sdg_results_buf` are
    // sized for `query_count` entries and remain live through `rig.stream.synchronize()`.
    unsafe {
        rig.pipeline.launch(
            &rig.stream,
            &rig.params_buf,
            &rig.sdg_sbt,
            [query_count as u32, 1, 1],
        )
    }
    .map_err(|e| format!("OptiX __raygen__sdg_keypoints launch failed: {e}"))?;
    rig.stream
        .synchronize()
        .map_err(|e| format!("OptiX SDG occluder sync failed: {e}"))?;

    rig.sdg_results_host.resize(query_count, u32::MAX);
    let r_bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut rig.sdg_results_host[..query_count]);
    // SAFETY: `sdg_results_buf` holds `>= query_count` `u32` elements and GPU execution synced.
    let d2h = unsafe { cu::cuMemcpyDtoH_v2(r_bytes.as_mut_ptr().cast(), r_ptr, r_bytes.len()) };
    if d2h != cu::cudaError_enum_CUDA_SUCCESS {
        return Err(format!("OptiX SDG result readback failed ({d2h:?})"));
    }

    Ok(OptixBatchedOccluder::from_pairs(
        &keys,
        &rig.sdg_results_host[..query_count],
    ))
}

/// Result of one SDG JSON export: actor count, the occluder that ran, and why `Auto` fell back
/// to the CPU occluder (`None` when it did not).
struct SdgExportOutcome {
    actors: usize,
    occluder: ActiveSdgOccluder,
    fallback_reason: Option<String>,
}

impl SdgExportOutcome {
    /// Occluder label for status messages, including the reason of an `Auto` CPU fallback.
    fn occluder_label(&self) -> String {
        match &self.fallback_reason {
            Some(reason) => format!("{} (OptiX failed: {reason})", self.occluder.label()),
            None => self.occluder.label().to_string(),
        }
    }
}

/// Runs the requested SDG occluder backend (`Cpu`, `Optix`, or `Auto` with explicit fallback
/// reporting) after syncing GPU crowd/traffic poses to CPU.
///
/// Shared SSOT between standalone/burst JSON exports ([`export_sdg_json_with_backend`]) and
/// per-frame `.exv` companion `.sdg.json` sidecar extraction ([`extract_sdg_frame_for_exv`]).
fn resolve_sdg_optix_occluder(
    rig: &mut OptixRig,
    sdg_cam: &SdgCamera,
    backend: SdgOccluderBackend,
    fractal: &FractalLaunch,
) -> Result<Option<Result<OptixBatchedOccluder, String>>, String> {
    sync_cuda_crowd_to_cpu(rig, true)?;
    sync_cuda_traffic_to_cpu(rig)?;
    Ok(match backend {
        SdgOccluderBackend::Cpu => None,
        SdgOccluderBackend::Optix => Some(Ok(trace_sdg_occluder_optix(rig, sdg_cam, fractal)?)),
        SdgOccluderBackend::Auto => Some(trace_sdg_occluder_optix(rig, sdg_cam, fractal)),
    })
}

/// Extracts a typed [`SdgExportFrame`] (camera intrinsics/extrinsics + ray-occluded actor
/// keypoints/BBoxes when a CSG crowd is present) for embedding into one `.exv` frame's
/// `FMET` / `MetaFooter` `"frames"` row.
fn extract_sdg_frame_for_exv(
    rig: &mut OptixRig,
    sdg_cam: SdgCamera,
    frame_index: u32,
    time_s: f32,
    backend: SdgOccluderBackend,
    fractal: &FractalLaunch,
) -> Result<(SdgExportFrame, Option<ActiveSdgOccluder>, Option<String>), String> {
    if !rig.csg_host.is_active() {
        return Ok((
            SdgExportFrame {
                scene_id: "classic".to_string(),
                scene_idx: 0,
                variant_idx: 0,
                frame_index,
                time_s,
                camera: sdg_cam,
                actors: Vec::new(),
            },
            None,
            None,
        ));
    }
    let scene_id = rig.csg_host.active_scene_id();
    let scene_key = rig.csg_host.scene_key();
    if !rig.csg_host.has_crowd() {
        return Ok((
            SdgExportFrame {
                scene_id,
                scene_idx: scene_key.scene_idx,
                variant_idx: scene_key.variant_idx,
                frame_index,
                time_s,
                camera: sdg_cam,
                actors: Vec::new(),
            },
            None,
            None,
        ));
    }
    let optix_res = resolve_sdg_optix_occluder(rig, &sdg_cam, backend, fractal)?;
    let (actors, active_occ, fallback_reason) = match optix_res {
        Some(Ok(occluder)) => {
            let crowd = rig
                .csg_host
                .active_crowd()
                .ok_or_else(|| "CSG crowd missing during EXV SDG extraction".to_string())?;
            (
                extract_sdg_frame(crowd, &sdg_cam, &occluder),
                Some(ActiveSdgOccluder::Optix),
                None,
            )
        }
        cpu => {
            let (world, _) = rig
                .csg_host
                .world_and_hints()
                .ok_or_else(|| "CSG world missing during EXV SDG extraction".to_string())?;
            let crowd = rig
                .csg_host
                .active_crowd()
                .ok_or_else(|| "CSG crowd missing during EXV SDG extraction".to_string())?;
            let visible = rig.csg_host.packed().instances_slice();
            let actors = if visible.is_empty() {
                let occluder = CsgRayOccluder::new(&world.library, &crowd.bone_outs);
                extract_sdg_frame(crowd, &sdg_cam, &occluder)
            } else {
                let world_insts: Vec<(csg_core::CompoundId, csg_core::Mat3x4, u32)> = visible
                    .iter()
                    .map(|inst| {
                        (
                            csg_core::CompoundId(inst.compound_id),
                            csg_core::Mat3x4(inst.xform),
                            inst.user_id,
                        )
                    })
                    .collect();
                let occluder = CsgRayOccluder::from_instances(&world.library, &world_insts);
                extract_sdg_frame(crowd, &sdg_cam, &occluder)
            };
            (
                actors,
                Some(ActiveSdgOccluder::Cpu),
                cpu.and_then(Result::err),
            )
        }
    };
    Ok((
        SdgExportFrame {
            scene_id,
            scene_idx: scene_key.scene_idx,
            variant_idx: scene_key.variant_idx,
            frame_index,
            time_s,
            camera: sdg_cam,
            actors,
        },
        active_occ,
        fallback_reason,
    ))
}

/// Exports exact SDG keypoints & tight BBoxes honoring strict backend semantics:
/// explicit [`SdgOccluderBackend::Optix`] never silently downgrades to CPU on failure, while
/// [`SdgOccluderBackend::Auto`] tries OptiX first and reports which concrete backend ran and why
/// it fell back.
fn export_sdg_json_with_backend(
    rig: &mut OptixRig,
    path: &std::path::Path,
    sdg_cam: SdgCamera,
    frame_index: u32,
    time_s: f32,
    backend: SdgOccluderBackend,
    fractal: &FractalLaunch,
) -> Result<SdgExportOutcome, String> {
    let optix_result = resolve_sdg_optix_occluder(rig, &sdg_cam, backend, fractal)?;
    match optix_result {
        Some(Ok(occluder)) => {
            let actors = rig.csg_host.export_sdg_json_with_occluder(
                path,
                sdg_cam,
                frame_index,
                time_s,
                &occluder,
            )?;
            Ok(SdgExportOutcome {
                actors,
                occluder: ActiveSdgOccluder::Optix,
                fallback_reason: None,
            })
        }
        cpu => {
            let actors = rig
                .csg_host
                .export_sdg_json(path, sdg_cam, frame_index, time_s)?;
            Ok(SdgExportOutcome {
                actors,
                occluder: ActiveSdgOccluder::Cpu,
                fallback_reason: cpu.and_then(Result::err),
            })
        }
    }
}

/// Reusable host-side staging scratch for multi-channel OpenEXR SDG burst readbacks.
#[derive(Default)]
struct SdgExrReadbackScratch {
    color_rgba: Vec<[f32; 4]>,
    depth_f32: Vec<f32>,
    motion_xy: Vec<[f32; 2]>,
    semantic_u32: Vec<u32>,
    instance_u32: Vec<u32>,
}

/// Active multi-frame OpenEXR + SDG JSON + `manifest.json` dataset burst capture state.
struct SdgBurstState {
    dir: PathBuf,
    total_frames: u32,
    current_frame: u32,
    target_accum: u32,
    occluder: SdgOccluderBackend,
    last_active_occluder: ActiveSdgOccluder,
    stepped_current_frame: bool,
    entries: Vec<SdgBurstFrameEntry>,
}

/// Copies `n` typed elements from device pointer `src_ptr` into reusable host buffer `dst`
/// without heap churn once `dst` has reached capacity.
fn copy_d2h_typed<T: Pod + Clone>(
    dst: &mut Vec<T>,
    src_ptr: u64,
    n: usize,
    zero: T,
    label: &str,
) -> Result<(), String> {
    if dst.len() != n {
        dst.resize(n, zero);
    }
    let bytes: &mut [u8] = bytemuck::cast_slice_mut(&mut dst[..n]);
    if bytes.is_empty() {
        return Ok(());
    }
    // SAFETY: GPU stream synced before readback; `src_ptr` holds `>= bytes.len()` bytes.
    let rc = unsafe { cu::cuMemcpyDtoH_v2(bytes.as_mut_ptr().cast(), src_ptr, bytes.len()) };
    if rc != cu::cudaError_enum_CUDA_SUCCESS {
        return Err(format!("AOV {label} readback failed ({rc:?})"));
    }
    Ok(())
}

/// Mutable target slices/vecs for [`readback_sdg_core_aovs`], shared by SDG EXR bursts and live
/// `.exv` stream recording without intermediate copies.
struct SdgCoreAovTargets<'a> {
    color_rgba: &'a mut Vec<[f32; 4]>,
    depth_f32: &'a mut Vec<f32>,
    motion_xy: &'a mut Vec<[f32; 2]>,
    semantic_u32: &'a mut Vec<u32>,
    instance_u32: &'a mut Vec<u32>,
}

/// Shared SSOT device-to-host readback for the 5 core SDG AOV planes (`color/beauty`, `depth`,
/// `motion`, `semantic_id`, `instance_id`) used by both SDG OpenEXR bursts and live `.exv`
/// stream recording.
fn readback_sdg_core_aovs(
    rig: &OptixRig,
    beauty_ptr: u64,
    n: usize,
    dst: SdgCoreAovTargets<'_>,
) -> Result<(), String> {
    let depth_buf = rig
        .depth_f32
        .as_ref()
        .ok_or_else(|| "SDG depth_f32 device buffer not initialized".to_string())?;
    let motion_buf = rig
        .motion_f32
        .as_ref()
        .ok_or_else(|| "SDG motion_f32 device buffer not initialized".to_string())?;
    let sem_buf = rig
        .semantic_u32
        .as_ref()
        .ok_or_else(|| "SDG semantic_u32 device buffer not initialized".to_string())?;
    let inst_buf = rig
        .instance_u32
        .as_ref()
        .ok_or_else(|| "SDG instance_u32 device buffer not initialized".to_string())?;

    copy_d2h_typed(dst.color_rgba, beauty_ptr, n, [0.0; 4], "beauty_f32")?;
    copy_d2h_typed(dst.depth_f32, depth_buf.cu_deviceptr(), n, 0.0, "depth_f32")?;
    copy_d2h_typed(dst.motion_xy, motion_buf.cu_deviceptr(), n, [0.0; 2], "motion_f32")?;
    copy_d2h_typed(dst.semantic_u32, sem_buf.cu_deviceptr(), n, 0, "semantic_u32")?;
    copy_d2h_typed(dst.instance_u32, inst_buf.cu_deviceptr(), n, 0, "instance_u32")?;
    Ok(())
}

/// Selects the linear Beauty device pointer for `.exv` recording: `denoised_f32` only when the
/// OptiX denoiser actually ran and populated it this frame, else raw `color_f32`.
#[inline]
fn select_exv_beauty_ptr(rig: &OptixRig, denoiser_ran: bool) -> u64 {
    if denoiser_ran
        && let Some(ref denoised) = rig.denoised_f32
    {
        denoised.cu_deviceptr()
    } else {
        rig.color_f32.cu_deviceptr()
    }
}

/// Reads back ONLY the GPU AOV buffers enabled by `routing` into a pooled [`ExvFrameBuffers`]
/// slot (zero steady-state heap allocations; disabled layers skip GPU-to-host copies entirely).
fn readback_exv_frame(
    rig: &OptixRig,
    beauty_ptr: u64,
    dims: (u32, u32),
    routing: ExvRouting,
    dst: &mut ExvFrameBuffers,
) -> Result<(), String> {
    let n = (dims.0 as usize)
        .checked_mul(dims.1 as usize)
        .ok_or_else(|| "EXV pixel count overflow".to_string())?;
    let r = routing.sanitized();
    copy_d2h_typed(&mut dst.color_rgba, beauty_ptr, n, [0.0; 4], "beauty_f32")?;
    if r.needs_albedo_gpu() {
        copy_d2h_typed(
            &mut dst.albedo_rgba,
            rig.albedo_f32.cu_deviceptr(),
            n,
            [0.0; 4],
            "albedo_f32",
        )?;
    }
    if r.needs_normal_rough_gpu() {
        copy_d2h_typed(
            &mut dst.normal_rough,
            rig.normal_f32.cu_deviceptr(),
            n,
            [0.0; 4],
            "normal_f32",
        )?;
    }
    if r.needs_depth_gpu() {
        let depth_buf = rig
            .depth_f32
            .as_ref()
            .ok_or_else(|| "EXV depth_f32 device buffer not initialized".to_string())?;
        copy_d2h_typed(&mut dst.depth, depth_buf.cu_deviceptr(), n, 0.0, "depth_f32")?;
    }
    if r.needs_motion_gpu() {
        let motion_buf = rig
            .motion_f32
            .as_ref()
            .ok_or_else(|| "EXV motion_f32 device buffer not initialized".to_string())?;
        copy_d2h_typed(
            &mut dst.motion,
            motion_buf.cu_deviceptr(),
            n,
            [0.0; 2],
            "motion_f32",
        )?;
    }
    if r.needs_semantic_gpu() {
        let sem_buf = rig
            .semantic_u32
            .as_ref()
            .ok_or_else(|| "EXV semantic_u32 device buffer not initialized".to_string())?;
        copy_d2h_typed(
            &mut dst.semantic_id,
            sem_buf.cu_deviceptr(),
            n,
            0,
            "semantic_u32",
        )?;
    }
    if r.needs_instance_gpu() {
        let inst_buf = rig
            .instance_u32
            .as_ref()
            .ok_or_else(|| "EXV instance_u32 device buffer not initialized".to_string())?;
        copy_d2h_typed(
            &mut dst.instance_id,
            inst_buf.cu_deviceptr(),
            n,
            0,
            "instance_u32",
        )?;
    }
    dst.sdg_frame = None;
    dst.sdg_occluder = None;
    Ok(())
}

/// Builds a bounded `(label, instance_id)` Cryptomatte manifest snapshot from the active CSG world
/// (and classic stage slots when visible) once at `.exv` recording start.
fn build_csg_instance_manifest(rig: &OptixRig, show_classic: bool) -> Vec<(String, u32)> {
    const MAX_MANIFEST_ENTRIES: usize = 16_384;
    let mut manifest = Vec::new();
    let mut seen = HashSet::<u32>::new();
    if let Some((world, _)) = rig.csg_host.world_and_hints() {
        let iter = world
            .dynamic_instances()
            .iter()
            .chain(world.chunks().iter().flat_map(|c| c.instances().iter()));
        for inst in iter {
            if manifest.len() >= MAX_MANIFEST_ENTRIES {
                break;
            }
            if inst.user_id == 0 || !seen.insert(inst.user_id) {
                continue;
            }
            let base = world
                .assembly(inst.assembly_id)
                .map(|a| a.name.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("object");
            manifest.push((format!("{base}#{}", inst.user_id), inst.user_id));
        }
    }
    if show_classic && manifest.len() < MAX_MANIFEST_ENTRIES {
        for &(id, name) in &[
            (0xFFFF_FF00u32, "classic_floor"),
            (0xFFFF_FF01u32, "classic_fractal"),
        ] {
            if seen.insert(id) {
                manifest.push((name.to_string(), id));
            }
        }
    }
    manifest
}

/// Active NVENC 10-bit PQ10 HEVC companion video encoder for [`ExvProfile::Hybrid`].
struct ActiveHybridVideo {
    recorder: VideoRecorder,
    tmp_mp4_path: PathBuf,
}

/// Lazily allocates or recreates the OptiX AI denoiser on `rig` when missing or when
/// `want_temporal` changed; failed requests are cached in `rig.denoiser_failed` until resize or
/// temporal mode change.
fn ensure_optix_denoiser(
    rig: &mut OptixRig,
    bus: &AppBus,
    width: u32,
    height: u32,
    want_temporal: bool,
) {
    if !denoiser_needs_create(
        rig.denoiser.is_some(),
        rig.denoiser_failed,
        rig.denoiser_requested_temporal,
        want_temporal,
    ) {
        return;
    }
    // Release the old denoiser's VRAM before allocating its replacement.
    rig.denoiser = None;
    rig.denoiser_requested_temporal = want_temporal;
    rig.temporal_has_prev = false;
    match create_denoiser(&rig._optix_ctx, &rig.stream, width, height, want_temporal) {
        Ok((d, is_t, downgrade)) => {
            rig.denoiser = Some(d);
            rig.denoiser_is_temporal = is_t;
            rig.denoiser_failed = false;
            if let Some(msg) = downgrade {
                bus.emit_render_event(RenderEvent::StatusMessage(msg));
            }
        }
        Err(e) => {
            rig.denoiser_is_temporal = false;
            rig.denoiser_failed = true;
            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                "OptiX denoiser unavailable: {e}"
            )));
        }
    }
}

/// Active multi-AOV `.exv` recording session on the render thread (combining [`ExvRecorder`],
/// optional NVENC [`ActiveHybridVideo`] for [`ExvProfile::Hybrid`], and per-frame SDG sidecar
/// extraction settings).
struct ActiveExvSession {
    recorder: ExvRecorder,
    hybrid_video: Option<ActiveHybridVideo>,
    routing: ExvRouting,
    occluder: SdgOccluderBackend,
    fps: u32,
    last_frame_at: Option<Instant>,
    sdg_fallback_reported: bool,
    beauty_denoised: bool,
}

/// Removes a temporary hybrid `.mp4` file if present, logging real I/O errors without panicking.
fn remove_temp_mp4_if_exists(path: &std::path::Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!(
            "nv-demo: failed to remove hybrid temp MP4 '{}': {e}",
            path.display()
        );
    }
}

/// Builds a zero-allocation [`ExvRecordTelemetry`] snapshot from an active [`ActiveExvSession`].
#[inline]
fn exv_telemetry_from(session: Option<&ActiveExvSession>) -> ExvRecordTelemetry {
    match session {
        Some(s) => {
            let st = s.recorder.stats();
            ExvRecordTelemetry {
                active: true,
                submitted_frames: st.frames_submitted,
                encoded_frames: st.frames_encoded,
                bytes_written: st.bytes_written,
                beauty_denoised: s.beauty_denoised,
            }
        }
        None => ExvRecordTelemetry::default(),
    }
}

/// Drains and atomically finalizes an active [`ActiveExvSession`] (including finishing the NVENC
/// temp `.mp4` and assembling the `CodecId::HYBRID` container when `ExvProfile::Hybrid` is
/// active), emitting both [`RenderEvent::ExvRecordState`] and a concise
/// [`RenderEvent::StatusMessage`].
fn finish_exv_session(
    exv_session: &mut Option<ActiveExvSession>,
    bus: &AppBus,
    reason: Option<&str>,
) {
    let Some(session) = exv_session.take() else {
        return;
    };
    let profile_lbl = session.recorder.profile().label();
    let finish_res = match session.hybrid_video {
        Some(hv) => {
            if hv.recorder.frame_count() == 0 {
                // Zero frames pushed: close NVENC cleanly, remove temp `.mp4`, and let
                // `ExvRecorder` abort-cleanup its temp `.exv` without an empty-MP4 error.
                drop(hv.recorder);
                remove_temp_mp4_if_exists(&hv.tmp_mp4_path);
                drop(session.recorder);
                let msg = match reason {
                    Some(why) => format!("EXV ({profile_lbl}) stopped with 0 frames ({why})"),
                    None => format!("EXV ({profile_lbl}) stopped with 0 frames"),
                };
                bus.emit_render_event(RenderEvent::ExvRecordState(ExvRecordTelemetry::default()));
                bus.emit_render_event(RenderEvent::StatusMessage(msg));
                return;
            }
            match hv.recorder.finish() {
                Ok(_) => session.recorder.finish_hybrid(hv.tmp_mp4_path),
                Err(e) => {
                    remove_temp_mp4_if_exists(&hv.tmp_mp4_path);
                    drop(session.recorder);
                    Err(format!("NVENC PQ10 finalize failed: {e}"))
                }
            }
        }
        None => session.recorder.finish(),
    };
    let msg = match finish_res {
        Ok(report) => {
            let mut size_str = String::with_capacity(16);
            SimTelemetry::write_bytes_compact(report.bytes_written, &mut size_str);
            let mut m = format!(
                "Saved EXV ({profile_lbl}, {}f, {size_str}",
                report.frames_encoded
            );
            if report.meta_frames_embedded > 0 {
                let Ok(()) = write!(m, ", {} meta", report.meta_frames_embedded) else {
                    unreachable!("writing to String cannot fail");
                };
            }
            if report.frames_dropped > 0 {
                let Ok(()) = write!(m, ", {} dropped", report.frames_dropped) else {
                    unreachable!("writing to String cannot fail");
                };
            }
            if let Some(why) = reason {
                let Ok(()) = write!(m, "; stopped: {why}") else {
                    unreachable!("writing to String cannot fail");
                };
            }
            let Ok(()) = write!(m, ") -> {}", report.path.display()) else {
                unreachable!("writing to String cannot fail");
            };
            m
        }
        Err(e) => match reason {
            Some(why) => format!("EXV finalize failed ({why}): {e}"),
            None => format!("EXV finalize failed: {e}"),
        },
    };
    bus.emit_render_event(RenderEvent::ExvRecordState(ExvRecordTelemetry::default()));
    bus.emit_render_event(RenderEvent::StatusMessage(msg));
}

/// Reads back the 9 SDG AOV channels (`R/G/B/A`, `depth.Z`, `motion.X/Y`, `semantic.id`,
/// `instance.id`) from `rig` and writes one atomic ZIP-compressed OpenEXR frame to `path`.
fn readback_and_write_sdg_exr(
    rig: &OptixRig,
    width: u32,
    height: u32,
    path: &std::path::Path,
    scratch: &mut SdgExrReadbackScratch,
) -> Result<(), String> {
    let n = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "SDG EXR pixel count overflow".to_string())?;
    readback_sdg_core_aovs(
        rig,
        rig.color_f32.cu_deviceptr(),
        n,
        SdgCoreAovTargets {
            color_rgba: &mut scratch.color_rgba,
            depth_f32: &mut scratch.depth_f32,
            motion_xy: &mut scratch.motion_xy,
            semantic_u32: &mut scratch.semantic_u32,
            instance_u32: &mut scratch.instance_u32,
        },
    )?;

    let frame = SdgExrFrame {
        width,
        height,
        color_rgba: &scratch.color_rgba[..n],
        depth: &scratch.depth_f32[..n],
        motion: &scratch.motion_xy[..n],
        semantic_id: &scratch.semantic_u32[..n],
        instance_id: &scratch.instance_u32[..n],
    };
    write_sdg_exr_atomic(path, &frame)
}

fn csg_pose_to_camera_frame(pose: csg_scene::CameraPose) -> CameraFrame {
    let fwd = glam::Vec3::new(pose.forward.x, pose.forward.y, pose.forward.z).normalize_or_zero();
    let fwd = if fwd.length_squared() > 1e-8 {
        fwd
    } else {
        glam::Vec3::Z
    };
    let up_ref = glam::Vec3::new(pose.up.x, pose.up.y, pose.up.z).normalize_or_zero();
    let up_ref = if up_ref.length_squared() > 1e-8 {
        up_ref
    } else {
        glam::Vec3::Y
    };
    let right_raw = fwd.cross(up_ref);
    let right = if right_raw.length_squared() > 1e-8 {
        right_raw.normalize()
    } else {
        fwd.cross(glam::Vec3::X).normalize_or_zero()
    };
    let up = right.cross(fwd).normalize();
    let tan_half_fov = (0.5 * pose.vfov_deg.clamp(15.0, 115.0).to_radians()).tan();
    CameraFrame {
        eye: [pose.eye.x, pose.eye.y, pose.eye.z],
        fwd: fwd.to_array(),
        right: right.to_array(),
        up: up.to_array(),
        tan_half_fov,
    }
}

/// Converts a GPU-composed [`CameraRecordPod`] into the host [`CameraFrame`] basis, routing
/// through [`csg_pose_to_camera_frame`] so orthonormalization and FOV clamping stay single-source.
fn camera_record_to_camera_frame(rec: &CameraRecordPod) -> CameraFrame {
    let (forward, up) = quat_forward_up(rec.q);
    csg_pose_to_camera_frame(csg_scene::CameraPose {
        eye: csg_core::Vec3::new(rec.eye[0], rec.eye[1], rec.eye[2]),
        forward,
        up,
        vfov_deg: rec.vfov_deg,
    })
}

/// Applies possess zoom dolly and entry/mount transition damping to a resolved target camera frame.
/// Returns `(final_frame, blended)` where `blended` is `true` while the damper is still converging.
fn apply_possess_target(
    mut target_frame: CameraFrame,
    possess_zoom_offset: f32,
    possess_blend_rem: &mut f32,
    possess_damper: &mut crate::flight::CameraDamper,
    dt: f32,
) -> (CameraFrame, bool) {
    if possess_zoom_offset.abs() > 1e-4 {
        target_frame.eye[0] -= target_frame.fwd[0] * possess_zoom_offset;
        target_frame.eye[1] -= target_frame.fwd[1] * possess_zoom_offset;
        target_frame.eye[2] -= target_frame.fwd[2] * possess_zoom_offset;
    }
    if *possess_blend_rem > 0.0 {
        let frac = (*possess_blend_rem / 0.9).clamp(0.0, 1.0);
        *possess_blend_rem = (*possess_blend_rem - dt.max(1.0 / 120.0)).max(0.0);
        let tau = 0.24 * frac;
        let target_core = camera_frame_to_core_pose(target_frame);
        let blended = possess_damper.step(target_core, dt.max(1.0 / 120.0), tau);
        (core_pose_to_camera_frame(blended), true)
    } else {
        possess_damper.snap(camera_frame_to_core_pose(target_frame));
        (target_frame, false)
    }
}

fn camera_frame_to_core_pose(cam: CameraFrame) -> camera::CameraPose {
    let fov_y = (2.0 * cam.tan_half_fov.max(0.05).atan()).clamp(0.2, 2.2);
    camera::CameraPose::from_eye_forward_up(
        glam::Vec3::from_array(cam.eye),
        glam::Vec3::from_array(cam.fwd),
        glam::Vec3::from_array(cam.up),
        fov_y,
        0.05,
        2000.0,
    )
}

fn core_pose_to_camera_frame(pose: camera::CameraPose) -> CameraFrame {
    CameraFrame {
        eye: pose.eye.to_array(),
        fwd: pose.forward().to_array(),
        right: pose.right().to_array(),
        up: pose.up().to_array(),
        tan_half_fov: (0.5 * pose.fov_y).tan(),
    }
}

fn emit_possess_status(bus: &AppBus, info: &PossessInfo) {
    let mount_lbl = info
        .mounts
        .get(info.mount_idx)
        .map_or("Mount", |m| m.label.as_str());
    bus.emit_render_event(RenderEvent::StatusMessage(format!(
        "Possessing {} — {}",
        info.assembly_name, mount_lbl
    )));
}

fn resize_rig(rig: &mut OptixRig, width: u32, height: u32, temporal: bool) -> Result<(), String> {
    rig.stream
        .synchronize()
        .map_err(|e| format!("pre-resize sync failed: {e}"))?;
    let n = (width as usize) * (height as usize);
    rig.color_f32 = DeviceBuffer::zeroed(&rig.stream, n)
        .map_err(|e| format!("color_f32 resize to {width}x{height} failed: {e}"))?;
    rig.albedo_f32 = DeviceBuffer::zeroed(&rig.stream, n)
        .map_err(|e| format!("albedo_f32 resize to {width}x{height} failed: {e}"))?;
    rig.normal_f32 = DeviceBuffer::zeroed(&rig.stream, n)
        .map_err(|e| format!("normal_f32 resize to {width}x{height} failed: {e}"))?;
    // Drop lazy auxiliary buffers and denoiser; they reallocate on-demand only when enabled.
    rig.diffuse_albedo_f32 = None;
    rig.spec_albedo_f32 = None;
    rig.denoised_f32 = None;
    rig.prev_denoised_f32 = None;
    rig.motion_f32 = None;
    rig.depth_f32 = None;
    rig.semantic_u32 = None;
    rig.wire_cls_u32 = None;
    rig.wire_pos_f32 = None;
    rig.overlay = None;
    rig.instance_u32 = None;
    rig.denoiser = None;
    rig.denoiser_is_temporal = temporal;
    rig.denoiser_requested_temporal = temporal;
    rig.denoiser_failed = false;
    rig.temporal_has_prev = false;
    rig.lazy_alloc_failed = false;
    rig.stream
        .synchronize()
        .map_err(|e| format!("post-resize sync failed: {e}"))
}

fn halton(mut index: u32, base: u32) -> f32 {
    let mut f = 1.0f32;
    let mut r = 0.0f32;
    let base_f = base as f32;
    while index > 0 {
        f /= base_f;
        r += f * (index % base) as f32;
        index /= base;
    }
    r
}

struct QueuedShutterSubframe {
    settings: Box<DemoSettings>,
    camera: CameraFrame,
    sim_dt: f32,
    sub_idx: u32,
    sub_count: u32,
    reset_seq: u64,
    possess_free_yaw: f32,
    possess_free_pitch: f32,
    possess_auto_level: bool,
    possess_zoom_offset: f32,
}

pub fn spawn_render_thread(
    cuda: Arc<CudaContext>,
    initial_buf_ptrs: [u64; 2],
    initial_depth_ptrs: [u64; 2],
    initial_motion_ptrs: [u64; 2],
    bus: AppBus,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("optix-render".to_string())
        .spawn(move || {
            crate::nvtx::name_current_thread(c"optix-render");
            if let Err(e) = cuda.bind_to_thread() {
                bus.emit_render_event(RenderEvent::Fatal(format!(
                    "CUDA bind_to_thread on the render thread failed: {e}"
                )));
                return;
            }
            let init_snap = bus.state.load();
            let mut last_state_rev = bus.state.revision();
            let mut last_live_gizmo_rev = bus.live_gizmo_xform.revision();
            let mut last_reset_seq = init_snap.reset_seq;
            let mut pause_fractal_spin = init_snap.pause_fractal_spin;
            let mut interacting_until = init_snap.interacting_until;
            let mut settings = init_snap.settings;
            let mut camera = init_snap.camera;
            let mut prev_camera = camera;
            // Classic instance poses of the frame `prev_camera` belongs to (GPU:D03).
            let mut prev_classic_xforms = ClassicXforms::default();
            let mut classic_motion_table = [IDENTITY_3X4; CLASSIC_MOTION_SLOTS];
            let mut possess_free_yaw = init_snap.possess_free_yaw;
            let mut possess_free_pitch = init_snap.possess_free_pitch;
            let mut possess_auto_level = init_snap.possess_auto_level;
            let mut possess_zoom_offset = init_snap.possess_zoom_offset;
            let mut flight_path_overlay = init_snap.flight_path_overlay.clone();
            let mut frustum_overlay = init_snap.frustum_overlay.clone();
            let mut possess_damper = crate::flight::CameraDamper::default();
            possess_damper.snap(camera_frame_to_core_pose(camera));
            let mut possess_blend_rem: f32 = 0.0;
            let mut last_rendered_camera = camera;
            let mut was_possessing = false;
            let compile_started = Instant::now();
            bus.publish_build_progress(Some(SceneBuildProgress::new(
                EnginePhase::CompilingOptix,
                "OptiX 9 Pipeline",
                "Compiling shaders & pipelines...",
                0,
                0,
                compile_started,
            )));
            bus.emit_render_event(RenderEvent::PhaseChanged(EnginePhase::CompilingOptix));
            let mut rig = match init_optix(&cuda, &settings, &bus) {
                Ok(rig) => rig,
                Err(e) => {
                    bus.publish_build_progress(None);
                    bus.emit_render_event(RenderEvent::Fatal(format!("OptiX init failed: {e}")));
                    return;
                }
            };
            bus.publish_build_progress(None);
            bus.emit_render_event(RenderEvent::PhaseChanged(EnginePhase::Rendering));
            for warning in rig.init_warnings.drain(..) {
                bus.emit_render_event(RenderEvent::StatusMessage(warning));
            }
            if let Some(meta) = rig.csg_host.take_loaded_metadata() {
                bus.emit_render_event(RenderEvent::SceneMetaUpdated(meta));
            }
            bus.emit_render_event(RenderEvent::SceneCacheStats(
                rig.csg_host.scene_cache_stats(),
            ));
            let mut cur_w = DEFAULT_W;
            let mut cur_h = DEFAULT_H;
            let mut cur_gen: u64 = 0;
            let mut buf_ptrs = initial_buf_ptrs;
            let mut depth_ptrs = initial_depth_ptrs;
            let mut motion_ptrs = initial_motion_ptrs;
            let mut hdr_ptrs: Option<[u64; 2]> = None;
            let mut rr_ptrs: Option<DlssRrBufferPtrs> = None;
            let mut overlay_out: Option<OverlayOutPtrs> = None;
            let mut free_bufs = VecDeque::from([0usize, 1usize]);
            let mut accum_count: u32 = 0;
            let mut frame_index: u32 = 0;
            let mut spin_angle: f32 = 0.0;
            let mut sat_angle: f32 = 0.0;
            let mut traffic_time: f32 = 0.0;
            let mut scene_anim_time: f32 = 0.0;
            let mut fast_preview_reduced = false;
            let mut last_ias_state = compute_ias_classic_state(&settings, spin_angle, sat_angle);
            let mut last_tick = Instant::now();
            let mut pending_jpeg: Option<(PathBuf, u8)> = None;
            let mut active_burst: Option<SdgBurstState> = None;
            let mut exv_session: Option<ActiveExvSession> = None;
            let mut burst_exr_scratch = SdgExrReadbackScratch::default();
            let mut last_crowd_step_ms: f32 = 0.0;
            let mut last_crowd_backend = ActiveCrowdBackend::None;
            let mut last_cuda_crowd_err: Option<String> = None;
            let mut last_traffic_step_ms: f32 = 0.0;
            let mut last_traffic_backend = ActiveTrafficBackend::None;
            let mut last_cuda_traffic_err: Option<String> = None;
            let mut last_cuda_camera_err: Option<String> = None;
            let mut ocean_params = OceanParams::default();
            let mut last_cuda_ocean_err: Option<String> = None;
            let mut asset_params = csg_scene::AssetParamMap::new();
            let mut gpu_camera_history_valid = false;
            let mut last_crowd_lod_sig = settings.crowd_lod_params().signature_key();
            let mut rec_active = false;
            let mut rec_fixed_fps: u32 = 0;
            let mut rec_shutter_subframes: u32 = 1;
            let mut shutter_queue: VecDeque<QueuedShutterSubframe> = VecDeque::with_capacity(8);
            let mut cmd_scratch: Vec<appbus::BoxedEvent> = Vec::with_capacity(32);
            // Set by hard cuts (scene switch, explicit reset, possess, Smart View); kept across
            // skipped iterations until the next denoised frame drops the temporal history.
            let mut temporal_history_cut = false;
            let mut prev_will_run_bloom = false;
            // Overlay providers and their primitive list live on the render thread and are
            // reused every frame (`overlay.rs`).
            let mut overlay_list = crate::overlay::OverlayList::default();
            let mut contour_provider = crate::overlay::ContourProvider::default();
            let mut axes_provider = crate::overlay::AxesProvider;
            // GPU picking and the viewport selection it drives (`pick.rs`).
            let mut pick = crate::pick::PickState::default();
            let mut pick_rig: Option<PickRig> = None;
            let mut selection = crate::pick::Selection::default();
            // Intersection counters (`is_counters.rs`): device rig and the counts consumed this
            // frame (sent once with the next `FrameReady`).
            let mut is_rig: Option<IsCounterRig> = None;
            let mut fresh_is_counts: Option<crate::is_counters::IsCounts> = None;
            let mut overlay_status: Option<String> = None;
            // A camera / scene cut since the last overlay frame: its coverage history is stale.
            let mut overlay_history_cut = false;
            let mut last_csg_sync_err: Option<String> = None;

            let mut perf_log = match crate::perf_log::PerfLog::from_env() {
                Ok(log) => log,
                Err(e) => {
                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                        "Perf log disabled: {e}"
                    )));
                    None
                }
            };
            // PFM written with the frame that completes the perf log (`StartPerfLog::image`).
            let mut perf_image: Option<PathBuf> = None;
            // Per-frame PNG sequence of the displayed image (`StartPerfLog::png_dir`); the byte
            // buffer is reused across frames.
            let mut perf_png: Option<(PathBuf, u32)> = None;
            let mut perf_png_buf: Vec<u8> = Vec::new();

            // Unrecoverable errors emit `RenderEvent::Fatal` once and `break 'render`, so the
            // thread ends and drops `rig` in its normal order.
            'render: loop {
                let mut should_exit = false;
                let mut pending_poke: Option<([f32; 3], [f32; 3], f32, bool)> = None;
                bus.poll_render_controls(&mut cmd_scratch);
                for boxed in &cmd_scratch {
                    let Some(cmd) = downcast_event::<RenderControl>(boxed) else {
                        continue;
                    };
                    match cmd {
                        RenderControl::Resize {
                            width,
                            height,
                            buf_ptrs: new_ptrs,
                            depth_ptrs: new_depth_ptrs,
                            motion_ptrs: new_motion_ptrs,
                            hdr_ptrs: new_hdr_ptrs,
                            rr_ptrs: new_rr_ptrs,
                            overlay_out: new_overlay_out,
                            gen_id,
                        } => {
                            if *width != cur_w || *height != cur_h {
                                if let Err(e) =
                                    resize_rig(&mut rig, *width, *height, settings.temporal_denoise)
                                {
                                    bus.emit_render_event(RenderEvent::Fatal(e));
                                    break 'render;
                                }
                                cur_w = *width;
                                cur_h = *height;
                                if active_burst.take().is_some() {
                                    bus.emit_render_event(RenderEvent::StatusMessage(
                                        "SDG Burst cancelled (viewport resized)".to_string(),
                                    ));
                                }
                                finish_exv_session(
                                    &mut exv_session,
                                    &bus,
                                    Some("viewport resized"),
                                );
                            }
                            buf_ptrs = *new_ptrs;
                            depth_ptrs = *new_depth_ptrs;
                            motion_ptrs = *new_motion_ptrs;
                            hdr_ptrs = *new_hdr_ptrs;
                            rr_ptrs = *new_rr_ptrs;
                            overlay_out = *new_overlay_out;
                            cur_gen = *gen_id;
                            free_bufs.clear();
                            free_bufs.push_back(0);
                            free_bufs.push_back(1);
                            shutter_queue.clear();
                            accum_count = 0;
                            fast_preview_reduced = false;
                        }
                        RenderControl::ReturnBuffer { buf_idx, gen_id } => {
                            if *gen_id == cur_gen && !free_bufs.contains(buf_idx) {
                                free_bufs.push_back(*buf_idx);
                            }
                        }
                        RenderControl::SaveJpeg { path, quality } => {
                            pending_jpeg = Some((path.clone(), *quality));
                            accum_count = clamp_accum_for_jpeg(accum_count, settings.max_accum);
                        }
                        RenderControl::ExportSdgJson { path, occluder } => {
                            let sdg_cam = CsgGpuHost::build_sdg_camera(
                                &last_rendered_camera,
                                settings.camera_projection,
                                cur_w,
                                cur_h,
                            );
                            match export_sdg_json_with_backend(
                                &mut rig,
                                path,
                                sdg_cam,
                                frame_index,
                                traffic_time,
                                *occluder,
                                &FractalLaunch::from_settings(&settings),
                            ) {
                                Ok(outcome) => {
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "Saved SDG JSON ({} actors, {}) -> {}",
                                        outcome.actors,
                                        outcome.occluder_label(),
                                        path.display()
                                    )));
                                }
                                Err(e) => {
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "SDG JSON export failed: {e}"
                                    )));
                                }
                            }
                        }
                        RenderControl::StartSdgBurst {
                            dir,
                            frames,
                            occluder,
                        } => {
                            if settings.csg_mode == 0 {
                                bus.emit_render_event(RenderEvent::StatusMessage(
                                    "Load a CSG scene before exporting an SDG Burst".to_string(),
                                ));
                            } else {
                                let total_frames = (*frames).clamp(1, 240);
                                let target_accum = settings.max_accum.clamp(4, 16);
                                active_burst = Some(SdgBurstState {
                                    dir: dir.clone(),
                                    total_frames,
                                    current_frame: 0,
                                    target_accum,
                                    occluder: *occluder,
                                    last_active_occluder: ActiveSdgOccluder::Cpu,
                                    stepped_current_frame: false,
                                    entries: Vec::with_capacity(total_frames as usize),
                                });
                                accum_count = 0;
                                fast_preview_reduced = false;
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "Starting SDG Burst ({total_frames}f @ {target_accum}x{} spp) -> {}",
                                    settings.spp.max(1),
                                    dir.display()
                                )));
                            }
                        }
                        RenderControl::CancelSdgBurst => {
                            let msg = match active_burst.take() {
                                Some(burst) => format!(
                                    "SDG Burst cancelled after {}/{} frames (no manifest written) -> {}",
                                    burst.current_frame,
                                    burst.total_frames,
                                    burst.dir.display()
                                ),
                                None => "No SDG Burst is running".to_string(),
                            };
                            bus.emit_render_event(RenderEvent::StatusMessage(msg));
                        }
                        RenderControl::StartExvRecord {
                            path,
                            profile,
                            routing,
                            fps,
                            occluder,
                        } => {
                            finish_exv_session(
                                &mut exv_session,
                                &bus,
                                Some("restarting EXV recording"),
                            );
                            let routing = routing.sanitized();
                            let eff_fps = (*fps).max(1);
                            let hybrid_video = if profile.is_hybrid() {
                                let tmp_mp4 = hybrid_temp_mp4_path(path);
                                match VideoRecorder::start_with_format(
                                    &cuda,
                                    cur_w,
                                    cur_h,
                                    eff_fps,
                                    VideoProfile::Hdr10Pq,
                                    SourcePixelFormat::LinearRgbaF32,
                                    &tmp_mp4,
                                ) {
                                    Ok(recorder) => Some(ActiveHybridVideo {
                                        recorder,
                                        tmp_mp4_path: tmp_mp4,
                                    }),
                                    Err(e) => {
                                        remove_temp_mp4_if_exists(&tmp_mp4);
                                        bus.emit_render_event(RenderEvent::ExvRecordState(
                                            ExvRecordTelemetry::default(),
                                        ));
                                        bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                            "EXV Hybrid unavailable (requires NVENC): {e}"
                                        )));
                                        continue;
                                    }
                                }
                            } else {
                                None
                            };
                            let show_classic = settings.csg_mode == 0 || settings.csg_show_fractal;
                            let scene_id = {
                                let id = rig.csg_host.active_scene_id();
                                if id.is_empty() {
                                    "classic".to_string()
                                } else {
                                    id
                                }
                            };
                            let mut exv_start_settings = settings;
                            exv_start_settings.exv_routing = routing;
                            let want_exv_denoise = routing.beauty_source.is_denoised()
                                && should_run_optix_denoiser_for_frame(
                                    &exv_start_settings,
                                    rr_ptrs.is_some(),
                                    true,
                                );
                            if want_exv_denoise {
                                ensure_optix_denoiser(
                                    &mut rig,
                                    &bus,
                                    cur_w,
                                    cur_h,
                                    settings.temporal_denoise,
                                );
                            }
                            let beauty_denoised = want_exv_denoise && !rig.denoiser_failed;
                            let instance_manifest = if routing.needs_instance_gpu() {
                                build_csg_instance_manifest(&rig, show_classic)
                            } else {
                                Vec::new()
                            };
                            let clip_meta = ExvClipMetadata {
                                fps: (eff_fps, 1),
                                scene_id,
                                projection: settings.camera_projection.label().to_string(),
                                profile: *profile,
                                routing,
                                beauty_denoised,
                                instance_manifest,
                            };
                            match build_exv_meta(cur_w, cur_h, &clip_meta).and_then(|meta| {
                                ExvRecorder::start_with_routing(
                                    path.clone(),
                                    cur_w,
                                    cur_h,
                                    *profile,
                                    routing,
                                    meta,
                                )
                            }) {
                                Ok(recorder) => {
                                    let sess = ActiveExvSession {
                                        recorder,
                                        hybrid_video,
                                        routing,
                                        occluder: *occluder,
                                        fps: eff_fps,
                                        last_frame_at: None,
                                        sdg_fallback_reported: false,
                                        beauty_denoised,
                                    };
                                    let st = exv_telemetry_from(Some(&sess));
                                    exv_session = Some(sess);
                                    bus.emit_render_event(RenderEvent::ExvRecordState(st));
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "Recording EXV ({}, {} {}ch) -> {}",
                                        profile.label(),
                                        routing.preset().label(),
                                        routing.channel_count(),
                                        path.display()
                                    )));
                                }
                                Err(e) => {
                                    if let Some(hv) = hybrid_video {
                                        drop(hv.recorder);
                                        remove_temp_mp4_if_exists(&hv.tmp_mp4_path);
                                    }
                                    bus.emit_render_event(RenderEvent::ExvRecordState(
                                        ExvRecordTelemetry::default(),
                                    ));
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "EXV record start failed: {e}"
                                    )));
                                }
                            }
                        }
                        RenderControl::StopExvRecord => {
                            if exv_session.is_some() {
                                finish_exv_session(&mut exv_session, &bus, None);
                            } else {
                                bus.emit_render_event(RenderEvent::ExvRecordState(
                                    ExvRecordTelemetry::default(),
                                ));
                            }
                        }
                        RenderControl::PokeCrowd {
                            origin,
                            forward,
                            impulse,
                            all,
                        } => {
                            // Defer execution until right after `take_render_state()` so `settings`
                            // (`csg_freeze_pose`, `csg_traffic_speed`) reflect this frame cleanly.
                            pending_poke = Some((*origin, *forward, *impulse, *all));
                        }
                        RenderControl::SpawnCrowdStress {
                            target_count,
                            origin,
                        } => {
                            if let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true) {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "CUDA crowd sync before stress spawn failed: {e}"
                                )));
                            }
                            match rig.csg_host.spawn_crowd_stress(
                                &rig._optix_ctx,
                                &rig.stream,
                                &mut rig._scratch,
                                *target_count,
                                *origin,
                            ) {
                                Ok(added) => {
                                    if let Some(Ok(cc)) = rig.cuda_crowd.as_mut() {
                                        cc.mark_scene_dirty();
                                    }
                                    accum_count = 0;
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "Crowd stress grid: +{added} actors (total {})",
                                        rig.csg_host.crowd_actor_count()
                                    )));
                                }
                                Err(e) => {
                                    bus.emit_render_event(RenderEvent::StatusMessage(e));
                                }
                            }
                        }
                        RenderControl::SetRecording {
                            active,
                            fixed_fps,
                            shutter_subframes,
                        } => {
                            rec_active = *active;
                            rec_fixed_fps = *fixed_fps;
                            rec_shutter_subframes = if *active && *fixed_fps > 0 {
                                (*shutter_subframes).max(1)
                            } else {
                                1
                            };
                            if !*active || rec_shutter_subframes <= 1 {
                                shutter_queue.clear();
                            }
                        }
                        RenderControl::RenderShutterSubframe {
                            settings: s,
                            camera: c,
                            sim_dt,
                            sub_idx,
                            sub_count,
                            reset_seq,
                            possess_free_yaw: p_yaw,
                            possess_free_pitch: p_pitch,
                            possess_auto_level: p_auto,
                            possess_zoom_offset: p_zoom,
                        } => {
                            shutter_queue.push_back(QueuedShutterSubframe {
                                settings: s.clone(),
                                camera: *c,
                                sim_dt: *sim_dt,
                                sub_idx: *sub_idx,
                                sub_count: (*sub_count).max(1),
                                reset_seq: *reset_seq,
                                possess_free_yaw: *p_yaw,
                                possess_free_pitch: *p_pitch,
                                possess_auto_level: *p_auto,
                                possess_zoom_offset: *p_zoom,
                            });
                        }
                        RenderControl::Pick(req) => pick.request(*req),
                        RenderControl::SetOceanParams(p) => {
                            let sanitized = p.sanitized();
                            if sanitized != ocean_params {
                                if sanitized.mode != ocean_params.mode {
                                    temporal_history_cut = true;
                                }
                                ocean_params = sanitized;
                                accum_count = 0;
                            }
                        }
                        RenderControl::SetAssetParams(p) => {
                            if *p != asset_params {
                                asset_params = p.clone();
                                accum_count = 0;
                                temporal_history_cut = true;
                            }
                        }
                        RenderControl::ClearSceneCache => {
                            let stats = rig.csg_host.clear_scene_cache();
                            bus.emit_render_event(RenderEvent::SceneCacheStats(stats));
                            bus.emit_render_event(RenderEvent::StatusMessage(
                                "Cleared compiled CSG scene disk & memory cache".to_string(),
                            ));
                        }
                        RenderControl::PossessNextVehicle => {
                            if let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true) {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "CUDA crowd sync before possess failed: {e}"
                                )));
                            }
                            if let Err(e) = sync_cuda_traffic_to_cpu(&mut rig) {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "CUDA traffic sync before possess failed: {e}"
                                )));
                            }
                            match rig.csg_host.possess_next_vehicle() {
                                Ok(info) => {
                                    possess_damper.snap(camera_frame_to_core_pose(last_rendered_camera));
                                    possess_blend_rem = 0.9;
                                    accum_count = 0;
                                    temporal_history_cut = true;
                                    emit_possess_status(&bus, &info);
                                    bus.emit_render_event(RenderEvent::PossessChanged(Some(info)));
                                }
                                Err(e) => {
                                    bus.emit_render_event(RenderEvent::StatusMessage(e));
                                }
                            }
                        }
                        RenderControl::SetPossessMount { mount_idx } => {
                            if let Some(info) = rig.csg_host.set_possess_mount(*mount_idx) {
                                possess_damper.snap(camera_frame_to_core_pose(last_rendered_camera));
                                possess_blend_rem = 0.6;
                                accum_count = 0;
                                temporal_history_cut = true;
                                emit_possess_status(&bus, &info);
                                bus.emit_render_event(RenderEvent::PossessChanged(Some(info)));
                            }
                        }
                        RenderControl::EjectPossess => {
                            if rig.csg_host.eject_possess() {
                                possess_blend_rem = 0.0;
                                accum_count = 0;
                                temporal_history_cut = true;
                                bus.emit_render_event(RenderEvent::PossessChanged(None));
                                bus.emit_render_event(RenderEvent::StatusMessage(
                                    "Ejected to free camera".to_string(),
                                ));
                            }
                        }
                        RenderControl::RunSmartView { seed, backend } => {
                            let t0 = Instant::now();
                            let candidates_opt = rig
                                .csg_host
                                .world_and_hints()
                                .map(|(_, hints)| SmartViewSelector::generate_candidates(hints, *seed, 64));
                            match candidates_opt {
                                None => {
                                    bus.emit_render_event(RenderEvent::StatusMessage(
                                        "Load a CSG scene before running Smart View".to_string(),
                                    ));
                                }
                                Some(candidates) if candidates.is_empty() => {
                                    bus.emit_render_event(RenderEvent::StatusMessage(
                                        "Smart View generated zero candidates".to_string(),
                                    ));
                                }
                                Some(candidates) => {
                                    match score_views_on_rig(&mut rig, *backend, &candidates, 16, 12) {
                                        Ok(scores) => {
                                            if let Some((best_idx, best_score)) = scores
                                                .iter()
                                                .enumerate()
                                                .max_by(|(_, a), (_, b)| {
                                                    a.composite.total_cmp(&b.composite)
                                                })
                                            {
                                                let winner = candidates[best_idx];
                                                let elapsed_ms =
                                                    t0.elapsed().as_secs_f32() * 1000.0;
                                                if rig.csg_host.eject_possess() {
                                                    bus.emit_render_event(
                                                        RenderEvent::PossessChanged(None),
                                                    );
                                                }
                                                let res = SmartViewResult {
                                                    eye: [winner.eye.x, winner.eye.y, winner.eye.z],
                                                    forward: [
                                                        winner.forward.x,
                                                        winner.forward.y,
                                                        winner.forward.z,
                                                    ],
                                                    up: [winner.up.x, winner.up.y, winner.up.z],
                                                    vfov_deg: winner.vfov_deg,
                                                    score: *best_score,
                                                    elapsed_ms,
                                                    candidates_evaluated: candidates.len(),
                                                };
                                                bus.emit_render_event(RenderEvent::StatusMessage(
                                                    format!(
                                                        "Smart View ({}): {:.2} score ({} views in {:.1} ms)",
                                                        best_score.backend.label(),
                                                        best_score.composite,
                                                        candidates.len(),
                                                        elapsed_ms
                                                    ),
                                                ));
                                                bus.emit_render_event(RenderEvent::SmartViewReady(
                                                    res,
                                                ));
                                                accum_count = 0;
                                                temporal_history_cut = true;
                                            }
                                        }
                                        Err(e) => {
                                            bus.emit_render_event(RenderEvent::StatusMessage(
                                                format!("Smart View failed: {e}"),
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                        RenderControl::StartPerfLog {
                            path,
                            frames,
                            warmup,
                            image,
                            png_dir,
                        } => {
                            perf_png = png_dir.clone().map(|d| (d, 0));
                            perf_log = Some(crate::perf_log::PerfLog::new(
                                path.clone(),
                                *frames,
                                *warmup,
                            ));
                            perf_image.clone_from(image);
                            // Same sample sequence in every run of the same camera sequence.
                            frame_index = 0;
                        }
                        RenderControl::ReloadShader => {
                            let reload_started = Instant::now();
                            bus.publish_build_progress(Some(SceneBuildProgress::new(
                                EnginePhase::CompilingOptix,
                                "OptiX 9 Pipeline",
                                "Hot-reloading raytracer.cu...",
                                0,
                                0,
                                reload_started,
                            )));
                            bus.emit_render_event(RenderEvent::PhaseChanged(
                                EnginePhase::CompilingOptix,
                            ));
                            let disk_path = PathBuf::from(RAYTRACER_CU_PATH);
                            let sdf_path = PathBuf::from(CSG_SDF_CU_PATH);
                            let res = std::fs::read_to_string(&disk_path)
                                .map_err(|e| format!("Read {}: {e}", disk_path.display()))
                                .and_then(|rt_src| {
                                    let sdf_src = std::fs::read_to_string(&sdf_path).map_err(
                                        |e| format!("Read {}: {e}", sdf_path.display()),
                                    )?;
                                    raytracer_pipeline_from_source(
                                        &rt_src,
                                        &sdf_src,
                                        &rig._optix_ctx,
                                        &rig.stream,
                                    )
                                });
                            match res {
                                Ok((pipeline, sbt, probe_sbt, sdg_sbt, sun_bake_sbt, _stack_needs)) => {
                                    if let Err(sync_err) = rig.stream.synchronize() {
                                        bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                            "Hot-reload stream sync failed: {sync_err}"
                                        )));
                                    }
                                    rig.pipeline = pipeline;
                                    rig.sbt = sbt;
                                    rig.probe_sbt = probe_sbt;
                                    rig.sdg_sbt = sdg_sbt;
                                    rig.sun_bake_sbt = sun_bake_sbt;
                                    if let Some(ref mut rc) = rig.ray_cache
                                        && let Err(e) = rc.reset_radiance(&rig.stream)
                                    {
                                        bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                            "GPU ray cache reset on shader reload failed: {e}"
                                        )));
                                    }
                                    accum_count = 0;
                                    fast_preview_reduced = false;
                                    bus.emit_render_event(RenderEvent::StatusMessage(
                                        "Shader hot-reloaded".to_string(),
                                    ));
                                }
                                Err(e) => {
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "Hot-reload failed: {e}"
                                    )));
                                }
                            }
                            bus.publish_build_progress(None);
                            bus.emit_render_event(RenderEvent::PhaseChanged(EnginePhase::Rendering));
                        }
                        RenderControl::CommitObjectTransform {
                            edit_gen,
                            key,
                            cancelled,
                            target_mat,
                        } => {
                            match rig.csg_host.apply_gizmo_transform(
                                &rig.stream,
                                *key,
                                *edit_gen,
                                *target_mat,
                                true,
                                *cancelled,
                            ) {
                                Ok(updated_target) => {
                                    accum_count = 0;
                                    temporal_history_cut = true;
                                    if let Some(target_snap) = updated_target {
                                        bus.emit_render_event(RenderEvent::SelectionChanged(
                                            Box::new(crate::pick::SelectionInfo {
                                                keys: selection.keys().to_vec(),
                                                active: None,
                                                gizmo_target: Some(target_snap),
                                            }),
                                        ));
                                    }
                                }
                                Err(e) => {
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "Object transform commit failed: {e}"
                                    )));
                                }
                            }
                        }
                        RenderControl::ResetSelectedTransform { key } => {
                            if let Some(target_snap) = rig.csg_host.reset_gizmo_transforms(Some(*key)) {
                                accum_count = 0;
                                temporal_history_cut = true;
                                bus.emit_render_event(RenderEvent::SelectionChanged(Box::new(
                                    crate::pick::SelectionInfo {
                                        keys: selection.keys().to_vec(),
                                        active: None,
                                        gizmo_target: Some(target_snap),
                                    },
                                )));
                                bus.emit_render_event(RenderEvent::StatusMessage(
                                    "Reset selected object transform".to_string(),
                                ));
                            }
                        }
                        RenderControl::ResetAllSceneTransforms => {
                            let _ = rig.csg_host.reset_gizmo_transforms(None);
                            accum_count = 0;
                            temporal_history_cut = true;
                            if let Some(&active_key) = selection.keys().last()
                                && let Some(target_snap) =
                                    rig.csg_host.snapshot_gizmo_target(active_key)
                            {
                                bus.emit_render_event(RenderEvent::SelectionChanged(Box::new(
                                    crate::pick::SelectionInfo {
                                        keys: selection.keys().to_vec(),
                                        active: None,
                                        gizmo_target: Some(target_snap),
                                    },
                                )));
                            }
                            bus.emit_render_event(RenderEvent::StatusMessage(
                                "Reset all scene object transforms".to_string(),
                            ));
                        }
                        RenderControl::Shutdown => {
                            should_exit = true;
                            break;
                        }
                    }
                }
                if should_exit {
                    break;
                }

                // Consume latest coalesced UI state snapshot (zero stale-frame queue buildup).
                let cur_state_rev = bus.state.revision();
                if cur_state_rev != last_state_rev {
                    let snap = bus.state.load();
                    last_state_rev = cur_state_rev;
                    let s = snap.settings;
                    let c = snap.camera;
                    let reset_accum = snap.reset_seq != last_reset_seq;
                    last_reset_seq = snap.reset_seq;
                    temporal_history_cut |= reset_accum;

                    let mut tmp = s;
                    tmp.exposure = settings.exposure;
                    tmp.split_on = settings.split_on;
                    tmp.split_x = settings.split_x;
                    tmp.right_is_aov = settings.right_is_aov;
                    tmp.bloom_on = settings.bloom_on;
                    tmp.bloom_threshold = settings.bloom_threshold;
                    tmp.bloom_intensity = settings.bloom_intensity;
                    tmp.bloom_blades = settings.bloom_blades;
                    tmp.dlss_sharpness = settings.dlss_sharpness;
                    tmp.hdr_display = settings.hdr_display;
                    tmp.record_video_mode = settings.record_video_mode;
                    tmp.exv_profile = settings.exv_profile;
                    tmp.exv_routing = settings.exv_routing;
                    tmp.record_fixed_fps = settings.record_fixed_fps;
                    tmp.capture_source = settings.capture_source;
                    tmp.cam_smooth_tau = settings.cam_smooth_tau;
                    tmp.time_scale = settings.time_scale;
                    tmp.record_shutter_subframes = settings.record_shutter_subframes;
                    tmp.probe_backend = settings.probe_backend;
                    tmp.crowd_backend = settings.crowd_backend;
                    tmp.sdg_occluder_backend = settings.sdg_occluder_backend;
                    tmp.poke_impulse = settings.poke_impulse;
                    tmp.sdg_burst_frames = settings.sdg_burst_frames;
                    // Overlays are drawn after the tonemap every frame; they never invalidate the
                    // accumulated image.
                    tmp.overlay = settings.overlay;
                    tmp.wire_line_px = settings.wire_line_px;
                    tmp.capture_active = settings.capture_active;
                    tmp.is_counters = settings.is_counters;
                    if s.aov_mode < 3 && settings.aov_mode < 3 {
                        tmp.aov_mode = settings.aov_mode;
                    }
                    let only_non_accum = tmp == settings && c == camera;
                    let possess_look_changed = rig.csg_host.is_possessing()
                        && (snap.possess_free_yaw.to_bits() != possess_free_yaw.to_bits()
                            || snap.possess_free_pitch.to_bits() != possess_free_pitch.to_bits()
                            || snap.possess_zoom_offset.to_bits() != possess_zoom_offset.to_bits()
                            || snap.possess_auto_level != possess_auto_level);
                    if reset_accum
                        || possess_look_changed
                        || (!only_non_accum && (s != settings || c != camera))
                    {
                        accum_count = 0;
                        interacting_until = snap.interacting_until;
                    }
                    settings = s;
                    camera = c;
                    possess_free_yaw = snap.possess_free_yaw;
                    possess_free_pitch = snap.possess_free_pitch;
                    possess_auto_level = snap.possess_auto_level;
                    possess_zoom_offset = snap.possess_zoom_offset;
                    flight_path_overlay = snap.flight_path_overlay.clone();
                    frustum_overlay = snap.frustum_overlay.clone();
                    pause_fractal_spin = snap.pause_fractal_spin;
                }

                // Consume latest coalesced live 3D gizmo transform during CSG object drag.
                let cur_live_gizmo_rev = bus.live_gizmo_xform.revision();
                if cur_live_gizmo_rev != last_live_gizmo_rev {
                    last_live_gizmo_rev = cur_live_gizmo_rev;
                    if let Some(live) = *bus.load_live_gizmo_xform() {
                        match rig.csg_host.apply_gizmo_transform(
                            &rig.stream,
                            live.key,
                            live.edit_gen,
                            live.target_mat,
                            false,
                            false,
                        ) {
                            Ok(_) => {
                                accum_count = 0;
                                interacting_until =
                                    Some(Instant::now() + Duration::from_millis(180));
                            }
                            Err(e) => {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "Live object transform failed: {e}"
                                )));
                            }
                        }
                    }
                }

                if let Some((origin, forward, impulse, all)) = pending_poke {
                    if settings.csg_freeze_pose {
                        bus.emit_render_event(RenderEvent::StatusMessage(
                            "Crowd pose is frozen — unfreeze Pose to poke actors".to_string(),
                        ));
                    } else if settings.csg_traffic_speed <= 0.001 {
                        bus.emit_render_event(RenderEvent::StatusMessage(
                            "Simulation speed is 0 — increase Traffic Spd to poke actors"
                                .to_string(),
                        ));
                    } else {
                        if let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true) {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "CUDA crowd sync before poke failed: {e}"
                            )));
                        }
                        match rig.csg_host.poke_crowd(origin, forward, impulse, all) {
                            Ok(msg) => {
                                if let Some(Ok(cc)) = rig.cuda_crowd.as_mut() {
                                    cc.mark_intents_dirty();
                                }
                                accum_count = 0;
                                bus.emit_render_event(RenderEvent::StatusMessage(msg));
                            }
                            Err(e) => {
                                bus.emit_render_event(RenderEvent::StatusMessage(e));
                            }
                        }
                    }
                }

                // Intersection counters of the previous counted launch (non-blocking event query).
                if let Some(c) = is_rig.as_mut().filter(|c| c.in_flight) {
                    match c.poll() {
                        Ok(Some(counts)) => fresh_is_counts = Some(counts),
                        Ok(None) => {}
                        Err(e) => {
                            is_rig = None;
                            bus.emit_render_event(RenderEvent::StatusMessage(format!("IS counter readback failed: {e}")));
                        }
                    }
                }

                // GPU pick record of the previous launch (non-blocking event query; the end-of-frame
                // fence has normally completed it already).
                if pick.in_flight()
                    && let Some(pr) = pick_rig.as_mut()
                {
                    match pr.poll() {
                        Ok(None) => {}
                        Ok(Some(record)) => match pick.consume(record) {
                            Some(crate::pick::PickOutcome::Ready(req, rec)) => {
                                let (resolved, gizmo_target) = if rec.is_hit() {
                                    if rec.is_csg() {
                                        match rig.csg_host.resolve_picked_csg_with_gizmo(
                                            rec.packed_slot,
                                            rec.part_id,
                                            rec.world_pos,
                                        ) {
                                            Some((picked, snap)) => (Some(picked), Some(snap)),
                                            None => (Some(rig.csg_host.describe_pick(&rec)), None),
                                        }
                                    } else {
                                        let picked = rig.csg_host.describe_pick(&rec);
                                        let snap = if crate::gizmo_host::is_classic_fractal_key(
                                            rec.inst_id,
                                        ) {
                                            let gt = crate::gizmo_host::fractal_trs_to_gizmo(
                                                settings.fractal_translate,
                                                [settings.rot_x, settings.rot_y, settings.rot_z],
                                                spin_angle.to_degrees(),
                                                settings.obj_scale,
                                            );
                                            Some(crate::gizmo_host::GizmoTargetSnapshot {
                                                key: crate::gizmo_host::CLASSIC_FRACTAL_KEY,
                                                label: picked.name.clone(),
                                                is_classic_fractal: true,
                                                transformability:
                                                    crate::gizmo_host::Transformability::Editable,
                                                translate: gt.translation.to_array(),
                                                rotation: gt.rotation.to_array(),
                                                scale: gt.scale.to_array(),
                                                edit_gen: 0,
                                            })
                                        } else {
                                            None
                                        };
                                        (Some(picked), snap)
                                    }
                                } else {
                                    (None, None)
                                };
                                match req.action {
                                    crate::pick::PickAction::Select { add } => {
                                        let hit_key = resolved.as_ref().map(|obj| obj.key);
                                        let changed = selection.click(hit_key, add);
                                        if changed || resolved.is_some() {
                                            let active_gizmo = if selection.keys().is_empty() {
                                                None
                                            } else {
                                                gizmo_target
                                            };
                                            bus.emit_render_event(RenderEvent::SelectionChanged(
                                                Box::new(crate::pick::SelectionInfo {
                                                    keys: selection.keys().to_vec(),
                                                    active: resolved,
                                                    gizmo_target: active_gizmo,
                                                }),
                                            ));
                                        }
                                    }
                                    crate::pick::PickAction::Possess if rec.is_hit() && rec.is_csg() => {
                                        // The possession pose follows the CPU crowd/traffic state until GPU compose takes over.
                                        if let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true) {
                                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                                "CUDA crowd sync before possess failed: {e}"
                                            )));
                                        }
                                        if let Err(e) = sync_cuda_traffic_to_cpu(&mut rig) {
                                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                                "CUDA traffic sync before possess failed: {e}"
                                            )));
                                        }
                                        match rig.csg_host.possess_pick(rec.inst_id, rec.world_pos) {
                                            Ok(info) => {
                                                possess_damper
                                                    .snap(camera_frame_to_core_pose(last_rendered_camera));
                                                possess_blend_rem = 0.9;
                                                accum_count = 0;
                                                temporal_history_cut = true;
                                                emit_possess_status(&bus, &info);
                                                bus.emit_render_event(RenderEvent::PossessChanged(Some(info)));
                                                let sel_key = resolved
                                                    .as_ref()
                                                    .map_or(rec.inst_id, |obj| obj.key);
                                                selection.select_only(sel_key);
                                                bus.emit_render_event(RenderEvent::SelectionChanged(
                                                    Box::new(crate::pick::SelectionInfo {
                                                        keys: selection.keys().to_vec(),
                                                        active: resolved,
                                                        gizmo_target,
                                                    }),
                                                ));
                                            }
                                            Err(e) => bus.emit_render_event(RenderEvent::StatusMessage(e)),
                                        }
                                    }
                                    crate::pick::PickAction::Possess => {
                                        bus.emit_render_event(RenderEvent::StatusMessage(
                                            "No possessable object under the cursor".to_string(),
                                        ));
                                    }
                                }
                            }
                            Some(crate::pick::PickOutcome::Lost(_)) => {
                                bus.emit_render_event(RenderEvent::StatusMessage(
                                    "Pick dropped: the launch wrote no pick record".to_string(),
                                ));
                            }
                            None => {}
                        },
                        Err(e) => {
                            pick.reset();
                            bus.emit_render_event(RenderEvent::StatusMessage(format!("Pick readback failed: {e}")));
                        }
                    }
                }

                // Strict 1-to-1 deterministic lockstep for ANY Smooth 60 FPS recording
                // (`rec_shutter_subframes >= 1`): render thread advances traffic, crowd, and
                // encodes exactly one frame per `RenderShutterSubframe` batch from UI.
                let in_shutter_mode = rec_active && rec_fixed_fps > 0 && rec_shutter_subframes >= 1;
                let burst_active = active_burst.is_some();
                let exv_active = exv_session.is_some();
                let any_rec_active = rec_active || exv_active;
                let now_preview = Instant::now();
                let fast_preview = !any_rec_active
                    && !in_shutter_mode
                    && !burst_active
                    && interacting_until.is_some_and(|until| now_preview < until);
                if !fast_preview && fast_preview_reduced {
                    // Interaction settle window expired — restart clean full-quality accumulation.
                    accum_count = 0;
                    fast_preview_reduced = false;
                }

                let shutter_waiting = in_shutter_mode
                    && (shutter_queue.is_empty()
                        || (shutter_queue
                            .front()
                            .is_some_and(|q| q.sub_idx + 1 >= q.sub_count)
                            && free_bufs.is_empty()));

                let (spin_now, orbit_now) = classic_animation(&settings, burst_active);
                let csg_traffic_moving = !settings.csg_freeze_pose
                    && rig.csg_host.has_traffic()
                    && settings.csg_traffic_on
                    && settings.csg_traffic_speed > 0.001;
                let csg_crowd_moving = !settings.csg_freeze_pose
                    && rig.csg_host.has_crowd()
                    && settings.csg_traffic_speed > 0.001;
                let csg_dynamic_moving = csg_traffic_moving || csg_crowd_moving;
                let converged = !in_shutter_mode
                    && !burst_active
                    && !spin_now
                    && !orbit_now
                    && !csg_dynamic_moving
                    && possess_blend_rem <= 0.0
                    && !any_rec_active
                    && pending_jpeg.is_none()
                    && !rig.csg_host.has_pending_metadata()
                    && pick.is_idle()
                    && settings.max_accum > 0
                    && accum_count >= settings.max_accum;

                if shutter_waiting || converged || (!in_shutter_mode && free_bufs.is_empty()) {
                    if let Some(until) = interacting_until.filter(|_| fast_preview && !shutter_waiting)
                    {
                        let rem = until
                            .saturating_duration_since(now_preview)
                            .max(Duration::from_millis(1));
                        bus.render_wake.wait_timeout(rem);
                    } else {
                        bus.render_wake.wait();
                    }
                    continue;
                }
                let frame_start = Instant::now();

                let (shutter_sub_idx, publish_frame, dt) = if in_shutter_mode {
                    let Some(q) = shutter_queue.pop_front() else {
                        continue;
                    };
                    settings = *q.settings;
                    camera = q.camera;
                    possess_free_yaw = q.possess_free_yaw;
                    possess_free_pitch = q.possess_free_pitch;
                    possess_auto_level = q.possess_auto_level;
                    possess_zoom_offset = q.possess_zoom_offset;
                    let reset_now = q.reset_seq != last_reset_seq;
                    last_reset_seq = q.reset_seq;
                    if q.sub_idx == 0 || reset_now {
                        accum_count = 0;
                    }
                    last_tick = Instant::now();
                    (
                        Some(q.sub_idx),
                        q.sub_idx + 1 >= q.sub_count,
                        q.sim_dt.max(0.0),
                    )
                } else {
                    let now = Instant::now();
                    let base_dt = if rec_active && rec_fixed_fps > 0 {
                        1.0 / rec_fixed_fps as f32
                    } else {
                        now.duration_since(last_tick).as_secs_f32().min(0.1)
                    };
                    last_tick = now;
                    let scale = settings.clamped_time_scale();
                    (None, true, base_dt * scale)
                };

                let buf_idx = if publish_frame {
                    let Some(idx) = free_bufs.pop_front() else {
                        continue;
                    };
                    idx
                } else {
                    0
                };

                let preserve_shutter_accum = shutter_sub_idx.is_some_and(|idx| idx > 0);
                let show_classic = settings.csg_mode == 0 || settings.csg_show_fractal;
                let csg_traffic_moving = !settings.csg_freeze_pose
                    && rig.csg_host.has_traffic()
                    && settings.csg_traffic_on
                    && settings.csg_traffic_speed > 0.001;
                let csg_crowd_moving = !settings.csg_freeze_pose
                    && rig.csg_host.has_crowd()
                    && settings.csg_traffic_speed > 0.001;
                // Settings may have been replaced by a shutter subframe above; re-evaluate.
                let (spin_now, orbit_now) = classic_animation(&settings, active_burst.is_some());
                if spin_now && !pause_fractal_spin {
                    spin_angle += dt * settings.spin_speed;
                    if !preserve_shutter_accum {
                        accum_count = 0;
                    }
                }
                if orbit_now {
                    sat_angle += dt * settings.spin_speed;
                    if !preserve_shutter_accum {
                        accum_count = 0;
                    }
                }
                let scene_anim_dt = if settings.csg_mode != 0
                    && !settings.csg_freeze_pose
                    && rig.csg_host.has_scene_anim()
                    && settings.auto_rotate
                    && settings.spin_speed > 0.001
                {
                    if let Some(ref burst) = active_burst {
                        if !burst.stepped_current_frame {
                            (1.0 / 30.0) * settings.spin_speed
                        } else {
                            0.0
                        }
                    } else {
                        dt * settings.spin_speed
                    }
                } else {
                    0.0
                };
                if scene_anim_dt > 0.0 {
                    scene_anim_time += scene_anim_dt;
                    match rig.csg_host.step_scene_anim(&rig.stream, scene_anim_time) {
                        Ok(true) => {
                            if !preserve_shutter_accum {
                                accum_count = 0;
                            }
                        }
                        Ok(false) => {}
                        Err(e) => {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "CSG scene animation upload failed: {e}"
                            )));
                        }
                    }
                }
                let (step_traffic_now, crowd_step_dt, freeze_now, burst_step_frame) =
                    if let Some(ref mut burst) = active_burst {
                        if !burst.stepped_current_frame {
                            let burst_dt = (1.0 / 30.0) * settings.csg_traffic_speed.max(0.1);
                            traffic_time += burst_dt;
                            accum_count = 0;
                            burst.stepped_current_frame = true;
                            (
                                rig.csg_host.has_traffic() && settings.csg_traffic_on,
                                if rig.csg_host.has_crowd() { burst_dt } else { 0.0 },
                                false,
                                true,
                            )
                        } else {
                            (false, 0.0, false, false)
                        }
                    } else if csg_traffic_moving || csg_crowd_moving {
                        let dyn_dt = dt * settings.csg_traffic_speed;
                        traffic_time += dyn_dt;
                        (
                            csg_traffic_moving,
                            if csg_crowd_moving { dyn_dt } else { 0.0 },
                            false,
                            false,
                        )
                    } else {
                        (false, 0.0, settings.csg_freeze_pose, false)
                    };

                if freeze_now {
                    if let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true) {
                        bus.emit_render_event(RenderEvent::StatusMessage(format!(
                            "CUDA crowd freeze sync failed: {e}"
                        )));
                    }
                    if let Err(e) = sync_cuda_traffic_to_cpu(&mut rig) {
                        bus.emit_render_event(RenderEvent::StatusMessage(format!(
                            "CUDA traffic freeze sync failed: {e}"
                        )));
                    }
                }
                if rig.csg_host.sync_freeze_pose(freeze_now)
                    && let Some(Ok(cc)) = rig.cuda_crowd.as_mut()
                {
                    cc.mark_intents_dirty();
                }

                // Decide traffic compute backend with strict explicit-mode semantics:
                // explicit `TrafficBackend::Cuda` or `Cpu` never silently downgrades; only `Auto`
                // may fall back to CPU SoA and reports the active backend in `SimTelemetry`.
                let mut run_cuda_traffic_after_sync = false;
                let mut step_traffic_cpu = false;
                if step_traffic_now && !freeze_now && rig.csg_host.has_lane_graph_traffic() {
                    match settings.traffic_backend {
                        TrafficBackend::Cpu => {
                            if let Err(e) = sync_cuda_traffic_to_cpu(&mut rig) {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "CUDA traffic CPU-switch sync failed: {e}"
                                )));
                            }
                            if let Some(Ok(ct)) = rig.cuda_traffic.as_mut() {
                                ct.mark_scene_dirty();
                            }
                            step_traffic_cpu = true;
                            last_traffic_backend = ActiveTrafficBackend::Cpu;
                            last_cuda_traffic_err = None;
                        }
                        TrafficBackend::Cuda | TrafficBackend::Auto => {
                            match ensure_cuda_traffic(&mut rig, &cuda) {
                                Ok(_) => {
                                    run_cuda_traffic_after_sync = true;
                                    last_cuda_traffic_err = None;
                                }
                                Err(err) => {
                                    if settings.traffic_backend == TrafficBackend::Cuda {
                                        if last_cuda_traffic_err.as_deref() != Some(err) {
                                            bus.emit_render_event(RenderEvent::StatusMessage(
                                                format!("CUDA traffic error: {err}"),
                                            ));
                                            last_cuda_traffic_err = Some(err.to_string());
                                        }
                                        last_traffic_step_ms = 0.0;
                                        last_traffic_backend = ActiveTrafficBackend::None;
                                    } else {
                                        if let Err(e) = sync_cuda_traffic_to_cpu(&mut rig) {
                                            bus.emit_render_event(RenderEvent::StatusMessage(
                                                format!("CUDA traffic fallback sync failed: {e}"),
                                            ));
                                        }
                                        if let Some(Ok(ct)) = rig.cuda_traffic.as_mut() {
                                            ct.mark_scene_dirty();
                                        }
                                        step_traffic_cpu = true;
                                        last_traffic_backend = ActiveTrafficBackend::Cpu;
                                    }
                                }
                            }
                        }
                    }
                } else if step_traffic_now && !freeze_now && rig.csg_host.has_traffic() {
                    step_traffic_cpu = true;
                    last_traffic_backend = ActiveTrafficBackend::Cpu;
                } else {
                    last_traffic_step_ms = 0.0;
                    if !rig.csg_host.has_traffic() {
                        last_traffic_backend = ActiveTrafficBackend::None;
                    }
                }

                let crowd_lod = settings.crowd_lod_params();
                let cur_crowd_lod_sig = crowd_lod.signature_key();
                let crowd_lod_changed = cur_crowd_lod_sig != last_crowd_lod_sig;
                last_crowd_lod_sig = cur_crowd_lod_sig;

                let mut run_cuda_crowd_after_sync = false;
                if rig.csg_host.has_crowd() && crowd_step_dt > 0.0 {
                    match settings.crowd_backend {
                        CrowdBackend::Cpu => {
                            if let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true) {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "CUDA crowd CPU-switch sync failed: {e}"
                                )));
                            }
                            let t_crowd = Instant::now();
                            let moved = rig.csg_host.step_dynamic(
                                crowd_step_dt,
                                traffic_time,
                                last_rendered_camera.eye,
                                crowd_lod,
                                false,
                                step_traffic_cpu,
                            );
                            last_crowd_step_ms = t_crowd.elapsed().as_secs_f32() * 1000.0;
                            last_crowd_backend = ActiveCrowdBackend::Cpu;
                            last_cuda_crowd_err = None;
                            if moved && !preserve_shutter_accum && !burst_step_frame {
                                accum_count = 0;
                            }
                        }
                        CrowdBackend::Cuda | CrowdBackend::Auto => {
                            let moved_traffic = rig.csg_host.step_dynamic(
                                0.0,
                                traffic_time,
                                last_rendered_camera.eye,
                                crowd_lod,
                                false,
                                step_traffic_cpu,
                            );
                            if moved_traffic && !preserve_shutter_accum && !burst_step_frame {
                                accum_count = 0;
                            }
                            match ensure_cuda_crowd(&mut rig, &cuda) {
                                Ok(_) => {
                                    run_cuda_crowd_after_sync = true;
                                    last_cuda_crowd_err = None;
                                }
                                Err(err) => {
                                    if settings.crowd_backend == CrowdBackend::Cuda {
                                        // Strict backend semantics: explicit CUDA never silently downgrades.
                                        if last_cuda_crowd_err.as_deref() != Some(err) {
                                            bus.emit_render_event(RenderEvent::StatusMessage(
                                                format!("CUDA crowd error: {err}"),
                                            ));
                                            last_cuda_crowd_err = Some(err.to_string());
                                        }
                                        last_crowd_step_ms = 0.0;
                                        last_crowd_backend = ActiveCrowdBackend::None;
                                    } else {
                                        if let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true) {
                                            bus.emit_render_event(RenderEvent::StatusMessage(
                                                format!("CUDA crowd fallback sync failed: {e}"),
                                            ));
                                        }
                                        let t_crowd = Instant::now();
                                        let moved = rig.csg_host.step_dynamic(
                                            crowd_step_dt,
                                            traffic_time,
                                            last_rendered_camera.eye,
                                            crowd_lod,
                                            false,
                                            false,
                                        );
                                        last_crowd_step_ms =
                                            t_crowd.elapsed().as_secs_f32() * 1000.0;
                                        last_crowd_backend = ActiveCrowdBackend::Cpu;
                                        if moved && !preserve_shutter_accum && !burst_step_frame {
                                            accum_count = 0;
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    let moved = rig.csg_host.step_dynamic(
                        0.0,
                        traffic_time,
                        last_rendered_camera.eye,
                        crowd_lod,
                        freeze_now,
                        step_traffic_cpu,
                    );
                    if moved && !preserve_shutter_accum && !burst_step_frame {
                        accum_count = 0;
                    }
                    if !rig.csg_host.has_crowd() {
                        last_crowd_step_ms = 0.0;
                        last_crowd_backend = ActiveCrowdBackend::None;
                    } else if crowd_lod_changed {
                        let cuda_ready = if crowd_lod_refresh_on_cuda(settings.crowd_backend, freeze_now)
                        {
                            match ensure_cuda_crowd(&mut rig, &cuda) {
                                Ok(_) => true,
                                Err(err) => {
                                    if settings.crowd_backend == CrowdBackend::Cuda {
                                        // Strict backend semantics: explicit CUDA never silently downgrades.
                                        if last_cuda_crowd_err.as_deref() != Some(err) {
                                            bus.emit_render_event(RenderEvent::StatusMessage(
                                                format!("CUDA crowd error: {err}"),
                                            ));
                                            last_cuda_crowd_err = Some(err.to_string());
                                        }
                                        last_crowd_step_ms = 0.0;
                                        last_crowd_backend = ActiveCrowdBackend::None;
                                    }
                                    false
                                }
                            }
                        } else {
                            false
                        };
                        if cuda_ready {
                            run_cuda_crowd_after_sync = true;
                            last_cuda_crowd_err = None;
                        } else if settings.crowd_backend != CrowdBackend::Cuda {
                            if let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true) {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "CUDA crowd LOD sync failed: {e}"
                                )));
                            }
                            if rig.csg_host.refresh_crowd_lod_cpu(
                                traffic_time,
                                last_rendered_camera.eye,
                                crowd_lod,
                            ) && let Some(Ok(cc)) = rig.cuda_crowd.as_mut()
                            {
                                cc.mark_scene_dirty();
                            }
                        }
                    }
                }

                // Resolve live possessed camera mount AFTER dynamic traffic advances so the
                // camera stays mathematically locked to moving vehicles with zero 1-frame lag.
                // When CUDA crowd or CUDA traffic will step this frame and the corresponding body
                // is possessed, hold the previous frame's exact composed pose for pre-step
                // culling/LOD and let `GpuCameraComposer` resolve this frame's pose in VRAM.
                let defer_crowd_possess =
                    run_cuda_crowd_after_sync && rig.csg_host.is_possessing_crowd();
                let defer_traffic_possess =
                    run_cuda_traffic_after_sync && rig.csg_host.is_possessing_traffic();
                if !defer_crowd_possess
                    && rig.csg_host.is_possessing_crowd()
                    && let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true)
                {
                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                        "CUDA crowd sync before possess resolve failed: {e}"
                    )));
                }
                if !defer_traffic_possess
                    && rig.csg_host.is_possessing_traffic()
                    && let Err(e) = sync_cuda_traffic_to_cpu(&mut rig)
                {
                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                        "CUDA traffic sync before possess resolve failed: {e}"
                    )));
                }
                let mut possess_cam_out: Option<CameraFrame> = None;
                let mut active_camera = if defer_crowd_possess || defer_traffic_possess {
                    possess_cam_out = Some(last_rendered_camera);
                    last_rendered_camera
                } else if let Some(csg_pose) = rig.csg_host.resolve_active_possess(
                    possess_free_yaw,
                    possess_free_pitch,
                    possess_auto_level,
                ) {
                    let (final_frame, blended) = apply_possess_target(
                        csg_pose_to_camera_frame(csg_pose),
                        possess_zoom_offset,
                        &mut possess_blend_rem,
                        &mut possess_damper,
                        dt,
                    );
                    if blended && !preserve_shutter_accum {
                        accum_count = 0;
                    }
                    possess_cam_out = Some(final_frame);
                    final_frame
                } else {
                    possess_blend_rem = 0.0;
                    camera
                };
                last_rendered_camera = active_camera;

                let prof_slot = rig
                    .gpu_profiler
                    .as_mut()
                    .map(|p| p.begin_frame(&rig.stream));

                let csg_key = CsgSceneKey {
                    scene_idx: settings.csg_mode,
                    variant_idx: settings.csg_asset_idx,
                    seed: settings.csg_seed,
                    road_mode: settings.csg_road_mode.min(3),
                    ground_kerb_mode: settings.csg_ground_kerb_mode.min(1),
                    smart_fill: settings.csg_smart_fill,
                    asset_params_hash: asset_params.content_hash(),
                };
                let building_scene = csg_key != rig.csg_host.scene_key();
                temporal_history_cut |= building_scene;
                if building_scene {
                    scene_anim_time = 0.0;
                    // Selection keys and queued clicks belong to the old scene.
                    pick.reset();
                    if selection.clear() {
                        bus.emit_render_event(RenderEvent::SelectionChanged(Box::default()));
                    }
                }
                let scene_build_started = Instant::now();
                let target_scene_name = rig.csg_host.scene_display_name(csg_key.scene_idx);
                if building_scene {
                    if let Some(Ok(cc)) = rig.cuda_crowd.as_mut() {
                        cc.mark_scene_dirty();
                    }
                    if let Some(Ok(ct)) = rig.cuda_traffic.as_mut() {
                        ct.mark_scene_dirty();
                    }
                    let initial_stage = if csg_key.scene_idx == 0 {
                        "Switching to Classic stage..."
                    } else {
                        "Generating CSG scene..."
                    };
                    bus.publish_build_progress(Some(SceneBuildProgress::new(
                        EnginePhase::BuildingCsgScene,
                        target_scene_name,
                        initial_stage,
                        0,
                        0,
                        scene_build_started,
                    )));
                    bus.emit_render_event(RenderEvent::PhaseChanged(EnginePhase::BuildingCsgScene));
                }
                let vfov_rad = 2.0 * active_camera.tan_half_fov.max(0.05).atan();
                let csg_cam_params = CsgCameraParams {
                    eye: active_camera.eye,
                    fwd: active_camera.fwd,
                    up: active_camera.up,
                    viewport_w: cur_w,
                    viewport_h: cur_h,
                    vfov_rad,
                    lod_config: settings.csg_lod_config(),
                    omnidirectional: settings.camera_projection.is_omnidirectional(),
                };
                // Pack all crowd bones unculled both when GPU crowd runs this frame and on the
                // initial scene-build frame (e.g. Classic -> CSG), when `has_crowd()` is still
                // false before `sync` builds the new scene.
                let sync_gpu_crowd = run_cuda_crowd_after_sync
                    || (building_scene
                        && settings.csg_mode > 0
                        && !settings.csg_freeze_pose
                        && settings.crowd_backend != CrowdBackend::Cpu);
                let need_crowd_sync_before_csg = !building_scene
                    && (rig
                        .csg_host
                        .will_camera_repack(csg_key, csg_cam_params, sync_gpu_crowd)
                        || (!run_cuda_crowd_after_sync
                            && rig.csg_host.will_upload_instances(
                                csg_key,
                                csg_cam_params,
                                sync_gpu_crowd,
                            )));
                let need_traffic_sync_before_csg = !building_scene
                    && (rig
                        .csg_host
                        .will_camera_repack(csg_key, csg_cam_params, sync_gpu_crowd)
                        || (!run_cuda_traffic_after_sync
                            && rig.csg_host.will_upload_instances(
                                csg_key,
                                csg_cam_params,
                                sync_gpu_crowd,
                            )));
                if need_crowd_sync_before_csg
                    && let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true)
                {
                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                        "CUDA crowd sync before CSG upload failed: {e}"
                    )));
                }
                if need_traffic_sync_before_csg
                    && let Err(e) = sync_cuda_traffic_to_cpu(&mut rig)
                {
                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                        "CUDA traffic sync before CSG upload failed: {e}"
                    )));
                }
                let csg_sync = match rig.csg_host.sync_with_rich_progress(
                    &rig._optix_ctx,
                    &rig.stream,
                    &mut rig._scratch,
                    csg_key,
                    &asset_params,
                    settings.csg_wetness,
                    settings.csg_time_of_day,
                    csg_cam_params,
                    sync_gpu_crowd,
                    scene_build_started,
                    &mut |progress| {
                        bus.publish_build_progress(Some(progress));
                    },
                ) {
                    Ok(sync_res) => {
                        last_csg_sync_err = None;
                        sync_res
                    }
                    Err(e) => {
                        if last_csg_sync_err.as_deref() != Some(e.as_str()) {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "CSG sync error: {e}"
                            )));
                            last_csg_sync_err = Some(e);
                        }
                        // The host may have dropped its scene or failed an instance upload;
                        // rebuild the IAS from what the host now reports, so it never keeps
                        // CSG instances whose device data is gone.
                        CsgSyncResult::FullRepack
                    }
                };
                if building_scene || matches!(csg_sync, CsgSyncResult::FullRepack) {
                    if let Some(Ok(cc)) = rig.cuda_crowd.as_mut() {
                        cc.mark_topology_dirty();
                    }
                    if let Some(Ok(ct)) = rig.cuda_traffic.as_mut() {
                        ct.mark_topology_dirty();
                    }
                }
                let is_possessing_now = rig.csg_host.is_possessing();
                if was_possessing && !is_possessing_now {
                    possess_blend_rem = 0.0;
                    possess_cam_out = None;
                    active_camera = camera;
                    last_rendered_camera = camera;
                    bus.emit_render_event(RenderEvent::PossessChanged(None));
                }
                was_possessing = is_possessing_now;
                if let Some(meta) = rig.csg_host.take_loaded_metadata() {
                    bus.emit_render_event(RenderEvent::SceneMetaUpdated(meta));
                }
                if building_scene {
                    bus.emit_render_event(RenderEvent::SceneCacheStats(
                        rig.csg_host.scene_cache_stats(),
                    ));
                    if let Some(ref mut rc) = rig.ray_cache {
                        if rig.csg_host.is_active() {
                            let (bmin, bmax) = rig
                                .csg_host
                                .static_world_bounds()
                                .unwrap_or(([-512.0, -16.0, -512.0], [512.0, 112.0, 512.0]));
                            if let Err(e) = rc.configure_scene_bounds(&rig.stream, bmin, bmax) {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "GPU ray cache bounds config failed: {e}"
                                )));
                            } else {
                                rig.ray_cache_scene_key = rig.csg_host.scene_key();
                            }
                        } else {
                            rig.ray_cache_scene_key = CsgSceneKey::default();
                        }
                    }
                }

                if show_classic {
                    match ensure_classic_gases(
                        &mut rig.classic_gases,
                        &rig._optix_ctx,
                        &rig.stream,
                        &mut rig._scratch,
                        settings.sat_u_segs,
                        settings.sat_v_segs,
                    ) {
                        Ok(cg) => {
                            if settings.sat_on
                                && !settings.glass_analytic
                                && (settings.sat_u_segs, settings.sat_v_segs) != cg.glass_mesh_segs
                            {
                                match build_sphere_mesh_gas(
                                    &rig._optix_ctx,
                                    &rig.stream,
                                    &mut rig._scratch,
                                    settings.sat_u_segs,
                                    settings.sat_v_segs,
                                ) {
                                    Ok(gas) => cg.glass_mesh_gas = gas,
                                    Err(e) => {
                                        bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                            "{e}; keeping the previous glass mesh"
                                        )));
                                    }
                                }
                                // Recorded on failure too, so a failing size is not rebuilt every frame.
                                cg.glass_mesh_segs = (settings.sat_u_segs, settings.sat_v_segs);
                            }
                        }
                        Err(e) => {
                            bus.emit_render_event(RenderEvent::Fatal(format!(
                                "Lazy Classic stage GAS init failed: {e}"
                            )));
                            break 'render;
                        }
                    }
                }
                let ias_state = compute_ias_classic_state(&settings, spin_angle, sat_angle);
                let classic_changed = ias_state != last_ias_state;
                // Category filter (`semantic_filter.rs`): the per-instance state changes only with
                // the hidden mask or the packed instances; a mask change re-emits the IAS
                // instances with their new visibility masks as one UPDATE (same count).
                let filter_changed = match rig.csg_host.apply_semantic_filter(
                    &rig.stream,
                    settings.hidden_semantics,
                    settings.hidden_osm_classes,
                ) {
                    Ok(changed) => changed,
                    Err(e) => {
                        // The bitset stays empty (every instance partial: exact, slower);
                        // re-emit the masks once in case the hidden mask changed.
                        bus.emit_render_event(RenderEvent::StatusMessage(format!(
                            "Category filter upload failed (per-hit filtering only): {e}"
                        )));
                        true
                    }
                };
                // The traffic prefix is in `d_optix_instances` but the refit was left to the
                // CUDA crowd step; refit below if that step does not.
                let mut ias_refit_pending = false;
                match (classic_changed || filter_changed, csg_sync) {
                    (false, CsgSyncResult::Unchanged) => {}
                    (false, CsgSyncResult::TrafficOnly { dynamic_count })
                        if rig.ias.is_some()
                            && rig.ias_classic_count + dynamic_count
                                <= rig.d_optix_instances.len() =>
                    {
                        // Zero-churn fast path: stream ONLY `dynamic_instances[0..D]` (or only
                        // non-crowd vehicles when CUDA crowd scatters directly in VRAM) via pinned
                        // staging + `OPTIX_BUILD_OPERATION_UPDATE`.
                        rig.csg_host
                            .fill_dynamic_optix_instances(dynamic_count, &mut rig.ias_dyn_scratch);
                        if !rig.ias_dyn_scratch.is_empty() {
                            match rig.d_optix_instances.update_prefix(
                                &rig.stream,
                                rig.ias_classic_count,
                                &rig.ias_dyn_scratch,
                            ) {
                                Ok(()) => {
                                    if run_cuda_crowd_after_sync {
                                        ias_refit_pending = true;
                                    } else {
                                        // SAFETY: all launches on `rig.stream` are strictly stream-ordered.
                                        let refit = unsafe {
                                            Accel::instances_into(
                                                &rig._optix_ctx,
                                                &rig.stream,
                                                &mut rig._scratch,
                                                &rig.d_optix_instances,
                                                ias_build_opts(),
                                                false,
                                                &mut rig.ias,
                                            )
                                        };
                                        if let Err(e) = refit {
                                            bus.emit_render_event(RenderEvent::Fatal(format!(
                                                "IAS traffic update failed: {e}"
                                            )));
                                            break 'render;
                                        }
                                    }
                                }
                                Err(e) => {
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "IAS dynamic prefix update failed: {e}"
                                    )));
                                }
                            }
                        }
                    }
                    _ => {
                        if building_scene {
                            bus.publish_build_progress(Some(SceneBuildProgress::new(
                                EnginePhase::UpdatingIas,
                                target_scene_name,
                                "Building OptiX IAS...",
                                0,
                                0,
                                scene_build_started,
                            )));
                            bus.emit_render_event(RenderEvent::PhaseChanged(
                                EnginePhase::UpdatingIas,
                            ));
                        }
                        let built = build_ias_into(
                            &rig._optix_ctx,
                            &rig.stream,
                            &mut rig._scratch,
                            &mut rig.d_optix_instances,
                            &mut rig.ias,
                            rig.classic_gases.as_ref().map(ClassicStageGases::as_scene_gas),
                            &mut rig.empty_dummy_gas,
                            &rig.csg_host,
                            &mut rig.ias_instances_scratch,
                            &ias_state,
                            rig.csg_host.semantic_hidden(),
                            rig.csg_host.osm_hidden(),
                            // A filter-only change keeps the instance list: UPDATE in place.
                            classic_changed
                                || !filter_changed
                                || matches!(csg_sync, CsgSyncResult::FullRepack),
                        );
                        match built {
                            Ok(classic) => {
                                rig.ias_classic_count = classic.len;
                                rig.classic_xforms = classic;
                            }
                            Err(e) => {
                                bus.publish_build_progress(None);
                                bus.emit_render_event(RenderEvent::Fatal(e));
                                break 'render;
                            }
                        }
                        last_ias_state = ias_state;
                    }
                }

                if let Err(e) = maybe_bake_sun_cols(&mut rig) {
                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                        "GPU sun-column bake failed (L1.2 sun cache disabled for scene): {e}"
                    )));
                }

                let mut gpu_camera_composed_this_frame = false;
                let mut gpu_traffic_ran = false;
                let mut gpu_crowd_ran = false;
                let mut gpu_traffic_crowd_vehicles: Option<(u64, u32)> = None;
                let mut need_ias_refit = ias_refit_pending;
                let mut need_ias_full_rebuild = false;

                let csg_ptrs_scatter = rig.csg_host.device_pointers();
                let optix_ptr = if rig.ias.is_some()
                    && rig.d_optix_instances.len()
                        >= rig.ias_classic_count + csg_ptrs_scatter.instance_count as usize
                {
                    rig.d_optix_instances.device_ptr()
                } else {
                    0
                };

                // 1. GPU-direct CUDA lane-graph traffic (`PlanKind::Traffic` v1) -> binds live
                // `CrowdStates` directly in VRAM for pedestrian AEB/yield, writes
                // `TrafficCrowdVehicles` + `TrafficInstanceOuts` + `TrafficHazards`, and scatters
                // multi-part vehicle bodies + wheels into CSG/OptiX IAS buffers.
                if run_cuda_traffic_after_sync
                    && rig.csg_host.has_lane_graph_traffic()
                    && rig.ias.is_some()
                {
                    let crowd_states_ptr = rig
                        .cuda_crowd
                        .as_ref()
                        .and_then(|r| r.as_ref().ok())
                        .map(CudaCrowdBackend::states_device_ptr);
                    let possess_veh_idx = rig
                        .csg_host
                        .possessed_traffic_vehicle_id()
                        .map(|v| v.index());
                    let traffic_scatter = TrafficScatterTarget {
                        csg_instances_ptr: csg_ptrs_scatter.instances,
                        csg_prev_xforms_ptr: csg_ptrs_scatter.prev_xforms,
                        max_csg_instances: csg_ptrs_scatter.instance_count,
                        optix_instances_ptr: optix_ptr,
                        optix_slot_offset: rig.ias_classic_count as u32,
                        max_optix_instances: rig.d_optix_instances.len() as u32,
                    };

                    // Ensure cold lane-graph tables are built/uploaded before resolving scatter
                    // bindings so `cached_gpu_scene()` is ready on the very first frame.
                    let pre_upload_res = match (
                        rig.cuda_traffic.as_mut(),
                        rig.csg_host.active_scene_mut(),
                    ) {
                        (Some(Ok(ct)), Some(scene)) => ct.ensure_scene_uploaded(&rig.stream, scene),
                        _ => Err("CUDA traffic backend unavailable".to_string()),
                    };
                    if let Err(e) = pre_upload_res {
                        if last_cuda_traffic_err.as_deref() != Some(e.as_str()) {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "CUDA traffic scene upload failed: {e}"
                            )));
                            last_cuda_traffic_err = Some(e);
                        }
                        last_traffic_step_ms = 0.0;
                        last_traffic_backend = ActiveTrafficBackend::None;
                    } else {
                        let need_topo = rig
                            .cuda_traffic
                            .as_ref()
                            .and_then(|r| r.as_ref().ok())
                            .is_some_and(CudaTrafficBackend::topology_dirty);
                        if need_topo {
                            if let Some(Ok(ct)) = rig.cuda_traffic.as_ref()
                                && let Some(gpu_scene) = ct.cached_gpu_scene()
                            {
                                rig.csg_host.fill_traffic_scatter_bindings(
                                    gpu_scene,
                                    &mut rig.traffic_bindings_host,
                                );
                            }
                            if let Some(Ok(ct)) = rig.cuda_traffic.as_mut()
                                && let Err(e) = ct.upload_scatter_topology(
                                    &rig.stream,
                                    &rig.traffic_bindings_host,
                                )
                            {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "CUDA traffic topology upload failed: {e}"
                                )));
                            }
                        }

                        let traffic_step_res = match (
                            rig.cuda_traffic.as_mut(),
                            rig.csg_host.active_scene_mut(),
                        ) {
                            (Some(Ok(ct)), Some(scene)) => ct.step_gpu_direct(
                                &rig.stream,
                                scene,
                                traffic_time,
                                crowd_states_ptr,
                                Some(traffic_scatter),
                                possess_veh_idx,
                            ),
                            _ => Err("CUDA traffic backend unavailable".to_string()),
                        };
                        match traffic_step_res {
                            Ok(report) => {
                                last_traffic_step_ms = report.step_ms;
                                last_traffic_backend = ActiveTrafficBackend::Cuda;
                                last_cuda_traffic_err = None;
                                gpu_traffic_ran = true;
                                if !preserve_shutter_accum && !burst_step_frame {
                                    accum_count = 0;
                                }
                                if report.scattered_optix {
                                    need_ias_refit = true;
                                    need_ias_full_rebuild |= report.needs_full_ias_rebuild;
                                }
                                if let Some(Ok(ct)) = rig.cuda_traffic.as_ref() {
                                    gpu_traffic_crowd_vehicles =
                                        Some(ct.crowd_vehicles_device_ptr());
                                }
                            }
                            Err(err) => {
                                if last_cuda_traffic_err.as_deref() != Some(err.as_str()) {
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "CUDA traffic step failed: {err}"
                                    )));
                                    last_cuda_traffic_err = Some(err);
                                }
                                last_traffic_step_ms = 0.0;
                                last_traffic_backend = ActiveTrafficBackend::None;
                            }
                        }
                    }
                }

                // 2. GPU-direct CUDA articulated crowd (`PlanKind::Crowd` v2) -> consumes
                // `TrafficCrowdVehicles` via VRAM-direct D2D when GPU traffic ran, then scatters
                // articulated bones into CSG/OptiX IAS buffers.
                let possessing_crowd = rig.csg_host.is_possessing_crowd();
                let possessing_traffic = rig.csg_host.is_possessing_traffic();
                let gpu_possess_attach = if defer_crowd_possess {
                    rig.csg_host.active_possess_attach(
                        possess_free_yaw,
                        possess_free_pitch,
                        possess_auto_level,
                    )
                } else if defer_traffic_possess && gpu_traffic_ran {
                    rig.csg_host.active_possess_attach_vehicle(
                        possess_free_yaw,
                        possess_free_pitch,
                        possess_auto_level,
                    )
                } else {
                    None
                };
                let use_gpu_camera = if gpu_possess_attach.is_some() {
                    match ensure_cuda_camera(&mut rig, &cuda) {
                        Ok(_) => true,
                        Err(err) => {
                            if last_cuda_camera_err.as_deref() != Some(err) {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "CUDA camera composer unavailable: {err}"
                                )));
                                last_cuda_camera_err = Some(err.to_string());
                            }
                            false
                        }
                    }
                } else {
                    false
                };

                let mut readback_crowd_poses_for_cpu = false;
                if run_cuda_crowd_after_sync && rig.csg_host.has_crowd() && rig.ias.is_some() {
                    let scatter = GpuScatterTarget {
                        csg_instances_ptr: csg_ptrs_scatter.instances,
                        csg_prev_xforms_ptr: csg_ptrs_scatter.prev_xforms,
                        max_csg_instances: csg_ptrs_scatter.instance_count,
                        optix_instances_ptr: optix_ptr,
                        optix_slot_offset: rig.ias_classic_count as u32,
                        max_optix_instances: rig.d_optix_instances.len() as u32,
                        hidden_semantics: rig.csg_host.semantic_hidden(),
                        hide_dynamic_actors: (rig.csg_host.osm_hidden()
                            & sf::osm_class_bit(
                                csg_scene::provenance::OsmFeatureClass::DynamicActor,
                            ))
                            != 0,
                    };

                    let need_topo = rig
                        .cuda_crowd
                        .as_ref()
                        .and_then(|r| r.as_ref().ok())
                        .is_some_and(CudaCrowdBackend::topology_dirty);
                    if need_topo {
                        rig.csg_host
                            .fill_crowd_bone_slot_map(&mut rig.crowd_slot_map_host);
                        rig.csg_host
                            .fill_compound_gas_handles(&mut rig.crowd_gas_handles_host);
                        if let Some(Ok(cc)) = rig.cuda_crowd.as_mut()
                            && let Err(e) = cc.upload_scatter_topology(
                                &rig.stream,
                                &rig.crowd_slot_map_host,
                                &rig.crowd_gas_handles_host,
                                rig.csg_host.compound_sbt_offsets(),
                            )
                        {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "CUDA crowd topology upload failed: {e}"
                            )));
                        }
                    }

                    // Skip full-crowd CPU readback whenever GPU camera composition can resolve
                    // the possessed bone directly from `BufId::CrowdBoneOuts` in VRAM.
                    readback_crowd_poses_for_cpu = possessing_crowd && !use_gpu_camera;
                    let cuda_step_res = match (
                        rig.cuda_crowd.as_mut(),
                        rig.csg_host.active_scene_mut(),
                    ) {
                        (Some(Ok(cc)), Some(scene)) => cc.step_gpu_direct(
                            &rig.stream,
                            scene,
                            crowd_step_dt,
                            traffic_time,
                            active_camera.eye,
                            crowd_lod,
                            gpu_traffic_crowd_vehicles,
                            Some(scatter),
                            readback_crowd_poses_for_cpu,
                        ),
                        _ => Err("CUDA crowd backend unavailable".to_string()),
                    };
                    match cuda_step_res {
                        Ok(report) => {
                            last_crowd_step_ms = report.step_ms;
                            last_crowd_backend = ActiveCrowdBackend::Cuda;
                            last_cuda_crowd_err = None;
                            gpu_crowd_ran = true;
                            if !preserve_shutter_accum && !burst_step_frame {
                                accum_count = 0;
                            }
                            if optix_ptr != 0 {
                                need_ias_refit = true;
                                need_ias_full_rebuild |= report.needs_full_ias_rebuild;
                            }
                        }
                        Err(err) => {
                            if last_cuda_crowd_err.as_deref() != Some(err.as_str()) {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "CUDA crowd step failed: {err}"
                                )));
                                last_cuda_crowd_err = Some(err);
                            }
                            last_crowd_step_ms = 0.0;
                            last_crowd_backend = ActiveCrowdBackend::None;
                        }
                    }
                }

                // 3. Single combined OptiX IAS refit/rebuild covering both GPU traffic & GPU crowd.
                if need_ias_refit && optix_ptr != 0 {
                    // SAFETY: all scatter kernels on `rig.stream` are strictly stream-ordered
                    // before this `Accel::instances_into` call.
                    let refit = unsafe {
                        Accel::instances_into(
                            &rig._optix_ctx,
                            &rig.stream,
                            &mut rig._scratch,
                            &rig.d_optix_instances,
                            ias_build_opts(),
                            need_ias_full_rebuild,
                            &mut rig.ias,
                        )
                    };
                    if let Err(e) = refit {
                        bus.emit_render_event(RenderEvent::Fatal(format!(
                            "IAS dynamic refit failed: {e}"
                        )));
                        break 'render;
                    }
                } else if ias_refit_pending {
                    // Fallback refit for CPU dynamic prefix when neither GPU scatter ran.
                    // SAFETY: all launches on `rig.stream` are strictly stream-ordered.
                    let refit = unsafe {
                        Accel::instances_into(
                            &rig._optix_ctx,
                            &rig.stream,
                            &mut rig._scratch,
                            &rig.d_optix_instances,
                            ias_build_opts(),
                            false,
                            &mut rig.ias,
                        )
                    };
                    if let Err(e) = refit {
                        bus.emit_render_event(RenderEvent::Fatal(format!(
                            "IAS traffic update failed: {e}"
                        )));
                        break 'render;
                    }
                }

                // 4. Unified zero-copy `PlanKind::Camera` v1 composition for possessed crowd
                // actors (`CrowdBoneOuts`) AND possessed traffic vehicles (`TrafficInstanceOuts`).
                if (defer_crowd_possess && gpu_crowd_ran)
                    || (defer_traffic_possess && gpu_traffic_ran)
                {
                    let mut target_frame: Option<CameraFrame> = None;
                    if use_gpu_camera
                        && let Some((attach, vfov_deg)) = gpu_possess_attach
                    {
                        let bone_outs = if defer_crowd_possess {
                            rig.cuda_crowd
                                .as_ref()
                                .and_then(|r| r.as_ref().ok())
                                .map(CudaCrowdBackend::bone_outs_device_ptr)
                        } else {
                            None
                        };
                        let traffic_outs = if defer_traffic_possess {
                            rig.cuda_traffic
                                .as_ref()
                                .and_then(|r| r.as_ref().ok())
                                .map(CudaTrafficBackend::instance_outs_device_ptr)
                        } else {
                            None
                        };
                        let cam_flags = if temporal_history_cut || !gpu_camera_history_valid {
                            CAM_FLAG_RESET_HISTORY
                        } else {
                            0
                        };
                        if let Some(Ok(cam_gpu)) = rig.cuda_camera.as_mut() {
                            match cam_gpu.compose_one(
                                &rig.stream,
                                CameraModePod::possess(vfov_deg, cam_flags),
                                attach,
                                bone_outs,
                                traffic_outs,
                            ) {
                                Ok(rec) if rec.fault == CAM_FAULT_NONE => {
                                    target_frame = Some(camera_record_to_camera_frame(&rec));
                                    gpu_camera_composed_this_frame = true;
                                    last_cuda_camera_err = None;
                                }
                                Ok(rec) => {
                                    let msg = format!(
                                        "CUDA camera compose fault (0x{:x}); falling back to CPU possess",
                                        rec.fault
                                    );
                                    if last_cuda_camera_err.as_deref() != Some(msg.as_str()) {
                                        bus.emit_render_event(RenderEvent::StatusMessage(
                                            msg.clone(),
                                        ));
                                        last_cuda_camera_err = Some(msg);
                                    }
                                }
                                Err(err) => {
                                    if last_cuda_camera_err.as_deref() != Some(err.as_str()) {
                                        bus.emit_render_event(RenderEvent::StatusMessage(
                                            format!("CUDA camera compose failed: {err}"),
                                        ));
                                        last_cuda_camera_err = Some(err);
                                    }
                                }
                            }
                        }
                    }
                    if target_frame.is_none() {
                        if possessing_crowd
                            && !readback_crowd_poses_for_cpu
                            && let Err(e) = sync_cuda_crowd_to_cpu(&mut rig, true)
                        {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "CUDA crowd sync for possess fallback failed: {e}"
                            )));
                        }
                        if possessing_traffic
                            && let Err(e) = sync_cuda_traffic_to_cpu(&mut rig)
                        {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "CUDA traffic sync for possess fallback failed: {e}"
                            )));
                        }
                        if let Some(csg_pose) = rig.csg_host.resolve_active_possess(
                            possess_free_yaw,
                            possess_free_pitch,
                            possess_auto_level,
                        ) {
                            target_frame = Some(csg_pose_to_camera_frame(csg_pose));
                        }
                    }
                    if let Some(frame) = target_frame {
                        let (final_frame, blended) = apply_possess_target(
                            frame,
                            possess_zoom_offset,
                            &mut possess_blend_rem,
                            &mut possess_damper,
                            dt,
                        );
                        if blended && !preserve_shutter_accum {
                            accum_count = 0;
                        }
                        active_camera = final_frame;
                        last_rendered_camera = final_frame;
                        possess_cam_out = Some(final_frame);
                    }
                }
                gpu_camera_history_valid = gpu_camera_composed_this_frame;
                if building_scene {
                    bus.publish_build_progress(None);
                    bus.emit_render_event(RenderEvent::PhaseChanged(EnginePhase::Rendering));
                }

                let launch_aov = settings.launch_aov_mode();
                // Wireframe renders at native resolution without DLSS (main.rs sizes it so).
                let wireframe = launch_aov == crate::wireframe::AOV_WIREFRAME;
                let rr_export = !wireframe && (settings.dlss_rr_on || rr_ptrs.is_some());
                let dlss_any = !wireframe && (settings.dlss_on || rr_export);
                let recording_exv_this_frame = exv_session.is_some() && publish_frame;
                let will_run_display_denoiser =
                    will_run_optix_denoiser(&settings, rr_ptrs.is_some());
                let will_run_denoiser = should_run_optix_denoiser_for_frame(
                    &settings,
                    rr_ptrs.is_some(),
                    recording_exv_this_frame,
                );
                let will_run_exv_only_denoiser = will_run_denoiser && !will_run_display_denoiser;
                let will_run_bloom = settings.bloom_on && !rr_export && launch_aov == 0;
                if will_run_bloom
                    && !prev_will_run_bloom
                    && let Err(e) = &rig.bloom
                {
                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                        "Bloom requested but the cuFFT bloom pass is unavailable: {e}"
                    )));
                }
                prev_will_run_bloom = will_run_bloom;
                let n_px = (cur_w * cur_h) as usize;

                // Lazily allocate / recreate OptiX AI denoiser only when display or EXV capture
                // needs it (zero overhead when idle under Off / DLSS SR / DLSS RR).
                if will_run_denoiser {
                    ensure_optix_denoiser(&mut rig, &bus, cur_w, cur_h, settings.temporal_denoise);
                }
                if temporal_history_cut {
                    rig.temporal_has_prev = false;
                    temporal_history_cut = false;
                    overlay_history_cut = true;
                }

                let exv_routing_active = exv_session.as_ref().map(|s| s.routing);
                let need_exv_depth = exv_routing_active.is_some_and(ExvRouting::needs_depth_gpu);
                let need_exv_motion = exv_routing_active.is_some_and(ExvRouting::needs_motion_gpu);
                let need_exv_sdg_ids =
                    exv_routing_active.is_some_and(ExvRouting::needs_sdg_ids_gpu);
                let need_sdg_ids = sdg_aovs_required(active_burst.is_some(), need_exv_sdg_ids);
                let needs = LazyAovNeeds {
                    // The overlay's temporal stabilisation reprojects with the motion vectors.
                    motion: dlss_any
                        || (will_run_denoiser && rig.denoiser_is_temporal)
                        || active_burst.is_some()
                        || need_exv_motion
                        || (settings.overlay.enabled && settings.overlay.temporal),
                    // The overlay depth test reads the primary-hit depth.
                    depth: dlss_any
                        || active_burst.is_some()
                        || need_exv_depth
                        || settings.overlay.enabled,
                    rr_albedo: rr_export,
                    denoised: will_run_denoiser || will_run_bloom,
                    prev_denoised: will_run_denoiser && rig.denoiser_is_temporal,
                    sdg_ids: need_sdg_ids,
                    wire: wireframe,
                };
                if !rig.lazy_alloc_failed
                    && let Err(e) = ensure_lazy_aovs(&mut rig, needs, n_px)
                {
                    // Not retried every frame: features needing the missing buffer stay off and
                    // the next resize clears the flag.
                    rig.lazy_alloc_failed = true;
                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                        "{e}; motion/depth guides, denoiser, bloom, DLSS-RR AOVs and SDG IDs that \
                         need it stay off until the next resize"
                    )));
                }

                let fractal = FractalLaunch::from_settings(&settings);
                let (env_params, env_from) = settings.env.pack_crossfade(
                    settings.sky_mode_from,
                    settings.sky_mode,
                    settings.sky_blend,
                );
                // GPU:D03: maps each classic instance from this frame's pose to the pose of the
                // frame the motion history (`prev_camera`) belongs to.
                let classic_motion_count = rig
                    .classic_xforms
                    .motion_to(&prev_classic_xforms, &mut classic_motion_table);

                let az = settings.sun_azimuth.to_radians();
                let el = settings.sun_elevation.to_radians();
                let sun_x = el.cos() * az.sin();
                let sun_y = el.sin();
                let sun_z = el.cos() * az.cos();

                let jitter = if dlss_jitter_active(dlss_any, launch_aov, active_burst.is_some())
                {
                    if !preserve_shutter_accum {
                        accum_count = 0;
                    }
                    let period = if rr_export { 64 } else { 16 };
                    let jitter_idx = frame_index.saturating_sub(shutter_sub_idx.unwrap_or(0));
                    [
                        halton((jitter_idx % period) + 1, 2) - 0.5,
                        halton((jitter_idx % period) + 1, 3) - 0.5,
                    ]
                } else {
                    [0.0, 0.0]
                };

                let csg_ptrs = rig.csg_host.device_pointers();
                let mut csg_flag_bits = 0u32;
                if rig.csg_host.is_active() {
                    csg_flag_bits |= csg_flags::ENABLED;
                    if settings.csg_time_of_day == 2 {
                        csg_flag_bits |= csg_flags::NIGHT;
                    } else if settings.csg_time_of_day == 1 {
                        csg_flag_bits |= csg_flags::SUNSET;
                    }
                    if settings.csg_wetness > 0.05 {
                        csg_flag_bits |= csg_flags::WET_ASPHALT;
                    }
                }

                let (launch_spp, launch_bounces) =
                    fast_preview_budget(settings.spp, settings.bounces, fast_preview);
                let frame_is_fast_preview = fast_preview
                    && (launch_spp < settings.spp.max(1)
                        || launch_bounces < settings.bounces.clamp(1, 16));
                if frame_is_fast_preview {
                    fast_preview_reduced = true;
                }

                let (out_semantic_u32_ptr, out_instance_u32_ptr) = if need_sdg_ids {
                    // Allocated by `ensure_lazy_aovs`; a missing buffer makes SDG burst / EXV
                    // readback fail with a message instead of writing empty IDs.
                    (
                        rig.semantic_u32.as_ref().map_or(0, DeviceBuffer::cu_deviceptr),
                        rig.instance_u32.as_ref().map_or(0, DeviceBuffer::cu_deviceptr),
                    )
                } else {
                    (0, 0)
                };

                // GPU pick (`pick.rs`): the launch answers at most one queued click.
                if !pick.is_idle() && pick_rig.is_none() {
                    match PickRig::new(&rig) {
                        Ok(p) => pick_rig = Some(p),
                        Err(e) => {
                            pick.reset();
                            bus.emit_render_event(RenderEvent::StatusMessage(format!("Pick unavailable: {e}")));
                        }
                    }
                }
                let pick_px = if pick_rig.is_some() {
                    pick.launch(frame_index, cur_w, cur_h)
                } else {
                    crate::pick::PICK_NONE
                };
                if pick_px != crate::pick::PICK_NONE
                    && let Some(Err(e)) = pick_rig.as_ref().map(|p| p.arm(&rig.stream))
                {
                    bus.emit_render_event(RenderEvent::Fatal(e));
                    break 'render;
                }
                // Intersection counters (`is_counters.rs`): only while the debug flag is on, and
                // never while the previous counted launch is still being read back.
                if settings.is_counters && is_rig.is_none() {
                    match IsCounterRig::new(&rig) {
                        Ok(c) => is_rig = Some(c),
                        Err(e) => {
                            settings.is_counters = false;
                            bus.emit_render_event(RenderEvent::StatusMessage(format!("IS counters unavailable: {e}")));
                        }
                    }
                }
                let count_is = settings.is_counters && is_rig.as_ref().is_some_and(|c| !c.in_flight);
                if count_is && let Some(Err(e)) = is_rig.as_ref().map(|c| c.arm(&rig.stream)) {
                    bus.emit_render_event(RenderEvent::Fatal(e));
                    break 'render;
                }
                let ocean_cascades_ptr =
                    if rig.csg_host.is_active() && ocean_params.mode == OceanMode::CuFft {
                        match step_cuda_ocean(&mut rig, &cuda, traffic_time, ocean_params) {
                            Ok(ptr) => {
                                last_cuda_ocean_err = None;
                                ptr
                            }
                            Err(err) => {
                                if last_cuda_ocean_err.as_deref() != Some(err.as_ref()) {
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "CUDA ocean unavailable ({err}); using analytical waves"
                                    )));
                                    last_cuda_ocean_err = Some(err.into_owned());
                                }
                                0
                            }
                        }
                    } else {
                        0
                    };
                let (ocean_params_a, ocean_params_b) =
                    pack_ocean_uniforms(ocean_params, ocean_cascades_ptr);
                // Enable L1.1 Radiance Hash Cache + L1.2 Sun-Visibility Cache for CSG Beauty
                // frames (disabled automatically on Wireframe, non-Beauty AOVs, and Classic mode).
                let ray_cache_enabled = rig.csg_host.is_active() && launch_aov == 0;
                let cache_pixel_angle =
                    (2.0 * active_camera.tan_half_fov.max(0.05)) / (cur_h.max(64) as f32);
                let cache_desc_ptr = if let Some(ref mut rc) = rig.ray_cache {
                    match rc.prepare_frame(
                        &rig.stream,
                        &CacheFrameInput {
                            cam_pos: active_camera.eye,
                            pixel_angle: cache_pixel_angle,
                            frame_idx: frame_index,
                            sun_dir: [sun_x, sun_y, sun_z],
                            sky_mode: settings.sky_mode,
                            sky_blend: settings.sky_blend,
                            wetness: settings.csg_wetness,
                            enable_rc: ray_cache_enabled,
                            enable_sun_vis: ray_cache_enabled && settings.shadows_on,
                        },
                    ) {
                        Ok(ptr) => ptr,
                        Err(e) => {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "GPU ray cache prepare failed: {e}"
                            )));
                            0
                        }
                    }
                } else {
                    0
                };
                let lp = LaunchParams {
                    out_color_f32: rig.color_f32.cu_deviceptr(),
                    out_albedo_f32: rig.albedo_f32.cu_deviceptr(),
                    out_normal_f32: rig.normal_f32.cu_deviceptr(),
                    handle: rig.ias.as_ref().map_or(0, |a| a.handle()),
                    width: cur_w,
                    height: cur_h,
                    frame_index,
                    spp: launch_spp,
                    cam_pos: [
                        active_camera.eye[0],
                        active_camera.eye[1],
                        active_camera.eye[2],
                        settings.aperture,
                    ],
                    cam_forward: [
                        active_camera.fwd[0],
                        active_camera.fwd[1],
                        active_camera.fwd[2],
                        0.0,
                    ],
                    cam_right: [
                        active_camera.right[0],
                        active_camera.right[1],
                        active_camera.right[2],
                        settings.focus_dist,
                    ],
                    cam_up: [
                        active_camera.up[0],
                        active_camera.up[1],
                        active_camera.up[2],
                        active_camera.tan_half_fov,
                    ],
                    sun_dir: [sun_x, sun_y, sun_z, settings.roughness],
                    fractal_p0: fractal.p[0],
                    fractal_p1: fractal.p[1],
                    fractal_p2: fractal.p[2],
                    fractal_p3: fractal.p[3],
                    env_from_lo: [env_from[0], env_from[1], env_from[2], env_from[3]],
                    fractal_r0: fractal.r0,
                    fractal_r1: fractal.r1,
                    time: spin_angle,
                    enable_shadows: u32::from(settings.shadows_on),
                    fractal_kind: fractal.kind,
                    bounces: launch_bounces,
                    floor_params: [
                        settings.floor_roughness,
                        settings.floor_scratch,
                        settings.floor_scale,
                        settings.floor_metallic,
                    ],
                    sky_params: [
                        settings.sky_intensity,
                        1.0,
                        settings.horizon_haze,
                        settings.sky_mode as f32,
                    ],
                    accum_count,
                    enable_ser: u32::from(settings.ser_on),
                    sky_mode_from: settings.sky_mode_from,
                    sky_blend: settings.sky_blend,
                    out_motion_f32: rig.motion_f32.as_ref().map_or(0, DeviceBuffer::cu_deviceptr),
                    out_depth_f32: rig.depth_f32.as_ref().map_or(0, DeviceBuffer::cu_deviceptr),
                    prev_cam_pos: [
                        prev_camera.eye[0],
                        prev_camera.eye[1],
                        prev_camera.eye[2],
                        0.0,
                    ],
                    prev_cam_forward: [
                        prev_camera.fwd[0],
                        prev_camera.fwd[1],
                        prev_camera.fwd[2],
                        0.0,
                    ],
                    prev_cam_right: [
                        prev_camera.right[0],
                        prev_camera.right[1],
                        prev_camera.right[2],
                        0.0,
                    ],
                    prev_cam_up: [
                        prev_camera.up[0],
                        prev_camera.up[1],
                        prev_camera.up[2],
                        prev_camera.tan_half_fov,
                    ],
                    env_from_hi: [env_from[4], env_from[5], env_from[6], env_from[7]],
                    glass_params: [
                        settings.glass_ior,
                        settings.glass_absorb,
                        settings.glass_roughness,
                        if settings.sat_on { 1.0 } else { 0.0 },
                    ],
                    aov_mode: launch_aov,
                    jitter_x: jitter[0],
                    jitter_y: jitter[1],
                    pick_px,
                    env_params,
                    out_diffuse_albedo_f32: if rr_export {
                        rig.diffuse_albedo_f32
                            .as_ref()
                            .map_or(0, DeviceBuffer::cu_deviceptr)
                    } else {
                        0
                    },
                    out_spec_albedo_f32: if rr_export {
                        rig.spec_albedo_f32
                            .as_ref()
                            .map_or(0, DeviceBuffer::cu_deviceptr)
                    } else {
                        0
                    },
                    csg_compounds: csg_ptrs.compounds,
                    csg_ops: csg_ptrs.ops,
                    csg_prims: csg_ptrs.prims,
                    csg_aux_planes: csg_ptrs.aux_planes,
                    csg_guard_aabbs: csg_ptrs.guard_aabbs,
                    csg_repeats: csg_ptrs.repeats,
                    csg_materials: csg_ptrs.materials,
                    csg_instances: csg_ptrs.instances,
                    csg_instance_count: csg_ptrs.instance_count,
                    csg_material_count: csg_ptrs.material_count,
                    csg_compound_count: csg_ptrs.compound_count,
                    csg_flags: csg_flag_bits,
                    csg_wetness: settings.csg_wetness.clamp(0.0, 1.0),
                    csg_traffic_time: traffic_time,
                    camera_projection: settings.camera_projection as u32,
                    probe_grid_wh: 0,
                    probe_candidates: 0,
                    probe_samples: 0,
                    csg_prev_xforms: csg_ptrs.prev_xforms,
                    out_semantic_u32: out_semantic_u32_ptr,
                    out_instance_u32: out_instance_u32_ptr,
                    sdg_ray_queries: 0,
                    sdg_ray_results: 0,
                    sdg_ray_count: 0,
                    classic_motion_count,
                    classic_motion: rig.classic_motion_buf.cu_deviceptr(),
                    pick_record: pick_rig.as_ref().map_or(0, |p| p.record.cu_deviceptr()),
                    is_counters: if count_is { is_rig.as_ref().map_or(0, |c| c.words.cu_deviceptr()) } else { 0 },
                    // The mask the IAS visibility masks and the partial bitset were built for.
                    hidden_semantics: csg_ptrs.hidden_semantics,
                    csg_sem_partial: csg_ptrs.sem_partial,
                    csg_instance_text: csg_ptrs.instance_text,
                    csg_sign_text_bytes: csg_ptrs.sign_text_bytes,
                    csg_sign_text_len: csg_ptrs.sign_text_len,
                    _pad_sign_text: 0,
                    ocean_cascades_ptr,
                    cache_desc_ptr,
                    ocean_params_a,
                    ocean_params_b,
                };
                if commits_motion_history(publish_frame, active_burst.is_some()) {
                    prev_camera = active_camera;
                    prev_classic_xforms = rig.classic_xforms;
                }
                if let Err(e) = rig.launch_upload.upload(
                    &rig.stream,
                    &lp,
                    &mut rig.params_buf,
                    Some((&classic_motion_table, &mut rig.classic_motion_buf)),
                ) {
                    bus.emit_render_event(RenderEvent::Fatal(e));
                    break 'render;
                }
                if let (Some(prof), Some(slot)) = (rig.gpu_profiler.as_ref(), prof_slot) {
                    prof.mark_accel_end(slot, &rig.stream);
                }

                let launch_start = Instant::now();
                // Single uninterrupted GPU stream burst: [IAS/Traffic] -> [RT Cores] ->
                // [Tensor Denoiser] -> [cuFFT Bloom] -> [Tonemap/Pack], with ONE end-of-frame fence.
                {
                    let _nvtx = crate::nvtx::NvtxRange::new(c"OptiX RT", crate::nvtx::COLOR_RT);
                    // SAFETY: `params_buf` matches `LaunchParams` layout; all output buffers outlive the end-of-frame fence.
                    let launched = unsafe {
                        rig.pipeline.launch(
                            &rig.stream,
                            &rig.params_buf,
                            &rig.sbt,
                            [cur_w, cur_h, 1],
                        )
                    };
                    if let Err(e) = launched {
                        bus.emit_render_event(RenderEvent::Fatal(format!(
                            "OptiX launch failed: {e}"
                        )));
                        break 'render;
                    }
                }
                if cache_desc_ptr != 0
                    && let Some(ref mut rc) = rig.ray_cache
                    && let Err(e) = rc.resolve_after_rt(&rig.stream)
                {
                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                        "GPU ray cache resolve failed: {e}"
                    )));
                }
                if let (Some(prof), Some(slot)) = (rig.gpu_profiler.as_ref(), prof_slot) {
                    prof.mark_rt_end(slot, &rig.stream);
                }
                if pick_px != crate::pick::PICK_NONE
                    && let Some(Err(e)) = pick_rig.as_mut().map(|p| p.readback(&rig.stream))
                {
                    bus.emit_render_event(RenderEvent::Fatal(e));
                    break 'render;
                }
                if count_is && let Some(Err(e)) = is_rig.as_mut().map(|c| c.readback(&rig.stream)) {
                    bus.emit_render_event(RenderEvent::Fatal(e));
                    break 'render;
                }

                if !publish_frame {
                    if let (Some(prof), Some(slot)) = (rig.gpu_profiler.as_mut(), prof_slot) {
                        prof.mark_denoise_end(slot, &rig.stream);
                        prof.mark_bloom_end(slot, &rig.stream);
                        prof.mark_frame_end(slot, &rig.stream);
                    }
                    // Synchronize before looping to the next 180-degree shutter subframe so the
                    // next subframe's pinned H2D staging upload cannot race with this DMA.
                    if let Err(e) = rig.stream.synchronize() {
                        bus.emit_render_event(RenderEvent::Fatal(format!(
                            "shutter subframe sync failed: {e}"
                        )));
                        break 'render;
                    }
                    accum_count = accum_count.saturating_add(1);
                    frame_index = frame_index.wrapping_add(1);
                    continue;
                }

                let mut final_f32_ptr = rig.color_f32.cu_deviceptr();
                // Bloom runs in place on `denoised_f32`. When the OptiX denoiser runs solely for
                // `.exv` Beauty capture while bloom is also active on the viewport (`Off` /
                // `DLSS SR`), defer the EXV denoise until after tonemap so bloom never overwrites
                // the denoised `.exv` buffer and the viewport display stays untouched.
                let defer_exv_denoise_after_tonemap = will_run_exv_only_denoiser && will_run_bloom;
                let mut denoiser_ran = false;
                if will_run_denoiser && !defer_exv_denoise_after_tonemap {
                    let _nvtx =
                        crate::nvtx::NvtxRange::new(c"OptiX Denoise", crate::nvtx::COLOR_DENOISE);
                    match run_denoiser(&mut rig, cur_w, cur_h) {
                        Ok(Some(ptr)) => {
                            if will_run_display_denoiser {
                                final_f32_ptr = ptr;
                            }
                            denoiser_ran = true;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            rig.denoiser = None;
                            rig.denoiser_failed = true;
                            rig.temporal_has_prev = false;
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "OptiX denoiser disabled: {e}"
                            )));
                        }
                    }
                }
                if let (Some(prof), Some(slot)) = (rig.gpu_profiler.as_ref(), prof_slot) {
                    prof.mark_denoise_end(slot, &rig.stream);
                }

                if will_run_bloom {
                    let _nvtx =
                        crate::nvtx::NvtxRange::new(c"cuFFT Bloom", crate::nvtx::COLOR_BLOOM);
                    if let Ok(ref mut bloom) = rig.bloom {
                        let bloom_ready = if will_run_display_denoiser && denoiser_ran {
                            true
                        } else if let Some(ref denoised_buf) = rig.denoised_f32 {
                            // SAFETY: `color_f32` and `denoised_buf` have identical byte size on `rig.stream`.
                            let cp_res = unsafe {
                                cu::cuMemcpyDtoDAsync_v2(
                                    denoised_buf.cu_deviceptr(),
                                    rig.color_f32.cu_deviceptr(),
                                    rig.color_f32.num_bytes(),
                                    rig.stream.cu_stream(),
                                )
                            };
                            if cp_res == cu::cudaError_enum_CUDA_SUCCESS {
                                final_f32_ptr = denoised_buf.cu_deviceptr();
                                true
                            } else {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "Bloom skipped: staging copy failed ({cp_res:?})"
                                )));
                                false
                            }
                        } else {
                            // `denoised_f32` is missing only after a reported allocation failure.
                            false
                        };
                        if bloom_ready
                            && let Err(err) = bloom.apply(
                                &rig.stream,
                                final_f32_ptr,
                                cur_w,
                                cur_h,
                                settings.bloom_threshold,
                                settings.bloom_intensity,
                                settings.bloom_blades,
                            )
                        {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "cuFFT bloom error: {err}"
                            )));
                        }
                    }
                }
                if let (Some(prof), Some(slot)) = (rig.gpu_profiler.as_ref(), prof_slot) {
                    prof.mark_bloom_end(slot, &rig.stream);
                }

                {
                    let _nvtx =
                        crate::nvtx::NvtxRange::new(c"Tonemap", crate::nvtx::COLOR_TONEMAP);
                    let mut w = cur_w;
                    let mut h = cur_h;
                    let gx = cur_w.div_ceil(16);
                    let gy = cur_h.div_ceil(16);

                    if wireframe {
                        // Vector contour lines from the primary-hit G-buffer, drawn into
                        // `color_f32`, which the tonemap below displays (`wireframe.rs`).
                        if let Err(e) = launch_wireframe(&rig, cur_w, cur_h, accum_count) {
                            bus.emit_render_event(RenderEvent::Fatal(e));
                            break 'render;
                        }
                    }

                    // Skip redundant CUDA RGBA8/HDR tonemap when DLSS-RR owns the display output.
                    let skip_tonemap = should_skip_cuda_tonemap(
                        settings.dlss_rr_on,
                        rr_ptrs.is_some(),
                        launch_aov,
                        settings.split_on,
                        pending_jpeg.is_some(),
                    );
                    if !skip_tonemap {
                        let mut src_ptr = match launch_aov {
                            1 => rig.albedo_f32.cu_deviceptr(),
                            2 => rig.normal_f32.cu_deviceptr(),
                            _ => final_f32_ptr,
                        };
                        let mut dst_ptr = buf_ptrs[buf_idx];
                        let mut exposure = settings.exposure;
                        let mut aov_mode = launch_aov;
                        // The wireframe G-buffer lives in albedo / normal: no A/B split over it.
                        let mut right_ptr: u64 = if settings.split_on && !wireframe {
                            match settings.right_is_aov {
                                1 => rig.albedo_f32.cu_deviceptr(),
                                2 => rig.normal_f32.cu_deviceptr(),
                                _ => rig.color_f32.cu_deviceptr(),
                            }
                        } else {
                            0
                        };
                        let mut split_x: f32 = if settings.split_on && !wireframe {
                            settings.split_x.clamp(0.0, 1.0)
                        } else {
                            -1.0
                        };
                        let mut right_is_aov: i32 = settings.right_is_aov as i32;
                        let mut kernel_args: [*mut c_void; 9] = [
                            (&raw mut src_ptr).cast(),
                            (&raw mut dst_ptr).cast(),
                            (&raw mut w).cast(),
                            (&raw mut h).cast(),
                            (&raw mut exposure).cast(),
                            (&raw mut aov_mode).cast(),
                            (&raw mut right_ptr).cast(),
                            (&raw mut split_x).cast(),
                            (&raw mut right_is_aov).cast(),
                        ];
                        // SAFETY: `rig.tonemap.func` takes `(float4*, uchar4*, u32, u32, f32, u32, float4*, f32, i32)`
                        // and all pointers/buffers remain valid through the single end-of-frame fence.
                        let res = unsafe {
                            cu::cuLaunchKernel(
                                rig.tonemap.func,
                                gx,
                                gy,
                                1,
                                16,
                                16,
                                1,
                                0,
                                rig.stream.cu_stream(),
                                kernel_args.as_mut_ptr(),
                                std::ptr::null_mut(),
                            )
                        };
                        if res != cu::cudaError_enum_CUDA_SUCCESS {
                            bus.emit_render_event(RenderEvent::Fatal(format!(
                                "tonemap cuLaunchKernel failed ({res:?})"
                            )));
                            break 'render;
                        }
                        if let Some(hdr_dsts) = hdr_ptrs {
                            let mut hdr_dst_ptr = hdr_dsts[buf_idx];
                            let mut hdr_args: [*mut c_void; 9] = [
                                (&raw mut src_ptr).cast(),
                                (&raw mut hdr_dst_ptr).cast(),
                                (&raw mut w).cast(),
                                (&raw mut h).cast(),
                                (&raw mut exposure).cast(),
                                (&raw mut aov_mode).cast(),
                                (&raw mut right_ptr).cast(),
                                (&raw mut split_x).cast(),
                                (&raw mut right_is_aov).cast(),
                            ];
                            // SAFETY: `tonemap_f32_to_scrgb_f16` writes `cur_w * cur_h * 8` bytes of
                            // scRGB FP16 into `hdr_dsts[buf_idx]`, valid through the end-of-frame fence.
                            let hdr_res = unsafe {
                                cu::cuLaunchKernel(
                                    rig.tonemap.scrgb_func,
                                    gx,
                                    gy,
                                    1,
                                    16,
                                    16,
                                    1,
                                    0,
                                    rig.stream.cu_stream(),
                                    hdr_args.as_mut_ptr(),
                                    std::ptr::null_mut(),
                                )
                            };
                            if hdr_res != cu::cudaError_enum_CUDA_SUCCESS {
                                bus.emit_render_event(RenderEvent::Fatal(format!(
                                    "tonemap_f32_to_scrgb_f16 cuLaunchKernel failed ({hdr_res:?})"
                                )));
                                break 'render;
                            }
                        }
                    }
                    if defer_exv_denoise_after_tonemap {
                        let _nvtx = crate::nvtx::NvtxRange::new(
                            c"OptiX Denoise (EXV)",
                            crate::nvtx::COLOR_DENOISE,
                        );
                        match run_denoiser(&mut rig, cur_w, cur_h) {
                            Ok(Some(_)) => {
                                denoiser_ran = true;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                rig.denoiser = None;
                                rig.denoiser_failed = true;
                                rig.temporal_has_prev = false;
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "OptiX denoiser disabled for EXV: {e}"
                                )));
                            }
                        }
                    }
                    let overlay_shown = settings.overlay.enabled
                        && (settings.overlay.in_captures || !settings.capture_active);
                    // The display shows the DLSS output (RR owns it, or SR upscales the tonemapped
                    // image): the overlay goes into the output-resolution layer that main.rs
                    // blends after DLSS and its tonemap, never into the render-resolution image.
                    let display_is_dlss = skip_tonemap || (dlss_any && !rr_export);
                    let ovl_out = overlay_out.filter(|_| display_is_dlss);
                    // A layer not drawn this frame must not show a stale overlay.
                    if let Some(o) = overlay_out
                        && !(overlay_shown && ovl_out.is_some())
                    {
                        // SAFETY: `o.ptrs[buf_idx]` holds `width * height` 8-byte texels
                        // (`2 * width * height` u32), alive until the end-of-frame fence.
                        let rc = unsafe {
                            cu::cuMemsetD32Async(
                                o.ptrs[buf_idx],
                                0,
                                2 * o.width as usize * o.height as usize,
                                rig.stream.cu_stream(),
                            )
                        };
                        if rc != cu::cudaError_enum_CUDA_SUCCESS {
                            bus.emit_render_event(RenderEvent::Fatal(format!(
                                "overlay layer clear failed ({rc:?})"
                            )));
                            break 'render;
                        }
                    }
                    if overlay_shown && display_is_dlss && ovl_out.is_none() {
                        report_overlay_status(
                            &bus,
                            &mut overlay_status,
                            Some("overlay waits for its DLSS output-resolution layer".to_owned()),
                        );
                    } else if overlay_shown {
                        // Output resolution under DLSS (depth / motion stay at the render
                        // resolution and are read at the nearest texel), else the frame itself.
                        let (ow, oh, dst8, dst16, dst_ovl) = match ovl_out {
                            Some(o) => (o.width, o.height, 0, 0, o.ptrs[buf_idx]),
                            None => (cur_w, cur_h, buf_ptrs[buf_idx], hdr_ptrs.map_or(0, |p| p[buf_idx]), 0),
                        };
                        let frame = OverlayFrame {
                            w: ow,
                            h: oh,
                            camera: active_camera,
                            projection: settings.camera_projection,
                            filter: settings.overlay,
                            selected: selection.keys(),
                            csg: rig.csg_host.device_pointers(),
                            dst8,
                            dst16,
                            depth: rig.depth_f32.as_ref().map_or(0, DeviceBuffer::cu_deviceptr),
                            motion: rig.motion_f32.as_ref().map_or(0, DeviceBuffer::cu_deviceptr),
                            src_w: cur_w,
                            src_h: cur_h,
                            dst_ovl,
                            history_cut: overlay_history_cut,
                            wire: wireframe && rig.wire_cls_u32.is_some(),
                            wire_line_px: settings.wire_line_px,
                            flight_path: flight_path_overlay.as_deref(),
                            frustum_overlay: frustum_overlay.as_deref(),
                        };
                        overlay_history_cut = false;
                        match run_overlay(
                            &mut rig,
                            &mut overlay_list,
                            &mut contour_provider,
                            &mut axes_provider,
                            &frame,
                        ) {
                            Ok(st) => report_overlay_status(&bus, &mut overlay_status, st),
                            Err(e) => {
                                bus.emit_render_event(RenderEvent::Fatal(e));
                                break 'render;
                            }
                        }
                    }
                    if dlss_any
                        && let (Some(depth_buf), Some(motion_buf)) =
                            (&rig.depth_f32, &rig.motion_f32)
                    {
                        // SAFETY: `depth_buf` and `depth_ptrs[buf_idx]` have `cur_w * cur_h * 4` bytes;
                        // `motion_buf` and `motion_ptrs[buf_idx]` have `cur_w * cur_h * 8` bytes.
                        let (depth_res, motion_res) = unsafe {
                            let d = cu::cuMemcpyDtoDAsync_v2(
                                depth_ptrs[buf_idx],
                                depth_buf.cu_deviceptr(),
                                depth_buf.num_bytes(),
                                rig.stream.cu_stream(),
                            );
                            let m = cu::cuMemcpyDtoDAsync_v2(
                                motion_ptrs[buf_idx],
                                motion_buf.cu_deviceptr(),
                                motion_buf.num_bytes(),
                                rig.stream.cu_stream(),
                            );
                            (d, m)
                        };
                        if depth_res != cu::cudaError_enum_CUDA_SUCCESS
                            || motion_res != cu::cudaError_enum_CUDA_SUCCESS
                        {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "DLSS guide copy failed (depth={depth_res:?}, motion={motion_res:?})"
                            )));
                        }
                    }
                    if rr_export
                        && let Some(rr) = rr_ptrs
                        && let (Some(diff_buf), Some(spec_buf)) =
                            (&rig.diffuse_albedo_f32, &rig.spec_albedo_f32)
                    {
                        let mut c_src = rig.color_f32.cu_deviceptr();
                        let mut d_src = diff_buf.cu_deviceptr();
                        let mut s_src = spec_buf.cu_deviceptr();
                        let mut n_src = rig.normal_f32.cu_deviceptr();
                        let mut c_dst = rr.hdr_color[buf_idx];
                        let mut d_dst = rr.diffuse_albedo[buf_idx];
                        let mut s_dst = rr.spec_albedo[buf_idx];
                        let mut n_dst = rr.normal_rough[buf_idx];
                        let mut pack_args: [*mut c_void; 10] = [
                            (&raw mut c_src).cast(),
                            (&raw mut d_src).cast(),
                            (&raw mut s_src).cast(),
                            (&raw mut n_src).cast(),
                            (&raw mut c_dst).cast(),
                            (&raw mut d_dst).cast(),
                            (&raw mut s_dst).cast(),
                            (&raw mut n_dst).cast(),
                            (&raw mut w).cast(),
                            (&raw mut h).cast(),
                        ];
                        // SAFETY: `pack_dlss_rr_aovs_f16` takes 4 `float4*` inputs, 4 `ushort4*`
                        // outputs (`cur_w * cur_h * 8` bytes each), and `(u32, u32)`; all buffers
                        // remain alive through the single end-of-frame fence.
                        let pack_res = unsafe {
                            cu::cuLaunchKernel(
                                rig.tonemap.pack_rr_func,
                                gx,
                                gy,
                                1,
                                16,
                                16,
                                1,
                                0,
                                rig.stream.cu_stream(),
                                pack_args.as_mut_ptr(),
                                std::ptr::null_mut(),
                            )
                        };
                        if pack_res != cu::cudaError_enum_CUDA_SUCCESS {
                            bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                "DLSS-RR AOV pack kernel failed ({pack_res:?})"
                            )));
                        }
                    }
                }
                if let (Some(prof), Some(slot)) = (rig.gpu_profiler.as_mut(), prof_slot) {
                    prof.mark_frame_end(slot, &rig.stream);
                }

                // Single end-of-frame fence ensuring shared RGBA8 / HDR / DLSS buffers are complete
                // before handing `buf_idx` to the Vulkan/wgpu UI thread.
                if let Err(e) = rig.stream.synchronize() {
                    bus.emit_render_event(RenderEvent::Fatal(format!(
                        "end-of-frame fence sync failed: {e}"
                    )));
                    break 'render;
                }

                // Without the profiler every engine reads 0 ms (reported once at init); a host
                // wall-clock time would cover all passes and is not an RT Core time.
                let (rt_ms, denoise_ms, bloom_ms, tonemap_ms, cuda_compute_ms) =
                    if let Some(prof) = rig.gpu_profiler.as_mut() {
                        let s = prof.poll_completed();
                        (
                            s.rt_cores_ms,
                            s.tensor_cores_ms,
                            s.bloom_ms,
                            s.tonemap_ms,
                            s.cuda_compute_ms(),
                        )
                    } else {
                        (0.0, 0.0, 0.0, 0.0, 0.0)
                    };

                // One sample per frame feeds both the perf CSV and the UI (Flight stats).
                let fence_done = Instant::now();
                let ms = |d: Duration| d.as_secs_f32() * 1000.0;
                let perf_sample = crate::perf_log::PerfSample {
                    host_prep_ms: ms(launch_start.duration_since(frame_start)),
                    launch_to_fence_ms: ms(fence_done.duration_since(launch_start)),
                    frame_work_ms: ms(fence_done.duration_since(frame_start)),
                    rt_ms,
                    denoise_ms,
                    bloom_ms,
                    tonemap_ms,
                    cuda_compute_ms,
                    crowd_step_ms: last_crowd_step_ms,
                    state: crate::perf_log::PerfState {
                        possessed: rig.csg_host.is_possessing(),
                        projection: lp.camera_projection,
                        eye: [lp.cam_pos[0], lp.cam_pos[1], lp.cam_pos[2]],
                        width: lp.width,
                        height: lp.height,
                        spp: lp.spp,
                        bounces: lp.bounces,
                    },
                };
                if perf_log.is_some()
                    && let Some((dir, idx)) = perf_png.as_mut()
                {
                    // After the end-of-frame fence: the display buffer holds this frame.
                    if let Err(e) = write_display_png(
                        buf_ptrs[buf_idx],
                        cur_w,
                        cur_h,
                        &dir.join(format!("frame_{idx:05}.png")),
                        &mut perf_png_buf,
                    ) {
                        bus.emit_render_event(RenderEvent::StatusMessage(format!(
                            "PNG sequence stopped: {e}"
                        )));
                        perf_png = None;
                    } else {
                        *idx += 1;
                    }
                }
                if let Some(log) = perf_log.as_mut()
                    && let Some(mut result) = log.record(perf_sample)
                {
                    if let (Ok(_), Some(img)) = (&result, perf_image.take()) {
                        // After the end-of-frame fence: `color_f32` holds this frame.
                        let n = cur_w as usize * cur_h as usize;
                        let mut rgba = vec![[0.0f32; 4]; n];
                        // SAFETY: the stream was synchronised above; `color_f32` holds at least
                        // `cur_w * cur_h` pixels and `rgba` exactly that many.
                        let rc = unsafe {
                            cu::cuMemcpyDtoH_v2(
                                rgba.as_mut_ptr().cast(),
                                rig.color_f32.cu_deviceptr(),
                                n * std::mem::size_of::<[f32; 4]>(),
                            )
                        };
                        if rc != cu::cudaError_enum_CUDA_SUCCESS {
                            result = Err(format!("bench image readback failed ({rc:?})"));
                        } else if let Err(e) = crate::perf_log::write_pfm(&img, cur_w, cur_h, &rgba)
                        {
                            result = Err(e);
                        }
                    }
                    bus.emit_render_event(RenderEvent::PerfLogWritten(result));
                }

                if let Some((jpeg_path, quality)) = pending_jpeg.take() {
                    let msg = match save_jpeg_from_rgba8(
                        &cuda,
                        &rig.stream,
                        buf_ptrs[buf_idx],
                        cur_w,
                        cur_h,
                        &jpeg_path,
                        quality,
                    ) {
                        Ok(()) => format!("Saved {}", jpeg_path.display()),
                        Err(e) => format!("JPEG failed: {e}"),
                    };
                    bus.emit_render_event(RenderEvent::StatusMessage(msg));
                }

                let rendered_frame_index = frame_index;
                accum_count = accum_count.saturating_add(1);
                frame_index = frame_index.wrapping_add(1);

                if let Some(mut burst) = active_burst.take() {
                    if accum_count >= burst.target_accum {
                        let fidx = burst.current_frame;
                        let exr_name = format!("frame_{fidx:04}.exr");
                        let json_name = format!("frame_{fidx:04}.sdg.json");
                        let exr_path = burst.dir.join(&exr_name);
                        let json_path = burst.dir.join(&json_name);

                        let exr_res = readback_and_write_sdg_exr(
                            &rig,
                            cur_w,
                            cur_h,
                            &exr_path,
                            &mut burst_exr_scratch,
                        );
                        let sdg_cam = CsgGpuHost::build_sdg_camera(
                            &active_camera,
                            settings.camera_projection,
                            cur_w,
                            cur_h,
                        );
                        let json_res = exr_res.and_then(|()| {
                            export_sdg_json_with_backend(
                                &mut rig,
                                &json_path,
                                sdg_cam,
                                fidx,
                                traffic_time,
                                burst.occluder,
                                &fractal,
                            )
                        });
                        match json_res {
                            Ok(outcome) => {
                                if let Some(reason) = &outcome.fallback_reason {
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "SDG Burst frame {fidx}: OptiX occluder failed ({reason}); used CPU"
                                    )));
                                }
                                let used_occ = outcome.occluder;
                                burst.last_active_occluder = used_occ;
                                burst.entries.push(SdgBurstFrameEntry {
                                    burst_index: fidx,
                                    render_frame_index: rendered_frame_index,
                                    time_s: traffic_time,
                                    exr_file: exr_name,
                                    json_file: json_name,
                                    actor_count: outcome.actors,
                                    occluder_used: used_occ.label().to_string(),
                                });
                                burst.current_frame += 1;
                                burst.stepped_current_frame = false;
                                // The next burst frame's motion is relative to this one.
                                prev_camera = active_camera;
                                prev_classic_xforms = rig.classic_xforms;
                                if burst.current_frame >= burst.total_frames {
                                    let manifest = SdgBurstManifest {
                                        schema_version: "1.0".to_string(),
                                        scene_id: rig.csg_host.active_scene_id(),
                                        scene_idx: settings.csg_mode,
                                        variant_idx: settings.csg_asset_idx,
                                        width: cur_w,
                                        height: cur_h,
                                        spp_per_frame: burst
                                            .target_accum
                                            .saturating_mul(launch_spp),
                                        projection: settings.camera_projection.label().to_string(),
                                        requested_occluder: burst.occluder.label().to_string(),
                                        crowd_backend: last_crowd_backend.label().to_string(),
                                        exr_channels: crate::sdg_export::SDG_EXR_CHANNELS
                                            .iter()
                                            .map(|&s| s.to_string())
                                            .collect(),
                                        frames: burst.entries,
                                    };
                                    let manifest_path = burst.dir.join("manifest.json");
                                    match write_sdg_manifest_atomic(&manifest_path, &manifest) {
                                        Ok(()) => {
                                            bus.emit_render_event(RenderEvent::StatusMessage(
                                                format!(
                                                    "Saved SDG Burst ({}f EXR+JSON, {}) -> {}",
                                                    burst.total_frames,
                                                    burst.last_active_occluder.label(),
                                                    burst.dir.display()
                                                ),
                                            ));
                                        }
                                        Err(e) => {
                                            bus.emit_render_event(RenderEvent::StatusMessage(
                                                format!("SDG Burst manifest failed: {e}"),
                                            ));
                                        }
                                    }
                                } else {
                                    bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                        "SDG Burst: {}/{} frames ({})",
                                        burst.current_frame,
                                        burst.total_frames,
                                        burst.last_active_occluder.label()
                                    )));
                                    active_burst = Some(burst);
                                }
                            }
                            Err(e) => {
                                bus.emit_render_event(RenderEvent::StatusMessage(format!(
                                    "SDG Burst aborted at frame {fidx}: {e}"
                                )));
                            }
                        }
                    } else {
                        active_burst = Some(burst);
                    }
                }

                let exv_abort_reason = if let Some(ref mut session) = exv_session {
                    if let Some(bg_err) = session.recorder.last_error() {
                        Some(bg_err)
                    } else if session.recorder.width() != cur_w
                        || session.recorder.height() != cur_h
                    {
                        Some("resolution changed".to_string())
                    } else {
                        let slot_res = if in_shutter_mode {
                            session.recorder.acquire_slot().map(Some)
                        } else {
                            session.recorder.try_acquire_slot()
                        };
                        match slot_res {
                            Ok(Some(mut slot)) => {
                                let routing = session.routing;
                                let use_denoised_for_exv =
                                    routing.beauty_source.is_denoised() && denoiser_ran;
                                session.beauty_denoised =
                                    use_denoised_for_exv && rig.denoised_f32.is_some();
                                let beauty_ptr =
                                    select_exv_beauty_ptr(&rig, use_denoised_for_exv);
                                let step_res = readback_exv_frame(
                                    &rig,
                                    beauty_ptr,
                                    (cur_w, cur_h),
                                    routing,
                                    &mut slot.bufs,
                                )
                                .and_then(|()| {
                                    if routing.needs_sdg_meta() {
                                        let sdg_cam = CsgGpuHost::build_sdg_camera(
                                            &active_camera,
                                            settings.camera_projection,
                                            cur_w,
                                            cur_h,
                                        );
                                        let (sdg_frame, active_occ, fallback_reason) =
                                            extract_sdg_frame_for_exv(
                                                &mut rig,
                                                sdg_cam,
                                                rendered_frame_index,
                                                traffic_time,
                                                session.occluder,
                                                &fractal,
                                            )?;
                                        if let Some(why) = fallback_reason
                                            && !session.sdg_fallback_reported
                                        {
                                            session.sdg_fallback_reported = true;
                                            bus.emit_render_event(RenderEvent::StatusMessage(
                                                format!(
                                                    "EXV SDG metadata: OptiX occluder failed ({why}); using CPU"
                                                ),
                                            ));
                                        }
                                        slot.bufs.sdg_frame = Some(sdg_frame);
                                        slot.bufs.sdg_occluder = active_occ;
                                    } else {
                                        slot.bufs.sdg_frame = None;
                                        slot.bufs.sdg_occluder = None;
                                    }
                                    if let Some(ref mut hv) = session.hybrid_video {
                                        let now_exv = Instant::now();
                                        let frame_dur = if in_shutter_mode {
                                            1.0 / f64::from(session.fps.max(1))
                                        } else {
                                            session
                                                .last_frame_at
                                                .map_or(1.0 / f64::from(session.fps.max(1)), |t| {
                                                    now_exv
                                                        .duration_since(t)
                                                        .as_secs_f64()
                                                        .clamp(1.0 / 240.0, 0.5)
                                                })
                                        };
                                        session.last_frame_at = Some(now_exv);
                                        hv.recorder.push_frame(beauty_ptr, cur_w, frame_dur)?;
                                    }
                                    session.recorder.submit_slot(slot)
                                });
                                step_res.err()
                            }
                            Ok(None) => {
                                session.recorder.note_dropped_frame();
                                None
                            }
                            Err(e) => Some(e),
                        }
                    }
                } else {
                    None
                };
                if let Some(why) = exv_abort_reason {
                    finish_exv_session(&mut exv_session, &bus, Some(&why));
                }

                // Counts of the previous counted launch go out right before this frame's
                // `FrameReady`, so the UI pairs them with it (`is_counters.rs`).
                if let Some(counts) = fresh_is_counts.take() {
                    bus.emit_render_event(RenderEvent::IsCounts(counts));
                }
                let sim_telemetry = rig.csg_host.sample_sim_telemetry(
                    last_crowd_backend,
                    last_crowd_step_ms,
                    crowd_lod,
                    rig.cuda_crowd.as_ref().and_then(|r| r.as_ref().ok()),
                    last_traffic_backend,
                    last_traffic_step_ms,
                    rig.cuda_traffic.as_ref().and_then(|r| r.as_ref().ok()),
                    gpu_camera_composed_this_frame,
                    settings.csg_freeze_pose,
                    step_traffic_now,
                    settings.time_scale * settings.csg_traffic_speed,
                );
                let possess_adas = rig.csg_host.possessed_traffic_vehicle_id().and_then(|vid| {
                    if last_traffic_backend == ActiveTrafficBackend::Cuda {
                        rig.cuda_traffic
                            .as_ref()
                            .and_then(|r| r.as_ref().ok())
                            .and_then(|ct| ct.last_possess_hazard(vid.index()))
                            .map(PossessAdas::from_pod)
                            .or_else(|| rig.csg_host.sample_cpu_possess_adas())
                    } else {
                        rig.csg_host.sample_cpu_possess_adas()
                    }
                });
                let exv_record = exv_telemetry_from(exv_session.as_ref());
                bus.emit_render_event(RenderEvent::FrameReady(Box::new(FrameReady {
                    buf_idx,
                    gen_id: cur_gen,
                    accum_count,
                    total_samples: accum_count.saturating_mul(launch_spp),
                    jitter,
                    rt_ms,
                    denoise_ms,
                    bloom_ms,
                    tonemap_ms,
                    cuda_compute_ms,
                    ser_supported: rig.ser_supported,
                    csg_stats: rig.csg_host.stats(),
                    fast_preview: frame_is_fast_preview,
                    possess_camera: possess_cam_out,
                    possess_adas,
                    rendered_camera: active_camera,
                    sim_telemetry,
                    exv_record,
                    perf: perf_sample,
                    fractal_spin_deg: spin_angle.to_degrees(),
                })));
            }
            finish_exv_session(&mut exv_session, &bus, None);
        })
        .expect("spawn optix-render thread")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdg_aovs_required_covers_both_burst_and_exv_recording() {
        assert!(!sdg_aovs_required(false, false));
        assert!(sdg_aovs_required(true, false));
        assert!(sdg_aovs_required(false, true));
        assert!(sdg_aovs_required(true, true));
    }

    #[test]
    fn will_run_optix_denoiser_disables_under_dlss_and_non_beauty_aovs() {
        let mut s = DemoSettings {
            denoiser_on: true,
            ..DemoSettings::default()
        };
        assert!(will_run_optix_denoiser(&s, false));
        assert!(!will_run_optix_denoiser(&s, true));

        s.dlss_on = true;
        assert!(!will_run_optix_denoiser(&s, false));
        s.dlss_on = false;

        s.dlss_rr_on = true;
        assert!(!will_run_optix_denoiser(&s, false));
        s.dlss_rr_on = false;

        s.aov_mode = 1;
        assert!(!will_run_optix_denoiser(&s, false));
        s.aov_mode = 0;

        s.display_mode = crate::wireframe::DisplayMode::Wireframe;
        assert!(!will_run_optix_denoiser(&s, false));
    }

    #[test]
    fn should_run_optix_denoiser_for_frame_covers_interactive_and_exv_modes() {
        use crate::exv_export::ExvBeautySource;

        // Default: `exv_routing.beauty_source = OptixDenoised`, `ai_mode = Off`.
        let mut s = DemoSettings::default();
        assert_eq!(s.exv_routing.beauty_source, ExvBeautySource::OptixDenoised);

        // 1. Viewport AI = Off
        s.set_ai_mode(AiMode::Off);
        assert!(!should_run_optix_denoiser_for_frame(&s, false, false));
        assert!(should_run_optix_denoiser_for_frame(&s, false, true));
        s.exv_routing.beauty_source = ExvBeautySource::RawLinear;
        assert!(!should_run_optix_denoiser_for_frame(&s, false, true));
        s.exv_routing.beauty_source = ExvBeautySource::OptixDenoised;

        // 2. Viewport AI = OptiX
        s.set_ai_mode(AiMode::Optix);
        assert!(should_run_optix_denoiser_for_frame(&s, false, false));
        assert!(should_run_optix_denoiser_for_frame(&s, false, true));
        // Even with `RawLinear`, viewport OptiX still runs for display (EXV reads `color_f32`).
        s.exv_routing.beauty_source = ExvBeautySource::RawLinear;
        assert!(should_run_optix_denoiser_for_frame(&s, false, true));
        s.exv_routing.beauty_source = ExvBeautySource::OptixDenoised;

        // 3. Viewport AI = DLSS SR
        s.set_ai_mode(AiMode::DlssSr);
        assert!(
            !should_run_optix_denoiser_for_frame(&s, false, false),
            "no extra denoiser work when not recording EXV under DLSS SR"
        );
        assert!(
            should_run_optix_denoiser_for_frame(&s, false, true),
            "EXV recording must denoise Beauty under DLSS SR when OptixDenoised"
        );
        s.exv_routing.beauty_source = ExvBeautySource::RawLinear;
        assert!(!should_run_optix_denoiser_for_frame(&s, false, true));
        s.exv_routing.beauty_source = ExvBeautySource::OptixDenoised;

        // 4. Viewport AI = DLSS RR (both flag and active RR buffer ptrs)
        s.set_ai_mode(AiMode::DlssRr);
        assert!(
            !should_run_optix_denoiser_for_frame(&s, true, false),
            "no extra denoiser work when not recording EXV under DLSS RR"
        );
        assert!(
            should_run_optix_denoiser_for_frame(&s, true, true),
            "EXV recording must run OptiX AI denoiser for Beauty under DLSS RR"
        );
        assert!(should_run_optix_denoiser_for_frame(&s, false, true));
        s.exv_routing.beauty_source = ExvBeautySource::RawLinear;
        assert!(!should_run_optix_denoiser_for_frame(&s, true, true));
        s.exv_routing.beauty_source = ExvBeautySource::OptixDenoised;

        // 5. Non-Beauty AOVs and Wireframe never run OptiX denoiser even during EXV recording.
        s.aov_mode = 1;
        assert!(!should_run_optix_denoiser_for_frame(&s, true, true));
        s.aov_mode = 0;
        s.display_mode = crate::wireframe::DisplayMode::Wireframe;
        assert!(!should_run_optix_denoiser_for_frame(&s, true, true));
    }

    #[test]
    fn filigree_omm_bake_produces_valid_four_state_coverage() {
        let level = 5u32;
        let bytes = bake_filigree_omm_bytes(level).expect("bake filigree OMM");
        // 2 shared micromaps * (4^5 = 1024 micro-tris) * 2 bits / 8 = 512 bytes
        assert_eq!(bytes.len(), 512);
        let mut counts = [0u32; 4];
        for b in &bytes {
            for shift in [0, 2, 4, 6] {
                counts[((b >> shift) & 0x3) as usize] += 1;
            }
        }
        assert_eq!(counts.iter().sum::<u32>(), 2048);
        // Both definitive states must dominate so hardware OMM skips the vast majority of any-hit calls.
        assert!(counts[0] > 300, "expected substantial transparent cutouts: {counts:?}");
        assert!(counts[1] > 100, "expected substantial opaque filigree struts: {counts:?}");
        assert!(
            counts[2] + counts[3] > 0,
            "expected unknown boundary micro-tris for pixel-exact edges: {counts:?}"
        );
    }

    #[test]
    fn filigree_band_geometry_and_sdf_borders() {
        let tris = build_filigree_band_tris(2.15, 0.45, 24);
        assert_eq!(tris.len(), 24 * 6);
        // Top and bottom borders are solid (<= 0), empty pocket inside center ring is transparent (> 0).
        assert!(filigree_sdf(0.5, 0.02) < 0.0);
        assert!(filigree_sdf(0.5, 0.98) < 0.0);
        assert!(filigree_sdf(0.5, 0.5) > 0.0);
    }

    #[test]
    fn ias_build_opts_enables_update_and_disables_compaction() {
        let opts = ias_build_opts();
        assert!(opts.allow_update, "persistent IAS requires allow_update = true");
        assert!(!opts.compact, "Accel::instances_into requires compact = false");
        assert!(opts.prefer_fast_trace);
    }

    /// The pipeline stack is sized from the linked programs' reported needs by the
    /// `optixUtilComputeStackSizes` formula, with no direct-callable stack.
    #[test]
    #[ignore = "GPU"]
    fn pipeline_stack_follows_the_linked_programs() {
        let cuda = CudaContext::new(0).expect("CUDA context on device 0");
        cuda.bind_to_thread().expect("bind CUDA context");
        let stream = cuda.default_stream();
        let optix_ctx = DeviceContext::new(&cuda, None, 0, false).expect("OptiX context");
        let (_pipeline, _sbt, _probe_sbt, _sdg_sbt, _sun_bake_sbt, needs) =
            initial_pipeline(&optix_ctx, &stream).expect("raytracer pipeline");
        let stack = needs
            .compute(PIPELINE_MAX_TRACE_DEPTH, 0, 0)
            .expect("stack sizes");
        eprintln!(
            "raytracer.cu stack needs: {needs:?}; continuation {} B, direct {} / {} B",
            stack.continuation, stack.direct_from_traversal, stack.direct_from_state
        );
        assert!(needs.css_rg > 0, "raygen keeps state across optixTrace: {needs:?}");
        assert_eq!(
            stack.continuation,
            needs.css_rg
                + needs
                    .css_ch
                    .max(needs.css_ms)
                    .max(needs.css_is + needs.css_ah)
        );
        assert_eq!((stack.direct_from_traversal, stack.direct_from_state), (0, 0));
    }

    #[test]
    fn launch_params_abi_size_and_offsets_match_cuda() {
        assert_eq!(std::mem::size_of::<LaunchParams>(), 752);
        assert_eq!(std::mem::align_of::<LaunchParams>(), 8);
        assert_eq!(std::mem::offset_of!(LaunchParams, csg_compounds), 480);
        assert_eq!(std::mem::offset_of!(LaunchParams, csg_instances), 536);
        assert_eq!(std::mem::offset_of!(LaunchParams, csg_instance_count), 544);
        assert_eq!(std::mem::offset_of!(LaunchParams, csg_flags), 556);
        assert_eq!(std::mem::offset_of!(LaunchParams, csg_wetness), 560);
        assert_eq!(std::mem::offset_of!(LaunchParams, camera_projection), 568);
        assert_eq!(std::mem::offset_of!(LaunchParams, probe_grid_wh), 572);
        assert_eq!(std::mem::offset_of!(LaunchParams, probe_candidates), 576);
        assert_eq!(std::mem::offset_of!(LaunchParams, probe_samples), 584);
        assert_eq!(std::mem::offset_of!(LaunchParams, csg_prev_xforms), 592);
        assert_eq!(std::mem::offset_of!(LaunchParams, out_semantic_u32), 600);
        assert_eq!(std::mem::offset_of!(LaunchParams, out_instance_u32), 608);
        assert_eq!(std::mem::offset_of!(LaunchParams, sdg_ray_queries), 616);
        assert_eq!(std::mem::offset_of!(LaunchParams, sdg_ray_results), 624);
        assert_eq!(std::mem::offset_of!(LaunchParams, sdg_ray_count), 632);
        assert_eq!(std::mem::offset_of!(LaunchParams, classic_motion_count), 636);
        assert_eq!(std::mem::offset_of!(LaunchParams, classic_motion), 640);
        assert_eq!(std::mem::offset_of!(LaunchParams, csg_instance_text), 680);
        assert_eq!(std::mem::offset_of!(LaunchParams, csg_sign_text_bytes), 688);
        assert_eq!(std::mem::offset_of!(LaunchParams, csg_sign_text_len), 696);
        assert_eq!(std::mem::offset_of!(LaunchParams, ocean_cascades_ptr), 704);
        assert_eq!(std::mem::offset_of!(LaunchParams, cache_desc_ptr), 712);
        assert_eq!(std::mem::offset_of!(LaunchParams, ocean_params_a), 720);
        assert_eq!(std::mem::offset_of!(LaunchParams, ocean_params_b), 736);
        assert_eq!(std::mem::offset_of!(LaunchParams, env_from_lo), 192);
        assert_eq!(std::mem::offset_of!(LaunchParams, env_from_hi), 384);
        assert_eq!(std::mem::size_of::<GpuProbeCandidate>(), 64);
        assert_eq!(std::mem::size_of::<GpuSdgRayQuery>(), 32);
    }

    fn classic_with(xforms: &[[f32; 12]], ids: &[u32]) -> ClassicXforms {
        let mut c = ClassicXforms {
            len: xforms.len(),
            ..ClassicXforms::default()
        };
        c.xforms[..xforms.len()].copy_from_slice(xforms);
        c.ids[..ids.len()].copy_from_slice(ids);
        c
    }

    fn apply_3x4(m: &[f32; 12], p: glam::Vec3) -> glam::Vec3 {
        glam::Vec3::new(
            m[0] * p.x + m[1] * p.y + m[2] * p.z + m[3],
            m[4] * p.x + m[5] * p.y + m[6] * p.z + m[7],
            m[8] * p.x + m[9] * p.y + m[10] * p.z + m[11],
        )
    }

    /// GPU:D03: the classic motion transform takes a point on the moved instance this frame back
    /// to where the same surface point was in the history frame (what `raytracer.cu` projects
    /// with the previous camera); static instances get the identity.
    #[test]
    fn classic_motion_maps_current_hit_to_previous_pose() {
        let floor = IDENTITY_3X4;
        let fractal_prev = fractal_instance_transform([1.0, 2.0, -3.0], [10.0, 20.0, 30.0], 1.5);
        let fractal_cur = fractal_instance_transform([4.0, 1.0, 0.5], [15.0, 50.0, -5.0], 1.5);
        let sphere_prev = [0.3, 0.0, 0.0, 2.0, 0.0, 0.3, 0.0, 1.0, 0.0, 0.0, 0.3, -1.0];
        let sphere_cur = [0.3, 0.0, 0.0, 1.5, 0.0, 0.3, 0.0, 1.2, 0.0, 0.0, 0.3, -0.4];
        let ids = [0, 1 | (1 << CLASSIC_SLOT_SHIFT), 2 | (0x7A << 8) | (2 << CLASSIC_SLOT_SHIFT)];
        let prev = classic_with(&[floor, fractal_prev, sphere_prev], &ids);
        let cur = classic_with(&[floor, fractal_cur, sphere_cur], &ids);

        let mut table = [[f32::NAN; 12]; CLASSIC_MOTION_SLOTS];
        assert_eq!(cur.motion_to(&prev, &mut table), 3);
        assert_eq!(table[0], IDENTITY_3X4);
        for (slot, (p, c)) in [(1, (fractal_prev, fractal_cur)), (2, (sphere_prev, sphere_cur))] {
            for obj in [glam::Vec3::new(0.2, -0.7, 0.9), glam::Vec3::new(-1.1, 0.4, 0.05)] {
                let hit_now = apply_3x4(&c, obj);
                let was = apply_3x4(&p, obj);
                let mapped = apply_3x4(&table[slot], hit_now);
                assert!((mapped - was).length() < 1e-4, "slot {slot}: {mapped} vs {was}");
            }
        }
        // No movement -> identity (zero object motion).
        let mut still = [[f32::NAN; 12]; CLASSIC_MOTION_SLOTS];
        assert_eq!(cur.motion_to(&cur, &mut still), 3);
        for m in &still[..3] {
            for (a, b) in m.iter().zip(IDENTITY_3X4.iter()) {
                assert!((a - b).abs() < 1e-5);
            }
        }
    }

    /// Without matching history (instance list changed, first frame) or with a singular current
    /// transform there is no object motion, never a garbage transform.
    #[test]
    fn classic_motion_without_matching_history_is_identity() {
        let a = fractal_instance_transform([1.0, 0.0, 0.0], [0.0, 30.0, 0.0], 1.0);
        let b = fractal_instance_transform([2.0, 0.0, 0.0], [0.0, 60.0, 0.0], 1.0);
        let cur = classic_with(&[IDENTITY_3X4, b], &[0, 1 | (1 << CLASSIC_SLOT_SHIFT)]);
        let mut table = [[f32::NAN; 12]; CLASSIC_MOTION_SLOTS];

        assert_eq!(cur.motion_to(&ClassicXforms::default(), &mut table), 2);
        assert_eq!(&table[..2], &[IDENTITY_3X4; 2]);

        let other_ids = classic_with(&[IDENTITY_3X4, a], &[0, 3 | (1 << CLASSIC_SLOT_SHIFT)]);
        assert_eq!(cur.motion_to(&other_ids, &mut table), 2);
        assert_eq!(table[1], IDENTITY_3X4);

        let singular = classic_with(&[[0.0; 12]], &[1]);
        let prev = classic_with(&[a], &[1]);
        assert_eq!(singular.motion_to(&prev, &mut table), 1);
        assert_eq!(table[0], IDENTITY_3X4);
    }

    /// The motion history moves with every published interactive frame, never on shutter
    /// subframes, and not per accumulated launch of an SDG burst frame.
    #[test]
    fn motion_history_commits_only_on_published_non_burst_frames() {
        assert!(commits_motion_history(true, false));
        assert!(!commits_motion_history(false, false));
        assert!(!commits_motion_history(true, true));
        assert!(!commits_motion_history(false, true));
    }

    /// The classic slot index fits the 8 bits `raytracer.cu` decodes and leaves the slot kind
    /// (bits 0..8) and hue (bits 8..16) intact; OptiX ids are limited to 28 bits.
    #[test]
    fn classic_slot_encoding_fits_instance_id() {
        let max_layout = 2 + MAX_SATELLITES + 2;
        assert!(max_layout <= CLASSIC_MOTION_SLOTS);
        let id = 2 | (0xFF << 8) | (((CLASSIC_MOTION_SLOTS - 1) as u32) << CLASSIC_SLOT_SHIFT);
        assert_eq!(id & 0xFF, 2);
        assert_eq!((id >> 8) & 0xFF, 0xFF);
        assert_eq!(((id >> CLASSIC_SLOT_SHIFT) & 0xFF) as usize, CLASSIC_MOTION_SLOTS - 1);
        assert!(id < (1 << 28));
    }

    #[test]
    fn optix_batched_occluder_classifies_visible_self_and_world() {
        let p_vis = ActorVec3::new(1.0, 2.0, 3.0);
        let p_self = ActorVec3::new(4.0, 5.0, 6.0);
        let p_world = ActorVec3::new(7.0, 8.0, 9.0);
        let uid = 700_042u32;
        let keys = [
            (uid, p_vis.x.to_bits(), p_vis.y.to_bits(), p_vis.z.to_bits()),
            (uid, p_self.x.to_bits(), p_self.y.to_bits(), p_self.z.to_bits()),
            (
                uid,
                p_world.x.to_bits(),
                p_world.y.to_bits(),
                p_world.z.to_bits(),
            ),
        ];
        let blockers = [u32::MAX, uid, 12345u32];
        let occ = OptixBatchedOccluder::from_pairs(&keys, &blockers);
        let eye = ActorVec3::new(0.0, 1.6, 0.0);
        assert_eq!(occ.test_visibility(eye, p_vis, 0.08, uid), KeypointVis::Visible);
        assert_eq!(
            occ.test_visibility(eye, p_self, 0.08, uid),
            KeypointVis::SelfOccluded
        );
        assert_eq!(
            occ.test_visibility(eye, p_world, 0.08, uid),
            KeypointVis::OccludedWorld
        );
    }

    #[test]
    fn cryptomatte_murmur3_produces_valid_non_nan_f32_ids() {
        fn murmur3_32_3u(k0: u32, k1: u32, k2: u32) -> u32 {
            let (c1, c2) = (0xcc9e_2d51u32, 0x1b87_3593u32);
            let mut h = 0u32;
            for mut k in [k0, k1, k2] {
                k = k.wrapping_mul(c1).rotate_left(15).wrapping_mul(c2);
                h ^= k;
                h = h.rotate_left(13).wrapping_mul(5).wrapping_add(0xe654_6b64);
            }
            h ^= 12;
            h ^= h >> 16;
            h = h.wrapping_mul(0x85eb_ca6b);
            h ^= h >> 13;
            h = h.wrapping_mul(0xc2b2_ae35);
            h ^ (h >> 16)
        }
        for i in 0..2048u32 {
            let h = murmur3_32_3u(i, i.wrapping_mul(7), i & 31);
            let mut exp = (h >> 23) & 0xFF;
            if exp == 0 || exp == 255 {
                exp ^= 1;
            }
            let id_f32 = f32::from_bits((exp << 23) | (h & 0x007F_FFFF));
            assert!(id_f32.is_normal(), "Cryptomatte ID must never be NaN/Inf/denormal/zero");
        }
    }

    #[test]
    fn fractal_instance_transform_builds_exact_trs_matrix() {
        // Default identity TRS
        let id = fractal_instance_transform([0.0, 0.0, 0.0], [0.0, 0.0, 0.0], 1.0);
        assert_eq!(id, [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);

        // Pure translation
        let tr = fractal_instance_transform([12.5, -3.25, 44.0], [0.0, 0.0, 0.0], 1.0);
        assert_eq!([tr[3], tr[7], tr[11]], [12.5, -3.25, 44.0]);

        // Uniform scale clamps to [0.05, 50.0] and determinant equals scale^3
        for (raw_s, expect_s) in [(0.001_f32, 0.05_f32), (0.05, 0.05), (3.5, 3.5), (50.0, 50.0), (200.0, 50.0)] {
            let m = fractal_instance_transform([1.0, 2.0, 3.0], [25.0, -40.0, 65.0], raw_s);
            let mat3 = glam::Mat3::from_cols(
                glam::Vec3::new(m[0], m[4], m[8]),
                glam::Vec3::new(m[1], m[5], m[9]),
                glam::Vec3::new(m[2], m[6], m[10]),
            );
            let det = mat3.determinant();
            let expect_det = expect_s * expect_s * expect_s;
            assert!(
                (det - expect_det).abs() <= expect_det * 1e-4 + 1e-5,
                "det={det}, expected={expect_det} for scale={raw_s}"
            );
        }

        // Combined T * R_z * R_y * R_x * S exact point mapping
        let t = [10.0_f32, -4.0, 22.5];
        let r = [30.0_f32, 45.0, -60.0];
        let s = 2.5_f32;
        let m = fractal_instance_transform(t, r, s);
        let p_obj = glam::Vec3::new(0.7, -1.1, 0.4);
        let got = glam::Vec3::new(
            m[0] * p_obj.x + m[1] * p_obj.y + m[2] * p_obj.z + m[3],
            m[4] * p_obj.x + m[5] * p_obj.y + m[6] * p_obj.z + m[7],
            m[8] * p_obj.x + m[9] * p_obj.y + m[10] * p_obj.z + m[11],
        );
        let expected = glam::Vec3::from_array(t)
            + glam::Mat3::from_rotation_z(r[2].to_radians())
                * (glam::Mat3::from_rotation_y(r[1].to_radians())
                    * (glam::Mat3::from_rotation_x(r[0].to_radians()) * (p_obj * s)));
        assert!(
            (got - expected).length() < 1e-4,
            "got={got:?}, expected={expected:?}"
        );
    }

    #[test]
    fn satellite_transform_inherits_fractal_trs_and_defaults_match() {
        let sat_local = [0.4, 0.0, 0.0, 3.5, 0.0, 0.4, 0.0, 0.6, 0.0, 0.0, 0.4, -1.2];
        let id = fractal_instance_transform([0.0, 0.0, 0.0], [0.0, 0.0, 0.0], 1.0);
        assert_eq!(compose_affine_3x4(id, sat_local), sat_local);

        let parent = fractal_instance_transform([10.0, -4.0, 22.5], [20.0, 45.0, -35.0], 2.5);
        let world = compose_affine_3x4(parent, sat_local);
        let apply = |m: [f32; 12], p: glam::Vec3| {
            glam::Vec3::new(
                m[0] * p.x + m[1] * p.y + m[2] * p.z + m[3],
                m[4] * p.x + m[5] * p.y + m[6] * p.z + m[7],
                m[8] * p.x + m[9] * p.y + m[10] * p.z + m[11],
            )
        };
        let p_sphere = glam::Vec3::new(0.6, -0.8, 0.0);
        let got = apply(world, p_sphere);
        let expected = apply(parent, apply(sat_local, p_sphere));
        assert!(
            (got - expected).length() < 1e-4,
            "got={got:?}, expected={expected:?}"
        );

        let d = DemoSettings::default();
        assert_eq!(d.bulb_iter, 24);
        assert_eq!(d.bulb_theta_mult, 0.68);
        assert_eq!(d.bulb_theta_phase, 15.0);
        assert_eq!(d.bulb_phi_phase, 40.0);
        assert_eq!(d.detail_eps, 0.00004);
        assert_eq!(d.norm_eps, 0.00008);
        assert_eq!(d.march_steps, 512);
        assert_eq!(d.fudge, 1.0);
        assert_eq!(d.bounces, 4);
        assert_eq!(d.metallic, 0.96);
        assert_eq!(d.roughness, 0.28);
        assert_eq!(d.trap_scale, 0.30);
        assert!(d.sat_orbit);
        assert_eq!(d.sat_count, 19);
        assert_eq!(d.sat_seed, 700);
        assert_eq!(d.sat_size_min, 0.060);
        assert_eq!(d.sat_size_max, 0.725);
        assert_eq!(d.sat_orbit_min, 3.25);
        assert_eq!(d.sat_orbit_max, 4.50);
    }

    #[test]
    fn ped_safety_params_parse_from_csg_crowd_defines() {
        let p = ped_safety_params().expect("crowd_steer_cuh_defines must contain all ped safety macros");
        assert!(p.body_radius_m > 0.0 && p.body_radius_m < 1.0);
        assert!(p.brake_lookahead_m > p.body_radius_m);
        assert!(p.brake_half_width_m > 0.0);
        assert!(p.veh_half_width_m > 0.5);
        assert!(p.veh_avoid_margin_m > p.veh_stop_dist_m);
        assert!(p.veh_stop_dist_m > p.veh_contact_pad_m);
        assert!(p.veh_into_contact_dot > 0.0 && p.veh_into_contact_dot < 1.0);
        assert!(p.level_tolerance_m > 0.0);
        assert_ne!(p.intent_yield_stop_flag, 0);
    }

    #[test]
    fn save_jpeg_preserves_accum_count_when_max_accum_is_zero() {
        assert_eq!(clamp_accum_for_jpeg(128, 0), 128);
        assert_eq!(clamp_accum_for_jpeg(0, 0), 0);
        assert_eq!(clamp_accum_for_jpeg(256, 256), 255);
        assert_eq!(clamp_accum_for_jpeg(300, 256), 255);
        assert_eq!(clamp_accum_for_jpeg(42, 256), 42);
        assert_eq!(clamp_accum_for_jpeg(5, 1), 0);
    }

    #[test]
    fn ias_classic_state_ignores_sat_angle_and_fractal_when_classic_hidden() {
        let mut s = DemoSettings {
            csg_mode: 1,
            csg_show_fractal: false,
            sat_on: true,
            sat_orbit: true,
            sat_count: 8,
            auto_rotate: true,
            ..Default::default()
        };

        let st_a = compute_ias_classic_state(&s, 0.0, 0.0);
        s.fractal_translate = [10.0, 5.0, -3.0];
        s.rot_y = 90.0;
        let st_b = compute_ias_classic_state(&s, 2.5, 7.25);
        assert_eq!(st_a, IasClassicState::Hidden);
        assert_eq!(
            st_a, st_b,
            "changing sat_angle or fractal_transform while !show_classic must cause 0 IAS rebuilds"
        );

        s.csg_show_fractal = true;
        let st_c = compute_ias_classic_state(&s, 0.0, 0.0);
        let st_d = compute_ias_classic_state(&s, 0.0, 1.5);
        assert_ne!(st_c, IasClassicState::Hidden);
        assert_ne!(st_c, st_d);
    }

    #[test]
    fn ias_classic_state_carries_every_build_input_and_zeroes_idle_orbit_phase() {
        let s = DemoSettings {
            csg_mode: 0,
            sat_on: false,
            sat_count: 8,
            sat_seed: 7,
            neon_on: true,
            omm_mode: 2,
            ..Default::default()
        };
        let IasClassicState::Visible {
            sat_seed,
            neon_on,
            omm_mode,
            sat_angle,
            sat_size,
            fractal_transform,
            ..
        } = compute_ias_classic_state(&s, 0.0, 3.0)
        else {
            panic!("classic stage must be visible in csg_mode 0");
        };
        assert_eq!((sat_seed, neon_on, omm_mode), (7, true, 2));
        assert_eq!(sat_size, [s.sat_size_min, s.sat_size_max]);
        assert_eq!(sat_angle, 0.0, "no visible satellite, so the orbit clock must not key the IAS");
        assert_eq!(
            fractal_transform,
            fractal_instance_transform(s.fractal_translate, [s.rot_x, s.rot_y, s.rot_z], s.obj_scale)
        );
    }

    #[test]
    fn dlss_quality_table_ids_are_unique_and_unknown_ids_select_quality() {
        let mut ids: Vec<u32> = DLSS_QUALITY_MODES.iter().map(|m| m.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), DLSS_QUALITY_MODES.len());
        assert_eq!(DLSS_QUALITY_MODES[DLSS_QUALITY_DEFAULT_IDX].label, "Quality");
        for (idx, m) in DLSS_QUALITY_MODES.iter().enumerate() {
            assert_eq!(dlss_quality_index(m.id), idx);
        }
        // Id 4 (`UltraQuality`) is unsupported by the DLSS 3.x+ runtime.
        assert_eq!(dlss_quality_index(4), DLSS_QUALITY_DEFAULT_IDX);
        assert_eq!(dlss_quality_index(u32::MAX), DLSS_QUALITY_DEFAULT_IDX);
    }

    #[test]
    fn time_scale_and_shutter_clamps_follow_the_shared_limits() {
        let fast = DemoSettings {
            time_scale: 100.0,
            record_shutter_subframes: 99,
            ..Default::default()
        };
        assert_eq!(fast.clamped_time_scale(), TIME_SCALE_MAX);
        assert_eq!(fast.shutter_subframes(), SHUTTER_SUBFRAMES_MAX);
        let slow = DemoSettings {
            time_scale: 0.0,
            record_shutter_subframes: 0,
            ..Default::default()
        };
        assert_eq!(slow.clamped_time_scale(), TIME_SCALE_MIN);
        assert_eq!(slow.shutter_subframes(), 1);
    }

    #[test]
    fn denoiser_is_not_recreated_after_temporal_downgrade_or_failure() {
        // Temporal requested, driver downgraded to Aov: the live denoiser is kept (the old check
        // compared against the running model and rebuilt it every frame).
        assert!(!denoiser_needs_create(true, false, true, true));
        // A failed creation is not retried every frame for the same request.
        assert!(!denoiser_needs_create(false, true, true, true));
        // Changing the request retries, also after a failure.
        assert!(denoiser_needs_create(true, false, true, false));
        assert!(denoiser_needs_create(false, true, false, true));
        // First use (and after a resize) creates.
        assert!(denoiser_needs_create(false, false, false, false));
    }

    #[test]
    fn sdg_burst_pauses_every_per_frame_accumulation_restart() {
        let s = DemoSettings {
            csg_mode: 0,
            auto_rotate: true,
            sat_on: true,
            sat_orbit: true,
            sat_count: 4,
            ..Default::default()
        };
        assert_eq!(classic_animation(&s, false), (true, true));
        assert_eq!(classic_animation(&s, true), (false, false));
        assert!(dlss_jitter_active(true, 0, false));
        assert!(!dlss_jitter_active(true, 0, true));
        assert!(!dlss_jitter_active(true, 1, false));
        // Hidden classic stage never animates.
        let hidden = DemoSettings {
            csg_mode: 1,
            csg_show_fractal: false,
            ..s
        };
        assert_eq!(classic_animation(&hidden, false), (false, false));
    }

    #[test]
    fn sky_crossfade_packs_each_sky_with_its_own_parameters() {
        let env = EnvSettings {
            cloud_cover: 0.7,
            cloud_density: 1.3,
            ..Default::default()
        };
        let day = env.pack(0);
        let nebula = env.pack(3);
        assert_ne!(day, [0.0; 8]);
        assert_ne!(nebula, day);
        // Day -> Coastal Night: the fading Day sky keeps its clouds in `env_from`.
        assert_eq!(env.pack_crossfade(0, 8, 0.5), (env.pack(8), day));
        assert_eq!(env.pack_crossfade(8, 0, 0.5), (day, env.pack(8)));
        // RND:R10: two parameterised skies each keep their own block for the whole fade.
        assert_eq!(env.pack_crossfade(3, 0, 0.5), (day, nebula));
        // Outside the fade window only the target is evaluated and `env_from` is zero.
        for blend in [0.0, 1.0, f32::NAN] {
            assert_eq!(env.pack_crossfade(3, 0, blend), (day, [0.0; 8]));
        }
        assert_eq!(env.pack_crossfade(0, 0, 0.5), (day, [0.0; 8]));
    }

    #[test]
    fn ias_classic_state_ignores_mesh_segments_unless_mesh_glass_is_visible() {
        let analytic = DemoSettings {
            csg_mode: 0,
            sat_on: true,
            glass_analytic: true,
            sat_u_segs: 24,
            sat_v_segs: 36,
            ..Default::default()
        };
        let dragged = DemoSettings {
            sat_u_segs: 48,
            sat_v_segs: 64,
            ..analytic
        };
        assert_eq!(
            compute_ias_classic_state(&analytic, 0.0, 0.0),
            compute_ias_classic_state(&dragged, 0.0, 0.0),
            "segment sliders must not rebuild the IAS while the glass is analytic"
        );
        let mesh = DemoSettings {
            glass_analytic: false,
            ..analytic
        };
        let mesh_dragged = DemoSettings {
            glass_analytic: false,
            ..dragged
        };
        assert_ne!(
            compute_ias_classic_state(&mesh, 0.0, 0.0),
            compute_ias_classic_state(&mesh_dragged, 0.0, 0.0),
            "mesh glass must rebuild the IAS when its GAS changes"
        );
    }

    #[test]
    fn probe_ias_build_opts_disable_compaction() {
        let opts = probe_ias_build_opts();
        assert!(!opts.compact, "throwaway probe IAS must not pay for compaction");
        assert!(opts.prefer_fast_trace);
    }

    #[test]
    fn crowd_lod_change_uses_cuda_for_explicit_cuda_even_when_not_frozen() {
        assert!(crowd_lod_refresh_on_cuda(CrowdBackend::Cuda, false));
        assert!(crowd_lod_refresh_on_cuda(CrowdBackend::Cuda, true));
        assert!(crowd_lod_refresh_on_cuda(CrowdBackend::Auto, true));
        assert!(!crowd_lod_refresh_on_cuda(CrowdBackend::Auto, false));
        assert!(!crowd_lod_refresh_on_cuda(CrowdBackend::Cpu, true));
    }

    #[test]
    fn hot_reload_shader_path_does_not_depend_on_working_directory() {
        let path = std::path::Path::new(RAYTRACER_CU_PATH);
        assert!(path.is_absolute(), "{RAYTRACER_CU_PATH} must be absolute");
        assert!(path.is_file(), "{RAYTRACER_CU_PATH} must exist");
    }

    #[test]
    fn dlss_rr_skips_redundant_cuda_tonemap_only_when_rr_owns_display() {
        assert!(should_skip_cuda_tonemap(true, true, 0, false, false));
        assert!(!should_skip_cuda_tonemap(false, true, 0, false, false));
        assert!(!should_skip_cuda_tonemap(true, false, 0, false, false));
        assert!(!should_skip_cuda_tonemap(true, true, 1, false, false));
        assert!(!should_skip_cuda_tonemap(true, true, 0, true, false));
        assert!(!should_skip_cuda_tonemap(true, true, 0, false, true));
    }

    #[test]
    fn camera_record_roundtrips_with_csg_pose_basis() {
        let eye = csg_core::Vec3::new(12.5, 1.75, -8.25);
        let forward = csg_core::Vec3::new(0.4, -0.2, 0.9).norm();
        let up = csg_core::Vec3::new(0.1, 0.98, 0.15).norm();
        let vfov_deg = 68.0;
        let pose = csg_scene::CameraPose {
            eye,
            forward,
            up,
            vfov_deg,
        };
        let expected = csg_pose_to_camera_frame(pose);
        let q = csg_scene::camera_gpu::basis_quat(forward, up);
        let rec = CameraRecordPod {
            eye: [eye.x, eye.y, eye.z],
            vfov_deg,
            q,
            prev_eye: [eye.x, eye.y, eye.z],
            fault: CAM_FAULT_NONE,
            prev_q: q,
        };
        let actual = camera_record_to_camera_frame(&rec);
        for i in 0..3 {
            assert!((actual.eye[i] - expected.eye[i]).abs() < 1e-5);
            assert!((actual.fwd[i] - expected.fwd[i]).abs() < 1e-5);
            assert!((actual.right[i] - expected.right[i]).abs() < 1e-5);
            assert!((actual.up[i] - expected.up[i]).abs() < 1e-5);
        }
        assert!((actual.tan_half_fov - expected.tan_half_fov).abs() < 1e-5);
    }

    #[test]
    fn ai_mode_cycle_skips_unavailable_middle_and_tail_slots_in_both_directions() {
        let cases: &[(AiCapabilities, &[AiMode])] = &[
            (
                AiCapabilities { dlss_sr: false, dlss_rr: false },
                &[AiMode::Off, AiMode::Optix],
            ),
            (
                AiCapabilities { dlss_sr: true, dlss_rr: false },
                &[AiMode::Off, AiMode::Optix, AiMode::DlssSr],
            ),
            (
                AiCapabilities { dlss_sr: false, dlss_rr: true },
                &[AiMode::Off, AiMode::Optix, AiMode::DlssRr],
            ),
            (
                AiCapabilities { dlss_sr: true, dlss_rr: true },
                &[AiMode::Off, AiMode::Optix, AiMode::DlssSr, AiMode::DlssRr],
            ),
        ];

        for &(caps, expected) in cases {
            let mut cur = expected[0];
            for (i, &want) in expected.iter().enumerate() {
                assert_eq!(cur, want, "forward step {i} for {caps:?}");
                cur = cur.step(1, caps);
            }
            assert_eq!(cur, expected[0], "forward wrap for {caps:?}");

            for (i, &want) in expected.iter().enumerate().rev() {
                cur = cur.step(-1, caps);
                assert_eq!(cur, want, "backward step {i} for {caps:?}");
            }
        }

        // Stepping from an unavailable middle slot recovers cleanly in both directions.
        let rr_only = AiCapabilities { dlss_sr: false, dlss_rr: true };
        assert_eq!(AiMode::DlssSr.step(1, rr_only), AiMode::DlssRr);
        assert_eq!(AiMode::DlssSr.step(-1, rr_only), AiMode::Optix);

        // `DemoSettings::set_ai_mode` enforces strict mutual exclusion across the 3 flags.
        let mut s = DemoSettings::default();
        for mode in AiMode::ALL {
            s.set_ai_mode(mode);
            assert_eq!(s.ai_mode(), mode);
            let on_count = usize::from(s.denoiser_on)
                + usize::from(s.dlss_on)
                + usize::from(s.dlss_rr_on);
            assert_eq!(on_count, usize::from(mode != AiMode::Off));
        }
    }
}
