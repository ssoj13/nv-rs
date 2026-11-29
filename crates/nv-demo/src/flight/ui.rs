//! Native `egui` dock UI for the unified **Flight** studio panel (`nv-demo`).
//!
//! **What.** Renders [`ui_flight_panel`] combining a non-scrolling pinned **Deck** (Now Playing,
//! 3D `FlightPath` overlay toggle, live speed/time-scale pill, interactive shot/cut/chase
//! scrubber, phosphor transport controls, and zero-jump `Record MP4` / `Record EXV` buttons with
//! active EXV Media Router summary) above a 2-mode segmented bar (`Generate | Playlist`) and an
//! independently scrolled body (`dock_scroll_id`).
//! **Why.** Replaces the former split `Flight Lab` / `Flight Player` tabs with one cohesive,
//! duplication-free workflow: artists generate or build tracks, click Contact Sheet shots, scrub,
//! tune `RailRig` & `camera-guide-rs` dynamics, manage playlists, and record without tab
//! ping-pong or duplicate controls (`Cam Smooth`, global `Time Scale` slider, `Scene`, and live
//! CSG/LOD/RT rows remain single-source-of-truth in `Camera & Stats`).
//! **How.** Takes [`FlightUiArgs`], emits typed [`FlightCommand`] actions via `args.on_command`,
//! reuses `crate::ui`'s canonical theme/layout primitives (`collapsing_section`,
//! `prop_row_labeled`, `slider_drag_value`, `stat_row`, `equal_grid`, `allocate_clamped_ui`,
//! `dock_scroll_id`, `record_toggle_btn`, `active_accent_tint`, `hdr_amber_tint`, `ROW_H`,
//! `VAL_W`), and enforces uniform right-edge alignment, font-measured columns, 100% Phosphor
//! icons, and mandatory hover tooltips across every interactive control.
//! **Uses.** `camera`, `egui`, `egui_phosphor`, `flight_navigator`, `crate::ui`, `crate::flight`,
//! `crate::flight_stats`, `crate::exv_export`, `crate::is_counters`, `crate::renderer`.
//! **Used by.** `crate::ui` (`DockTab::Flight`).

use std::ops::RangeInclusive;

use camera::CameraPose;
use egui::{Align, Color32, FontId, Layout, Pos2, Rect, RichText, Sense, Stroke, Ui};
use egui_phosphor::regular as ic;
use flight_navigator::camera_guide::RATIO_TOL;
use flight_navigator::fnav_core::{
    LibrarySource, Move, PlaylistTransition, ProfileKind, RepeatMode, Segment, Track,
};
use flight_navigator::fnav_plan::{HandoverKind, Mode, RailPlan};

use crate::exv_export::{ExvProfile, ExvRouting};
use crate::flight::convert::limit_term_label;
use crate::flight::lab::{DynamicsCurvePlot, LAB_DURATION_MAX_S, LAB_DURATION_MIN_S, LabMode};
use crate::flight::player::{FlightRigCameraMode, PlayerState, TrackOrigin};
use crate::flight::{
    FlightCommand, FlightLibraryFilter, FlightPanelTab, FlightWorkspace, PlaylistRecordFormat,
};
use crate::flight_stats::{FlightStats, HIST_BINS, LoopPoint};
use crate::is_counters::{IsCounts, IsGroup};
use crate::renderer::{TIME_SCALE_MAX, TIME_SCALE_MIN};
use crate::ui::{
    ROW_H, VAL_W, active_accent_tint, allocate_clamped_ui, collapsing_section, dock_scroll_id,
    equal_grid, fmt_into, hdr_amber_tint, prop_row, prop_row_labeled, record_toggle_btn,
    slider_drag_value, stat_row,
};

/// Extra-small vertical/horizontal gap between related rows or controls.
const GAP_XS: f32 = 2.0;
/// Standard horizontal/vertical gap between sibling controls.
const GAP_SM: f32 = 4.0;
/// Height of the `camera-guide-rs` speed/cap/bank dynamics graph.
const DYNAMICS_GRAPH_H: f32 = 76.0;
/// Height of the Flight stats RT curve graph.
const STATS_GRAPH_H: f32 = 58.0;
/// Height of the interactive timeline scrubber bar.
const PROGRESS_BAR_H: f32 = 20.0;
/// Standard button height matching `crate::ui::equal_grid`.
const BTN_H: f32 = ROW_H + 2.0;
/// Standard height of single-line list rows (keyframes, playlist queue, library browser).
const LIST_ROW_H: f32 = ROW_H + 4.0;
/// Font size for compact monospace metadata columns (durations, indices, playlist counts).
const MONO_META_FONT: f32 = 10.0;
/// Font size for Contact Sheet shot rows and secondary badges.
const SHOT_FONT: f32 = 10.5;
/// Font size for primary list item titles.
const TITLE_FONT: f32 = 11.0;
/// Font size for compact Phosphor action icons inside list rows.
const ICON_BTN_FONT: f32 = 11.0;
/// Minimum allowed duration for manual keyframe tracks (seconds).
const MANUAL_DURATION_MIN_S: f32 = 2.0;

/// Shared arguments passed by `crate::ui` into [`ui_flight_panel`].
pub struct FlightUiArgs<'a> {
    /// Single source of truth holding player, lab, active sub-tab, and library filter state.
    pub workspace: &'a mut FlightWorkspace,
    /// Accumulated per-frame flight performance statistics.
    pub flight_stats: &'a mut FlightStats,
    /// True when a CSG world scene (`csg_mode != 0`) is active; Auto-Plan requires CSG geometry.
    pub is_csg_scene: bool,
    /// Latest OptiX ray-tracing frame time (ms), used only when `is_counters` is enabled.
    pub rt_ms: f32,
    /// Debug intersection-counter toggle.
    pub is_counters: &'a mut bool,
    /// Latest counted intersection totals (when `is_counters` is enabled).
    pub last_is_counts: Option<&'a IsCounts>,
    /// Current viewport camera pose (used for manual keyframe capture).
    pub cur_pose: CameraPose,
    /// Whether MP4 video recording is currently active.
    pub is_recording: bool,
    /// Total frames captured by the active MP4 video recorder.
    pub record_frames: u64,
    /// Whether multi-AOV `.exv` stream recording is currently active.
    pub is_recording_exv: bool,
    /// Total frames encoded by the active `.exv` stream recorder.
    pub exv_encoded_frames: u64,
    /// Active `.exv` compression profile (displayed in playlist EXV tooltips).
    pub exv_profile: ExvProfile,
    /// Active EXV Media Router configuration (read-only summary & tooltip in the Deck).
    pub exv_routing: ExvRouting,
    /// Global simulation time scale edited via the compact inline Deck speed pill.
    pub time_scale: &'a mut f32,
    /// True when the viewport 3D `FlightPath` overlay is currently visible.
    pub flight_path_overlay_on: bool,
    /// Reusable text formatting scratch buffer.
    pub label_buf: &'a mut String,
    /// Callback emitting [`FlightCommand`] actions to `AppBus`.
    pub on_command: &'a mut dyn FnMut(FlightCommand),
    /// Callback toggling the 3D viewport `FlightPath` overlay in SSOT with the Viewport toolbar.
    pub on_toggle_flight_path_overlay: &'a mut dyn FnMut(),
    /// Callback requesting Flight stats CSV export.
    pub on_export_flight_csv: &'a mut dyn FnMut(),
    /// Callback jumping the viewport camera directly to a pose.
    pub on_seek_pose: &'a mut dyn FnMut(CameraPose),
}

/// Renders the unified **Flight** dock panel:
/// 1. Non-scrolling pinned **Deck** (Now Playing + `FlightPath` overlay toggle + inline `time_scale`
///    + scrubber + transport + zero-jump `Record MP4 / EXV` + EXV route summary).
/// 2. Non-scrolling 2-mode segmented bar (`Generate | Playlist`).
/// 3. Scrollable mode body (`dock_scroll_id("flight_panel_scroll")`).
/// 4. Single unified status footer when non-empty.
pub fn ui_flight_panel(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let sc = ui.spacing().scroll;
    let bar_reserve = sc.bar_outer_margin + sc.bar_width + sc.bar_inner_margin + 2.0;
    let header_w = (ui.available_width() - bar_reserve).max(120.0);

    // Pinned header: compact Deck + 2-mode segmented bar.
    allocate_clamped_ui(
        ui,
        egui::vec2(header_w, 0.0),
        Layout::top_down(Align::Min),
        |ui| {
            ui.set_width(header_w);
            ui_flight_pinned_deck(ui, args);
            ui.add_space(GAP_SM);
            ui_flight_mode_bar(ui, args);
            ui.add_space(GAP_XS);
        },
    );

    // Independently scrolled mode body so the pinned Deck never scrolls out of reach.
    dock_scroll_id(ui, "flight_panel_scroll", |ui| {
        match args.workspace.panel_tab {
            FlightPanelTab::Generate => ui_flight_generate_mode(ui, args),
            FlightPanelTab::Playlist => ui_flight_playlist_mode(ui, args),
        }
        status_footer(ui, args.workspace.active_status_msg());
    });
}

// ---------------------------------------------------------------------------
// Pinned Compact Deck & Mode Switcher
// ---------------------------------------------------------------------------

/// Renders the non-scrolling compact Flight Deck (Now Playing, 3D `FlightPath` toggle, inline
/// `Time Scale`, interactive scrubber, 6-icon transport, and zero-jump Playlist Record row).
fn ui_flight_pinned_deck(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    ui_deck_now_playing(ui, args);
    ui.add_space(GAP_XS);
    ui_player_progress_bar(ui, args);
    ui.add_space(GAP_XS);
    ui_player_transport_row(ui, args);
    ui.add_space(GAP_XS);
    ui_player_record_row(ui, args);
}

/// Renders the compact 2-row Now Playing card with `FlightPath` 3D overlay toggle, conditional
/// quick `Eject`, monospace timecode, inline `Time Scale` pill, and live speed/bank telemetry.
fn ui_deck_now_playing(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let dark = ui.visuals().dark_mode;
    let card_bg = ui.visuals().faint_bg_color;
    let card_stroke = ui.visuals().widgets.noninteractive.bg_stroke;
    let accent = active_accent_tint(ui);
    let accent_stroke = Stroke::new(1.0, ui.visuals().selection.stroke.color);

    let (state_lbl, state_col) = match &args.workspace.player.state {
        PlayerState::Playing { .. } => (
            "PLAY",
            if dark {
                Color32::from_rgb(92, 198, 108)
            } else {
                Color32::from_rgb(32, 138, 56)
            },
        ),
        PlayerState::Paused { .. } => ("PAUSE", ui.visuals().warn_fg_color),
        PlayerState::Transition { .. } => ("XFER", ui.visuals().selection.stroke.color),
        PlayerState::Loading { .. } => ("LOAD", ui.visuals().warn_fg_color),
        PlayerState::Idle => ("IDLE", ui.visuals().weak_text_color()),
    };

    let active_title = args.workspace.player.active_title().to_owned();
    let origin_lbl = args
        .workspace
        .player
        .active_slot()
        .map_or("Empty", |s| s.origin.label());
    let cur_t = args.workspace.player.time_s;
    let dur = args.workspace.player.duration_s();
    let rig_active = args.workspace.player.is_rig_active();
    let active_chase = args.workspace.player.last_active_chase;
    let last_speed_mps = args.workspace.player.last_speed_mps;
    let last_bank_deg = args.workspace.player.last_bank_rad.to_degrees();

    egui::Frame::NONE
        .fill(card_bg)
        .stroke(card_stroke)
        .corner_radius(3.0)
        .inner_margin(egui::Margin::symmetric(5, 4))
        .show(ui, |ui| {
            let row_w = ui.available_width().max(80.0);
            let btn_w = icon_btn_w(ui);
            let origin_tag = fmt_into(args.label_buf, format_args!("[{origin_lbl}]")).to_owned();
            let badge_font = FontId::proportional(9.5);
            let origin_w = text_width(ui, &origin_tag, &badge_font);
            let state_w = text_width(ui, state_lbl, &badge_font);
            let eject_slot_w = if rig_active { btn_w + GAP_SM } else { 0.0 };
            let right_w = (origin_w + GAP_SM + state_w + GAP_SM + btn_w + eject_slot_w + 4.0)
                .min(row_w * 0.68);
            let title_w = (row_w - right_w - GAP_SM).max(32.0);

            allocate_clamped_ui(
                ui,
                egui::vec2(row_w, BTN_H),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = GAP_SM;
                    allocate_clamped_ui(
                        ui,
                        egui::vec2(title_w, BTN_H),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&active_title).size(11.5).strong(),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&active_title);
                        },
                    );
                    allocate_clamped_ui(
                        ui,
                        egui::vec2(right_w, BTN_H),
                        Layout::right_to_left(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = GAP_SM;
                            // 3D FlightPath trajectory overlay quick-toggle (SSOT with Viewport toolbar).
                            let ov_on = args.flight_path_overlay_on;
                            let mut ov_btn = egui::Button::new(
                                RichText::new(ic::PATH).size(ICON_BTN_FONT),
                            );
                            if ov_on {
                                ov_btn = ov_btn.fill(accent).stroke(accent_stroke);
                            }
                            let prev_pad = ui.spacing().button_padding;
                            ui.spacing_mut().button_padding = egui::vec2(2.0, 0.0);
                            if ui
                                .add_sized([btn_w, BTN_H], ov_btn)
                                .on_hover_text(if ov_on {
                                    "Hide 3D FlightPath trajectory overlay in the viewport."
                                } else {
                                    "Show 3D FlightPath trajectory overlay in the viewport (enables master Overlay)."
                                })
                                .clicked()
                            {
                                (args.on_toggle_flight_path_overlay)();
                            }
                            if rig_active {
                                let warn_col = ui.visuals().warn_fg_color;
                                let eject_btn = egui::Button::new(
                                    RichText::new(ic::EJECT).size(ICON_BTN_FONT),
                                )
                                .fill(warn_col.gamma_multiply(0.28))
                                .stroke(Stroke::new(1.0, warn_col));
                                if ui
                                    .add_sized([btn_w, BTN_H], eject_btn)
                                    .on_hover_text(
                                        "Eject from Drone RailRig into free camera at current pose (Esc).",
                                    )
                                    .clicked()
                                {
                                    (args.on_command)(FlightCommand::RigEject);
                                }
                            }
                            ui.spacing_mut().button_padding = prev_pad;
                            ui.label(
                                RichText::new(state_lbl)
                                    .size(9.5)
                                    .strong()
                                    .color(state_col),
                            );
                            ui.label(RichText::new(origin_tag).size(9.5).weak());
                        },
                    );
                },
            );

            ui.add_space(GAP_XS);
            // Row 2: timecode | right-aligned inline Time Scale drag-pill + speed/bank + chase badge.
            let speed_w = (mono_chars_w(ui, MONO_META_FONT, 5) + 10.0).max(42.0);
            allocate_clamped_ui(
                ui,
                egui::vec2(row_w, ROW_H + 2.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = GAP_SM;
                    let time_txt = fmt_into(
                        args.label_buf,
                        format_args!("{} / {}", format_mmss(cur_t), format_mmss(dur)),
                    );
                    ui.label(RichText::new(time_txt).monospace().size(SHOT_FONT).strong());

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = GAP_SM;
                        // Compact inline Time Scale drag pill (SSOT with Camera & Stats -> Time Scale).
                        let ts_resp = allocate_clamped_ui(
                            ui,
                            egui::vec2(speed_w, ROW_H + 1.0),
                            Layout::centered_and_justified(egui::Direction::LeftToRight),
                            |ui| {
                                let font = FontId::monospace(MONO_META_FONT);
                                let style = ui.style_mut();
                                style.drag_value_text_style = egui::TextStyle::Monospace;
                                style.override_text_style = Some(egui::TextStyle::Monospace);
                                style.override_font_id = Some(font.clone());
                                style.text_styles.insert(egui::TextStyle::Monospace, font);
                                style.spacing.button_padding.x = 2.0;
                                style.spacing.interact_size.x = speed_w;
                                ui.add(
                                    egui::DragValue::new(args.time_scale)
                                        .range(TIME_SCALE_MIN..=TIME_SCALE_MAX)
                                        .speed(0.02)
                                        .fixed_decimals(2)
                                        .suffix("x"),
                                )
                            },
                        );
                        sanitize_f32(args.time_scale, TIME_SCALE_MIN, TIME_SCALE_MAX, 1.0);
                        ts_resp.on_hover_text(
                            "Playback & simulation time scale (shared with Camera & Stats -> Time Scale; double-click to edit, 1.00x = real time).",
                        );

                        if active_chase {
                            ui.label(
                                RichText::new(format!("{} CHASE", ic::LIGHTNING))
                                    .size(9.5)
                                    .strong()
                                    .color(ui.visuals().warn_fg_color),
                            );
                        }
                        let kin_txt = fmt_into(
                            args.label_buf,
                            format_args!("{last_speed_mps:.1} m/s | {last_bank_deg:.0} deg"),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(kin_txt)
                                    .monospace()
                                    .size(MONO_META_FONT)
                                    .weak(),
                            )
                            .truncate(),
                        );
                    });
                },
            );
        });
}

/// Renders the 2-mode segmented bar (`Generate | Playlist (N)`) pinned directly below the Deck.
fn ui_flight_mode_bar(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let tab = args.workspace.panel_tab;
    let q_len = args.workspace.player.queue.len();
    let accent = active_accent_tint(ui);
    let accent_stroke = Stroke::new(1.0, ui.visuals().selection.stroke.color);

    equal_grid(ui, 2, 2, |ui, idx, w| match idx {
        0 => {
            let active = tab == FlightPanelTab::Generate;
            let mut btn = egui::Button::new(format!("{}  Generate", ic::SPARKLE)).truncate();
            if active {
                btn = btn.fill(accent).stroke(accent_stroke);
            }
            if ui
                .add_sized([w, BTN_H], btn)
                .on_hover_text(
                    "Author flights (Auto Plan or Manual Keyframes), inspect Contact Sheet, tune Rig & Dynamics, and inspect flight performance.",
                )
                .clicked()
            {
                args.workspace.panel_tab = FlightPanelTab::Generate;
            }
        }
        _ => {
            let active = tab == FlightPanelTab::Playlist;
            let lbl = fmt_into(
                args.label_buf,
                format_args!("{}  Playlist ({q_len})", ic::PLAYLIST),
            );
            let mut btn = egui::Button::new(lbl).truncate();
            if active {
                btn = btn.fill(accent).stroke(accent_stroke);
            }
            if ui
                .add_sized([w, BTN_H], btn)
                .on_hover_text(
                    "Manage multi-track playlist queue, inter-track transitions/holds, and browse Curated/Repo/User tracks & playlists.",
                )
                .clicked()
            {
                args.workspace.panel_tab = FlightPanelTab::Playlist;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Mode 1: Generate (Author, Contact Sheet, Rig & Dynamics, Flight Perf)
// ---------------------------------------------------------------------------

/// Renders the scrollable body of `FlightPanelTab::Generate`.
fn ui_flight_generate_mode(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    ui_generate_source_block(ui, args);
    ui.add_space(GAP_SM);
    ui_flight_contact_sheet(ui, args);
    ui_flight_rig_and_dynamics(ui, args);
    ui_flight_perf_section(ui, args);
}

/// Renders the compact source switcher (`Auto Plan | Manual KF`) and active authoring form.
fn ui_generate_source_block(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let mode = args.workspace.lab.mode;
    let accent = active_accent_tint(ui);
    let accent_stroke = Stroke::new(1.0, ui.visuals().selection.stroke.color);

    equal_grid(ui, 2, 2, |ui, idx, w| match idx {
        0 => {
            let active = mode == LabMode::AutoPlan;
            let mut btn = egui::Button::new(format!("{}  Auto Plan", ic::SPARKLE)).truncate();
            if active {
                btn = btn.fill(accent).stroke(accent_stroke);
            }
            if ui
                .add_sized([w, BTN_H], btn)
                .on_hover_text(
                    "Automatic cinematic fly-through planner backed by CSG R0 voxel volume + R1 exact raycast.",
                )
                .clicked()
            {
                args.workspace.lab.mode = LabMode::AutoPlan;
            }
        }
        _ => {
            let active = mode == LabMode::ManualKeyframes;
            let mut btn = egui::Button::new(format!("{}  Manual KF", ic::PATH)).truncate();
            if active {
                btn = btn.fill(accent).stroke(accent_stroke);
            }
            if ui
                .add_sized([w, BTN_H], btn)
                .on_hover_text("Capture camera keyframes, build a smooth C2 track, and save.")
                .clicked()
            {
                args.workspace.lab.mode = LabMode::ManualKeyframes;
            }
        }
    });

    ui.add_space(GAP_SM);
    match args.workspace.lab.mode {
        LabMode::AutoPlan => ui_lab_auto_plan(ui, args),
        LabMode::ManualKeyframes => ui_lab_manual_keyframes(ui, args),
    }
}

/// Renders the streamlined **Auto Plan** form (Duration, compact Seed + Randomize + Det/Creative
/// row, Cut Density, Generate button, live stage spinner, Gate summary + conditional Load button,
/// and shared post-generation Save strip).
fn ui_lab_auto_plan(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let stage = args.workspace.lab.auto_plan_stage;
    let busy = stage.is_busy();
    let can_generate = args.is_csg_scene && !busy;

    {
        let lab = &mut args.workspace.lab;
        flight_slider_f32(
            ui,
            "Duration",
            &mut lab.duration_s,
            LAB_DURATION_MIN_S..=LAB_DURATION_MAX_S,
            1,
            " s",
            "Target total duration of the auto-planned cinematic tour (seconds).",
        );
        sanitize_f32(
            &mut lab.duration_s,
            LAB_DURATION_MIN_S,
            LAB_DURATION_MAX_S,
            crate::flight::lab::LAB_DURATION_DEFAULT_S,
        );

        // Compact Seed + Randomize + Deterministic/Creative binary toggle on one aligned row.
        let seed_tip = "Deterministic planner seed; click Shuffle to try a new route, or switch Deterministic vs Creative planning style.";
        flight_prop_row(ui, "Seed", seed_tip, |ui, ctrl_w| {
            let btn_w = icon_btn_w(ui);
            let mode_w = (ctrl_w * 0.48).clamp(64.0, 104.0);
            let seed_w = (ctrl_w - btn_w - mode_w - GAP_SM * 2.0).max(36.0);
            ui.spacing_mut().item_spacing.x = GAP_SM;

            let drag_resp = slider_drag_value(
                ui,
                seed_w,
                egui::DragValue::new(&mut lab.seed).speed(1.0),
            );
            drag_resp.on_hover_text("Planner RNG seed (drag or type an integer).");

            if compact_icon_btn(
                ui,
                !busy,
                [btn_w, ROW_H],
                ic::SHUFFLE,
                "Pick a fresh random seed.",
            )
            .clicked()
            {
                lab.seed = next_readable_seed(lab.seed);
            }

            let accent = active_accent_tint(ui);
            let accent_stroke = Stroke::new(1.0, ui.visuals().selection.stroke.color);
            let half_w = ((mode_w - GAP_XS) * 0.5).max(24.0);
            let prev_pad = ui.spacing().button_padding;
            ui.spacing_mut().button_padding = egui::vec2(2.0, 0.0);
            ui.spacing_mut().item_spacing.x = GAP_XS;

            let mut det_btn = egui::Button::new(RichText::new("Det").size(MONO_META_FONT)).truncate();
            if lab.plan_mode == Mode::Deterministic {
                det_btn = det_btn.fill(accent).stroke(accent_stroke);
            }
            if ui
                .add_sized([half_w, ROW_H], det_btn)
                .on_hover_text("Deterministic planner: reproducible balanced tour for this seed.")
                .clicked()
            {
                lab.plan_mode = Mode::Deterministic;
            }

            let mut cre_btn = egui::Button::new(RichText::new("Crea").size(MONO_META_FONT)).truncate();
            if lab.plan_mode == Mode::Creative {
                cre_btn = cre_btn.fill(accent).stroke(accent_stroke);
            }
            if ui
                .add_sized([half_w, ROW_H], cre_btn)
                .on_hover_text("Creative planner: bolder shot variety, angles, and pacing.")
                .clicked()
            {
                lab.plan_mode = Mode::Creative;
            }
            ui.spacing_mut().button_padding = prev_pad;
        });

        flight_slider_f32(
            ui,
            "Cut Density",
            &mut lab.cut_density,
            0.0..=2.0,
            2,
            "x",
            "Frequency of editorial cuts relative to continuous C2 camera transitions (0.0x = continuous, 2.0x = brisk editing).",
        );
        sanitize_f32(&mut lab.cut_density, 0.0, 2.0, 1.0);
    }

    ui.add_space(GAP_XS);
    let gen_w = ui.available_width();
    let disabled_tip = if busy {
        stage.label()
    } else {
        "Switch to a CSG world scene (e.g. Gundo, Marina) to run Auto-Plan."
    };
    if sized_btn(
        ui,
        can_generate,
        gen_w,
        format!("{}  Generate Flight", ic::SPARKLE),
    )
    .on_hover_text("Plan a collision-free cinematic tour against the active CSG scene.")
    .on_disabled_hover_text(disabled_tip)
    .clicked()
    {
        (args.on_command)(FlightCommand::LabGenerateAutoPlan);
    }

    if busy {
        ui.add_space(GAP_XS);
        prop_row(ui, "Progress", |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = GAP_SM;
                ui.spinner();
                ui.add(
                    egui::Label::new(
                        RichText::new(stage.label())
                            .size(TITLE_FONT)
                            .color(ui.visuals().selection.stroke.color),
                    )
                    .truncate(),
                );
            });
        });
    }

    let Some(plan) = args.workspace.lab.preview_plan.as_ref() else {
        return;
    };

    // Compact 1-line Gate status + conditional [Load] button (only shown when preview differs from active Deck slot).
    let preview_is_active = lab_preview_matches_deck(args.workspace);
    let gates_ok = plan.report.all_gates_passed;
    let gate_icon = if gates_ok {
        ic::CHECK_CIRCLE
    } else {
        ic::WARNING
    };
    let gate_lbl = if gates_ok { "PASS" } else { "WARN" };
    let gate_txt = fmt_into(
        args.label_buf,
        format_args!(
            "{gate_icon} {gate_lbl} | clr {:.1}m | ret {:.0}%",
            plan.report.min_clearance_m,
            plan.report.retrace_ratio * 100.0
        ),
    )
    .to_owned();
    let gate_failures = plan.report.gate_failures.clone();

    ui.add_space(GAP_XS);
    let row_w = ui.available_width().max(80.0);
    let load_w = if preview_is_active { 0.0 } else { 62.0 };
    let gate_w = if preview_is_active {
        row_w
    } else {
        (row_w - load_w - GAP_SM).max(40.0)
    };
    allocate_clamped_ui(
        ui,
        egui::vec2(row_w, BTN_H),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = GAP_SM;
            allocate_clamped_ui(
                ui,
                egui::vec2(gate_w, BTN_H),
                Layout::left_to_right(Align::Center),
                |ui| {
                    let col = if gates_ok {
                        ui.visuals().text_color()
                    } else {
                        ui.visuals().warn_fg_color
                    };
                    let resp = ui.add(
                        egui::Label::new(
                            RichText::new(&gate_txt)
                                .monospace()
                                .size(SHOT_FONT)
                                .color(col),
                        )
                        .truncate(),
                    );
                    if !gate_failures.is_empty() {
                        resp.on_hover_ui(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{}  Gate warnings ({}):",
                                    ic::WARNING,
                                    gate_failures.len()
                                ))
                                .strong()
                                .color(ui.visuals().warn_fg_color),
                            );
                            for reason in &gate_failures {
                                ui.label(format!("- {reason}"));
                            }
                        });
                    } else {
                        resp.on_hover_text(
                            "Quality gates: minimum obstacle clearance and path retrace ratio.",
                        );
                    }
                },
            );
            if !preview_is_active
                && sized_btn(ui, !busy, load_w, format!("{} Load", ic::PLAY))
                    .on_hover_text("Load this auto-planned flight onto the Deck and play it.")
                    .clicked()
            {
                (args.on_command)(FlightCommand::LabPreviewTrack);
            }
        },
    );

    // Track Name + Save User / Repo sit AFTER Generate so auto-plan never clobbers a typed name.
    ui.add_space(GAP_XS);
    ui_save_track_strip(ui, args, !busy);
}

/// Renders the **Manual Keyframes** authoring block (reusing the exact same Save strip as Auto Plan).
fn ui_lab_manual_keyframes(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let kf_count = args.workspace.lab.manual_keyframes.len();
    let has_preview = args.workspace.lab.preview_track.is_some();

    stat_row(
        ui,
        "Keyframes",
        fmt_into(
            args.label_buf,
            format_args!(
                "{kf_count} KF ({:.1}, {:.1}, {:.1})",
                args.cur_pose.eye.x, args.cur_pose.eye.y, args.cur_pose.eye.z
            ),
        ),
    );

    equal_grid(ui, 3, 3, |ui, idx, w| match idx {
        0 => {
            if sized_btn(ui, true, w, format!("{}  + KF", ic::PLUS))
                .on_hover_text("Capture the current viewport camera pose as a keyframe.")
                .clicked()
            {
                (args.on_command)(FlightCommand::LabAddKeyframe);
            }
        }
        1 => {
            if sized_btn(ui, kf_count > 0, w, format!("{}  Pop", ic::MINUS))
                .on_hover_text("Remove the last captured keyframe.")
                .clicked()
            {
                (args.on_command)(FlightCommand::LabPopKeyframe);
            }
        }
        _ => {
            if sized_btn(ui, kf_count > 0, w, format!("{}  Clear", ic::TRASH))
                .on_hover_text("Clear all manual keyframes.")
                .clicked()
            {
                (args.on_command)(FlightCommand::LabClearKeyframes);
            }
        }
    });

    ui.add_space(GAP_XS);
    flight_slider_f32(
        ui,
        "Duration",
        &mut args.workspace.lab.duration_s,
        MANUAL_DURATION_MIN_S..=LAB_DURATION_MAX_S,
        1,
        " s",
        "Total duration of the compiled manual keyframe track (seconds).",
    );
    sanitize_f32(
        &mut args.workspace.lab.duration_s,
        MANUAL_DURATION_MIN_S,
        LAB_DURATION_MAX_S,
        crate::flight::lab::LAB_DURATION_DEFAULT_S,
    );
    flight_toggle(
        ui,
        "Loop",
        &mut args.workspace.lab.manual_looping,
        "Closed C2 Loop",
        "Close the last keyframe smoothly back into the first keyframe.",
    );

    ui.add_space(GAP_XS);
    let preview_is_active = has_preview && lab_preview_matches_deck(args.workspace);
    if has_preview && !preview_is_active {
        equal_grid(ui, 2, 2, |ui, idx, w| match idx {
            0 => {
                if sized_btn(ui, kf_count >= 2, w, format!("{}  Build", ic::PATH))
                    .on_hover_text(
                        "Compile manual keyframes through camera-guide-rs into a Track.",
                    )
                    .clicked()
                {
                    (args.on_command)(FlightCommand::LabBuildManualTrack);
                }
            }
            _ => {
                if sized_btn(ui, true, w, format!("{}  Load", ic::PLAY))
                    .on_hover_text("Load the built preview track onto the Deck and play it.")
                    .clicked()
                {
                    (args.on_command)(FlightCommand::LabPreviewTrack);
                }
            }
        });
    } else {
        let w = ui.available_width();
        if sized_btn(ui, kf_count >= 2, w, format!("{}  Build Track", ic::PATH))
            .on_hover_text("Compile manual keyframes through camera-guide-rs into a Track.")
            .clicked()
        {
            (args.on_command)(FlightCommand::LabBuildManualTrack);
        }
    }

    if has_preview {
        ui.add_space(GAP_XS);
        ui_save_track_strip(ui, args, true);
    }

    if kf_count > 0 {
        ui.add_space(GAP_XS);
        let btn_w = icon_btn_w(ui);
        for (i, kf) in args.workspace.lab.manual_keyframes.iter().enumerate() {
            let row_w = ui.available_width().max(80.0);
            let left_w = (row_w - btn_w - GAP_SM).max(40.0);
            allocate_clamped_ui(
                ui,
                egui::vec2(row_w, LIST_ROW_H),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = GAP_SM;
                    allocate_clamped_ui(
                        ui,
                        egui::vec2(left_w, LIST_ROW_H),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            let txt = fmt_into(
                                args.label_buf,
                                format_args!(
                                    "#{:02} ({:.1}, {:.1}, {:.1}) {:.0}mm",
                                    i + 1,
                                    kf.pos[0],
                                    kf.pos[1],
                                    kf.pos[2],
                                    kf.focal_mm
                                ),
                            );
                            ui.add(
                                egui::Label::new(RichText::new(txt).monospace().size(SHOT_FONT))
                                    .truncate(),
                            );
                        },
                    );
                    if compact_icon_btn(
                        ui,
                        true,
                        [btn_w, BTN_H],
                        ic::EYE,
                        "Jump viewport camera to this keyframe.",
                    )
                    .clicked()
                    {
                        (args.on_seek_pose)(kf.to_pose(0.05, 5000.0));
                    }
                },
            );
        }
    }
}

/// Shared 1-row Save Track strip (`[track_name] [Save User] [Save Repo]`) used by both Auto Plan
/// and Manual Keyframes so naming/saving boilerplate exists once.
fn ui_save_track_strip(ui: &mut Ui, args: &mut FlightUiArgs<'_>, enabled: bool) {
    let row_w = ui.available_width().max(80.0);
    let btn_w = icon_btn_w(ui);
    let edit_w = (row_w - btn_w * 2.0 - GAP_SM * 2.0).max(48.0);
    let mut emit_save: Option<bool> = None;

    allocate_clamped_ui(
        ui,
        egui::vec2(row_w, BTN_H),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = GAP_SM;
            ui.add_sized(
                [edit_w, BTN_H],
                egui::TextEdit::singleline(&mut args.workspace.lab.track_name)
                    .hint_text("Track name..."),
            )
            .on_hover_text("Filename stem used when saving this track to User or Repo library.");

            if compact_icon_btn(
                ui,
                enabled,
                [btn_w, BTN_H],
                ic::FLOPPY_DISK,
                "Atomically save track to User library (~/.nv-rs/flights/).",
            )
            .clicked()
            {
                emit_save = Some(false);
            }
            if compact_icon_btn(
                ui,
                enabled,
                [btn_w, BTN_H],
                ic::FOLDER_OPEN,
                "Atomically save track to Repo library (assets/flights/).",
            )
            .clicked()
            {
                emit_save = Some(true);
            }
        },
    );

    if let Some(to_repo) = emit_save {
        let name = args.workspace.lab.track_name.clone();
        (args.on_command)(FlightCommand::LabSaveTrack { name, to_repo });
    }
}

/// Returns true when `workspace.lab.preview_track` matches the Deck's currently active slot.
fn lab_preview_matches_deck(workspace: &FlightWorkspace) -> bool {
    let (Some(slot), Some(preview)) = (
        workspace.player.active_slot(),
        workspace.lab.preview_track.as_ref(),
    ) else {
        return false;
    };
    slot.track.canonical_hash() == preview.canonical_hash()
}

/// Authoritative track and optional matching [`RailPlan`] displayed in [`ui_flight_contact_sheet`].
struct ContactSheetSource<'a> {
    track: &'a Track,
    plan: Option<&'a RailPlan>,
    is_player_track: bool,
}

/// Resolves the single authoritative track (and optional matching [`RailPlan`] metadata) shown by
/// [`ui_flight_contact_sheet`] without cloning the track.
fn resolve_contact_sheet_source<'a>(
    workspace: &'a FlightWorkspace,
) -> Option<ContactSheetSource<'a>> {
    let matching_plan = |track: &Track, cand: Option<&'a RailPlan>| {
        cand.filter(|p| p.track.canonical_hash() == track.canonical_hash())
    };
    let active_slot = workspace.player.active_slot();
    let preview_track = workspace.lab.preview_track.as_ref();
    let preview_plan = workspace.lab.preview_plan.as_ref();

    if let (Some(slot), Some(preview)) = (active_slot, preview_track)
        && slot.track.canonical_hash() == preview.canonical_hash()
    {
        let plan = matching_plan(&slot.track, slot.plan.as_ref())
            .or_else(|| matching_plan(&slot.track, preview_plan));
        return Some(ContactSheetSource {
            track: &slot.track,
            plan,
            is_player_track: true,
        });
    }

    if workspace.player.is_active()
        && preview_plan.is_none()
        && let Some(slot) = active_slot
    {
        return Some(ContactSheetSource {
            track: &slot.track,
            plan: matching_plan(&slot.track, slot.plan.as_ref()),
            is_player_track: true,
        });
    }

    if let Some(preview) = preview_track {
        return Some(ContactSheetSource {
            track: preview,
            plan: matching_plan(preview, preview_plan),
            is_player_track: false,
        });
    }

    active_slot.map(|slot| ContactSheetSource {
        track: &slot.track,
        plan: matching_plan(&slot.track, slot.plan.as_ref()),
        is_player_track: true,
    })
}

/// Renders the single authoritative **Contact Sheet** with shot/cut counts embedded directly in
/// the section header (eliminating duplicate Plan/Summary rows) and clickable seek rows.
fn ui_flight_contact_sheet(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let workspace = &*args.workspace;
    let source = resolve_contact_sheet_source(workspace);
    let header_title = match source.as_ref() {
        Some(src) => {
            let shot_count = src
                .track
                .segments
                .iter()
                .filter(|seg| matches!(seg, Segment::Shot(_)))
                .count();
            let seg_count = src.track.segments.len();
            let cuts = src.track.cut_times().len();
            let chases = src.track.chase_spans().len();
            let (count, unit) = if shot_count > 0 {
                (shot_count, if shot_count == 1 { "shot" } else { "shots" })
            } else {
                (seg_count, "seg")
            };
            if chases > 0 {
                format!("Contact Sheet ({count} {unit}, {cuts}c, {} {chases})", ic::LIGHTNING)
            } else if cuts > 0 {
                format!("Contact Sheet ({count} {unit}, {cuts}c)")
            } else {
                format!("Contact Sheet ({count} {unit})")
            }
        }
        None => "Contact Sheet".to_string(),
    };

    collapsing_section(
        ui,
        "sec_flight_contact",
        ic::FILM_STRIP,
        &header_title,
        |ui| {
            let Some(src) = source else {
                ui.label(
                    RichText::new("Generate a flight or select a track to inspect shots.")
                        .size(SHOT_FONT)
                        .weak(),
                );
                return;
            };
            let track = src.track;
            let plan = src.plan;
            let is_player_track = src.is_player_track;
            let seg_count = track.segments.len();
            let shot_count = track
                .segments
                .iter()
                .filter(|seg| matches!(seg, Segment::Shot(_)))
                .count();

            let mut t_acc = 0.0_f64;
            let mut shot_ordinal = 0usize;
            let mut glide_ordinal = 0usize;
            let w = ui.available_width().max(80.0);

            for seg in &track.segments {
                match seg {
                    Segment::Cut(c) => {
                        let txt = fmt_into(
                            args.label_buf,
                            format_args!("{}  {} @ {:.1}s", ic::SCISSORS, c.kind.label(), t_acc),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(txt)
                                    .size(SHOT_FONT)
                                    .color(ui.visuals().warn_fg_color),
                            )
                            .truncate(),
                        );
                    }
                    Segment::Shot(s) => {
                        let planned = plan.and_then(|p| p.shots.get(shot_ordinal));
                        let handover = plan.and_then(|p| {
                            planned.and_then(|ps| {
                                p.handovers.iter().find(|h| h.from_shot == ps.index)
                            })
                        });
                        shot_ordinal += 1;
                        let dur = s.duration_s.max(0.0);
                        let focal = s.entry().state.lens.focal_mm;
                        let is_chase = matches!(s.speed_profile.kind, ProfileKind::Chase)
                            || planned
                                .is_some_and(|ps| matches!(ps.profile_kind, ProfileKind::Chase));

                        let txt = if let Some(ps) = planned {
                            let handover_tag = match handover.map(|h| &h.kind) {
                                Some(HandoverKind::Cut(_)) => "Cut",
                                Some(HandoverKind::Continuous { .. }) => "C2",
                                None => "End",
                            };
                            if is_chase {
                                fmt_into(
                                    args.label_buf,
                                    format_args!(
                                        "#{:02} {:<10} {:>4.1}s {:>2.0}mm {:>4.2} {:>3} {}",
                                        shot_ordinal,
                                        ps.move_kind.label(),
                                        dur,
                                        focal,
                                        ps.quality,
                                        handover_tag,
                                        ic::LIGHTNING
                                    ),
                                )
                            } else {
                                fmt_into(
                                    args.label_buf,
                                    format_args!(
                                        "#{:02} {:<10} {:>4.1}s {:>2.0}mm {:>4.2} {:>3}",
                                        shot_ordinal,
                                        ps.move_kind.label(),
                                        dur,
                                        focal,
                                        ps.quality,
                                        handover_tag
                                    ),
                                )
                            }
                        } else if is_chase {
                            fmt_into(
                                args.label_buf,
                                format_args!(
                                    "S{:02} {:<10} {:>4.1}s {:>3.0}mm {}",
                                    shot_ordinal,
                                    s.kind().label(),
                                    dur,
                                    focal,
                                    ic::LIGHTNING
                                ),
                            )
                        } else {
                            fmt_into(
                                args.label_buf,
                                format_args!(
                                    "S{:02} {:<10} {:>4.1}s {:>3.0}mm",
                                    shot_ordinal,
                                    s.kind().label(),
                                    dur,
                                    focal
                                ),
                            )
                        };

                        let resp = ui.add_sized(
                            [w, BTN_H],
                            egui::Button::new(RichText::new(txt).monospace().size(SHOT_FONT))
                                .truncate(),
                        );
                        if resp.clicked() {
                            if is_player_track {
                                (args.on_command)(FlightCommand::Seek(t_acc));
                            } else {
                                let pose = track.eval(t_acc).state.to_camera_pose(0.05, 5000.0);
                                (args.on_seek_pose)(pose);
                            }
                        }
                        if let Some(ps) = planned {
                            let handover_kind = handover.map(|h| &h.kind);
                            resp.on_hover_ui(|ui| match handover_kind {
                                Some(HandoverKind::Cut(c)) => {
                                    ui.label(format!(
                                        "Shot #{}: {} ({:.0}mm, {:.1}s, score {:.2}) -> Cut ({}) [click to jump]",
                                        shot_ordinal,
                                        ps.move_kind.label(),
                                        ps.focal_mm,
                                        dur,
                                        ps.quality,
                                        c.kind.label()
                                    ));
                                }
                                Some(HandoverKind::Continuous {
                                    connector,
                                    duration_s,
                                }) => {
                                    ui.label(format!(
                                        "Shot #{}: {} ({:.0}mm, {:.1}s, score {:.2}) -> C2 {} ({:.1}s) [click to jump]",
                                        shot_ordinal,
                                        ps.move_kind.label(),
                                        ps.focal_mm,
                                        dur,
                                        ps.quality,
                                        connector,
                                        duration_s
                                    ));
                                }
                                None => {
                                    ui.label(format!(
                                        "Shot #{}: {} ({:.0}mm, {:.1}s, score {:.2}) [click to jump]",
                                        shot_ordinal,
                                        ps.move_kind.label(),
                                        ps.focal_mm,
                                        dur,
                                        ps.quality
                                    ));
                                }
                            });
                        } else {
                            resp.on_hover_text(format!(
                                "Shot #{}: {} ({:.0}mm, {:.1}s) [click to jump]",
                                shot_ordinal,
                                s.kind().label(),
                                focal,
                                dur
                            ));
                        }
                        t_acc += dur;
                    }
                    Segment::Transition(tr) => {
                        let dur = tr.duration_s.max(0.0);
                        let is_plan_connector = plan.is_some() && shot_count > 0;
                        if !is_plan_connector && (seg_count <= 24 || dur >= 1.0) {
                            glide_ordinal += 1;
                            let focal = tr.entry().state.lens.focal_mm;
                            let txt = fmt_into(
                                args.label_buf,
                                format_args!(
                                    "T{:02} {:<10} {:>4.1}s {:>3.0}mm",
                                    glide_ordinal, "Glide", dur, focal
                                ),
                            );
                            if ui
                                .add_sized(
                                    [w, BTN_H],
                                    egui::Button::new(
                                        RichText::new(txt).monospace().size(SHOT_FONT),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(format!(
                                    "Segment #{glide_ordinal}: Glide ({focal:.0}mm, {dur:.1}s) [click to jump]"
                                ))
                                .clicked()
                            {
                                if is_player_track {
                                    (args.on_command)(FlightCommand::Seek(t_acc));
                                } else {
                                    let pose =
                                        track.eval(t_acc).state.to_camera_pose(0.05, 5000.0);
                                    (args.on_seek_pose)(pose);
                                }
                            }
                        }
                        t_acc += dur;
                    }
                }
            }
        },
    );
}

/// Renders the collapsed-by-default **Rig & Dynamics** section unifying `csg_scene::RailRig`
/// (clean 4-way mode selector + separate Eject + Tilt) and `camera-guide-rs` kinematic limits &
/// live curve plot.
fn ui_flight_rig_and_dynamics(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let has_active = args.workspace.player.active_track().is_some()
        || args.workspace.lab.preview_track.is_some();

    collapsing_section(
        ui,
        "sec_flight_rig_dyn",
        ic::SLIDERS_HORIZONTAL,
        "Rig & Dynamics",
        |ui| {
            // --- Drone RailRig (clean 4-way radio selector, Eject separated) ---
            let rig_mode = args.workspace.player.rig_mode;
            let rig_active = args.workspace.player.is_rig_active();
            let accent = active_accent_tint(ui);
            let accent_stroke = Stroke::new(1.0, ui.visuals().selection.stroke.color);

            let modes = [
                (
                    FlightRigCameraMode::Cinematic,
                    ic::FILM_STRIP,
                    "Direct fnav-core Track framing (preserves authored shot aims).",
                ),
                (
                    FlightRigCameraMode::AlongPath,
                    ic::AIRPLANE_TILT,
                    "csg_scene::RailRig AlongPath: DroneTilt + rate-limited forward gimbal.",
                ),
                (
                    FlightRigCameraMode::Track,
                    ic::CROSSHAIR,
                    "csg_scene::RailRig Track: lock rate-limited gimbal onto a scene landmark.",
                ),
                (
                    FlightRigCameraMode::Free,
                    ic::EYE,
                    "csg_scene::RailRig Free: drag viewport to steer gimbal without pausing flight (Esc to eject).",
                ),
            ];

            equal_grid(ui, 4, 4, |ui, idx, w| {
                let prev_pad = ui.spacing().button_padding;
                ui.spacing_mut().button_padding = egui::vec2(2.0, 0.0);
                if let Some(&(mode, icon, tip)) = modes.get(idx) {
                    let mut btn =
                        egui::Button::new(format!("{icon} {}", mode.label())).truncate();
                    if rig_mode == mode {
                        btn = btn.fill(accent).stroke(accent_stroke);
                    }
                    if ui.add_sized([w, BTN_H], btn).on_hover_text(tip).clicked() {
                        (args.on_command)(FlightCommand::SetRigMode(mode));
                    }
                }
                ui.spacing_mut().button_padding = prev_pad;
            });

            if rig_mode == FlightRigCameraMode::Track {
                ui.add_space(GAP_XS);
                let cur_name = args
                    .workspace
                    .player
                    .rig_track_landmark
                    .as_deref()
                    .unwrap_or("None")
                    .to_owned();
                let landmarks: Vec<String> = args
                    .workspace
                    .player
                    .scene_landmarks
                    .iter()
                    .map(|l| l.name.clone())
                    .collect();
                let mut chosen: Option<String> = None;
                flight_prop_row(
                    ui,
                    "Target",
                    "Scene landmark tracked by the RailRig gimbal in Track mode.",
                    |ui, ctrl_w| {
                        egui::ComboBox::from_id_salt("flight_rig_landmark")
                            .width(ctrl_w)
                            .truncate()
                            .selected_text(&cur_name)
                            .show_ui(ui, |ui| {
                                if landmarks.is_empty() {
                                    ui.label(RichText::new("No landmarks in scene").weak());
                                } else {
                                    for name in &landmarks {
                                        if ui.selectable_label(cur_name == *name, name).clicked() {
                                            chosen = Some(name.clone());
                                        }
                                    }
                                }
                            });
                    },
                );
                if let Some(name) = chosen {
                    (args.on_command)(FlightCommand::SetRigTrackLandmark(name));
                }
            }

            if rig_mode.uses_rail_rig() {
                ui.add_space(GAP_XS);
                let prev = args.workspace.player.rig_tilt;
                let mut tilt = prev;
                flight_slider_f32(
                    ui,
                    "Max Tilt",
                    &mut tilt.max_tilt_deg,
                    0.0..=35.0,
                    1,
                    " deg",
                    "Maximum drone body pitch/roll tilt off world +Y under acceleration.",
                );
                sanitize_f32(&mut tilt.max_tilt_deg, 0.0, 35.0, prev.max_tilt_deg);
                flight_slider_f32(
                    ui,
                    "Tilt Tau",
                    &mut tilt.tau_s,
                    0.05..=1.5,
                    2,
                    " s",
                    "Low-pass response time constant for drone body tilt damping (seconds).",
                );
                sanitize_f32(&mut tilt.tau_s, 0.05, 1.5, prev.tau_s);
                if tilt != prev {
                    (args.on_command)(FlightCommand::SetRigTilt(tilt));
                }

                let rt = args.workspace.player.last_rig;
                let status_txt = match rt.track_status {
                    csg_scene::TrackStatus::Locked => "Locked",
                    csg_scene::TrackStatus::OutOfRange { .. } => "Clamped",
                    csg_scene::TrackStatus::TargetLost => "Lost",
                };
                let rig_line = if rig_mode == FlightRigCameraMode::Track {
                    fmt_into(
                        args.label_buf,
                        format_args!(
                            "Tilt {:.1} deg | Y {:.0} P {:.0} | {} ({:.1} deg)",
                            rt.tilt_deg,
                            rt.gimbal_deg[0],
                            rt.gimbal_deg[1],
                            status_txt,
                            rt.track_error_deg
                        ),
                    )
                } else {
                    fmt_into(
                        args.label_buf,
                        format_args!(
                            "Tilt {:.1} deg | Y {:.0} P {:.0}",
                            rt.tilt_deg, rt.gimbal_deg[0], rt.gimbal_deg[1]
                        ),
                    )
                };
                stat_row(ui, "Gimbal", rig_line);
            }

            if rig_active {
                ui.add_space(GAP_XS);
                let warn_col = ui.visuals().warn_fg_color;
                let w = ui.available_width();
                let eject_btn = egui::Button::new(format!("{}  Eject to Free Camera", ic::EJECT))
                    .truncate()
                    .fill(warn_col.gamma_multiply(0.24))
                    .stroke(Stroke::new(1.0, warn_col));
                if ui
                    .add_sized([w, BTN_H], eject_btn)
                    .on_hover_text(
                        "Eject cleanly from RailRig into free camera control at the current gimbal pose (Esc).",
                    )
                    .clicked()
                {
                    (args.on_command)(FlightCommand::RigEject);
                }
            }

            ui.add_space(GAP_SM);
            ui.separator();
            ui.add_space(GAP_XS);

            // --- Camera Dynamics (`camera-guide-rs`) ---
            let lim = &mut args.workspace.lab.limits;
            flight_slider_f32(
                ui,
                "Max Bank",
                &mut lim.max_bank_deg,
                0.0..=60.0,
                1,
                " deg",
                "Maximum coordinated roll/bank angle in turns (degrees).",
            );
            sanitize_f32(&mut lim.max_bank_deg, 0.0, 60.0, 35.0);
            flight_slider_f32(
                ui,
                "Bank Gain",
                &mut lim.bank_k,
                0.0..=1.0,
                2,
                "",
                "Fraction of lateral centripetal acceleration compensated by camera bank (0 = level, 1 = full coordinated turn).",
            );
            sanitize_f32(&mut lim.bank_k, 0.0, 1.0, 0.5);
            flight_slider_f32(
                ui,
                "Bank Rate",
                &mut lim.bank_rate_deg_s,
                10.0..=180.0,
                0,
                " d/s",
                "Maximum angular speed of roll/bank transitions (degrees per second).",
            );
            sanitize_f32(&mut lim.bank_rate_deg_s, 10.0, 180.0, 60.0);
            flight_slider_f32(
                ui,
                "Long Accel",
                &mut lim.long_accel,
                1.0..=12.0,
                1,
                " m/s2",
                "Maximum longitudinal forward acceleration along the flight path (m/s^2).",
            );
            sanitize_f32(&mut lim.long_accel, 1.0, 12.0, 6.0);
            flight_slider_f32(
                ui,
                "Jerk",
                &mut lim.jerk,
                1.0..=20.0,
                1,
                " m/s3",
                "Maximum longitudinal jerk (rate of acceleration change, m/s^3) for smooth starts and stops.",
            );
            sanitize_f32(&mut lim.jerk, 1.0, 20.0, 8.0);

            ui.add_space(GAP_XS);
            let apply_w = ui.available_width();
            if sized_btn(
                ui,
                has_active,
                apply_w,
                format!("{}  Apply to Active Track", ic::LIGHTNING),
            )
            .on_hover_text(
                "Re-solve the active track through camera-guide-rs with these limits and plot cap/v/bank.",
            )
            .clicked()
            {
                (args.on_command)(FlightCommand::LabApplyLimitsToActive);
            }

            if let Some(plot) = args.workspace.lab.dynamics_plot.as_ref() {
                ui.add_space(GAP_XS);
                paint_dynamics_plot(
                    ui,
                    args.label_buf,
                    plot,
                    args.workspace.lab.limits.max_bank_deg,
                );
            }
        },
    );
}

/// Paints `cap(s)` (dashed/muted), `v(s)` (accent green), and `bank(s)` (amber) plus `Ratio` readout.
fn paint_dynamics_plot(
    ui: &mut Ui,
    buf: &mut String,
    plot: &DynamicsCurvePlot,
    max_bank_deg: f32,
) {
    let worst = plot.report.worst();
    let ok = worst <= 1.0 + RATIO_TOL;
    let peak_v = plot.v.iter().copied().fold(0.0_f32, f32::max);
    let peak_bank = plot
        .bank_deg
        .iter()
        .copied()
        .map(f32::abs)
        .fold(0.0_f32, f32::max);
    let dominant_term = plot
        .binding
        .iter()
        .copied()
        .find(|t| !matches!(t, flight_navigator::camera_guide::LimitTerm::Target))
        .unwrap_or(flight_navigator::camera_guide::LimitTerm::Target);

    stat_row(
        ui,
        "Ratio",
        fmt_into(
            buf,
            format_args!(
                "{} {:.2} | {:.1} m/s | {:.0} deg",
                if ok { ic::CHECK_CIRCLE } else { ic::WARNING },
                worst,
                peak_v,
                peak_bank
            ),
        ),
    );
    stat_row(ui, "Limit", limit_term_label(dominant_term));

    let w = ui.available_width().max(80.0);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, DYNAMICS_GRAPH_H), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);
    painter.rect_stroke(
        rect,
        2.0,
        ui.visuals().widgets.noninteractive.bg_stroke,
        egui::StrokeKind::Inside,
    );

    let s_max = plot.s.last().copied().unwrap_or(1.0).max(1.0e-3);
    let v_max = plot
        .cap
        .iter()
        .chain(plot.v.iter())
        .copied()
        .filter(|v| v.is_finite())
        .fold(1.0_f32, f32::max)
        * 1.08;
    let b_max = max_bank_deg.max(peak_bank).max(5.0);

    let dark = ui.visuals().dark_mode;
    let cap_col = ui.visuals().weak_text_color();
    let v_col = if dark {
        Color32::from_rgb(108, 198, 64)
    } else {
        Color32::from_rgb(42, 138, 36)
    };
    let bank_col = if dark {
        Color32::from_rgb(232, 166, 54)
    } else {
        Color32::from_rgb(184, 114, 16)
    };

    paint_series(
        &painter,
        rect,
        &plot.s,
        &plot.cap,
        (s_max, v_max),
        SeriesStyle {
            color: cap_col,
            dashed: true,
            abs_y: false,
        },
    );
    paint_series(
        &painter,
        rect,
        &plot.s,
        &plot.v,
        (s_max, v_max),
        SeriesStyle {
            color: v_col,
            dashed: false,
            abs_y: false,
        },
    );
    paint_series(
        &painter,
        rect,
        &plot.s,
        &plot.bank_deg,
        (s_max, b_max),
        SeriesStyle {
            color: bank_col,
            dashed: false,
            abs_y: true,
        },
    );

    painter.text(
        rect.left_top() + egui::vec2(4.0, 2.0),
        egui::Align2::LEFT_TOP,
        fmt_into(buf, format_args!("{v_max:.1} m/s")),
        FontId::monospace(9.5),
        ui.visuals().weak_text_color(),
    );
    painter.text(
        rect.right_top() + egui::vec2(-4.0, 2.0),
        egui::Align2::RIGHT_TOP,
        fmt_into(buf, format_args!("{b_max:.0} deg")),
        FontId::monospace(9.5),
        bank_col,
    );
    painter.text(
        rect.left_bottom() + egui::vec2(4.0, -2.0),
        egui::Align2::LEFT_BOTTOM,
        "cap (dash) | v (green) | bank (amber)",
        FontId::proportional(9.5),
        ui.visuals().weak_text_color(),
    );

    resp.on_hover_text(format!(
        "VerifyReport: lat={:.2}, yaw={:.2}, bank={:.2}, bank_rate={:.2}, accel={:.2}, decel={:.2}, jerk={:.2}",
        plot.report.lateral_accel,
        plot.report.yaw_rate,
        plot.report.bank,
        plot.report.bank_rate,
        plot.report.long_accel,
        plot.report.long_decel,
        plot.report.jerk
    ));
}

/// Renders the collapsed-by-default **Flight Perf & Debug** section containing exclusively
/// rail-indexed telemetry (`IS Counters`, loop RT summary/curve/histogram, clickable slow spots,
/// and CSV export) with zero duplication of `Camera & Stats` scene/LOD counters.
fn ui_flight_perf_section(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    collapsing_section(
        ui,
        "sec_flight_perf",
        ic::CHART_LINE,
        "Flight Perf & Debug",
        |ui| {
            flight_toggle(
                ui,
                "IS Counters",
                args.is_counters,
                "Count IS hits (debug)",
                "Enable per-group OptiX intersection counters on GPU (adds slight profiling overhead).",
            );
            if *args.is_counters
                && let Some(c) = args.last_is_counts
            {
                stat_row(
                    ui,
                    "RT (counted)",
                    fmt_into(args.label_buf, format_args!("{:.2} ms", args.rt_ms)),
                );
                for g in IsGroup::ALL {
                    stat_row(
                        ui,
                        g.label(),
                        fmt_into(args.label_buf, format_args!("{}", c.get(g))),
                    );
                }
                stat_row(
                    ui,
                    "IS Rays",
                    fmt_into(args.label_buf, format_args!("{}", c.total_is())),
                );
            }

            let stats = &mut *args.flight_stats;
            let summary = stats.summary();
            if let Some(s) = summary {
                stat_row(
                    ui,
                    "Samples",
                    fmt_into(
                        args.label_buf,
                        format_args!("{}f ({:.1}..{:.1} ms)", s.frames, s.min, s.max),
                    ),
                );
                stat_row(
                    ui,
                    "Med / p95",
                    fmt_into(
                        args.label_buf,
                        format_args!("{:.1} / {:.1} ms", s.median, s.p95),
                    ),
                );
            }
            stat_row(
                ui,
                "Camera",
                fmt_into(
                    args.label_buf,
                    format_args!("{:.1} m/s | {:.0} d/s", stats.speed_mps, stats.turn_dps),
                ),
            );

            let dur = args.workspace.player.duration_s().max(1.0) as f32;
            let rt_max = stats
                .cur_loop()
                .iter()
                .chain(stats.prev_loop())
                .map(|p| p.rt_ms)
                .fold(1.0_f32, f32::max);
            let w = ui.available_width().max(80.0);
            let (rect, _) = ui.allocate_exact_size(egui::vec2(w, STATS_GRAPH_H), Sense::hover());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 2.0, ui.visuals().extreme_bg_color);
            painter.rect_stroke(
                rect,
                2.0,
                ui.visuals().widgets.noninteractive.bg_stroke,
                egui::StrokeKind::Inside,
            );
            let rt_col = if ui.visuals().dark_mode {
                Color32::from_rgb(118, 185, 0)
            } else {
                Color32::from_rgb(56, 132, 24)
            };
            paint_loop_curve(
                &painter,
                rect,
                stats.prev_loop(),
                dur,
                rt_max,
                ui.visuals().weak_text_color(),
            );
            paint_loop_curve(&painter, rect, stats.cur_loop(), dur, rt_max, rt_col);
            painter.text(
                rect.left_top() + egui::vec2(3.0, 2.0),
                egui::Align2::LEFT_TOP,
                fmt_into(args.label_buf, format_args!("{rt_max:.0} ms")),
                FontId::monospace(9.5),
                ui.visuals().weak_text_color(),
            );

            if let Some(s) = summary {
                let mut bins = [0u32; HIST_BINS];
                stats.histogram(s.min, s.max, &mut bins);
                let max_bin = bins.iter().copied().max().unwrap_or(1).max(1) as f32;
                let (hrect, _) = ui.allocate_exact_size(egui::vec2(w, 24.0), Sense::hover());
                let hpainter = ui.painter_at(hrect);
                hpainter.rect_filled(hrect, 2.0, ui.visuals().extreme_bg_color);
                hpainter.rect_stroke(
                    hrect,
                    2.0,
                    ui.visuals().widgets.noninteractive.bg_stroke,
                    egui::StrokeKind::Inside,
                );
                let bw = hrect.width() / HIST_BINS as f32;
                for (i, &count) in bins.iter().enumerate() {
                    if count == 0 {
                        continue;
                    }
                    let frac = (count as f32 / max_bin).clamp(0.0, 1.0);
                    let bh = (hrect.height() - 2.0) * frac;
                    let x0 = hrect.min.x + i as f32 * bw;
                    let bar = Rect::from_min_max(
                        Pos2::new(x0 + 0.5, hrect.max.y - bh),
                        Pos2::new((x0 + bw - 0.5).max(x0 + 1.0), hrect.max.y),
                    );
                    hpainter.rect_filled(bar, 1.0, rt_col.gamma_multiply(0.8));
                }
            }

            let slow_spots: Vec<crate::flight_stats::SlowSpot> =
                stats.slow_spots().copied().collect();
            if !slow_spots.is_empty() {
                ui.add_space(GAP_XS);
                ui.label(RichText::new("Slowest Rail Spots").size(MONO_META_FONT).weak());
                for spot in slow_spots {
                    let txt = fmt_into(
                        args.label_buf,
                        format_args!(
                            "t={:.1}s  {:.1} ms  ({:.0}, {:.0}, {:.0})",
                            spot.rail_t, spot.rt_ms, spot.eye[0], spot.eye[1], spot.eye[2]
                        ),
                    );
                    if ui
                        .add_sized(
                            [w, BTN_H],
                            egui::Button::new(RichText::new(txt).monospace().size(MONO_META_FONT))
                                .truncate(),
                        )
                        .on_hover_text("Click to seek player to this slow frame.")
                        .clicked()
                    {
                        (args.on_command)(FlightCommand::Seek(f64::from(spot.rail_t)));
                    }
                }
            }

            ui.add_space(GAP_XS);
            let export_w = ui.available_width();
            if sized_btn(
                ui,
                stats.frames() > 0,
                export_w,
                format!("{}  Export CSV", ic::FLOPPY_DISK),
            )
            .on_hover_text("Export accumulated flight telemetry frames to perf CSV.")
            .clicked()
            {
                (args.on_export_flight_csv)();
            }
        },
    );
}

// ---------------------------------------------------------------------------
// Mode 2: Playlist (Compact 1-Line Queue + Filterable Unified Library)
// ---------------------------------------------------------------------------

/// Renders the scrollable body of `FlightPanelTab::Playlist`.
fn ui_flight_playlist_mode(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    ui_player_playlist_queue(ui, args);
    ui_player_library_browser(ui, args);
}

/// Renders the 100% phosphor-icon transport bar (`Prev`, `Play/Pause`, `Stop`, `Next`, `Repeat`, `Shuffle`).
fn ui_player_transport_row(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let player = &args.workspace.player;
    let is_playing = player.is_active();
    let is_paused = matches!(player.state, PlayerState::Paused { .. });
    let can_play = player.can_play();
    let has_queue = !player.queue.is_empty();
    let repeat = player.repeat;
    let shuffle = player.shuffle;

    let accent = active_accent_tint(ui);
    let accent_stroke = Stroke::new(1.0, ui.visuals().selection.stroke.color);

    equal_grid(ui, 6, 6, |ui, idx, w| {
        let prev_pad = ui.spacing().button_padding;
        ui.spacing_mut().button_padding = egui::vec2(2.0, 0.0);
        match idx {
            0 => {
                if ui
                    .add_enabled_ui(has_queue, |ui| {
                        ui.add_sized([w, BTN_H], egui::Button::new(ic::SKIP_BACK))
                    })
                    .inner
                    .on_hover_text("Previous track (or rewind if > 2 s).")
                    .clicked()
                {
                    (args.on_command)(FlightCommand::Prev);
                }
            }
            1 => {
                let icon = if is_playing { ic::PAUSE } else { ic::PLAY };
                let mut btn = egui::Button::new(icon);
                if is_playing {
                    btn = btn.fill(accent).stroke(accent_stroke);
                }
                if ui
                    .add_enabled_ui(is_playing || can_play, |ui| ui.add_sized([w, BTN_H], btn))
                    .inner
                    .on_hover_text(if is_playing {
                        "Pause playback"
                    } else {
                        "Play active track"
                    })
                    .clicked()
                {
                    (args.on_command)(if is_playing {
                        FlightCommand::Pause
                    } else {
                        FlightCommand::Play
                    });
                }
            }
            2 => {
                if ui
                    .add_enabled_ui(is_playing || is_paused, |ui| {
                        ui.add_sized([w, BTN_H], egui::Button::new(ic::STOP))
                    })
                    .inner
                    .on_hover_text("Stop playback and rewind to 0:00.")
                    .clicked()
                {
                    (args.on_command)(FlightCommand::Stop);
                }
            }
            3 => {
                if ui
                    .add_enabled_ui(has_queue, |ui| {
                        ui.add_sized([w, BTN_H], egui::Button::new(ic::SKIP_FORWARD))
                    })
                    .inner
                    .on_hover_text("Next track in playlist.")
                    .clicked()
                {
                    (args.on_command)(FlightCommand::Next);
                }
            }
            4 => {
                let (icon, tip, next_mode) = match repeat {
                    RepeatMode::Off => (ic::REPEAT, "Repeat: Off (click -> All)", RepeatMode::All),
                    RepeatMode::All => (ic::REPEAT, "Repeat: All (click -> One)", RepeatMode::One),
                    RepeatMode::One => (
                        ic::REPEAT_ONCE,
                        "Repeat: One (click -> Off)",
                        RepeatMode::Off,
                    ),
                };
                let mut btn = egui::Button::new(icon);
                if repeat != RepeatMode::Off {
                    btn = btn.fill(accent).stroke(accent_stroke);
                }
                if ui.add_sized([w, BTN_H], btn).on_hover_text(tip).clicked() {
                    (args.on_command)(FlightCommand::SetRepeat(next_mode));
                }
            }
            _ => {
                let mut btn = egui::Button::new(ic::SHUFFLE);
                if shuffle {
                    btn = btn.fill(accent).stroke(accent_stroke);
                }
                if ui
                    .add_sized([w, BTN_H], btn)
                    .on_hover_text("Toggle deterministic seeded playlist shuffle.")
                    .clicked()
                {
                    (args.on_command)(FlightCommand::SetShuffle(!shuffle));
                }
            }
        }
        ui.spacing_mut().button_padding = prev_pad;
    });
}

/// Renders the symmetric 2-column Playlist Recording row (`Rec MP4` | `Rec EXV`) with
/// zero height jump across recording states plus a 1-line active EXV Media Router summary.
fn ui_player_record_row(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let player = &args.workspace.player;
    let can_play = player.can_play();
    let mp4_active =
        args.is_recording || player.is_recording_playlist(PlaylistRecordFormat::Mp4);
    let exv_active =
        args.is_recording_exv || player.is_recording_playlist(PlaylistRecordFormat::Exv);
    let disabled_tip = "Load or enqueue a flight track to record the playlist.";

    equal_grid(ui, 2, 2, |ui, idx, w| match idx {
        0 => {
            let lbl = if mp4_active {
                fmt_into(
                    args.label_buf,
                    format_args!("{}  Stop ({}f)", ic::STOP, args.record_frames),
                )
            } else {
                fmt_into(
                    args.label_buf,
                    format_args!("{}  Rec MP4", ic::VIDEO_CAMERA),
                )
            };
            let tip = if mp4_active {
                "Stop MP4 playlist recording and finalize the video file without interrupting active playback (Red = Recording)."
            } else {
                "Record from the active track through playlist end to MP4 at Smooth 60 FPS (auto-stops at end; Green = Ready)."
            };
            if ui
                .add_enabled_ui(can_play || mp4_active, |ui| {
                    record_toggle_btn(ui, mp4_active, lbl, tip, w)
                })
                .inner
                .on_disabled_hover_text(disabled_tip)
                .clicked()
            {
                (args.on_command)(FlightCommand::ToggleRecordPlaylist(
                    PlaylistRecordFormat::Mp4,
                ));
            }
        }
        _ => {
            let lbl = if exv_active {
                fmt_into(
                    args.label_buf,
                    format_args!("{}  Stop ({}f)", ic::STOP, args.exv_encoded_frames),
                )
            } else {
                fmt_into(args.label_buf, format_args!("{}  Rec EXV", ic::STACK))
            };
            let routing = args.exv_routing.sanitized();
            let exv_tip_owned;
            let tip: &str = if exv_active {
                "Stop EXV playlist recording and finalize the multi-AOV .exv stream without interrupting active playback (Red = Recording)."
            } else {
                exv_tip_owned = format!(
                    "Record from the active track through playlist end to a {}-channel .exv stream ({} / {} / {}) at Smooth 60 FPS (auto-stops at end; Green = Ready).",
                    routing.channel_count(),
                    args.exv_profile.label(),
                    routing.preset().label(),
                    routing.beauty_source.short_label(),
                );
                &exv_tip_owned
            };
            if ui
                .add_enabled_ui(can_play || exv_active, |ui| {
                    record_toggle_btn(ui, exv_active, lbl, tip, w)
                })
                .inner
                .on_disabled_hover_text(disabled_tip)
                .clicked()
            {
                (args.on_command)(FlightCommand::ToggleRecordPlaylist(
                    PlaylistRecordFormat::Exv,
                ));
            }
        }
    });

    let r = args.exv_routing.sanitized();
    let route_line = fmt_into(
        args.label_buf,
        format_args!(
            "EXV Route: {} | {} ch | {}",
            r.preset().label(),
            r.channel_count(),
            r.beauty_source.short_label(),
        ),
    );
    ui.add(egui::Label::new(RichText::new(route_line).size(MONO_META_FONT).weak()).truncate())
        .on_hover_text(
            "Active EXV Media Router settings (configure presets, layers, and Beauty source in Render & Floor -> EXV Media Router).",
        );
}

/// Paints the interactive timeline scrubber with shot boundaries, cut ticks, and chase spans.
fn ui_player_progress_bar(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let player = &args.workspace.player;
    let dur = player.duration_s();
    let cur_t = player.time_s;
    let w = ui.available_width().max(80.0);
    let (rect, resp) =
        ui.allocate_exact_size(egui::vec2(w, PROGRESS_BAR_H), Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    painter.rect_filled(rect, 3.0, ui.visuals().extreme_bg_color);

    if dur > 1.0e-4 {
        let frac = (cur_t / dur).clamp(0.0, 1.0) as f32;
        let fill_rect = Rect::from_min_max(
            rect.min,
            Pos2::new(rect.left() + rect.width() * frac, rect.bottom()),
        );
        painter.rect_filled(fill_rect, 3.0, active_accent_tint(ui));

        if let Some(track) = player.active_track() {
            let chase_fill = ui.visuals().warn_fg_color.gamma_multiply(0.45);
            for (ts, te) in track.chase_spans() {
                let x0 = rect.left() + rect.width() * (ts / dur).clamp(0.0, 1.0) as f32;
                let x1 = rect.left() + rect.width() * (te / dur).clamp(0.0, 1.0) as f32;
                let span_rect = Rect::from_min_max(
                    Pos2::new(x0, rect.top() + 2.0),
                    Pos2::new(x1.max(x0 + 2.0), rect.bottom() - 2.0),
                );
                painter.rect_filled(span_rect, 1.5, chase_fill);
            }

            let shot_stroke = Stroke::new(1.0, ui.visuals().weak_text_color().gamma_multiply(0.6));
            for (ts, _te, _kind, _prof) in track.shot_spans() {
                if ts > 1.0e-3 {
                    let x = rect.left() + rect.width() * (ts / dur).clamp(0.0, 1.0) as f32;
                    painter.line_segment(
                        [
                            Pos2::new(x, rect.top() + 3.0),
                            Pos2::new(x, rect.bottom() - 3.0),
                        ],
                        shot_stroke,
                    );
                }
            }

            let cut_stroke = Stroke::new(1.75, ui.visuals().error_fg_color);
            for (tc, _ck) in track.cut_times() {
                let x = rect.left() + rect.width() * (tc / dur).clamp(0.0, 1.0) as f32;
                painter.line_segment(
                    [
                        Pos2::new(x, rect.top() + 1.0),
                        Pos2::new(x, rect.bottom() - 1.0),
                    ],
                    cut_stroke,
                );
            }
        }

        let head_x = rect.left() + rect.width() * frac;
        painter.line_segment(
            [
                Pos2::new(head_x, rect.top()),
                Pos2::new(head_x, rect.bottom()),
            ],
            Stroke::new(2.0, ui.visuals().strong_text_color()),
        );

        if (resp.clicked() || resp.dragged())
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let u = f64::from(((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0));
            (args.on_command)(FlightCommand::Seek(u * dur));
        }

        if resp.hovered()
            && let Some(pos) = ui.ctx().pointer_hover_pos()
        {
            let u = f64::from(((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0));
            let hover_t = u * dur;
            resp.on_hover_text(format!(
                "Seek to {} / {}",
                format_mmss(hover_t),
                format_mmss(dur)
            ));
        }
    }

    painter.rect_stroke(
        rect,
        3.0,
        ui.visuals().widgets.noninteractive.bg_stroke,
        egui::StrokeKind::Inside,
    );
}

/// Renders the compact **Playlist Queue** with single-line rows by default, on-demand inline
/// Transition & Hold editor per slot, reorder/remove icons, and a 1-row Save Playlist strip.
fn ui_player_playlist_queue(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    let q_len = args.workspace.player.queue.len();
    let total_dur: f64 = args
        .workspace
        .player
        .queue
        .iter()
        .map(|s| s.track.duration_s() + f64::from(s.hold_s.max(0.0)))
        .sum();
    let title = if q_len > 0 {
        format!("Queue ({q_len} | {})", format_mmss(total_dur))
    } else {
        "Queue (0)".to_string()
    };

    collapsing_section(ui, "sec_flight_queue", ic::PLAYLIST, &title, |ui| {
        if q_len == 0 {
            ui.label(
                RichText::new("Queue is empty. Play or enqueue a track from the Library below.")
                    .size(SHOT_FONT)
                    .weak(),
            );
        } else {
            let active_idx = args.workspace.player.active_idx;
            let accent = active_accent_tint(ui);
            let accent_stroke = Stroke::new(1.0, ui.visuals().selection.stroke.color);
            let mut deferred_cmds: Vec<FlightCommand> = Vec::new();
            let mut toggle_expand: Option<usize> = None;
            let btn_w = icon_btn_w(ui);
            let hold_lbl_w = text_width(ui, "Hold", &FontId::proportional(MONO_META_FONT)) + 2.0;
            let hold_w = (mono_chars_w(ui, SHOT_FONT, 5) + 12.0).max(48.0);
            let expanded = args.workspace.expanded_queue_slot;

            for (idx, slot) in args.workspace.player.queue.iter().enumerate() {
                let is_active = idx == active_idx;
                let is_expanded = expanded == Some(idx);
                let has_custom_timing =
                    !matches!(slot.transition_in, PlaylistTransition::Cut) || slot.hold_s > 0.01;
                let frame_fill = if is_active {
                    accent.gamma_multiply(0.55)
                } else {
                    Color32::TRANSPARENT
                };

                egui::Frame::NONE
                    .fill(frame_fill)
                    .corner_radius(3.0)
                    .inner_margin(egui::Margin::symmetric(4, 2))
                    .show(ui, |ui| {
                        let row_w = ui.available_width().max(80.0);
                        let dur_s = slot.track.duration_s();
                        let dur_w =
                            mono_chars_w(ui, MONO_META_FONT, duration_char_count(dur_s)) + 4.0;
                        let right_w = dur_w + GAP_SM + btn_w * 4.0 + GAP_SM * 3.0;
                        let left_w = (row_w - right_w - GAP_SM).max(32.0);
                        let display_title = strip_trailing_duration_tag(&slot.title, dur_s);

                        // Single compact primary row: index | stale? | title | dur | [timing] [up] [down] [del]
                        allocate_clamped_ui(
                            ui,
                            egui::vec2(row_w, LIST_ROW_H),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = GAP_SM;
                                allocate_clamped_ui(
                                    ui,
                                    egui::vec2(left_w, LIST_ROW_H),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = GAP_SM;
                                        let idx_txt = fmt_into(
                                            args.label_buf,
                                            format_args!("{:02}.", idx + 1),
                                        );
                                        ui.label(
                                            RichText::new(idx_txt)
                                                .monospace()
                                                .size(MONO_META_FONT)
                                                .weak(),
                                        );
                                        if slot.stale {
                                            stale_badge(
                                                ui,
                                                "Scene geometry hash changed since this track was saved.",
                                            );
                                        }
                                        let title_resp = ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(display_title).size(TITLE_FONT),
                                                )
                                                .truncate()
                                                .sense(Sense::click()),
                                            )
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .on_hover_text(if slot.description.is_empty() {
                                                slot.title.clone()
                                            } else {
                                                format!("{}\n{}", slot.title, slot.description)
                                            });
                                        if title_resp.clicked() {
                                            deferred_cmds
                                                .push(FlightCommand::SelectPlaylistEntry(idx));
                                        }
                                    },
                                );
                                allocate_clamped_ui(
                                    ui,
                                    egui::vec2(dur_w, LIST_ROW_H),
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        let dur_txt = fmt_into(
                                            args.label_buf,
                                            format_args!("{dur_s:.0}s"),
                                        );
                                        ui.label(
                                            RichText::new(dur_txt)
                                                .monospace()
                                                .size(MONO_META_FONT)
                                                .weak(),
                                        );
                                    },
                                );

                                // On-demand transition & hold editor toggle (accented when expanded or non-default).
                                let prev_pad = ui.spacing().button_padding;
                                ui.spacing_mut().button_padding = egui::vec2(2.0, 0.0);
                                let mut tr_btn = egui::Button::new(
                                    RichText::new(ic::SLIDERS_HORIZONTAL).size(ICON_BTN_FONT),
                                );
                                if is_expanded || has_custom_timing {
                                    tr_btn = tr_btn.fill(accent).stroke(accent_stroke);
                                }
                                let tr_tip = format!(
                                    "Transition: {} | Hold: {:.1}s (click to edit)",
                                    transition_label(slot.transition_in),
                                    slot.hold_s
                                );
                                if ui
                                    .add_sized([btn_w, BTN_H], tr_btn)
                                    .on_hover_text(tr_tip)
                                    .clicked()
                                {
                                    toggle_expand = Some(idx);
                                }
                                ui.spacing_mut().button_padding = prev_pad;

                                if compact_icon_btn(
                                    ui,
                                    idx > 0,
                                    [btn_w, BTN_H],
                                    ic::ARROW_UP,
                                    "Move up",
                                )
                                .clicked()
                                {
                                    deferred_cmds.push(FlightCommand::ReorderPlaylist {
                                        from: idx,
                                        to: idx - 1,
                                    });
                                }
                                if compact_icon_btn(
                                    ui,
                                    idx + 1 < q_len,
                                    [btn_w, BTN_H],
                                    ic::ARROW_DOWN,
                                    "Move down",
                                )
                                .clicked()
                                {
                                    deferred_cmds.push(FlightCommand::ReorderPlaylist {
                                        from: idx,
                                        to: idx + 1,
                                    });
                                }
                                if compact_icon_btn(
                                    ui,
                                    true,
                                    [btn_w, BTN_H],
                                    ic::TRASH,
                                    "Remove from playlist",
                                )
                                .clicked()
                                {
                                    deferred_cmds.push(FlightCommand::RemovePlaylistEntry(idx));
                                }
                            },
                        );

                        // Expanded Transition + Hold sub-row (only rendered for the selected slot).
                        if is_expanded {
                            let combo_w =
                                (row_w - hold_w - hold_lbl_w - GAP_SM * 2.0).max(52.0);
                            allocate_clamped_ui(
                                ui,
                                egui::vec2(row_w, LIST_ROW_H),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = GAP_SM;
                                    let cur_tr_lbl = transition_label(slot.transition_in);
                                    let mut new_tr = slot.transition_in;
                                    egui::ComboBox::from_id_salt(("pl_tr", idx))
                                        .width(combo_w)
                                        .truncate()
                                        .selected_text(cur_tr_lbl)
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut new_tr,
                                                PlaylistTransition::Cut,
                                                "Cut",
                                            );
                                            ui.selectable_value(
                                                &mut new_tr,
                                                PlaylistTransition::FadeBlack { s: 0.75 },
                                                "Fade 0.75s",
                                            );
                                            ui.selectable_value(
                                                &mut new_tr,
                                                PlaylistTransition::FlyThrough,
                                                "FlyThrough",
                                            );
                                        })
                                        .response
                                        .on_hover_text(
                                            "Transition style when entering this playlist slot.",
                                        );
                                    if new_tr != slot.transition_in {
                                        deferred_cmds.push(FlightCommand::SetEntryTransition {
                                            idx,
                                            transition: new_tr,
                                        });
                                    }

                                    allocate_clamped_ui(
                                        ui,
                                        egui::vec2(hold_lbl_w, LIST_ROW_H),
                                        Layout::right_to_left(Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new("Hold").size(MONO_META_FONT).weak(),
                                            );
                                        },
                                    );
                                    let mut hold_val = slot.hold_s;
                                    let hold_resp = allocate_clamped_ui(
                                        ui,
                                        egui::vec2(hold_w, ROW_H),
                                        Layout::centered_and_justified(
                                            egui::Direction::LeftToRight,
                                        ),
                                        |ui| {
                                            let font = FontId::monospace(SHOT_FONT);
                                            let style = ui.style_mut();
                                            style.drag_value_text_style = egui::TextStyle::Monospace;
                                            style.override_text_style =
                                                Some(egui::TextStyle::Monospace);
                                            style.override_font_id = Some(font.clone());
                                            style.text_styles.insert(
                                                egui::TextStyle::Monospace,
                                                font,
                                            );
                                            style.spacing.button_padding.x = 2.0;
                                            style.spacing.interact_size.x = hold_w;
                                            ui.add(
                                                egui::DragValue::new(&mut hold_val)
                                                    .range(0.0..=30.0)
                                                    .speed(0.1)
                                                    .fixed_decimals(1)
                                                    .suffix("s"),
                                            )
                                        },
                                    );
                                    let changed = hold_resp
                                        .on_hover_text(
                                            "Final-frame hold duration before advancing to the next track (seconds).",
                                        )
                                        .changed();
                                    if changed {
                                        sanitize_f32(&mut hold_val, 0.0, 30.0, 0.0);
                                        deferred_cmds.push(FlightCommand::SetEntryHold {
                                            idx,
                                            hold_s: hold_val,
                                        });
                                    }
                                },
                            );
                        }
                    });
            }

            if let Some(idx) = toggle_expand {
                args.workspace.expanded_queue_slot = if args.workspace.expanded_queue_slot == Some(idx) {
                    None
                } else {
                    Some(idx)
                };
            }
            for cmd in deferred_cmds {
                (args.on_command)(cmd);
            }
        }

        // Compact 1-row Playlist Save bar (`[playlist_name] [User] [Repo]`).
        ui.add_space(GAP_SM);
        let row_w = ui.available_width().max(80.0);
        let btn_w = icon_btn_w(ui);
        let edit_w = (row_w - btn_w * 2.0 - GAP_SM * 2.0).max(48.0);
        let mut emit_save: Option<bool> = None;

        allocate_clamped_ui(
            ui,
            egui::vec2(row_w, BTN_H),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = GAP_SM;
                ui.add_sized(
                    [edit_w, BTN_H],
                    egui::TextEdit::singleline(&mut args.workspace.player.playlist_name)
                        .hint_text("Playlist name..."),
                )
                .on_hover_text("Playlist filename stem used when saving to User or Repo library.");

                if compact_icon_btn(
                    ui,
                    q_len > 0,
                    [btn_w, BTN_H],
                    ic::FLOPPY_DISK,
                    "Save playlist atomically to User library (~/.nv-rs/flights/).",
                )
                .clicked()
                {
                    emit_save = Some(false);
                }
                if compact_icon_btn(
                    ui,
                    q_len > 0,
                    [btn_w, BTN_H],
                    ic::FOLDER_OPEN,
                    "Save playlist atomically to Repo library (assets/flights/).",
                )
                .clicked()
                {
                    emit_save = Some(true);
                }
            },
        );
        if let Some(to_repo) = emit_save {
            let name = args.workspace.player.playlist_name.clone();
            (args.on_command)(FlightCommand::SaveCurrentPlaylist { name, to_repo });
        }
    });
}

/// Renders the unified **Flight Library** with compact category filter chips (`All | Cur | Repo |
/// User | PL`), header Rescan icon, conditional load-error pill, and single-line track/playlist rows.
fn ui_player_library_browser(ui: &mut Ui, args: &mut FlightUiArgs<'_>) {
    collapsing_section(
        ui,
        "sec_flight_library",
        ic::QUEUE,
        "Flight Library",
        |ui| {
            let err_count = args.workspace.player.library.load_errors.len();
            let filter = args.workspace.library_filter;
            let accent = active_accent_tint(ui);
            let accent_stroke = Stroke::new(1.0, ui.visuals().selection.stroke.color);
            let btn_w = icon_btn_w(ui);
            let row_w = ui.available_width().max(80.0);

            // Header strip: 5 filter chips + Rescan icon button (+ optional error badge).
            let err_w = if err_count > 0 { btn_w + GAP_SM } else { 0.0 };
            let chips_w = (row_w - btn_w - err_w - GAP_SM).max(60.0);
            let chip_w = ((chips_w - GAP_XS * 4.0) / 5.0).max(12.0);
            allocate_clamped_ui(
                ui,
                egui::vec2(row_w, BTN_H),
                Layout::left_to_right(Align::Center),
                |ui| {
                    let prev_pad = ui.spacing().button_padding;
                    ui.spacing_mut().button_padding = egui::vec2(1.0, 0.0);
                    ui.spacing_mut().item_spacing.x = GAP_XS;
                    for f in FlightLibraryFilter::ALL {
                        let mut btn =
                            egui::Button::new(RichText::new(f.label()).size(MONO_META_FONT))
                                .truncate();
                        if filter == f {
                            btn = btn.fill(accent).stroke(accent_stroke);
                        }
                        if ui
                            .add_sized([chip_w, BTN_H], btn)
                            .on_hover_text(f.tooltip())
                            .clicked()
                        {
                            args.workspace.library_filter = f;
                        }
                    }
                    ui.spacing_mut().item_spacing.x = GAP_SM;
                    ui.spacing_mut().button_padding = prev_pad;

                    if compact_icon_btn(
                        ui,
                        true,
                        [btn_w, BTN_H],
                        ic::ARROWS_CLOCKWISE,
                        "Rescan assets/flights and ~/.nv-rs/flights on disk.",
                    )
                    .clicked()
                    {
                        (args.on_command)(FlightCommand::RescanLibrary);
                    }

                    if err_count > 0 {
                        let errs: Vec<String> = args
                            .workspace
                            .player
                            .library
                            .load_errors
                            .iter()
                            .take(6)
                            .map(|(p, e)| format!("{}: {e}", p.display()))
                            .collect();
                        let resp = egui::Frame::NONE
                            .fill(hdr_amber_tint(ui))
                            .corner_radius(3.0)
                            .inner_margin(egui::Margin::symmetric(3, 1))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(ic::WARNING)
                                        .size(ICON_BTN_FONT)
                                        .color(ui.visuals().warn_fg_color),
                                )
                            })
                            .inner;
                        resp.on_hover_ui(|ui| {
                            ui.label(
                                RichText::new(format!("{err_count} library load error(s):"))
                                    .strong()
                                    .color(ui.visuals().warn_fg_color),
                            );
                            for line in &errs {
                                ui.label(line);
                            }
                        });
                    }
                },
            );

            ui.add_space(GAP_SM);
            let mut deferred: Vec<FlightCommand> = Vec::new();
            let mut shown_any = false;
            let show_tag = filter == FlightLibraryFilter::All;

            if matches!(
                filter,
                FlightLibraryFilter::All | FlightLibraryFilter::Curated
            ) {
                for (i, c) in args.workspace.player.curated.iter().enumerate() {
                    shown_any = true;
                    match library_item_row(
                        ui,
                        args.label_buf,
                        &c.label,
                        &c.description,
                        TrackOrigin::Curated.label(),
                        show_tag.then_some("Cur"),
                        c.duration_s,
                        false,
                        btn_w,
                    ) {
                        Some(LibraryRowAction::Play) => {
                            deferred.push(FlightCommand::PlayCuratedRail(i));
                        }
                        Some(LibraryRowAction::Enqueue) => {
                            deferred.push(FlightCommand::EnqueueCuratedRail(i));
                        }
                        None => {}
                    }
                }
            }

            if matches!(filter, FlightLibraryFilter::All | FlightLibraryFilter::Repo) {
                for t in &args.workspace.player.library.tracks {
                    if t.source == LibrarySource::Repo {
                        shown_any = true;
                        let tip = format!("Scene: {} ({})", t.scene_id, t.path.display());
                        match library_item_row(
                            ui,
                            args.label_buf,
                            &t.name,
                            &tip,
                            "Repo",
                            show_tag.then_some("Rep"),
                            t.duration_s,
                            t.stale,
                            btn_w,
                        ) {
                            Some(LibraryRowAction::Play) => {
                                deferred.push(FlightCommand::PlayLibraryTrack(t.path.clone()));
                            }
                            Some(LibraryRowAction::Enqueue) => {
                                deferred.push(FlightCommand::EnqueueLibraryTrack(t.path.clone()));
                            }
                            None => {}
                        }
                    }
                }
            }

            if matches!(filter, FlightLibraryFilter::All | FlightLibraryFilter::User) {
                for t in &args.workspace.player.library.tracks {
                    if t.source == LibrarySource::User {
                        shown_any = true;
                        let tip = format!("Scene: {} ({})", t.scene_id, t.path.display());
                        match library_item_row(
                            ui,
                            args.label_buf,
                            &t.name,
                            &tip,
                            "User",
                            show_tag.then_some("Usr"),
                            t.duration_s,
                            t.stale,
                            btn_w,
                        ) {
                            Some(LibraryRowAction::Play) => {
                                deferred.push(FlightCommand::PlayLibraryTrack(t.path.clone()));
                            }
                            Some(LibraryRowAction::Enqueue) => {
                                deferred.push(FlightCommand::EnqueueLibraryTrack(t.path.clone()));
                            }
                            None => {}
                        }
                    }
                }
            }

            if matches!(
                filter,
                FlightLibraryFilter::All | FlightLibraryFilter::Playlists
            ) {
                for pl in &args.workspace.player.library.playlists {
                    shown_any = true;
                    let pl_row_w = ui.available_width().max(80.0);
                    let src = match pl.source {
                        LibrarySource::Repo => "Repo",
                        LibrarySource::User => "User",
                    };
                    let meta = fmt_into(
                        args.label_buf,
                        format_args!("[{src}] {}t", pl.entry_count),
                    )
                    .to_owned();
                    let meta_w = mono_chars_w(ui, MONO_META_FONT, meta.len().max(9)) + 4.0;
                    let right_w = meta_w + GAP_SM + btn_w;
                    let left_w = (pl_row_w - right_w - GAP_SM).max(36.0);
                    allocate_clamped_ui(
                        ui,
                        egui::vec2(pl_row_w, LIST_ROW_H),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = GAP_SM;
                            allocate_clamped_ui(
                                ui,
                                egui::vec2(left_w, LIST_ROW_H),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = GAP_SM;
                                    if show_tag {
                                        ui.label(
                                            RichText::new("PL")
                                                .monospace()
                                                .size(MONO_META_FONT)
                                                .weak(),
                                        );
                                    }
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&pl.name).size(TITLE_FONT),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(pl.path.display().to_string());
                                },
                            );
                            allocate_clamped_ui(
                                ui,
                                egui::vec2(meta_w, LIST_ROW_H),
                                Layout::right_to_left(Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(&meta)
                                            .monospace()
                                            .size(MONO_META_FONT)
                                            .weak(),
                                    );
                                },
                            );
                            if compact_icon_btn(
                                ui,
                                true,
                                [btn_w, BTN_H],
                                ic::FOLDER_OPEN,
                                "Load playlist into queue",
                            )
                            .clicked()
                            {
                                deferred.push(FlightCommand::LoadPlaylistFile(pl.path.clone()));
                            }
                        },
                    );
                }
            }

            if !shown_any {
                let empty_msg = match filter {
                    FlightLibraryFilter::All => "No flights found for active scene.",
                    FlightLibraryFilter::Curated => "No curated rails for active scene.",
                    FlightLibraryFilter::Repo => "No repo tracks in assets/flights/.",
                    FlightLibraryFilter::User => "No user tracks in ~/.nv-rs/flights/ yet.",
                    FlightLibraryFilter::Playlists => "No saved playlists found.",
                };
                ui.label(RichText::new(empty_msg).size(SHOT_FONT).weak());
            }

            for cmd in deferred {
                (args.on_command)(cmd);
            }
        },
    );
}

/// Action emitted by a single row in the Flight Library Browser.
enum LibraryRowAction {
    Play,
    Enqueue,
}

/// Renders one fixed-height single-line row in the Flight Library with optional compact origin tag,
/// right-aligned monospace duration, and Play / Enqueue icon buttons.
#[expect(
    clippy::too_many_arguments,
    reason = "internal stateless row helper keeps call sites concise"
)]
fn library_item_row(
    ui: &mut Ui,
    buf: &mut String,
    name: &str,
    tooltip: &str,
    badge: &str,
    inline_tag: Option<&str>,
    duration_s: f64,
    stale: bool,
    btn_w: f32,
) -> Option<LibraryRowAction> {
    let mut action = None;
    let row_w = ui.available_width().max(80.0);
    let dur_w = mono_chars_w(ui, MONO_META_FONT, duration_char_count(duration_s)) + 4.0;
    let right_w = dur_w + GAP_SM + btn_w * 2.0 + GAP_SM;
    let left_w = (row_w - right_w - GAP_SM).max(36.0);
    let display_name = strip_trailing_duration_tag(name, duration_s);

    allocate_clamped_ui(
        ui,
        egui::vec2(row_w, LIST_ROW_H),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = GAP_SM;
            allocate_clamped_ui(
                ui,
                egui::vec2(left_w, LIST_ROW_H),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = GAP_SM;
                    if let Some(tag) = inline_tag {
                        ui.label(
                            RichText::new(tag)
                                .monospace()
                                .size(MONO_META_FONT)
                                .weak(),
                        );
                    }
                    if stale {
                        stale_badge(
                            ui,
                            "Stale: scene content hash differs from when this track was created.",
                        );
                    }
                    ui.add(
                        egui::Label::new(RichText::new(display_name).size(TITLE_FONT)).truncate(),
                    )
                    .on_hover_text(format!("[{badge}] {name}\n{tooltip}"));
                },
            );
            allocate_clamped_ui(
                ui,
                egui::vec2(dur_w, LIST_ROW_H),
                Layout::right_to_left(Align::Center),
                |ui| {
                    let meta = fmt_into(buf, format_args!("{duration_s:.0}s"));
                    ui.label(RichText::new(meta).monospace().size(MONO_META_FONT).weak());
                },
            );
            if compact_icon_btn(ui, true, [btn_w, BTN_H], ic::PLAY, "Play now").clicked() {
                action = Some(LibraryRowAction::Play);
            }
            if compact_icon_btn(
                ui,
                true,
                [btn_w, BTN_H],
                ic::PLUS,
                "Append to playlist queue",
            )
            .clicked()
            {
                action = Some(LibraryRowAction::Enqueue);
            }
        },
    );
    action
}

// ---------------------------------------------------------------------------
// Flight-specific zero-ghost-slot property helpers & canvas painters
// ---------------------------------------------------------------------------

/// Renders a full-width Flight property row (without the dead `ANIM_BTN_W` ghost keyframe slot)
/// binding `tip` to the left label and passing the exact available control width `ctrl_w`.
fn flight_prop_row(
    ui: &mut Ui,
    label: &str,
    tip: &str,
    add_ctrl: impl FnOnce(&mut Ui, f32),
) {
    let has_tip = !tip.is_empty();
    prop_row_labeled(ui, label, has_tip, |ui, label_resp| {
        if has_tip {
            label_resp.on_hover_text(tip);
        }
        let ctrl_w = ui.available_width().max(40.0);
        ui.spacing_mut().item_spacing.x = GAP_SM;
        allocate_clamped_ui(
            ui,
            egui::vec2(ctrl_w, ROW_H),
            Layout::left_to_right(Align::Center),
            |ui| {
                add_ctrl(ui, ctrl_w);
            },
        );
    });
}

/// Renders a right-edge-aligned Flight slider + monospace `VAL_W` numeric box (without dead
/// animation slots) and binds `tip` to label, slider track, and numeric input.
fn flight_slider_f32(
    ui: &mut Ui,
    label: &str,
    val: &mut f32,
    range: RangeInclusive<f32>,
    decimals: usize,
    suffix: &str,
    tip: &str,
) {
    let has_tip = !tip.is_empty();
    prop_row_labeled(ui, label, has_tip, |ui, label_resp| {
        let rem_w = ui.available_width().max(52.0);
        let val_w = VAL_W.min((rem_w - GAP_SM - 16.0).max(36.0));
        let track_w = (rem_w - val_w - GAP_SM).max(16.0);
        ui.spacing_mut().item_spacing.x = GAP_SM;
        ui.spacing_mut().slider_width = track_w;

        let span = (*range.end() - *range.start()).abs();
        let drag_speed = if span.is_finite() && span > 0.0 {
            (span / 250.0).clamp(0.005, 2.0)
        } else {
            0.01
        };

        let slider_resp = ui.add_sized(
            [track_w, ROW_H],
            egui::Slider::new(val, range.clone()).show_value(false),
        );
        let mut drag = egui::DragValue::new(val)
            .range(range)
            .fixed_decimals(decimals)
            .speed(drag_speed);
        if !suffix.is_empty() {
            drag = drag.suffix(suffix);
        }
        let drag_resp = slider_drag_value(ui, val_w, drag);
        if has_tip {
            label_resp.on_hover_text(tip);
            slider_resp.on_hover_text(tip);
            drag_resp.on_hover_text(tip);
        }
    });
}

/// Renders a Flight boolean toggle aligned flush with [`flight_slider_f32`] and bound to `tip`.
fn flight_toggle(ui: &mut Ui, label: &str, val: &mut bool, text: &str, tip: &str) {
    let has_tip = !tip.is_empty();
    prop_row_labeled(ui, label, has_tip, |ui, label_resp| {
        let ctrl_w = ui.available_width().max(24.0);
        let resp = allocate_clamped_ui(
            ui,
            egui::vec2(ctrl_w, ROW_H),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                ui.checkbox(val, text)
            },
        );
        if has_tip {
            label_resp.on_hover_text(tip);
            resp.on_hover_text(tip);
        }
    });
}

/// Renders an enabled/disabled text button locked to exact `[w, BTN_H]` dimensions.
fn sized_btn(
    ui: &mut Ui,
    enabled: bool,
    w: f32,
    text: impl Into<egui::WidgetText>,
) -> egui::Response {
    ui.add_enabled_ui(enabled, |ui| {
        ui.add_sized([w, BTN_H], egui::Button::new(text).truncate())
    })
    .inner
}

/// Computes a uniform icon-button width wide enough for an [`ICON_BTN_FONT`] Phosphor glyph plus
/// compact horizontal padding and 1 px stroke at the active UI scale.
fn icon_btn_w(ui: &Ui) -> f32 {
    let glyph = ui
        .ctx()
        .fonts_mut(|f| f.glyph_width(&FontId::proportional(ICON_BTN_FONT), 'W'));
    (glyph + 8.0).ceil().max(20.0)
}

/// Renders a fixed-size Phosphor icon action button with tight padding so its outer rect matches
/// `size` exactly without expanding into sibling columns.
fn compact_icon_btn(
    ui: &mut Ui,
    enabled: bool,
    size: [f32; 2],
    icon: &str,
    tooltip: &str,
) -> egui::Response {
    let prev_pad = ui.spacing().button_padding;
    ui.spacing_mut().button_padding = egui::vec2(2.0, 0.0);
    let resp = ui
        .add_enabled_ui(enabled, |ui| {
            ui.add_sized(
                size,
                egui::Button::new(RichText::new(icon).size(ICON_BTN_FONT)),
            )
        })
        .inner;
    ui.spacing_mut().button_padding = prev_pad;
    resp.on_hover_text(tooltip)
}

/// Measures the exact width of `chars` monospace digits at font `size`.
fn mono_chars_w(ui: &Ui, size: f32, chars: usize) -> f32 {
    let font = FontId::monospace(size);
    let cw = ui.ctx().fonts_mut(|f| f.glyph_width(&font, '0'));
    (cw * chars as f32).ceil()
}

/// Measures the exact pixel width of `text` laid out in `font` on one line.
fn text_width(ui: &Ui, text: &str, font: &FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_owned(), font.clone(), Color32::WHITE)
        .size()
        .x
        .ceil()
}

/// Sanitizes an edited `f32` into `lo..=hi`, falling back to `fallback` if non-finite.
#[inline]
fn sanitize_f32(v: &mut f32, lo: f32, hi: f32, fallback: f32) {
    *v = if v.is_finite() {
        v.clamp(lo, hi)
    } else {
        fallback.clamp(lo, hi)
    };
}

/// Advances a deterministic human-readable seed (`1..=999_999`) via one SplitMix64 step so
/// artists can cycle Auto-Plan variations with one click without 19-digit overflow.
#[must_use]
fn next_readable_seed(cur: u64) -> u64 {
    let mut z = cur.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let candidate = (z % 999_999) + 1;
    if candidate == cur {
        (candidate % 999_999) + 1
    } else {
        candidate
    }
}

/// Character count needed for a rounded `{dur:.0}s` duration label (at least 4 chars for `"999s"`
/// columnar alignment across rows).
fn duration_char_count(duration_s: f64) -> usize {
    let secs = if duration_s.is_finite() && duration_s > 0.0 {
        duration_s.round() as u64
    } else {
        0
    };
    let digits = if secs < 10 {
        1
    } else if secs < 100 {
        2
    } else if secs < 1000 {
        3
    } else if secs < 10_000 {
        4
    } else {
        5
    };
    (digits + 1).max(4)
}

/// Strips a redundant trailing `" (24s)"` / `" (45.0 s)"` duration suffix from `title` when it
/// matches `duration_s` within `1.0 s`, preventing rows with a dedicated right-aligned duration
/// column from displaying `"Street Navigation (24s) 24s"`.
fn strip_trailing_duration_tag(title: &str, duration_s: f64) -> &str {
    let trimmed = title.trim_end();
    if !duration_s.is_finite() || duration_s <= 0.0 {
        return trimmed;
    }
    let Some(no_close) = trimmed.strip_suffix(')') else {
        return trimmed;
    };
    let Some(open_idx) = no_close.rfind('(') else {
        return trimmed;
    };
    let inner = no_close[open_idx + 1..].trim();
    let Some(num_str) = inner
        .strip_suffix('s')
        .or_else(|| inner.strip_suffix('S'))
        .map(str::trim)
    else {
        return trimmed;
    };
    let Ok(parsed) = num_str.parse::<f64>() else {
        return trimmed;
    };
    if (parsed - duration_s).abs() <= 1.0 {
        let prefix = trimmed[..open_idx].trim_end();
        if !prefix.is_empty() {
            return prefix;
        }
    }
    trimmed
}

/// Compact theme-aware amber stale-track warning pill using [`hdr_amber_tint`].
fn stale_badge(ui: &mut Ui, tooltip: &str) {
    let resp = egui::Frame::NONE
        .fill(hdr_amber_tint(ui))
        .corner_radius(2.0)
        .inner_margin(egui::Margin::symmetric(2, 0))
        .show(ui, |ui| {
            ui.label(
                RichText::new(ic::WARNING)
                    .size(MONO_META_FONT)
                    .color(ui.visuals().warn_fg_color),
            )
        })
        .inner;
    resp.on_hover_text(tooltip);
}

/// Compact single-line status footer shown below sections when the workspace has a status message.
fn status_footer(ui: &mut Ui, msg: &str) {
    if msg.is_empty() {
        return;
    }
    ui.add_space(GAP_XS);
    ui.separator();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = GAP_SM;
        ui.label(RichText::new(ic::INFO).size(TITLE_FONT).weak());
        ui.add(egui::Label::new(RichText::new(msg).size(SHOT_FONT).weak()).truncate())
            .on_hover_text(msg);
    });
}

fn format_mmss(seconds: f64) -> String {
    let s = if seconds.is_finite() && seconds > 0.0 {
        seconds
    } else {
        0.0
    };
    let mins = (s / 60.0).floor() as u64;
    let rem = s - (mins as f64) * 60.0;
    format!("{mins:02}:{rem:04.1}")
}

const fn transition_label(tr: PlaylistTransition) -> &'static str {
    match tr {
        PlaylistTransition::Cut => "Cut",
        PlaylistTransition::FadeBlack { .. } => "Fade",
        PlaylistTransition::FlyThrough => "FlyThrough",
    }
}

#[derive(Clone, Copy)]
struct SeriesStyle {
    color: Color32,
    dashed: bool,
    abs_y: bool,
}

fn paint_series(
    painter: &egui::Painter,
    rect: Rect,
    xs: &[f32],
    ys: &[f32],
    bounds: (f32, f32),
    style: SeriesStyle,
) {
    let (x_max, y_max) = bounds;
    let n = xs.len().min(ys.len());
    if n < 2 || !x_max.is_finite() || !y_max.is_finite() || x_max <= 0.0 || y_max <= 0.0 {
        return;
    }
    let stride = (n as f32 / rect.width().max(1.0)).ceil().max(1.0) as usize;
    let map = |i: usize| {
        let xv = if xs[i].is_finite() { xs[i] } else { 0.0 };
        let y_raw = if ys[i].is_finite() { ys[i] } else { 0.0 };
        let yv = if style.abs_y { y_raw.abs() } else { y_raw };
        Pos2::new(
            rect.left() + rect.width() * (xv / x_max).clamp(0.0, 1.0),
            rect.bottom() - 2.0 - (rect.height() - 4.0) * (yv / y_max).clamp(0.0, 1.0),
        )
    };
    let stroke = Stroke::new(if style.dashed { 1.0 } else { 1.35 }, style.color);
    let mut prev = map(0);
    let mut seg_i = 0usize;
    let mut i = stride;
    while i < n {
        let cur = map(i);
        if !style.dashed || seg_i.is_multiple_of(2) {
            painter.line_segment([prev, cur], stroke);
        }
        prev = cur;
        seg_i += 1;
        i += stride;
    }
    let last = map(n - 1);
    if !style.dashed || seg_i.is_multiple_of(2) {
        painter.line_segment([prev, last], stroke);
    }
}

fn paint_loop_curve(
    painter: &egui::Painter,
    rect: Rect,
    pts: &[LoopPoint],
    x_max: f32,
    y_max: f32,
    color: Color32,
) {
    if pts.len() < 2 || !x_max.is_finite() || !y_max.is_finite() || x_max <= 0.0 || y_max <= 0.0 {
        return;
    }
    let stride = (pts.len() as f32 / rect.width().max(1.0)).ceil().max(1.0) as usize;
    let to_screen = |p: &LoopPoint| {
        let t = if p.rail_t.is_finite() { p.rail_t } else { 0.0 };
        let ms = if p.rt_ms.is_finite() { p.rt_ms } else { 0.0 };
        Pos2::new(
            rect.left() + rect.width() * (t / x_max).clamp(0.0, 1.0),
            rect.bottom() - 1.0 - (rect.height() - 2.0) * (ms / y_max).clamp(0.0, 1.0),
        )
    };
    let stroke = Stroke::new(1.25, color);
    let mut prev = to_screen(&pts[0]);
    for p in pts.iter().step_by(stride).skip(1) {
        let cur = to_screen(p);
        painter.line_segment([prev, cur], stroke);
        prev = cur;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flight::player::{CuratedTrackEntry, PlaylistSlot};
    use crate::ui::{UiTheme, install_fonts};
    use flight_navigator::fnav_core::{
        Aim, CameraState, Cut, CutEvidence, CutKind, Kinematic, Lens, Transition,
    };
    use glam::Vec3;

    fn sample_track(segment_count: usize, seg_dur_s: f64) -> Track {
        let mut segments = Vec::with_capacity(segment_count);
        for i in 0..segment_count {
            let x0 = (i as f32) * 10.0;
            let k0 = Kinematic {
                state: CameraState::from_look_at(
                    Vec3::new(x0, 5.0, 20.0),
                    Vec3::new(x0 + 5.0, 2.0, 0.0),
                    Vec3::Y,
                    Lens::pinhole(35.0),
                ),
                ..Kinematic::default()
            };
            let k1 = Kinematic {
                state: CameraState::from_look_at(
                    Vec3::new(x0 + 10.0, 6.0, 20.0),
                    Vec3::new(x0 + 15.0, 2.0, 0.0),
                    Vec3::Y,
                    Lens::pinhole(50.0),
                ),
                ..Kinematic::default()
            };
            if i > 0 && i.is_multiple_of(4) {
                segments.push(Segment::Cut(Cut {
                    kind: CutKind::Contrast,
                    score: 0.9,
                    evidence: CutEvidence {
                        metric_a: 45.0,
                        metric_b: 2.0,
                        note: "test cut".to_string(),
                    },
                }));
            }
            segments.push(Segment::Transition(Transition::direct(
                k0,
                k1,
                seg_dur_s,
                Aim::Squad,
            )));
        }
        Track {
            segments,
            looping: false,
        }
    }

    #[test]
    fn strip_trailing_duration_tag_removes_matching_suffix_only() {
        assert_eq!(
            strip_trailing_duration_tag("Street Navigation (24s)", 24.0),
            "Street Navigation"
        );
        assert_eq!(
            strip_trailing_duration_tag("Street Navigation (24s)", 24.4),
            "Street Navigation"
        );
        assert_eq!(
            strip_trailing_duration_tag("El Segundo Orbit (45.0 s)", 45.0),
            "El Segundo Orbit"
        );
        assert_eq!(
            strip_trailing_duration_tag("Street Navigation (24s)", 60.0),
            "Street Navigation (24s)"
        );
        assert_eq!(
            strip_trailing_duration_tag("gundo_auto_42", 45.0),
            "gundo_auto_42"
        );
        assert_eq!(strip_trailing_duration_tag("(24s)", 24.0), "(24s)");
        assert_eq!(
            strip_trailing_duration_tag("Track (v2)", 24.0),
            "Track (v2)"
        );
    }

    #[test]
    fn next_readable_seed_advances_within_readable_bounds() {
        let mut s = 42u64;
        for _ in 0..32 {
            let next = next_readable_seed(s);
            assert_ne!(next, s);
            assert!((1..=999_999).contains(&next));
            s = next;
        }
    }

    #[test]
    fn contact_sheet_expands_naturally_without_scroll_jail_or_overflow() {
        let mut ws = FlightWorkspace::default();
        ws.lab.preview_track = Some(sample_track(14, 3.0));
        let mut stats = FlightStats::new();
        let mut is_counters = false;
        let mut time_scale = 1.0_f32;
        let mut label_buf = String::with_capacity(96);

        for panel_w in [260.0_f32, 300.0, 340.0] {
            let ctx = egui::Context::default();
            install_fonts(&ctx);
            let _dock = UiTheme::Obsidian.apply(&ctx);
            let mut st = egui::collapsing_header::CollapsingState::load_with_default_open(
                &ctx,
                egui::Id::new("sec_flight_contact"),
                true,
            );
            st.set_open(true);
            st.store(&ctx);
            let mut contact_height = 0.0_f32;
            let mut content_right = 0.0_f32;

            for _ in 0..2 {
                let raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(panel_w, 2000.0))),
                    ..Default::default()
                };
                let out = ctx.run_ui(raw, |ui| {
                    ui.set_max_width(panel_w);
                    ui.set_width(panel_w);
                    let mut on_cmd = |_cmd: FlightCommand| {};
                    let mut on_ov = || {};
                    let mut on_csv = || {};
                    let mut on_seek = |_pose: CameraPose| {};
                    let mut args = FlightUiArgs {
                        workspace: &mut ws,
                        flight_stats: &mut stats,
                        is_csg_scene: true,
                        rt_ms: 8.5,
                        is_counters: &mut is_counters,
                        last_is_counts: None,
                        cur_pose: CameraPose::default(),
                        is_recording: false,
                        record_frames: 0,
                        is_recording_exv: false,
                        exv_encoded_frames: 0,
                        exv_profile: ExvProfile::default(),
                        exv_routing: ExvRouting::default(),
                        time_scale: &mut time_scale,
                        flight_path_overlay_on: false,
                        label_buf: &mut label_buf,
                        on_command: &mut on_cmd,
                        on_toggle_flight_path_overlay: &mut on_ov,
                        on_export_flight_csv: &mut on_csv,
                        on_seek_pose: &mut on_seek,
                    };
                    let y0 = ui.cursor().top();
                    ui_flight_contact_sheet(ui, &mut args);
                    contact_height = ui.cursor().top() - y0;
                    content_right = ui.min_rect().right();
                });
                out.drop_without_applying_deltas();
            }

            assert!(
                contact_height > 240.0,
                "panel_w={panel_w}: Contact Sheet stayed cramped at {contact_height:.1} px (expected > 240 px)"
            );
            assert!(
                content_right <= panel_w + 1.0,
                "panel_w={panel_w}: Contact Sheet overflowed right edge ({content_right:.1} > {panel_w:.1})"
            );
        }
    }

    #[test]
    fn unified_flight_panel_both_modes_never_overflow_at_standard_widths() {
        let mut ws = FlightWorkspace::default();
        ws.lab.preview_track = Some(sample_track(6, 4.0));
        ws.player.curated.clear();
        ws.player.curated.push(CuratedTrackEntry {
            id: "curated_street".to_string(),
            label: "Street Navigation (24s)".to_string(),
            description: "Street-level tour through Gundo".to_string(),
            scene_id: "gundo".to_string(),
            track: sample_track(4, 6.0),
            duration_s: 24.0,
        });
        ws.player.queue.clear();
        ws.player.queue.push(PlaylistSlot {
            title: "Street Navigation (24s)".to_string(),
            description: "Street-level tour through Gundo".to_string(),
            scene_id: "gundo".to_string(),
            track_id: "curated_street".to_string(),
            file_path: None,
            track: sample_track(4, 6.0),
            plan: None,
            transition_in: PlaylistTransition::Cut,
            hold_s: 0.0,
            stale: false,
            origin: TrackOrigin::Curated,
        });
        ws.player.queue.push(PlaylistSlot {
            title: "Very Long Cinematic Aerial Flythrough Over El Segundo Refinery (90s)".to_string(),
            description: "Extended aerial overview".to_string(),
            scene_id: "gundo".to_string(),
            track_id: "curated_aerial".to_string(),
            file_path: None,
            track: sample_track(5, 18.0),
            plan: None,
            transition_in: PlaylistTransition::FlyThrough,
            hold_s: 1.5,
            stale: true,
            origin: TrackOrigin::RepoLibrary,
        });
        ws.expanded_queue_slot = Some(1);

        let mut stats = FlightStats::new();
        let mut is_counters = false;
        let mut time_scale = 1.0_f32;
        let mut label_buf = String::with_capacity(96);

        for mode in [FlightPanelTab::Generate, FlightPanelTab::Playlist] {
            ws.panel_tab = mode;
            for panel_w in [240.0_f32, 280.0, 340.0] {
                let ctx = egui::Context::default();
                install_fonts(&ctx);
                let _dock = UiTheme::Obsidian.apply(&ctx);
                let mut content_right = 0.0_f32;

                for _ in 0..2 {
                    let raw = egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(
                            Pos2::ZERO,
                            egui::vec2(panel_w, 1200.0),
                        )),
                        ..Default::default()
                    };
                    let out = ctx.run_ui(raw, |ui| {
                        ui.set_max_width(panel_w);
                        ui.set_width(panel_w);
                        let mut on_cmd = |_cmd: FlightCommand| {};
                        let mut on_ov = || {};
                        let mut on_csv = || {};
                        let mut on_seek = |_pose: CameraPose| {};
                        let mut args = FlightUiArgs {
                            workspace: &mut ws,
                            flight_stats: &mut stats,
                            is_csg_scene: true,
                            rt_ms: 8.5,
                            is_counters: &mut is_counters,
                            last_is_counts: None,
                            cur_pose: CameraPose::default(),
                            is_recording: false,
                            record_frames: 0,
                            is_recording_exv: false,
                            exv_encoded_frames: 0,
                            exv_profile: ExvProfile::default(),
                            exv_routing: ExvRouting::default(),
                            time_scale: &mut time_scale,
                            flight_path_overlay_on: true,
                            label_buf: &mut label_buf,
                            on_command: &mut on_cmd,
                            on_toggle_flight_path_overlay: &mut on_ov,
                            on_export_flight_csv: &mut on_csv,
                            on_seek_pose: &mut on_seek,
                        };
                        ui_flight_panel(ui, &mut args);
                        content_right = ui.min_rect().right();
                    });
                    out.drop_without_applying_deltas();
                }

                assert!(
                    content_right <= panel_w + 1.0,
                    "mode={mode:?} panel_w={panel_w}: Flight panel overflowed right edge ({content_right:.1} > {panel_w:.1})"
                );
            }
        }
    }

    #[test]
    fn flight_player_playlist_record_row_zero_jump_and_emits_both_formats() {
        let mut ws = FlightWorkspace::default();
        ws.player.queue.clear();
        ws.player.queue.push(PlaylistSlot {
            title: "Marina Coastal Loop".to_string(),
            description: "Coastal flythrough".to_string(),
            scene_id: "marina".to_string(),
            track_id: "curated_marina".to_string(),
            file_path: None,
            track: sample_track(4, 6.0),
            plan: None,
            transition_in: PlaylistTransition::Cut,
            hold_s: 0.0,
            stale: false,
            origin: TrackOrigin::Curated,
        });

        let mut stats = FlightStats::new();
        let mut is_counters = false;
        let mut time_scale = 1.0_f32;
        let mut label_buf = String::with_capacity(96);

        for theme in [UiTheme::Obsidian, UiTheme::Light] {
            for panel_w in [240.0_f32, 300.0, 360.0] {
                let ctx = egui::Context::default();
                install_fonts(&ctx);
                let _dock = theme.apply(&ctx);

                let mut measure = |rec_mp4: bool, rec_exv: bool, prof: ExvProfile| -> (f32, f32) {
                    let mut h = 0.0_f32;
                    let mut r = 0.0_f32;
                    for _ in 0..2 {
                        let raw = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(
                                Pos2::ZERO,
                                egui::vec2(panel_w, 200.0),
                            )),
                            ..Default::default()
                        };
                        let out = ctx.run_ui(raw, |ui| {
                            ui.set_max_width(panel_w);
                            ui.set_width(panel_w);
                            let mut on_cmd = |_cmd: FlightCommand| {};
                            let mut on_ov = || {};
                            let mut on_csv = || {};
                            let mut on_seek = |_pose: CameraPose| {};
                            let mut args = FlightUiArgs {
                                workspace: &mut ws,
                                flight_stats: &mut stats,
                                is_csg_scene: true,
                                rt_ms: 8.0,
                                is_counters: &mut is_counters,
                                last_is_counts: None,
                                cur_pose: CameraPose::default(),
                                is_recording: rec_mp4,
                                record_frames: if rec_mp4 { 120 } else { 0 },
                                is_recording_exv: rec_exv,
                                exv_encoded_frames: if rec_exv { 96 } else { 0 },
                                exv_profile: prof,
                                exv_routing: ExvRouting::default(),
                                time_scale: &mut time_scale,
                                flight_path_overlay_on: false,
                                label_buf: &mut label_buf,
                                on_command: &mut on_cmd,
                                on_toggle_flight_path_overlay: &mut on_ov,
                                on_export_flight_csv: &mut on_csv,
                                on_seek_pose: &mut on_seek,
                            };
                            let y0 = ui.cursor().top();
                            ui_player_record_row(ui, &mut args);
                            h = ui.cursor().top() - y0;
                            r = ui.min_rect().right();
                        });
                        out.drop_without_applying_deltas();
                    }
                    (h, r)
                };

                let (idle_h, idle_r) = measure(false, false, ExvProfile::Compact);
                let (mp4_h, mp4_r) = measure(true, false, ExvProfile::Hybrid);
                let (exv_h, exv_r) = measure(false, true, ExvProfile::Hybrid);
                let (both_h, both_r) = measure(true, true, ExvProfile::Lossless);

                assert!(idle_h > 0.0);
                assert!(
                    (mp4_h - idle_h).abs() <= 1e-3
                        && (exv_h - idle_h).abs() <= 1e-3
                        && (both_h - idle_h).abs() <= 1e-3,
                    "{theme:?} panel_w={panel_w}: playlist record row height jumped ({idle_h}, {mp4_h}, {exv_h}, {both_h})"
                );
                assert!(
                    idle_r <= panel_w + 1.0
                        && mp4_r <= panel_w + 1.0
                        && exv_r <= panel_w + 1.0
                        && both_r <= panel_w + 1.0,
                    "{theme:?} panel_w={panel_w}: playlist record row overflowed ({idle_r}, {mp4_r}, {exv_r}, {both_r})"
                );
            }
        }

        // Verify clicking left/right halves of the record button row emits MP4 and EXV toggles.
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let _dock = UiTheme::Obsidian.apply(&ctx);
        let mut row_rect = Rect::NOTHING;
        let mut run_pass = |events: Vec<egui::Event>, row_rect_out: &mut Rect| -> Vec<FlightCommand> {
            let mut emitted = Vec::new();
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(300.0, 120.0))),
                events,
                ..Default::default()
            };
            let out = ctx.run_ui(raw, |ui| {
                ui.set_max_width(300.0);
                ui.set_width(300.0);
                let mut on_cmd = |cmd: FlightCommand| emitted.push(cmd);
                let mut on_ov = || {};
                let mut on_csv = || {};
                let mut on_seek = |_pose: CameraPose| {};
                let mut args = FlightUiArgs {
                    workspace: &mut ws,
                    flight_stats: &mut stats,
                    is_csg_scene: true,
                    rt_ms: 8.0,
                    is_counters: &mut is_counters,
                    last_is_counts: None,
                    cur_pose: CameraPose::default(),
                    is_recording: false,
                    record_frames: 0,
                    is_recording_exv: false,
                    exv_encoded_frames: 0,
                    exv_profile: ExvProfile::Hybrid,
                    exv_routing: ExvRouting::default(),
                    time_scale: &mut time_scale,
                    flight_path_overlay_on: false,
                    label_buf: &mut label_buf,
                    on_command: &mut on_cmd,
                    on_toggle_flight_path_overlay: &mut on_ov,
                    on_export_flight_csv: &mut on_csv,
                    on_seek_pose: &mut on_seek,
                };
                ui_player_record_row(ui, &mut args);
                *row_rect_out = ui.min_rect();
            });
            out.drop_without_applying_deltas();
            emitted
        };

        let _ = run_pass(Vec::new(), &mut row_rect);
        let _ = run_pass(Vec::new(), &mut row_rect);
        let btn_y = row_rect.top() + BTN_H * 0.5;
        let mp4_pos = Pos2::new(row_rect.left() + row_rect.width() * 0.25, btn_y);
        let exv_pos = Pos2::new(row_rect.left() + row_rect.width() * 0.75, btn_y);
        for (pos, expected) in [
            (
                mp4_pos,
                FlightCommand::ToggleRecordPlaylist(PlaylistRecordFormat::Mp4),
            ),
            (
                exv_pos,
                FlightCommand::ToggleRecordPlaylist(PlaylistRecordFormat::Exv),
            ),
        ] {
            let mut cmds = run_pass(
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                &mut row_rect,
            );
            cmds.extend(run_pass(
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                &mut row_rect,
            ));
            assert_eq!(cmds, vec![expected]);
        }
    }
}
