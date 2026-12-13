//! Vendored collapsible, edge-dockable floating viewport toolbar adapted from `csg-studio`
//! (`egui-widgets-rs` `sl-viewport` ergonomics) with zero private dependencies.
//!
//! **What.** Renders a floating glass-pill viewport toolbar ([`show_viewport_toolbar`]) anchored
//! to any viewport edge ([`ToolbarEdge`]) with smooth collapse/expand animation, drag-to-edge
//! re-anchoring on the handle, fixed-width stepper-combos (`AOV`, `Fractal`), a 3-state `OMM`
//! toggle (`Off` / `Hardware OMM` / `Any-Hit`), a unified
//! `Play / Animation` popover controlling [`DemoAnimator`], compact camera navigation controls
//! (`NavMode`, `NavScheme`, `NavFeel`, Reset `F`), `EV` readout, `Split A/B`, and
//! capture/hot-reload buttons.
//! **Why.** Keeps high-frequency viewport controls one click away inside the viewport without
//! blocking camera orbit/fly navigation (`ToolbarResponse::contains_pointer`).
//! **Uses.** `egui`, `egui_phosphor`, `crate::camera`, `crate::demo_anim`, `crate::renderer`,
//! `crate::ui`.
//! **Used by.** `crate::ui` (`DockTab::Viewport`).

use egui::{
    Align2, Area, Color32, CornerRadius, FontId, Id, Order, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};
use egui_phosphor::regular as ic;

use crate::camera::{NavMode, OrbitFlyCamera};
use crate::demo_anim::{DemoAnimator, EXPOSURE_RANGE, anim_label};
use crate::renderer::{AOV_LABELS, AiCapabilities, DemoSettings, FRACTAL_LABELS, OMM_LABELS};
use crate::ui::{
    FONT_BASE, FONT_ICON, FONT_MONO, FONT_SMALL, UiActions, active_accent_tint, combo_full_height,
    combo_popup_style, nav_feel_icon, nav_mode_icon, nav_scheme_icon,
};

/// Cross-axis thickness of a horizontal (`Top` / `Bottom`) toolbar in points.
pub const TOOLBAR_THICKNESS: f32 = 30.0;
const TB_FRAME_RADIUS: u8 = 5;
const TB_BTN_H: f32 = 22.0;
const TB_ICON_W: f32 = 24.0;
const TB_TOGGLE_SIZE: f32 = 22.0;

/// Which edge of the viewport the floating toolbar ([`show_viewport_toolbar`]) is anchored to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ToolbarEdge {
    /// Bottom edge of the viewport.
    Bottom,
    /// Top edge of the viewport (default).
    #[default]
    Top,
    /// Left edge of the viewport.
    Left,
    /// Right edge of the viewport.
    Right,
}

impl ToolbarEdge {
    /// Returns `true` when items lay out horizontally (`Top` or `Bottom`).
    #[inline]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }

    /// Snaps `pos` to the nearest edge of `viewport`.
    pub fn nearest(viewport: Rect, pos: Pos2) -> Self {
        let dl = (pos.x - viewport.left()).abs();
        let dr = (viewport.right() - pos.x).abs();
        let dt = (pos.y - viewport.top()).abs();
        let db = (viewport.bottom() - pos.y).abs();
        let min_d = dl.min(dr).min(dt).min(db);
        if (min_d - db).abs() <= 1e-3 {
            Self::Bottom
        } else if (min_d - dt).abs() <= 1e-3 {
            Self::Top
        } else if (min_d - dl).abs() <= 1e-3 {
            Self::Left
        } else {
            Self::Right
        }
    }
}

/// Persistent UI state for the floating toolbar ([`show_viewport_toolbar`]).
#[derive(Clone, Debug)]
pub struct ToolbarState {
    /// Docked viewport edge.
    pub edge: ToolbarEdge,
    /// Expanded (`true`) vs collapsed to toggle handle (`false`).
    pub expanded: bool,
    /// Measured natural horizontal extent when expanded.
    pub measured_extent: f32,
}

impl Default for ToolbarState {
    fn default() -> Self {
        Self {
            edge: ToolbarEdge::Top,
            expanded: true,
            measured_extent: 900.0,
        }
    }
}

/// Response returned from [`show_viewport_toolbar`] for camera-input gating and action dispatch.
#[derive(Clone, Copy, Debug, Default)]
pub struct ToolbarResponse {
    /// `true` when the pointer hovers the toolbar or its open popups (gates camera navigation).
    pub contains_pointer: bool,
    /// One-shot actions emitted by toolbar buttons this frame.
    pub actions: UiActions,
}

fn toolbar_anchor(edge: ToolbarEdge, viewport: Rect, size: Vec2) -> (Pos2, CornerRadius) {
    let r = TB_FRAME_RADIUS;
    let round = |nw, ne, sw, se| CornerRadius { nw, ne, sw, se };
    match edge {
        ToolbarEdge::Top => (
            Pos2::new(viewport.left(), viewport.top()),
            round(0, 0, 0, r),
        ),
        ToolbarEdge::Bottom => (
            Pos2::new(viewport.left(), viewport.bottom() - size.y),
            round(0, r, 0, 0),
        ),
        ToolbarEdge::Left => (
            Pos2::new(viewport.left(), viewport.center().y - 0.5 * size.y),
            round(0, r, 0, r),
        ),
        ToolbarEdge::Right => (
            Pos2::new(
                viewport.right() - size.x,
                viewport.center().y - 0.5 * size.y,
            ),
            round(r, 0, r, 0),
        ),
    }
}

fn tb_separator(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(5.0, TB_BTN_H), Sense::hover());
    let x = rect.center().x;
    ui.painter().line_segment(
        [
            Pos2::new(x, rect.top() + 3.0),
            Pos2::new(x, rect.bottom() - 3.0),
        ],
        Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
    );
}

fn tb_icon_btn(ui: &mut Ui, icon: &str, active: bool, tooltip: &str) -> egui::Response {
    let mut btn = egui::Button::new(RichText::new(icon).size(FONT_ICON))
        .min_size(egui::vec2(TB_ICON_W, TB_BTN_H));
    if active {
        btn = btn
            .fill(active_accent_tint(ui))
            .stroke(Stroke::new(1.0, ui.visuals().selection.stroke.color));
    }
    ui.add_sized([TB_ICON_W, TB_BTN_H], btn)
        .on_hover_text(tooltip)
}

fn tb_pill_btn(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    width: f32,
    active: bool,
    tooltip: &str,
) -> egui::Response {
    let mut btn = egui::Button::new(RichText::new(format!("{icon} {label}")).size(FONT_BASE))
        .min_size(egui::vec2(width, TB_BTN_H));
    if active {
        btn = btn
            .fill(active_accent_tint(ui))
            .stroke(Stroke::new(1.0, ui.visuals().selection.stroke.color));
    }
    ui.add_sized([width, TB_BTN_H], btn).on_hover_text(tooltip)
}

/// Fixed-width stepper + ComboBox control modeled on `csg-studio::viewport_toolbar` so switching
/// between short and long labels never jitters the toolbar horizontally.
fn tb_stepper_combo(ui: &mut Ui, id_salt: &str, items: &[&str], idx: &mut u32, tooltip: &str) {
    let len = items.len();
    if len == 0 {
        return;
    }
    let cur = (*idx as usize).min(len - 1);
    let font = ui.style().text_styles[&egui::TextStyle::Button].clone();
    let max_label_w = items
        .iter()
        .map(|s| {
            ui.painter()
                .layout_no_wrap((*s).to_owned(), font.clone(), Color32::WHITE)
                .size()
                .x
        })
        .fold(0.0_f32, f32::max);
    let combo_w = (max_label_w + 30.0).ceil().clamp(72.0, 148.0);
    let step_w = 16.0;

    ui.spacing_mut().item_spacing.x = 1.0;
    if ui
        .add_sized(
            [step_w, TB_BTN_H],
            egui::Button::new(RichText::new(ic::CARET_LEFT).size(FONT_SMALL))
                .min_size(egui::vec2(step_w, TB_BTN_H)),
        )
        .on_hover_text(format!("Previous {tooltip}"))
        .clicked()
    {
        *idx = ((cur + len - 1) % len) as u32;
    }

    let popup_h = combo_full_height(ui);
    let mut selected = cur as u32;
    egui::ComboBox::from_id_salt(id_salt)
        .width(combo_w)
        .height(popup_h)
        .truncate()
        .selected_text(items[cur])
        .popup_style(combo_popup_style())
        .show_ui(ui, |ui| {
            for (i, &label) in items.iter().enumerate() {
                if ui
                    .selectable_value(&mut selected, i as u32, label)
                    .changed()
                {
                    *idx = selected;
                }
            }
        });

    if ui
        .add_sized(
            [step_w, TB_BTN_H],
            egui::Button::new(RichText::new(ic::CARET_RIGHT).size(FONT_SMALL))
                .min_size(egui::vec2(step_w, TB_BTN_H)),
        )
        .on_hover_text(format!("Next {tooltip}"))
        .clicked()
    {
        *idx = ((cur + 1) % len) as u32;
    }
    ui.spacing_mut().item_spacing.x = 4.0;
}

/// Renders the floating edge-dockable viewport toolbar inside `viewport_rect`.
#[expect(
    clippy::too_many_arguments,
    reason = "viewport toolbar borrows independent frame-level UI state slices without copying"
)]
pub fn show_viewport_toolbar(
    ctx: &egui::Context,
    viewport_rect: Rect,
    state: &mut ToolbarState,
    settings: &mut DemoSettings,
    animator: &mut DemoAnimator,
    camera: &mut OrbitFlyCamera,
    ai_caps: AiCapabilities,
    recording: bool,
    record_frames: u64,
) -> ToolbarResponse {
    if viewport_rect.width() < 120.0 || viewport_rect.height() < 64.0 {
        return ToolbarResponse::default();
    }

    let mut out = ToolbarResponse::default();
    let collapsed_w = TB_TOGGLE_SIZE + 8.0;
    let max_w = (viewport_rect.width() - 8.0).max(collapsed_w);
    let target_w = if state.expanded {
        state.measured_extent.clamp(collapsed_w, max_w)
    } else {
        collapsed_w
    };
    let anim_w = ctx.animate_value_with_time(Id::new("nv_demo_vp_tb_w"), target_w, 0.14);
    let size = Vec2::new(anim_w.min(max_w), TOOLBAR_THICKNESS);
    let edge = if state.edge.is_horizontal() {
        state.edge
    } else {
        ToolbarEdge::Top
    };
    let (pos, rounding) = toolbar_anchor(edge, viewport_rect, size);
    let bar_rect = Rect::from_min_size(pos, size);

    let area_resp = Area::new(Id::new("nv_demo_viewport_toolbar"))
        .order(Order::Middle)
        .fixed_pos(pos)
        .interactable(true)
        .show(ctx, |ui| {
            let dark = ui.visuals().dark_mode;
            let fill = if dark {
                Color32::from_rgba_unmultiplied(18, 20, 26, 232)
            } else {
                Color32::from_rgba_unmultiplied(242, 244, 248, 238)
            };
            let stroke_col = if dark {
                Color32::from_rgba_unmultiplied(74, 82, 98, 175)
            } else {
                Color32::from_rgba_unmultiplied(180, 188, 202, 210)
            };

            let frame_resp = egui::Frame::NONE
                .fill(fill)
                .stroke(Stroke::new(1.0, stroke_col))
                .corner_radius(rounding)
                .inner_margin(egui::Margin::symmetric(5, 4))
                .show(ui, |ui| {
                    ui.set_height(TB_BTN_H);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.spacing_mut().interact_size.y = TB_BTN_H;

                        // 1. Collapse / drag-to-edge handle.
                        let handle_icon = if state.expanded {
                            ic::CARET_LEFT
                        } else {
                            ic::CARET_RIGHT
                        };
                        let (h_rect, h_resp) = ui.allocate_exact_size(
                            Vec2::splat(TB_TOGGLE_SIZE),
                            Sense::click_and_drag(),
                        );
                        if h_resp.hovered() {
                            ui.painter().rect_filled(
                                h_rect,
                                CornerRadius::same(3),
                                ui.visuals().widgets.hovered.bg_fill,
                            );
                        }
                        ui.painter().text(
                            h_rect.center(),
                            Align2::CENTER_CENTER,
                            handle_icon,
                            FontId::proportional(FONT_BASE),
                            ui.visuals().weak_text_color(),
                        );
                        let h_resp = h_resp.on_hover_text(
                            "Click: collapse/expand toolbar | Drag: snap to Top or Bottom edge",
                        );
                        if h_resp.clicked() {
                            state.expanded = !state.expanded;
                        } else if h_resp.drag_stopped()
                            && let Some(p) = ctx.pointer_latest_pos()
                        {
                            let snapped = ToolbarEdge::nearest(viewport_rect, p);
                            state.edge = match snapped {
                                ToolbarEdge::Bottom => ToolbarEdge::Bottom,
                                _ => ToolbarEdge::Top,
                            };
                        }

                        if !state.expanded {
                            return;
                        }

                        // 2. AOV, Hero Fractal, OMM stepper combos.
                        tb_stepper_combo(
                            ui,
                            "nv_tb_aov",
                            &AOV_LABELS,
                            &mut settings.aov_mode,
                            "AOV pass",
                        );
                        tb_separator(ui);
                        tb_stepper_combo(
                            ui,
                            "nv_tb_fractal",
                            &FRACTAL_LABELS,
                            &mut settings.fractal_kind,
                            "SDF fractal",
                        );
                        tb_separator(ui);
                        // 3-state OMM halo toggle (Off -> Hardware OMM -> Any-Hit; LMB next, RMB prev).
                        let omm_cur = (settings.omm_mode as usize).min(OMM_LABELS.len() - 1);
                        let omm_short = match omm_cur {
                            0 => "OMM Off",
                            1 => "HW OMM",
                            _ => "Any-Hit",
                        };
                        let omm_tip = format!(
                            "NURBS Astral Rain Veil: {} (LMB: next, RMB: prev)\nOff | Hardware OMM | Any-Hit",
                            OMM_LABELS[omm_cur]
                        );
                        let omm_resp = tb_pill_btn(
                            ui,
                            ic::APERTURE,
                            omm_short,
                            78.0,
                            omm_cur != 0,
                            &omm_tip,
                        );
                        if omm_resp.clicked() {
                            settings.omm_mode = ((omm_cur + 1) % OMM_LABELS.len()) as u32;
                        } else if omm_resp.secondary_clicked() {
                            settings.omm_mode =
                                ((omm_cur + OMM_LABELS.len() - 1) % OMM_LABELS.len()) as u32;
                        }
                        tb_separator(ui);

                        // Compact cyclic AI Mode button (LMB next / RMB prev over GPU-supported modes).
                        let ai_btn = egui::Button::new(
                            RichText::new(format!("{} {}", ic::SPARKLE, settings.ai_mode.label()))
                                .size(FONT_BASE),
                        )
                        .min_size(egui::vec2(72.0, TB_BTN_H));
                        let ai_resp = ui.add(ai_btn).on_hover_text(
                            "Cycle AI denoiser / DLSS mode (LMB: next, RMB: prev)",
                        );
                        if ai_resp.clicked() {
                            settings.ai_mode = settings.ai_mode.step(1, ai_caps);
                        } else if ai_resp.secondary_clicked() {
                            settings.ai_mode = settings.ai_mode.step(-1, ai_caps);
                        }
                        tb_separator(ui);

                        // 3. Camera Navigation controls (`NavMode`, `NavScheme`, `NavFeel`, Reset `F`).
                        let cam_mode = camera.mode();
                        let mode_tip = match cam_mode {
                            NavMode::Orbit => {
                                "Camera Mode: Orbit (LMB next, RMB prev)\nOrbit: turntable around target | RMB + WASD/Space/C fly | F/Home reset"
                            }
                            NavMode::FreeFly => {
                                "Camera Mode: FreeFly (LMB next, RMB prev)\nFreeFly: LMB/RMB look, WASD move, Space up, C down, Shift fast, Ctrl slow, Wheel speed"
                            }
                            NavMode::Spaceflight => {
                                "Camera Mode: Spaceflight 6-DOF (LMB next, RMB prev)\nSpaceflight: LMB/RMB pitch/yaw, Q/E roll, local WASD/Space/C thrust, Shift/Ctrl speed, Wheel speed"
                            }
                        };
                        let mode_resp = tb_pill_btn(
                            ui,
                            nav_mode_icon(cam_mode),
                            cam_mode.short_label(),
                            58.0,
                            cam_mode.is_fly(),
                            mode_tip,
                        );
                        if mode_resp.clicked() {
                            camera.set_mode(cam_mode.step(1));
                        } else if mode_resp.secondary_clicked() {
                            camera.set_mode(cam_mode.step(-1));
                        }

                        let scheme_tip = "Navigation Scheme (click to toggle Studio / Maya)\nStudio: LMB orbit, MMB pan, RMB + WASD/Space/C fly, Wheel cursor-dolly\nMaya: Alt+LMB orbit, Alt+MMB/MMB pan, Alt+RMB dolly, RMB + WASD/Space/C fly, Wheel zoom";
                        let scheme_resp = tb_pill_btn(
                            ui,
                            nav_scheme_icon(camera.scheme),
                            camera.scheme.label(),
                            62.0,
                            false,
                            scheme_tip,
                        );
                        if scheme_resp.clicked() || scheme_resp.secondary_clicked() {
                            camera.scheme = camera.scheme.toggle();
                        }

                        let feel_tip = "Camera Damping Feel (LMB next, RMB prev)\nCrisp: snappy immediate response | Smooth: silky studio default | Cine: heavy cinematic inertia";
                        let feel_resp = tb_pill_btn(
                            ui,
                            nav_feel_icon(camera.feel),
                            camera.feel.short_label(),
                            64.0,
                            false,
                            feel_tip,
                        );
                        if feel_resp.clicked() {
                            camera.feel = camera.feel.step(1);
                        } else if feel_resp.secondary_clicked() {
                            camera.feel = camera.feel.step(-1);
                        }

                        if tb_icon_btn(
                            ui,
                            ic::HOUSE,
                            false,
                            "Reset camera to hero framing (F / Home / R)",
                        )
                        .clicked()
                        {
                            out.actions.reset_camera = true;
                        }
                        tb_separator(ui);

                        // 4. Play / Animation split button + popover (csg-studio style).
                        let armed_n = animator.active.len();
                        let play_icon = if animator.playing {
                            ic::PAUSE
                        } else {
                            ic::PLAY
                        };
                        if tb_icon_btn(
                            ui,
                            play_icon,
                            animator.is_running(),
                            "Toggle animation playback (Space when idle in Orbit)",
                        )
                        .clicked()
                        {
                            animator.toggle_play(settings);
                        }

                        let pop_label = if armed_n > 0 {
                            format!("{} {armed_n}", ic::WAVE_SINE)
                        } else {
                            ic::WAVE_SINE.to_owned()
                        };
                        let mut pop_btn = egui::Button::new(
                            RichText::new(pop_label).monospace().size(FONT_MONO),
                        )
                        .min_size(egui::vec2(28.0, TB_BTN_H));
                        if animator.is_running() {
                            pop_btn = pop_btn
                                .fill(active_accent_tint(ui))
                                .stroke(Stroke::new(1.0, ui.visuals().selection.stroke.color));
                        }
                        let pop_trigger = ui
                            .add(pop_btn)
                            .on_hover_text("Animated attributes settings (period, amplitude, armed list)");
                        egui::Popup::menu(&pop_trigger)
                            .id(Id::new("nv_demo_anim_popover"))
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show(|ui| {
                                ui.set_min_width(240.0);
                                draw_anim_popover_contents(ui, settings, animator);
                            });

                        tb_separator(ui);

                        // 5. Compact Exposure EV readout & Split A/B.
                        ui.label(
                            RichText::new("EV")
                                .size(FONT_MONO)
                                .color(ui.visuals().weak_text_color()),
                        );
                        ui.add_sized(
                            [52.0, TB_BTN_H - 2.0],
                            egui::DragValue::new(&mut settings.exposure)
                                .range(EXPOSURE_RANGE)
                                .speed(0.02)
                                .fixed_decimals(2),
                        )
                        .on_hover_text("Exposure multiplier (base value)");

                        if tb_icon_btn(
                            ui,
                            ic::SPLIT_HORIZONTAL,
                            settings.split_compare,
                            "Toggle split-screen A/B compare (denoised vs raw)",
                        )
                        .clicked()
                        {
                            settings.split_compare = !settings.split_compare;
                        }

                        tb_separator(ui);

                        // 6. Hot-Reload, Still & Video Capture.
                        if tb_icon_btn(
                            ui,
                            ic::ARROWS_CLOCKWISE,
                            false,
                            "Hot-reload shaders/raytracer.cu via NVRTC (F5)",
                        )
                        .clicked()
                        {
                            out.actions.reload_shader = true;
                        }
                        if tb_icon_btn(ui, ic::CAMERA, false, "Save viewport still as PNG (P)")
                            .clicked()
                        {
                            out.actions.save_png = true;
                        }
                        if tb_icon_btn(ui, ic::IMAGE, false, "Save viewport still via nvJPEG (J)")
                            .clicked()
                        {
                            out.actions.save_jpeg = true;
                        }
                        if recording {
                            let stop_btn = egui::Button::new(
                                RichText::new(format!("{} {record_frames}", ic::STOP))
                                    .monospace()
                                    .size(FONT_MONO)
                                    .color(Color32::WHITE),
                            )
                            .min_size(egui::vec2(52.0, TB_BTN_H))
                            .fill(Color32::from_rgb(176, 42, 50))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(235, 96, 104)));
                            if ui
                                .add(stop_btn)
                                .on_hover_text("Stop NVENC MP4 recording (V)")
                                .clicked()
                            {
                                out.actions.toggle_record = true;
                            }
                        } else if tb_icon_btn(
                            ui,
                            ic::RECORD,
                            false,
                            "Start hardware NVENC MP4 recording (V)",
                        )
                        .clicked()
                        {
                            out.actions.toggle_record = true;
                        }
                    });
                });

            if state.expanded {
                let measured = frame_resp.response.rect.width().ceil() + 2.0;
                if (measured - state.measured_extent).abs() > 1.0 {
                    state.measured_extent = measured;
                }
            }
            // Crisp subtle highlight border matching csg-studio glass pill.
            ui.painter().rect_stroke(
                frame_resp.response.rect,
                rounding,
                Stroke::new(1.0, stroke_col),
                StrokeKind::Inside,
            );
        });

    let pointer_on_bar = ctx
        .pointer_latest_pos()
        .is_some_and(|p| bar_rect.contains(p) || area_resp.response.rect.contains(p));
    let any_popup_open = egui::Popup::is_any_open(ctx);
    out.contains_pointer = pointer_on_bar || any_popup_open;
    out
}

fn draw_anim_popover_contents(
    ui: &mut Ui,
    settings: &mut DemoSettings,
    animator: &mut DemoAnimator,
) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{} Animation & Attributes", ic::WAVE_SINE))
                .strong()
                .size(FONT_BASE),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let status = if animator.is_running() {
                ("LIVE", Color32::from_rgb(110, 215, 255))
            } else if animator.playing {
                ("MOTION", Color32::from_rgb(166, 209, 137))
            } else {
                ("PAUSED", ui.visuals().weak_text_color())
            };
            ui.label(
                RichText::new(status.0)
                    .monospace()
                    .size(FONT_SMALL)
                    .color(status.1),
            );
        });
    });
    ui.separator();

    ui.checkbox(&mut animator.playing, "Master Play (Space)");
    ui.checkbox(&mut animator.enabled, "Sinusoidal attribute animation");
    ui.checkbox(&mut settings.auto_rotate, "Auto-rotate hero fractal");
    ui.add_enabled(
        settings.sat_on,
        egui::Checkbox::new(&mut settings.sat_orbit, "Orbit glass satellites"),
    );

    ui.add_space(4.0);
    egui::Grid::new("nv_anim_pop_grid")
        .num_columns(2)
        .spacing([8.0, 4.0])
        .show(ui, |ui| {
            ui.label("Period (s)");
            ui.add(
                egui::Slider::new(&mut animator.period_s, 0.5..=60.0)
                    .logarithmic(true)
                    .fixed_decimals(1)
                    .suffix(" s"),
            );
            ui.end_row();

            ui.label("Amplitude");
            ui.add(
                egui::Slider::new(&mut animator.amp, 0.0..=3.0)
                    .fixed_decimals(2)
                    .suffix("x"),
            );
            ui.end_row();
        });

    ui.separator();
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Armed attributes ({})", animator.active.len()))
                .small()
                .strong(),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui
                .add_enabled(
                    !animator.active.is_empty(),
                    egui::Button::new(RichText::new(format!("{} Clear", ic::ERASER)).small()),
                )
                .on_hover_text("Disarm all animated attributes")
                .clicked()
            {
                animator.clear();
            }
        });
    });

    if animator.active.is_empty() {
        ui.label(
            RichText::new(
                "Click the wave icon on any float or Vec3 row in the Attributes tab to animate it.",
            )
            .small()
            .weak(),
        );
    } else {
        let mut to_remove: Option<String> = None;
        egui::ScrollArea::vertical()
            .id_salt("nv_anim_active_list")
            .max_height(150.0)
            .show(ui, |ui| {
                for key in &animator.active {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(ic::WAVE_SINE)
                                .size(FONT_BASE)
                                .color(Color32::from_rgb(130, 210, 255)),
                        );
                        ui.label(RichText::new(anim_label(key)).size(FONT_BASE));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(RichText::new(ic::X).size(FONT_SMALL))
                                        .frame(false),
                                )
                                .on_hover_text("Stop animating this attribute")
                                .clicked()
                            {
                                to_remove = Some(key.clone());
                            }
                        });
                    });
                }
            });
        if let Some(key) = to_remove {
            animator.toggle(&key);
        }
    }
}
