//! Docked studio `egui` UI adapted from `csg-studio` with `egui_dock`, `egui-phosphor` icons,
//! vendored DCC Attribute Editor, animated attribute controls, floating `ViewportToolbar`, and
//! hardware telemetry HUD.
//!
//! **What.** Renders the top studio chrome bar, `egui_dock` tabs (`Viewport`, `Attributes`,
//! `Render & Optics`, `Telemetry`), five selectable [`UiTheme`] palettes, unified `<= 11.0`
//! studio typography (`FONT_BASE = 11.0`, `FONT_MONO = 10.5`, `FONT_SMALL = 9.5`,
//! `FONT_ICON = 12.0` icon-only), Camera `NavMode`/`NavScheme`/`NavFeel` selectors, width-clamped
//! control rows (`ROW_H`, `VAL_W`, `ANIM_BTN_W`, `allocate_clamped_ui`), and right-aligned
//! monospace telemetry readouts + sparklines.
//! **Why.** Gives open-source `nv-demo` the exact studio look-and-feel, DCC Attribute Editor, and
//! sinusoidal animated attributes of `csg-studio` with zero private git dependencies.
//! **Uses.** `egui`, `egui_dock`, `egui_phosphor`, `crate::attr_editor`, `crate::camera`,
//! `crate::demo_anim`, `crate::profiler`, `crate::renderer`, `crate::viewport_toolbar`.
//! **Used by.** `crate::main`, `crate::attr_editor`, `crate::viewport_toolbar`.

use egui::{Align, Color32, FontDefinitions, Layout, RichText, Ui};
use egui_dock::{DockArea, DockState, NodeIndex, Style, TabViewer};
use egui_phosphor::regular as ic;

use crate::attr_editor::{AttrEditorState, render_attr_editor};
use crate::camera::{NavFeel, NavMode, NavScheme, OrbitFlyCamera};
use crate::demo_anim::DemoAnimator;
use crate::profiler::{FrameTimings, GpuTelemetry, HISTORY_LEN, RingBuffer};
use crate::renderer::{
    AOV_LABELS, AiCapabilities, AiMode, DLSS_QUALITY_MODES, DemoSettings, dlss_quality_index,
};
use crate::viewport_toolbar::{ToolbarState, show_viewport_toolbar};

/// SSOT base UI font size (`Body`, `Button`, `Heading`) across `nv-demo` (`<= 11.0`).
pub(crate) const FONT_BASE: f32 = 11.0;
/// SSOT compact monospace font size for tabular readouts, HUD pills, and badges.
pub(crate) const FONT_MONO: f32 = 10.5;
/// SSOT small font size for secondary hints, micro badges, and stepper carets.
pub(crate) const FONT_SMALL: f32 = 9.5;
/// SSOT icon size for standalone icon-only toolbar buttons (`<= 12.5` for crisp legibility).
pub(crate) const FONT_ICON: f32 = 12.0;

/// Returns the `egui-phosphor` Regular icon for [`NavMode`].
#[inline]
pub(crate) const fn nav_mode_icon(mode: NavMode) -> &'static str {
    match mode {
        NavMode::Orbit => ic::GLOBE,
        NavMode::FreeFly => ic::PAPER_PLANE_TILT,
        NavMode::Spaceflight => ic::ROCKET_LAUNCH,
    }
}

/// Returns the `egui-phosphor` Regular icon for [`NavScheme`].
#[inline]
pub(crate) const fn nav_scheme_icon(scheme: NavScheme) -> &'static str {
    match scheme {
        NavScheme::Studio => ic::MOUSE_SIMPLE,
        NavScheme::Maya => ic::COMPASS,
    }
}

/// Returns the `egui-phosphor` Regular icon for [`NavFeel`].
#[inline]
pub(crate) const fn nav_feel_icon(feel: NavFeel) -> &'static str {
    match feel {
        NavFeel::Crisp => ic::LIGHTNING,
        NavFeel::Smooth => ic::WAVES,
        NavFeel::Cinematic => ic::FILM_SLATE,
    }
}

/// Canonical compact row height for attribute and property grids.
pub(crate) const ROW_H: f32 = 14.0;
/// Canonical right-aligned numeric `DragValue` box width.
pub(crate) const VAL_W: f32 = 68.0;
/// Canonical per-row animation toggle button width.
pub(crate) const ANIM_BTN_W: f32 = 18.0;
const CTRL_LABEL_W: f32 = 94.0;
const PANEL_MARGIN: i8 = 6;

/// One-shot user actions triggered by buttons or keyboard shortcuts.
#[derive(Clone, Copy, Debug, Default)]
pub struct UiActions {
    /// Recompile `shaders/raytracer.cu` from disk via NVRTC (`F5`).
    pub reload_shader: bool,
    /// Reset camera to default hero framing (`F` / `Home` / `R`).
    pub reset_camera: bool,
    /// Save viewport still as PNG (`P`).
    pub save_png: bool,
    /// Save viewport still via GPU `nvjpeg` (`J`).
    pub save_jpeg: bool,
    /// Start or stop hardware NVENC MP4 recording (`V`).
    pub toggle_record: bool,
    /// Restore the default `egui_dock` panel layout.
    pub reset_dock: bool,
}

impl UiActions {
    /// Merges two action structs with logical OR.
    pub fn merge(&mut self, other: Self) {
        self.reload_shader |= other.reload_shader;
        self.reset_camera |= other.reset_camera;
        self.save_png |= other.save_png;
        self.save_jpeg |= other.save_jpeg;
        self.toggle_record |= other.toggle_record;
        self.reset_dock |= other.reset_dock;
    }
}

/// Read-only live render & hardware telemetry snapshot displayed across the studio tabs.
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

/// Dockable studio workspace tabs (matching `csg-studio`'s layout structure).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DockTab {
    /// Live OptiX 9 viewport with floating edge-dockable `ViewportToolbar` and HUD.
    Viewport,
    /// Vendored DCC Attribute Editor with search, filters, reset, and per-row sine animation.
    Attributes,
    /// OptiX 9 AI Denoiser / DLSS SR & RR, SER, HDR scRGB, A/B compare, Capture, and Camera.
    Render,
    /// NVML / CUPTI hardware telemetry and per-engine pass sparklines.
    Telemetry,
}

/// Studio color theme presets matching `csg-studio`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum UiTheme {
    /// Default deep studio dark theme.
    #[default]
    Obsidian,
    /// Near-black high-contrast OLED dark theme.
    Midnight,
    /// Neutral slate dark theme.
    Slate,
    /// Catppuccin Mocha dark theme.
    Catppuccin,
    /// Clean daylight studio theme.
    Light,
}

impl UiTheme {
    /// All selectable themes in cycle order.
    pub const ALL: [Self; 5] = [
        Self::Obsidian,
        Self::Midnight,
        Self::Slate,
        Self::Catppuccin,
        Self::Light,
    ];

    /// Short display name for the theme selector.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Obsidian => "Obsidian",
            Self::Midnight => "Midnight",
            Self::Slate => "Slate",
            Self::Catppuccin => "Catppuccin",
            Self::Light => "Light",
        }
    }

    /// Applies unified studio visuals to `ctx` and returns a matching `egui_dock::Style`.
    pub fn apply(self, ctx: &egui::Context) -> Style {
        let (is_light, panel_bg, bar_bg, widget_bg, accent, text_col) = match self {
            Self::Obsidian => (
                false,
                Color32::from_rgb(22, 24, 29),
                Color32::from_rgb(17, 19, 23),
                Color32::from_rgb(32, 35, 42),
                Color32::from_rgb(82, 139, 255),
                Color32::from_rgb(218, 224, 235),
            ),
            Self::Midnight => (
                false,
                Color32::from_rgb(14, 16, 21),
                Color32::from_rgb(10, 12, 16),
                Color32::from_rgb(24, 27, 35),
                Color32::from_rgb(100, 160, 255),
                Color32::from_rgb(220, 226, 238),
            ),
            Self::Slate => (
                false,
                Color32::from_rgb(32, 35, 41),
                Color32::from_rgb(26, 29, 34),
                Color32::from_rgb(44, 48, 56),
                Color32::from_rgb(97, 175, 239),
                Color32::from_rgb(224, 228, 236),
            ),
            Self::Catppuccin => (
                false,
                Color32::from_rgb(30, 30, 46),
                Color32::from_rgb(24, 24, 37),
                Color32::from_rgb(49, 50, 68),
                Color32::from_rgb(137, 180, 250),
                Color32::from_rgb(205, 214, 244),
            ),
            Self::Light => (
                true,
                Color32::from_rgb(240, 242, 246),
                Color32::from_rgb(228, 231, 237),
                Color32::from_rgb(252, 253, 255),
                Color32::from_rgb(37, 99, 235),
                Color32::from_rgb(30, 34, 42),
            ),
        };

        let mut visuals = if is_light {
            egui::Visuals::light()
        } else {
            egui::Visuals::dark()
        };
        visuals.panel_fill = panel_bg;
        visuals.window_fill = panel_bg;
        visuals.extreme_bg_color = bar_bg;
        visuals.faint_bg_color = widget_bg;
        visuals.override_text_color = Some(text_col);
        visuals.selection.bg_fill = accent.linear_multiply(0.35);
        visuals.selection.stroke = egui::Stroke::new(1.0, accent);
        visuals.widgets.noninteractive.bg_fill = panel_bg;
        visuals.widgets.inactive.bg_fill = widget_bg;
        visuals.widgets.hovered.bg_fill = if is_light {
            Color32::from_rgb(218, 223, 232)
        } else {
            Color32::from_rgb(50, 55, 66)
        };
        visuals.widgets.active.bg_fill = accent.linear_multiply(0.55);
        visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, Color32::TRANSPARENT);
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

        let egui_theme = if is_light {
            egui::Theme::Light
        } else {
            egui::Theme::Dark
        };
        ctx.set_theme(egui_theme);
        ctx.set_visuals_of(egui_theme, visuals);
        ctx.style_mut_of(egui_theme, |s| {
            // SSOT unified typography scale (`<= 11.0` across all text styles).
            s.text_styles
                .insert(egui::TextStyle::Body, egui::FontId::proportional(FONT_BASE));
            s.text_styles.insert(
                egui::TextStyle::Button,
                egui::FontId::proportional(FONT_BASE),
            );
            s.text_styles.insert(
                egui::TextStyle::Heading,
                egui::FontId::proportional(FONT_BASE),
            );
            s.text_styles.insert(
                egui::TextStyle::Monospace,
                egui::FontId::monospace(FONT_MONO),
            );
            s.text_styles.insert(
                egui::TextStyle::Small,
                egui::FontId::proportional(FONT_SMALL),
            );

            let mut scroll = egui::style::ScrollStyle::solid();
            scroll.bar_width = 4.0;
            scroll.floating_width = 4.0;
            scroll.bar_inner_margin = 2.0;
            scroll.bar_outer_margin = 2.0;
            scroll.handle_min_length = 16.0;
            scroll.dormant_background_opacity = 0.0;
            scroll.active_background_opacity = 0.14;
            scroll.dormant_handle_opacity = 0.25;
            scroll.active_handle_opacity = 0.55;
            scroll.interact_handle_opacity = 0.85;
            s.spacing.scroll = scroll;
        });

        let mut style = Style::from_egui(ctx.style_of(egui_theme).as_ref());
        style.tab_bar.height = 22.0;
        style.tab_bar.bg_fill = bar_bg;
        style.tab.tab_body.bg_fill = panel_bg;
        style.tab.active.bg_fill = panel_bg;
        style.tab.focused.bg_fill = panel_bg;
        style.tab.inactive.bg_fill = bar_bg;
        style.tab.hovered.bg_fill = widget_bg;
        style.tab.active.text_color = text_col;
        style.tab.focused.text_color = text_col;
        style.separator.width = 3.0;
        style.separator.color_idle = bar_bg;
        style
    }
}

/// Registers `egui-phosphor` Regular icon glyphs into both proportional and monospace font
/// families so every icon renders crisply with zero Unicode fallbacks.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("phosphor".to_owned());
    ctx.set_fonts(fonts);
}

/// Builds the default `csg-studio`-style 3-column dock layout:
/// `Telemetry` (left) | `Viewport` (center) | `Attributes` (right-top) + `Render & Optics` (right-bottom).
pub fn default_dock_state() -> DockState<DockTab> {
    let mut state = DockState::new(vec![DockTab::Viewport]);
    let surface = state.main_surface_mut();
    let [vp, _left] = surface.split_left(NodeIndex::root(), 0.18, vec![DockTab::Telemetry]);
    let [_vp, right] = surface.split_right(vp, 0.70, vec![DockTab::Attributes]);
    let [_top, _bot] = surface.split_below(right, 0.58, vec![DockTab::Render]);
    state
}

/// SSOT popup style modifier for every [`egui::ComboBox`] so hovered/selected dropdown rows keep
/// exact zero-jitter geometry.
pub(crate) fn combo_popup_style() -> egui::style::StyleModifier {
    egui::style::StyleModifier::from(|style: &mut egui::Style| {
        style.spacing.button_padding = egui::vec2(6.0, 2.0);
        style.spacing.interact_size.y = 18.0;
        for w in [
            &mut style.visuals.widgets.inactive,
            &mut style.visuals.widgets.hovered,
            &mut style.visuals.widgets.active,
            &mut style.visuals.widgets.open,
        ] {
            w.bg_stroke = egui::Stroke::NONE;
            w.expansion = 0.0;
        }
    })
}

/// Full dropdown height clamp matching `csg-studio` so menus expand without artificial 200 px
/// clipping.
pub(crate) fn combo_full_height(ui: &Ui) -> f32 {
    (ui.ctx().content_rect().height() - 64.0).clamp(240.0, 2000.0)
}

/// Accent background tint for active toggle buttons across dark and light themes.
pub(crate) fn active_accent_tint(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(38, 70, 110)
    } else {
        Color32::from_rgb(208, 226, 250)
    }
}

/// Allocates a strictly width-clamped child `Ui` so narrow dock panes never expand horizontally.
pub(crate) fn allocate_clamped_ui<R>(
    ui: &mut Ui,
    desired_size: egui::Vec2,
    layout: Layout,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> R {
    let avail = ui.available_rect_before_wrap();
    let h = if ui.layout().is_horizontal() {
        avail.height().max(desired_size.y)
    } else {
        desired_size.y
    };
    let child_rect = egui::Rect::from_min_size(avail.min, egui::vec2(desired_size.x, h));
    let mut child_ui = ui.new_child(egui::UiBuilder::new().max_rect(child_rect).layout(layout));
    child_ui.set_max_width(desired_size.x);
    let cur_clip = child_ui.clip_rect();
    let horiz_clip = egui::Rect::from_min_max(
        egui::pos2(child_rect.min.x, cur_clip.min.y),
        egui::pos2(child_rect.max.x, cur_clip.max.y),
    );
    child_ui.shrink_clip_rect(horiz_clip);
    let ret = add_contents(&mut child_ui);
    let mut used = child_ui.min_rect();
    used.min.x = child_rect.min.x;
    used.max.x = child_rect.max.x;
    used.min.y = used.min.y.min(child_rect.min.y);
    used.max.y = used.max.y.max(child_rect.min.y + desired_size.y);
    drop(child_ui);
    ui.advance_cursor_after_rect(used);
    ret
}

/// Mutable per-frame UI workspace bundle passed into [`draw_studio_ui`].
pub struct StudioUiCtx<'a> {
    /// Editable base settings (never overwritten by sinusoidal offsets).
    pub base_settings: &'a mut DemoSettings,
    /// Live effective settings for this frame (base + sinusoidal offsets).
    pub live_settings: &'a DemoSettings,
    /// Sinusoidal parameter animator.
    pub animator: &'a mut DemoAnimator,
    /// Persistent DCC Attribute Editor UI state.
    pub attr_state: &'a mut AttrEditorState,
    /// Persistent floating viewport toolbar state.
    pub toolbar_state: &'a mut ToolbarState,
    /// Interactive orbit/fly camera.
    pub camera: &'a mut OrbitFlyCamera,
    /// Active UI theme (mutating triggers style refresh in `main.rs`).
    pub theme: &'a mut UiTheme,
    /// Active `egui` texture id bound to the OptiX / DLSS viewport output.
    pub viewport_tex_id: egui::TextureId,
    /// Window DPI scale factor (`pixels_per_point`).
    pub pixels_per_point: f32,
    /// Read-only render and hardware telemetry snapshot.
    pub telemetry: &'a UiTelemetry<'a>,
}

/// Output captured from one studio UI frame (`actions`, `viewport_hovered`, `viewport_size_px`).
#[derive(Clone, Copy, Debug)]
pub struct StudioUiOutput {
    /// One-shot actions emitted by menus, toolbar, or panels.
    pub actions: UiActions,
    /// `true` when pointer hovers the viewport image and NOT any floating toolbar/popup.
    pub viewport_hovered: bool,
    /// Desired viewport pixel dimensions `(width, height)`.
    pub viewport_size_px: (f32, f32),
    /// Viewport image rect in physical window pixels `(min_x, min_y, width, height)` for
    /// cursor-aware dolly.
    pub viewport_rect_px: Option<(f32, f32, f32, f32)>,
    /// `true` when the user switched [`UiTheme`] this frame.
    pub theme_changed: bool,
}

/// Renders the complete `csg-studio`-style top bar and `egui_dock` workspace.
pub fn draw_studio_ui(
    ui: &mut Ui,
    dock_state: &mut DockState<DockTab>,
    dock_style: &Style,
    ctx_bundle: &mut StudioUiCtx<'_>,
    prev_vp_size: (f32, f32),
) -> StudioUiOutput {
    let mut actions = UiActions::default();
    let mut theme_changed = false;

    // Top studio chrome bar.
    egui::Panel::top("nv_demo_top_bar")
        .exact_size(26.0)
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new(format!("{} nv-demo", ic::CUBE))
                        .strong()
                        .size(FONT_BASE),
                );
                ui.separator();

                let prev_theme = *ctx_bundle.theme;
                egui::ComboBox::from_id_salt("nv_demo_theme_combo")
                    .width(96.0)
                    .height(combo_full_height(ui))
                    .selected_text(format!("{} {}", ic::PALETTE, ctx_bundle.theme.label()))
                    .popup_style(combo_popup_style())
                    .show_ui(ui, |ui| {
                        for &t in &UiTheme::ALL {
                            ui.selectable_value(ctx_bundle.theme, t, t.label());
                        }
                    });
                if *ctx_bundle.theme != prev_theme {
                    theme_changed = true;
                }

                if ui
                    .button(RichText::new(format!("{} Reset Layout", ic::LAYOUT)).size(FONT_BASE))
                    .on_hover_text("Restore default 3-column dock layout")
                    .clicked()
                {
                    actions.reset_dock = true;
                }

                ui.separator();
                let armed = ctx_bundle.animator.active.len();
                let anim_badge = if ctx_bundle.animator.is_running() {
                    format!("{} Anim: {armed} live", ic::WAVE_SINE)
                } else if armed > 0 {
                    format!("{} Anim: {armed} armed", ic::WAVE_SINE)
                } else {
                    format!("{} Anim: idle", ic::WAVE_SINE)
                };
                let anim_col = if ctx_bundle.animator.is_running() {
                    Color32::from_rgb(130, 210, 255)
                } else {
                    ui.visuals().weak_text_color()
                };
                ui.label(
                    RichText::new(anim_badge)
                        .monospace()
                        .size(FONT_MONO)
                        .color(anim_col),
                );

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(ctx_bundle.telemetry.status)
                            .size(FONT_SMALL)
                            .color(ui.visuals().weak_text_color()),
                    );
                });
            });
        });

    let mut viewer = StudioTabViewer {
        ctx: ctx_bundle,
        actions: &mut actions,
        vp_hovered: false,
        vp_size: prev_vp_size,
        vp_rect_px: None,
    };

    DockArea::new(dock_state)
        .style(dock_style.clone())
        .show_leaf_collapse_buttons(false)
        .show_close_buttons(false)
        .show_inside(ui, &mut viewer);

    let vp_hovered = viewer.vp_hovered;
    let vp_size = viewer.vp_size;
    let vp_rect_px = viewer.vp_rect_px;
    StudioUiOutput {
        actions,
        viewport_hovered: vp_hovered,
        viewport_size_px: vp_size,
        viewport_rect_px: vp_rect_px,
        theme_changed,
    }
}

struct StudioTabViewer<'a, 'b> {
    ctx: &'a mut StudioUiCtx<'b>,
    actions: &'a mut UiActions,
    vp_hovered: bool,
    vp_size: (f32, f32),
    vp_rect_px: Option<(f32, f32, f32, f32)>,
}

impl TabViewer for StudioTabViewer<'_, '_> {
    type Tab = DockTab;

    fn id(&mut self, tab: &mut Self::Tab) -> egui::Id {
        egui::Id::new(*tab)
    }

    fn title(&mut self, tab: &mut Self::Tab) -> egui::WidgetText {
        let label = match tab {
            DockTab::Viewport => format!("{} Viewport", ic::MONITOR),
            DockTab::Attributes => format!("{} Attributes", ic::SLIDERS_HORIZONTAL),
            DockTab::Render => format!("{} Render & Optics", ic::APERTURE),
            DockTab::Telemetry => format!("{} Telemetry", ic::GAUGE),
        };
        RichText::new(label).size(FONT_BASE).into()
    }

    fn ui(&mut self, ui: &mut Ui, tab: &mut Self::Tab) {
        match tab {
            DockTab::Viewport => self.draw_viewport_tab(ui),
            DockTab::Attributes => self.draw_attributes_tab(ui),
            DockTab::Render => self.draw_render_tab(ui),
            DockTab::Telemetry => self.draw_telemetry_tab(ui),
        }
    }
}

impl StudioTabViewer<'_, '_> {
    fn draw_viewport_tab(&mut self, ui: &mut Ui) {
        let avail = ui.available_size();
        let ppp = self.ctx.pixels_per_point;
        self.vp_size = ((avail.x * ppp).max(256.0), (avail.y * ppp).max(144.0));

        let resp = ui.add(
            egui::Image::new(egui::load::SizedTexture::new(
                self.ctx.viewport_tex_id,
                avail,
            ))
            .sense(egui::Sense::click_and_drag()),
        );
        let vp_rect = resp.rect;
        self.vp_rect_px = Some((
            vp_rect.min.x * ppp,
            vp_rect.min.y * ppp,
            vp_rect.width() * ppp,
            vp_rect.height() * ppp,
        ));

        let tb = show_viewport_toolbar(
            ui.ctx(),
            vp_rect,
            self.ctx.toolbar_state,
            self.ctx.base_settings,
            self.ctx.animator,
            self.ctx.camera,
            self.ctx.telemetry.ai_caps,
            self.ctx.telemetry.recording,
            self.ctx.telemetry.record_frames,
        );
        self.actions.merge(tb.actions);
        self.vp_hovered = resp.hovered() && !tb.contains_pointer;

        // Bottom-left compact studio HUD pill (clears bottom-docked toolbar automatically).
        let bottom_pad =
            if self.ctx.toolbar_state.edge == crate::viewport_toolbar::ToolbarEdge::Bottom {
                crate::viewport_toolbar::TOOLBAR_THICKNESS + 8.0
            } else {
                8.0
            };
        let tel = self.ctx.telemetry;
        let aov_tag = AOV_LABELS
            .get(self.ctx.base_settings.aov_mode as usize)
            .copied()
            .unwrap_or("Beauty");
        let hdr_tag = if self.ctx.base_settings.hdr_display && tel.hdr_supported {
            "HDR16"
        } else {
            "SDR8"
        };
        let ser_tag = if tel.ser_active { "SER" } else { "NO-SER" };
        let hud_line = format!(
            "{aov_tag} | {}x{} | {hdr_tag} | {} | {ser_tag} | SPP {} | RT {:4.1} fps | UI {:4.1} fps",
            tel.render_w,
            tel.render_h,
            self.ctx.base_settings.ai_mode.label(),
            tel.accum_count,
            tel.rt_fps,
            tel.ui_fps,
        );
        let hud_font = egui::FontId::monospace(FONT_MONO);
        let galley =
            ui.painter()
                .layout_no_wrap(hud_line, hud_font, Color32::from_rgb(228, 234, 244));
        let pill_size = galley.size() + egui::vec2(12.0, 6.0);
        let pill_pos = egui::pos2(
            vp_rect.left() + 8.0,
            vp_rect.bottom() - bottom_pad - pill_size.y,
        );
        let pill_rect = egui::Rect::from_min_size(pill_pos, pill_size);
        if vp_rect.contains_rect(pill_rect) {
            ui.painter().rect_filled(
                pill_rect,
                egui::CornerRadius::same(4),
                Color32::from_rgba_unmultiplied(12, 14, 18, 200),
            );
            ui.painter().galley(
                pill_pos + egui::vec2(6.0, 3.0),
                galley,
                Color32::from_rgb(228, 234, 244),
            );
        }
    }

    fn draw_attributes_tab(&mut self, ui: &mut Ui) {
        egui::Frame::NONE
            .inner_margin(egui::Margin::same(PANEL_MARGIN))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("nv_demo_attr_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let _resp = render_attr_editor(
                            ui,
                            "nv_demo_attr_editor",
                            self.ctx.base_settings,
                            self.ctx.live_settings,
                            self.ctx.animator,
                            self.ctx.attr_state,
                        );
                    });
            });
    }

    fn draw_render_tab(&mut self, ui: &mut Ui) {
        let tel = self.ctx.telemetry;
        let base = &mut *self.ctx.base_settings;
        let animator = &mut *self.ctx.animator;

        egui::Frame::NONE
            .inner_margin(egui::Margin::same(PANEL_MARGIN))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("nv_demo_render_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        section_header(ui, ic::SPARKLE, "OptiX 9 & AI Denoising");
                        row_control(ui, "AI Mode", |ui, w| {
                            egui::ComboBox::from_id_salt("nv_render_ai_mode")
                                .width(w)
                                .height(combo_full_height(ui))
                                .selected_text(base.ai_mode.label())
                                .popup_style(combo_popup_style())
                                .show_ui(ui, |ui| {
                                    for mode in AiMode::ALL {
                                        let ok = tel.ai_caps.supports(mode);
                                        ui.add_enabled_ui(ok, |ui| {
                                            ui.selectable_value(&mut base.ai_mode, mode, mode.label());
                                        });
                                    }
                                });
                        });

                        if base.ai_mode == AiMode::Optix {
                            row_control(ui, "Temporal AI", |ui, _| {
                                ui.checkbox(
                                    &mut base.temporal_denoiser,
                                    if tel.denoiser_temporal_active {
                                        "Active (TemporalAov)"
                                    } else {
                                        "Fallback (Aov)"
                                    },
                                );
                            });
                        }

                        if matches!(base.ai_mode, AiMode::DlssSr | AiMode::DlssRr) {
                            let q_idx = dlss_quality_index(base.dlss_quality);
                            row_control(ui, "DLSS Quality", |ui, w| {
                                egui::ComboBox::from_id_salt("nv_render_dlss_q")
                                    .width(w)
                                    .height(combo_full_height(ui))
                                    .selected_text(DLSS_QUALITY_MODES[q_idx].label)
                                    .popup_style(combo_popup_style())
                                    .show_ui(ui, |ui| {
                                        for m in &DLSS_QUALITY_MODES {
                                            ui.selectable_value(
                                                &mut base.dlss_quality,
                                                m.id,
                                                m.label,
                                            );
                                        }
                                    });
                            });
                            if base.ai_mode == AiMode::DlssSr {
                                anim_slider_row(
                                    ui,
                                    "DLSS Sharp",
                                    "dlss_sharpness",
                                    &mut base.dlss_sharpness,
                                    self.ctx.live_settings.dlss_sharpness,
                                    0.0..=1.0,
                                    animator,
                                );
                            }
                        }

                        row_control(ui, "OptiX 9 SER", |ui, _| {
                            ui.add_enabled(
                                tel.ser_supported,
                                egui::Checkbox::new(
                                    &mut base.enable_ser,
                                    if tel.ser_supported {
                                        "Shader Execution Reordering"
                                    } else {
                                        "Not supported by driver"
                                    },
                                ),
                            );
                        });
                        row_control(ui, "Shadows", |ui, _| {
                            ui.checkbox(&mut base.enable_shadows, "Direct sun shadow rays");
                        });
                        row_control(ui, "HDR scRGB", |ui, _| {
                            ui.add_enabled(
                                tel.hdr_supported,
                                egui::Checkbox::new(
                                    &mut base.hdr_display,
                                    if tel.hdr_supported {
                                        "FP16 native HDR output"
                                    } else {
                                        "SDR swapchain only"
                                    },
                                ),
                            );
                        });
                        row_u32_slider(ui, "SPP / Launch", &mut base.spp, 1..=8);
                        row_u32_slider(ui, "Max Bounces", &mut base.bounces, 1..=8);
                        if !base.dlss_active() {
                            row_f32_slider(ui, "Render Scale", &mut base.render_scale, 0.5..=1.5, 2, "x");
                        }

                        row_control(ui, "Split A/B", |ui, _| {
                            ui.checkbox(&mut base.split_compare, "Denoised left vs raw right");
                        });
                        if base.split_compare {
                            anim_slider_row(
                                ui,
                                "Split Pos",
                                "split_x",
                                &mut base.split_x,
                                self.ctx.live_settings.split_x,
                                0.05..=0.95,
                                animator,
                            );
                        }

                        ui.add_space(6.0);
                        section_header(ui, ic::FILM_STRIP, "Capture & NVRTC Hot-Reload");
                        row_control(ui, "MP4 Codec", |ui, _| {
                            ui.checkbox(&mut base.video_hdr_pq, "HDR10 PQ10 HEVC (10-bit)");
                        });
                        row_u32_slider(ui, "Video FPS", &mut base.video_fps, 24..=60);

                        ui.add_space(3.0);
                        let btn_w = ((ui.available_width() - 8.0) / 3.0).max(56.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if ui
                                .add_sized(
                                    [btn_w, 22.0],
                                    egui::Button::new(format!("{} PNG", ic::CAMERA)),
                                )
                                .on_hover_text("Save viewport still as PNG (P)")
                                .clicked()
                            {
                                self.actions.save_png = true;
                            }
                            if ui
                                .add_sized(
                                    [btn_w, 22.0],
                                    egui::Button::new(format!("{} nvJPEG", ic::IMAGE)),
                                )
                                .on_hover_text("Encode JPEG on GPU via nvJPEG (J)")
                                .clicked()
                            {
                                self.actions.save_jpeg = true;
                            }
                            let rec_btn = if tel.recording {
                                egui::Button::new(
                                    RichText::new(format!("{} Stop", ic::STOP))
                                        .color(Color32::WHITE),
                                )
                                .fill(Color32::from_rgb(176, 42, 50))
                                .stroke(egui::Stroke::new(1.0, Color32::from_rgb(235, 96, 104)))
                            } else {
                                egui::Button::new(format!("{} MP4", ic::RECORD))
                            };
                            if ui
                                .add_sized([btn_w, 22.0], rec_btn)
                                .on_hover_text("Toggle hardware NVENC MP4 recording (V)")
                                .clicked()
                            {
                                self.actions.toggle_record = true;
                            }
                        });
                        ui.add_space(3.0);
                        if ui
                            .add_sized(
                                [ui.available_width(), 22.0],
                                egui::Button::new(format!(
                                    "{} Hot-Reload raytracer.cu (F5)",
                                    ic::ARROWS_CLOCKWISE
                                )),
                            )
                            .on_hover_text("Recompile shaders/raytracer.cu via NVRTC without restart")
                            .clicked()
                        {
                            self.actions.reload_shader = true;
                        }

                        ui.add_space(6.0);
                        section_header(ui, ic::VIDEO_CAMERA, "Camera");
                        let mut cur_mode = self.ctx.camera.mode();
                        row_control(ui, "Nav Mode", |ui, w| {
                            egui::ComboBox::from_id_salt("nv_cam_nav_mode")
                                .width(w)
                                .height(combo_full_height(ui))
                                .selected_text(format!(
                                    "{} {}",
                                    nav_mode_icon(cur_mode),
                                    cur_mode.label()
                                ))
                                .popup_style(combo_popup_style())
                                .show_ui(ui, |ui| {
                                    for mode in NavMode::ALL {
                                        ui.selectable_value(
                                            &mut cur_mode,
                                            mode,
                                            format!("{} {}", nav_mode_icon(mode), mode.label()),
                                        );
                                    }
                                })
                                .response
                                .on_hover_text(
                                    "Orbit: turntable + RMB fly | FreeFly: level drone (WASD/Space/C) | Spaceflight: 6-DOF quat + Q/E roll",
                                );
                        });
                        if cur_mode != self.ctx.camera.mode() {
                            self.ctx.camera.set_mode(cur_mode);
                        }

                        row_control(ui, "Scheme", |ui, w| {
                            egui::ComboBox::from_id_salt("nv_cam_scheme")
                                .width(w)
                                .height(combo_full_height(ui))
                                .selected_text(format!(
                                    "{} {}",
                                    nav_scheme_icon(self.ctx.camera.scheme),
                                    self.ctx.camera.scheme.label()
                                ))
                                .popup_style(combo_popup_style())
                                .show_ui(ui, |ui| {
                                    for scheme in NavScheme::ALL {
                                        ui.selectable_value(
                                            &mut self.ctx.camera.scheme,
                                            scheme,
                                            format!(
                                                "{} {}",
                                                nav_scheme_icon(scheme),
                                                scheme.label()
                                            ),
                                        );
                                    }
                                })
                                .response
                                .on_hover_text(
                                    "Studio: LMB orbit, MMB pan, RMB fly, Wheel dolly | Maya: Alt+LMB orbit, Alt+MMB/MMB pan, Alt+RMB dolly, RMB fly",
                                );
                        });

                        row_control(ui, "Feel", |ui, w| {
                            egui::ComboBox::from_id_salt("nv_cam_feel")
                                .width(w)
                                .height(combo_full_height(ui))
                                .selected_text(format!(
                                    "{} {}",
                                    nav_feel_icon(self.ctx.camera.feel),
                                    self.ctx.camera.feel.label()
                                ))
                                .popup_style(combo_popup_style())
                                .show_ui(ui, |ui| {
                                    for feel in NavFeel::ALL {
                                        ui.selectable_value(
                                            &mut self.ctx.camera.feel,
                                            feel,
                                            format!("{} {}", nav_feel_icon(feel), feel.label()),
                                        );
                                    }
                                })
                                .response
                                .on_hover_text(
                                    "Exponential damping: Crisp (snappy), Smooth (studio default), Cinematic (heavy glide)",
                                );
                        });

                        row_f32_slider(
                            ui,
                            "FOV",
                            &mut self.ctx.camera.fov_y_deg,
                            15.0..=110.0,
                            1,
                            " deg",
                        );
                        row_f32_slider(
                            ui,
                            "Fly Speed",
                            &mut self.ctx.camera.move_speed,
                            0.1..=64.0,
                            2,
                            " m/s",
                        );
                        stat_row(
                            ui,
                            "Eye",
                            &format!(
                                "{:5.2}, {:5.2}, {:5.2}",
                                self.ctx.camera.eye.x, self.ctx.camera.eye.y, self.ctx.camera.eye.z
                            ),
                        );
                        stat_row(
                            ui,
                            "Target",
                            &format!(
                                "{:5.2}, {:5.2}, {:5.2}",
                                self.ctx.camera.target.x,
                                self.ctx.camera.target.y,
                                self.ctx.camera.target.z
                            ),
                        );
                        ui.add_space(3.0);
                        if ui
                            .add_sized(
                                [ui.available_width(), 22.0],
                                egui::Button::new(format!("{} Reset Camera (F)", ic::HOUSE)),
                            )
                            .on_hover_text(
                                "Reset camera to hero framing (F / Home / R) | WASD move, Space up, C down, Shift fast, Ctrl slow",
                            )
                            .clicked()
                        {
                            self.actions.reset_camera = true;
                        }
                    });
            });
    }

    fn draw_telemetry_tab(&mut self, ui: &mut Ui) {
        let tel = self.ctx.telemetry;
        egui::Frame::NONE
            .inner_margin(egui::Margin::same(PANEL_MARGIN))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("nv_demo_telemetry_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        section_header(ui, ic::CPU, "Hardware (NVML / CUPTI)");
                        stat_row(ui, "GPU", &tel.gpu.gpu_name);
                        stat_row(
                            ui,
                            "VRAM",
                            &format!("{} / {} MiB", tel.gpu.vram_used_mib, tel.gpu.vram_total_mib),
                        );
                        stat_row(ui, "GPU Util", &format!("{:3}%", tel.gpu.util_gpu));
                        stat_row(ui, "Temp", &format!("{:3} C", tel.gpu.temp_c));
                        stat_row(ui, "Power", &format!("{:5.1} W", tel.gpu.power_w));
                        stat_row(ui, "GPU Clock", &format!("{:4} MHz", tel.gpu.gpu_clock_mhz));
                        stat_row(ui, "Mem Clock", &format!("{:4} MHz", tel.gpu.mem_clock_mhz));
                        stat_row(ui, "CUPTI", &tel.gpu.cupti_status);
                        stat_row(ui, "NGX", &tel.gpu.ngx_status);
                        if tel.gpu.cupti_kernel_us > 0.0 {
                            stat_row(
                                ui,
                                "CUPTI Kernel",
                                &format!("{:6.1} us", tel.gpu.cupti_kernel_us),
                            );
                        }

                        ui.add_space(6.0);
                        section_header(ui, ic::TIMER, "GPU Frame Passes");
                        let t = tel.timings;
                        let total_gpu_ms = t.rt_cores_ms.latest()
                            + t.tensor_cores_ms.latest()
                            + t.cuda_compute_ms.latest();
                        stat_row(
                            ui,
                            "RT Cores",
                            &format!("{:5.2} ms", t.rt_cores_ms.latest()),
                        );
                        stat_row(
                            ui,
                            "Tensor Cores",
                            &format!("{:5.2} ms", t.tensor_cores_ms.latest()),
                        );
                        stat_row(
                            ui,
                            "CUDA Compute",
                            &format!("{:5.2} ms", t.cuda_compute_ms.latest()),
                        );
                        stat_row(
                            ui,
                            "cuFFT Bloom",
                            &format!("{:5.2} ms", t.bloom_ms.latest()),
                        );
                        stat_row(ui, "Tonemap", &format!("{:5.2} ms", t.tonemap_ms.latest()));
                        stat_row(ui, "Total GPU", &format!("{:5.2} ms", total_gpu_ms));
                        stat_row(ui, "RT FPS", &format!("{:5.1} fps", tel.rt_fps));
                        stat_row(ui, "UI FPS", &format!("{:5.1} fps", tel.ui_fps));

                        ui.add_space(6.0);
                        section_header(ui, ic::CHART_LINE, "Timelines");
                        sparkline(
                            ui,
                            "RT Cores (ms)",
                            &t.rt_cores_ms,
                            Color32::from_rgb(96, 185, 255),
                        );
                        sparkline(
                            ui,
                            "Tensor Cores (ms)",
                            &t.tensor_cores_ms,
                            Color32::from_rgb(166, 209, 137),
                        );
                        sparkline(
                            ui,
                            "CUDA Compute (ms)",
                            &t.cuda_compute_ms,
                            Color32::from_rgb(245, 189, 102),
                        );
                        sparkline(ui, "FPS", &t.fps, Color32::from_rgb(200, 152, 245));
                    });
            });
    }
}

fn section_header(ui: &mut Ui, icon: &str, title: &str) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{icon} {title}"))
                .strong()
                .size(FONT_BASE)
                .color(if ui.visuals().dark_mode {
                    Color32::from_rgb(166, 209, 137)
                } else {
                    Color32::from_rgb(38, 125, 65)
                }),
        );
    });
    ui.separator();
}

fn row_control(ui: &mut Ui, label: &str, add_ctrl: impl FnOnce(&mut Ui, f32)) {
    let total_w = ui.available_width().max(1.0);
    let row_h = ROW_H + 6.0;
    allocate_clamped_ui(
        ui,
        egui::vec2(total_w, row_h),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let lw = CTRL_LABEL_W.min((total_w * 0.40).max(56.0));
            ui.add_sized(
                [lw, row_h],
                egui::Label::new(RichText::new(label).size(FONT_BASE)).truncate(),
            );
            let ctrl_w = (total_w - lw - 6.0).max(48.0);
            add_ctrl(ui, ctrl_w);
        },
    );
}

fn row_u32_slider(ui: &mut Ui, label: &str, value: &mut u32, range: std::ops::RangeInclusive<u32>) {
    row_control(ui, label, |ui, ctrl_w| {
        let val_w = VAL_W.min(ctrl_w * 0.45);
        let sl_w = (ctrl_w - val_w - 4.0).max(24.0);
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.spacing_mut().slider_width = sl_w;
        ui.add(egui::Slider::new(value, range.clone()).show_value(false));
        ui.add_sized(
            [val_w, ROW_H + 2.0],
            egui::DragValue::new(value).range(range).speed(0.25),
        );
    });
}

fn row_f32_slider(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    decimals: usize,
    suffix: &str,
) {
    row_control(ui, label, |ui, ctrl_w| {
        let val_w = VAL_W.min(ctrl_w * 0.45);
        let sl_w = (ctrl_w - val_w - 4.0).max(24.0);
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.spacing_mut().slider_width = sl_w;
        ui.add(egui::Slider::new(value, range.clone()).show_value(false));
        ui.add_sized(
            [val_w, ROW_H + 2.0],
            egui::DragValue::new(value)
                .range(range)
                .speed(0.02)
                .fixed_decimals(decimals)
                .suffix(suffix),
        );
    });
}

fn anim_slider_row(
    ui: &mut Ui,
    label: &str,
    anim_key: &str,
    base_val: &mut f32,
    live_val: f32,
    range: std::ops::RangeInclusive<f32>,
    animator: &mut DemoAnimator,
) {
    let armed = animator.is_active(anim_key);
    let oscillating = armed && animator.is_running();
    row_control(ui, label, |ui, ctrl_w| {
        let val_w = VAL_W.min(ctrl_w * 0.42);
        let sl_w = (ctrl_w - val_w - ANIM_BTN_W - 8.0).max(24.0);
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.spacing_mut().slider_width = sl_w;
        let sl_resp = ui.add(egui::Slider::new(base_val, range.clone()).show_value(false));
        if oscillating {
            let min = *range.start();
            let max = *range.end();
            if (max - min).abs() > 1e-9 {
                let t = ((live_val - min) / (max - min)).clamp(0.0, 1.0);
                let r = sl_resp.rect.shrink2(egui::vec2(6.0, 2.0));
                let x = egui::lerp(r.left()..=r.right(), t);
                ui.painter().line_segment(
                    [egui::pos2(x, r.top()), egui::pos2(x, r.bottom())],
                    egui::Stroke::new(2.0, Color32::from_rgb(110, 215, 255)),
                );
            }
        }
        let mut shown = if oscillating { live_val } else { *base_val };
        if ui
            .add_sized(
                [val_w, ROW_H + 2.0],
                egui::DragValue::new(&mut shown)
                    .range(range)
                    .speed(0.01)
                    .fixed_decimals(2),
            )
            .changed()
        {
            *base_val = shown;
        }
        let mut btn = egui::Button::new(RichText::new(ic::WAVE_SINE).size(FONT_MONO))
            .min_size(egui::vec2(ANIM_BTN_W, ROW_H + 2.0));
        if armed {
            btn = btn
                .fill(active_accent_tint(ui))
                .stroke(egui::Stroke::new(1.0, ui.visuals().selection.stroke.color));
        }
        if ui
            .add_sized([ANIM_BTN_W, ROW_H + 2.0], btn)
            .on_hover_text(format!("Toggle sinusoidal animation for '{label}'"))
            .clicked()
        {
            animator.toggle(anim_key);
        }
    });
}

fn stat_row(ui: &mut Ui, label: &str, value: &str) {
    let total_w = ui.available_width().max(1.0);
    let h = 16.0;
    allocate_clamped_ui(
        ui,
        egui::vec2(total_w, h),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.label(
                RichText::new(label)
                    .size(FONT_BASE)
                    .color(ui.visuals().weak_text_color()),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(value).monospace().size(FONT_MONO));
            });
        },
    );
}

fn sparkline(ui: &mut Ui, title: &str, ring: &RingBuffer<HISTORY_LEN>, color: Color32) {
    let w = ui.available_width().max(40.0);
    let (min_v, max_raw) = ring.min_max();
    stat_row(
        ui,
        title,
        &format!("{:5.2} ({:.1}..{:.1})", ring.latest(), min_v, max_raw),
    );
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, 28.0), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    ui.painter().rect_filled(
        rect,
        egui::CornerRadius::same(2),
        ui.visuals().extreme_bg_color,
    );
    let n = ring.len();
    if n < 2 {
        return;
    }
    let max_v = max_raw.max(1e-3);
    let inner = rect.shrink(2.0);
    let mut pts = Vec::with_capacity(n);
    for (i, v) in ring.iter().enumerate() {
        let tx = i as f32 / (n - 1) as f32;
        let ty = (v.clamp(0.0, max_v) / max_v).clamp(0.0, 1.0);
        let x = egui::lerp(inner.left()..=inner.right(), tx);
        let y = egui::lerp(inner.bottom()..=inner.top(), ty);
        if x.is_finite() && y.is_finite() {
            pts.push(egui::pos2(x, y));
        }
    }
    if pts.len() >= 2 {
        ui.painter()
            .add(egui::Shape::line(pts, egui::Stroke::new(1.3, color)));
    }
    ui.add_space(3.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_themes_configure_unified_text_styles_at_or_below_11pt() {
        for theme in UiTheme::ALL {
            let ctx = egui::Context::default();
            let dock_style = theme.apply(&ctx);
            assert!(
                dock_style.tab_bar.height <= 24.0,
                "theme {theme:?} tab bar height must stay compact"
            );
            let egui_theme = if theme == UiTheme::Light {
                egui::Theme::Light
            } else {
                egui::Theme::Dark
            };
            let style = ctx.style_of(egui_theme);
            for (kind, font_id) in &style.text_styles {
                assert!(
                    font_id.size <= FONT_BASE,
                    "theme {theme:?} TextStyle::{kind:?} has size {} > {FONT_BASE}",
                    font_id.size
                );
            }
            assert_eq!(style.text_styles[&egui::TextStyle::Body].size, FONT_BASE);
            assert_eq!(style.text_styles[&egui::TextStyle::Button].size, FONT_BASE);
            assert_eq!(style.text_styles[&egui::TextStyle::Heading].size, FONT_BASE);
            assert_eq!(
                style.text_styles[&egui::TextStyle::Monospace].size,
                FONT_MONO
            );
            assert_eq!(style.text_styles[&egui::TextStyle::Small].size, FONT_SMALL);
        }
    }
}
