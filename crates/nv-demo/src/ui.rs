//! Compact `egui` control panel, top toolbar, and hardware telemetry HUD for `nv-demo`.
//!
//! **What.** Renders a clean pure-`egui` side panel (Hero SDF Fractal controls & TRS, Stage & OMM
//! Halo benchmark toggle, OptiX 9 SER / AI Denoiser / NGX DLSS SR & RR, Sky & cuFFT Bloom,
//! Capture & NVRTC Hot-Reload, and NVML / CUPTI / RT-Tensor-CUDA pass telemetry + sparklines) and
//! a minimal top status bar.
//! **Why.** Showcases every NVIDIA crate in `nv-rs` with zero private UI crate dependencies
//! (no `egui_dock`, `egui-phosphor`, or `sl-*`).
//! **How.** Draws directly with `egui` widgets and `egui::Painter` polylines over
//! [`crate::profiler::FrameTimings`] and [`crate::profiler::GpuTelemetry`].
//! **Uses.** `egui`, `crate::camera`, `crate::profiler`, `crate::renderer`.
//! **Used by.** `main.rs`.

use crate::camera::OrbitFlyCamera;
use crate::profiler::{FrameTimings, GpuTelemetry, RingBuffer};
use crate::renderer::{
    AOV_LABELS, AiCapabilities, AiMode, DLSS_QUALITY_MODES, DemoSettings, FRACTAL_LABELS,
    MAX_SATELLITES, OMM_LABELS, SKY_LABELS, dlss_quality_index,
};

/// One-shot user actions triggered by buttons in the toolbar or side panel.
#[derive(Clone, Copy, Debug, Default)]
pub struct UiActions {
    /// Recompile `shaders/raytracer.cu` from disk via NVRTC (`F5`).
    pub reload_shader: bool,
    /// Reset camera to default hero framing (`R`).
    pub reset_camera: bool,
    /// Save viewport still as PNG (`P`).
    pub save_png: bool,
    /// Save viewport still via GPU `nvjpeg` (`J`).
    pub save_jpeg: bool,
    /// Start or stop hardware NVENC MP4 recording (`V`).
    pub toggle_record: bool,
}

impl UiActions {
    /// Merges two action structs with logical OR.
    pub fn merge(&mut self, other: Self) {
        self.reload_shader |= other.reload_shader;
        self.reset_camera |= other.reset_camera;
        self.save_png |= other.save_png;
        self.save_jpeg |= other.save_jpeg;
        self.toggle_record |= other.toggle_record;
    }
}

/// Read-only live render & hardware telemetry snapshot displayed by [`draw_top_bar`] and
/// [`draw_side_panel`].
pub struct UiTelemetry<'a> {
    /// 60 Hz UI loop frames per second.
    pub ui_fps: f32,
    /// OptiX render worker frames per second.
    pub rt_fps: f32,
    /// Progressive accumulation sample count.
    pub accum_count: u32,
    /// Internal ray-traced render width in pixels.
    pub render_w: u32,
    /// Internal ray-traced render height in pixels.
    pub render_h: u32,
    /// Whether the active GPU/driver reports OptiX 9 SER support.
    pub ser_supported: bool,
    /// Whether SER executed on the latest frame.
    pub ser_active: bool,
    /// Whether the OptiX temporal denoiser ran on the latest frame.
    pub denoiser_temporal_active: bool,
    /// Whether the swapchain supports native scRGB FP16 HDR.
    pub hdr_supported: bool,
    /// Available NGX DLSS modes on this host.
    pub ai_caps: AiCapabilities,
    /// Whether NVENC MP4 recording is currently active.
    pub recording: bool,
    /// Number of MP4 frames encoded in the active recording.
    pub record_frames: u64,
    /// Latest status / export message.
    pub status: &'a str,
    /// NVML / CUPTI / NGX hardware telemetry.
    pub gpu: &'a GpuTelemetry,
    /// Per-pass and per-engine timing ring buffers.
    pub timings: &'a FrameTimings,
}

/// Applies a clean, low-jitter dark studio palette to `ctx`.
pub fn apply_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_corner_radius = egui::CornerRadius::same(4);
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, egui::Color32::TRANSPARENT);
    for w in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        w.bg_stroke.width = 1.0;
        w.expansion = 0.0;
        w.corner_radius = egui::CornerRadius::same(2);
    }
    visuals.selection.bg_fill = egui::Color32::from_rgb(84, 152, 20);
    ctx.set_visuals(visuals);
}

/// Draws the compact top action & live metrics bar.
pub fn draw_top_bar(
    ui: &mut egui::Ui,
    settings: &mut DemoSettings,
    tel: &UiTelemetry<'_>,
) -> UiActions {
    let mut actions = UiActions::default();
    egui::Panel::top("nv_demo_top_bar")
        .exact_size(28.0)
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.strong("nv-demo");
                ui.separator();

                if ui
                    .button(format!("AI: {}", settings.ai_mode.label()))
                    .on_hover_text("Cycle AI mode (Off / OptiX / DLSS SR / DLSS RR)")
                    .clicked()
                {
                    settings.ai_mode = settings.ai_mode.step(1, tel.ai_caps);
                }

                if ui
                    .button(format!(
                        "OMM: {}",
                        OMM_LABELS
                            .get(settings.omm_mode as usize)
                            .copied()
                            .unwrap_or("Off")
                    ))
                    .on_hover_text("Cycle Filigree Halo Opacity Micro-Map benchmark mode")
                    .clicked()
                {
                    settings.omm_mode = (settings.omm_mode + 1) % (OMM_LABELS.len() as u32);
                }

                if ui
                    .button("Reload [F5]")
                    .on_hover_text("Hot-reload shaders/raytracer.cu via NVRTC")
                    .clicked()
                {
                    actions.reload_shader = true;
                }
                if ui.button("PNG [P]").clicked() {
                    actions.save_png = true;
                }
                if ui.button("nvJPEG [J]").clicked() {
                    actions.save_jpeg = true;
                }
                let rec_label = if tel.recording {
                    format!("Stop MP4 ({}) [V]", tel.record_frames)
                } else {
                    "Rec MP4 [V]".to_string()
                };
                if ui.button(rec_label).clicked() {
                    actions.toggle_record = true;
                }
                if ui.button("Reset Cam [R]").clicked() {
                    actions.reset_camera = true;
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        egui::RichText::new(format!(
                            "{}x{} | RT {:.1} fps | UI {:.0} fps | spp #{}",
                            tel.render_w,
                            tel.render_h,
                            tel.rt_fps,
                            tel.ui_fps,
                            tel.accum_count.saturating_add(1)
                        ))
                        .monospace(),
                    );
                    if !tel.status.is_empty() {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(tel.status)
                                .small()
                                .color(egui::Color32::from_rgb(170, 215, 130)),
                        );
                    }
                });
            });
        });
    actions
}

/// Draws the collapsible right-hand control & hardware telemetry inspector panel.
pub fn draw_side_panel(
    ui: &mut egui::Ui,
    settings: &mut DemoSettings,
    camera: &mut OrbitFlyCamera,
    tel: &UiTelemetry<'_>,
) -> UiActions {
    let mut actions = UiActions::default();
    egui::Panel::right("nv_demo_inspector")
        .default_size(290.0)
        .min_size(250.0)
        .max_size(360.0)
        .show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.collapsing("Hero SDF Fractal", |ui| {
                    draw_fractal_section(ui, settings);
                });
                ui.collapsing("Stage, Glass & OMM Halo", |ui| {
                    draw_stage_section(ui, settings);
                });
                egui::CollapsingHeader::new("OptiX 9, SER & AI / DLSS")
                    .default_open(true)
                    .show(ui, |ui| {
                        draw_rtx_ai_section(ui, settings, tel);
                    });
                ui.collapsing("Sky, Sun & cuFFT Bloom", |ui| {
                    draw_sky_bloom_section(ui, settings);
                });
                ui.collapsing("Camera & Export", |ui| {
                    draw_camera_export_section(ui, settings, camera, tel, &mut actions);
                });
                egui::CollapsingHeader::new("GPU Telemetry & Timings")
                    .default_open(true)
                    .show(ui, |ui| {
                        draw_telemetry_section(ui, tel);
                    });
            });
        });
    actions
}

fn draw_fractal_section(ui: &mut egui::Ui, s: &mut DemoSettings) {
    egui::ComboBox::from_label("Formula")
        .selected_text(
            FRACTAL_LABELS
                .get(s.fractal_kind as usize)
                .copied()
                .unwrap_or("Mandelbulb"),
        )
        .show_ui(ui, |ui| {
            for (idx, &name) in FRACTAL_LABELS.iter().enumerate() {
                ui.selectable_value(&mut s.fractal_kind, idx as u32, name);
            }
        });

    match s.fractal_kind {
        1 => {
            ui.add(egui::Slider::new(&mut s.box_scale, -3.2..=-1.3).text("Scale"));
            ui.add(egui::Slider::new(&mut s.box_iter, 4..=24).text("Iterations"));
            ui.add(egui::Slider::new(&mut s.box_fold, 0.4..=2.0).text("Box Fold"));
            ui.add(egui::Slider::new(&mut s.box_min_r, 0.1..=0.95).text("Min Radius"));
            ui.add(egui::Slider::new(&mut s.box_fixed_r, 0.5..=2.0).text("Fixed Radius"));
        }
        2 => {
            ui.add(egui::Slider::new(&mut s.kifs_scale, 1.3..=3.2).text("Scale"));
            ui.add(egui::Slider::new(&mut s.kifs_iter, 4..=20).text("Iterations"));
            ui.add(egui::Slider::new(&mut s.kifs_rot1, -90.0..=90.0).text("Rot Y (deg)"));
            ui.add(egui::Slider::new(&mut s.kifs_rot2, -90.0..=90.0).text("Rot X (deg)"));
            ui.add(egui::Slider::new(&mut s.kifs_thickness, 0.01..=0.25).text("Thickness"));
        }
        _ => {
            ui.add(egui::Slider::new(&mut s.bulb_power, 2.0..=14.0).text("Power"));
            ui.add(egui::Slider::new(&mut s.bulb_iter, 4..=24).text("Iterations"));
            ui.add(egui::Slider::new(&mut s.bulb_bailout, 2.0..=12.0).text("Bailout"));
            ui.checkbox(&mut s.bulb_julia, "Julia Set");
        }
    }

    ui.separator();
    ui.add(egui::Slider::new(&mut s.metallic, 0.0..=1.0).text("Metallic"));
    ui.add(egui::Slider::new(&mut s.roughness, 0.02..=0.9).text("Roughness"));
    ui.add(egui::Slider::new(&mut s.palette_shift, 0.0..=1.0).text("Palette Shift"));
    ui.add(egui::Slider::new(&mut s.march_steps, 48..=320).text("March Steps"));
    ui.add(
        egui::Slider::new(&mut s.detail_eps, 0.00005..=0.002)
            .logarithmic(true)
            .text("Detail Eps"),
    );

    ui.separator();
    ui.checkbox(&mut s.auto_rotate, "Auto Spin");
    if s.auto_rotate {
        ui.add(egui::Slider::new(&mut s.rotate_speed, -90.0..=90.0).text("Spin deg/s"));
    }
    ui.add(egui::Slider::new(&mut s.obj_scale, 0.25..=3.0).text("Scale"));
    ui.horizontal(|ui| {
        ui.label("Pos");
        ui.add(egui::DragValue::new(&mut s.fractal_translate[0]).speed(0.02).prefix("X:"));
        ui.add(egui::DragValue::new(&mut s.fractal_translate[1]).speed(0.02).prefix("Y:"));
        ui.add(egui::DragValue::new(&mut s.fractal_translate[2]).speed(0.02).prefix("Z:"));
    });
    ui.horizontal(|ui| {
        ui.label("Rot");
        ui.add(egui::DragValue::new(&mut s.rot_x).speed(0.5).prefix("X:"));
        ui.add(egui::DragValue::new(&mut s.rot_y).speed(0.5).prefix("Y:"));
        ui.add(egui::DragValue::new(&mut s.rot_z).speed(0.5).prefix("Z:"));
    });
}

fn draw_stage_section(ui: &mut egui::Ui, s: &mut DemoSettings) {
    ui.label("Opacity Micro-Map Filigree Halo:");
    ui.horizontal(|ui| {
        for (idx, &label) in OMM_LABELS.iter().enumerate() {
            ui.selectable_value(&mut s.omm_mode, idx as u32, label);
        }
    });
    ui.checkbox(&mut s.neon_on, "Emissive Neon Ring");

    ui.separator();
    ui.checkbox(&mut s.sat_on, "Orbiting Glass Satellites");
    if s.sat_on {
        ui.add(egui::Slider::new(&mut s.sat_count, 0..=(MAX_SATELLITES as u32)).text("Count"));
        ui.checkbox(&mut s.sat_orbit, "Animate Orbit");
        if s.sat_orbit {
            ui.add(egui::Slider::new(&mut s.sat_orbit_speed, 0.0..=2.5).text("Orbit Speed"));
        }
        ui.checkbox(&mut s.glass_analytic, "Analytic Sphere Primitives");
        ui.add(egui::Slider::new(&mut s.glass_ior, 1.05..=2.4).text("Glass IOR"));
        ui.add(egui::Slider::new(&mut s.glass_absorb, 0.0..=3.0).text("Absorption"));
        ui.add(egui::Slider::new(&mut s.glass_rough, 0.0..=0.3).text("Glass Rough"));
    }

    ui.separator();
    ui.label("Scratched Metal Floor:");
    ui.add(egui::Slider::new(&mut s.floor_rough, 0.04..=0.8).text("Roughness"));
    ui.add(egui::Slider::new(&mut s.floor_scratch, 0.0..=1.0).text("Scratches"));
    ui.add(egui::Slider::new(&mut s.floor_metal, 0.0..=1.0).text("Metallic"));
}

fn draw_rtx_ai_section(ui: &mut egui::Ui, s: &mut DemoSettings, tel: &UiTelemetry<'_>) {
    ui.horizontal(|ui| {
        for mode in AiMode::ALL {
            let enabled = tel.ai_caps.supports(mode);
            ui.add_enabled_ui(enabled, |ui| {
                ui.selectable_value(&mut s.ai_mode, mode, mode.label());
            });
        }
    });

    if s.ai_mode == AiMode::Optix {
        ui.checkbox(&mut s.temporal_denoiser, "Temporal OptiX Denoiser");
        ui.checkbox(&mut s.split_compare, "A/B Split (Denoised | Raw)");
        if s.split_compare {
            ui.add(egui::Slider::new(&mut s.split_x, 0.05..=0.95).text("Split X"));
        }
        if tel.denoiser_temporal_active {
            ui.label(egui::RichText::new("Model: TemporalAov").small());
        }
    } else if matches!(s.ai_mode, AiMode::DlssSr | AiMode::DlssRr) {
        let q_idx = dlss_quality_index(s.dlss_quality);
        egui::ComboBox::from_label("DLSS Quality")
            .selected_text(DLSS_QUALITY_MODES[q_idx].label)
            .show_ui(ui, |ui| {
                for m in &DLSS_QUALITY_MODES {
                    ui.selectable_value(&mut s.dlss_quality, m.id, m.label);
                }
            });
        if s.ai_mode == AiMode::DlssSr {
            ui.add(egui::Slider::new(&mut s.dlss_sharpness, 0.0..=1.0).text("Sharpness"));
        }
    }

    ui.separator();
    ui.horizontal(|ui| {
        ui.add_enabled(
            tel.ser_supported,
            egui::Checkbox::new(&mut s.enable_ser, "OptiX 9 SER"),
        );
        let ser_tag = if !tel.ser_supported {
            "(unsupported)"
        } else if tel.ser_active {
            "(active)"
        } else {
            "(off)"
        };
        ui.label(egui::RichText::new(ser_tag).small());
    });
    ui.checkbox(&mut s.enable_shadows, "Sun Shadows");
    ui.add_enabled(
        tel.hdr_supported,
        egui::Checkbox::new(&mut s.hdr_display, "HDR scRGB Display"),
    );

    egui::ComboBox::from_label("AOV View")
        .selected_text(
            AOV_LABELS
                .get(s.aov_mode as usize)
                .copied()
                .unwrap_or("Beauty"),
        )
        .show_ui(ui, |ui| {
            for (idx, &name) in AOV_LABELS.iter().enumerate() {
                ui.selectable_value(&mut s.aov_mode, idx as u32, name);
            }
        });

    ui.add(egui::Slider::new(&mut s.spp, 1..=8).text("SPP / Launch"));
    ui.add(egui::Slider::new(&mut s.bounces, 1..=10).text("Bounces"));
    ui.add(egui::Slider::new(&mut s.exposure, 0.1..=4.0).text("Exposure"));
    ui.add(egui::Slider::new(&mut s.render_scale, 0.5..=1.5).text("Render Scale"));
    ui.add(egui::Slider::new(&mut s.aperture, 0.0..=0.15).text("DoF Aperture"));
    if s.aperture > 1e-4 {
        ui.add(egui::Slider::new(&mut s.focus_dist, 0.5..=20.0).text("Focus Dist"));
    }
}

fn draw_sky_bloom_section(ui: &mut egui::Ui, s: &mut DemoSettings) {
    egui::ComboBox::from_label("Sky Preset")
        .selected_text(
            SKY_LABELS
                .get(s.sky_mode as usize)
                .copied()
                .unwrap_or("Day Sky"),
        )
        .show_ui(ui, |ui| {
            for (idx, &name) in SKY_LABELS.iter().enumerate() {
                ui.selectable_value(&mut s.sky_mode, idx as u32, name);
            }
        });
    ui.add(egui::Slider::new(&mut s.sky_intensity, 0.1..=2.5).text("Sky Intensity"));
    ui.add(egui::Slider::new(&mut s.sun_azimuth, -180.0..=180.0).text("Sun Azimuth"));
    ui.add(egui::Slider::new(&mut s.sun_elevation, 0.0..=85.0).text("Sun Elevation"));
    ui.add(egui::Slider::new(&mut s.sun_intensity, 0.0..=6.0).text("Sun Intensity"));

    ui.separator();
    ui.checkbox(&mut s.bloom_on, "cuFFT 2D Diffraction Bloom");
    if s.bloom_on {
        ui.add(egui::Slider::new(&mut s.bloom_threshold, 0.2..=4.0).text("Threshold"));
        ui.add(egui::Slider::new(&mut s.bloom_intensity, 0.0..=0.8).text("Intensity"));
        ui.add(egui::Slider::new(&mut s.bloom_blades, 3..=10).text("Aperture Blades"));
    }
}

fn draw_camera_export_section(
    ui: &mut egui::Ui,
    s: &mut DemoSettings,
    camera: &mut OrbitFlyCamera,
    tel: &UiTelemetry<'_>,
    actions: &mut UiActions,
) {
    ui.label("Nav: LMB Orbit | MMB Pan | Wheel Zoom | RMB+WASD/QE Fly");
    ui.add(egui::Slider::new(&mut camera.fov_y_deg, 20.0..=95.0).text("FOV (deg)"));
    ui.add(
        egui::Slider::new(&mut camera.move_speed, 0.1..=32.0)
            .logarithmic(true)
            .text("Fly Speed"),
    );
    if ui.button("Reset Camera [R]").clicked() {
        actions.reset_camera = true;
    }

    ui.separator();
    ui.checkbox(&mut s.video_hdr_pq, "MP4 HDR10 PQ10 (HEVC 10-bit)");
    ui.add(egui::Slider::new(&mut s.video_fps, 24..=60).text("MP4 FPS"));
    ui.horizontal(|ui| {
        if ui.button("Save PNG").clicked() {
            actions.save_png = true;
        }
        if ui.button("Save nvJPEG").clicked() {
            actions.save_jpeg = true;
        }
        if ui
            .button(if tel.recording { "Stop MP4" } else { "Rec MP4" })
            .clicked()
        {
            actions.toggle_record = true;
        }
    });
}

fn draw_telemetry_section(ui: &mut egui::Ui, tel: &UiTelemetry<'_>) {
    ui.label(egui::RichText::new(&tel.gpu.gpu_name).strong());
    ui.label(
        egui::RichText::new(format!(
            "Temp {}C | Util {}% | {:.0} W | VRAM {}/{} MiB",
            tel.gpu.temp_c,
            tel.gpu.util_gpu,
            tel.gpu.power_w,
            tel.gpu.vram_used_mib,
            tel.gpu.vram_total_mib
        ))
        .small()
        .monospace(),
    );
    ui.label(
        egui::RichText::new(format!(
            "Clocks: GPU {} MHz | Mem {} MHz",
            tel.gpu.gpu_clock_mhz, tel.gpu.mem_clock_mhz
        ))
        .small()
        .monospace(),
    );
    ui.label(
        egui::RichText::new(format!(
            "CUPTI: {} ({:.0} us)",
            tel.gpu.cupti_status, tel.gpu.cupti_kernel_us
        ))
        .small(),
    );
    ui.label(egui::RichText::new(format!("NGX: {}", tel.gpu.ngx_status)).small());

    ui.separator();
    let rt = tel.timings.rt_cores_ms.latest();
    let tensor = tel.timings.tensor_cores_ms.latest();
    let cuda = tel.timings.cuda_compute_ms.latest();
    ui.label(
        egui::RichText::new(format!(
            "GPU Engines: RT {rt:.2} ms | Tensor {tensor:.2} ms | CUDA {cuda:.2} ms"
        ))
        .small()
        .monospace(),
    );
    draw_sparkline(
        ui,
        "RT Cores (ms)",
        &tel.timings.rt_cores_ms,
        egui::Color32::from_rgb(118, 185, 0),
    );
    draw_sparkline(
        ui,
        "RT FPS",
        &tel.timings.fps,
        egui::Color32::from_rgb(80, 195, 240),
    );
}

fn draw_sparkline<const N: usize>(
    ui: &mut egui::Ui,
    label: &str,
    buf: &RingBuffer<N>,
    color: egui::Color32,
) {
    let (min_v, max_v) = buf.min_max();
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).small());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{:.2} (min {:.2} / max {:.2})",
                    buf.latest(),
                    min_v,
                    max_v
                ))
                .small()
                .monospace(),
            );
        });
    });

    let desired = egui::vec2(ui.available_width(), 32.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, egui::Color32::from_rgb(20, 22, 26));
    let count = buf.len();
    if count < 2 {
        return;
    }
    let span = (max_v - min_v).max(1e-3);
    let pts: Vec<egui::Pos2> = buf
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let tx = i as f32 / (count - 1) as f32;
            let ty = ((v - min_v) / span).clamp(0.0, 1.0);
            egui::pos2(
                rect.left() + tx * rect.width(),
                rect.bottom() - 2.0 - ty * (rect.height() - 4.0),
            )
        })
        .collect();
    painter.add(egui::Shape::line(pts, egui::Stroke::new(1.5, color)));
}
