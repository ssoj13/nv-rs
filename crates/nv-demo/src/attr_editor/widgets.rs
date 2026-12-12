//! Per-row widgets for the vendored DCC Attribute Editor (`src/attr_editor/mod.rs`).
//!
//! **What.** Renders one width-clamped attribute row (`render_attr_row`) with modified-from-default
//! indicator dot + 1-click/right-click reset, scrubby numeric label (`Ctrl` = 0.1× fine nudge),
//! right-aligned tabular numeric control (`Slider` + `DragValue`, `Vec3` R/G/B chips, `ComboBox`,
//! `Checkbox`), live animated value readout, and per-row sinusoidal animation button (`WAVE_SINE`).
//! **Why.** Keeps every row aligned to one exact column grid (`DOT_W`, `ATTR_LABEL_W`, control
//! column, `ANIM_BTN_W`) with zero horizontal overflow in narrow dock panes.
//! **Uses.** `egui`, `egui_phosphor`, `crate::demo_anim`, `crate::renderer::DemoSettings`,
//! `crate::ui`, `super`.
//! **Used by.** `super::render_attr_editor`.

use egui::{Align, Color32, Layout, RichText, Sense, Ui};
use egui_phosphor::regular as ic;

use crate::demo_anim::DemoAnimator;
use crate::renderer::DemoSettings;
use crate::ui::{
    ANIM_BTN_W, FONT_BASE, FONT_MONO, ROW_H, VAL_W, active_accent_tint, allocate_clamped_ui,
    combo_full_height, combo_popup_style,
};

use super::{AttrKind, AttrSpec, AttrValue, get_attr, is_attr_modified, reset_attr, set_attr};

const DOT_W: f32 = 10.0;
const ATTR_LABEL_W: f32 = 90.0;
const ROW_GAP: f32 = 4.0;

struct ValueCellCtx<'a> {
    spec: &'a AttrSpec,
    cur_val: AttrValue,
    live_val: AttrValue,
    oscillating: bool,
    ctrl_w: f32,
    row_h: f32,
}

/// Renders one attribute row and returns `true` when either the base value or animation toggle
/// changed this frame.
pub(super) fn render_attr_row(
    ui: &mut Ui,
    spec: &AttrSpec,
    base: &mut DemoSettings,
    live: &DemoSettings,
    defaults: &DemoSettings,
    anim: &mut DemoAnimator,
) -> bool {
    let Some(cur_val) = get_attr(base, spec.key) else {
        return false;
    };
    let live_val = get_attr(live, spec.key).unwrap_or(cur_val);
    let modified = is_attr_modified(base, defaults, spec.key);
    let armed = spec.anim_key.is_some_and(|k| anim.is_active(k));
    let oscillating = armed && anim.is_running();

    let total_w = ui.available_width().max(1.0);
    let row_h = ROW_H + 4.0;
    let mut changed = false;

    allocate_clamped_ui(
        ui,
        egui::vec2(total_w, row_h),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = ROW_GAP;

            // 1. Modified-from-default dot (click resets this attribute to default).
            let (dot_rect, dot_resp) =
                ui.allocate_exact_size(egui::vec2(DOT_W, row_h), Sense::click());
            if modified && ui.is_rect_visible(dot_rect) {
                let col = if dot_resp.hovered() {
                    Color32::from_rgb(255, 195, 92)
                } else {
                    ui.visuals().selection.stroke.color
                };
                ui.painter().circle_filled(dot_rect.center(), 2.8, col);
            }
            if modified {
                let dot_resp = dot_resp.on_hover_text("Modified from default — click to reset");
                if dot_resp.clicked() && reset_attr(base, defaults, spec.key) {
                    changed = true;
                }
            }

            // 2. Scrubby label column (drag horizontally to scrub numeric values; RMB resets).
            let label_w = ATTR_LABEL_W.min((total_w * 0.38).max(52.0));
            let scrub_sense = match spec.kind {
                AttrKind::Float { .. } | AttrKind::Uint { .. } => Sense::click_and_drag(),
                _ => Sense::click(),
            };
            let (lbl_rect, lbl_resp) =
                ui.allocate_exact_size(egui::vec2(label_w, row_h), scrub_sense);
            if ui.is_rect_visible(lbl_rect) {
                let col = if oscillating {
                    Color32::from_rgb(130, 210, 255)
                } else if modified {
                    ui.visuals().strong_text_color()
                } else {
                    ui.visuals().text_color()
                };
                let galley = ui.painter().layout(
                    spec.label.to_owned(),
                    egui::FontId::proportional(FONT_BASE),
                    col,
                    label_w,
                );
                let clipped = ui.painter().with_clip_rect(lbl_rect);
                clipped.galley(
                    egui::pos2(lbl_rect.min.x, lbl_rect.center().y - galley.size().y * 0.5),
                    galley,
                    col,
                );
            }

            if lbl_resp.dragged() {
                let dx = lbl_resp.drag_delta().x;
                let fine = ui.input(|i| i.modifiers.ctrl || i.modifiers.command);
                let mult = if fine { 0.1 } else { 1.0 };
                match (spec.kind, cur_val) {
                    (AttrKind::Float { min, max, step, .. }, AttrValue::Float(v))
                        if dx.abs() > 0.0 =>
                    {
                        let next = (v + dx * step * mult).clamp(min, max);
                        if set_attr(base, spec.key, AttrValue::Float(next)) {
                            changed = true;
                        }
                    }
                    (AttrKind::Uint { min, max, .. }, AttrValue::Uint(v)) if dx.abs() >= 1.5 => {
                        let delta = (dx * 0.25 * mult).round() as i64;
                        if delta != 0 {
                            let next =
                                (i64::from(v) + delta).clamp(i64::from(min), i64::from(max)) as u32;
                            if set_attr(base, spec.key, AttrValue::Uint(next)) {
                                changed = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
            if lbl_resp.secondary_clicked() && modified && reset_attr(base, defaults, spec.key) {
                changed = true;
            }
            let _ = lbl_resp.on_hover_ui(|ui| {
                ui.label(spec.tooltip);
                if oscillating {
                    ui.label(
                        RichText::new(format!(
                            "Animated live: {} (base: {})",
                            format_val(live_val, spec.kind),
                            format_val(cur_val, spec.kind),
                        ))
                        .monospace()
                        .small()
                        .color(Color32::from_rgb(130, 210, 255)),
                    );
                }
                if modified {
                    ui.label(
                        RichText::new("RMB: reset to default | Drag label: scrub (Ctrl = fine)")
                            .small()
                            .weak(),
                    );
                } else if matches!(spec.kind, AttrKind::Float { .. } | AttrKind::Uint { .. }) {
                    ui.label(
                        RichText::new("Drag label: scrub (Ctrl = 0.1x)")
                            .small()
                            .weak(),
                    );
                }
            });

            // 3. Control column (reserving ANIM_BTN_W on the right so every row aligns cleanly).
            let ctrl_w = (total_w - DOT_W - label_w - ANIM_BTN_W - ROW_GAP * 3.0).max(52.0);
            let cell_ctx = ValueCellCtx {
                spec,
                cur_val,
                live_val,
                oscillating,
                ctrl_w,
                row_h,
            };
            allocate_clamped_ui(
                ui,
                egui::vec2(ctrl_w, row_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    if render_value_control(ui, &cell_ctx, base) {
                        changed = true;
                    }
                },
            );

            // 4. Per-attribute sinusoidal animation toggle (`WAVE_SINE`), aligned to right edge.
            if let Some(anim_key) = spec.anim_key {
                let mut btn =
                    egui::Button::new(RichText::new(ic::WAVE_SINE).size(FONT_MONO).color(
                        if armed {
                            if ui.visuals().dark_mode {
                                Color32::from_rgb(145, 220, 255)
                            } else {
                                ui.visuals().strong_text_color()
                            }
                        } else {
                            ui.visuals().weak_text_color()
                        },
                    ))
                    .min_size(egui::vec2(ANIM_BTN_W, ROW_H + 2.0));
                if armed {
                    btn = btn
                        .fill(active_accent_tint(ui))
                        .stroke(egui::Stroke::new(1.0, ui.visuals().selection.stroke.color));
                }
                let tip = if armed {
                    format!(
                        "Animating '{}' sinusoidally (±10% * amp around base) — click to disarm",
                        spec.label
                    )
                } else {
                    format!(
                        "Animate '{}' sinusoidally around its base value (auto-starts playback)",
                        spec.label
                    )
                };
                if ui
                    .add_sized([ANIM_BTN_W, ROW_H + 2.0], btn)
                    .on_hover_text(tip)
                    .clicked()
                {
                    anim.toggle(anim_key);
                    changed = true;
                }
            } else {
                ui.allocate_exact_size(egui::vec2(ANIM_BTN_W, ROW_H), Sense::hover());
            }
        },
    );

    changed
}

fn render_value_control(ui: &mut Ui, ctx: &ValueCellCtx<'_>, base: &mut DemoSettings) -> bool {
    let mut changed = false;
    match (ctx.spec.kind, ctx.cur_val) {
        (
            AttrKind::Float {
                min,
                max,
                step,
                decimals,
                suffix,
                logarithmic,
            },
            AttrValue::Float(mut v),
        ) => {
            let val_w = VAL_W.min(ctx.ctrl_w * 0.48);
            let slider_w = (ctx.ctrl_w - val_w - 4.0).max(24.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.spacing_mut().slider_width = slider_w;

            let sl_resp = ui.add(
                egui::Slider::new(&mut v, min..=max)
                    .show_value(false)
                    .logarithmic(logarithmic)
                    .step_by(f64::from(step) * 0.1),
            );
            if ctx.oscillating
                && let AttrValue::Float(lv) = ctx.live_val
                && (max - min).abs() > 1e-9
            {
                let t = ((lv - min) / (max - min)).clamp(0.0, 1.0);
                let r = sl_resp.rect.shrink2(egui::vec2(6.0, 2.0));
                let x = egui::lerp(r.left()..=r.right(), t);
                ui.painter().line_segment(
                    [egui::pos2(x, r.top()), egui::pos2(x, r.bottom())],
                    egui::Stroke::new(2.0, Color32::from_rgb(110, 215, 255)),
                );
            }

            let mut shown = if ctx.oscillating {
                match ctx.live_val {
                    AttrValue::Float(lv) => lv,
                    _ => v,
                }
            } else {
                v
            };
            let dv_resp = ui.add_sized(
                [val_w, ctx.row_h - 2.0],
                egui::DragValue::new(&mut shown)
                    .range(min..=max)
                    .speed(step)
                    .fixed_decimals(decimals)
                    .suffix(suffix),
            );
            if sl_resp.changed() {
                changed |= set_attr(base, ctx.spec.key, AttrValue::Float(v));
            } else if dv_resp.changed() {
                changed |= set_attr(base, ctx.spec.key, AttrValue::Float(shown));
            }
        }
        (AttrKind::Uint { min, max, suffix }, AttrValue::Uint(mut v)) => {
            let val_w = VAL_W.min(ctx.ctrl_w * 0.48);
            let slider_w = (ctx.ctrl_w - val_w - 4.0).max(24.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            ui.spacing_mut().slider_width = slider_w;
            let sl_resp = ui.add(egui::Slider::new(&mut v, min..=max).show_value(false));
            let dv_resp = ui.add_sized(
                [val_w, ctx.row_h - 2.0],
                egui::DragValue::new(&mut v)
                    .range(min..=max)
                    .speed(0.25)
                    .suffix(suffix),
            );
            if sl_resp.changed() || dv_resp.changed() {
                changed |= set_attr(base, ctx.spec.key, AttrValue::Uint(v));
            }
        }
        (AttrKind::Bool, AttrValue::Bool(mut v)) => {
            if ui.checkbox(&mut v, "").changed() {
                changed |= set_attr(base, ctx.spec.key, AttrValue::Bool(v));
            }
        }
        (AttrKind::Enum { labels }, AttrValue::Enum(mut idx)) => {
            let cur_lbl = labels.get(idx as usize).copied().unwrap_or("—");
            let popup_h = combo_full_height(ui);
            egui::ComboBox::from_id_salt(("nv_attr_enum", ctx.spec.key))
                .width(ctx.ctrl_w)
                .height(popup_h)
                .selected_text(cur_lbl)
                .popup_style(combo_popup_style())
                .show_ui(ui, |ui| {
                    for (i, &lbl) in labels.iter().enumerate() {
                        if ui.selectable_value(&mut idx, i as u32, lbl).changed() {
                            changed |= set_attr(base, ctx.spec.key, AttrValue::Enum(idx));
                        }
                    }
                });
        }
        (
            AttrKind::Vec3 {
                min,
                max,
                step,
                decimals,
                suffix,
            },
            AttrValue::Vec3(mut v),
        ) => {
            let live_v = match ctx.live_val {
                AttrValue::Vec3(lv) => lv,
                _ => v,
            };
            let gap = 3.0;
            let cell_w = ((ctx.ctrl_w - gap * 2.0) / 3.0).max(28.0);
            let axis_cols = [
                Color32::from_rgb(230, 96, 96),
                Color32::from_rgb(112, 206, 118),
                Color32::from_rgb(102, 166, 245),
            ];
            let axis_tags = ["X", "Y", "Z"];
            ui.spacing_mut().item_spacing.x = gap;
            let mut any_axis = false;
            for axis in 0..3 {
                let mut shown = if ctx.oscillating {
                    live_v[axis]
                } else {
                    v[axis]
                };
                let resp = ui.add_sized(
                    [cell_w, ctx.row_h - 2.0],
                    egui::DragValue::new(&mut shown)
                        .range(min..=max)
                        .speed(step)
                        .fixed_decimals(decimals)
                        .prefix(format!("{} ", axis_tags[axis]))
                        .suffix(suffix),
                );
                if ui.is_rect_visible(resp.rect) {
                    let stripe = egui::Rect::from_min_size(
                        resp.rect.min,
                        egui::vec2(2.0, resp.rect.height()),
                    );
                    ui.painter().rect_filled(stripe, 0.0, axis_cols[axis]);
                }
                if resp.changed() {
                    v[axis] = shown;
                    any_axis = true;
                }
            }
            if any_axis {
                changed |= set_attr(base, ctx.spec.key, AttrValue::Vec3(v));
            }
        }
        _ => {}
    }
    changed
}

fn format_val(val: AttrValue, kind: AttrKind) -> String {
    match (val, kind) {
        (
            AttrValue::Float(v),
            AttrKind::Float {
                decimals, suffix, ..
            },
        ) => {
            format!("{v:.decimals$}{suffix}")
        }
        (AttrValue::Uint(v), AttrKind::Uint { suffix, .. }) => format!("{v}{suffix}"),
        (AttrValue::Bool(v), _) => if v { "on" } else { "off" }.to_owned(),
        (AttrValue::Enum(i), AttrKind::Enum { labels }) => {
            labels.get(i as usize).copied().unwrap_or("?").to_owned()
        }
        (
            AttrValue::Vec3(v),
            AttrKind::Vec3 {
                decimals, suffix, ..
            },
        ) => format!(
            "[{:.decimals$}, {:.decimals$}, {:.decimals$}]{suffix}",
            v[0], v[1], v[2]
        ),
        _ => String::new(),
    }
}
