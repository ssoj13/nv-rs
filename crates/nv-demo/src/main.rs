//! Self-contained open-source OptiX 9 RTX showcase desktop application (`nv-demo`).
//!
//! **What.** Runs a 60 Hz paced `winit` + `nv-wgpu` + `egui` viewport hosting the background
//! OptiX 9 Classic RTX path tracer (Hero SDF Fractals, scratched metal floor, orbiting glass
//! satellites, neon ring, dual-GAS hardware Opacity Micro-Map parametric NURBS astral rain veil, OptiX 9 SER, OptiX
//! AI Denoiser, optional `#[cfg(feature = "ngx")]` DLSS SR & RR, cuFFT 2D diffraction bloom,
//! NVRTC hot-reload, NVENC MP4 recording, nvJPEG/PNG still capture, and NVML/CUPTI telemetry).
//! **Why.** Provides a crisp, zero-private-dependency showcase proving every NVIDIA wrapper crate
//! in `nv-rs` works end-to-end on real RTX hardware.
//! **How.** Opens a zero-copy CUDA↔Vulkan [`nv_wgpu::InteropContext`] (with panic-free
//! [`nv_wgpu::InteropContext::wait_submission`] and [`nv_wgpu::InteropContext::is_device_lost`]
//! guards), shares double-buffered [`nv_wgpu::SharedBuffer`]s with [`crate::renderer::RenderHandle`],
//! optionally evaluates NGX DLSS SR / RR on the Vulkan queue, and runs PNG/nvJPEG/NVENC MP4
//! exports on a dedicated worker thread.
//! **Uses.** `winit`, `wgpu`, `egui`, `egui_wgpu`, `egui_winit`, `nv_wgpu`, `nvml`, `ngx`
//! (optional), `cuda_core`, `cuda_bindings`, `png`, and all internal `nv-demo` modules.
//! **Used by.** Standalone binary entry point (`cargo run -p nv-demo --release`).

mod attr_editor;
mod camera;
mod demo_anim;
mod renderer;
mod ui;
mod viewport_toolbar;

use nv_kit::{fft_bloom, gpu_export, nvtx, optix_sdk, profiler};

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use egui_dock::{DockState, Style as DockStyle};
use nv_wgpu::{InteropContext, SharedBuffer, SharedBufferDescriptor};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowId};

use crate::attr_editor::AttrEditorState;
use crate::camera::{
    DragAction, FlyInput, NavMode, OrbitFlyCamera, PointerButton, is_flight_nav_active,
    should_space_toggle_playback,
};
use crate::demo_anim::DemoAnimator;
use crate::gpu_export::{
    JpegExporter, SourcePixelFormat, VideoProfile, VideoRecorder, align_even_dims, app_cache_dir,
    copy_pitch_for_width, unpack_pitched_to_rgba8, write_bytes_atomic,
};
use crate::profiler::{GpuTelemetry, Profiler};
use crate::renderer::{
    AiCapabilities, AiMode, DEFAULT_H, DEFAULT_W, DemoSettings, DlssRrBufferPtrs, RenderHandle,
    RenderState, SharedBufferPtrs, WorkerCmd, WorkerEvent, align_render_size,
};
use crate::ui::{
    DockTab, StudioUiCtx, UiActions, UiTelemetry, UiTheme, default_dock_state, draw_studio_ui,
    install_fonts,
};
use crate::viewport_toolbar::ToolbarState;

const GPU_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const UI_FRAME_BUDGET: Duration = Duration::from_nanos(16_666_667);
const RENDERS_DIR: &str = "renders";
const MAX_VIDEO_FRAMES_IN_FLIGHT: usize = 3;
const VIDEO_BACKPRESSURE_WAIT: Duration = Duration::from_millis(8);
static EXPORT_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

// --- Optional NGX DLSS SR & RR Passes (`#[cfg(feature = "ngx")]`) ---

#[cfg(feature = "ngx")]
mod ngx_passes {
    use bytemuck::{Pod, Zeroable};
    use nv_wgpu::{
        InteropContext, SharedTexture, SharedTextureDescriptor, VkImageTransition,
        vk_image_view_raw,
    };

    use crate::renderer::{DLSS_QUALITY_MODES, dlss_quality_index};

    const HDR_TONEMAP_WGSL: &str = r#"
struct TonemapParams {
    exposure: f32,
    width: u32,
    height: u32,
    _pad: u32,
};
@group(0) @binding(0) var src_hdr: texture_2d<f32>;
@group(0) @binding(1) var dst_ldr: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(2) var<uniform> u: TonemapParams;

fn is_finite_f32(v: f32) -> bool {
    return (bitcast<u32>(v) & 0x7f800000u) != 0x7f800000u;
}

fn sanitize_range(v: f32, hi: f32) -> f32 {
    return select(0.0, min(v, hi), is_finite_f32(v) && v >= 0.0);
}

fn aces_lin(v: f32) -> f32 {
    let x = sanitize_range(v, 1e6);
    let num = x * (2.51 * x + 0.03);
    let den = x * (2.43 * x + 0.59) + 0.14;
    return sanitize_range(num / den, 1.0);
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= u.width || gid.y >= u.height) { return; }
    let c = textureLoad(src_hdr, vec2<i32>(gid.xy), 0);
    let e = sanitize_range(u.exposure, 1e6);
    let lin = vec3<f32>(aces_lin(c.r * e), aces_lin(c.g * e), aces_lin(c.b * e));
    let rgb = pow(clamp(lin, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));
    textureStore(dst_ldr, vec2<i32>(gid.xy), vec4<f32>(rgb, 1.0));
}
"#;

    const HDR_SCRGB_WGSL: &str = r#"
struct TonemapParams {
    exposure: f32,
    width: u32,
    height: u32,
    _pad: u32,
};
@group(0) @binding(0) var src_hdr: texture_2d<f32>;
@group(0) @binding(1) var dst_scrgb: texture_storage_2d<rgba16float, write>;
@group(0) @binding(2) var<uniform> u: TonemapParams;

fn is_finite_f32(v: f32) -> bool {
    return (bitcast<u32>(v) & 0x7f800000u) != 0x7f800000u;
}

fn sanitize_range(v: f32, hi: f32) -> f32 {
    return select(0.0, min(v, hi), is_finite_f32(v) && v >= 0.0);
}

@compute @workgroup_size(16, 16, 1)
fn main(@builtin(global_invocation_id) gid: vec3<u32>) {
    if (gid.x >= u.width || gid.y >= u.height) { return; }
    let c = textureLoad(src_hdr, vec2<i32>(gid.xy), 0);
    let e = sanitize_range(u.exposure, 1e6);
    let scaled = c.rgb * e;
    var nits = vec3<f32>(
        sanitize_range(scaled.r, 1000.0),
        sanitize_range(scaled.g, 1000.0),
        sanitize_range(scaled.b, 1000.0),
    ) * 203.0;
    let mx = max(nits.r, max(nits.g, nits.b));
    let knee = 750.0;
    let peak = 1000.0;
    if (mx > knee) {
        let excess = mx - knee;
        let span = peak - knee;
        nits = nits * ((knee + span * (excess / (excess + span))) / mx);
    }
    textureStore(dst_scrgb, vec2<i32>(gid.xy), vec4<f32>(nits * 0.0125, 1.0));
}
"#;

    #[repr(C)]
    #[derive(Clone, Copy, Pod, Zeroable)]
    struct TonemapUniform {
        exposure: f32,
        width: u32,
        height: u32,
        _pad: u32,
    }

    pub struct HdrTonemapPipeline {
        ldr_pipe: wgpu::ComputePipeline,
        ldr_bgl: wgpu::BindGroupLayout,
        hdr_pipe: wgpu::ComputePipeline,
        hdr_bgl: wgpu::BindGroupLayout,
        uniform_buf: wgpu::Buffer,
    }

    impl HdrTonemapPipeline {
        pub fn new(device: &wgpu::Device) -> Self {
            let make_bgl = |label, dst_fmt| {
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some(label),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::StorageTexture {
                                access: wgpu::StorageTextureAccess::WriteOnly,
                                format: dst_fmt,
                                view_dimension: wgpu::TextureViewDimension::D2,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 2,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: None,
                            },
                            count: None,
                        },
                    ],
                })
            };
            let ldr_bgl = make_bgl("dlss-rr-ldr-bgl", wgpu::TextureFormat::Rgba8Unorm);
            let hdr_bgl = make_bgl("dlss-rr-hdr-bgl", wgpu::TextureFormat::Rgba16Float);
            let ldr_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("dlss-rr-ldr-wgsl"),
                source: wgpu::ShaderSource::Wgsl(HDR_TONEMAP_WGSL.into()),
            });
            let hdr_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("dlss-rr-hdr-wgsl"),
                source: wgpu::ShaderSource::Wgsl(HDR_SCRGB_WGSL.into()),
            });
            let ldr_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("dlss-rr-ldr-layout"),
                bind_group_layouts: &[Some(&ldr_bgl)],
                immediate_size: 0,
            });
            let hdr_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("dlss-rr-hdr-layout"),
                bind_group_layouts: &[Some(&hdr_bgl)],
                immediate_size: 0,
            });
            let ldr_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("dlss-rr-ldr-pipe"),
                layout: Some(&ldr_layout),
                module: &ldr_mod,
                entry_point: Some("main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
            let hdr_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("dlss-rr-hdr-pipe"),
                layout: Some(&hdr_layout),
                module: &hdr_mod,
                entry_point: Some("main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            });
            let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("dlss-rr-tonemap-u"),
                size: std::mem::size_of::<TonemapUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            Self {
                ldr_pipe,
                ldr_bgl,
                hdr_pipe,
                hdr_bgl,
                uniform_buf,
            }
        }

        fn bind_group(
            &self,
            device: &wgpu::Device,
            src: &wgpu::TextureView,
            dst: &wgpu::TextureView,
            hdr: bool,
        ) -> wgpu::BindGroup {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("dlss-rr-tm-bg"),
                layout: if hdr { &self.hdr_bgl } else { &self.ldr_bgl },
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(src),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(dst),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: self.uniform_buf.as_entire_binding(),
                    },
                ],
            })
        }

        pub fn dispatch(
            &self,
            queue: &wgpu::Queue,
            encoder: &mut wgpu::CommandEncoder,
            bg: &wgpu::BindGroup,
            exposure: f32,
            size: (u32, u32),
            hdr: bool,
        ) {
            let (width, height) = size;
            let u = TonemapUniform {
                exposure,
                width,
                height,
                _pad: 0,
            };
            queue.write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&u));
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("dlss-rr-tonemap"),
                timestamp_writes: None,
            });
            pass.set_pipeline(if hdr { &self.hdr_pipe } else { &self.ldr_pipe });
            pass.set_bind_group(0, bg, &[]);
            pass.dispatch_workgroups(width.div_ceil(16), height.div_ceil(16), 1);
        }
    }

    fn vk_info(
        tex: &SharedTexture,
        view: &wgpu::TextureView,
        w: u32,
        h: u32,
        read_write: bool,
    ) -> Result<nv_ngx::VkImageResourceInfo, String> {
        Ok(nv_ngx::VkImageResourceInfo {
            image_view: vk_image_view_raw(view).ok_or_else(|| "missing VkImageView".to_string())?,
            image: tex
                .vk_image_raw()
                .ok_or_else(|| "missing VkImage".to_string())?,
            format: tex
                .vk_format_raw()
                .ok_or_else(|| "missing VkFormat".to_string())?,
            width: w,
            height: h,
            read_write,
        })
    }

    pub struct DlssSrPass {
        feature: nv_ngx::FeatureHandle,
        eval_params: nv_ngx::Parameters,
        pub color_in: SharedTexture,
        color_view: wgpu::TextureView,
        pub depth_in: SharedTexture,
        depth_view: wgpu::TextureView,
        pub motion_in: SharedTexture,
        motion_view: wgpu::TextureView,
        pub output: SharedTexture,
        pub output_view: wgpu::TextureView,
        pub render_w: u32,
        pub render_h: u32,
        pub out_w: u32,
        pub out_h: u32,
        pub quality: u32,
        reset_next: bool,
    }

    impl DlssSrPass {
        pub fn new(
            interop: &InteropContext,
            ngx_vk: &nv_ngx::NgxVulkan,
            render_w: u32,
            render_h: u32,
            out_w: u32,
            out_h: u32,
            quality: u32,
        ) -> Result<Self, String> {
            let make = |w, h, fmt, usage, label| {
                let mut desc = SharedTextureDescriptor::d2(w, h, fmt, usage, false);
                desc.label = Some(label);
                interop
                    .create_texture(&desc)
                    .map_err(|e| format!("{label}: {e}"))
            };
            let in_u = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
            let color_in = make(
                render_w,
                render_h,
                wgpu::TextureFormat::Rgba8Unorm,
                in_u,
                "dlss-sr-col",
            )?;
            let depth_in = make(
                render_w,
                render_h,
                wgpu::TextureFormat::R32Float,
                in_u,
                "dlss-sr-dep",
            )?;
            let motion_in = make(
                render_w,
                render_h,
                wgpu::TextureFormat::Rg32Float,
                in_u,
                "dlss-sr-mv",
            )?;
            let output = make(
                out_w,
                out_h,
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureUsages::STORAGE_BINDING
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                "dlss-sr-out",
            )?;
            let view_of = |t: &SharedTexture| {
                t.wgpu_texture()
                    .create_view(&wgpu::TextureViewDescriptor::default())
            };
            let color_view = view_of(&color_in);
            let depth_view = view_of(&depth_in);
            let motion_view = view_of(&motion_in);
            let output_view = view_of(&output);

            let ngx_q = DLSS_QUALITY_MODES[dlss_quality_index(quality)].ngx;
            let flags = nv_ngx::DlssFeatureFlags::MV_LOW_RES;
            let mut create_res = None;
            interop
                .submit_vulkan_commands(|cmd| {
                    // SAFETY: `cmd` is a valid recording `VkCommandBuffer` from `interop`.
                    create_res = Some(unsafe {
                        ngx_vk.create_dlss_sr(cmd, render_w, render_h, out_w, out_h, ngx_q, flags)
                    });
                    Ok(())
                })
                .map_err(|e| format!("submit_vulkan_commands: {e}"))?;
            let feature = create_res
                .ok_or_else(|| "DLSS-SR create did not run".to_string())?
                .map_err(|e| format!("create_dlss_sr: {e}"))?;
            let eval_params = ngx_vk
                .allocate_parameters()
                .map_err(|e| format!("allocate_parameters: {e}"))?;

            Ok(Self {
                feature,
                eval_params,
                color_in,
                color_view,
                depth_in,
                depth_view,
                motion_in,
                motion_view,
                output,
                output_view,
                render_w,
                render_h,
                out_w,
                out_h,
                quality,
                reset_next: true,
            })
        }

        pub fn evaluate(
            &mut self,
            interop: &InteropContext,
            jitter: [f32; 2],
            sharpness: f32,
        ) -> Result<(), String> {
            let color = vk_info(
                &self.color_in,
                &self.color_view,
                self.render_w,
                self.render_h,
                false,
            )?;
            let depth = vk_info(
                &self.depth_in,
                &self.depth_view,
                self.render_w,
                self.render_h,
                false,
            )?;
            let motion = vk_info(
                &self.motion_in,
                &self.motion_view,
                self.render_w,
                self.render_h,
                false,
            )?;
            let output = vk_info(
                &self.output,
                &self.output_view,
                self.out_w,
                self.out_h,
                true,
            )?;
            let reset = self.reset_next;
            self.reset_next = false;
            let mut eval_res = None;
            interop
                .submit_vulkan_commands(|cmd| {
                    // SAFETY: `cmd` is a valid Vulkan command buffer and all textures stay alive
                    // until `submit_vulkan_commands` completes.
                    unsafe {
                        interop.vk_image_barrier(
                            cmd,
                            color.image,
                            VkImageTransition::TransferDstToShaderRead,
                        )?;
                        interop.vk_image_barrier(
                            cmd,
                            depth.image,
                            VkImageTransition::TransferDstToShaderRead,
                        )?;
                        interop.vk_image_barrier(
                            cmd,
                            motion.image,
                            VkImageTransition::TransferDstToShaderRead,
                        )?;
                        interop.vk_image_barrier(
                            cmd,
                            output.image,
                            VkImageTransition::UndefinedToGeneral,
                        )?;
                        eval_res = Some(self.feature.evaluate_dlss_sr_with_params(
                            cmd,
                            &mut self.eval_params,
                            color,
                            depth,
                            motion,
                            output,
                            self.render_w,
                            self.render_h,
                            -jitter[0],
                            -jitter[1],
                            1.0,
                            1.0,
                            sharpness,
                            reset,
                        ));
                        interop.vk_image_barrier(
                            cmd,
                            color.image,
                            VkImageTransition::ShaderReadToTransferDst,
                        )?;
                        interop.vk_image_barrier(
                            cmd,
                            depth.image,
                            VkImageTransition::ShaderReadToTransferDst,
                        )?;
                        interop.vk_image_barrier(
                            cmd,
                            motion.image,
                            VkImageTransition::ShaderReadToTransferDst,
                        )?;
                        interop.vk_image_barrier(
                            cmd,
                            output.image,
                            VkImageTransition::GeneralToShaderRead,
                        )?;
                    }
                    Ok(())
                })
                .map_err(|e| format!("submit_vulkan_commands: {e}"))?;
            eval_res
                .ok_or_else(|| "DLSS-SR evaluate did not run".to_string())?
                .map_err(|e| format!("evaluate_dlss_sr: {e}"))
        }
    }

    pub struct DlssRrPass {
        feature: nv_ngx::FeatureHandle,
        eval_params: nv_ngx::Parameters,
        pub color_in: SharedTexture,
        color_view: wgpu::TextureView,
        pub depth_in: SharedTexture,
        depth_view: wgpu::TextureView,
        pub motion_in: SharedTexture,
        motion_view: wgpu::TextureView,
        pub diffuse_in: SharedTexture,
        diffuse_view: wgpu::TextureView,
        pub specular_in: SharedTexture,
        specular_view: wgpu::TextureView,
        pub normals_in: SharedTexture,
        normals_view: wgpu::TextureView,
        output_hdr: SharedTexture,
        output_hdr_view: wgpu::TextureView,
        pub display_ldr: wgpu::Texture,
        pub display_ldr_view: wgpu::TextureView,
        pub display_hdr: wgpu::Texture,
        pub display_hdr_view: wgpu::TextureView,
        pub ldr_bg: wgpu::BindGroup,
        pub hdr_bg: wgpu::BindGroup,
        pub render_w: u32,
        pub render_h: u32,
        pub out_w: u32,
        pub out_h: u32,
        pub quality: u32,
        reset_next: bool,
    }

    impl DlssRrPass {
        #[expect(
            clippy::too_many_arguments,
            reason = "explicit render/output sizes and shared NGX/tonemap resources"
        )]
        pub fn new(
            interop: &InteropContext,
            ngx_vk: &nv_ngx::NgxVulkan,
            tonemap: &HdrTonemapPipeline,
            render_w: u32,
            render_h: u32,
            out_w: u32,
            out_h: u32,
            quality: u32,
        ) -> Result<Self, String> {
            let make = |w, h, fmt, usage, label| {
                let mut desc = SharedTextureDescriptor::d2(w, h, fmt, usage, false);
                desc.label = Some(label);
                interop
                    .create_texture(&desc)
                    .map_err(|e| format!("{label}: {e}"))
            };
            let in_u = wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING;
            let color_in = make(
                render_w,
                render_h,
                wgpu::TextureFormat::Rgba16Float,
                in_u,
                "rr-col",
            )?;
            let depth_in = make(
                render_w,
                render_h,
                wgpu::TextureFormat::R32Float,
                in_u,
                "rr-dep",
            )?;
            let motion_in = make(
                render_w,
                render_h,
                wgpu::TextureFormat::Rg32Float,
                in_u,
                "rr-mv",
            )?;
            let diffuse_in = make(
                render_w,
                render_h,
                wgpu::TextureFormat::Rgba16Float,
                in_u,
                "rr-diff",
            )?;
            let specular_in = make(
                render_w,
                render_h,
                wgpu::TextureFormat::Rgba16Float,
                in_u,
                "rr-spec",
            )?;
            let normals_in = make(
                render_w,
                render_h,
                wgpu::TextureFormat::Rgba16Float,
                in_u,
                "rr-nrm",
            )?;
            let output_hdr = make(
                out_w,
                out_h,
                wgpu::TextureFormat::Rgba16Float,
                wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING,
                "rr-out-hdr",
            )?;
            let make_disp = |fmt, label| {
                interop.device().create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: out_w,
                        height: out_h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: fmt,
                    usage: wgpu::TextureUsages::STORAGE_BINDING
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                    view_formats: &[],
                })
            };
            let display_ldr = make_disp(wgpu::TextureFormat::Rgba8Unorm, "rr-disp-ldr");
            let display_hdr = make_disp(wgpu::TextureFormat::Rgba16Float, "rr-disp-hdr");
            let view_of =
                |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
            let color_view = view_of(color_in.wgpu_texture());
            let depth_view = view_of(depth_in.wgpu_texture());
            let motion_view = view_of(motion_in.wgpu_texture());
            let diffuse_view = view_of(diffuse_in.wgpu_texture());
            let specular_view = view_of(specular_in.wgpu_texture());
            let normals_view = view_of(normals_in.wgpu_texture());
            let output_hdr_view = view_of(output_hdr.wgpu_texture());
            let display_ldr_view = view_of(&display_ldr);
            let display_hdr_view = view_of(&display_hdr);
            let ldr_bg =
                tonemap.bind_group(interop.device(), &output_hdr_view, &display_ldr_view, false);
            let hdr_bg =
                tonemap.bind_group(interop.device(), &output_hdr_view, &display_hdr_view, true);

            let cfg = nv_ngx::DlssRrCreateParams {
                render_width: render_w,
                render_height: render_h,
                out_width: out_w,
                out_height: out_h,
                quality: DLSS_QUALITY_MODES[dlss_quality_index(quality)].ngx,
                flags: nv_ngx::DlssFeatureFlags::IS_HDR | nv_ngx::DlssFeatureFlags::MV_LOW_RES,
                roughness_mode: nv_ngx::DlssRoughnessMode::Packed,
                depth_type: nv_ngx::DlssDepthType::Linear,
                preset: nv_ngx::DlssRrPreset::Default,
            };
            let mut create_res = None;
            interop
                .submit_vulkan_commands(|cmd| {
                    // SAFETY: `cmd` is a valid recording `VkCommandBuffer` from `interop`.
                    create_res = Some(unsafe { ngx_vk.create_dlss_rr(cmd, &cfg) });
                    Ok(())
                })
                .map_err(|e| format!("submit_vulkan_commands: {e}"))?;
            let feature = create_res
                .ok_or_else(|| "DLSS-RR create did not run".to_string())?
                .map_err(|e| format!("create_dlss_rr: {e}"))?;
            let eval_params = ngx_vk
                .allocate_parameters()
                .map_err(|e| format!("allocate_parameters: {e}"))?;

            Ok(Self {
                feature,
                eval_params,
                color_in,
                color_view,
                depth_in,
                depth_view,
                motion_in,
                motion_view,
                diffuse_in,
                diffuse_view,
                specular_in,
                specular_view,
                normals_in,
                normals_view,
                output_hdr,
                output_hdr_view,
                display_ldr,
                display_ldr_view,
                display_hdr,
                display_hdr_view,
                ldr_bg,
                hdr_bg,
                render_w,
                render_h,
                out_w,
                out_h,
                quality,
                reset_next: true,
            })
        }

        pub fn evaluate(
            &mut self,
            interop: &InteropContext,
            jitter: [f32; 2],
            world_to_view: [f32; 16],
            view_to_clip: [f32; 16],
        ) -> Result<(), String> {
            let color = vk_info(
                &self.color_in,
                &self.color_view,
                self.render_w,
                self.render_h,
                false,
            )?;
            let depth = vk_info(
                &self.depth_in,
                &self.depth_view,
                self.render_w,
                self.render_h,
                false,
            )?;
            let motion = vk_info(
                &self.motion_in,
                &self.motion_view,
                self.render_w,
                self.render_h,
                false,
            )?;
            let diffuse = vk_info(
                &self.diffuse_in,
                &self.diffuse_view,
                self.render_w,
                self.render_h,
                false,
            )?;
            let specular = vk_info(
                &self.specular_in,
                &self.specular_view,
                self.render_w,
                self.render_h,
                false,
            )?;
            let normals = vk_info(
                &self.normals_in,
                &self.normals_view,
                self.render_w,
                self.render_h,
                false,
            )?;
            let output = vk_info(
                &self.output_hdr,
                &self.output_hdr_view,
                self.out_w,
                self.out_h,
                true,
            )?;
            let reset = self.reset_next;
            self.reset_next = false;
            let eval = nv_ngx::DlssRrEvalParams {
                color,
                depth,
                motion,
                diffuse_albedo: diffuse,
                specular_albedo: specular,
                normals,
                roughness: None,
                output,
                render_width: self.render_w,
                render_height: self.render_h,
                jitter_x: -jitter[0],
                jitter_y: -jitter[1],
                mv_scale_x: 1.0,
                mv_scale_y: 1.0,
                pre_exposure: 1.0,
                exposure_scale: 1.0,
                reset,
                world_to_view: Some(world_to_view),
                view_to_clip: Some(view_to_clip),
            };
            let in_imgs = [
                color.image,
                depth.image,
                motion.image,
                diffuse.image,
                specular.image,
                normals.image,
            ];
            let mut eval_res = None;
            interop
                .submit_vulkan_commands(|cmd| {
                    // SAFETY: `cmd` is a valid recording `VkCommandBuffer` and all 7 textures stay
                    // alive until `submit_vulkan_commands` returns.
                    unsafe {
                        for img in in_imgs {
                            interop.vk_image_barrier(
                                cmd,
                                img,
                                VkImageTransition::TransferDstToShaderRead,
                            )?;
                        }
                        interop.vk_image_barrier(
                            cmd,
                            output.image,
                            VkImageTransition::UndefinedToGeneral,
                        )?;
                        eval_res = Some(self.feature.evaluate_dlss_rr_with_params(
                            cmd,
                            &mut self.eval_params,
                            &eval,
                        ));
                        for img in in_imgs {
                            interop.vk_image_barrier(
                                cmd,
                                img,
                                VkImageTransition::ShaderReadToTransferDst,
                            )?;
                        }
                        interop.vk_image_barrier(
                            cmd,
                            output.image,
                            VkImageTransition::GeneralToShaderRead,
                        )?;
                    }
                    Ok(())
                })
                .map_err(|e| format!("submit_vulkan_commands: {e}"))?;
            eval_res
                .ok_or_else(|| "DLSS-RR evaluate did not run".to_string())?
                .map_err(|e| format!("evaluate_dlss_rr: {e}"))
        }
    }
}

// --- Background Still & NVENC Video Export Worker ---

fn copy_raw_to_device_buf(
    cuda: &Arc<cuda_core::Context>,
    stream: &cuda_core::Stream,
    dst: &cuda_core::DeviceBuffer<u8>,
    src_ptr: u64,
    bytes: usize,
) -> Result<(), String> {
    if src_ptr == 0 || bytes == 0 {
        return Err("CUDA D2D copy source pointer or size is zero".to_string());
    }
    if bytes > dst.len() {
        return Err(format!(
            "CUDA D2D copy size ({bytes}) exceeds buffer capacity ({})",
            dst.len()
        ));
    }
    cuda.bind_to_thread()
        .map_err(|e| format!("CUDA bind failed: {e}"))?;
    // SAFETY: `src_ptr` and `dst` are valid CUDA device allocations of at least `bytes`
    // bytes on `cuda`, ordered on the dedicated non-blocking `stream` and synchronized
    // before handing `dst` across threads to `ExportWorker`.
    let cp = unsafe {
        cuda_bindings::cuMemcpyDtoDAsync_v2(dst.cu_deviceptr(), src_ptr, bytes, stream.cu_stream())
    };
    if cp != cuda_bindings::cudaError_enum_CUDA_SUCCESS {
        return Err(format!("cuMemcpyDtoDAsync_v2 failed ({cp:?})"));
    }
    stream
        .synchronize()
        .map_err(|e| format!("export copy_stream synchronize failed: {e}"))
}

fn return_buf_to_pool(
    pool: &Mutex<Vec<cuda_core::DeviceBuffer<u8>>>,
    buf: cuda_core::DeviceBuffer<u8>,
) {
    let mut guard = pool.lock().unwrap_or_else(|p| p.into_inner());
    if guard.len() <= MAX_VIDEO_FRAMES_IN_FLIGHT {
        guard.push(buf);
    }
}

enum ExportJob {
    SavePng {
        raw: Vec<u8>,
        w: u32,
        h: u32,
        pitch_px: u32,
        fmt: SourcePixelFormat,
        path: PathBuf,
    },
    SaveJpeg {
        dev: cuda_core::DeviceBuffer<u8>,
        w: u32,
        h: u32,
        pitch_px: u32,
        fmt: SourcePixelFormat,
        path: PathBuf,
        quality: u8,
    },
    StartVideo {
        w: u32,
        h: u32,
        fps: u32,
        profile: VideoProfile,
        fmt: SourcePixelFormat,
        path: PathBuf,
        gen_id: u64,
    },
    VideoFrame {
        dev: cuda_core::DeviceBuffer<u8>,
        pitch_px: u32,
        duration_secs: f64,
        gen_id: u64,
    },
    FinishVideo {
        gen_id: u64,
    },
    Shutdown,
}

struct ExportWorker {
    cuda: Arc<cuda_core::Context>,
    copy_stream: Arc<cuda_core::Stream>,
    device_pool: Arc<Mutex<Vec<cuda_core::DeviceBuffer<u8>>>>,
    tx: mpsc::Sender<ExportJob>,
    status_rx: mpsc::Receiver<String>,
    in_flight: Arc<(Mutex<usize>, Condvar)>,
    recorded_frames: Arc<AtomicU64>,
    dropped_frames: Arc<AtomicU64>,
    /// Generation identifier of the most recent failed recording (`0` = none).
    failed_gen: Arc<AtomicU64>,
    video_gen: AtomicU64,
    join: Option<JoinHandle<()>>,
}

impl ExportWorker {
    fn spawn(cuda: Arc<cuda_core::Context>) -> Result<Self, String> {
        let copy_stream = cuda
            .new_stream()
            .map_err(|e| format!("failed to create export copy stream: {e}"))?;
        let jpeg_stream = cuda
            .new_stream()
            .map_err(|e| format!("failed to create export JPEG stream: {e}"))?;
        let device_pool = Arc::new(Mutex::new(Vec::with_capacity(
            MAX_VIDEO_FRAMES_IN_FLIGHT + 1,
        )));
        let (tx, rx) = mpsc::channel::<ExportJob>();
        let (status_tx, status_rx) = mpsc::channel::<String>();
        let in_flight = Arc::new((Mutex::new(0usize), Condvar::new()));
        let recorded_frames = Arc::new(AtomicU64::new(0));
        let dropped_frames = Arc::new(AtomicU64::new(0));
        let failed_gen = Arc::new(AtomicU64::new(0));
        let cuda_w = Arc::clone(&cuda);
        let pool_w = Arc::clone(&device_pool);
        let in_flight_w = Arc::clone(&in_flight);
        let rec_frames_w = Arc::clone(&recorded_frames);
        let dropped_w = Arc::clone(&dropped_frames);
        let failed_gen_w = Arc::clone(&failed_gen);
        let join = thread::Builder::new()
            .name("nv-demo-export".to_string())
            .spawn(move || {
                let mut jpeg_exporter: Option<JpegExporter> = None;
                let mut recorder: Option<(VideoRecorder, PathBuf, u64)> = None;
                let mut png_scratch = Vec::new();
                while let Ok(job) = rx.recv() {
                    match job {
                        ExportJob::SavePng {
                            raw,
                            w,
                            h,
                            pitch_px,
                            fmt,
                            path,
                        } => {
                            let res = unpack_pitched_to_rgba8(
                                &raw,
                                &mut png_scratch,
                                w,
                                h,
                                pitch_px,
                                fmt,
                            )
                            .and_then(|()| encode_png_atomic(&path, w, h, &png_scratch));
                            let msg = match res {
                                Ok(()) => format!("Saved {}", path.display()),
                                Err(e) => format!("PNG export failed: {e}"),
                            };
                            let _ = status_tx.send(msg);
                        }
                        ExportJob::SaveJpeg {
                            dev,
                            w,
                            h,
                            pitch_px,
                            fmt,
                            path,
                            quality,
                        } => {
                            let res = (|| -> Result<(), String> {
                                if jpeg_exporter.is_none() {
                                    jpeg_exporter = Some(JpegExporter::new(&cuda_w, &jpeg_stream)?);
                                }
                                let exp = jpeg_exporter
                                    .as_mut()
                                    .ok_or_else(|| "JPEG exporter unavailable".to_string())?;
                                if fmt == SourcePixelFormat::Rgba8 && pitch_px == w {
                                    // SAFETY: `dev` is a pooled CUDA device buffer allocated on `cuda_w`
                                    // for `w * h * 4` bytes and remains owned by this worker until
                                    // `save_jpeg_from_rgba8` synchronizes and returns.
                                    unsafe {
                                        exp.save_jpeg_from_rgba8(
                                            &jpeg_stream,
                                            dev.cu_deviceptr(),
                                            w,
                                            h,
                                            &path,
                                            quality,
                                        )
                                    }
                                } else {
                                    // SAFETY: `dev` is a pooled CUDA device buffer allocated on `cuda_w`
                                    // for `pitch_px * h * fmt.bytes_per_pixel()` bytes and remains owned
                                    // by this worker until `save_jpeg_from_pitched` synchronizes.
                                    unsafe {
                                        exp.save_jpeg_from_pitched(
                                            &jpeg_stream,
                                            dev.cu_deviceptr(),
                                            w,
                                            h,
                                            pitch_px,
                                            fmt,
                                            &path,
                                            quality,
                                        )
                                    }
                                }
                            })();
                            if res.is_err()
                                && let Err(sync_err) = jpeg_stream.synchronize()
                            {
                                eprintln!(
                                    "nv-demo: jpeg_stream sync after error failed: {sync_err}"
                                );
                            }
                            return_buf_to_pool(&pool_w, dev);
                            let msg = match res {
                                Ok(()) => format!("Saved {}", path.display()),
                                Err(e) => format!("nvJPEG export failed: {e}"),
                            };
                            let _ = status_tx.send(msg);
                        }
                        ExportJob::StartVideo {
                            w,
                            h,
                            fps,
                            profile,
                            fmt,
                            path,
                            gen_id,
                        } => {
                            rec_frames_w.store(0, Ordering::Relaxed);
                            match VideoRecorder::start_with_format(
                                &cuda_w, w, h, fps, profile, fmt, &path,
                            ) {
                                Ok(rec) => {
                                    let _ = status_tx.send(format!("Recording {}", path.display()));
                                    recorder = Some((rec, path, gen_id));
                                }
                                Err(e) => {
                                    failed_gen_w.fetch_max(gen_id, Ordering::AcqRel);
                                    let _ = status_tx.send(format!("NVENC start failed: {e}"));
                                    recorder = None;
                                }
                            }
                        }
                        ExportJob::VideoFrame {
                            dev,
                            pitch_px,
                            duration_secs,
                            gen_id,
                        } => {
                            if let Some((ref mut rec, _, rec_gen)) = recorder
                                && rec_gen == gen_id
                            {
                                // SAFETY: `dev` is an owned device buffer on `cuda_w` sized for
                                // `pitch_px * rec.height * bpp` bytes and stays live until
                                // `push_frame` synchronizes and returns.
                                match unsafe {
                                    rec.push_frame(dev.cu_deviceptr(), pitch_px, duration_secs)
                                } {
                                    Ok(()) => {
                                        rec_frames_w.store(rec.frame_count(), Ordering::Relaxed);
                                    }
                                    Err(e) => {
                                        failed_gen_w.fetch_max(gen_id, Ordering::AcqRel);
                                        let _ = status_tx.send(format!("NVENC encode failed: {e}"));
                                        recorder = None;
                                    }
                                }
                            }
                            return_buf_to_pool(&pool_w, dev);
                            let (lock, cv) = &*in_flight_w;
                            let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
                            *guard = guard.saturating_sub(1);
                            cv.notify_one();
                        }
                        ExportJob::FinishVideo { gen_id } => {
                            if recorder.as_ref().is_some_and(|(_, _, g)| *g == gen_id)
                                && let Some((rec, path, _)) = recorder.take()
                            {
                                let dropped = dropped_w.swap(0, Ordering::Relaxed);
                                let msg = match rec.finish() {
                                    Ok(n) if dropped > 0 => format!(
                                        "Saved {} ({n} frames, {dropped} dropped)",
                                        path.display()
                                    ),
                                    Ok(n) => format!("Saved {} ({n} frames)", path.display()),
                                    Err(e) => format!("MP4 finish failed: {e}"),
                                };
                                let _ = status_tx.send(msg);
                            }
                            rec_frames_w.store(0, Ordering::Relaxed);
                        }
                        ExportJob::Shutdown => {
                            if let Some((rec, path, _)) = recorder.take()
                                && let Err(e) = rec.finish()
                            {
                                eprintln!(
                                    "nv-demo: MP4 finish on shutdown failed for '{}': {e}",
                                    path.display()
                                );
                            }
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to spawn export thread: {e}"))?;
        Ok(Self {
            cuda,
            copy_stream,
            device_pool,
            tx,
            status_rx,
            in_flight,
            recorded_frames,
            dropped_frames,
            failed_gen,
            video_gen: AtomicU64::new(0),
            join: Some(join),
        })
    }

    fn acquire_copy_buf(
        &self,
        src_ptr: u64,
        byte_len: usize,
    ) -> Result<cuda_core::DeviceBuffer<u8>, String> {
        let mut pooled = None;
        {
            let mut guard = self.device_pool.lock().unwrap_or_else(|p| p.into_inner());
            while let Some(buf) = guard.pop() {
                if buf.len() >= byte_len {
                    pooled = Some(buf);
                    break;
                }
            }
        }
        let buf = match pooled {
            Some(b) => b,
            None => cuda_core::DeviceBuffer::<u8>::zeroed(&self.copy_stream, byte_len.max(4))
                .map_err(|e| format!("export buffer alloc failed: {e}"))?,
        };
        if let Err(e) =
            copy_raw_to_device_buf(&self.cuda, &self.copy_stream, &buf, src_ptr, byte_len)
        {
            return_buf_to_pool(&self.device_pool, buf);
            return Err(e);
        }
        Ok(buf)
    }

    fn enqueue_png(
        &self,
        dev_ptr: u64,
        w: u32,
        h: u32,
        pitch_px: u32,
        fmt: SourcePixelFormat,
        path: PathBuf,
    ) -> Result<(), String> {
        let byte_len = (pitch_px as usize) * (h as usize) * (fmt.bytes_per_pixel() as usize);
        let raw = readback_device_bytes(&self.cuda, &self.copy_stream, dev_ptr, byte_len)?;
        self.tx
            .send(ExportJob::SavePng {
                raw,
                w,
                h,
                pitch_px,
                fmt,
                path,
            })
            .map_err(|e| format!("export channel closed: {e}"))
    }

    fn enqueue_jpeg(
        &self,
        dev_ptr: u64,
        dims: (u32, u32),
        pitch_px: u32,
        fmt: SourcePixelFormat,
        path: PathBuf,
        quality: u8,
    ) -> Result<(), String> {
        let (w, h) = dims;
        let byte_len = (pitch_px as usize) * (h as usize) * (fmt.bytes_per_pixel() as usize);
        let dev = self.acquire_copy_buf(dev_ptr, byte_len)?;
        self.tx
            .send(ExportJob::SaveJpeg {
                dev,
                w,
                h,
                pitch_px,
                fmt,
                path,
                quality,
            })
            .map_err(|e| format!("export channel closed: {e}"))
    }

    fn start_video(
        &self,
        w: u32,
        h: u32,
        fps: u32,
        profile: VideoProfile,
        fmt: SourcePixelFormat,
        path: PathBuf,
    ) -> u64 {
        let mut gen_id = self
            .video_gen
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        if gen_id == 0 {
            gen_id = self
                .video_gen
                .fetch_add(1, Ordering::AcqRel)
                .wrapping_add(1);
        }
        self.recorded_frames.store(0, Ordering::Relaxed);
        self.dropped_frames.store(0, Ordering::Relaxed);
        let _ = self.tx.send(ExportJob::StartVideo {
            w,
            h,
            fps,
            profile,
            fmt,
            path,
            gen_id,
        });
        gen_id
    }

    fn push_video_frame(
        &self,
        dev_ptr: u64,
        h: u32,
        pitch_px: u32,
        fmt: SourcePixelFormat,
        duration_secs: f64,
        gen_id: u64,
    ) -> Result<bool, String> {
        let (lock, cv) = &*self.in_flight;
        let guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        let (mut guard, _) = cv
            .wait_timeout_while(guard, VIDEO_BACKPRESSURE_WAIT, |n| {
                *n >= MAX_VIDEO_FRAMES_IN_FLIGHT
            })
            .unwrap_or_else(|p| p.into_inner());
        if *guard >= MAX_VIDEO_FRAMES_IN_FLIGHT {
            self.dropped_frames.fetch_add(1, Ordering::Relaxed);
            return Ok(false);
        }
        *guard += 1;
        drop(guard);
        let byte_len = (pitch_px as usize) * (h as usize) * (fmt.bytes_per_pixel() as usize);
        let dev = match self.acquire_copy_buf(dev_ptr, byte_len) {
            Ok(d) => d,
            Err(e) => {
                let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
                *g = g.saturating_sub(1);
                cv.notify_one();
                return Err(e);
            }
        };
        if let Err(e) = self.tx.send(ExportJob::VideoFrame {
            dev,
            pitch_px,
            duration_secs,
            gen_id,
        }) {
            let mut g = lock.lock().unwrap_or_else(|p| p.into_inner());
            *g = g.saturating_sub(1);
            cv.notify_one();
            return Err(format!("export channel closed: {e}"));
        }
        Ok(true)
    }

    fn finish_video(&self, gen_id: u64) {
        let _ = self.tx.send(ExportJob::FinishVideo { gen_id });
    }

    fn poll_status(&self) -> Option<String> {
        self.status_rx.try_recv().ok()
    }

    fn recorded_frames(&self) -> u64 {
        self.recorded_frames.load(Ordering::Relaxed)
    }

    fn take_video_failed(&self, gen_id: u64) -> bool {
        self.failed_gen
            .compare_exchange(gen_id, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn shutdown(&mut self) {
        let _ = self.tx.send(ExportJob::Shutdown);
        if let Some(j) = self.join.take()
            && j.join().is_err()
        {
            eprintln!("nv-demo: export worker thread panicked during shutdown");
        }
    }
}

impl Drop for ExportWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn encode_png_atomic(path: &Path, w: u32, h: u32, rgba: &[u8]) -> Result<(), String> {
    let mut encoded = Vec::with_capacity(rgba.len() / 2);
    {
        let mut enc = png::Encoder::new(&mut encoded, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc
            .write_header()
            .map_err(|e| format!("PNG header failed: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("PNG write failed: {e}"))?;
    }
    write_bytes_atomic(path, &encoded, "png.tmp")
}

fn readback_device_bytes(
    cuda: &Arc<cuda_core::Context>,
    stream: &cuda_core::Stream,
    dev_ptr: u64,
    byte_len: usize,
) -> Result<Vec<u8>, String> {
    if dev_ptr == 0 || byte_len == 0 {
        return Err("CUDA readback pointer or size is zero".to_string());
    }
    cuda.bind_to_thread()
        .map_err(|e| format!("CUDA bind failed: {e}"))?;
    let mut host = vec![0u8; byte_len];
    // SAFETY: `dev_ptr` points to a valid CUDA allocation of at least `byte_len` bytes, and
    // `stream.synchronize()` completes before returning `host`.
    let rc = unsafe {
        cuda_bindings::cuMemcpyDtoHAsync_v2(
            host.as_mut_ptr().cast(),
            dev_ptr,
            byte_len,
            stream.cu_stream(),
        )
    };
    if rc != cuda_bindings::cudaError_enum_CUDA_SUCCESS {
        return Err(format!("cuMemcpyDtoHAsync_v2 failed ({rc:?})"));
    }
    stream
        .synchronize()
        .map_err(|e| format!("CUDA readback stream sync failed: {e}"))?;
    Ok(host)
}

fn output_file_path(ext: &str) -> PathBuf {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let seq = EXPORT_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    PathBuf::from(RENDERS_DIR).join(format!("nv-demo-{millis}-{seq:03}.{ext}"))
}

// --- Shared Interop Render Targets ---

struct RenderTargets {
    width: u32,
    height: u32,
    rgba: [SharedBuffer; 2],
    hdr: Option<[SharedBuffer; 2]>,
    depth: [SharedBuffer; 2],
    motion: [SharedBuffer; 2],
    rr_color: Option<[SharedBuffer; 2]>,
    rr_diffuse: Option<[SharedBuffer; 2]>,
    rr_specular: Option<[SharedBuffer; 2]>,
    rr_normal: Option<[SharedBuffer; 2]>,
    display_ldr: wgpu::Texture,
    display_ldr_view: wgpu::TextureView,
    display_hdr: Option<wgpu::Texture>,
    display_hdr_view: Option<wgpu::TextureView>,
}

impl RenderTargets {
    fn allocate(
        interop: &InteropContext,
        width: u32,
        height: u32,
        need_hdr: bool,
        need_rr: bool,
    ) -> Result<Self, String> {
        let px = u64::from(width) * u64::from(height);
        let mk_pair = |label: &str, bytes: u64| -> Result<[SharedBuffer; 2], String> {
            let b0 = interop
                .create_buffer(&SharedBufferDescriptor {
                    label: Some(label),
                    size: bytes,
                    usage: wgpu::BufferUsages::COPY_SRC,
                })
                .map_err(|e| format!("{label}[0]: {e}"))?;
            let b1 = interop
                .create_buffer(&SharedBufferDescriptor {
                    label: Some(label),
                    size: bytes,
                    usage: wgpu::BufferUsages::COPY_SRC,
                })
                .map_err(|e| format!("{label}[1]: {e}"))?;
            Ok([b0, b1])
        };

        let rgba = mk_pair("shared-rgba8", px * 4)?;
        let hdr = if need_hdr {
            Some(mk_pair("shared-scrgb16", px * 8)?)
        } else {
            None
        };
        let depth = mk_pair("shared-depth32", px * 4)?;
        let motion = mk_pair("shared-motion64", px * 8)?;
        let (rr_color, rr_diffuse, rr_specular, rr_normal) = if need_rr {
            (
                Some(mk_pair("shared-rr-col", px * 8)?),
                Some(mk_pair("shared-rr-diff", px * 8)?),
                Some(mk_pair("shared-rr-spec", px * 8)?),
                Some(mk_pair("shared-rr-nrm", px * 8)?),
            )
        } else {
            (None, None, None, None)
        };

        let make_tex = |fmt, label| {
            interop.device().create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: fmt,
                usage: wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let display_ldr = make_tex(wgpu::TextureFormat::Rgba8Unorm, "viewport-ldr");
        let display_ldr_view = display_ldr.create_view(&wgpu::TextureViewDescriptor::default());
        let display_hdr =
            need_hdr.then(|| make_tex(wgpu::TextureFormat::Rgba16Float, "viewport-hdr"));
        let display_hdr_view = display_hdr
            .as_ref()
            .map(|t| t.create_view(&wgpu::TextureViewDescriptor::default()));

        Ok(Self {
            width,
            height,
            rgba,
            hdr,
            depth,
            motion,
            rr_color,
            rr_diffuse,
            rr_specular,
            rr_normal,
            display_ldr,
            display_ldr_view,
            display_hdr,
            display_hdr_view,
        })
    }

    fn ptrs(&self) -> SharedBufferPtrs {
        let rr = match (
            &self.rr_color,
            &self.rr_diffuse,
            &self.rr_specular,
            &self.rr_normal,
        ) {
            (Some(c), Some(d), Some(s), Some(n)) => Some(DlssRrBufferPtrs {
                color: [c[0].cu_deviceptr(), c[1].cu_deviceptr()],
                diffuse: [d[0].cu_deviceptr(), d[1].cu_deviceptr()],
                specular: [s[0].cu_deviceptr(), s[1].cu_deviceptr()],
                normal: [n[0].cu_deviceptr(), n[1].cu_deviceptr()],
            }),
            _ => None,
        };
        SharedBufferPtrs {
            rgba: [self.rgba[0].cu_deviceptr(), self.rgba[1].cu_deviceptr()],
            hdr: self
                .hdr
                .as_ref()
                .map(|h| [h[0].cu_deviceptr(), h[1].cu_deviceptr()]),
            depth: [self.depth[0].cu_deviceptr(), self.depth[1].cu_deviceptr()],
            motion: [self.motion[0].cu_deviceptr(), self.motion[1].cu_deviceptr()],
            rr,
            width: self.width,
            height: self.height,
        }
    }
}

struct TexReadback {
    buf: SharedBuffer,
    width: u32,
    height: u32,
    fmt: SourcePixelFormat,
    bpr: u32,
    pitch_px: u32,
}

fn copy_texture_to_cuda(
    interop: &InteropContext,
    staging: &mut Option<TexReadback>,
    tex: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Result<(u64, u32, SourcePixelFormat), String> {
    let fmt = SourcePixelFormat::from_wgpu(tex.format())
        .ok_or_else(|| format!("unsupported capture texture format {:?}", tex.format()))?;
    let reuse = staging
        .as_ref()
        .is_some_and(|s| s.width == width && s.height == height && s.fmt == fmt);
    if !reuse {
        let (bpr, pitch_px) = copy_pitch_for_width(width, fmt.bytes_per_pixel())
            .ok_or_else(|| format!("invalid capture dimensions ({width}x{height})"))?;
        let buf = interop
            .create_buffer(&SharedBufferDescriptor {
                label: Some("viewport-capture-readback"),
                size: u64::from(bpr) * u64::from(height),
                usage: wgpu::BufferUsages::COPY_DST,
            })
            .map_err(|e| format!("capture buffer alloc: {e}"))?;
        *staging = Some(TexReadback {
            buf,
            width,
            height,
            fmt,
            bpr,
            pitch_px,
        });
    }
    let st = staging
        .as_ref()
        .ok_or_else(|| "capture staging missing".to_string())?;
    let mut enc = interop
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("viewport-capture-copy"),
        });
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: st.buf.wgpu_buffer(),
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(st.bpr),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    let sub = interop.queue().submit(Some(enc.finish()));
    interop
        .wait_submission(Some(sub), GPU_WAIT_TIMEOUT, "capture GPU copy wait")
        .map_err(|e| format!("capture GPU copy wait failed: {e}"))?;
    Ok((st.buf.cu_deviceptr(), st.pitch_px, st.fmt))
}

fn copy_buf_to_tex(
    encoder: &mut wgpu::CommandEncoder,
    src: &SharedBuffer,
    dst: &wgpu::Texture,
    width: u32,
    height: u32,
    bpp: u32,
) {
    let Some(bytes_per_row) = width
        .checked_mul(bpp)
        .filter(|bpr| bpr.is_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT))
    else {
        panic!(
            "copy_buf_to_tex requires {}-byte aligned rows without overflow (width={width}, bpp={bpp})",
            wgpu::COPY_BYTES_PER_ROW_ALIGNMENT,
        );
    };
    encoder.copy_buffer_to_texture(
        wgpu::TexelCopyBufferInfo {
            buffer: src.wgpu_buffer(),
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bytes_per_row),
                rows_per_image: Some(height),
            },
        },
        wgpu::TexelCopyTextureInfo {
            texture: dst,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

// --- Main Application State ---

struct ActiveRecording {
    gen_id: u64,
    width: u32,
    height: u32,
    profile: VideoProfile,
    fmt: SourcePixelFormat,
    last_frame_at: Option<Instant>,
}

/// Identifies which GPU texture view is currently bound to `egui`'s viewport texture slot so
/// bind groups are only updated when the active viewport texture actually changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoundViewportTex {
    TargetsLdr(u64),
    TargetsHdr(u64),
    #[cfg(feature = "ngx")]
    DlssSr(u64),
    #[cfg(feature = "ngx")]
    DlssRrLdr(u64),
    #[cfg(feature = "ngx")]
    DlssRrHdr(u64),
}

/// Returns `(run_ldr, run_hdr)` tonemap dispatches required for DLSS-RR on the current frame.
///
/// Ensures both display presentation and active MP4 recording targets are produced:
/// - SDR display + PQ10 recording (`!display_hdr_on && record_hdr_pq`) runs both LDR and HDR.
/// - HDR display + SDR H.264 recording (`display_hdr_on && record_sdr`) runs both LDR and HDR.
#[cfg(any(feature = "ngx", test))]
#[inline]
fn dlss_rr_tonemap_targets(
    display_hdr_on: bool,
    record_sdr: bool,
    record_hdr_pq: bool,
) -> (bool, bool) {
    (
        !display_hdr_on || record_sdr,
        display_hdr_on || record_hdr_pq,
    )
}

/// Returns `true` when HDR10 PQ10 MP4 recording is supported for the active AI/AOV pipeline.
///
/// DLSS-SR outputs 8-bit `Rgba8Unorm` only and cannot supply `ScrgbF16` frames.
#[inline]
fn can_start_pq10_recording(ai_mode: AiMode, aov_mode: u32) -> bool {
    !(aov_mode == 0 && ai_mode == AiMode::DlssSr)
}

/// Returns `true` only when Vulkan is healthy and the submission fence completed cleanly,
/// permitting the slot to be returned to the CUDA render worker.
#[inline]
fn should_return_buffer_after_wait(device_lost: bool, wait_ok: bool) -> bool {
    !device_lost && wait_ok
}

fn bind_egui_viewport_tex(
    device: &wgpu::Device,
    egui_renderer: &mut egui_wgpu::Renderer,
    viewport_tex_id: egui::TextureId,
    egui_renderer_hdr: Option<(&mut egui_wgpu::Renderer, egui::TextureId)>,
    bound: &mut Option<BoundViewportTex>,
    key: BoundViewportTex,
    view: &wgpu::TextureView,
) {
    if *bound == Some(key) {
        return;
    }
    egui_renderer.update_egui_texture_from_wgpu_texture(
        device,
        view,
        wgpu::FilterMode::Linear,
        viewport_tex_id,
    );
    if let Some((hdr_r, hdr_id)) = egui_renderer_hdr {
        hdr_r.update_egui_texture_from_wgpu_texture(device, view, wgpu::FilterMode::Linear, hdr_id);
    }
    *bound = Some(key);
}

// Drop order matters: worker threads must join before shared CUDA/Vulkan buffers, NGX session,
// and `egui` renderers drop, and all of those must drop before `interop` and `window`.
struct DemoApp {
    render_handle: RenderHandle,
    export_worker: ExportWorker,

    capture_staging: Option<TexReadback>,
    retired_targets: Vec<RenderTargets>,
    targets: RenderTargets,
    #[cfg(feature = "ngx")]
    dlss_sr: Option<ngx_passes::DlssSrPass>,
    #[cfg(feature = "ngx")]
    dlss_rr: Option<ngx_passes::DlssRrPass>,
    #[cfg(feature = "ngx")]
    hdr_tonemap: ngx_passes::HdrTonemapPipeline,
    #[cfg(feature = "ngx")]
    ngx_vulkan: Option<nv_ngx::NgxVulkan>,

    egui_renderer_hdr: Option<egui_wgpu::Renderer>,
    egui_renderer: egui_wgpu::Renderer,
    egui_winit: egui_winit::State,
    egui_ctx: egui::Context,

    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    sdr_format: wgpu::TextureFormat,
    hdr_supported: bool,
    interop: InteropContext,
    window: Arc<Window>,

    ai_caps: AiCapabilities,
    viewport_tex_id: egui::TextureId,
    viewport_tex_id_hdr: Option<egui::TextureId>,
    bound_viewport_tex: Option<BoundViewportTex>,
    targets_gen: u64,
    #[cfg(feature = "ngx")]
    dlss_sr_gen: u64,
    #[cfg(feature = "ngx")]
    dlss_rr_gen: u64,
    front_buf_idx: Option<usize>,
    buf_vulkan_sub: [Option<wgpu::SubmissionIndex>; 2],

    settings: DemoSettings,
    animator: DemoAnimator,
    attr_state: AttrEditorState,
    toolbar_state: ToolbarState,
    theme: UiTheme,
    dock_style: DockStyle,
    dock_state: DockState<DockTab>,
    camera: OrbitFlyCamera,

    nvml_dev: Option<nv_ml::Device>,
    profiler: Profiler,
    gpu_telemetry: GpuTelemetry,
    last_telemetry_at: Instant,

    ser_supported: bool,
    ser_active: bool,
    denoiser_temporal_active: bool,
    accum_count: u32,
    rt_fps: f32,
    ui_fps: f32,
    last_ui_frame: Instant,
    viewport_size_px: (f32, f32),
    status_msg: String,
    recording: Option<ActiveRecording>,

    keys_held: HashSet<KeyCode>,
    active_drag: Option<(PointerButton, DragAction)>,
    last_cursor: Option<(f64, f64)>,
    viewport_hovered: bool,
    viewport_rect_px: Option<(f32, f32, f32, f32)>,
}

impl DemoApp {
    fn new(window: Arc<Window>) -> Result<Self, String> {
        let size = window.inner_size();

        #[cfg(feature = "ngx")]
        let ngx_exts = match nv_ngx::NgxVulkan::required_extensions() {
            Ok(exts) => Some(exts),
            Err(e) => {
                eprintln!("nv-demo: NGX Vulkan required_extensions unavailable ({e})");
                None
            }
        };

        let plain_instance = || {
            wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: wgpu::Backends::VULKAN,
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            })
        };

        #[cfg(feature = "ngx")]
        let instance = if let Some(ref exts) = ngx_exts {
            let strs: Vec<&str> = exts
                .instance_extensions
                .iter()
                .map(String::as_str)
                .collect();
            match nv_wgpu::create_vulkan_instance_with_extensions(&strs) {
                Ok(inst) => inst,
                Err(e) => {
                    eprintln!(
                        "nv-demo: Vulkan instance with NGX extensions failed ({e}); using standard instance"
                    );
                    plain_instance()
                }
            }
        } else {
            plain_instance()
        };
        #[cfg(not(feature = "ngx"))]
        let instance = plain_instance();

        let surface = instance
            .create_surface(Arc::clone(&window))
            .map_err(|e| format!("create_surface failed: {e}"))?;

        let adapters = pollster_block(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let mut chosen = None;
        #[cfg(feature = "ngx")]
        let mut used_ngx_exts = false;

        for adapter in adapters {
            if !adapter.is_surface_supported(&surface) {
                continue;
            }
            #[cfg(feature = "ngx")]
            if let Some(ref exts) = ngx_exts {
                let devs: Vec<&str> = exts.device_extensions.iter().map(String::as_str).collect();
                if let Ok(ctx) = InteropContext::open_vulkan_with_extensions(
                    &adapter,
                    wgpu::Features::empty(),
                    &wgpu::Limits::default(),
                    Some("nv-demo"),
                    &devs,
                ) {
                    chosen = Some((adapter, ctx));
                    used_ngx_exts = true;
                    break;
                }
            }
            if let Ok(ctx) = InteropContext::open_vulkan(
                &adapter,
                wgpu::Features::empty(),
                &wgpu::Limits::default(),
                Some("nv-demo"),
            ) {
                chosen = Some((adapter, ctx));
                break;
            }
        }
        let (adapter, interop) =
            chosen.ok_or_else(|| "no Vulkan + CUDA interop adapter found".to_string())?;

        #[cfg(feature = "ngx")]
        let ngx_vulkan = if used_ngx_exts {
            match (
                nv_ngx::ProjectId::from_guid_str("a7b3c1d2-4e5f-4a6b-8c9d-0e1f2a3b4c5d"),
                interop.raw_vulkan_handles(),
            ) {
                (Ok(pid), Some(raw)) => {
                    let data_path = std::env::current_exe()
                        .ok()
                        .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
                        .unwrap_or_else(|| PathBuf::from("."));
                    let handles = nv_ngx::VulkanDeviceHandles {
                        instance: raw.instance,
                        physical_device: raw.physical_device,
                        device: raw.device,
                        get_instance_proc_addr: raw.get_instance_proc_addr,
                        get_device_proc_addr: raw.get_device_proc_addr,
                    };
                    // SAFETY: `ngx_vulkan` is declared before `interop` in `DemoApp`, so it drops
                    // before the Vulkan instance/device in `interop`.
                    match unsafe { nv_ngx::NgxVulkan::init(&pid, &data_path, handles) } {
                        Ok(v) => Some(v),
                        Err(e) => {
                            eprintln!("nv-demo: NGX Vulkan init unavailable ({e})");
                            None
                        }
                    }
                }
                _ => None,
            }
        } else {
            None
        };

        #[cfg(feature = "ngx")]
        let ai_caps = AiCapabilities {
            dlss_sr: ngx_vulkan
                .as_ref()
                .is_some_and(|v| match v.dlss_sr_availability() {
                    Ok(a) => a.available,
                    Err(e) => {
                        eprintln!("nv-demo: DLSS-SR availability probe failed ({e})");
                        false
                    }
                }),
            dlss_rr: ngx_vulkan
                .as_ref()
                .is_some_and(|v| match v.dlss_rr_availability() {
                    Ok(a) => a.available,
                    Err(e) => {
                        eprintln!("nv-demo: DLSS-RR availability probe failed ({e})");
                        false
                    }
                }),
        };
        #[cfg(not(feature = "ngx"))]
        let ai_caps = AiCapabilities::default();

        #[cfg(feature = "ngx")]
        let hdr_tonemap = ngx_passes::HdrTonemapPipeline::new(interop.device());

        let mut surface_config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .ok_or_else(|| "surface default config unavailable".to_string())?;
        surface_config.present_mode = wgpu::PresentMode::Fifo;
        let caps = surface.get_capabilities(&adapter);
        let sdr_format = caps
            .formats
            .iter()
            .copied()
            .find(|f| {
                matches!(
                    f,
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
                )
            })
            .unwrap_or(surface_config.format);
        let hdr_supported = caps.formats.contains(&wgpu::TextureFormat::Rgba16Float);
        surface_config.format = sdr_format;
        surface.configure(interop.device(), &surface_config);

        let egui_ctx = egui::Context::default();
        install_fonts(&egui_ctx);
        let theme = UiTheme::default();
        let dock_style = theme.apply(&egui_ctx);
        let dock_state = default_dock_state();
        let egui_winit = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        let mut egui_renderer = egui_wgpu::Renderer::new(
            interop.device(),
            sdr_format,
            egui_wgpu::RendererOptions::default(),
        );
        let mut egui_renderer_hdr = hdr_supported.then(|| {
            egui_wgpu::Renderer::new(
                interop.device(),
                wgpu::TextureFormat::Rgba16Float,
                egui_wgpu::RendererOptions::default(),
            )
        });

        let settings = DemoSettings::default();
        let camera = OrbitFlyCamera::default();
        let targets = RenderTargets::allocate(&interop, DEFAULT_W, DEFAULT_H, false, false)?;
        let viewport_tex_id = egui_renderer.register_native_texture(
            interop.device(),
            &targets.display_ldr_view,
            wgpu::FilterMode::Linear,
        );
        let viewport_tex_id_hdr = egui_renderer_hdr.as_mut().map(|hdr_r| {
            hdr_r.register_native_texture(
                interop.device(),
                &targets.display_ldr_view,
                wgpu::FilterMode::Linear,
            )
        });

        let render_handle = RenderHandle::spawn(
            Arc::clone(interop.cuda_context()),
            targets.ptrs(),
            RenderState {
                settings,
                camera: camera.frame(),
            },
        )?;
        let export_worker = ExportWorker::spawn(Arc::clone(interop.cuda_context()))?;

        let nvml_dev = match nv_ml::Nvml::init() {
            Ok(n) => match n.device_by_index(0) {
                Ok(d) => Some(d),
                Err(e) => {
                    eprintln!("nv-demo: NVML device 0 unavailable ({e})");
                    None
                }
            },
            Err(e) => {
                eprintln!("nv-demo: NVML telemetry unavailable ({e})");
                None
            }
        };
        let mut profiler = Profiler::new(Some(interop.cuda_context()));
        let gpu_telemetry = profiler.read_telemetry(nvml_dev.as_ref());

        Ok(Self {
            window,
            surface,
            surface_config,
            sdr_format,
            hdr_supported,
            interop,
            #[cfg(feature = "ngx")]
            ngx_vulkan,
            #[cfg(feature = "ngx")]
            hdr_tonemap,
            #[cfg(feature = "ngx")]
            dlss_sr: None,
            #[cfg(feature = "ngx")]
            dlss_rr: None,
            ai_caps,
            egui_ctx,
            egui_winit,
            egui_renderer,
            egui_renderer_hdr,
            retired_targets: Vec::new(),
            targets,
            viewport_tex_id,
            viewport_tex_id_hdr,
            bound_viewport_tex: Some(BoundViewportTex::TargetsLdr(0)),
            targets_gen: 0,
            #[cfg(feature = "ngx")]
            dlss_sr_gen: 0,
            #[cfg(feature = "ngx")]
            dlss_rr_gen: 0,
            front_buf_idx: None,
            buf_vulkan_sub: [None, None],
            capture_staging: None,
            settings,
            animator: DemoAnimator::default(),
            attr_state: AttrEditorState::default(),
            toolbar_state: ToolbarState::default(),
            theme,
            dock_style,
            dock_state,
            camera,
            render_handle,
            export_worker,
            nvml_dev,
            profiler,
            gpu_telemetry,
            last_telemetry_at: Instant::now(),
            ser_supported: false,
            ser_active: false,
            denoiser_temporal_active: false,
            accum_count: 0,
            rt_fps: 0.0,
            ui_fps: 60.0,
            last_ui_frame: Instant::now(),
            viewport_size_px: (DEFAULT_W as f32, DEFAULT_H as f32),
            status_msg: "Initializing OptiX 9...".to_string(),
            recording: None,
            keys_held: HashSet::new(),
            active_drag: None,
            last_cursor: None,
            viewport_hovered: false,
            viewport_rect_px: None,
        })
    }

    fn wait_and_return_buffer(&mut self, idx: usize) {
        let mut wait_ok = true;
        if let Some(sub) = self.buf_vulkan_sub[idx].take()
            && !self.interop.is_device_lost()
            && let Err(e) = self.interop.wait_submission(
                Some(sub),
                GPU_WAIT_TIMEOUT,
                "ReturnBuffer Vulkan fence",
            )
        {
            self.status_msg = format!("GPU sync warning: {e}");
            wait_ok = false;
        }
        if should_return_buffer_after_wait(self.interop.is_device_lost(), wait_ok) {
            self.render_handle.return_buffer(idx, self.targets_gen);
        }
    }

    fn reconfigure_surface_if_needed(&mut self, width: u32, height: u32) {
        let want_fmt = if self.settings.hdr_display && self.hdr_supported {
            wgpu::TextureFormat::Rgba16Float
        } else {
            self.sdr_format
        };
        if self.surface_config.width != width
            || self.surface_config.height != height
            || self.surface_config.format != want_fmt
        {
            self.surface_config.width = width.max(1);
            self.surface_config.height = height.max(1);
            self.surface_config.format = want_fmt;
            self.surface
                .configure(self.interop.device(), &self.surface_config);
        }
    }

    fn ensure_targets(&mut self) {
        if self.interop.is_device_lost() {
            return;
        }
        let out_w = (self.viewport_size_px.0.round() as u32).clamp(256, 3840) & !1;
        let out_h = (self.viewport_size_px.1.round() as u32).clamp(144, 2160) & !1;
        let (want_w, want_h) = if self.settings.dlss_active() {
            let scale = match self.settings.dlss_quality {
                0 => 0.333,
                1 => 0.5,
                2 => 0.58,
                3 => 0.667,
                _ => 1.0,
            };
            align_render_size(out_w as f32, out_h as f32, scale)
        } else {
            align_render_size(
                self.viewport_size_px.0,
                self.viewport_size_px.1,
                self.settings.render_scale,
            )
        };
        let need_hdr = (self.settings.hdr_display && self.hdr_supported)
            || (self.recording.is_some() && self.settings.video_hdr_pq);
        let need_rr = self.settings.ai_mode == AiMode::DlssRr && self.settings.aov_mode == 0;

        if self.targets.width != want_w
            || self.targets.height != want_h
            || self.targets.hdr.is_some() != need_hdr
            || self.targets.rr_color.is_some() != need_rr
        {
            // Drain any in-flight Vulkan copies on the old buffers WITHOUT returning them to CUDA.
            for idx in 0..2 {
                if let Some(sub) = self.buf_vulkan_sub[idx].take()
                    && let Err(e) = self.interop.wait_submission(
                        Some(sub),
                        GPU_WAIT_TIMEOUT,
                        "resize target fence",
                    )
                {
                    self.status_msg = format!("Target resize deferred (GPU sync): {e}");
                    return;
                }
            }
            match RenderTargets::allocate(&self.interop, want_w, want_h, need_hdr, need_rr) {
                Ok(new_t) => {
                    let new_gen = self.targets_gen.wrapping_add(1);
                    // Synchronous handshake: drop old `RenderTargets` only after the OptiX worker
                    // finishes any in-flight render on the old device pointers and acknowledges.
                    match self.render_handle.set_targets(new_t.ptrs(), new_gen) {
                        Ok(()) => {
                            self.targets_gen = new_gen;
                            self.front_buf_idx = None;
                            self.targets = new_t;
                            self.retired_targets.clear();
                        }
                        Err(e) => {
                            // Keep old buffers alive until `DemoApp::drop` joins the worker so
                            // neither generation can suffer a GPU use-after-free.
                            self.status_msg = format!("Target swap warning: {e}");
                            self.targets_gen = new_gen;
                            self.front_buf_idx = None;
                            let old = std::mem::replace(&mut self.targets, new_t);
                            self.retired_targets.push(old);
                        }
                    }
                    let hdr_egui = self
                        .egui_renderer_hdr
                        .as_mut()
                        .zip(self.viewport_tex_id_hdr);
                    bind_egui_viewport_tex(
                        self.interop.device(),
                        &mut self.egui_renderer,
                        self.viewport_tex_id,
                        hdr_egui,
                        &mut self.bound_viewport_tex,
                        BoundViewportTex::TargetsLdr(self.targets_gen),
                        &self.targets.display_ldr_view,
                    );
                }
                Err(e) => {
                    self.status_msg = format!("Target alloc failed: {e}");
                }
            }
        }

        #[cfg(feature = "ngx")]
        if let Some(ref ngx_vk) = self.ngx_vulkan {
            if self.settings.ai_mode == AiMode::DlssSr && self.settings.aov_mode == 0 {
                let rebuild = self.dlss_sr.as_ref().is_none_or(|p| {
                    p.render_w != want_w
                        || p.render_h != want_h
                        || p.out_w != out_w
                        || p.out_h != out_h
                        || p.quality != self.settings.dlss_quality
                });
                if rebuild {
                    if self.dlss_sr.is_some()
                        && let Err(e) = self.interop.wait_submission(
                            None,
                            GPU_WAIT_TIMEOUT,
                            "DLSS-SR rebuild drain",
                        )
                    {
                        self.status_msg = format!("DLSS-SR rebuild deferred (GPU sync): {e}");
                        return;
                    }
                    self.dlss_sr = match ngx_passes::DlssSrPass::new(
                        &self.interop,
                        ngx_vk,
                        want_w,
                        want_h,
                        out_w,
                        out_h,
                        self.settings.dlss_quality,
                    ) {
                        Ok(p) => {
                            self.dlss_sr_gen = self.dlss_sr_gen.wrapping_add(1);
                            Some(p)
                        }
                        Err(e) => {
                            self.status_msg = format!("DLSS-SR init failed ({e}); using OptiX");
                            self.settings.ai_mode = AiMode::Optix;
                            None
                        }
                    };
                }
            } else if self.dlss_sr.is_some() {
                if let Err(e) =
                    self.interop
                        .wait_submission(None, GPU_WAIT_TIMEOUT, "DLSS-SR teardown drain")
                {
                    self.status_msg = format!("DLSS-SR teardown warning: {e}");
                } else {
                    self.dlss_sr = None;
                }
            }

            if self.settings.ai_mode == AiMode::DlssRr && self.settings.aov_mode == 0 {
                let rebuild = self.dlss_rr.as_ref().is_none_or(|p| {
                    p.render_w != want_w
                        || p.render_h != want_h
                        || p.out_w != out_w
                        || p.out_h != out_h
                        || p.quality != self.settings.dlss_quality
                });
                if rebuild {
                    if self.dlss_rr.is_some()
                        && let Err(e) = self.interop.wait_submission(
                            None,
                            GPU_WAIT_TIMEOUT,
                            "DLSS-RR rebuild drain",
                        )
                    {
                        self.status_msg = format!("DLSS-RR rebuild deferred (GPU sync): {e}");
                        return;
                    }
                    self.dlss_rr = match ngx_passes::DlssRrPass::new(
                        &self.interop,
                        ngx_vk,
                        &self.hdr_tonemap,
                        want_w,
                        want_h,
                        out_w,
                        out_h,
                        self.settings.dlss_quality,
                    ) {
                        Ok(p) => {
                            self.dlss_rr_gen = self.dlss_rr_gen.wrapping_add(1);
                            Some(p)
                        }
                        Err(e) => {
                            self.status_msg = format!("DLSS-RR init failed ({e}); using OptiX");
                            self.settings.ai_mode = AiMode::Optix;
                            None
                        }
                    };
                }
            } else if self.dlss_rr.is_some() {
                if let Err(e) =
                    self.interop
                        .wait_submission(None, GPU_WAIT_TIMEOUT, "DLSS-RR teardown drain")
                {
                    self.status_msg = format!("DLSS-RR teardown warning: {e}");
                } else {
                    self.dlss_rr = None;
                }
            }
        }
    }

    fn handle_actions(&mut self, actions: UiActions) {
        if actions.reload_shader {
            self.render_handle.send(WorkerCmd::ReloadShader);
        }
        if actions.reset_camera {
            self.camera.reset();
            self.render_handle.send(WorkerCmd::ResetAccum);
        }
        if actions.save_png {
            self.capture_still(false);
        }
        if actions.save_jpeg {
            self.capture_still(true);
        }
        if actions.toggle_record {
            self.toggle_recording();
        }
        if actions.reset_dock {
            self.dock_state = default_dock_state();
        }
    }

    fn active_viewport_dims(&self) -> (u32, u32) {
        #[cfg(feature = "ngx")]
        if self.settings.aov_mode == 0 {
            if self.settings.ai_mode == AiMode::DlssRr
                && let Some(ref rr) = self.dlss_rr
            {
                return (rr.out_w, rr.out_h);
            }
            if self.settings.ai_mode == AiMode::DlssSr
                && let Some(ref sr) = self.dlss_sr
            {
                return (sr.out_w, sr.out_h);
            }
        }
        (self.targets.width, self.targets.height)
    }

    fn copy_active_viewport_to_cuda(
        &mut self,
        prefer_hdr: bool,
    ) -> Result<(u64, u32, SourcePixelFormat, u32, u32), String> {
        #[cfg(feature = "ngx")]
        if self.settings.aov_mode == 0 {
            if self.settings.ai_mode == AiMode::DlssRr
                && let Some(ref rr) = self.dlss_rr
            {
                let tex = if prefer_hdr {
                    &rr.display_hdr
                } else {
                    &rr.display_ldr
                };
                let (ptr, pitch, fmt) = copy_texture_to_cuda(
                    &self.interop,
                    &mut self.capture_staging,
                    tex,
                    rr.out_w,
                    rr.out_h,
                )?;
                return Ok((ptr, pitch, fmt, rr.out_w, rr.out_h));
            }
            if self.settings.ai_mode == AiMode::DlssSr
                && let Some(ref sr) = self.dlss_sr
            {
                let (ptr, pitch, fmt) = copy_texture_to_cuda(
                    &self.interop,
                    &mut self.capture_staging,
                    sr.output.wgpu_texture(),
                    sr.out_w,
                    sr.out_h,
                )?;
                return Ok((ptr, pitch, fmt, sr.out_w, sr.out_h));
            }
        }
        let (tex, w, h) = if prefer_hdr && let Some(ref tex) = self.targets.display_hdr {
            (tex, self.targets.width, self.targets.height)
        } else {
            (
                &self.targets.display_ldr,
                self.targets.width,
                self.targets.height,
            )
        };
        let (ptr, pitch, fmt) =
            copy_texture_to_cuda(&self.interop, &mut self.capture_staging, tex, w, h)?;
        Ok((ptr, pitch, fmt, w, h))
    }

    fn capture_still(&mut self, as_jpeg: bool) {
        if self.interop.is_device_lost() {
            self.status_msg = "Cannot capture: Vulkan device lost".to_string();
            return;
        }
        let path = output_file_path(if as_jpeg { "jpg" } else { "png" });
        let prefer_hdr = self.settings.hdr_display && self.hdr_supported;
        let res =
            self.copy_active_viewport_to_cuda(prefer_hdr)
                .and_then(|(ptr, pitch_px, fmt, w, h)| {
                    if as_jpeg {
                        self.export_worker.enqueue_jpeg(
                            ptr,
                            (w, h),
                            pitch_px,
                            fmt,
                            path.clone(),
                            92,
                        )
                    } else {
                        self.export_worker
                            .enqueue_png(ptr, w, h, pitch_px, fmt, path.clone())
                    }
                });
        self.status_msg = match res {
            Ok(()) => format!("Saving {}...", path.display()),
            Err(e) => format!("Still capture failed: {e}"),
        };
    }

    fn toggle_recording(&mut self) {
        if let Some(rec) = self.recording.take() {
            self.export_worker.finish_video(rec.gen_id);
            self.status_msg = "Finalizing MP4...".to_string();
            return;
        }
        if self.interop.is_device_lost() {
            self.status_msg = "Cannot record: Vulkan device lost".to_string();
            return;
        }
        if self.settings.video_hdr_pq
            && !can_start_pq10_recording(self.settings.ai_mode, self.settings.aov_mode)
        {
            self.status_msg =
                "HDR10 PQ10 MP4 requires OptiX, Off, or DLSS-RR (DLSS-SR outputs 8-bit SDR)"
                    .to_string();
            return;
        }
        let (w, h) = self.active_viewport_dims();
        let Some((ew, eh)) = align_even_dims(w, h) else {
            self.status_msg = "Viewport too small for MP4 recording".to_string();
            return;
        };
        let profile = if self.settings.video_hdr_pq {
            VideoProfile::Hdr10Pq
        } else {
            VideoProfile::SdrH264
        };
        let fmt = if self.settings.video_hdr_pq {
            SourcePixelFormat::ScrgbF16
        } else {
            SourcePixelFormat::Rgba8
        };
        let path = output_file_path("mp4");
        let gen_id = self.export_worker.start_video(
            ew,
            eh,
            self.settings.video_fps.clamp(24, 60),
            profile,
            fmt,
            path,
        );
        self.recording = Some(ActiveRecording {
            gen_id,
            width: ew,
            height: eh,
            profile,
            fmt,
            last_frame_at: None,
        });
    }

    #[inline]
    fn alt_held(&self) -> bool {
        self.keys_held.contains(&KeyCode::AltLeft) || self.keys_held.contains(&KeyCode::AltRight)
    }

    #[inline]
    fn ctrl_held(&self) -> bool {
        self.keys_held.contains(&KeyCode::ControlLeft)
            || self.keys_held.contains(&KeyCode::ControlRight)
    }

    #[inline]
    fn viewport_active(&self) -> bool {
        self.viewport_hovered || self.active_drag.is_some()
    }

    #[inline]
    fn rmb_flying(&self) -> bool {
        matches!(self.active_drag, Some((_, DragAction::FlyLook)))
    }

    fn cursor_viewport_ndc(&self) -> (Option<[f32; 2]>, f32) {
        let aspect = self.viewport_size_px.0 / self.viewport_size_px.1.max(1.0);
        let ndc = match (self.last_cursor, self.viewport_rect_px) {
            (Some((cx, cy)), Some((vx, vy, vw, vh))) if vw > 2.0 && vh > 2.0 => {
                let nx = (((cx as f32) - vx) / vw) * 2.0 - 1.0;
                let ny = 1.0 - (((cy as f32) - vy) / vh) * 2.0;
                Some([nx.clamp(-1.0, 1.0), ny.clamp(-1.0, 1.0)])
            }
            _ => None,
        };
        (ndc, aspect)
    }

    fn step_camera(&mut self, dt: f32) {
        let egui_wants_kb = self.egui_ctx.egui_wants_keyboard_input();
        let flight_active = is_flight_nav_active(
            self.camera.mode(),
            self.rmb_flying(),
            self.viewport_active(),
            egui_wants_kb,
        );
        if flight_active {
            let mut input = FlyInput::default();
            if self.keys_held.contains(&KeyCode::KeyW) || self.keys_held.contains(&KeyCode::ArrowUp)
            {
                input.forward += 1.0;
            }
            if self.keys_held.contains(&KeyCode::KeyS)
                || self.keys_held.contains(&KeyCode::ArrowDown)
            {
                input.forward -= 1.0;
            }
            if self.keys_held.contains(&KeyCode::KeyD)
                || self.keys_held.contains(&KeyCode::ArrowRight)
            {
                input.right += 1.0;
            }
            if self.keys_held.contains(&KeyCode::KeyA)
                || self.keys_held.contains(&KeyCode::ArrowLeft)
            {
                input.right -= 1.0;
            }
            if self.keys_held.contains(&KeyCode::Space) {
                input.up += 1.0;
            }
            if self.keys_held.contains(&KeyCode::KeyC) {
                input.up -= 1.0;
            }
            if self.camera.mode() == NavMode::Spaceflight {
                if self.keys_held.contains(&KeyCode::KeyQ) {
                    input.roll -= 1.0;
                }
                if self.keys_held.contains(&KeyCode::KeyE) {
                    input.roll += 1.0;
                }
            } else {
                if self.keys_held.contains(&KeyCode::KeyE) {
                    input.up += 1.0;
                }
                if self.keys_held.contains(&KeyCode::KeyQ) {
                    input.up -= 1.0;
                }
            }
            input.fast = self.keys_held.contains(&KeyCode::ShiftLeft)
                || self.keys_held.contains(&KeyCode::ShiftRight);
            input.slow = self.ctrl_held();
            self.camera.set_fly_input(input);
        } else {
            self.camera.set_fly_input(FlyInput::default());
        }
        let _moved = self.camera.tick(dt);
    }

    fn redraw(&mut self) {
        if self.interop.is_device_lost() {
            self.status_msg = format!(
                "Vulkan device lost: {}",
                self.interop
                    .device_lost_message()
                    .unwrap_or_else(|| "unknown error".to_string())
            );
            return;
        }

        let now = Instant::now();
        let ui_dt = (now - self.last_ui_frame).as_secs_f32().clamp(1e-4, 0.25);
        self.last_ui_frame = now;
        self.ui_fps = self.ui_fps * 0.9 + (1.0 / ui_dt) * 0.1;

        self.step_camera(ui_dt);
        self.ensure_targets();

        while let Some(msg) = self.export_worker.poll_status() {
            self.status_msg = msg;
        }
        if self
            .recording
            .as_ref()
            .is_some_and(|rec| self.export_worker.take_video_failed(rec.gen_id))
        {
            self.recording = None;
        }

        // Drain render worker events, keeping the newest finished buffer of the active generation.
        let mut new_frame = None;
        while let Some(evt) = self.render_handle.try_recv() {
            match evt {
                WorkerEvent::Ready { ser_supported } => {
                    self.ser_supported = ser_supported;
                    self.status_msg = format!(
                        "OptiX 9 ready (SER: {}, DLSS SR: {}, DLSS RR: {})",
                        if ser_supported { "yes" } else { "no" },
                        if self.ai_caps.dlss_sr { "yes" } else { "no" },
                        if self.ai_caps.dlss_rr { "yes" } else { "no" },
                    );
                }
                WorkerEvent::Frame(rep) => {
                    if rep.gen_id != self.targets_gen {
                        // Drop stale frames emitted before the latest `SetTargets` handshake.
                        continue;
                    }
                    if let Some(prev) = self.front_buf_idx.replace(rep.buf_idx) {
                        self.wait_and_return_buffer(prev);
                    }
                    self.accum_count = rep.accum_count;
                    self.ser_active = rep.ser_active;
                    self.denoiser_temporal_active = rep.denoiser_temporal_active;
                    let fps = if rep.frame_ms > 1e-3 {
                        1000.0 / rep.frame_ms
                    } else {
                        0.0
                    };
                    self.rt_fps = if self.rt_fps > 0.0 {
                        self.rt_fps * 0.85 + fps * 0.15
                    } else {
                        fps
                    };
                    self.profiler.record_frame_engines(
                        rep.pass_ms.rt_cores_ms,
                        rep.pass_ms.tensor_cores_ms,
                        rep.pass_ms.bloom_ms,
                        rep.pass_ms.tonemap_ms,
                        rep.pass_ms.rt_cores_ms,
                        rep.pass_ms.tensor_cores_ms,
                        rep.pass_ms.cuda_compute_ms(),
                        fps,
                    );
                    new_frame = Some(rep);
                }
                WorkerEvent::Status(msg) => {
                    self.status_msg = msg;
                }
                WorkerEvent::Fatal(err) => {
                    self.status_msg = format!("FATAL: {err}");
                    eprintln!("nv-demo render worker fatal: {err}");
                }
            }
        }

        if now.duration_since(self.last_telemetry_at) >= Duration::from_millis(250) {
            self.last_telemetry_at = now;
            self.profiler
                .update_telemetry(self.nvml_dev.as_ref(), &mut self.gpu_telemetry);
        }

        // Advance sinusoidal attribute animator and evaluate effective per-frame settings
        // without mutating the user's editable base `self.settings`.
        self.animator.tick(ui_dt);
        let effective_settings = self.animator.apply(&self.settings);

        // Push latest camera/settings to worker.
        self.render_handle.update_state(RenderState {
            settings: effective_settings,
            camera: self.camera.frame(),
        });

        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return;
        }
        self.reconfigure_surface_if_needed(size.width, size.height);

        let mut encoder =
            self.interop
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("nv-demo-frame"),
                });
        let mut has_gpu_work = false;

        // Copy newly rendered CUDA shared buffer into wgpu display / DLSS textures.
        if let Some(rep) = new_frame
            && rep.gen_id == self.targets_gen
            && rep.width == self.targets.width
            && rep.height == self.targets.height
        {
            let b = rep.buf_idx;
            let hdr_on = self.settings.hdr_display && self.hdr_supported;
            #[cfg(feature = "ngx")]
            let record_sdr = self
                .recording
                .as_ref()
                .is_some_and(|r| r.profile == VideoProfile::SdrH264);
            #[cfg(feature = "ngx")]
            let record_hdr_pq = self
                .recording
                .as_ref()
                .is_some_and(|r| r.profile == VideoProfile::Hdr10Pq);

            #[cfg(feature = "ngx")]
            let mut used_dlss = false;
            #[cfg(not(feature = "ngx"))]
            let used_dlss = false;

            #[cfg(feature = "ngx")]
            if self.settings.aov_mode == 0
                && self.settings.ai_mode == AiMode::DlssRr
                && let (Some(rr), Some(c), Some(d), Some(s), Some(n)) = (
                    self.dlss_rr.as_mut(),
                    self.targets.rr_color.as_ref(),
                    self.targets.rr_diffuse.as_ref(),
                    self.targets.rr_specular.as_ref(),
                    self.targets.rr_normal.as_ref(),
                )
            {
                let _nvtx = crate::nvtx::NvtxRange::new(c"DLSS-RR", crate::nvtx::COLOR_DLSS);
                copy_buf_to_tex(
                    &mut encoder,
                    &c[b],
                    rr.color_in.wgpu_texture(),
                    rep.width,
                    rep.height,
                    8,
                );
                copy_buf_to_tex(
                    &mut encoder,
                    &self.targets.depth[b],
                    rr.depth_in.wgpu_texture(),
                    rep.width,
                    rep.height,
                    4,
                );
                copy_buf_to_tex(
                    &mut encoder,
                    &self.targets.motion[b],
                    rr.motion_in.wgpu_texture(),
                    rep.width,
                    rep.height,
                    8,
                );
                copy_buf_to_tex(
                    &mut encoder,
                    &d[b],
                    rr.diffuse_in.wgpu_texture(),
                    rep.width,
                    rep.height,
                    8,
                );
                copy_buf_to_tex(
                    &mut encoder,
                    &s[b],
                    rr.specular_in.wgpu_texture(),
                    rep.width,
                    rep.height,
                    8,
                );
                copy_buf_to_tex(
                    &mut encoder,
                    &n[b],
                    rr.normals_in.wgpu_texture(),
                    rep.width,
                    rep.height,
                    8,
                );
                let sub = self.interop.queue().submit(Some(encoder.finish()));
                encoder =
                    self.interop
                        .device()
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("nv-demo-post-dlss-rr"),
                        });
                if let Err(e) =
                    self.interop
                        .wait_submission(Some(sub), GPU_WAIT_TIMEOUT, "DLSS-RR upload")
                {
                    self.status_msg = format!("DLSS-RR upload sync failed ({e}); using OptiX");
                    if !self.interop.is_device_lost() {
                        self.settings.ai_mode = AiMode::Optix;
                    }
                } else {
                    let render_aspect = rep.width as f32 / rep.height.max(1) as f32;
                    let (w2v, v2c) = rep.camera.dlss_rr_matrices(render_aspect);
                    if let Err(e) = rr.evaluate(&self.interop, rep.jitter, w2v, v2c) {
                        self.status_msg = format!("DLSS-RR eval failed ({e}); using OptiX");
                        if !self.interop.is_device_lost() {
                            self.settings.ai_mode = AiMode::Optix;
                        }
                    } else {
                        let (run_ldr, run_hdr) =
                            dlss_rr_tonemap_targets(hdr_on, record_sdr, record_hdr_pq);
                        if run_ldr {
                            self.hdr_tonemap.dispatch(
                                self.interop.queue(),
                                &mut encoder,
                                &rr.ldr_bg,
                                effective_settings.exposure,
                                (rr.out_w, rr.out_h),
                                false,
                            );
                        }
                        if run_hdr {
                            self.hdr_tonemap.dispatch(
                                self.interop.queue(),
                                &mut encoder,
                                &rr.hdr_bg,
                                effective_settings.exposure,
                                (rr.out_w, rr.out_h),
                                true,
                            );
                        }
                        has_gpu_work = true;
                        let (key, view) = if hdr_on {
                            (
                                BoundViewportTex::DlssRrHdr(self.dlss_rr_gen),
                                &rr.display_hdr_view,
                            )
                        } else {
                            (
                                BoundViewportTex::DlssRrLdr(self.dlss_rr_gen),
                                &rr.display_ldr_view,
                            )
                        };
                        let hdr_egui = self
                            .egui_renderer_hdr
                            .as_mut()
                            .zip(self.viewport_tex_id_hdr);
                        bind_egui_viewport_tex(
                            self.interop.device(),
                            &mut self.egui_renderer,
                            self.viewport_tex_id,
                            hdr_egui,
                            &mut self.bound_viewport_tex,
                            key,
                            view,
                        );
                        used_dlss = true;
                    }
                }
            } else if self.settings.aov_mode == 0
                && self.settings.ai_mode == AiMode::DlssSr
                && let Some(ref mut sr) = self.dlss_sr
            {
                let _nvtx = crate::nvtx::NvtxRange::new(c"DLSS-SR", crate::nvtx::COLOR_DLSS);
                copy_buf_to_tex(
                    &mut encoder,
                    &self.targets.rgba[b],
                    sr.color_in.wgpu_texture(),
                    rep.width,
                    rep.height,
                    4,
                );
                copy_buf_to_tex(
                    &mut encoder,
                    &self.targets.depth[b],
                    sr.depth_in.wgpu_texture(),
                    rep.width,
                    rep.height,
                    4,
                );
                copy_buf_to_tex(
                    &mut encoder,
                    &self.targets.motion[b],
                    sr.motion_in.wgpu_texture(),
                    rep.width,
                    rep.height,
                    8,
                );
                let sub = self.interop.queue().submit(Some(encoder.finish()));
                encoder =
                    self.interop
                        .device()
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("nv-demo-post-dlss-sr"),
                        });
                if let Err(e) =
                    self.interop
                        .wait_submission(Some(sub), GPU_WAIT_TIMEOUT, "DLSS-SR upload")
                {
                    self.status_msg = format!("DLSS-SR upload sync failed ({e}); using OptiX");
                    if !self.interop.is_device_lost() {
                        self.settings.ai_mode = AiMode::Optix;
                    }
                } else if let Err(e) =
                    sr.evaluate(&self.interop, rep.jitter, effective_settings.dlss_sharpness)
                {
                    self.status_msg = format!("DLSS-SR eval failed ({e}); using OptiX");
                    if !self.interop.is_device_lost() {
                        self.settings.ai_mode = AiMode::Optix;
                    }
                } else {
                    let hdr_egui = self
                        .egui_renderer_hdr
                        .as_mut()
                        .zip(self.viewport_tex_id_hdr);
                    bind_egui_viewport_tex(
                        self.interop.device(),
                        &mut self.egui_renderer,
                        self.viewport_tex_id,
                        hdr_egui,
                        &mut self.bound_viewport_tex,
                        BoundViewportTex::DlssSr(self.dlss_sr_gen),
                        &sr.output_view,
                    );
                    used_dlss = true;
                }
            }

            if !used_dlss && !self.interop.is_device_lost() {
                if hdr_on
                    && let (Some(hdr_bufs), Some(hdr_tex), Some(hdr_view)) = (
                        &self.targets.hdr,
                        &self.targets.display_hdr,
                        &self.targets.display_hdr_view,
                    )
                {
                    copy_buf_to_tex(
                        &mut encoder,
                        &hdr_bufs[b],
                        hdr_tex,
                        rep.width,
                        rep.height,
                        8,
                    );
                    has_gpu_work = true;
                    let hdr_egui = self
                        .egui_renderer_hdr
                        .as_mut()
                        .zip(self.viewport_tex_id_hdr);
                    bind_egui_viewport_tex(
                        self.interop.device(),
                        &mut self.egui_renderer,
                        self.viewport_tex_id,
                        hdr_egui,
                        &mut self.bound_viewport_tex,
                        BoundViewportTex::TargetsHdr(self.targets_gen),
                        hdr_view,
                    );
                } else {
                    copy_buf_to_tex(
                        &mut encoder,
                        &self.targets.rgba[b],
                        &self.targets.display_ldr,
                        rep.width,
                        rep.height,
                        4,
                    );
                    has_gpu_work = true;
                    let hdr_egui = self
                        .egui_renderer_hdr
                        .as_mut()
                        .zip(self.viewport_tex_id_hdr);
                    bind_egui_viewport_tex(
                        self.interop.device(),
                        &mut self.egui_renderer,
                        self.viewport_tex_id,
                        hdr_egui,
                        &mut self.bound_viewport_tex,
                        BoundViewportTex::TargetsLdr(self.targets_gen),
                        &self.targets.display_ldr_view,
                    );
                }
            }
        }

        if self.interop.is_device_lost() {
            return;
        }

        // Run egui frame
        let raw_input = self.egui_winit.take_egui_input(&self.window);
        let mut actions = UiActions::default();
        let mut vp_hovered = false;
        let mut vp_size = self.viewport_size_px;
        let mut vp_rect_px = self.viewport_rect_px;
        let rec_active = self.recording.is_some();
        let rec_frames = self.export_worker.recorded_frames();
        let tel = UiTelemetry {
            ui_fps: self.ui_fps,
            rt_fps: self.rt_fps,
            accum_count: self.accum_count,
            render_w: self.targets.width,
            render_h: self.targets.height,
            ser_supported: self.ser_supported,
            ser_active: self.ser_active,
            denoiser_temporal_active: self.denoiser_temporal_active,
            hdr_supported: self.hdr_supported,
            ai_caps: self.ai_caps,
            recording: rec_active,
            record_frames: rec_frames,
            status: &self.status_msg,
            gpu: &self.gpu_telemetry,
            timings: &self.profiler.timings,
        };
        let hdr_active = self.surface_config.format == wgpu::TextureFormat::Rgba16Float;
        let tex_id = if hdr_active {
            self.viewport_tex_id_hdr.unwrap_or(self.viewport_tex_id)
        } else {
            self.viewport_tex_id
        };
        let ppp = self.window.scale_factor() as f32;
        let prev_vp_size = self.viewport_size_px;
        let mut theme_changed = false;
        let full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            let mut bundle = StudioUiCtx {
                base_settings: &mut self.settings,
                live_settings: &effective_settings,
                animator: &mut self.animator,
                attr_state: &mut self.attr_state,
                toolbar_state: &mut self.toolbar_state,
                camera: &mut self.camera,
                theme: &mut self.theme,
                viewport_tex_id: tex_id,
                pixels_per_point: ppp,
                telemetry: &tel,
            };
            let out = draw_studio_ui(
                ui,
                &mut self.dock_state,
                &self.dock_style,
                &mut bundle,
                prev_vp_size,
            );
            actions.merge(out.actions);
            vp_hovered = out.viewport_hovered;
            vp_size = out.viewport_size_px;
            vp_rect_px = out.viewport_rect_px;
            theme_changed = out.theme_changed;
        });
        if theme_changed {
            self.dock_style = self.theme.apply(&self.egui_ctx);
        }
        self.viewport_hovered = vp_hovered;
        self.viewport_size_px = vp_size;
        self.viewport_rect_px = vp_rect_px;
        self.egui_winit
            .handle_platform_output(&self.window, full_output.platform_output);

        let mut reconfigure_after_present = false;
        let surface_tex = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => {
                if t.texture.width() == self.surface_config.width
                    && t.texture.height() == self.surface_config.height
                    && t.texture.format() == self.surface_config.format
                {
                    t
                } else {
                    drop(t);
                    if has_gpu_work {
                        let sub = self.interop.queue().submit(Some(encoder.finish()));
                        if let Some(idx) = self.front_buf_idx {
                            self.buf_vulkan_sub[idx] = Some(sub);
                        }
                    }
                    self.surface
                        .configure(self.interop.device(), &self.surface_config);
                    return;
                }
            }
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                if t.texture.width() == self.surface_config.width
                    && t.texture.height() == self.surface_config.height
                    && t.texture.format() == self.surface_config.format
                {
                    reconfigure_after_present = true;
                    t
                } else {
                    drop(t);
                    if has_gpu_work {
                        let sub = self.interop.queue().submit(Some(encoder.finish()));
                        if let Some(idx) = self.front_buf_idx {
                            self.buf_vulkan_sub[idx] = Some(sub);
                        }
                    }
                    self.surface
                        .configure(self.interop.device(), &self.surface_config);
                    return;
                }
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                if has_gpu_work {
                    let sub = self.interop.queue().submit(Some(encoder.finish()));
                    if let Some(idx) = self.front_buf_idx {
                        self.buf_vulkan_sub[idx] = Some(sub);
                    }
                }
                self.surface
                    .configure(self.interop.device(), &self.surface_config);
                return;
            }
            wgpu::CurrentSurfaceTexture::Timeout
            | wgpu::CurrentSurfaceTexture::Occluded
            | wgpu::CurrentSurfaceTexture::Validation => {
                if has_gpu_work {
                    let sub = self.interop.queue().submit(Some(encoder.finish()));
                    if let Some(idx) = self.front_buf_idx {
                        self.buf_vulkan_sub[idx] = Some(sub);
                    }
                }
                return;
            }
        };
        let surface_view = surface_tex
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let tris = self
            .egui_ctx
            .tessellate(full_output.shapes, full_output.pixels_per_point);
        let screen_desc = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.surface_config.width, self.surface_config.height],
            pixels_per_point: full_output.pixels_per_point,
        };
        for (id, deltas) in &full_output.textures_delta.set {
            for delta in deltas {
                self.egui_renderer.update_texture(
                    self.interop.device(),
                    self.interop.queue(),
                    *id,
                    delta,
                );
                if let Some(ref mut hdr_r) = self.egui_renderer_hdr {
                    hdr_r.update_texture(self.interop.device(), self.interop.queue(), *id, delta);
                }
            }
        }
        let active_egui = if hdr_active {
            self.egui_renderer_hdr
                .as_mut()
                .unwrap_or(&mut self.egui_renderer)
        } else {
            &mut self.egui_renderer
        };
        active_egui.update_buffers(
            self.interop.device(),
            self.interop.queue(),
            &mut encoder,
            &tris,
            &screen_desc,
        );
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("nv-demo-egui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &surface_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let mut pass = pass.forget_lifetime();
            active_egui.render(&mut pass, &tris, &screen_desc);
        }
        for id in &full_output.textures_delta.free {
            self.egui_renderer.free_texture(id);
            if let Some(ref mut hdr_r) = self.egui_renderer_hdr {
                hdr_r.free_texture(id);
            }
        }

        let frame_sub = self.interop.queue().submit(Some(encoder.finish()));
        if let Some(idx) = self.front_buf_idx {
            self.buf_vulkan_sub[idx] = Some(frame_sub);
        }
        self.interop.queue().present(surface_tex);
        if reconfigure_after_present {
            self.surface
                .configure(self.interop.device(), &self.surface_config);
        }

        // Feed NVENC MP4 recorder on each newly arrived frame.
        if let Some(rep) = new_frame
            && let Some(mut rec) = self.recording.take()
        {
            let prefer_hdr = rec.profile == VideoProfile::Hdr10Pq;
            let (ptr_res, stop_reason) =
                if let Some(src_ptr) = self.direct_record_ptr(rep.buf_idx, &rec) {
                    (Ok((src_ptr, self.targets.width, rec.fmt)), None)
                } else {
                    let (tw, th) = self.active_viewport_dims();
                    if align_even_dims(tw, th) != Some((rec.width, rec.height)) {
                        (
                            Err(String::new()),
                            Some("Recording stopped (viewport resized)".to_string()),
                        )
                    } else {
                        (
                            self.copy_active_viewport_to_cuda(prefer_hdr)
                                .map(|(ptr, pitch, fmt, _, _)| (ptr, pitch, fmt)),
                            None,
                        )
                    }
                };
            if let Some(reason) = stop_reason {
                self.export_worker.finish_video(rec.gen_id);
                self.status_msg = reason;
            } else {
                match ptr_res {
                    Ok((ptr, pitch_px, fmt)) if fmt == rec.fmt => {
                        let t_now = Instant::now();
                        let dur = rec
                            .last_frame_at
                            .map_or(1.0 / f64::from(self.settings.video_fps.max(1)), |prev| {
                                (t_now - prev).as_secs_f64().clamp(1.0 / 240.0, 0.5)
                            });
                        match self
                            .export_worker
                            .push_video_frame(ptr, rec.height, pitch_px, fmt, dur, rec.gen_id)
                        {
                            Ok(accepted) => {
                                if accepted {
                                    rec.last_frame_at = Some(t_now);
                                }
                                self.recording = Some(rec);
                            }
                            Err(e) => {
                                self.export_worker.finish_video(rec.gen_id);
                                self.status_msg = format!("MP4 frame failed: {e}");
                            }
                        }
                    }
                    Ok(_) => {
                        self.export_worker.finish_video(rec.gen_id);
                        self.status_msg = "Recording stopped (format changed)".to_string();
                    }
                    Err(e) => {
                        self.export_worker.finish_video(rec.gen_id);
                        self.status_msg = format!("MP4 capture failed: {e}");
                    }
                }
            }
        }

        self.handle_actions(actions);
    }

    fn direct_record_ptr(&self, buf_idx: usize, rec: &ActiveRecording) -> Option<u64> {
        if self.settings.dlss_active() {
            return None;
        }
        if align_even_dims(self.targets.width, self.targets.height) != Some((rec.width, rec.height))
        {
            return None;
        }
        match rec.profile {
            VideoProfile::SdrH264 => Some(self.targets.rgba[buf_idx].cu_deviceptr()),
            VideoProfile::Hdr10Pq => self.targets.hdr.as_ref().map(|h| h[buf_idx].cu_deviceptr()),
        }
    }
}

impl Drop for DemoApp {
    fn drop(&mut self) {
        if let Some(rec) = self.recording.take() {
            self.export_worker.finish_video(rec.gen_id);
        }
        if let Some(idx) = self.front_buf_idx.take() {
            self.wait_and_return_buffer(idx);
        }
        // Stop background CUDA/OptiX & NVENC workers before draining Vulkan and freeing targets.
        self.render_handle.shutdown();
        self.export_worker.shutdown();
        if !std::thread::panicking()
            && !self.interop.is_device_lost()
            && let Err(e) =
                self.interop
                    .wait_submission(None, GPU_WAIT_TIMEOUT, "DemoApp::drop Vulkan drain")
        {
            eprintln!("nv-demo: DemoApp::drop Vulkan drain warning: {e}");
        }
    }
}

// --- Persisted window geometry (size, outer position, maximized state) ---

const MIN_WINDOW_W: u32 = 640;
const MIN_WINDOW_H: u32 = 400;
const MAX_WINDOW_DIM: u32 = 16_384;
const WINDOW_GEOM_SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowGeometry {
    x: Option<i32>,
    y: Option<i32>,
    width: u32,
    height: u32,
    maximized: bool,
}

impl WindowGeometry {
    fn config_path() -> PathBuf {
        app_cache_dir("nv-demo", "window.cfg")
    }

    fn parse(text: &str) -> Option<Self> {
        let mut x = None;
        let mut y = None;
        let mut width = None;
        let mut height = None;
        let mut maximized = false;
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "x" => x = v.parse::<i32>().ok(),
                "y" => y = v.parse::<i32>().ok(),
                "width" => width = v.parse::<u32>().ok(),
                "height" => height = v.parse::<u32>().ok(),
                "maximized" => maximized = v == "1" || v.eq_ignore_ascii_case("true"),
                _ => {}
            }
        }
        let w = width?.clamp(MIN_WINDOW_W, MAX_WINDOW_DIM);
        let h = height?.clamp(MIN_WINDOW_H, MAX_WINDOW_DIM);
        Some(Self {
            x,
            y,
            width: w,
            height: h,
            maximized,
        })
    }

    fn to_config_string(self) -> String {
        let mut out = String::with_capacity(96);
        if let (Some(x), Some(y)) = (self.x, self.y) {
            out.push_str(&format!("x={x}\ny={y}\n"));
        }
        out.push_str(&format!(
            "width={}\nheight={}\nmaximized={}\n",
            self.width.clamp(MIN_WINDOW_W, MAX_WINDOW_DIM),
            self.height.clamp(MIN_WINDOW_H, MAX_WINDOW_DIM),
            u8::from(self.maximized),
        ));
        out
    }

    fn load() -> Option<Self> {
        let text = std::fs::read_to_string(Self::config_path()).ok()?;
        Self::parse(&text)
    }

    fn save(self) {
        let path = Self::config_path();
        if let Err(err) = write_bytes_atomic(&path, self.to_config_string().as_bytes(), "cfg.tmp") {
            eprintln!(
                "nv-demo: failed to save window geometry '{}': {err}",
                path.display()
            );
        }
    }

    /// Returns `true` when the saved top title-bar strip intersects at least one attached monitor
    /// by `>= 64 x 16` physical pixels, preventing off-screen restoration after monitor changes.
    fn is_position_visible(x: i32, y: i32, width: u32, monitors: &[(i32, i32, u32, u32)]) -> bool {
        if monitors.is_empty() {
            return true;
        }
        let wx0 = i64::from(x);
        let wy0 = i64::from(y);
        let wx1 = wx0 + i64::from(width.max(MIN_WINDOW_W));
        let wy1 = wy0 + 48;
        monitors.iter().any(|&(mx, my, mw, mh)| {
            let mx0 = i64::from(mx);
            let my0 = i64::from(my);
            let mx1 = mx0 + i64::from(mw);
            let my1 = my0 + i64::from(mh);
            let ox = wx1.min(mx1) - wx0.max(mx0);
            let oy = wy1.min(my1) - wy0.max(my0);
            ox >= 64 && oy >= 16
        })
    }
}

// --- winit ApplicationHandler ---

struct AppHost {
    app: Option<DemoApp>,
    window_geom: Option<WindowGeometry>,
    window_geom_dirty_at: Option<Instant>,
}

impl AppHost {
    fn capture_window_geometry(&mut self, mark_dirty: bool) {
        let Some(ref app) = self.app else {
            return;
        };
        if app.window.is_minimized() == Some(true) {
            return;
        }
        let maximized = app.window.is_maximized();
        let sz = app.window.inner_size();
        if sz.width == 0 || sz.height == 0 {
            return;
        }
        let mut geom = self.window_geom.unwrap_or(WindowGeometry {
            x: None,
            y: None,
            width: sz.width.clamp(MIN_WINDOW_W, MAX_WINDOW_DIM),
            height: sz.height.clamp(MIN_WINDOW_H, MAX_WINDOW_DIM),
            maximized,
        });
        geom.maximized = maximized;
        if !maximized {
            geom.width = sz.width.clamp(MIN_WINDOW_W, MAX_WINDOW_DIM);
            geom.height = sz.height.clamp(MIN_WINDOW_H, MAX_WINDOW_DIM);
            if let Ok(pos) = app.window.outer_position()
                && pos.x > -16_000
                && pos.y > -16_000
            {
                geom.x = Some(pos.x);
                geom.y = Some(pos.y);
            }
        }
        if self.window_geom != Some(geom) {
            self.window_geom = Some(geom);
            if mark_dirty {
                self.window_geom_dirty_at = Some(Instant::now());
            }
        }
    }

    fn flush_window_geometry(&mut self) {
        self.capture_window_geometry(false);
        self.window_geom_dirty_at = None;
        if let Some(geom) = self.window_geom {
            geom.save();
        }
    }
}

impl Drop for AppHost {
    fn drop(&mut self) {
        if self.window_geom_dirty_at.is_some() {
            self.flush_window_geometry();
        }
    }
}

impl ApplicationHandler for AppHost {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.app.is_some() {
            return;
        }
        let saved = WindowGeometry::load();
        let mut attrs = WindowAttributes::default()
            .with_title("nv-demo — Open-Source OptiX 9 RTX Showcase")
            .with_min_inner_size(LogicalSize::new(MIN_WINDOW_W as f64, MIN_WINDOW_H as f64));
        if let Some(geom) = saved {
            attrs = attrs
                .with_inner_size(PhysicalSize::new(geom.width, geom.height))
                .with_maximized(geom.maximized);
            if let (Some(x), Some(y)) = (geom.x, geom.y) {
                let monitors: Vec<(i32, i32, u32, u32)> = event_loop
                    .available_monitors()
                    .map(|m| {
                        let p = m.position();
                        let s = m.size();
                        (p.x, p.y, s.width, s.height)
                    })
                    .collect();
                if WindowGeometry::is_position_visible(x, y, geom.width, &monitors) {
                    attrs = attrs.with_position(PhysicalPosition::new(x, y));
                }
            }
            self.window_geom = Some(geom);
        } else {
            attrs = attrs.with_inner_size(LogicalSize::new(1440.0, 860.0));
        }
        match event_loop.create_window(attrs) {
            Ok(win) => match DemoApp::new(Arc::new(win)) {
                Ok(app) => {
                    self.app = Some(app);
                    self.capture_window_geometry(false);
                }
                Err(e) => {
                    eprintln!("nv-demo startup error: {e}");
                    event_loop.exit();
                }
            },
            Err(e) => {
                eprintln!("nv-demo window creation error: {e}");
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if matches!(event, WindowEvent::CloseRequested) {
            self.flush_window_geometry();
            drop(self.app.take());
            event_loop.exit();
            return;
        }
        let Some(app) = self.app.as_mut() else {
            return;
        };

        // Prevent viewport `Space` (flight ascend or Play/Pause) from re-activating a focused
        // `egui` button; when typing in a text/numeric field, `egui_wants_keyboard_input()` is
        // true so `Space` passes through normally.
        let suppress_egui_space = matches!(
            &event,
            WindowEvent::KeyboardInput { event: key_evt, .. }
                if key_evt.state == ElementState::Pressed
                    && key_evt.physical_key == PhysicalKey::Code(KeyCode::Space)
                    && !app.egui_ctx.egui_wants_keyboard_input()
        );
        if !suppress_egui_space {
            let resp = app.egui_winit.on_window_event(&app.window, &event);
            if resp.repaint {
                app.window.request_redraw();
            }
        }

        let mut track_geom = false;
        match event {
            WindowEvent::Resized(sz) => {
                if sz.width > 0 && sz.height > 0 {
                    app.reconfigure_surface_if_needed(sz.width, sz.height);
                    track_geom = true;
                }
            }
            WindowEvent::Moved(_) => {
                track_geom = true;
            }
            WindowEvent::Focused(false) => {
                app.keys_held.clear();
                app.active_drag = None;
                app.last_cursor = None;
                app.camera.release_inputs();
            }
            WindowEvent::KeyboardInput { event: key_evt, .. } => {
                if let PhysicalKey::Code(code) = key_evt.physical_key {
                    match key_evt.state {
                        ElementState::Pressed => {
                            app.keys_held.insert(code);
                            let egui_wants_kb = app.egui_ctx.egui_wants_keyboard_input();
                            if !key_evt.repeat && !egui_wants_kb {
                                let mods_clear = !app.ctrl_held() && !app.alt_held();
                                let mut act = UiActions::default();
                                match code {
                                    KeyCode::Space => {
                                        if should_space_toggle_playback(
                                            app.camera.mode(),
                                            app.rmb_flying(),
                                            app.viewport_active(),
                                            egui_wants_kb,
                                        ) {
                                            app.animator.toggle_play(&mut app.settings);
                                        }
                                    }
                                    KeyCode::F5 => act.reload_shader = true,
                                    KeyCode::KeyF | KeyCode::Home | KeyCode::KeyR if mods_clear => {
                                        act.reset_camera = true;
                                    }
                                    KeyCode::KeyP if mods_clear => act.save_png = true,
                                    KeyCode::KeyJ if mods_clear => act.save_jpeg = true,
                                    KeyCode::KeyV if mods_clear => act.toggle_record = true,
                                    _ => {}
                                }
                                app.handle_actions(act);
                            }
                        }
                        ElementState::Released => {
                            app.keys_held.remove(&code);
                        }
                    }
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let ptr_btn = match button {
                    MouseButton::Left => Some(PointerButton::Left),
                    MouseButton::Middle => Some(PointerButton::Middle),
                    MouseButton::Right => Some(PointerButton::Right),
                    _ => None,
                };
                if let Some(btn) = ptr_btn {
                    match state {
                        ElementState::Pressed => {
                            if app.viewport_hovered
                                && let Some(action) = app.camera.resolve_drag(btn, app.alt_held())
                            {
                                app.active_drag = Some((btn, action));
                                if action == DragAction::FlyLook
                                    && app.camera.mode() == NavMode::Orbit
                                {
                                    app.camera.set_hold_fly(true);
                                }
                            }
                        }
                        ElementState::Released => {
                            if app.active_drag.is_some_and(|(b, _)| b == btn) {
                                app.active_drag = None;
                                app.camera.set_hold_fly(false);
                            }
                        }
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let cur = (position.x, position.y);
                if let Some((px, py)) = app.last_cursor {
                    let dx = (cur.0 - px) as f32;
                    let dy = (cur.1 - py) as f32;
                    match app.active_drag.map(|(_, a)| a) {
                        Some(DragAction::Orbit) => app.camera.orbit(dx, dy),
                        Some(DragAction::Pan) => app.camera.pan(dx, dy, app.viewport_size_px.1),
                        Some(DragAction::Dolly) => app.camera.dolly_drag(dx, dy),
                        Some(DragAction::FlyLook) => app.camera.look_free(dx, dy),
                        None => {}
                    }
                }
                app.last_cursor = Some(cur);
            }
            WindowEvent::MouseWheel { delta, .. } if app.viewport_hovered => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y as f32) / 36.0,
                };
                if app.rmb_flying() || app.camera.mode().is_fly() {
                    app.camera.adjust_speed(lines);
                } else {
                    let (cursor_ndc, aspect) = app.cursor_viewport_ndc();
                    app.camera.dolly_at(lines, cursor_ndc, aspect);
                }
            }
            WindowEvent::RedrawRequested => {
                app.redraw();
            }
            _ => {}
        }
        if track_geom {
            self.capture_window_geometry(true);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(dirty_at) = self.window_geom_dirty_at
            && dirty_at.elapsed() >= WINDOW_GEOM_SAVE_DEBOUNCE
        {
            self.flush_window_geometry();
        }
        if let Some(ref app) = self.app {
            app.window.request_redraw();
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + UI_FRAME_BUDGET));
    }
}

fn pollster_block<F: std::future::Future>(fut: F) -> F::Output {
    use std::pin::pin;
    use std::task::{Context, Poll, Wake, Waker};
    struct ThreadWake(std::thread::Thread);
    impl Wake for ThreadWake {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(ThreadWake(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(fut);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(v) => return v,
            Poll::Pending => thread::park(),
        }
    }
}

fn main() {
    nvtx::name_current_thread(c"Main UI Thread");
    let event_loop = match EventLoop::new() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("nv-demo failed to create winit EventLoop: {e}");
            std::process::exit(1);
        }
    };
    let mut host = AppHost {
        app: None,
        window_geom: None,
        window_geom_dirty_at: None,
    };
    if let Err(e) = event_loop.run_app(&mut host) {
        eprintln!("nv-demo event loop error: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_file_path_is_unique_across_rapid_calls() {
        let a = output_file_path("png");
        let b = output_file_path("png");
        assert_ne!(a, b);
        assert_eq!(a.extension().and_then(|e| e.to_str()), Some("png"));
        assert_eq!(b.extension().and_then(|e| e.to_str()), Some("png"));
    }

    #[test]
    fn dlss_rr_tonemap_targets_dispatches_hdr_for_pq10_on_sdr_display() {
        assert_eq!(dlss_rr_tonemap_targets(false, false, false), (true, false));
        assert_eq!(dlss_rr_tonemap_targets(false, true, false), (true, false));
        assert_eq!(dlss_rr_tonemap_targets(false, false, true), (true, true));
        assert_eq!(dlss_rr_tonemap_targets(true, false, false), (false, true));
        assert_eq!(dlss_rr_tonemap_targets(true, false, true), (false, true));
        assert_eq!(dlss_rr_tonemap_targets(true, true, false), (true, true));
    }

    #[test]
    fn pq10_recording_rejects_dlss_sr_beauty_only() {
        assert!(!can_start_pq10_recording(AiMode::DlssSr, 0));
        assert!(can_start_pq10_recording(AiMode::DlssSr, 1));
        assert!(can_start_pq10_recording(AiMode::DlssRr, 0));
        assert!(can_start_pq10_recording(AiMode::Optix, 0));
        assert!(can_start_pq10_recording(AiMode::Off, 0));
    }

    #[test]
    fn return_buffer_gate_blocks_on_device_lost_or_wait_failure() {
        assert!(should_return_buffer_after_wait(false, true));
        assert!(!should_return_buffer_after_wait(true, true));
        assert!(!should_return_buffer_after_wait(false, false));
        assert!(!should_return_buffer_after_wait(true, false));
    }

    #[test]
    fn window_geometry_roundtrip_clamping_and_monitor_visibility() {
        let g = WindowGeometry {
            x: Some(-1200),
            y: Some(40),
            width: 1920,
            height: 1080,
            maximized: true,
        };
        let parsed = WindowGeometry::parse(&g.to_config_string()).expect("parse saved geometry");
        assert_eq!(parsed, g);

        // Tiny dimensions clamp safely to minimums; missing dimensions fail cleanly.
        let clamped =
            WindowGeometry::parse("width=100\nheight=50\nmaximized=0\n").expect("clamped parse");
        assert_eq!(clamped.width, MIN_WINDOW_W);
        assert_eq!(clamped.height, MIN_WINDOW_H);
        assert_eq!(clamped.x, None);
        assert!(WindowGeometry::parse("x=10\ny=20\n").is_none());

        // Visibility check keeps on-screen windows (including negative-X left monitor) and rejects
        // unplugged off-screen positions.
        let monitors = [(-1920, 0, 1920, 1080), (0, 0, 2560, 1440)];
        assert!(WindowGeometry::is_position_visible(
            100, 100, 1440, &monitors
        ));
        assert!(WindowGeometry::is_position_visible(
            -1800, 50, 1440, &monitors
        ));
        assert!(!WindowGeometry::is_position_visible(
            4000, 100, 1440, &monitors
        ));
        assert!(!WindowGeometry::is_position_visible(
            -32000, -32000, 1440, &monitors
        ));
    }
}
