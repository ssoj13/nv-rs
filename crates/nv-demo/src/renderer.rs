//! Asynchronous OptiX 9 Classic RTX Showcase path-tracing engine and worker thread.
//!
//! **What.** Owns [`OptixRig`] (OptiX 9 pipeline with SER, dual-GAS hardware Opacity Micro-Map
//! parametric NURBS astral rain veil, Hero SDF Fractal, scratched metal floor, orbiting glass satellites, neon ring,
//! OptiX AI Denoiser, cuFFT 2D diffraction bloom, CUDA ACES/scRGB tonemapper, and DLSS-RR FP16
//! AOV packer) plus [`RenderHandle`] for non-blocking background rendering.
//! **Why.** Keeps all OptiX/CUDA compilation, IAS updates, ray tracing, denoising, and bloom
//! decoupled from the 60 Hz `winit` + `egui` presentation thread while keeping [`OptixRig`]
//! directly testable in GPU smoke tests.
//! **How.** Compiles embedded PTX (or NVRTC on demand / hot-reload `F5`), uploads a strict
//! 448-byte C-ABI [`LaunchParams`] block + per-instance classic motion table via pinned async DMA,
//! executes one uninterrupted GPU stream burst per frame, and synchronizes with one end-of-frame
//! fence.
//! **Uses.** `optix`, `cuda_core`, `cuda_bindings`, `bytemuck`, `glam`, `crate::camera`,
//! `crate::fft_bloom`, `crate::gpu_export`, `crate::nvtx`, `crate::optix_sdk`, `crate::profiler`.
//! **Used by.** `main.rs`, `ui.rs`.

use std::ffi::{CStr, c_void};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};
use cuda_bindings as cu;
use cuda_core::{Context as CudaContext, DeviceBuffer, Event, PinnedHostBuffer, Stream};
use nv_optix::{
    Aabb, Accel, AovType, BuildOptions, CustomPrimitives, Denoiser, DenoiserModel, DenoiserOptions,
    DeviceContext, GeometryFlags, Guides, HitGroup, Image, Instance, InstanceBuffer, Layer,
    LinkOptions, MicromapCount, MicromapDesc, MicromapFormat, MicromapIndices, MicromapOptions,
    MicromapUse, Module, ModuleOptions, OpacityMicromapArray, Params as DenoiserParams, Pipeline,
    PipelineOptions, ProgramGroup, SbtRecord, Scratch, ShaderBindingTable, StackSizes,
    TriangleMesh, micro_to_base_bary,
};

use crate::camera::CameraFrame;
use crate::fft_bloom::FftBloomPass;
use crate::profiler::{GpuPassProfiler, GpuPassSample};

#[cfg(has_embedded_ptx)]
const EMBEDDED_RAYTRACER_PTX: &str = concat!(
    include_str!(concat!(env!("OUT_DIR"), "/raytracer.ptx")),
    "\0"
);
#[cfg(has_embedded_ptx)]
const EMBEDDED_TONEMAP_PTX: &str =
    concat!(include_str!(concat!(env!("OUT_DIR"), "/tonemap.ptx")), "\0");

#[cfg(not(has_embedded_ptx))]
const RAYTRACER_CU: &str = include_str!("../shaders/raytracer.cu");
#[cfg(not(has_embedded_ptx))]
const TONEMAP_CU: &str = include_str!("../shaders/tonemap.cu");

/// Absolute path of `shaders/raytracer.cu` for live NVRTC shader hot-reload (`F5`).
const RAYTRACER_CU_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/shaders/raytracer.cu");

/// Default initial render width (64-pixel aligned for `wgpu` 256-byte row alignment).
pub const DEFAULT_W: u32 = 896;
/// Default initial render height (even for 4:2:0 NVENC).
pub const DEFAULT_H: u32 = 512;
/// Maximum number of orbiting glass satellite spheres in the classic stage.
pub const MAX_SATELLITES: usize = 24;
/// Total classic IAS slots: floor, fractal, up to [`MAX_SATELLITES`] spheres, neon ring, OMM halo.
const CLASSIC_MOTION_SLOTS: usize = MAX_SATELLITES + 4;
const CLASSIC_MOTION_BYTES: usize = CLASSIC_MOTION_SLOTS * std::mem::size_of::<[f32; 12]>();
const CLASSIC_SLOT_SHIFT: u32 = 16;
const OPTIX_INST_DISABLE_ANYHIT: u32 = nv_optix::INSTANCE_FLAG_DISABLE_ANYHIT;
const PIPELINE_MAX_TRACE_DEPTH: u32 = 1;
const PIPELINE_MAX_GRAPH_DEPTH: u32 = 2;
const IDENTITY_3X4: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
/// `raytracer.cu` writes backward motion (`prev_px - curr_px`, matching DLSS `mv_scale = +1.0`),
/// while OptiX `TemporalAov` expects forward flow (`curr - prev`), so negate both axes.
const OPTIX_TEMPORAL_FLOW_MUL: [f32; 2] = [-1.0, -1.0];
/// Upper bound to wait for the OptiX render worker to acknowledge a target swap.
const TARGET_SWAP_ACK_TIMEOUT: Duration = Duration::from_secs(10);

/// UI labels for the 3 Hero SDF Fractal formulas.
pub const FRACTAL_LABELS: [&str; 3] = ["Mandelbulb", "Mandelbox", "KIFS Octahedron"];
/// UI labels for the Opacity Micro-Map halo benchmark mode.
pub const OMM_LABELS: [&str; 3] = ["Off", "Hardware OMM", "Any-Hit"];
/// UI labels for the 5 viewport AOV inspection modes.
pub const AOV_LABELS: [&str; 5] = ["Beauty", "Albedo", "Normal", "Depth", "Motion"];
/// UI labels for the 5 procedural HDR sky environments.
pub const SKY_LABELS: [&str; 5] = [
    "Day Sky",
    "Golden Sunset",
    "Studio Softbox",
    "Deep Nebula",
    "Cyber Grid",
];

/// One DLSS quality preset (`id`, UI label, and optional NGX enum when `ngx` feature is enabled).
pub struct DlssQualityMode {
    /// Persisted/UI preset identifier.
    pub id: u32,
    /// Short human-readable label.
    pub label: &'static str,
    /// Matching NGX perf/quality preset.
    #[cfg(feature = "ngx")]
    pub ngx: nv_ngx::DlssPerfQuality,
}

/// Selectable DLSS quality presets in UI order.
pub const DLSS_QUALITY_MODES: [DlssQualityMode; 5] = [
    DlssQualityMode {
        id: 0,
        label: "Ultra Perf",
        #[cfg(feature = "ngx")]
        ngx: nv_ngx::DlssPerfQuality::UltraPerformance,
    },
    DlssQualityMode {
        id: 1,
        label: "Performance",
        #[cfg(feature = "ngx")]
        ngx: nv_ngx::DlssPerfQuality::MaxPerf,
    },
    DlssQualityMode {
        id: 2,
        label: "Balanced",
        #[cfg(feature = "ngx")]
        ngx: nv_ngx::DlssPerfQuality::Balanced,
    },
    DlssQualityMode {
        id: 3,
        label: "Quality",
        #[cfg(feature = "ngx")]
        ngx: nv_ngx::DlssPerfQuality::MaxQuality,
    },
    DlssQualityMode {
        id: 5,
        label: "DLAA",
        #[cfg(feature = "ngx")]
        ngx: nv_ngx::DlssPerfQuality::Dlaa,
    },
];

/// Default index (`Quality`) in [`DLSS_QUALITY_MODES`].
pub const DLSS_QUALITY_DEFAULT_IDX: usize = 3;

/// Returns the index in [`DLSS_QUALITY_MODES`] matching `id`, defaulting to `Quality`.
pub fn dlss_quality_index(id: u32) -> usize {
    DLSS_QUALITY_MODES
        .iter()
        .position(|m| m.id == id)
        .unwrap_or(DLSS_QUALITY_DEFAULT_IDX)
}

/// Steps `current` forward or backward through `all`, visiting only entries where `is_available`
/// holds.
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

/// Active AI denoising / upscaling mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AiMode {
    /// Raw path tracing without AI denoising or upscaling.
    #[default]
    Off,
    /// Built-in OptiX AI denoiser (`TemporalAov` with graceful `Aov` fallback).
    Optix,
    /// NVIDIA DLSS Super Resolution (`nvngx_dlss.dll`).
    DlssSr,
    /// NVIDIA DLSS Ray Reconstruction (`nvngx_dlssd.dll`).
    DlssRr,
}

/// Runtime availability of optional NGX AI modes on the active GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AiCapabilities {
    /// `true` when DLSS Super Resolution is available.
    pub dlss_sr: bool,
    /// `true` when DLSS Ray Reconstruction is available.
    pub dlss_rr: bool,
}

impl AiCapabilities {
    /// Returns `true` when `mode` can be activated on this host (`Off` and `Optix` are always on).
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
    /// All AI modes in cycle order.
    pub const ALL: [Self; 4] = [Self::Off, Self::Optix, Self::DlssSr, Self::DlssRr];

    /// Short UI label.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Optix => "OptiX",
            Self::DlssSr => "DLSS SR",
            Self::DlssRr => "DLSS RR",
        }
    }

    /// Steps to the next/previous supported mode.
    #[inline]
    pub fn step(self, delta: i32, caps: AiCapabilities) -> Self {
        step_available(&Self::ALL, self, delta, |m| caps.supports(m))
    }
}

/// Aligns width to a multiple of 64 (256-byte `wgpu` row alignment) and height to even.
pub fn align_render_size(vp_w: f32, vp_h: f32, scale: f32) -> (u32, u32) {
    let w = ((vp_w * scale).round() as i32).clamp(256, 3840) as u32;
    let h = ((vp_h * scale).round() as i32).clamp(144, 2160) as u32;
    ((w & !63).max(256), (h & !1).max(144))
}

/// Procedural sky environment tuning parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EnvSettings {
    /// Cloud cover for Day/Sunset skies.
    pub cloud_cover: f32,
    /// Cloud opacity/density for Day/Sunset skies.
    pub cloud_density: f32,
    /// Studio Softbox panel brightness.
    pub softbox_power: f32,
    /// Studio Softbox edge feathering.
    pub softbox_softness: f32,
    /// Deep Nebula cloud density.
    pub nebula_density: f32,
    /// Deep Nebula contrast exponent.
    pub nebula_contrast: f32,
    /// Deep Nebula dark dust lane strength.
    pub nebula_dust: f32,
    /// Deep Nebula noise frequency scale.
    pub nebula_scale: f32,
    /// Starfield density.
    pub star_density: f32,
    /// Starfield brightness.
    pub star_brightness: f32,
    /// Cyber Grid line glow.
    pub grid_glow: f32,
    /// Cyber Grid angular frequency.
    pub grid_density: f32,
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
        }
    }
}

impl EnvSettings {
    /// Packs the active sky mode's 8 environment floats for `LaunchParams::env_params`.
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
            _ => [0.0; 8],
        }
    }
}

/// Interactive settings for the Classic RTX Showcase.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DemoSettings {
    /// Hero SDF fractal formula (`0=Mandelbulb`, `1=Mandelbox`, `2=KIFS Octahedron`).
    pub fractal_kind: u32,
    /// Mandelbulb exponent power.
    pub bulb_power: f32,
    /// Mandelbulb max iterations.
    pub bulb_iter: u32,
    /// Mandelbulb bailout radius.
    pub bulb_bailout: f32,
    /// Mandelbulb Julia-set toggle.
    pub bulb_julia: bool,
    /// Mandelbulb Julia constant `c`.
    pub bulb_c: [f32; 3],
    /// Mandelbox scale factor.
    pub box_scale: f32,
    /// Mandelbox max iterations.
    pub box_iter: u32,
    /// Mandelbox box-fold limit.
    pub box_fold: f32,
    /// Mandelbox sphere-fold inner radius.
    pub box_min_r: f32,
    /// Mandelbox sphere-fold fixed radius.
    pub box_fixed_r: f32,
    /// KIFS scale factor.
    pub kifs_scale: f32,
    /// KIFS max iterations.
    pub kifs_iter: u32,
    /// KIFS Y-rotation per fold (degrees).
    pub kifs_rot1: f32,
    /// KIFS X-rotation per fold (degrees).
    pub kifs_rot2: f32,
    /// KIFS folding offset vector.
    pub kifs_offset: [f32; 3],
    /// KIFS bevel thickness.
    pub kifs_thickness: f32,

    /// Cone-traced fractal hit detail epsilon.
    pub detail_eps: f32,
    /// Sphere-trace step fudge multiplier.
    pub fudge: f32,
    /// Tetrahedral normal gradient epsilon.
    pub norm_eps: f32,
    /// Maximum sphere-trace march steps per ray.
    pub march_steps: u32,
    /// Fractal metallic factor (`0..=1`).
    pub metallic: f32,
    /// Fractal surface roughness (`0.02..=0.95`).
    pub roughness: f32,
    /// Orbit-trap palette scale.
    pub trap_scale: f32,
    /// Orbit-trap palette phase shift.
    pub palette_shift: f32,
    /// Hero fractal world translation `[x, y, z]`.
    pub fractal_translate: [f32; 3],
    /// Hero fractal Euler X rotation (degrees).
    pub rot_x: f32,
    /// Hero fractal Euler Y rotation (degrees).
    pub rot_y: f32,
    /// Hero fractal Euler Z rotation (degrees).
    pub rot_z: f32,
    /// Hero fractal uniform scale.
    pub obj_scale: f32,
    /// Continuous hero fractal Y-spin toggle.
    pub auto_rotate: bool,
    /// Hero fractal spin rate (deg/s).
    pub rotate_speed: f32,

    /// Scratched metal floor base roughness.
    pub floor_rough: f32,
    /// Scratched metal floor scratch depth/intensity.
    pub floor_scratch: f32,
    /// Scratched metal floor spatial pattern scale.
    pub floor_scale: f32,
    /// Scratched metal floor metallic factor.
    pub floor_metal: f32,

    /// Orbiting dielectric glass satellites toggle.
    pub sat_on: bool,
    /// Number of orbiting glass spheres (`0..=24`).
    pub sat_count: u32,
    /// Continuous satellite orbital animation toggle.
    pub sat_orbit: bool,
    /// Satellite orbital angular velocity multiplier.
    pub sat_orbit_speed: f32,
    /// Use exact analytic custom-primitive spheres (`true`) vs triangle UV spheres (`false`).
    pub glass_analytic: bool,
    /// UV sphere longitude segments when `glass_analytic == false`.
    pub sat_u_segs: u32,
    /// UV sphere latitude segments when `glass_analytic == false`.
    pub sat_v_segs: u32,
    /// Dielectric glass index of refraction.
    pub glass_ior: f32,
    /// Dielectric glass Beer-Lambert absorption density.
    pub glass_absorb: f32,
    /// Dielectric glass microfacet roughness.
    pub glass_rough: f32,
    /// Emissive pulsing neon accent torus ring toggle.
    pub neon_on: bool,
    /// NURBS astral rain veil OMM mode (`0=Off`, `1=Hardware OMM`, `2=Any-Hit`).
    pub omm_mode: u32,

    /// Procedural sky mode (`0..=4`).
    pub sky_mode: u32,
    /// Sky radiance multiplier.
    pub sky_intensity: f32,
    /// Horizon haze factor.
    pub horizon_haze: f32,
    /// Sun azimuth angle (degrees).
    pub sun_azimuth: f32,
    /// Sun elevation angle (degrees).
    pub sun_elevation: f32,
    /// Direct sun radiance intensity.
    pub sun_intensity: f32,
    /// Per-sky environment parameters.
    pub env: EnvSettings,

    /// Samples per pixel per launch.
    pub spp: u32,
    /// Non-glass path bounce budget.
    pub bounces: u32,
    /// Direct sun shadow rays toggle.
    pub enable_shadows: bool,
    /// OptiX 9 Shader Execution Reordering toggle.
    pub enable_ser: bool,
    /// Exposure multiplier before ACES / HDR10 grading.
    pub exposure: f32,
    /// Thin-lens Depth of Field aperture radius (`0` = pinhole).
    pub aperture: f32,
    /// Thin-lens focus plane distance.
    pub focus_dist: f32,
    /// Viewport render resolution scale (`0.5..=1.5`).
    pub render_scale: f32,
    /// Native scRGB FP16 HDR display toggle.
    pub hdr_display: bool,
    /// Active AOV display mode (`0..=4`).
    pub aov_mode: u32,
    /// Active AI denoiser / DLSS mode.
    pub ai_mode: AiMode,
    /// Request temporal OptiX denoiser (`TemporalAov` with graceful `Aov` fallback).
    pub temporal_denoiser: bool,
    /// DLSS quality preset id (`DLSS_QUALITY_MODES`).
    pub dlss_quality: u32,
    /// DLSS-SR sharpening strength.
    pub dlss_sharpness: f32,
    /// Split-screen A/B comparison (denoised left vs raw right).
    pub split_compare: bool,
    /// Normalized horizontal split divider position (`0.05..=0.95`).
    pub split_x: f32,

    /// cuFFT 2D diffraction bloom toggle.
    pub bloom_on: bool,
    /// Bloom luminance extraction threshold.
    pub bloom_threshold: f32,
    /// Bloom additive composite intensity.
    pub bloom_intensity: f32,
    /// Aperture diaphragm blade count for diffraction starbursts.
    pub bloom_blades: u32,

    /// Record HDR10 PQ10 HEVC (`true`) vs SDR H.264 (`false`) when recording MP4.
    pub video_hdr_pq: bool,
    /// Target nominal FPS for MP4 container header.
    pub video_fps: u32,
}

impl Default for DemoSettings {
    fn default() -> Self {
        Self {
            fractal_kind: 0,
            bulb_power: 8.0,
            bulb_iter: 10,
            bulb_bailout: 4.0,
            bulb_julia: false,
            bulb_c: [-0.2, 0.6, 0.2],
            box_scale: -2.0,
            box_iter: 12,
            box_fold: 1.0,
            box_min_r: 0.5,
            box_fixed_r: 1.0,
            kifs_scale: 2.0,
            kifs_iter: 10,
            kifs_rot1: 12.0,
            kifs_rot2: 8.0,
            kifs_offset: [1.0, 1.0, 1.0],
            kifs_thickness: 0.06,

            detail_eps: 0.00045,
            fudge: 0.85,
            norm_eps: 0.0006,
            march_steps: 160,
            metallic: 0.35,
            roughness: 0.22,
            trap_scale: 0.85,
            palette_shift: 0.0,
            fractal_translate: [0.0, 0.05, 0.0],
            rot_x: 0.0,
            rot_y: 0.0,
            rot_z: 0.0,
            obj_scale: 1.0,
            auto_rotate: true,
            rotate_speed: 14.0,

            floor_rough: 0.24,
            floor_scratch: 0.55,
            floor_scale: 1.4,
            floor_metal: 0.78,

            sat_on: true,
            sat_count: 8,
            sat_orbit: true,
            sat_orbit_speed: 0.45,
            glass_analytic: true,
            sat_u_segs: 32,
            sat_v_segs: 18,
            glass_ior: 1.52,
            glass_absorb: 0.85,
            glass_rough: 0.02,
            neon_on: true,
            omm_mode: 0,

            sky_mode: 1,
            sky_intensity: 1.0,
            horizon_haze: 1.0,
            sun_azimuth: 42.0,
            sun_elevation: 28.0,
            sun_intensity: 2.6,
            env: EnvSettings::default(),

            spp: 1,
            bounces: 4,
            enable_shadows: true,
            enable_ser: true,
            exposure: 1.1,
            aperture: 0.0,
            focus_dist: 4.0,
            render_scale: 1.0,
            hdr_display: false,
            aov_mode: 0,
            ai_mode: AiMode::Optix,
            temporal_denoiser: true,
            dlss_quality: 3,
            dlss_sharpness: 0.25,
            split_compare: false,
            split_x: 0.5,

            bloom_on: true,
            bloom_threshold: 1.35,
            bloom_intensity: 0.18,
            bloom_blades: 6,

            video_hdr_pq: false,
            video_fps: 60,
        }
    }
}

impl DemoSettings {
    /// Unit vector pointing toward the sun from `sun_azimuth` and `sun_elevation`.
    pub fn sun_dir(&self) -> [f32; 3] {
        let az = self.sun_azimuth.to_radians();
        let el = self.sun_elevation.clamp(-10.0, 89.0).to_radians();
        let ce = el.cos();
        [ce * az.sin(), el.sin(), ce * az.cos()]
    }

    /// Returns `true` when DLSS-SR or DLSS-RR is selected on the beauty pass.
    #[inline]
    pub const fn dlss_active(&self) -> bool {
        self.aov_mode == 0 && matches!(self.ai_mode, AiMode::DlssSr | AiMode::DlssRr)
    }
}

/// Exact 448-byte C-ABI launch parameter block mirrored by `struct Params` in `shaders/raytracer.cu`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct LaunchParams {
    out_color_f32: u64,
    out_albedo_f32: u64,
    out_normal_f32: u64,
    handle: u64,
    out_motion_f32: u64,
    out_depth_f32: u64,
    out_diffuse_albedo_f32: u64,
    out_spec_albedo_f32: u64,
    classic_motion: u64,
    width: u32,
    height: u32,
    frame_index: u32,
    spp: u32,
    bounces: u32,
    accum_count: u32,
    enable_shadows: u32,
    enable_ser: u32,
    fractal_kind: u32,
    aov_mode: u32,
    classic_motion_count: u32,
    time: f32,
    jitter_x: f32,
    jitter_y: f32,
    cam_pos: [f32; 4],
    cam_forward: [f32; 4],
    cam_right: [f32; 4],
    cam_up: [f32; 4],
    prev_cam_pos: [f32; 4],
    prev_cam_forward: [f32; 4],
    prev_cam_right: [f32; 4],
    prev_cam_up: [f32; 4],
    fractal_p0: [f32; 4],
    fractal_p1: [f32; 4],
    fractal_p2: [f32; 4],
    fractal_p3: [f32; 4],
    fractal_r0: [f32; 4],
    fractal_r1: [f32; 4],
    sun_dir: [f32; 4],
    floor_params: [f32; 4],
    sky_params: [f32; 4],
    glass_params: [f32; 4],
    env_params: [f32; 8],
}

const _: () = assert!(std::mem::size_of::<LaunchParams>() == 448);
const _: () = assert!(std::mem::offset_of!(LaunchParams, classic_motion) == 64);
const _: () = assert!(std::mem::offset_of!(LaunchParams, width) == 72);
const _: () = assert!(std::mem::offset_of!(LaunchParams, jitter_x) == 120);
const _: () = assert!(std::mem::offset_of!(LaunchParams, cam_pos) == 128);
const _: () = assert!(std::mem::offset_of!(LaunchParams, prev_cam_pos) == 192);
const _: () = assert!(std::mem::offset_of!(LaunchParams, fractal_p0) == 256);
const _: () = assert!(std::mem::offset_of!(LaunchParams, sun_dir) == 352);
const _: () = assert!(std::mem::offset_of!(LaunchParams, env_params) == 416);

/// Double-buffered FP16 AOV device pointers written by `pack_dlss_rr_aovs_f16` for NGX DLSS-RR.
#[derive(Clone, Copy, Debug)]
pub struct DlssRrBufferPtrs {
    /// Linear HDR beauty color (`RGBA16F`).
    pub color: [u64; 2],
    /// Diffuse albedo guide (`RGBA16F`).
    pub diffuse: [u64; 2],
    /// Specular albedo guide (`RGBA16F`).
    pub specular: [u64; 2],
    /// World normal + packed roughness guide (`RGBA16F`).
    pub normal: [u64; 2],
}

/// Double-buffered CUDA↔Vulkan shared output pointers supplied by `main.rs`.
#[derive(Clone, Copy, Debug)]
pub struct SharedBufferPtrs {
    /// Tonemapped `RGBA8` buffers (`[front, back]`).
    pub rgba: [u64; 2],
    /// Optional `scRGB FP16` HDR buffers when HDR display or PQ10 video is active.
    pub hdr: Option<[u64; 2]>,
    /// Linear planar depth (`R32F`) buffers for DLSS.
    pub depth: [u64; 2],
    /// 2D pixel motion vectors (`RG32F`) buffers for DLSS.
    pub motion: [u64; 2],
    /// Optional DLSS-RR FP16 guide buffers.
    pub rr: Option<DlssRrBufferPtrs>,
    /// Render width in pixels.
    pub width: u32,
    /// Render height in pixels.
    pub height: u32,
}

/// Latest UI camera & settings snapshot pushed to the render worker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderState {
    /// Active showcase settings.
    pub settings: DemoSettings,
    /// Active viewport camera frame.
    pub camera: CameraFrame,
}

/// Completed frame telemetry emitted by the render worker.
#[derive(Clone, Copy, Debug)]
pub struct FrameReport {
    /// Shared buffer index (`0` or `1`) that now holds the newly rendered frame.
    pub buf_idx: usize,
    /// Monotonic target generation identifier matching the `SharedBufferPtrs` written into.
    pub gen_id: u64,
    /// Rendered width in pixels.
    pub width: u32,
    /// Rendered height in pixels.
    pub height: u32,
    /// Current progressive accumulation count.
    pub accum_count: u32,
    /// Exact camera frame used to render this frame (for DLSS-RR matrix parity).
    #[cfg(feature = "ngx")]
    pub camera: CameraFrame,
    /// Sub-pixel Halton jitter applied to this frame (`[0, 0]` when unjittered).
    #[cfg(feature = "ngx")]
    pub jitter: [f32; 2],
    /// Non-stalling hardware GPU pass timings from [`GpuPassProfiler`].
    pub pass_ms: GpuPassSample,
    /// End-to-end wall-clock frame duration in milliseconds.
    pub frame_ms: f32,
    /// Whether OptiX 9 SER actually executed.
    pub ser_active: bool,
    /// Whether the temporal OptiX denoiser is active.
    pub denoiser_temporal_active: bool,
}

/// Control commands sent from the UI thread to the render worker.
pub enum WorkerCmd {
    /// Synchronously replaces the double-buffered shared output targets (resize / HDR / DLSS-RR
    /// toggle). The worker signals `ack_tx` only after all in-flight GPU work on the old targets
    /// has synchronized and the worker has switched to `ptrs`.
    SetTargets {
        /// New double-buffered shared device pointers.
        ptrs: SharedBufferPtrs,
        /// Monotonic target generation identifier.
        gen_id: u64,
        /// Acknowledgement channel signaled once `ptrs` is active on the worker.
        ack_tx: mpsc::SyncSender<()>,
    },
    /// Hot-reloads `shaders/raytracer.cu` from disk via NVRTC.
    ReloadShader,
    /// Resets progressive accumulation and temporal denoiser history immediately.
    ResetAccum,
    /// Shuts down the render worker cleanly.
    Shutdown,
}

/// Events emitted by the render worker back to the UI thread.
pub enum WorkerEvent {
    /// Pipeline initialized and ready to render.
    Ready {
        /// `true` when the active GPU/driver reports OptiX 9 SER support.
        ser_supported: bool,
    },
    /// A new frame has finished rendering into `FrameReport::buf_idx`.
    Frame(FrameReport),
    /// Non-fatal status or warning notice for the UI status bar.
    Status(String),
    /// Fatal GPU/OptiX error that terminated the worker.
    Fatal(String),
}

// --- Transform & Motion Helpers ---

/// Builds the row-major 3x4 OptiX TLAS transform `T * R_z * R_y * R_x * S` for the Hero Fractal.
pub fn fractal_instance_transform(
    translate: [f32; 3],
    rotate_deg: [f32; 3],
    scale: f32,
) -> [f32; 12] {
    let tx = if translate[0].is_finite() {
        translate[0]
    } else {
        0.0
    };
    let ty = if translate[1].is_finite() {
        translate[1]
    } else {
        0.0
    };
    let tz = if translate[2].is_finite() {
        translate[2]
    } else {
        0.0
    };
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

fn affine_from_rows(m: &[f32; 12]) -> glam::Affine3A {
    glam::Affine3A::from_cols(
        glam::Vec3A::new(m[0], m[4], m[8]),
        glam::Vec3A::new(m[1], m[5], m[9]),
        glam::Vec3A::new(m[2], m[6], m[10]),
        glam::Vec3A::new(m[3], m[7], m[11]),
    )
}

fn rows_from_affine(a: &glam::Affine3A) -> [f32; 12] {
    let (x, y, z, t) = (
        a.matrix3.x_axis,
        a.matrix3.y_axis,
        a.matrix3.z_axis,
        a.translation,
    );
    [x.x, y.x, z.x, t.x, x.y, y.y, z.y, t.y, x.z, y.z, z.z, t.z]
}

/// Per-frame snapshot of classic IAS transforms for exact `prev * cur^-1` optical flow.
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
    fn capture(instances: &[Instance]) -> Self {
        let mut out = Self::default();
        for (slot, inst) in instances.iter().take(CLASSIC_MOTION_SLOTS).enumerate() {
            out.ids[slot] = inst.id;
            out.xforms[slot] = inst.transform;
        }
        out.len = instances.len().min(CLASSIC_MOTION_SLOTS);
        out
    }

    fn motion_to(&self, prev: &Self, out: &mut [[f32; 12]; CLASSIC_MOTION_SLOTS]) -> u32 {
        let same = prev.len == self.len;
        for (slot, row) in out.iter_mut().enumerate().take(self.len) {
            *row = if same && prev.ids[slot] == self.ids[slot] {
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

/// Halton radical-inverse sequence (base 2 / base 3) for DLSS sub-pixel jitter in `[-0.5, 0.5]`.
fn halton(mut index: u32, base: u32) -> f32 {
    let mut f = 1.0f32;
    let mut r = 0.0f32;
    let inv_b = 1.0 / (base as f32);
    while index > 0 {
        f *= inv_b;
        r += f * ((index % base) as f32);
        index /= base;
    }
    r
}

fn splitmix32(mut x: u32) -> f32 {
    x = x.wrapping_add(0x9E37_79B9);
    x = (x ^ (x >> 16)).wrapping_mul(0x85EB_CA6B);
    x = (x ^ (x >> 13)).wrapping_mul(0xC2B2_AE35);
    x ^= x >> 16;
    (x >> 8) as f32 * (1.0 / 16_777_216.0)
}

/// Returns `true` when the OptiX denoiser must be (re)created this frame.
#[inline]
pub(crate) const fn denoiser_needs_create(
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

// --- Geometry & OMM Builders ---

/// Total OMM animation phases baked into the shared `OpacityMicromapArray` (`32 * 2 = 64` OMMs, ~16 KB).
const OMM_PHASES: u32 = 32;
/// Azimuthal quad columns for the parametric NURBS hyperboloid veil.
const OMM_U_SEGS: u32 = 48;
/// Vertical quad rings for the parametric NURBS hyperboloid veil.
const OMM_V_SEGS: u32 = 12;
/// Subdivision level for the dual-GAS astral rain Opacity Micro-Map (`4^5 = 1024` micro-tris/base tri).
const OMM_SUBDIV_LEVEL: u32 = 5;

/// Deterministic per-column phase offset so astral rain streams cascade organically around the veil.
#[inline]
pub(crate) const fn omm_col_phase_offset(col: u32) -> u32 {
    (col.wrapping_mul(13)
        .wrapping_add(col.wrapping_mul(col).wrapping_mul(5)))
        & (OMM_PHASES - 1)
}

/// Evaluates one periodic vertical raindrop comet (tapered capsule SDF, Lipschitz <= 1.01) along `v`.
#[inline]
fn rain_streak_sdf(
    u: f32,
    v: f32,
    u_c: f32,
    v_head: f32,
    len: f32,
    r_head: f32,
    r_tail: f32,
) -> f32 {
    let du = u - u_c;
    // Periodic offset `dv` in `[0, 1)` where `0` is the falling leading head and `len` is the upper tail.
    let dv = (v - v_head).rem_euclid(1.0);
    let eval_copy = |y: f32| -> f32 {
        let t = y.clamp(0.0, len);
        let frac = t / len;
        let rad = r_head + (r_tail - r_head) * frac;
        let dy = y - t;
        (du * du + dy * dy).sqrt() - rad
    };
    // Check both primary and wrapped copy so distance stays exact 1-Lipschitz across `v = 0 / 1` seam.
    eval_copy(dv).min(eval_copy(dv - 1.0))
}

/// Exact 1-Lipschitz 2D SDF for cascading mystical astral rain droplets & sparks;
/// matches `astral_rain_sdf` in `shaders/raytracer.cu`.
pub(crate) fn astral_rain_sdf(u: f32, v: f32, phase_norm: f32) -> f32 {
    let vs = (v + phase_norm).rem_euclid(1.0);
    let d0 = rain_streak_sdf(u, vs, 0.18, 0.12, 0.50, 0.052, 0.013);
    let d1 = rain_streak_sdf(u, vs, 0.52, 0.48, 0.44, 0.048, 0.012);
    let d2 = rain_streak_sdf(u, vs, 0.84, 0.78, 0.48, 0.046, 0.012);
    // Two delicate falling astral sparks between streaks.
    let spark = |uc: f32, vc: f32, r: f32| -> f32 {
        let du = u - uc;
        let dv0 = (vs - vc).rem_euclid(1.0);
        let dv = if dv0 > 0.5 { dv0 - 1.0 } else { dv0 };
        (du * du + dv * dv).sqrt() - r
    };
    let s0 = spark(0.35, 0.82, 0.028);
    let s1 = spark(0.68, 0.24, 0.026);
    d0.min(d1).min(d2).min(s0).min(s1)
}

/// Uniform cubic B-spline basis weights for parameter `t in [0, 1]`.
#[inline]
fn cubic_bspline_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    let omt = 1.0 - t;
    [
        (omt * omt * omt) / 6.0,
        (3.0 * t3 - 6.0 * t2 + 4.0) / 6.0,
        (-3.0 * t3 + 3.0 * t2 + 3.0 * t + 1.0) / 6.0,
        t3 / 6.0,
    ]
}

/// Evaluates the periodic rational bicubic NURBS hyperboloid warped in smooth 3D noisy space.
/// Matches `nurbs_veil_eval` in `shaders/raytracer.cu` for exact analytical C^2 shading normals.
pub(crate) fn nurbs_veil_eval(u: f32, v: f32) -> [f32; 3] {
    use std::f32::consts::TAU;
    const NC_U: usize = 12;
    const NC_V: usize = 5;
    // Rational hyperboloid vertical profile: flared skirt (-1.22) -> taut waist (+0.18) -> flared crown (+1.85).
    const PROF_Y: [f32; NC_V] = [-1.22, -0.55, 0.18, 0.98, 1.85];
    const PROF_R: [f32; NC_V] = [2.62, 2.06, 1.88, 2.22, 2.86];
    const PROF_W: [f32; NC_V] = [1.00, 1.15, 1.48, 1.15, 1.00];

    let ctrl_pt = |iu: usize, iv: usize| -> ([f32; 3], f32) {
        let cu = (iu % NC_U) as f32 / (NC_U as f32);
        let cv = (iv.min(NC_V - 1)) as f32 / ((NC_V - 1) as f32);
        let theta_base = TAU * cu;
        // Helical twist + multi-octave noisy-space warp of the NURBS control cage.
        let twist = 0.42 * (cv - 0.5) + 0.12 * (2.0 * theta_base + 3.0 * cv).sin();
        let theta = theta_base + twist;
        let noise_r = 0.24 * (3.0 * theta_base + 2.4 * cv).sin()
            + 0.12 * (5.0 * theta_base - 4.1 * cv).cos()
            + 0.06 * (2.0 * theta_base - 5.2 * cv).sin();
        let noise_y =
            0.13 * (3.0 * theta_base - 2.2 * cv).cos() + 0.06 * (4.0 * theta_base + 3.5 * cv).sin();
        let r = PROF_R[iv.min(NC_V - 1)] + noise_r;
        let y = PROF_Y[iv.min(NC_V - 1)] + noise_y * (0.35 + 0.65 * (1.0 - (2.0 * cv - 1.0).abs()));
        (
            [r * theta.cos(), y, r * theta.sin()],
            PROF_W[iv.min(NC_V - 1)],
        )
    };

    // Periodic cubic B-spline in `u` (`NC_U` spans).
    let su = u.rem_euclid(1.0) * (NC_U as f32);
    let seg_u = (su.floor() as usize) % NC_U;
    let bu = cubic_bspline_weights(su - su.floor());

    // Clamped-like endpoint-replicated cubic B-spline in `v` (maps `v in [0, 1]` across `NC_V - 1` spans).
    let sv = v.clamp(0.0, 1.0) * ((NC_V - 1) as f32);
    let seg_v = (sv.floor() as usize).min(NC_V - 2);
    let bv = cubic_bspline_weights(sv - seg_v as f32);

    let mut num = [0.0f32; 3];
    let mut den = 0.0f32;
    for (ku, &wu) in bu.iter().enumerate() {
        let iu = (seg_u + NC_U - 1 + ku) % NC_U;
        for (kv, &wv) in bv.iter().enumerate() {
            let iv = (seg_v as isize + kv as isize - 1).clamp(0, (NC_V - 1) as isize) as usize;
            let (p, w_ctrl) = ctrl_pt(iu, iv);
            let w = wu * wv * w_ctrl;
            num[0] += p[0] * w;
            num[1] += p[1] * w;
            num[2] += p[2] * w;
            den += w;
        }
    }
    let inv = if den > 1e-6 { 1.0 / den } else { 1.0 };
    [num[0] * inv, num[1] * inv, num[2] * inv]
}

fn build_nurbs_veil_tris(u_segs: u32, v_segs: u32) -> Vec<[f32; 3]> {
    let mut tris = Vec::with_capacity((u_segs * v_segs * 6) as usize);
    for row in 0..v_segs {
        let v0 = row as f32 / v_segs as f32;
        let v1 = (row + 1) as f32 / v_segs as f32;
        for col in 0..u_segs {
            let u0 = col as f32 / u_segs as f32;
            let u1 = (col + 1) as f32 / u_segs as f32;
            let p00 = nurbs_veil_eval(u0, v0);
            let p10 = nurbs_veil_eval(u1, v0);
            let p11 = nurbs_veil_eval(u1, v1);
            let p01 = nurbs_veil_eval(u0, v1);
            tris.extend_from_slice(&[p00, p10, p11, p00, p11, p01]);
        }
    }
    tris
}

/// Bakes `OMM_PHASES * 2` shared 4-state Opacity Micro-Maps (`[phase0_even, phase0_odd, ...]`)
/// at subdivision `level` for live streaming astral rain along `v`.
pub(crate) fn bake_astral_rain_omm_bytes(level: u32) -> Result<Vec<u8>, String> {
    const STATE_TRANSPARENT: u8 = 0;
    const STATE_OPAQUE: u8 = 1;
    const STATE_UNKNOWN_TRANSPARENT: u8 = 2;
    const STATE_UNKNOWN_OPAQUE: u8 = 3;

    let micro_count = 1u32 << (2 * level);
    let bytes_per_map = ((micro_count as usize) * 2).div_ceil(8);
    let total_maps = (OMM_PHASES as usize) * 2;
    let mut bytes = vec![0u8; bytes_per_map * total_maps];

    // Precompute micro-triangle barycentric centers and bounding radii once for even & odd base tris.
    let mut micro_geom: [Vec<(f32, f32, f32)>; 2] = [
        Vec::with_capacity(micro_count as usize),
        Vec::with_capacity(micro_count as usize),
    ];
    for (odd_idx, odd) in [false, true].into_iter().enumerate() {
        for idx in 0..micro_count {
            let barys = micro_to_base_bary(idx, level)
                .map_err(|e| format!("micro_to_base_bary({idx}, {level}) failed: {e}"))?;
            let uvs: [[f32; 2]; 3] =
                barys.map(|[b1, b2]| if odd { [b1, b1 + b2] } else { [b1 + b2, b2] });
            let uc = (uvs[0][0] + uvs[1][0] + uvs[2][0]) * (1.0 / 3.0);
            let vc = (uvs[0][1] + uvs[1][1] + uvs[2][1]) * (1.0 / 3.0);
            let mut rad = 0.0f32;
            for [u, v] in uvs {
                let du = u - uc;
                let dv = v - vc;
                rad = rad.max((du * du + dv * dv).sqrt());
            }
            // Conservative 1.05 margin accounts for the slight droplet-taper slope (Lipschitz <= 1.01).
            micro_geom[odd_idx].push((uc, vc, rad * 1.05 + 1.0e-5));
        }
    }

    for phase in 0..OMM_PHASES {
        let phase_norm = phase as f32 / OMM_PHASES as f32;
        for (odd_idx, geom) in micro_geom.iter().enumerate() {
            let map_idx = (phase as usize) * 2 + odd_idx;
            let map_slice = &mut bytes[map_idx * bytes_per_map..(map_idx + 1) * bytes_per_map];
            for (idx, &(uc, vc, margin)) in geom.iter().enumerate() {
                let d = astral_rain_sdf(uc, vc, phase_norm);
                let state = if d <= -margin {
                    STATE_OPAQUE
                } else if d > margin {
                    STATE_TRANSPARENT
                } else if d <= 0.0 {
                    STATE_UNKNOWN_OPAQUE
                } else {
                    STATE_UNKNOWN_TRANSPARENT
                };
                map_slice[idx / 4] |= state << ((idx % 4) * 2);
            }
        }
    }
    Ok(bytes)
}

/// Live animated Hardware OMM + Any-Hit dual-GAS state for the parametric NURBS astral rain veil.
struct OmmVeil {
    gas: Arc<Accel>,
    anyhit_gas: Arc<Accel>,
    verts: DeviceBuffer<[f32; 3]>,
    omm_array: Arc<OpacityMicromapArray>,
    indices_pinned: PinnedHostBuffer<i16>,
    indices_dev: DeviceBuffer<i16>,
    upload_done: Event,
    tri_count: u32,
    last_phase: u32,
}

impl OmmVeil {
    fn fill_phase_indices(out: &mut [i16], base_phase: u32) {
        for (prim, dst) in out.iter_mut().enumerate() {
            let quad = (prim as u32) >> 1;
            let col = quad % OMM_U_SEGS;
            let odd = (prim as u32) & 1;
            let p = (base_phase + omm_col_phase_offset(col)) & (OMM_PHASES - 1);
            *dst = (p * 2 + odd) as i16;
        }
    }

    fn build(
        cuda: &Arc<CudaContext>,
        optix_ctx: &Arc<DeviceContext>,
        stream: &Arc<Stream>,
        scratch: &mut Scratch,
    ) -> Result<Self, String> {
        let tris = build_nurbs_veil_tris(OMM_U_SEGS, OMM_V_SEGS);
        let tri_count = (tris.len() / 3) as u32;
        let verts = DeviceBuffer::from_host(stream, &tris)
            .map_err(|e| format!("OMM NURBS veil vertex upload failed: {e}"))?;

        let omm_bytes = bake_astral_rain_omm_bytes(OMM_SUBDIV_LEVEL)?;
        let total_maps = (OMM_PHASES as usize) * 2;
        let per_map_bytes = (omm_bytes.len() / total_maps) as u32;
        let omm_data = DeviceBuffer::from_host(stream, &omm_bytes)
            .map_err(|e| format!("OMM data upload failed: {e}"))?;
        let descs: Vec<MicromapDesc> = (0..total_maps)
            .map(|i| {
                MicromapDesc::new(
                    (i as u32) * per_map_bytes,
                    OMM_SUBDIV_LEVEL as u16,
                    MicromapFormat::FourState,
                )
            })
            .collect();
        let omm_res = OpacityMicromapArray::build(
            optix_ctx,
            stream,
            scratch,
            &omm_data,
            &descs,
            MicromapOptions::default(),
        );
        let omm_sync = stream.synchronize();
        drop(omm_data);
        if omm_res.is_err() {
            stream.context().record_err(omm_sync);
        } else {
            omm_sync.map_err(|e| format!("OpacityMicromapArray build sync failed: {e}"))?;
        }
        let omm_array = omm_res.map_err(|e| format!("OpacityMicromapArray build failed: {e}"))?;

        let mut indices_pinned = PinnedHostBuffer::<i16>::zeroed(cuda, tri_count as usize)
            .map_err(|e| format!("OMM index pinned staging alloc failed: {e}"))?;
        Self::fill_phase_indices(indices_pinned.as_mut_slice(), 0);
        let indices_dev = DeviceBuffer::from_host(stream, indices_pinned.as_slice())
            .map_err(|e| format!("OMM index upload failed: {e}"))?;
        let upload_done = cuda
            .new_event_with_flags(None)
            .map_err(|e| format!("OMM index event alloc failed: {e}"))?;

        let usage = [MicromapCount {
            count: tri_count,
            level: OMM_SUBDIV_LEVEL,
            format: MicromapFormat::FourState,
        }];
        let omm_build_opts = BuildOptions {
            prefer_fast_trace: true,
            allow_update: true,
            allow_micromap_update: true,
            random_vertex_access: true,
            ..Default::default()
        };
        // SAFETY: every entry in `indices_dev` is in `0..(OMM_PHASES * 2)` matching `omm_array`
        // (`OMM_SUBDIV_LEVEL` / `FourState`), and `usage` covers all `tri_count` triangles.
        let omm_use = unsafe {
            MicromapUse::indexed(&omm_array, MicromapIndices::I16(&indices_dev), 0, &usage)
        };
        let gas = Accel::triangles(
            optix_ctx,
            stream,
            scratch,
            &[TriangleMesh {
                flags: &[GeometryFlags::NONE],
                micromap: Some(omm_use),
                ..TriangleMesh::new(&verts)
            }],
            omm_build_opts,
        )
        .map_err(|e| format!("OMM GAS build failed: {e}"))?;

        let anyhit_gas = Accel::triangles(
            optix_ctx,
            stream,
            scratch,
            &[TriangleMesh {
                flags: &[GeometryFlags::NONE],
                ..TriangleMesh::new(&verts)
            }],
            BuildOptions {
                prefer_fast_trace: true,
                random_vertex_access: true,
                ..Default::default()
            },
        )
        .map_err(|e| format!("OMM any-hit GAS build failed: {e}"))?;

        Ok(Self {
            gas,
            anyhit_gas,
            verts,
            omm_array,
            indices_pinned,
            indices_dev,
            upload_done,
            tri_count,
            last_phase: 0,
        })
    }

    /// Streams the new OMM rain phase into the live Hardware OMM GAS with zero allocations.
    fn update_phase(
        &mut self,
        stream: &Arc<Stream>,
        scratch: &mut Scratch,
        phase: u32,
    ) -> Result<(), String> {
        let phase = phase & (OMM_PHASES - 1);
        if phase == self.last_phase {
            return Ok(());
        }
        self.upload_done
            .synchronize()
            .map_err(|e| format!("OMM index sync failed: {e}"))?;
        Self::fill_phase_indices(self.indices_pinned.as_mut_slice(), phase);
        // SAFETY: `upload_done` synchronized before mutating `indices_pinned`; `indices_dev` and
        // `indices_pinned` have identical length (`tri_count`) and live through `upload_done`.
        unsafe {
            self.indices_dev
                .copy_from_host_async_unchecked(stream, self.indices_pinned.as_slice())
        }
        .map_err(|e| format!("OMM index HtoD failed: {e}"))?;
        self.upload_done
            .record(stream)
            .map_err(|e| format!("OMM index event record failed: {e}"))?;

        let usage = [MicromapCount {
            count: self.tri_count,
            level: OMM_SUBDIV_LEVEL,
            format: MicromapFormat::FourState,
        }];
        // SAFETY: `indices_dev` indices are all in `0..(OMM_PHASES * 2)` and `gas` was built with
        // `allow_update` + `allow_micromap_update`; all OptiX launches on `stream` are strictly ordered.
        unsafe {
            let omm_use = MicromapUse::indexed(
                &self.omm_array,
                MicromapIndices::I16(&self.indices_dev),
                0,
                &usage,
            );
            self.gas.refit_triangles(
                stream,
                scratch,
                &[TriangleMesh {
                    flags: &[GeometryFlags::NONE],
                    micromap: Some(omm_use),
                    ..TriangleMesh::new(&self.verts)
                }],
            )
        }
        .map_err(|e| format!("OMM GAS refit failed: {e}"))?;
        self.last_phase = phase;
        Ok(())
    }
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

fn build_sphere_mesh_gas(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Arc<Stream>,
    scratch: &mut Scratch,
    u_segs: u32,
    v_segs: u32,
) -> Result<Arc<Accel>, String> {
    let tris = build_uv_sphere(v_segs.max(4), u_segs.max(4));
    let verts = DeviceBuffer::from_host(stream, &tris)
        .map_err(|e| format!("glass sphere vertex upload failed: {e}"))?;
    let gas_res = Accel::triangles(
        optix_ctx,
        stream,
        scratch,
        &[TriangleMesh {
            flags: &[GeometryFlags::DISABLE_ANYHIT],
            ..TriangleMesh::new(&verts)
        }],
        BuildOptions {
            prefer_fast_trace: true,
            compact: false,
            random_vertex_access: true,
            ..Default::default()
        },
    );
    let gas_sync = stream.synchronize();
    drop(verts);
    if gas_res.is_err() {
        stream.context().record_err(gas_sync);
    } else {
        gas_sync.map_err(|e| format!("glass sphere GAS build sync failed: {e}"))?;
    }
    gas_res.map_err(|e| format!("glass sphere GAS build failed: {e}"))
}

struct ClassicGases {
    floor: Arc<Accel>,
    fractal: Arc<Accel>,
    glass_analytic: Arc<Accel>,
    glass_mesh: Arc<Accel>,
    glass_mesh_segs: (u32, u32),
    neon: Arc<Accel>,
    omm: OmmVeil,
}

impl ClassicGases {
    fn build(
        cuda: &Arc<CudaContext>,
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
        let tri_opts = BuildOptions {
            random_vertex_access: true,
            ..BuildOptions::default()
        };
        let floor = Accel::triangles(
            optix_ctx,
            stream,
            scratch,
            &[TriangleMesh {
                flags: &[GeometryFlags::DISABLE_ANYHIT],
                ..TriangleMesh::new(&floor_verts)
            }],
            tri_opts,
        )
        .map_err(|e| format!("floor GAS build failed: {e}"))?;

        let frac_aabb = DeviceBuffer::from_host(
            stream,
            &[Aabb {
                min: [-1.85, -1.85, -1.85],
                max: [1.85, 1.85, 1.85],
            }],
        )
        .map_err(|e| format!("fractal AABB upload failed: {e}"))?;
        let fractal = Accel::custom(
            optix_ctx,
            stream,
            scratch,
            &[CustomPrimitives::new(&frac_aabb)],
            BuildOptions::default(),
        )
        .map_err(|e| format!("fractal GAS build failed: {e}"))?;

        let sph_aabb = DeviceBuffer::from_host(
            stream,
            &[Aabb {
                min: [-1.0, -1.0, -1.0],
                max: [1.0, 1.0, 1.0],
            }],
        )
        .map_err(|e| format!("sphere AABB upload failed: {e}"))?;
        let glass_analytic = Accel::custom(
            optix_ctx,
            stream,
            scratch,
            &[CustomPrimitives::new(&sph_aabb)],
            BuildOptions::default(),
        )
        .map_err(|e| format!("glass analytic GAS build failed: {e}"))?;

        let glass_mesh = build_sphere_mesh_gas(optix_ctx, stream, scratch, sat_u_segs, sat_v_segs)?;

        let ring_tris = build_torus_ring(1.95, 0.045, 72, 14);
        let ring_verts = DeviceBuffer::from_host(stream, &ring_tris)
            .map_err(|e| format!("neon ring vertex upload failed: {e}"))?;
        let neon = Accel::triangles(
            optix_ctx,
            stream,
            scratch,
            &[TriangleMesh {
                flags: &[GeometryFlags::DISABLE_ANYHIT],
                ..TriangleMesh::new(&ring_verts)
            }],
            tri_opts,
        )
        .map_err(|e| format!("neon GAS build failed: {e}"))?;

        let omm = OmmVeil::build(cuda, optix_ctx, stream, scratch)?;
        Ok(Self {
            floor,
            fractal,
            glass_analytic,
            glass_mesh,
            glass_mesh_segs: (sat_u_segs, sat_v_segs),
            neon,
            omm,
        })
    }
}

// --- PTX Compilation & OptiX Pipeline ---

struct OptixHeaders {
    include: String,
    digest: [u8; 16],
}

fn optix_headers() -> Result<&'static OptixHeaders, String> {
    static HEADERS: OnceLock<OptixHeaders> = OnceLock::new();
    if let Some(h) = HEADERS.get() {
        return Ok(h);
    }
    let inc = crate::optix_sdk::include_dir()?;
    let digest = crate::gpu_export::dir_content_digest(&inc)?;
    Ok(HEADERS.get_or_init(|| OptixHeaders {
        include: inc.to_string_lossy().into_owned(),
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
    linux_inc
        .is_dir()
        .then(|| linux_inc.to_string_lossy().into_owned())
}

fn strict_f32_enabled() -> bool {
    static STRICT_F32: OnceLock<bool> = OnceLock::new();
    *STRICT_F32.get_or_init(|| std::env::var("NV_DEMO_STRICT_F32").is_ok_and(|v| v == "1"))
}

fn compile_pipeline_from_source(
    rt_src: &str,
    optix_ctx: &Arc<DeviceContext>,
    stream: &Stream,
) -> Result<(Pipeline, ShaderBindingTable), String> {
    let hdr = optix_headers()?;
    let mut incs = vec![hdr.include.clone()];
    if let Some(cu_inc) = find_cuda_include() {
        incs.push(cu_inc);
    }
    let blobs: [&[u8]; 1] = [&hdr.digest];
    let math_mode = if strict_f32_enabled() {
        nv_rtc::MathMode::StrictF32
    } else {
        nv_rtc::MathMode::Fast
    };
    crate::gpu_export::load_ptx_cached_with_math(
        rt_src,
        "raytracer.cu",
        "compute_75",
        &incs,
        &blobs,
        math_mode,
        |ptx| build_optix_pipeline(optix_ctx, stream, ptx),
    )
}

#[cfg(has_embedded_ptx)]
fn initial_pipeline(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Stream,
) -> Result<(Pipeline, ShaderBindingTable), String> {
    build_optix_pipeline(optix_ctx, stream, EMBEDDED_RAYTRACER_PTX.as_bytes())
}

#[cfg(not(has_embedded_ptx))]
fn initial_pipeline(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Stream,
) -> Result<(Pipeline, ShaderBindingTable), String> {
    compile_pipeline_from_source(RAYTRACER_CU, optix_ctx, stream)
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

fn build_optix_pipeline(
    optix_ctx: &Arc<DeviceContext>,
    stream: &Stream,
    rt_ptx: &[u8],
) -> Result<(Pipeline, ShaderBindingTable), String> {
    let mut opts = PipelineOptions::new("params", std::mem::size_of::<LaunchParams>(), 8)
        .map_err(|e| format!("PipelineOptions: {e}"))?;
    opts.attribute_values = 4;
    opts.single_level_instancing = true;
    opts.primitive_types = (nv_optix::sys::OptixPrimitiveTypeFlags_OPTIX_PRIMITIVE_TYPE_FLAGS_CUSTOM
        | nv_optix::sys::OptixPrimitiveTypeFlags_OPTIX_PRIMITIVE_TYPE_FLAGS_TRIANGLE)
        as u32;
    opts.opacity_micromaps = true;

    let (module, _) = Module::new(optix_ctx, &ModuleOptions::default(), &opts, rt_ptx)
        .map_err(|e| format!("Module::new(raytracer): {e}"))?;

    let raygen =
        ProgramGroup::raygen(&module, "__raygen__render").map_err(|e| format!("raygen: {e}"))?;
    let miss = ProgramGroup::miss(&module, "__miss__miss").map_err(|e| format!("miss: {e}"))?;
    let miss_shadow =
        ProgramGroup::miss(&module, "__miss__shadow").map_err(|e| format!("miss_shadow: {e}"))?;

    // Paired [primary, shadow] hit groups (SBT_STRIDE = 2, 8 records):
    // 0,1: Floor/Mesh/Neon | 2,3: Hero Fractal | 4,5: Analytic Sphere | 6,7: OMM Halo
    let hit_mesh = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__hit")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_mesh: {e}"))?;
    let hit_mesh_shadow = ProgramGroup::hit_group(
        optix_ctx,
        HitGroup {
            closest_hit: Some((&module, "__closesthit__shadow")),
            ..Default::default()
        },
    )
    .map_err(|e| format!("hit_mesh_shadow: {e}"))?;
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

    let groups = [
        raygen.clone(),
        miss.clone(),
        miss_shadow.clone(),
        hit_mesh.clone(),
        hit_mesh_shadow.clone(),
        hit_fractal.clone(),
        hit_fractal_shadow.clone(),
        hit_sphere.clone(),
        hit_sphere_shadow.clone(),
        hit_omm.clone(),
        hit_omm_shadow.clone(),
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

    let mut stack_needs = StackSizes::default();
    for g in &groups {
        stack_needs
            .accumulate(g, Some(&pipeline))
            .map_err(|e| format!("optixProgramGroupGetStackSize: {e}"))?;
    }
    let stack = stack_needs
        .compute(PIPELINE_MAX_TRACE_DEPTH, 0, 0)
        .map_err(|e| format!("pipeline stack size: {e}"))?;
    pipeline
        .set_stack(stack, PIPELINE_MAX_GRAPH_DEPTH)
        .map_err(|e| format!("optixPipelineSetStackSize: {e}"))?;

    let miss_recs = [
        SbtRecord::new(&miss, 0u32).map_err(|e| format!("sbt miss0: {e}"))?,
        SbtRecord::new(&miss_shadow, 0u32).map_err(|e| format!("sbt miss1: {e}"))?,
    ];
    let hit_recs = [
        SbtRecord::new(&hit_mesh, 0u32).map_err(|e| format!("sbt hit0: {e}"))?,
        SbtRecord::new(&hit_mesh_shadow, 0u32).map_err(|e| format!("sbt hit1: {e}"))?,
        SbtRecord::new(&hit_fractal, 0u32).map_err(|e| format!("sbt hit2: {e}"))?,
        SbtRecord::new(&hit_fractal_shadow, 0u32).map_err(|e| format!("sbt hit3: {e}"))?,
        SbtRecord::new(&hit_sphere, 0u32).map_err(|e| format!("sbt hit4: {e}"))?,
        SbtRecord::new(&hit_sphere_shadow, 0u32).map_err(|e| format!("sbt hit5: {e}"))?,
        SbtRecord::new(&hit_omm, 0u32).map_err(|e| format!("sbt hit6: {e}"))?,
        SbtRecord::new(&hit_omm_shadow, 0u32).map_err(|e| format!("sbt hit7: {e}"))?,
    ];
    let sbt = ShaderBindingTable::new(
        stream,
        &SbtRecord::new(&raygen, 0u32).map_err(|e| format!("sbt raygen: {e}"))?,
        &miss_recs,
        &hit_recs,
    )
    .map_err(|e| format!("SBT::new: {e}"))?;
    Ok((pipeline, sbt))
}

/// Builds [`DenoiserParams`] matching `raytracer.cu`'s backward motion vector sign
/// (`prev_px - curr_px`), negating both flow axes when OptiX `TemporalAov` is active.
#[inline]
pub(crate) fn optix_denoiser_params(is_temporal: bool) -> DenoiserParams {
    DenoiserParams {
        blend: 0.0,
        flow_mul: if is_temporal {
            OPTIX_TEMPORAL_FLOW_MUL
        } else {
            [0.0, 0.0]
        },
    }
}

/// Returns `true` when changing from `prev` to `cur` constitutes a discontinuous scene/mode cut
/// that requires resetting temporal OptiX denoiser history and previous camera reprojection.
#[inline]
pub(crate) fn settings_need_temporal_cut(prev: &DemoSettings, cur: &DemoSettings) -> bool {
    prev.fractal_kind != cur.fractal_kind
        || prev.sky_mode != cur.sky_mode
        || prev.omm_mode != cur.omm_mode
        || prev.sat_on != cur.sat_on
        || prev.sat_count != cur.sat_count
        || prev.sat_u_segs != cur.sat_u_segs
        || prev.sat_v_segs != cur.sat_v_segs
        || prev.neon_on != cur.neon_on
        || prev.glass_analytic != cur.glass_analytic
        || prev.ai_mode != cur.ai_mode
        || prev.aov_mode != cur.aov_mode
        || prev.temporal_denoiser != cur.temporal_denoiser
}

/// Returns `true` when `FftBloomPass` should execute on the current beauty frame.
///
/// Skips bloom on raw DLSS-RR pre-denoise input and during denoised vs. raw `split_compare`
/// so both sides of the split divider are compared apples-to-apples without bloom bias.
#[inline]
pub(crate) fn should_run_bloom(
    settings: &DemoSettings,
    denoised_ran: bool,
    has_bloom: bool,
) -> bool {
    has_bloom
        && settings.bloom_on
        && settings.aov_mode == 0
        && settings.ai_mode != AiMode::DlssRr
        && !(settings.split_compare && denoised_ran)
}

/// Structural child-GAS identity of the classic IAS.
///
/// Any change in child GAS type (e.g. `omm_mode` `1 <-> 2`, `glass_analytic` custom primitives vs.
/// triangle mesh, mesh subdivision, or instance visibility) requires a full `OPTIX_BUILD_OPERATION_BUILD`
/// instead of an in-place `UPDATE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IasTopologyKey {
    sat_count: usize,
    glass_analytic: bool,
    glass_mesh_segs: (u32, u32),
    neon_on: bool,
    omm_mode: u32,
}

impl IasTopologyKey {
    pub(crate) fn from_settings(settings: &DemoSettings) -> Self {
        let sat_count = if settings.sat_on && settings.sat_count > 0 {
            (settings.sat_count as usize).min(MAX_SATELLITES)
        } else {
            0
        };
        let glass_analytic = sat_count > 0 && settings.glass_analytic;
        let glass_mesh_segs = if sat_count > 0 && !settings.glass_analytic {
            (settings.sat_u_segs, settings.sat_v_segs)
        } else {
            (0, 0)
        };
        Self {
            sat_count,
            glass_analytic,
            glass_mesh_segs,
            neon_on: settings.neon_on,
            omm_mode: settings.omm_mode,
        }
    }
}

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
                    "Temporal OptiX denoiser unavailable ({e}); using AOV denoiser"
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
    .map_err(|e| format!("OptiX Aov denoiser creation failed: {e}"))?;
    Ok((d, false, downgrade))
}

// --- CUDA Tonemap Module & Pinned Launch Upload ---

struct TonemapKernel {
    cuda: Arc<CudaContext>,
    module: cu::CUmodule,
    rgba8_fn: cu::CUfunction,
    scrgb_fn: cu::CUfunction,
    pack_rr_fn: cu::CUfunction,
}

impl Drop for TonemapKernel {
    fn drop(&mut self) {
        if !self.module.is_null() {
            if let Err(e) = self.cuda.bind_to_thread() {
                self.cuda.record_err(Err::<(), _>(e));
                return;
            }
            // SAFETY: `self.module` was loaded via `cuModuleLoadData` on `self.cuda`.
            let rc = unsafe { cu::cuModuleUnload(self.module) };
            if rc != cu::cudaError_enum_CUDA_SUCCESS {
                self.cuda
                    .record_err(Err::<(), _>(cuda_core::DriverError(rc)));
            }
            self.module = std::ptr::null_mut();
        }
    }
}

fn cu_module_function(module: cu::CUmodule, name: &CStr) -> Result<cu::CUfunction, String> {
    let mut func: cu::CUfunction = std::ptr::null_mut();
    // SAFETY: `module` is valid on the bound CUDA context and `name` is NUL-terminated.
    let rc = unsafe { cu::cuModuleGetFunction(&mut func, module, name.as_ptr()) };
    if rc != cu::cudaError_enum_CUDA_SUCCESS || func.is_null() {
        return Err(format!(
            "cuModuleGetFunction({}) failed ({rc:?})",
            name.to_string_lossy()
        ));
    }
    Ok(func)
}

const LAUNCH_UPLOAD_BYTES: usize = std::mem::size_of::<LaunchParams>() + CLASSIC_MOTION_BYTES;

struct LaunchUpload {
    host: PinnedHostBuffer<u8>,
    done: Event,
}

impl LaunchUpload {
    fn new(cuda: &Arc<CudaContext>) -> Result<Self, String> {
        let host = PinnedHostBuffer::zeroed(cuda, LAUNCH_UPLOAD_BYTES)
            .map_err(|e| format!("LaunchParams pinned staging alloc failed: {e}"))?;
        let done = cuda
            .new_event_with_flags(None)
            .map_err(|e| format!("LaunchParams event alloc failed: {e}"))?;
        Ok(Self { host, done })
    }

    fn upload(
        &mut self,
        stream: &Stream,
        lp: &LaunchParams,
        params_dst: &mut DeviceBuffer<u8>,
        motion_table: &[[f32; 12]; CLASSIC_MOTION_SLOTS],
        motion_dst: &mut DeviceBuffer<u8>,
    ) -> Result<(), String> {
        const LP: usize = std::mem::size_of::<LaunchParams>();
        self.done
            .synchronize()
            .map_err(|e| format!("LaunchUpload sync failed: {e}"))?;
        self.host.as_mut_slice()[..LP].copy_from_slice(bytemuck::bytes_of(lp));
        self.host.as_mut_slice()[LP..].copy_from_slice(bytemuck::cast_slice(motion_table));
        // SAFETY: `self.host` is pinned host memory; `self.done` is waited before the next rewrite
        // and in `Drop`.
        unsafe {
            params_dst
                .copy_from_host_async_unchecked(stream, &self.host.as_slice()[..LP])
                .map_err(|e| format!("LaunchParams HtoD failed: {e}"))?;
            motion_dst
                .copy_from_host_async_unchecked(stream, &self.host.as_slice()[LP..])
                .map_err(|e| format!("classic motion HtoD failed: {e}"))?;
        }
        self.done
            .record(stream)
            .map_err(|e| format!("LaunchUpload event record failed: {e}"))
    }
}

impl Drop for LaunchUpload {
    fn drop(&mut self) {
        self.host.context().record_err(self.done.synchronize());
    }
}

/// Resolution-sized device AOV & denoiser buffers owned by [`OptixRig`].
struct FrameBuffers {
    width: u32,
    height: u32,
    color_f32: DeviceBuffer<[f32; 4]>,
    albedo_f32: DeviceBuffer<[f32; 4]>,
    normal_f32: DeviceBuffer<[f32; 4]>,
    diffuse_f32: DeviceBuffer<[f32; 4]>,
    spec_f32: DeviceBuffer<[f32; 4]>,
    denoised_f32: DeviceBuffer<[f32; 4]>,
    prev_denoised_f32: DeviceBuffer<[f32; 4]>,
    motion_f32: DeviceBuffer<[f32; 2]>,
    depth_f32: DeviceBuffer<f32>,
}

impl FrameBuffers {
    fn new(stream: &Arc<Stream>, width: u32, height: u32) -> Result<Self, String> {
        let n = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| "framebuffer pixel count overflow".to_string())?;
        Ok(Self {
            width,
            height,
            color_f32: DeviceBuffer::zeroed(stream, n).map_err(|e| format!("color_f32: {e}"))?,
            albedo_f32: DeviceBuffer::zeroed(stream, n).map_err(|e| format!("albedo_f32: {e}"))?,
            normal_f32: DeviceBuffer::zeroed(stream, n).map_err(|e| format!("normal_f32: {e}"))?,
            diffuse_f32: DeviceBuffer::zeroed(stream, n)
                .map_err(|e| format!("diffuse_f32: {e}"))?,
            spec_f32: DeviceBuffer::zeroed(stream, n).map_err(|e| format!("spec_f32: {e}"))?,
            denoised_f32: DeviceBuffer::zeroed(stream, n)
                .map_err(|e| format!("denoised_f32: {e}"))?,
            prev_denoised_f32: DeviceBuffer::zeroed(stream, n)
                .map_err(|e| format!("prev_denoised_f32: {e}"))?,
            motion_f32: DeviceBuffer::zeroed(stream, n).map_err(|e| format!("motion_f32: {e}"))?,
            depth_f32: DeviceBuffer::zeroed(stream, n).map_err(|e| format!("depth_f32: {e}"))?,
        })
    }
}

/// Complete OptiX 9 Classic RTX Showcase GPU pipeline (usable directly or via [`RenderHandle`]).
pub struct OptixRig {
    cuda: Arc<CudaContext>,
    stream: Arc<Stream>,
    optix_ctx: Arc<DeviceContext>,
    ser_supported: bool,
    pipeline: Pipeline,
    sbt: ShaderBindingTable,
    tonemap: TonemapKernel,
    scratch: Scratch,
    gases: ClassicGases,
    d_instances: InstanceBuffer,
    ias: Option<Arc<Accel>>,
    ias_topology: Option<IasTopologyKey>,
    host_instances: Vec<Instance>,
    params_buf: DeviceBuffer<u8>,
    classic_motion_buf: DeviceBuffer<u8>,
    launch_upload: LaunchUpload,
    buffers: FrameBuffers,
    denoiser: Option<Denoiser>,
    denoiser_is_temporal: bool,
    denoiser_requested_temporal: bool,
    denoiser_failed: bool,
    temporal_has_prev: bool,
    bloom: Option<FftBloomPass>,
    gpu_profiler: Option<GpuPassProfiler>,
    init_warnings: Vec<String>,
    prev_camera: Option<CameraFrame>,
    prev_classic_xforms: ClassicXforms,
    frame_index: u32,
}

impl OptixRig {
    /// Initializes the OptiX 9 context, Classic stage GASes, pipeline, tonemapper, cuFFT bloom,
    /// and GPU pass profiler on `cuda`.
    pub fn new(cuda: &Arc<CudaContext>, settings: &DemoSettings) -> Result<Self, String> {
        cuda.bind_to_thread()
            .map_err(|e| format!("CUDA bind_to_thread failed: {e}"))?;
        let stream = cuda.default_stream();
        let log_level = std::env::var("NV_DEMO_OPTIX_LOG_LEVEL")
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(3)
            .min(4);
        let captured_logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink_logs = Arc::clone(&captured_logs);
        let log_sink: Box<nv_optix::LogFn> = Box::new(move |level, tag, msg| {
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
            let details = captured_logs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .join("\n");
            let cache_hint = matches!(e, nv_optix::Error::Optix { code: 7999, .. })
                .then_some(
                    "\nHint: OPTIX_ERROR_INTERNAL_ERROR (7999) can occur with a locked/corrupt \
                     OptixCache. Clear %LOCALAPPDATA%\\NVIDIA\\OptixCache or set OPTIX_CACHE_MAXSIZE=0.",
                )
                .unwrap_or("");
            format!("OptiX DeviceContext failed: {e}{cache_hint}\nOptiX log:\n{details}")
        })?;

        let env_cache_path = std::env::var_os("OPTIX_CACHE_PATH").is_some_and(|v| !v.is_empty());
        let env_cache_off = std::env::var("OPTIX_CACHE_MAXSIZE")
            .ok()
            .is_some_and(|v| v.trim() == "0");
        if !env_cache_path && !env_cache_off {
            let dir = crate::gpu_export::app_cache_dir("nv-demo", "optix_cache");
            if std::fs::create_dir_all(&dir).is_ok()
                && let Err(e) = optix_ctx.set_cache_location(&dir)
            {
                eprintln!(
                    "nv-demo: failed to set OptiX cache '{}': {e}",
                    dir.display()
                );
            }
        }
        if !env_cache_off
            && let Err(e) = optix_ctx.set_cache_sizes(64 * 1024 * 1024, 256 * 1024 * 1024)
        {
            eprintln!("nv-demo: failed to set OptiX cache sizes: {e}");
        }

        let ser_supported = optix_ctx.shader_reordering().unwrap_or(false);
        let mut scratch = Scratch::new(&stream);

        let tm_ptx = tonemap_ptx()?;
        let mut cu_mod: cu::CUmodule = std::ptr::null_mut();
        // SAFETY: `tm_ptx` is NUL-terminated PTX loaded on the bound CUDA context.
        let rc = unsafe { cu::cuModuleLoadData(&mut cu_mod, tm_ptx.as_ptr().cast()) };
        if rc != cu::cudaError_enum_CUDA_SUCCESS || cu_mod.is_null() {
            return Err(format!("cuModuleLoadData(tonemap) failed ({rc:?})"));
        }
        let mut tonemap = TonemapKernel {
            cuda: Arc::clone(cuda),
            module: cu_mod,
            rgba8_fn: std::ptr::null_mut(),
            scrgb_fn: std::ptr::null_mut(),
            pack_rr_fn: std::ptr::null_mut(),
        };
        tonemap.rgba8_fn = cu_module_function(tonemap.module, c"tonemap_f32_to_rgba8")?;
        tonemap.scrgb_fn = cu_module_function(tonemap.module, c"tonemap_f32_to_scrgb_f16")?;
        tonemap.pack_rr_fn = cu_module_function(tonemap.module, c"pack_dlss_rr_aovs_f16")?;

        let (pipeline, sbt) = initial_pipeline(&optix_ctx, &stream)?;
        let gases = ClassicGases::build(
            cuda,
            &optix_ctx,
            &stream,
            &mut scratch,
            settings.sat_u_segs,
            settings.sat_v_segs,
        )?;
        let d_instances = InstanceBuffer::new(&optix_ctx, &stream);
        let params_buf = DeviceBuffer::zeroed(&stream, std::mem::size_of::<LaunchParams>())
            .map_err(|e| format!("params_buf alloc: {e}"))?;
        let classic_motion_buf = DeviceBuffer::zeroed(&stream, CLASSIC_MOTION_BYTES)
            .map_err(|e| format!("classic_motion_buf alloc: {e}"))?;
        let launch_upload = LaunchUpload::new(cuda)?;
        let buffers = FrameBuffers::new(&stream, DEFAULT_W, DEFAULT_H)?;
        let mut init_warnings = Vec::new();
        let bloom = match FftBloomPass::new(cuda) {
            Ok(b) => Some(b),
            Err(e) => {
                let msg = format!("cuFFT bloom unavailable ({e})");
                eprintln!("nv-demo: {msg}");
                init_warnings.push(msg);
                None
            }
        };
        let gpu_profiler = match GpuPassProfiler::new(cuda) {
            Ok(p) => Some(p),
            Err(e) => {
                let msg = format!("GPU pass profiler unavailable ({e})");
                eprintln!("nv-demo: {msg}");
                init_warnings.push(msg);
                None
            }
        };

        Ok(Self {
            cuda: Arc::clone(cuda),
            stream,
            optix_ctx,
            ser_supported,
            pipeline,
            sbt,
            tonemap,
            scratch,
            gases,
            d_instances,
            ias: None,
            ias_topology: None,
            host_instances: Vec::with_capacity(CLASSIC_MOTION_SLOTS),
            params_buf,
            classic_motion_buf,
            launch_upload,
            buffers,
            denoiser: None,
            denoiser_is_temporal: false,
            denoiser_requested_temporal: settings.temporal_denoiser,
            denoiser_failed: false,
            temporal_has_prev: false,
            bloom,
            gpu_profiler,
            init_warnings,
            prev_camera: None,
            prev_classic_xforms: ClassicXforms::default(),
            frame_index: 0,
        })
    }

    /// Returns whether the active GPU/driver supports OptiX 9 Shader Execution Reordering.
    #[inline]
    pub const fn ser_supported(&self) -> bool {
        self.ser_supported
    }

    /// Returns any non-fatal subsystem initialization warnings (e.g. cuFFT bloom / profiler) so
    /// the UI surfaces them visibly instead of failing silently.
    #[inline]
    pub fn init_warnings(&self) -> &[String] {
        &self.init_warnings
    }

    /// Resets temporal OptiX denoiser history and previous camera reprojection on cuts/resets.
    pub fn reset_temporal_history(&mut self) {
        if let Some(ref mut d) = self.denoiser {
            d.reset();
        }
        self.temporal_has_prev = false;
        self.prev_camera = None;
    }

    /// Recompiles `shaders/raytracer.cu` from disk via NVRTC and atomically swaps the live pipeline.
    pub fn reload_shader(&mut self) -> Result<(), String> {
        self.cuda
            .bind_to_thread()
            .map_err(|e| format!("CUDA bind_to_thread failed: {e}"))?;
        let src = std::fs::read_to_string(RAYTRACER_CU_PATH)
            .map_err(|e| format!("read {RAYTRACER_CU_PATH}: {e}"))?;
        let (pipeline, sbt) = compile_pipeline_from_source(&src, &self.optix_ctx, &self.stream)?;
        self.stream
            .synchronize()
            .map_err(|e| format!("stream sync before shader swap: {e}"))?;
        self.pipeline = pipeline;
        self.sbt = sbt;
        self.reset_temporal_history();
        Ok(())
    }

    fn ensure_resolution(&mut self, width: u32, height: u32) -> Result<(), String> {
        if self.buffers.width == width && self.buffers.height == height {
            return Ok(());
        }
        self.stream
            .synchronize()
            .map_err(|e| format!("stream sync before resize: {e}"))?;
        self.buffers = FrameBuffers::new(&self.stream, width, height)?;
        self.denoiser = None;
        self.denoiser_failed = false;
        self.temporal_has_prev = false;
        self.prev_camera = None;
        Ok(())
    }

    fn update_ias(
        &mut self,
        settings: &DemoSettings,
        spin_rad: f32,
        orbit_rad: f32,
    ) -> Result<ClassicXforms, String> {
        if settings.sat_on
            && !settings.glass_analytic
            && self.gases.glass_mesh_segs != (settings.sat_u_segs, settings.sat_v_segs)
        {
            self.gases.glass_mesh = build_sphere_mesh_gas(
                &self.optix_ctx,
                &self.stream,
                &mut self.scratch,
                settings.sat_u_segs,
                settings.sat_v_segs,
            )?;
            self.gases.glass_mesh_segs = (settings.sat_u_segs, settings.sat_v_segs);
            self.ias = None;
            self.ias_topology = None;
        }

        let fractal_xform = fractal_instance_transform(
            settings.fractal_translate,
            [
                settings.rot_x,
                settings.rot_y + spin_rad.to_degrees(),
                settings.rot_z,
            ],
            settings.obj_scale,
        );

        let topo_key = IasTopologyKey::from_settings(settings);
        self.host_instances.clear();

        let mut i0 = Instance::new(&self.gases.floor);
        i0.id = 0;
        i0.sbt_offset = 0;
        i0.flags = OPTIX_INST_DISABLE_ANYHIT;
        self.host_instances.push(i0);

        let mut i1 = Instance::new(&self.gases.fractal);
        i1.id = 1;
        i1.sbt_offset = 2;
        i1.flags = OPTIX_INST_DISABLE_ANYHIT;
        i1.transform = fractal_xform;
        self.host_instances.push(i1);

        if settings.sat_on && settings.sat_count > 0 {
            let count = (settings.sat_count as usize).min(MAX_SATELLITES);
            let (gas, sbt_off) = if settings.glass_analytic {
                (&self.gases.glass_analytic, 4)
            } else {
                (&self.gases.glass_mesh, 0)
            };
            for idx in 0..count {
                let base = 42u32
                    .wrapping_mul(747_796_405)
                    .wrapping_add((idx as u32).wrapping_mul(2_891_336_453));
                let u0 = splitmix32(base ^ 0x1111_1111);
                let u1 = splitmix32(base ^ 0x2222_2222);
                let u2 = splitmix32(base ^ 0x3333_3333);
                let u3 = splitmix32(base ^ 0x4444_4444);
                let u4 = splitmix32(base ^ 0x5555_5555);
                let u5 = splitmix32(base ^ 0x6666_6666);
                let u6 = splitmix32(base ^ 0x7777_7777);

                let r = 0.14 + 0.14 * u0;
                let t_orbit = (idx as f32 + 0.15 + 0.70 * u1) / (count as f32);
                let orbit_r = 1.65 + 1.15 * t_orbit;
                let height = -0.35 + 1.05 * u2;
                let angle = u3 * std::f32::consts::TAU + orbit_rad * (0.65 + 0.75 * u4);
                let bob = (orbit_rad * (1.2 + u5) + u6 * std::f32::consts::TAU).sin() * 0.18;
                let px = orbit_r * angle.cos();
                let py = height + bob;
                let pz = orbit_r * angle.sin();
                let hue_byte = ((idx as f32 / count as f32) * 255.0).round() as u32 & 0xFF;

                let mut inst = Instance::new(gas);
                inst.id = 2 | (hue_byte << 8);
                inst.sbt_offset = sbt_off;
                inst.flags = OPTIX_INST_DISABLE_ANYHIT;
                let local = [r, 0.0, 0.0, px, 0.0, r, 0.0, py, 0.0, 0.0, r, pz];
                inst.transform = compose_affine_3x4(fractal_xform, local);
                self.host_instances.push(inst);
            }
        }

        if settings.neon_on {
            let mut i3 = Instance::new(&self.gases.neon);
            i3.id = 3;
            i3.sbt_offset = 0;
            i3.flags = OPTIX_INST_DISABLE_ANYHIT;
            i3.transform = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.24, 0.0, 0.0, 1.0, 0.0];
            self.host_instances.push(i3);
        }

        if settings.omm_mode == 1 || settings.omm_mode == 2 {
            let gas = if settings.omm_mode == 1 {
                &self.gases.omm.gas
            } else {
                &self.gases.omm.anyhit_gas
            };
            let mut i4 = Instance::new(gas);
            i4.id = 4;
            i4.sbt_offset = 6;
            i4.flags = 0;
            self.host_instances.push(i4);
        }

        for (slot, inst) in self.host_instances.iter_mut().enumerate() {
            inst.id |= (slot as u32) << CLASSIC_SLOT_SHIFT;
        }
        let xforms = ClassicXforms::capture(&self.host_instances);
        let force_rebuild = self.ias.is_none() || self.ias_topology != Some(topo_key);

        self.d_instances
            .upload_all(&self.stream, &self.host_instances)
            .map_err(|e| format!("IAS upload failed: {e}"))?;
        // SAFETY: all OptiX launches on `self.stream` precede this update/build strictly in order.
        unsafe {
            Accel::instances_into(
                &self.optix_ctx,
                &self.stream,
                &mut self.scratch,
                &self.d_instances,
                BuildOptions {
                    allow_update: true,
                    prefer_fast_trace: true,
                    compact: false,
                    ..Default::default()
                },
                force_rebuild,
                &mut self.ias,
            )
        }
        .map_err(|e| format!("IAS build failed: {e}"))?;
        self.ias_topology = Some(topo_key);
        Ok(xforms)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "renders one complete GPU frame into caller-owned device buffers"
    )]
    fn render_into_ptrs(
        &mut self,
        settings: &DemoSettings,
        camera: &CameraFrame,
        width: u32,
        height: u32,
        accum_count: u32,
        sim_time: f32,
        spin_rad: f32,
        orbit_rad: f32,
        out_rgba8_ptr: u64,
        out_hdr_ptr: Option<u64>,
        out_depth_ptr: u64,
        out_motion_ptr: u64,
        out_rr: Option<(u64, u64, u64, u64)>,
        status_out: &mut Option<String>,
    ) -> Result<([f32; 2], GpuPassSample, bool, bool), String> {
        self.cuda
            .bind_to_thread()
            .map_err(|e| format!("CUDA bind_to_thread failed: {e}"))?;
        self.ensure_resolution(width, height)?;
        let prof_slot = self
            .gpu_profiler
            .as_mut()
            .map(|p| p.begin_frame(&self.stream));

        let omm_phase = ((sim_time * 14.0).floor().rem_euclid(OMM_PHASES as f32)) as u32;
        if settings.omm_mode == 1 {
            self.gases
                .omm
                .update_phase(&self.stream, &mut self.scratch, omm_phase)?;
        }

        let cur_xforms = self.update_ias(settings, spin_rad, orbit_rad)?;
        let mut motion_table = [IDENTITY_3X4; CLASSIC_MOTION_SLOTS];
        let motion_count = cur_xforms.motion_to(&self.prev_classic_xforms, &mut motion_table);
        let handle = self
            .ias
            .as_ref()
            .ok_or_else(|| "IAS missing after update".to_string())?
            .handle();

        let dlss_any = settings.dlss_active();
        let jitter = if dlss_any {
            let phase = (self.frame_index % 16) + 1;
            [halton(phase, 2) - 0.5, halton(phase, 3) - 0.5]
        } else {
            [0.0, 0.0]
        };

        let (p0, p1, p2, p3) = match settings.fractal_kind {
            1 => (
                [
                    settings.box_scale,
                    16.0,
                    settings.box_fold,
                    settings.box_min_r,
                ],
                [settings.box_fixed_r, 0.0, settings.box_iter as f32, 0.0],
                [0.0; 4],
                [2.0, 0.0, 0.0, 0.0],
            ),
            2 => (
                [settings.kifs_scale, 16.0, 0.0, 0.0],
                [
                    settings.kifs_rot1.to_radians(),
                    settings.kifs_rot2.to_radians(),
                    settings.kifs_iter as f32,
                    0.0,
                ],
                [
                    settings.kifs_offset[0],
                    settings.kifs_offset[1],
                    settings.kifs_offset[2],
                    0.0,
                ],
                [settings.kifs_thickness, 0.5, 0.0, 0.0],
            ),
            _ => (
                [
                    settings.bulb_power,
                    settings.bulb_bailout,
                    if settings.bulb_julia { 1.0 } else { 0.0 },
                    0.0,
                ],
                [0.0, 0.0, settings.bulb_iter as f32, 0.0],
                [
                    settings.bulb_c[0],
                    settings.bulb_c[1],
                    settings.bulb_c[2],
                    0.0,
                ],
                [1.0, 1.0, 0.0, 0.0],
            ),
        };

        let prev_cam = self.prev_camera.unwrap_or(*camera);
        let sun = settings.sun_dir();
        let ser_active = settings.enable_ser && self.ser_supported;
        let depth_ptr = if dlss_any && out_depth_ptr != 0 {
            out_depth_ptr
        } else {
            self.buffers.depth_f32.cu_deviceptr()
        };
        let motion_ptr = if dlss_any && out_motion_ptr != 0 {
            out_motion_ptr
        } else {
            self.buffers.motion_f32.cu_deviceptr()
        };
        let want_rr_albedo = settings.ai_mode == AiMode::DlssRr && out_rr.is_some();

        let lp = LaunchParams {
            out_color_f32: self.buffers.color_f32.cu_deviceptr(),
            out_albedo_f32: self.buffers.albedo_f32.cu_deviceptr(),
            out_normal_f32: self.buffers.normal_f32.cu_deviceptr(),
            handle,
            out_motion_f32: motion_ptr,
            out_depth_f32: depth_ptr,
            out_diffuse_albedo_f32: if want_rr_albedo {
                self.buffers.diffuse_f32.cu_deviceptr()
            } else {
                0
            },
            out_spec_albedo_f32: if want_rr_albedo {
                self.buffers.spec_f32.cu_deviceptr()
            } else {
                0
            },
            classic_motion: self.classic_motion_buf.cu_deviceptr(),
            width,
            height,
            frame_index: self.frame_index,
            spp: settings.spp.clamp(1, 16),
            bounces: settings.bounces.clamp(1, 12),
            accum_count: if dlss_any { 0 } else { accum_count },
            enable_shadows: u32::from(settings.enable_shadows),
            enable_ser: u32::from(ser_active),
            fractal_kind: settings.fractal_kind,
            aov_mode: settings.aov_mode,
            classic_motion_count: motion_count,
            time: sim_time,
            jitter_x: jitter[0],
            jitter_y: jitter[1],
            cam_pos: [
                camera.pos[0],
                camera.pos[1],
                camera.pos[2],
                settings.aperture,
            ],
            cam_forward: [camera.forward[0], camera.forward[1], camera.forward[2], 0.0],
            cam_right: [
                camera.right[0],
                camera.right[1],
                camera.right[2],
                settings.focus_dist,
            ],
            cam_up: [
                camera.up[0],
                camera.up[1],
                camera.up[2],
                camera.tan_half_fov,
            ],
            prev_cam_pos: [prev_cam.pos[0], prev_cam.pos[1], prev_cam.pos[2], 0.0],
            prev_cam_forward: [
                prev_cam.forward[0],
                prev_cam.forward[1],
                prev_cam.forward[2],
                0.0,
            ],
            prev_cam_right: [prev_cam.right[0], prev_cam.right[1], prev_cam.right[2], 0.0],
            prev_cam_up: [
                prev_cam.up[0],
                prev_cam.up[1],
                prev_cam.up[2],
                prev_cam.tan_half_fov,
            ],
            fractal_p0: p0,
            fractal_p1: p1,
            fractal_p2: p2,
            fractal_p3: p3,
            fractal_r0: [
                settings.detail_eps,
                settings.fudge,
                settings.norm_eps,
                settings.march_steps as f32,
            ],
            fractal_r1: [
                settings.metallic,
                settings.trap_scale,
                settings.palette_shift,
                settings.sun_intensity,
            ],
            sun_dir: [sun[0], sun[1], sun[2], settings.roughness],
            floor_params: [
                settings.floor_rough,
                settings.floor_scratch,
                settings.floor_scale,
                settings.floor_metal,
            ],
            sky_params: [
                settings.sky_intensity,
                0.0,
                settings.horizon_haze,
                settings.sky_mode as f32,
            ],
            glass_params: [
                settings.glass_ior,
                settings.glass_absorb,
                settings.glass_rough,
                omm_phase as f32,
            ],
            env_params: settings.env.pack(settings.sky_mode),
        };

        self.launch_upload.upload(
            &self.stream,
            &lp,
            &mut self.params_buf,
            &motion_table,
            &mut self.classic_motion_buf,
        )?;
        if let (Some(prof), Some(slot)) = (self.gpu_profiler.as_ref(), prof_slot) {
            prof.mark_accel_end(slot, &self.stream);
        }

        // 1. OptiX 9 Ray Tracing (RT Cores)
        {
            let _nvtx = crate::nvtx::NvtxRange::new(c"OptiX RT", crate::nvtx::COLOR_RT);
            // SAFETY: `self.params_buf` matches `LaunchParams` layout and all device pointers
            // stay alive through the end-of-frame stream sync.
            unsafe {
                self.pipeline.launch(
                    &self.stream,
                    &self.params_buf,
                    &self.sbt,
                    [width, height, 1],
                )
            }
            .map_err(|e| format!("OptiX launch failed: {e}"))?;
        }
        self.prev_camera = Some(*camera);
        self.prev_classic_xforms = cur_xforms;
        self.frame_index = self.frame_index.wrapping_add(1);
        if let (Some(prof), Some(slot)) = (self.gpu_profiler.as_ref(), prof_slot) {
            prof.mark_rt_end(slot, &self.stream);
        }

        // 2. OptiX AI Denoiser (Tensor Cores, when AiMode::Optix on Beauty pass)
        let mut display_src_ptr = self.buffers.color_f32.cu_deviceptr();
        let mut denoised_ran = false;
        if settings.ai_mode == AiMode::Optix && settings.aov_mode == 0 {
            if denoiser_needs_create(
                self.denoiser.is_some(),
                self.denoiser_failed,
                self.denoiser_requested_temporal,
                settings.temporal_denoiser,
            ) {
                self.denoiser_requested_temporal = settings.temporal_denoiser;
                if self.denoiser.is_some()
                    && let Err(sync_err) = self.stream.synchronize()
                {
                    eprintln!("nv-demo: stream sync before denoiser recreate: {sync_err}");
                }
                self.denoiser = None;
                self.temporal_has_prev = false;
                match create_denoiser(
                    &self.optix_ctx,
                    &self.stream,
                    width,
                    height,
                    settings.temporal_denoiser,
                ) {
                    Ok((d, is_temp, note)) => {
                        self.denoiser = Some(d);
                        self.denoiser_is_temporal = is_temp;
                        self.denoiser_failed = false;
                        if let Some(msg) = note {
                            *status_out = Some(msg);
                        }
                    }
                    Err(e) => {
                        self.denoiser_failed = true;
                        self.denoiser_is_temporal = false;
                        *status_out = Some(e);
                    }
                }
            }
            if self.denoiser.is_some() {
                let _nvtx =
                    crate::nvtx::NvtxRange::new(c"OptiX Denoise", crate::nvtx::COLOR_DENOISE);
                let is_temporal = self.denoiser_is_temporal;
                let has_prev = self.temporal_has_prev;
                let invoke_res: Result<(), String> = (|| {
                    let denoiser = self
                        .denoiser
                        .as_mut()
                        .ok_or_else(|| "denoiser missing".to_string())?;
                    let flow = if is_temporal {
                        Some(
                            Image::new(&self.buffers.motion_f32, width, height)
                                .map_err(|e| format!("denoiser flow image: {e}"))?,
                        )
                    } else {
                        None
                    };
                    let guides = Guides {
                        albedo: Some(
                            Image::new(&self.buffers.albedo_f32, width, height)
                                .map_err(|e| format!("denoiser albedo image: {e}"))?,
                        ),
                        normal: Some(
                            Image::new(&self.buffers.normal_f32, width, height)
                                .map_err(|e| format!("denoiser normal image: {e}"))?,
                        ),
                        flow,
                        ..Default::default()
                    };
                    let previous = if is_temporal {
                        let prev_buf = if has_prev {
                            &self.buffers.prev_denoised_f32
                        } else {
                            &self.buffers.color_f32
                        };
                        Some(
                            Image::new(prev_buf, width, height)
                                .map_err(|e| format!("denoiser previous image: {e}"))?,
                        )
                    } else {
                        None
                    };
                    let layer = Layer {
                        input: Image::new(&self.buffers.color_f32, width, height)
                            .map_err(|e| format!("denoiser input image: {e}"))?,
                        output: Image::new(&self.buffers.denoised_f32, width, height)
                            .map_err(|e| format!("denoiser output image: {e}"))?,
                        previous,
                        aov: AovType::Beauty,
                    };
                    let d_params = optix_denoiser_params(is_temporal);
                    // SAFETY: all guide/input/output buffers remain alive through `self.stream.synchronize()`.
                    unsafe { denoiser.invoke(&self.stream, &guides, &[layer], d_params) }
                        .map_err(|e| format!("OptiX denoiser invoke failed: {e}"))?;
                    Ok(())
                })();
                match invoke_res {
                    Ok(()) => {
                        if self.denoiser_is_temporal {
                            // SAFETY: both buffers have identical size on `self.stream`.
                            let rc = unsafe {
                                cu::cuMemcpyDtoDAsync_v2(
                                    self.buffers.prev_denoised_f32.cu_deviceptr(),
                                    self.buffers.denoised_f32.cu_deviceptr(),
                                    self.buffers.denoised_f32.num_bytes(),
                                    self.stream.cu_stream(),
                                )
                            };
                            if rc == cu::cudaError_enum_CUDA_SUCCESS {
                                self.temporal_has_prev = true;
                            } else {
                                self.temporal_has_prev = false;
                                if let Some(ref mut d) = self.denoiser {
                                    d.reset();
                                }
                                *status_out = Some(format!(
                                    "OptiX temporal history copy failed ({rc:?}); reset temporal history"
                                ));
                            }
                        }
                        display_src_ptr = self.buffers.denoised_f32.cu_deviceptr();
                        denoised_ran = true;
                    }
                    Err(e) => {
                        if let Err(sync_err) = self.stream.synchronize() {
                            eprintln!(
                                "nv-demo: stream sync before dropping failed denoiser: {sync_err}"
                            );
                        }
                        self.denoiser = None;
                        self.denoiser_is_temporal = false;
                        self.denoiser_failed = true;
                        self.temporal_has_prev = false;
                        *status_out = Some(format!("{e}; continuing undenoised"));
                    }
                }
            }
        } else {
            // Leaving OptiX beauty denoising invalidates temporal history so returning later
            // starts a clean sequence instead of feeding stale frames.
            if let Some(ref mut d) = self.denoiser {
                d.reset();
            }
            self.temporal_has_prev = false;
        }
        if let (Some(prof), Some(slot)) = (self.gpu_profiler.as_ref(), prof_slot) {
            prof.mark_denoise_end(slot, &self.stream);
        }

        // 3. cuFFT 2D Diffraction Bloom (Beauty pass, skip raw DLSS-RR pre-denoise & split A/B)
        if should_run_bloom(settings, denoised_ran, self.bloom.is_some()) {
            if !denoised_ran {
                // Never mutate `color_f32` in-place: `raytracer.cu` reads it on progressive
                // accumulation (`accum_count > 0`), so copy to `denoised_f32` before blooming.
                // SAFETY: `color_f32` and `denoised_f32` have identical sizes on `self.stream`.
                let rc = unsafe {
                    cu::cuMemcpyDtoDAsync_v2(
                        self.buffers.denoised_f32.cu_deviceptr(),
                        self.buffers.color_f32.cu_deviceptr(),
                        self.buffers.color_f32.num_bytes(),
                        self.stream.cu_stream(),
                    )
                };
                if rc != cu::cudaError_enum_CUDA_SUCCESS {
                    return Err(format!(
                        "bloom source copy cuMemcpyDtoDAsync_v2 failed ({rc:?})"
                    ));
                }
                display_src_ptr = self.buffers.denoised_f32.cu_deviceptr();
            }
            if let Some(ref mut bloom) = self.bloom {
                let _nvtx = crate::nvtx::NvtxRange::new(c"cuFFT Bloom", crate::nvtx::COLOR_BLOOM);
                // SAFETY: `display_src_ptr` points to `self.buffers.denoised_f32` (`float4`,
                // `width * height * 16` bytes) allocated on `self.cuda` and ordered on `self.stream`.
                unsafe {
                    bloom.apply(
                        &self.stream,
                        display_src_ptr,
                        width,
                        height,
                        settings.bloom_threshold,
                        settings.bloom_intensity,
                        settings.bloom_blades,
                    )?;
                }
            }
        }
        if let (Some(prof), Some(slot)) = (self.gpu_profiler.as_ref(), prof_slot) {
            prof.mark_bloom_end(slot, &self.stream);
        }

        // 4. Tonemap (ACES RGBA8 + optional scRGB FP16) & DLSS-RR FP16 AOV packing
        {
            let _nvtx = crate::nvtx::NvtxRange::new(c"Tonemap", crate::nvtx::COLOR_TONEMAP);
            let gx = width.div_ceil(16);
            let gy = height.div_ceil(16);
            let raw_ptr = self.buffers.color_f32.cu_deviceptr();
            let split_x = if settings.split_compare && denoised_ran && settings.aov_mode == 0 {
                settings.split_x.clamp(0.05, 0.95)
            } else {
                -1.0
            };

            if out_rgba8_ptr != 0 {
                let mut src = display_src_ptr;
                let mut dst = out_rgba8_ptr;
                let mut w = width;
                let mut h = height;
                let mut exp = settings.exposure;
                let mut mode = settings.aov_mode;
                let mut right = raw_ptr;
                let mut sx = split_x;
                let mut args: [*mut c_void; 8] = [
                    (&raw mut src).cast(),
                    (&raw mut dst).cast(),
                    (&raw mut w).cast(),
                    (&raw mut h).cast(),
                    (&raw mut exp).cast(),
                    (&raw mut mode).cast(),
                    (&raw mut right).cast(),
                    (&raw mut sx).cast(),
                ];
                // SAFETY: matches `tonemap_f32_to_rgba8` ABI; buffers are sized for `width * height`.
                let rc = unsafe {
                    cu::cuLaunchKernel(
                        self.tonemap.rgba8_fn,
                        gx,
                        gy,
                        1,
                        16,
                        16,
                        1,
                        0,
                        self.stream.cu_stream(),
                        args.as_mut_ptr(),
                        std::ptr::null_mut(),
                    )
                };
                if rc != cu::cudaError_enum_CUDA_SUCCESS {
                    return Err(format!("tonemap_f32_to_rgba8 failed ({rc:?})"));
                }
            }

            if let Some(hdr_ptr) = out_hdr_ptr
                && hdr_ptr != 0
            {
                let mut src = display_src_ptr;
                let mut dst = hdr_ptr;
                let mut w = width;
                let mut h = height;
                let mut exp = settings.exposure;
                let mut mode = settings.aov_mode;
                let mut right = raw_ptr;
                let mut sx = split_x;
                let mut args: [*mut c_void; 8] = [
                    (&raw mut src).cast(),
                    (&raw mut dst).cast(),
                    (&raw mut w).cast(),
                    (&raw mut h).cast(),
                    (&raw mut exp).cast(),
                    (&raw mut mode).cast(),
                    (&raw mut right).cast(),
                    (&raw mut sx).cast(),
                ];
                // SAFETY: matches `tonemap_f32_to_scrgb_f16` ABI; buffers are sized for `width * height`.
                let rc = unsafe {
                    cu::cuLaunchKernel(
                        self.tonemap.scrgb_fn,
                        gx,
                        gy,
                        1,
                        16,
                        16,
                        1,
                        0,
                        self.stream.cu_stream(),
                        args.as_mut_ptr(),
                        std::ptr::null_mut(),
                    )
                };
                if rc != cu::cudaError_enum_CUDA_SUCCESS {
                    return Err(format!("tonemap_f32_to_scrgb_f16 failed ({rc:?})"));
                }
            }

            if want_rr_albedo && let Some((rr_c, rr_d, rr_s, rr_n)) = out_rr {
                let mut sc = self.buffers.color_f32.cu_deviceptr();
                let mut sd = self.buffers.diffuse_f32.cu_deviceptr();
                let mut ss = self.buffers.spec_f32.cu_deviceptr();
                let mut sn = self.buffers.normal_f32.cu_deviceptr();
                let mut dc = rr_c;
                let mut dd = rr_d;
                let mut ds = rr_s;
                let mut dn = rr_n;
                let mut w = width;
                let mut h = height;
                let mut args: [*mut c_void; 10] = [
                    (&raw mut sc).cast(),
                    (&raw mut sd).cast(),
                    (&raw mut ss).cast(),
                    (&raw mut sn).cast(),
                    (&raw mut dc).cast(),
                    (&raw mut dd).cast(),
                    (&raw mut ds).cast(),
                    (&raw mut dn).cast(),
                    (&raw mut w).cast(),
                    (&raw mut h).cast(),
                ];
                // SAFETY: matches `pack_dlss_rr_aovs_f16` ABI; all 8 buffers have `width * height` texels.
                let rc = unsafe {
                    cu::cuLaunchKernel(
                        self.tonemap.pack_rr_fn,
                        gx,
                        gy,
                        1,
                        16,
                        16,
                        1,
                        0,
                        self.stream.cu_stream(),
                        args.as_mut_ptr(),
                        std::ptr::null_mut(),
                    )
                };
                if rc != cu::cudaError_enum_CUDA_SUCCESS {
                    return Err(format!("pack_dlss_rr_aovs_f16 failed ({rc:?})"));
                }
            }
        }

        if let (Some(prof), Some(slot)) = (self.gpu_profiler.as_mut(), prof_slot) {
            prof.mark_frame_end(slot, &self.stream);
        }

        // Single end-of-frame fence.
        self.stream
            .synchronize()
            .map_err(|e| format!("CUDA end-of-frame sync failed: {e}"))?;
        let pass_ms = self
            .gpu_profiler
            .as_mut()
            .map(GpuPassProfiler::poll_completed)
            .unwrap_or_default();
        Ok((
            jitter,
            pass_ms,
            ser_active,
            self.denoiser_is_temporal && denoised_ran,
        ))
    }

    /// Synchronously renders one `width x height` `RGBA8` frame and downloads it to host memory.
    ///
    /// Used by the `#[ignore]` RTX GPU smoke test to validate the full OptiX 9 Classic pipeline.
    #[cfg(test)]
    pub fn render_single_rgba8(
        &mut self,
        settings: &DemoSettings,
        camera: &CameraFrame,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String> {
        let byte_len = (width as usize) * (height as usize) * 4;
        let out_buf = DeviceBuffer::<u8>::zeroed(&self.stream, byte_len)
            .map_err(|e| format!("smoke out_buf alloc: {e}"))?;
        let mut status = None;
        self.render_into_ptrs(
            settings,
            camera,
            width,
            height,
            0,
            0.0,
            0.0,
            0.0,
            out_buf.cu_deviceptr(),
            None,
            0,
            0,
            None,
            &mut status,
        )?;
        let mut host = vec![0u8; byte_len];
        // SAFETY: `out_buf` is synchronized and holds `byte_len` bytes on `self.cuda`.
        let rc = unsafe {
            cu::cuMemcpyDtoH_v2(host.as_mut_ptr().cast(), out_buf.cu_deviceptr(), byte_len)
        };
        if rc != cu::cudaError_enum_CUDA_SUCCESS {
            return Err(format!("smoke cuMemcpyDtoH failed ({rc:?})"));
        }
        Ok(host)
    }
}

// --- Background Render Thread ---

struct SharedState {
    latest: RenderState,
    available_bufs: [bool; 2],
    targets_gen: u64,
    pending_cmds: usize,
    shutdown: bool,
}

impl SharedState {
    fn return_buffer(&mut self, idx: usize, gen_id: u64) -> bool {
        if gen_id == self.targets_gen && idx < 2 {
            self.available_bufs[idx] = true;
            true
        } else {
            false
        }
    }

    fn adopt_targets_gen(&mut self, gen_id: u64) {
        self.targets_gen = gen_id;
        self.available_bufs = [true, true];
    }
}

/// Handle controlling the background OptiX 9 rendering thread.
pub struct RenderHandle {
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    cmd_tx: mpsc::Sender<WorkerCmd>,
    evt_rx: mpsc::Receiver<WorkerEvent>,
    join: Option<JoinHandle<()>>,
}

impl RenderHandle {
    /// Spawns the background OptiX 9 worker thread on `cuda`.
    pub fn spawn(
        cuda: Arc<CudaContext>,
        initial_targets: SharedBufferPtrs,
        initial_state: RenderState,
    ) -> Result<Self, String> {
        let shared = Arc::new((
            Mutex::new(SharedState {
                latest: initial_state,
                available_bufs: [true, true],
                targets_gen: 0,
                pending_cmds: 0,
                shutdown: false,
            }),
            Condvar::new(),
        ));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        let shared_w = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name("nv-demo-optix".to_string())
            .spawn(move || {
                crate::nvtx::name_current_thread(c"OptiX Render Worker");
                worker_loop(cuda, initial_targets, shared_w, cmd_rx, evt_tx);
            })
            .map_err(|e| format!("failed to spawn OptiX worker thread: {e}"))?;
        Ok(Self {
            shared,
            cmd_tx,
            evt_rx,
            join: Some(join),
        })
    }

    /// Publishes the latest camera & settings snapshot (latest-state coalesced, non-blocking).
    pub fn update_state(&self, state: RenderState) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        guard.latest = state;
        cv.notify_one();
    }

    /// Synchronously swaps double-buffered shared target pointers on the worker thread.
    ///
    /// Waits until the worker finishes any in-flight GPU frame on the previous targets,
    /// synchronizes CUDA, adopts `ptrs` under `gen_id`, resets buffer availability, and sends its
    /// acknowledgement, preventing GPU UAF when dropping the old `SharedBuffer`s.
    pub fn set_targets(&self, ptrs: SharedBufferPtrs, gen_id: u64) -> Result<(), String> {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        self.send(WorkerCmd::SetTargets {
            ptrs,
            gen_id,
            ack_tx,
        });
        match ack_rx.recv_timeout(TARGET_SWAP_ACK_TIMEOUT) {
            Ok(()) => Ok(()),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("render worker exited before acknowledging target swap".to_string())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err("timed out waiting for render worker target swap ack".to_string())
            }
        }
    }

    /// Returns buffer slot `0` or `1` after Vulkan has finished copying from it.
    pub fn return_buffer(&self, idx: usize, gen_id: u64) {
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        if guard.return_buffer(idx, gen_id) {
            cv.notify_one();
        }
    }

    /// Enqueues a discrete command (`SetTargets`, `ReloadShader`, `ResetAccum`, `Shutdown`).
    pub fn send(&self, cmd: WorkerCmd) {
        let is_shutdown = matches!(cmd, WorkerCmd::Shutdown);
        let sent = self.cmd_tx.send(cmd).is_ok();
        let (lock, cv) = &*self.shared;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        if is_shutdown {
            guard.shutdown = true;
        }
        if sent {
            guard.pending_cmds = guard.pending_cmds.saturating_add(1);
        }
        cv.notify_one();
    }

    /// Non-blocking poll for worker events (`Ready`, `Frame`, `Status`, `Fatal`).
    pub fn try_recv(&self) -> Option<WorkerEvent> {
        self.evt_rx.try_recv().ok()
    }

    /// Requests a clean worker shutdown and joins the thread.
    pub fn shutdown(&mut self) {
        self.send(WorkerCmd::Shutdown);
        if let Some(j) = self.join.take()
            && j.join().is_err()
        {
            eprintln!("nv-demo: OptiX render worker thread panicked during shutdown");
        }
    }
}

impl Drop for RenderHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(
    cuda: Arc<CudaContext>,
    mut targets: SharedBufferPtrs,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    cmd_rx: mpsc::Receiver<WorkerCmd>,
    evt_tx: mpsc::Sender<WorkerEvent>,
) {
    let initial = {
        let guard = shared.0.lock().unwrap_or_else(|p| p.into_inner());
        guard.latest
    };
    let mut rig = match OptixRig::new(&cuda, &initial.settings) {
        Ok(r) => r,
        Err(e) => {
            let _ = evt_tx.send(WorkerEvent::Fatal(e));
            return;
        }
    };
    let _ = evt_tx.send(WorkerEvent::Ready {
        ser_supported: rig.ser_supported(),
    });
    if !rig.init_warnings().is_empty() {
        let _ = evt_tx.send(WorkerEvent::Status(format!(
            "Init warning: {}",
            rig.init_warnings().join(" | ")
        )));
    }

    let mut targets_gen: u64 = 0;
    let mut last_state = initial;
    let mut accum_count: u32 = 0;
    let mut next_buf: usize = 0;
    let mut sim_time: f32 = 0.0;
    let mut spin_rad: f32 = 0.0;
    let mut orbit_rad: f32 = 0.0;
    let mut last_tick = Instant::now();

    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                WorkerCmd::SetTargets {
                    ptrs,
                    gen_id,
                    ack_tx,
                } => {
                    targets = ptrs;
                    targets_gen = gen_id;
                    accum_count = 0;
                    next_buf = 0;
                    rig.reset_temporal_history();
                    {
                        let mut guard = shared.0.lock().unwrap_or_else(|p| p.into_inner());
                        guard.adopt_targets_gen(gen_id);
                        guard.pending_cmds = guard.pending_cmds.saturating_sub(1);
                    }
                    let _ = ack_tx.send(());
                }
                WorkerCmd::ReloadShader => {
                    {
                        let mut guard = shared.0.lock().unwrap_or_else(|p| p.into_inner());
                        guard.pending_cmds = guard.pending_cmds.saturating_sub(1);
                    }
                    match rig.reload_shader() {
                        Ok(()) => {
                            accum_count = 0;
                            let _ = evt_tx.send(WorkerEvent::Status(
                                "Reloaded shaders/raytracer.cu via NVRTC".to_string(),
                            ));
                        }
                        Err(e) => {
                            let _ = evt_tx
                                .send(WorkerEvent::Status(format!("Shader reload failed: {e}")));
                        }
                    }
                }
                WorkerCmd::ResetAccum => {
                    {
                        let mut guard = shared.0.lock().unwrap_or_else(|p| p.into_inner());
                        guard.pending_cmds = guard.pending_cmds.saturating_sub(1);
                    }
                    accum_count = 0;
                    rig.reset_temporal_history();
                }
                WorkerCmd::Shutdown => {
                    let mut guard = shared.0.lock().unwrap_or_else(|p| p.into_inner());
                    guard.pending_cmds = guard.pending_cmds.saturating_sub(1);
                    return;
                }
            }
        }

        let Some((state, buf_idx)) = ({
            let (lock, cv) = &*shared;
            let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if guard.shutdown {
                    return;
                }
                if guard.pending_cmds > 0 {
                    break None;
                }
                if guard.available_bufs[next_buf] {
                    guard.available_bufs[next_buf] = false;
                    let chosen = next_buf;
                    next_buf ^= 1;
                    break Some((guard.latest, chosen));
                }
                if guard.available_bufs[next_buf ^ 1] {
                    let chosen = next_buf ^ 1;
                    guard.available_bufs[chosen] = false;
                    break Some((guard.latest, chosen));
                }
                guard = cv.wait(guard).unwrap_or_else(|p| p.into_inner());
            }
        }) else {
            continue;
        };

        let now = Instant::now();
        let dt = (now - last_tick).as_secs_f32().clamp(0.0, 0.1);
        last_tick = now;
        sim_time += dt;

        let animated = state.settings.auto_rotate
            || (state.settings.sat_on && state.settings.sat_orbit && state.settings.sat_count > 0)
            || state.settings.neon_on
            || state.settings.omm_mode != 0;
        if state.settings.auto_rotate {
            spin_rad = (spin_rad + state.settings.rotate_speed.to_radians() * dt)
                .rem_euclid(std::f32::consts::TAU);
        }
        if state.settings.sat_on && state.settings.sat_orbit && state.settings.sat_count > 0 {
            orbit_rad =
                (orbit_rad + state.settings.sat_orbit_speed * dt).rem_euclid(std::f32::consts::TAU);
        }
        if settings_need_temporal_cut(&last_state.settings, &state.settings) {
            rig.reset_temporal_history();
        }
        if state != last_state || animated || state.settings.dlss_active() {
            accum_count = 0;
            last_state = state;
        }

        let rr_ptrs = targets.rr.map(|r| {
            (
                r.color[buf_idx],
                r.diffuse[buf_idx],
                r.specular[buf_idx],
                r.normal[buf_idx],
            )
        });
        let hdr_ptr = targets.hdr.map(|h| h[buf_idx]);
        let mut status_msg = None;
        let frame_start = Instant::now();
        match rig.render_into_ptrs(
            &state.settings,
            &state.camera,
            targets.width,
            targets.height,
            accum_count,
            sim_time,
            spin_rad,
            orbit_rad,
            targets.rgba[buf_idx],
            hdr_ptr,
            targets.depth[buf_idx],
            targets.motion[buf_idx],
            rr_ptrs,
            &mut status_msg,
        ) {
            Ok((jitter, pass_ms, ser_active, denoiser_temporal_active)) => {
                #[cfg(not(feature = "ngx"))]
                let _ = jitter;
                if let Some(msg) = status_msg {
                    let _ = evt_tx.send(WorkerEvent::Status(msg));
                }
                let frame_ms = frame_start.elapsed().as_secs_f32() * 1000.0;
                let _ = evt_tx.send(WorkerEvent::Frame(FrameReport {
                    buf_idx,
                    gen_id: targets_gen,
                    width: targets.width,
                    height: targets.height,
                    accum_count,
                    #[cfg(feature = "ngx")]
                    camera: state.camera,
                    #[cfg(feature = "ngx")]
                    jitter,
                    pass_ms,
                    frame_ms,
                    ser_active,
                    denoiser_temporal_active,
                }));
                accum_count = accum_count.saturating_add(1);
            }
            Err(e) => {
                let _ = evt_tx.send(WorkerEvent::Fatal(e));
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_params_abi_matches_cuda_raytracer_static_asserts() {
        assert_eq!(std::mem::size_of::<LaunchParams>(), 448);
        assert_eq!(std::mem::offset_of!(LaunchParams, classic_motion), 64);
        assert_eq!(std::mem::offset_of!(LaunchParams, width), 72);
        assert_eq!(std::mem::offset_of!(LaunchParams, jitter_x), 120);
        assert_eq!(std::mem::offset_of!(LaunchParams, cam_pos), 128);
        assert_eq!(std::mem::offset_of!(LaunchParams, prev_cam_pos), 192);
        assert_eq!(std::mem::offset_of!(LaunchParams, fractal_p0), 256);
        assert_eq!(std::mem::offset_of!(LaunchParams, sun_dir), 352);
        assert_eq!(std::mem::offset_of!(LaunchParams, env_params), 416);
    }

    #[test]
    fn ai_mode_step_skips_unavailable_ngx_modes() {
        let no_ngx = AiCapabilities {
            dlss_sr: false,
            dlss_rr: false,
        };
        assert_eq!(AiMode::Off.step(1, no_ngx), AiMode::Optix);
        assert_eq!(AiMode::Optix.step(1, no_ngx), AiMode::Off);
        assert_eq!(AiMode::Off.step(-1, no_ngx), AiMode::Optix);

        let sr_only = AiCapabilities {
            dlss_sr: true,
            dlss_rr: false,
        };
        assert_eq!(AiMode::Optix.step(1, sr_only), AiMode::DlssSr);
        assert_eq!(AiMode::DlssSr.step(1, sr_only), AiMode::Off);
    }

    #[test]
    fn denoiser_needs_create_respects_failure_and_temporal_toggle() {
        assert!(denoiser_needs_create(false, false, true, true));
        assert!(!denoiser_needs_create(false, true, true, true));
        assert!(denoiser_needs_create(false, true, true, false));
        assert!(!denoiser_needs_create(true, false, false, false));
    }

    #[test]
    fn optix_temporal_denoiser_negates_backward_motion_flow() {
        let temporal = optix_denoiser_params(true);
        assert_eq!(temporal.blend, 0.0);
        assert_eq!(temporal.flow_mul, [-1.0, -1.0]);

        let spatial = optix_denoiser_params(false);
        assert_eq!(spatial.blend, 0.0);
        assert_eq!(spatial.flow_mul, [0.0, 0.0]);
    }

    #[test]
    fn settings_temporal_cut_triggers_on_scene_and_mode_switches() {
        let base = DemoSettings::default();
        assert!(!settings_need_temporal_cut(&base, &base));

        let mut exposure_only = base;
        exposure_only.exposure = 2.0;
        assert!(!settings_need_temporal_cut(&base, &exposure_only));

        let mut formula_cut = base;
        formula_cut.fractal_kind = 1;
        assert!(settings_need_temporal_cut(&base, &formula_cut));

        let mut mode_cut = base;
        mode_cut.ai_mode = AiMode::Off;
        assert!(settings_need_temporal_cut(&base, &mode_cut));

        let mut omm_cut = base;
        assert_eq!(base.omm_mode, 0, "OMM halo must default to Off");
        omm_cut.omm_mode = 2;
        assert!(settings_need_temporal_cut(&base, &omm_cut));

        let mut sat_count_cut = base;
        sat_count_cut.sat_count = base.sat_count + 1;
        assert!(settings_need_temporal_cut(&base, &sat_count_cut));

        let mut sat_u_cut = base;
        sat_u_cut.sat_u_segs = base.sat_u_segs + 4;
        assert!(settings_need_temporal_cut(&base, &sat_u_cut));

        let mut sat_v_cut = base;
        sat_v_cut.sat_v_segs = base.sat_v_segs + 4;
        assert!(settings_need_temporal_cut(&base, &sat_v_cut));
    }

    #[test]
    fn should_run_bloom_respects_dlss_rr_and_split_compare() {
        let mut s = DemoSettings {
            bloom_on: true,
            aov_mode: 0,
            ai_mode: AiMode::Off,
            split_compare: false,
            ..DemoSettings::default()
        };
        assert!(should_run_bloom(&s, false, true));
        assert!(!should_run_bloom(&s, false, false));

        s.ai_mode = AiMode::DlssRr;
        assert!(!should_run_bloom(&s, false, true));

        s.ai_mode = AiMode::Optix;
        s.split_compare = true;
        assert!(!should_run_bloom(&s, true, true));
        assert!(should_run_bloom(&s, false, true));
    }

    #[test]
    fn ias_topology_key_detects_same_count_child_gas_switches() {
        let mut a = DemoSettings {
            omm_mode: 1,
            glass_analytic: true,
            sat_on: true,
            sat_count: 8,
            ..DemoSettings::default()
        };
        let key_a = IasTopologyKey::from_settings(&a);

        // Switching OMM 1 <-> 2 keeps the same instance count but swaps child GAS type.
        a.omm_mode = 2;
        assert_ne!(IasTopologyKey::from_settings(&a), key_a);

        // Switching analytic custom-primitive spheres <-> triangle mesh spheres keeps count.
        let mut b = DemoSettings {
            omm_mode: 1,
            glass_analytic: false,
            sat_on: true,
            sat_count: 8,
            ..DemoSettings::default()
        };
        assert_ne!(IasTopologyKey::from_settings(&b), key_a);

        // Changing non-topological params (exposure/rotation) preserves topology key.
        b.rot_y = 45.0;
        b.exposure = 1.8;
        assert_eq!(
            IasTopologyKey::from_settings(&b),
            IasTopologyKey::from_settings(&DemoSettings {
                omm_mode: 1,
                glass_analytic: false,
                sat_on: true,
                sat_count: 8,
                ..DemoSettings::default()
            })
        );
    }

    #[test]
    fn shared_state_rejects_stale_generation_returns() {
        let mut st = SharedState {
            latest: RenderState {
                settings: DemoSettings::default(),
                camera: CameraFrame::default(),
            },
            available_bufs: [false, false],
            targets_gen: 3,
            pending_cmds: 0,
            shutdown: false,
        };
        assert!(!st.return_buffer(0, 2));
        assert_eq!(st.available_bufs, [false, false]);
        assert!(st.return_buffer(0, 3));
        assert_eq!(st.available_bufs, [true, false]);
        assert!(!st.return_buffer(2, 3));
        st.adopt_targets_gen(4);
        assert_eq!(st.targets_gen, 4);
        assert_eq!(st.available_bufs, [true, true]);
    }

    #[test]
    fn omm_astral_rain_bake_and_nurbs_veil_invariants() {
        // Leading raindrop head at `(0.18, 0.12)` for `phase = 0` must be strictly inside (`< 0`).
        assert!(
            astral_rain_sdf(0.18, 0.12, 0.0) < 0.0,
            "raindrop head must be solid"
        );
        // Empty space between streaks must be strictly outside (`> 0`).
        assert!(
            astral_rain_sdf(0.02, 0.50, 0.0) > 0.0,
            "gap between rain streaks must be transparent"
        );
        // Vertical periodicity across row seams (`v = 0` equals `v = 1`).
        assert!(
            (astral_rain_sdf(0.52, 0.0, 0.25) - astral_rain_sdf(0.52, 1.0, 0.25)).abs() < 1e-5,
            "rain SDF must be seamless across row boundaries"
        );
        // Parametric NURBS hyperboloid waist (`v = 0.5`) must stay outside the fractal and smoothly
        // flare toward top (`v = 1.0`) and bottom (`v = 0.0`).
        let r_at = |u: f32, v: f32| {
            let p = nurbs_veil_eval(u, v);
            (p[0] * p[0] + p[2] * p[2]).sqrt()
        };
        assert!(r_at(0.0, 0.5) < r_at(0.0, 1.0));
        assert!(r_at(0.0, 0.5) < r_at(0.0, 0.0));
        // Azimuthal periodicity (`u = 0` matches `u = 1`).
        let p0 = nurbs_veil_eval(0.0, 0.42);
        let p1 = nurbs_veil_eval(1.0, 0.42);
        assert!(
            (p0[0] - p1[0]).abs() < 1e-5
                && (p0[1] - p1[1]).abs() < 1e-5
                && (p0[2] - p1[2]).abs() < 1e-5,
            "NURBS veil must close seamlessly in u"
        );

        let bytes =
            bake_astral_rain_omm_bytes(OMM_SUBDIV_LEVEL).expect("bake OMM at runtime level");
        let mut counts = [0usize; 4];
        for b in bytes {
            for shift in [0, 2, 4, 6] {
                counts[((b >> shift) & 3) as usize] += 1;
            }
        }
        assert!(counts[0] > 0, "expected transparent micro-triangles");
        assert!(counts[1] > 0, "expected opaque micro-triangles");
        assert!(
            counts[2] + counts[3] > 0,
            "expected boundary unknown micro-triangles"
        );
    }

    #[test]
    fn align_render_size_enforces_64px_width_and_even_height() {
        assert_eq!(align_render_size(1285.0, 721.0, 1.0), (1280, 720));
        assert_eq!(align_render_size(100.0, 50.0, 1.0), (256, 144));
        assert_eq!(align_render_size(5000.0, 3000.0, 1.0), (3840, 2160));
    }

    #[test]
    fn fractal_transform_and_motion_roundtrip() {
        let cur = fractal_instance_transform([1.0, 2.0, -3.0], [0.0, 90.0, 0.0], 2.0);
        let prev = fractal_instance_transform([0.0, 0.0, 0.0], [0.0, 0.0, 0.0], 1.0);
        let composed = compose_affine_3x4(cur, IDENTITY_3X4);
        assert_eq!(composed, cur);

        let mut x_cur = ClassicXforms {
            len: 1,
            ..Default::default()
        };
        x_cur.ids[0] = 1;
        x_cur.xforms[0] = cur;
        let mut x_prev = x_cur;
        x_prev.xforms[0] = prev;
        let mut out = [IDENTITY_3X4; CLASSIC_MOTION_SLOTS];
        assert_eq!(x_cur.motion_to(&x_prev, &mut out), 1);
        // Point at fractal origin in current world (`[1, 2, -3]`) maps back to `[0, 0, 0]` in prev world.
        let m = out[0];
        let px = m[0] * 1.0 + m[1] * 2.0 + m[2] * -3.0 + m[3];
        let py = m[4] * 1.0 + m[5] * 2.0 + m[6] * -3.0 + m[7];
        let pz = m[8] * 1.0 + m[9] * 2.0 + m[10] * -3.0 + m[11];
        assert!(px.abs() < 1e-4 && py.abs() < 1e-4 && pz.abs() < 1e-4);
    }

    #[test]
    #[ignore = "needs RTX GPU with CUDA + OptiX 9 runtime"]
    fn optix_classic_pipeline_renders_non_black_frame() {
        let cuda = Arc::new(CudaContext::new(0).expect("CUDA context 0"));
        let settings = DemoSettings {
            ai_mode: AiMode::Off,
            bloom_on: false,
            spp: 1,
            bounces: 3,
            ..DemoSettings::default()
        };
        let mut rig = OptixRig::new(&cuda, &settings).expect("OptixRig::new");
        assert!(
            rig.bloom.is_some(),
            "FftBloomPass must initialize cleanly (warnings: {:?})",
            rig.init_warnings()
        );
        let cam = CameraFrame::default();
        let rgba = rig
            .render_single_rgba8(&settings, &cam, 256, 144)
            .expect("render_single_rgba8");
        assert_eq!(rgba.len(), 256 * 144 * 4);
        let (pixels, _) = rgba.as_chunks::<4>();
        let non_black = pixels
            .iter()
            .filter(|px| px[0] > 4 || px[1] > 4 || px[2] > 4)
            .count();
        assert!(
            non_black > 10_000,
            "expected rich classic fractal + sky image, got only {non_black} lit pixels"
        );
        // Verify spatial variance (not a flat constant fill).
        let first = pixels[0];
        let distinct = pixels.iter().any(|&px| px != first);
        assert!(distinct, "rendered frame must not be a uniform solid color");
    }

    #[test]
    #[ignore = "needs RTX GPU with CUDA + OptiX 9 + cuFFT runtime"]
    fn optix_bloom_under_ai_off_preserves_accumulation_without_blowout() {
        let cuda = Arc::new(CudaContext::new(0).expect("CUDA context 0"));
        let settings = DemoSettings {
            ai_mode: AiMode::Off,
            bloom_on: true,
            bloom_threshold: 0.5,
            bloom_intensity: 0.65,
            auto_rotate: false,
            sat_orbit: false,
            spp: 1,
            bounces: 3,
            ..DemoSettings::default()
        };
        let mut rig = OptixRig::new(&cuda, &settings).expect("OptixRig::new");
        assert!(
            rig.bloom.is_some(),
            "FftBloomPass must initialize cleanly (warnings: {:?})",
            rig.init_warnings()
        );
        let cam = CameraFrame::default();
        let (w, h) = (256u32, 144u32);
        let byte_len = (w as usize) * (h as usize) * 4;
        let out_buf = DeviceBuffer::<u8>::zeroed(&rig.stream, byte_len).expect("out_buf");
        let mut luma_first = 0.0f64;
        let mut luma_last = 0.0f64;
        let mut host = vec![0u8; byte_len];
        for accum in 0u32..8 {
            let mut status = None;
            rig.render_into_ptrs(
                &settings,
                &cam,
                w,
                h,
                accum,
                0.0,
                0.0,
                0.0,
                out_buf.cu_deviceptr(),
                None,
                0,
                0,
                None,
                &mut status,
            )
            .expect("render_into_ptrs");
            if accum == 0 || accum == 7 {
                // SAFETY: `out_buf` is synchronized at end of `render_into_ptrs`.
                let rc = unsafe {
                    cu::cuMemcpyDtoH_v2(host.as_mut_ptr().cast(), out_buf.cu_deviceptr(), byte_len)
                };
                assert_eq!(rc, cu::cudaError_enum_CUDA_SUCCESS);
                let (pixels, _) = host.as_chunks::<4>();
                let mean = pixels
                    .iter()
                    .map(|p| (f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])) / 3.0)
                    .sum::<f64>()
                    / (pixels.len() as f64);
                if accum == 0 {
                    luma_first = mean;
                } else {
                    luma_last = mean;
                }
            }
        }
        // Without the `color_f32 -> denoised_f32` copy, in-place bloom feeds back every frame and
        // drives mean luma toward 255; with the fix, static accumulation stays tightly stable.
        assert!(
            (luma_last - luma_first).abs() < 25.0 && luma_last < 235.0,
            "bloom feedback blowout detected: frame 0 mean={luma_first:.2}, frame 7 mean={luma_last:.2}"
        );
    }

    #[test]
    #[ignore = "needs RTX GPU with CUDA + OptiX 9 runtime"]
    fn optix_nurbs_astral_rain_veil_omm_and_anyhit_render() {
        let cuda = Arc::new(CudaContext::new(0).expect("CUDA context 0"));
        let mut settings = DemoSettings {
            ai_mode: AiMode::Off,
            bloom_on: false,
            auto_rotate: false,
            sat_orbit: false,
            spp: 1,
            bounces: 3,
            omm_mode: 0,
            ..DemoSettings::default()
        };
        let mut rig = OptixRig::new(&cuda, &settings).expect("OptixRig::new");
        let cam = CameraFrame::default();
        let (w, h) = (256u32, 144u32);
        let byte_len = (w as usize) * (h as usize) * 4;
        let out_buf = DeviceBuffer::<u8>::zeroed(&rig.stream, byte_len).expect("out_buf");

        let render_at = |rig: &mut OptixRig, s: &DemoSettings, t_sec: f32| -> Vec<u8> {
            let mut status = None;
            rig.render_into_ptrs(
                s,
                &cam,
                w,
                h,
                0,
                t_sec,
                0.0,
                0.0,
                out_buf.cu_deviceptr(),
                None,
                0,
                0,
                None,
                &mut status,
            )
            .expect("render_into_ptrs");
            let mut host = vec![0u8; byte_len];
            // SAFETY: `out_buf` is synchronized at end of `render_into_ptrs`.
            let rc = unsafe {
                cu::cuMemcpyDtoH_v2(host.as_mut_ptr().cast(), out_buf.cu_deviceptr(), byte_len)
            };
            assert_eq!(rc, cu::cudaError_enum_CUDA_SUCCESS);
            host
        };

        let frame_off = render_at(&mut rig, &settings, 0.0);

        // Mode 1: Hardware OMM with live 32-phase `refit_triangles` animation.
        settings.omm_mode = 1;
        let frame_omm_t0 = render_at(&mut rig, &settings, 0.0);
        let frame_omm_t1 = render_at(&mut rig, &settings, 0.35);
        let frame_omm_t2 = render_at(&mut rig, &settings, 0.70);

        // Mode 2: Any-Hit analytical SDF at matching phase.
        settings.omm_mode = 2;
        let frame_anyhit_t1 = render_at(&mut rig, &settings, 0.35);

        let diff_px = |a: &[u8], b: &[u8]| -> usize {
            a.as_chunks::<4>()
                .0
                .iter()
                .zip(b.as_chunks::<4>().0.iter())
                .filter(|(p, q)| {
                    p[0].abs_diff(q[0]) > 4 || p[1].abs_diff(q[1]) > 4 || p[2].abs_diff(q[2]) > 4
                })
                .count()
        };

        let veil_vs_off = diff_px(&frame_omm_t0, &frame_off);
        let phase_motion =
            diff_px(&frame_omm_t0, &frame_omm_t1) + diff_px(&frame_omm_t1, &frame_omm_t2);
        let anyhit_vs_off = diff_px(&frame_anyhit_t1, &frame_off);

        assert!(
            veil_vs_off > 400,
            "Hardware OMM NURBS astral rain veil must visibly affect the frame (diff={veil_vs_off} px)"
        );
        assert!(
            phase_motion > 200,
            "Live 32-phase OMM refit must visibly animate rain streaks across time (motion={phase_motion} px)"
        );
        assert!(
            anyhit_vs_off > 400,
            "Any-Hit NURBS astral rain veil must visibly affect the frame (diff={anyhit_vs_off} px)"
        );
    }
}
