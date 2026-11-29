//! Interactive 3D Move / Rotate / Scale gizmo host powered by `sl_viewport::gizmo`.
//!
//! - **What**: Drives the Maya-style `Q`/`W`/`E`/`R` (`Select`, `Move`, `Rotate`, `Scale`)
//!   transform manipulator in the `nv-demo` viewport for both the Hero Fractal (plus its parented
//!   orbiting satellite spheres) and any editable picked CSG scene object (`OBJECT_KEY_BIT`
//!   logical object or ungrouped instance).
//! - **Why**: Lets users position, rotate, and scale the Hero Fractal or CSG assets directly in 3D
//!   without scrubbing sliders, while keeping camera navigation (`Orbit`, `RMB+WASD` fly, all 6
//!   `NavScheme`s) and GPU picking conflict-free.
//! - **How**: Projects handles using forward DirectX `[0, 1]` RH perspective constructed from the
//!   latest rendered [`CameraFrame`] (never Reverse-Z `CameraPose::projection_matrix`, whose
//!   `ndc_z = -1` sits behind the eye in `sl_viewport::gizmo`), keeps live drag ownership on the
//!   UI thread to avoid 1-frame rubber-banding, and publishes coalesced live transforms through
//!   `AppBus::live_gizmo_xform` with discrete `RenderControl::CommitObjectTransform` on release.
//! - **Used by**: `ui.rs` (toolbar + viewport overlay + `QWER` hotkeys), `main.rs` (state + event
//!   routing), `renderer.rs` / `csg_scene_host.rs` (target resolution + authoritative `WorldScene`
//!   transform updates).

use egui::Rect;
use glam::{EulerRot, Mat3, Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};
use sl_viewport::gizmo::{
    Gizmo, GizmoConfig, GizmoFeatures, GizmoOrientation, GizmoResult, GizmoResultKind, GizmoSpace,
    GizmoTool, Transform as GizmoTransform,
};

use crate::renderer::{CameraFrame, CameraProjection, DemoSettings};

/// Classic stage key returned by `raytracer.cu` (`0xFFFF_FF00 | kind`) for the Hero Fractal.
pub const CLASSIC_FRACTAL_KEY: u32 = 0xFFFF_FF01;

/// Classic stage key returned by `raytracer.cu` for orbiting glass satellite spheres.
pub const CLASSIC_SATELLITE_KEY: u32 = 0xFFFF_FF02;

/// Classic stage key returned by `raytracer.cu` for the reflective showcase floor.
pub const CLASSIC_FLOOR_KEY: u32 = 0xFFFF_FF00;

/// Classic stage key returned by `raytracer.cu` for the emissive neon accent ring.
pub const CLASSIC_NEON_KEY: u32 = 0xFFFF_FF03;

/// Classic stage key returned by `raytracer.cu` for the OMM filigree halo.
pub const CLASSIC_OMM_KEY: u32 = 0xFFFF_FF04;

/// Returns `true` when `key` refers to either the Hero Fractal or one of its orbiting glass
/// satellite spheres (both share the Hero Fractal TRS matrix).
#[inline]
pub const fn is_classic_fractal_key(key: u32) -> bool {
    key == CLASSIC_FRACTAL_KEY || key == CLASSIC_SATELLITE_KEY
}

/// Active Maya-style viewport manipulation tool (`Q` / `W` / `E` / `R`).
///
/// Stored on UI / toolbar state (not [`DemoSettings`]) so switching tools never triggers a
/// `RenderStateSnapshot` diff or resets path-tracing accumulation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ViewportTool {
    /// `Q` — pure selection / GPU picking; no 3D transform gizmo is drawn.
    #[default]
    Select,
    /// `W` — 3D translation gizmo (`GizmoTool::Move`).
    Move,
    /// `E` — 3D rotation gizmo (`GizmoTool::Rotate`).
    Rotate,
    /// `R` — 3D scale gizmo (`GizmoTool::Scale`).
    Scale,
}

impl ViewportTool {
    /// All four tools in Maya `Q`/`W`/`E`/`R` toolbar order.
    pub const ALL: [Self; 4] = [Self::Select, Self::Move, Self::Rotate, Self::Scale];

    /// Corresponding `sl_viewport::gizmo::GizmoTool` (`None` for [`Self::Select`]).
    #[inline]
    pub const fn gizmo_tool(self) -> Option<GizmoTool> {
        match self {
            Self::Select => None,
            Self::Move => Some(GizmoTool::Move),
            Self::Rotate => Some(GizmoTool::Rotate),
            Self::Scale => Some(GizmoTool::Scale),
        }
    }

    /// Human-readable toolbar tooltip.
    #[inline]
    pub const fn tooltip(self) -> &'static str {
        match self {
            Self::Select => "Select (Q): click objects in the viewport; hides the transform gizmo",
            Self::Move => "Move (W): 3D translation gizmo (Ctrl slow, Shift snap, Esc/RMB cancel)",
            Self::Rotate => "Rotate (E): 3D rotation gizmo (Ctrl slow, Shift snap, Esc/RMB cancel)",
            Self::Scale => "Scale (R): 3D scale gizmo (Ctrl slow, Shift snap, Esc/RMB cancel)",
        }
    }
}

/// Coordinate space of the 3D transform gizmo axes (`Local` = Object, `Global` = World).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GizmoSpaceMode {
    /// Object / local axes (Maya default).
    #[default]
    Local,
    /// World axes.
    Global,
}

impl GizmoSpaceMode {
    /// Converts to `sl_viewport::gizmo::GizmoOrientation`.
    #[inline]
    pub const fn orientation(self) -> GizmoOrientation {
        match self {
            Self::Local => GizmoOrientation::Local,
            Self::Global => GizmoOrientation::Global,
        }
    }

    /// Toggles between [`Self::Local`] and [`Self::Global`].
    #[inline]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Local => Self::Global,
            Self::Global => Self::Local,
        }
    }

    /// Compact toolbar tooltip.
    #[inline]
    pub const fn tooltip(self) -> &'static str {
        match self {
            Self::Local => "Gizmo Space: Local (Object axes) — click for World",
            Self::Global => "Gizmo Space: World (Global axes) — click for Local",
        }
    }
}

/// Whether a picked scene target can be transformed interactively by the 3D gizmo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transformability {
    /// Target accepts interactive Move / Rotate / Scale edits.
    Editable,
    /// Target is read-only (e.g. GPU-simulated traffic/crowd or infinite ground plane).
    ReadOnly(&'static str),
}

/// Authoritative snapshot of the active viewport selection target for the 3D gizmo,
/// carried inside [`crate::pick::SelectionInfo`] on `RenderEvent::SelectionChanged`.
#[derive(Clone, Debug, PartialEq)]
pub struct GizmoTargetSnapshot {
    /// Active selection key (`OBJECT_KEY_BIT | oid`, ungrouped `user_id`, or `CLASSIC_*_KEY`).
    pub key: u32,
    /// Human-readable display label for status / readout.
    pub label: String,
    /// `true` when this target drives `DemoSettings` Hero Fractal (+ satellite spheres) TRS.
    pub is_classic_fractal: bool,
    /// Whether the gizmo may edit this target or must display a read-only reason.
    pub transformability: Transformability,
    /// Authoritative world-space pivot translation (meters).
    pub translate: [f32; 3],
    /// Authoritative world-space pivot orientation quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// Authoritative world-space pivot scale `[sx, sy, sz]`.
    pub scale: [f32; 3],
    /// Last committed CSG edit generation echoed back by the render thread.
    pub edit_gen: u64,
}

impl GizmoTargetSnapshot {
    /// Converts the snapshot's TRS fields to a `sl_viewport::gizmo::Transform`.
    #[inline]
    pub fn to_gizmo_transform(&self) -> GizmoTransform {
        let q = Quat::from_array(self.rotation);
        GizmoTransform {
            translation: Vec3::from_array(self.translate),
            rotation: if q.is_finite() && q.length_squared() > 1e-8 {
                q.normalize()
            } else {
                Quat::IDENTITY
            },
            scale: Vec3::from_array(self.scale),
        }
    }
}

/// Lock-free coalesced live CSG object transform published at 60 Hz during `EditPhase::Live`
/// via `AppBus::live_gizmo_xform`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveGizmoXform {
    /// Monotonic edit generation assigned by the UI thread.
    pub edit_gen: u64,
    /// Selection key of the CSG target being dragged.
    pub key: u32,
    /// Desired world-space pivot 3x4 row-major affine matrix.
    pub target_mat: [f32; 12],
}

/// Builds the right-handed world->view and **forward** DirectX `[0, 1]` perspective matrices
/// expected by `sl_viewport::gizmo::GizmoConfig` from the exact [`CameraFrame`] rendered by OptiX.
///
/// Why not `CameraPose::projection_matrix()`: `camera-rs` uses Reverse-Z (`zfar, znear`), whereas
/// `sl_viewport::gizmo` unprojects `ndc_z = -1.0` as the near ray origin and `+1.0` as far. Under
/// Reverse-Z, `ndc_z = -1.0` produces `w < 0` behind the camera and breaks handle ray picking.
pub fn gizmo_camera_matrices(
    cam: &CameraFrame,
    znear: f32,
    zfar: f32,
    render_w: u32,
    render_h: u32,
) -> (Mat4, Mat4) {
    let aspect = (render_w.max(1) as f32 / render_h.max(1) as f32).max(1e-4);
    let tan_half = if cam.tan_half_fov.is_finite() {
        cam.tan_half_fov.clamp(0.05, 10.0)
    } else {
        0.577_35
    };
    let fov_y = (2.0 * tan_half.atan()).clamp(0.15, 2.7);
    let eye = Vec3::from_array(cam.eye);
    let fwd = Vec3::from_array(cam.fwd).normalize_or(Vec3::NEG_Z);
    let up = Vec3::from_array(cam.up).normalize_or(Vec3::Y);
    let view = glam::camera::rh::view::look_to_mat4(eye, fwd, up);
    let near = if znear.is_finite() { znear.max(0.01) } else { 0.05 };
    let far = if zfar.is_finite() {
        zfar.max(near + 100.0)
    } else {
        near + 5000.0
    };
    let proj = glam::camera::rh::proj::directx::perspective(fov_y, aspect, near, far);
    (view, proj)
}

/// Decomposes a row-major 3x4 affine matrix (`[m00, m01, m02, tx, ...]`) into a gizmo
/// [`GizmoTransform`] (`translation`, orthonormal `rotation` quaternion, signed `scale`).
pub fn mat3x4_to_gizmo_trs(m: [f32; 12]) -> GizmoTransform {
    let tx = Vec3::new(m[3], m[7], m[11]);
    let c0 = Vec3::new(m[0], m[4], m[8]);
    let c1 = Vec3::new(m[1], m[5], m[9]);
    let c2 = Vec3::new(m[2], m[6], m[10]);

    let mut sx = c0.length();
    let mut sy = c1.length();
    let mut sz = c2.length();
    if !sx.is_finite() || sx < 1e-6 {
        sx = 1.0;
    }
    if !sy.is_finite() || sy < 1e-6 {
        sy = 1.0;
    }
    if !sz.is_finite() || sz < 1e-6 {
        sz = 1.0;
    }

    let mut r0 = c0 / sx;
    let mut r1 = c1 / sy;
    let r2 = c2 / sz;
    if Mat3::from_cols(r0, r1, r2).determinant() < 0.0 {
        sz = -sz;
    }
    // Re-orthonormalize via Gram-Schmidt so minor numerical shear never corrupts Quat extraction.
    r0 = r0.normalize_or(Vec3::X);
    r1 = (r1 - r0 * r1.dot(r0)).normalize_or(Vec3::Y);
    let r2 = r0.cross(r1).normalize_or(Vec3::Z);
    let q = Quat::from_mat3(&Mat3::from_cols(r0, r1, r2)).normalize();

    GizmoTransform {
        translation: if tx.is_finite() { tx } else { Vec3::ZERO },
        rotation: if q.is_finite() { q } else { Quat::IDENTITY },
        scale: Vec3::new(sx, sy, sz),
    }
}

/// Packs a [`GizmoTransform`] back into a row-major 3x4 affine matrix (`T * R * S`).
pub fn gizmo_trs_to_mat3x4(t: GizmoTransform) -> [f32; 12] {
    let q = if t.rotation.is_finite() && t.rotation.length_squared() > 1e-8 {
        t.rotation.normalize()
    } else {
        Quat::IDENTITY
    };
    let s = Vec3::new(
        if t.scale.x.is_finite() && t.scale.x.abs() >= 1e-4 {
            t.scale.x.clamp(-100.0, 100.0)
        } else {
            1.0
        },
        if t.scale.y.is_finite() && t.scale.y.abs() >= 1e-4 {
            t.scale.y.clamp(-100.0, 100.0)
        } else {
            1.0
        },
        if t.scale.z.is_finite() && t.scale.z.abs() >= 1e-4 {
            t.scale.z.clamp(-100.0, 100.0)
        } else {
            1.0
        },
    );
    let lin = Mat3::from_quat(q) * Mat3::from_diagonal(s);
    let tr = if t.translation.is_finite() {
        t.translation
    } else {
        Vec3::ZERO
    };
    [
        lin.x_axis.x,
        lin.y_axis.x,
        lin.z_axis.x,
        tr.x,
        lin.x_axis.y,
        lin.y_axis.y,
        lin.z_axis.y,
        tr.y,
        lin.x_axis.z,
        lin.y_axis.z,
        lin.z_axis.z,
        tr.z,
    ]
}

/// Converts Hero Fractal TRS (`T * R_z * R_y * R_x * S`, plus live `auto_rotate` spin degrees)
/// into a [`GizmoTransform`].
#[inline]
pub fn fractal_trs_to_gizmo(
    translate: [f32; 3],
    rot_deg: [f32; 3],
    spin_deg: f32,
    scale: f32,
) -> GizmoTransform {
    let q = Quat::from_euler(
        EulerRot::ZYX,
        rot_deg[2].to_radians(),
        (rot_deg[1] + spin_deg).to_radians(),
        rot_deg[0].to_radians(),
    );
    let s = if scale.is_finite() {
        scale.clamp(0.05, 50.0)
    } else {
        1.0
    };
    GizmoTransform {
        translation: Vec3::from_array(translate),
        rotation: q,
        scale: Vec3::splat(s),
    }
}

/// Wraps `candidate_deg` to the closest equivalent angle near `prev_deg` so Euler sliders never
/// jump across +/-180 deg discontinuities while rotating interactively.
#[inline]
fn unwrap_angle_deg(prev_deg: f32, candidate_deg: f32) -> f32 {
    let delta = ((candidate_deg - prev_deg + 180.0).rem_euclid(360.0)) - 180.0;
    prev_deg + delta
}

/// Extracts a single uniform scale multiplier from a gizmo `Scale` handle's per-axis `factor`.
///
/// Why: Hero Fractal supports uniform `obj_scale: f32`. If the user drags a single axis handle
/// (`factor = (k, 1, 1)`), taking `cbrt(k)` would feel 3× sluggish; instead single-axis drags
/// apply `k` directly, plane drags apply `sqrt(a*b)`, and center-handle drags apply `cbrt(x*y*z)`.
#[inline]
pub fn extract_uniform_scale_factor(factor: Vec3) -> f32 {
    let fx = if factor.x.is_finite() { factor.x.abs() } else { 1.0 };
    let fy = if factor.y.is_finite() { factor.y.abs() } else { 1.0 };
    let fz = if factor.z.is_finite() { factor.z.abs() } else { 1.0 };
    let cx = (fx - 1.0).abs() > 1e-4;
    let cy = (fy - 1.0).abs() > 1e-4;
    let cz = (fz - 1.0).abs() > 1e-4;
    match (cx, cy, cz) {
        (true, false, false) => fx,
        (false, true, false) => fy,
        (false, false, true) => fz,
        (true, true, false) => (fx * fy).sqrt(),
        (true, false, true) => (fx * fz).sqrt(),
        (false, true, true) => (fy * fz).sqrt(),
        (true, true, true) => (fx * fy * fz).cbrt(),
        (false, false, false) => 1.0,
    }
}

/// Writes a [`GizmoResult`] + resulting [`GizmoTransform`] back onto Hero Fractal fields in
/// [`DemoSettings`], preserving smooth Euler continuity and uniform `obj_scale` clamping.
pub fn apply_gizmo_to_fractal_trs(
    settings: &mut DemoSettings,
    result: GizmoResult,
    new_t: GizmoTransform,
    drag_start_scale: f32,
    drag_spin_deg: f32,
) {
    if result.edit.cancelled {
        // On cancel `sl_viewport::gizmo` returns the exact drag-start transform.
        settings.fractal_translate = [
            new_t.translation.x.clamp(-500.0, 500.0),
            new_t.translation.y.clamp(-500.0, 500.0),
            new_t.translation.z.clamp(-500.0, 500.0),
        ];
        let (rz, ry, rx) = new_t.rotation.to_euler(EulerRot::ZYX);
        settings.rot_x = unwrap_angle_deg(settings.rot_x, rx.to_degrees());
        settings.rot_y = unwrap_angle_deg(settings.rot_y, ry.to_degrees() - drag_spin_deg);
        settings.rot_z = unwrap_angle_deg(settings.rot_z, rz.to_degrees());
        settings.obj_scale = drag_start_scale.clamp(0.05, 50.0);
        return;
    }

    match result.kind {
        GizmoResultKind::Translate { .. } => {
            settings.fractal_translate = [
                new_t.translation.x.clamp(-500.0, 500.0),
                new_t.translation.y.clamp(-500.0, 500.0),
                new_t.translation.z.clamp(-500.0, 500.0),
            ];
        }
        GizmoResultKind::Rotate { .. } => {
            let (rz, ry, rx) = new_t.rotation.to_euler(EulerRot::ZYX);
            settings.rot_x = unwrap_angle_deg(settings.rot_x, rx.to_degrees());
            settings.rot_y = unwrap_angle_deg(settings.rot_y, ry.to_degrees() - drag_spin_deg);
            settings.rot_z = unwrap_angle_deg(settings.rot_z, rz.to_degrees());
        }
        GizmoResultKind::Scale { factor } => {
            let k = extract_uniform_scale_factor(factor);
            settings.obj_scale = (drag_start_scale * k).clamp(0.05, 50.0);
        }
        _ => {}
    }
}

/// Predicate guarding Maya `Q`/`W`/`E`/`R` tool switching so hotkeys never collide with `WASD`
/// camera flight (`RMB` hold-fly or persistent Fly mode), text inputs, modifiers, or active drags.
#[inline]
pub const fn should_handle_tool_hotkeys(
    kb_free: bool,
    viewport_focused: bool,
    mods_clear: bool,
    flying_now: bool,
    gizmo_dragging: bool,
) -> bool {
    kb_free && viewport_focused && mods_clear && !flying_now && !gizmo_dragging
}

/// Resolved editable target for the toolbar Reset button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditableTarget {
    /// Hero Fractal (+ parented satellite spheres) driven by `DemoSettings`.
    HeroFractal,
    /// Authoritative CSG scene logical object or ungrouped instance key.
    CsgObject(u32),
}

/// Action emitted by [`ViewportGizmoHost::interact`] on the UI thread for the current frame.
#[derive(Clone, Debug, PartialEq)]
pub enum GizmoAction {
    /// No CSG transform bus message needed (either idle or Hero Fractal edited directly in settings).
    None,
    /// Coalesced live CSG drag update (`EditPhase::Live`).
    LiveCsg(LiveGizmoXform),
    /// Discrete CSG drag completion or cancel (`EditPhase::Done`).
    CommitCsg {
        edit_gen: u64,
        key: u32,
        cancelled: bool,
        target_mat: [f32; 12],
    },
}

/// Per-frame outcome returned by [`ViewportGizmoHost::interact`] to gate picking & camera orbit.
#[derive(Clone, Debug, PartialEq)]
pub struct GizmoFrameOutcome {
    /// True while a handle is hovered, actively dragged, or just finished/cancelled this frame
    /// (suppresses background pick clicks and camera orbit/RMB-fly on the same frame).
    pub blocking_pointer: bool,
    /// True while a gesture is actively running (`EditPhase::Live`).
    pub actively_dragging: bool,
    /// Optional CSG transform action to publish via `AppBus`.
    pub action: GizmoAction,
}

/// UI-thread owner of the persistent `sl_viewport::gizmo::Gizmo` and drag state.
#[derive(Debug)]
pub struct ViewportGizmoHost {
    gizmo: Gizmo,
    /// Active Maya tool (`Q` Select, `W` Move, `E` Rotate, `R` Scale).
    pub tool: ViewportTool,
    /// Gizmo axis coordinate space (`Local` / `Global`).
    pub space: GizmoSpaceMode,
    /// Latest selection target snapshot from `RenderEvent::SelectionChanged`.
    active_target: Option<GizmoTargetSnapshot>,
    /// UI-owned transform while actively dragging a CSG object (prevents 1-frame rubber-banding).
    local_live_pose: Option<GizmoTransform>,
    /// Key of the CSG object currently being dragged.
    drag_csg_key: Option<u32>,
    /// Captured `settings.obj_scale` at the start of a Hero Fractal drag.
    drag_start_scale: f32,
    /// Captured `fractal_spin_deg` at the start of a Hero Fractal drag.
    drag_spin_deg: f32,
    /// True while actively dragging the Hero Fractal (pauses `auto_rotate` on render thread).
    dragging_fractal: bool,
    /// Monotonic edit generation for CSG transform handshakes.
    next_edit_gen: u64,
    /// Highest committed edit generation whose echo from the render thread we are waiting for.
    committed_edit_gen: u64,
    /// 1-frame latch after drag release/cancel so RMB-cancel never triggers RMB-fly or pick click.
    just_ended: bool,
    /// Latest live `auto_rotate` spin angle in degrees reported by `FrameReady`.
    pub last_fractal_spin_deg: f32,
}

impl Default for ViewportGizmoHost {
    fn default() -> Self {
        Self {
            gizmo: Gizmo::new(GizmoConfig {
                space: GizmoSpace::ThreeD,
                tool: GizmoTool::Move,
                features: GizmoFeatures::default(),
                orientation: GizmoOrientation::Local,
                id_salt: egui::Id::new("nv_demo_vp_gizmo"),
                ..Default::default()
            }),
            tool: ViewportTool::Select,
            space: GizmoSpaceMode::Local,
            active_target: None,
            local_live_pose: None,
            drag_csg_key: None,
            drag_start_scale: 1.0,
            drag_spin_deg: 0.0,
            dragging_fractal: false,
            next_edit_gen: 1,
            committed_edit_gen: 0,
            just_ended: false,
            last_fractal_spin_deg: 0.0,
        }
    }
}

impl ViewportGizmoHost {
    /// Returns the currently tracked selection target snapshot, if any.
    #[inline]
    pub fn active_target(&self) -> Option<&GizmoTargetSnapshot> {
        self.active_target.as_ref()
    }

    /// True while dragging the Hero Fractal so the render thread pauses `auto_rotate` spin.
    #[inline]
    pub const fn pause_fractal_spin(&self) -> bool {
        self.dragging_fractal
    }

    /// True while any gizmo drag is actively in progress.
    #[inline]
    pub const fn is_dragging(&self) -> bool {
        self.dragging_fractal || self.drag_csg_key.is_some()
    }

    /// Ingests an updated selection target from `RenderEvent::SelectionChanged`.
    ///
    /// Ignores stale echoes while a CSG drag is running or when `edit_gen < committed_edit_gen`
    /// so the manipulator never snaps back mid-drag.
    pub fn on_selection_changed(&mut self, target: Option<GizmoTargetSnapshot>) {
        match target {
            None => {
                self.active_target = None;
                self.local_live_pose = None;
                self.drag_csg_key = None;
                self.dragging_fractal = false;
            }
            Some(snap) => {
                let same_dragged_csg = self.drag_csg_key == Some(snap.key);
                if same_dragged_csg || snap.edit_gen < self.committed_edit_gen {
                    return;
                }
                if self.active_target.as_ref().map(|t| t.key) != Some(snap.key) {
                    self.local_live_pose = None;
                    self.drag_csg_key = None;
                    self.dragging_fractal = false;
                }
                let mut merged = snap;
                if merged.label.starts_with("Object #0x")
                    && let Some(prev) = self.active_target.as_ref()
                    && prev.key == merged.key
                    && !prev.label.starts_with("Object #0x")
                {
                    merged.label = prev.label.clone();
                }
                self.active_target = Some(merged);
            }
        }
    }

    /// Clears transient drag state on scene switch.
    pub fn clear_on_scene_switch(&mut self) {
        self.active_target = None;
        self.local_live_pose = None;
        self.drag_csg_key = None;
        self.dragging_fractal = false;
        self.just_ended = false;
        self.gizmo.clear_hover();
    }

    /// Resolves which editable target (Hero Fractal or CSG object key) is currently targeted by
    /// the 3D gizmo, if any, for the toolbar Reset button and read-only status hints.
    pub fn editable_target_key(&self, settings: &DemoSettings) -> Option<EditableTarget> {
        let show_classic = settings.csg_mode == 0 || settings.csg_show_fractal;
        match &self.active_target {
            Some(t) if t.is_classic_fractal => show_classic.then_some(EditableTarget::HeroFractal),
            Some(t) => match t.transformability {
                Transformability::Editable => Some(EditableTarget::CsgObject(t.key)),
                Transformability::ReadOnly(_) => None,
            },
            None => (settings.csg_mode == 0 && show_classic).then_some(EditableTarget::HeroFractal),
        }
    }

    /// Returns a human-readable reason if the currently selected target is read-only.
    pub fn read_only_reason(&self) -> Option<&'static str> {
        match self.active_target.as_ref()?.transformability {
            Transformability::Editable => None,
            Transformability::ReadOnly(reason) => Some(reason),
        }
    }

    /// Updates and paints the 3D transform gizmo over `img_rect`, returning pointer-gating flags
    /// and any CSG transform bus action for this frame.
    ///
    /// When `suppress_interaction` is `true` (e.g. camera orbit/fly is active or the user holds
    /// `Alt`/`RMB`/`MMB`/Houdini `Space` without an active gizmo drag), the gizmo yields pointer
    /// ownership immediately so all 6 `NavScheme`s stay 100% conflict-free.
    #[expect(
        clippy::too_many_arguments,
        reason = "viewport gizmo needs camera frame, lens bounds, img rect, and active settings"
    )]
    pub fn interact(
        &mut self,
        ui: &mut egui::Ui,
        img_rect: Rect,
        render_w: u32,
        render_h: u32,
        cam: &CameraFrame,
        znear: f32,
        zfar: f32,
        settings: &mut DemoSettings,
        possess_active: bool,
        split_dragging: bool,
        suppress_interaction: bool,
    ) -> GizmoFrameOutcome {
        let prev_just_ended = self.just_ended;
        self.just_ended = false;

        // Resolve active gizmo tool & display eligibility.
        let Some(gizmo_tool) = self.tool.gizmo_tool() else {
            self.gizmo.clear_hover();
            self.dragging_fractal = false;
            self.drag_csg_key = None;
            self.local_live_pose = None;
            return GizmoFrameOutcome {
                blocking_pointer: prev_just_ended,
                actively_dragging: false,
                action: GizmoAction::None,
            };
        };

        if settings.camera_projection != CameraProjection::Pinhole
            || possess_active
            || split_dragging
            || (suppress_interaction && !self.is_dragging())
            || img_rect.width() <= 2.0
            || img_rect.height() <= 2.0
        {
            self.gizmo.clear_hover();
            self.dragging_fractal = false;
            self.drag_csg_key = None;
            self.local_live_pose = None;
            return GizmoFrameOutcome {
                blocking_pointer: prev_just_ended,
                actively_dragging: false,
                action: GizmoAction::None,
            };
        }

        // Determine target: either explicitly selected object, or (in Classic mode with fractal
        // visible and nothing else selected) automatically target the Hero Fractal for instant
        // W/E/R manipulation right after opening Classic showcase!
        let show_classic = settings.csg_mode == 0 || settings.csg_show_fractal;
        let is_fractal_target = match &self.active_target {
            Some(t) if t.is_classic_fractal => show_classic,
            Some(t) => {
                if t.transformability != Transformability::Editable {
                    self.gizmo.clear_hover();
                    return GizmoFrameOutcome {
                        blocking_pointer: prev_just_ended,
                        actively_dragging: false,
                        action: GizmoAction::None,
                    };
                }
                false
            }
            None => settings.csg_mode == 0 && show_classic,
        };

        if !is_fractal_target && self.active_target.is_none() {
            self.gizmo.clear_hover();
            return GizmoFrameOutcome {
                blocking_pointer: prev_just_ended,
                actively_dragging: false,
                action: GizmoAction::None,
            };
        }

        let (view, projection) = gizmo_camera_matrices(cam, znear, zfar, render_w, render_h);
        self.gizmo.update_config(GizmoConfig {
            view,
            projection,
            viewport: img_rect,
            space: GizmoSpace::ThreeD,
            tool: gizmo_tool,
            features: GizmoFeatures::default(),
            orientation: self.space.orientation(),
            mmb_translate: false,
            id_salt: egui::Id::new("nv_demo_vp_gizmo"),
            ..Default::default()
        });

        let current_t = if is_fractal_target {
            let spin = if self.dragging_fractal {
                self.drag_spin_deg
            } else {
                self.last_fractal_spin_deg
            };
            fractal_trs_to_gizmo(
                settings.fractal_translate,
                [settings.rot_x, settings.rot_y, settings.rot_z],
                spin,
                settings.obj_scale,
            )
        } else if let Some(live) = self.local_live_pose {
            live
        } else if let Some(t) = &self.active_target {
            t.to_gizmo_transform()
        } else {
            self.gizmo.clear_hover();
            return GizmoFrameOutcome {
                blocking_pointer: prev_just_ended,
                actively_dragging: false,
                action: GizmoAction::None,
            };
        };

        let mut action = GizmoAction::None;

        if let Some((result, transforms)) = self.gizmo.interact(ui, &[current_t])
            && let Some(&new_t) = transforms.first()
        {
            if is_fractal_target {
                if !self.dragging_fractal {
                    self.drag_start_scale = settings.obj_scale.clamp(0.05, 50.0);
                    self.drag_spin_deg = self.last_fractal_spin_deg;
                }
                apply_gizmo_to_fractal_trs(
                    settings,
                    result,
                    new_t,
                    self.drag_start_scale,
                    self.drag_spin_deg,
                );
                let is_done = result.edit.phase == sl_config::edit::EditPhase::Done;
                if is_done {
                    self.dragging_fractal = false;
                    self.just_ended = true;
                } else {
                    self.dragging_fractal = true;
                }
            } else if let Some(target_snap) = self.active_target.as_mut() {
                let key = target_snap.key;
                let mat = gizmo_trs_to_mat3x4(new_t);
                let edit_gen = self.next_edit_gen;
                self.next_edit_gen = self.next_edit_gen.saturating_add(1);
                if result.edit.phase == sl_config::edit::EditPhase::Done {
                    self.drag_csg_key = None;
                    self.just_ended = true;
                    self.committed_edit_gen = edit_gen;
                    self.local_live_pose = None;
                    // Optimistically keep snapshot aligned with committed/cancelled pose.
                    target_snap.translate = new_t.translation.to_array();
                    target_snap.rotation = new_t.rotation.normalize().to_array();
                    target_snap.scale = new_t.scale.to_array();
                    target_snap.edit_gen = edit_gen;
                    action = GizmoAction::CommitCsg {
                        edit_gen,
                        key,
                        cancelled: result.edit.cancelled,
                        target_mat: mat,
                    };
                } else {
                    self.drag_csg_key = Some(key);
                    self.local_live_pose = Some(new_t);
                    action = GizmoAction::LiveCsg(LiveGizmoXform {
                        edit_gen,
                        key,
                        target_mat: mat,
                    });
                }
            }
        } else {
            // Ensure drag flags cannot remain stuck if a pointer release bypassed gizmo `Done`.
            if !ui.input(|i| i.pointer.primary_down()) {
                if self.dragging_fractal || self.drag_csg_key.is_some() {
                    self.just_ended = true;
                }
                self.dragging_fractal = false;
                self.drag_csg_key = None;
            }
        }

        let actively_dragging = self.is_dragging();
        let blocking_pointer =
            self.gizmo.is_hovered() || actively_dragging || self.just_ended || prev_just_ended;

        GizmoFrameOutcome {
            blocking_pointer,
            actively_dragging,
            action,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::renderer::fractal_instance_transform;

    #[test]
    fn forward_projection_places_ndc_minus_one_in_front_of_camera() {
        let cam = CameraFrame {
            eye: [2.0, 3.0, 8.0],
            fwd: [0.0, 0.0, -1.0],
            right: [1.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            tan_half_fov: (45.0_f32.to_radians() * 0.5).tan(),
        };
        let (view, proj) = gizmo_camera_matrices(&cam, 0.05, 5000.0, 1920, 1080);
        let inv_vp = (proj * view).inverse();
        let near_h = inv_vp * glam::Vec4::new(0.0, 0.0, -1.0, 1.0);
        let far_h = inv_vp * glam::Vec4::new(0.0, 0.0, 1.0, 1.0);
        assert!(near_h.w > 0.0, "ndc_z = -1 must lie in front of camera (forward DirectX)");
        assert!(far_h.w > 0.0, "ndc_z = +1 must lie in front of camera");
        let ray_dir = (far_h.truncate() / far_h.w - near_h.truncate() / near_h.w).normalize();
        assert!(
            ray_dir.dot(Vec3::from_array(cam.fwd)) > 0.999,
            "center ray must match camera forward: {ray_dir:?}"
        );
    }

    #[test]
    fn fractal_euler_zyx_roundtrip_and_uniform_scale_extraction() {
        let tr = [4.25_f32, -1.5, 12.0];
        let rot = [25.0_f32, -40.0, 65.0];
        let spin = 18.5_f32;
        let sc = 2.25_f32;
        let gt = fractal_trs_to_gizmo(tr, rot, spin, sc);
        let got_mat = gizmo_trs_to_mat3x4(gt);
        let expect_mat = fractal_instance_transform(tr, [rot[0], rot[1] + spin, rot[2]], sc);
        for (a, b) in got_mat.iter().zip(expect_mat.iter()) {
            assert!((a - b).abs() < 1e-4, "mismatch {got_mat:?} vs {expect_mat:?}");
        }

        // Single-axis scale handle applies factor directly (no sluggish cbrt); center handle uses cbrt.
        assert!((extract_uniform_scale_factor(Vec3::new(2.0, 1.0, 1.0)) - 2.0).abs() < 1e-5);
        assert!((extract_uniform_scale_factor(Vec3::new(1.0, 0.5, 1.0)) - 0.5).abs() < 1e-5);
        assert!((extract_uniform_scale_factor(Vec3::splat(3.0)) - 3.0).abs() < 1e-5);
        assert!((extract_uniform_scale_factor(Vec3::new(4.0, 4.0, 1.0)) - 4.0).abs() < 1e-5);

        // Angle unwrap stays continuous across +/-180 deg.
        assert!((unwrap_angle_deg(175.0, -175.0) - 185.0).abs() < 1e-4);
        assert!((unwrap_angle_deg(-175.0, 175.0) - (-185.0)).abs() < 1e-4);
    }

    #[test]
    fn mat3x4_gizmo_trs_roundtrip_preserves_trs() {
        let src = GizmoTransform {
            translation: Vec3::new(-12.5, 4.75, 33.0),
            rotation: Quat::from_euler(EulerRot::YXZ, 0.7, -0.35, 0.5).normalize(),
            scale: Vec3::new(1.5, 2.0, 0.75),
        };
        let mat = gizmo_trs_to_mat3x4(src);
        let back = mat3x4_to_gizmo_trs(mat);
        let mat2 = gizmo_trs_to_mat3x4(back);
        for (a, b) in mat.iter().zip(mat2.iter()) {
            assert!((a - b).abs() < 1e-4, "roundtrip mismatch {mat:?} vs {mat2:?}");
        }
    }

    #[test]
    fn qwer_hotkeys_blocked_during_flight_text_modifiers_or_drag() {
        assert!(should_handle_tool_hotkeys(true, true, true, false, false));
        assert!(!should_handle_tool_hotkeys(false, true, true, false, false));
        assert!(!should_handle_tool_hotkeys(true, false, true, false, false));
        assert!(!should_handle_tool_hotkeys(true, true, false, false, false));
        assert!(!should_handle_tool_hotkeys(true, true, true, true, false));
        assert!(!should_handle_tool_hotkeys(true, true, true, false, true));
    }
}
