//! Generic overlay line renderer for nv-demo: one device-resident primitive list, one GPU
//! antialiased raster pass, one shared filter, many providers.
//!
//! - **What**: overlays (wireframe contours, object axes with the selection's bounds, articulated
//!   actor skeletons, active flight track paths, vehicle ADAS corridors, pedestrian safety zones,
//!   and 3D camera frustums) are line segments and point markers with a
//!   constant screen-space width, colour, dash pattern and depth mode, drawn over the finished
//!   frame. Every frame the segment list is rebuilt on the device; nothing is read back.
//! - **Why**: one renderer and one filter instead of one-off drawing code per feature, and no
//!   per-frame host copies of scene data (operator rule: overlays run GPU-first and must not slow
//!   the frame).
//! - **How**:
//!   ```text
//!   providers ── emit(&OverlayCtx, &mut OverlayList) ──> OverlayList (host, reused)
//!      | CPU primitives (small sets: rail, gizmos)        | GPU sources (contours, ...)
//!      v flatten(): project + filter -> records             v device kernels append records
//!   one async upload (pinned staging) ──> ovl_segs[0..n_cpu] ── atomic counter ──> ovl_segs[n_cpu..]
//!                                         ovl_splat (one block per segment: analytic AA,
//!                                         dash, optional depth test vs. primary depth)
//!                                         -> ovl_cov (per pixel: max coverage | style)
//!                                         ovl_composite (linear-light blend into the tonemapped
//!                                         RGBA8 and scRGB outputs, so captures include it)
//!   ```
//!   Kernels live in `shaders/tonemap.cu` (overlay section); the host side of the pass is
//!   `renderer::run_overlay`. Device buffers are allocated once and grown on demand.
//! - **Filter**: [`OverlayFilter`] (persisted in `DemoSettings::overlay`, icon toggles in the
//!   viewport toolbar): master switch, kinds, scope (all / selected object / within a radius of
//!   the camera), screen-size cull, and whether captures include the overlay.
//! - **Projections**: world-space CPU primitives are projected with the pinhole camera; with
//!   another lens they are not drawn and [`OverlayList::status`] says so (no silently wrong
//!   lines). Screen-space primitives and GPU sources work with every lens.
//! - **Selection** (`crate::pick`): the primary launch writes a 32 B pick record for a clicked
//!   pixel; the resulting selection keys (P42 `inst_obj_keys` via [`crate::pick::csg_selection_key`],
//!   tagging grouped logical `object_id`s with [`crate::pick::OBJECT_KEY_BIT`] and leaving
//!   ungrouped instances in the low 31 bits) go up as a small device table that the Selected scope
//!   and the GPU providers' highlight read. `ovl_axes` draws one triad per logical object on its
//!   primary root pivot and whole-object selection bounds across all parts of a selected object.

use bytemuck::{Pod, Zeroable};
use serde::{Deserialize, Serialize};

use crate::renderer::{CameraFrame, CameraProjection};

/// The CUDA side of the segment contract (`shaders/overlay_segment.cuh`): record layout, class
/// and flag values, counter words and the append helper. External GPU providers (csg-rs feature
/// curves) compile against this exact text.
#[cfg_attr(not(test), expect(dead_code, reason = "device record contract shared with external GPU producers (csg-rs feature curves) and the CUDA kernels; Rust code constructs only part of it, the contract test covers all of it"))]
pub const OVERLAY_SEGMENT_CUH: &str = include_str!("../shaders/overlay_segment.cuh");

/// What a segment means (`NV_OVERLAY_CLASS_*`): styling and filtering key on it, and external
/// providers state it so nv-demo can tell their curves apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
#[cfg_attr(not(test), expect(dead_code, reason = "device record contract shared with external GPU producers (csg-rs feature curves) and the CUDA kernels; Rust code constructs only part of it, the contract test covers all of it"))]
pub enum SegmentClass {
    /// Sharp edge between two faces of one object.
    Crease = 0,
    /// Open boundary of a surface.
    Boundary = 1,
    /// Silhouette generator (exact, view dependent, from geometry).
    SilhouetteGenerator = 2,
    /// Intersection curve of a CSG boolean.
    BooleanIntersection = 3,
    /// Screen-space contour from the wireframe G-buffer (silhouette / depth jump).
    Contour = 4,
    /// Object axis gizmo.
    Axis = 5,
    /// Actor skeleton bone.
    Bone = 6,
    /// Path (camera rail, trajectories).
    Path = 7,
    /// Oriented bounding box edge (selection highlight).
    Bounds = 8,
}

/// How the draw pass interprets a record (`NV_OVERLAY_KIND_*`). Straight kinds today; analytic
/// curve kinds (arc, ellipse, conic, evaluated by exact per-pixel distance) are added here when
/// csg-scene publishes its curve record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
#[cfg_attr(not(test), expect(dead_code, reason = "device record contract shared with external GPU producers (csg-rs feature curves) and the CUDA kernels; Rust code constructs only part of it, the contract test covers all of it"))]
pub enum RecordKind {
    /// Independent straight segment `a`-`b`.
    Segment = 0,
    /// One segment of a polyline (dash phase continues through `s0`).
    PolylineChunk = 1,
}

/// Flag bits of [`OverlaySegmentPod::flags`] (`NV_OVERLAY_FLAG_*`).
#[cfg_attr(not(test), expect(dead_code, reason = "device record contract shared with external GPU producers (csg-rs feature curves) and the CUDA kernels; Rust code constructs only part of it, the contract test covers all of it"))]
pub mod seg_flags {
    /// `a` / `b` are world metres, projected on the device with the frame camera.
    pub const WORLD: u32 = 1;
    /// The producer occlusion-tested the record hidden: drawn faded and dashed.
    pub const HIDDEN: u32 = 2;
    /// Dashed regardless of the style.
    pub const DASHED: u32 = 4;
    /// Part of the selection: drawn wider and never LOD-faded.
    pub const SELECTED: u32 = 8;
    /// Never tested against the primary-hit depth (annotations, contours on the surface).
    pub const NO_DEPTH_TEST: u32 = 16;
    /// The style width is in screen pixels; otherwise in metres, projected with the depth.
    pub const SCREEN_CONSTANT_WIDTH: u32 = 32;
}

/// Words of the device counter: `[appended, dropped at capacity, unprojectable, unsupported kind]`.
pub const COUNTER_WORDS: usize = 4;

/// A typed overlay fault counted on the device (`counter[1..4]`) and reported in the status
/// line whenever it changes; never silently ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayFault {
    /// Records beyond the buffer capacity were dropped.
    Overflow(u32),
    /// World-space records could not be projected with the active lens.
    Unprojectable(u32),
    /// Records of a kind this build cannot draw.
    UnsupportedKind(u32),
}

/// One device record, the stable 64-byte layout every provider writes (CPU providers through
/// the per-frame upload, GPU providers with `nv_overlay_push`). Layout = `NvOverlaySegment` in
/// `shaders/overlay_segment.cuh` (size and offsets asserted on both sides). Interim: replaced by
/// csg-scene's `OverlayCurvePod` once published.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct OverlaySegmentPod {
    /// Start point: world metres ([`seg_flags::WORLD`]) or screen `(x px, y px, planar view
    /// depth)`; a depth `<= 0` disables the depth test.
    pub a: [f32; 3],
    /// [`seg_flags`] bits.
    pub flags: u32,
    /// End point, same space as `a`.
    pub b: [f32; 3],
    /// [`RecordKind`] as `u32`: selects the distance function in the draw pass.
    pub kind: u32,
    /// [`SegmentClass`] as `u32`.
    pub cls: u32,
    /// Selection key (`inst_obj_keys` / [`crate::pick::csg_selection_key`] space, with
    /// [`crate::pick::OBJECT_KEY_BIT`] set for P42 logical `object_id`s), `u32::MAX` = none; the
    /// Selected scope filters on it.
    pub inst_id: u32,
    /// Part within the instance, `u32::MAX` = none.
    pub part_id: u32,
    /// Index into this frame's style table (colour, width, dash, depth mode).
    pub style: u32,
    /// Screen arc length at `a`, so dashes run continuously along a polyline.
    pub s0: f32,
    /// Metres subtracted from the record depth before the depth test (lines on surfaces).
    pub depth_bias: f32,
    /// Projected size in pixels of the feature this record belongs to, for the LOD fade
    /// (0 = unknown: never faded).
    pub proj_size_px: f32,
    /// Keeps the record at 64 bytes; write 0.
    pub reserved: u32,
}
const _: () = assert!(std::mem::size_of::<OverlaySegmentPod>() == 64);
const _: () = assert!(std::mem::offset_of!(OverlaySegmentPod, flags) == 12);
const _: () = assert!(std::mem::offset_of!(OverlaySegmentPod, b) == 16);
const _: () = assert!(std::mem::offset_of!(OverlaySegmentPod, kind) == 28);
const _: () = assert!(std::mem::offset_of!(OverlaySegmentPod, cls) == 32);
const _: () = assert!(std::mem::offset_of!(OverlaySegmentPod, inst_id) == 36);
const _: () = assert!(std::mem::offset_of!(OverlaySegmentPod, part_id) == 40);
const _: () = assert!(std::mem::offset_of!(OverlaySegmentPod, style) == 44);
const _: () = assert!(std::mem::offset_of!(OverlaySegmentPod, s0) == 48);
const _: () = assert!(std::mem::offset_of!(OverlaySegmentPod, depth_bias) == 52);
const _: () = assert!(std::mem::offset_of!(OverlaySegmentPod, proj_size_px) == 56);

/// Frame camera and device-side filter for `ovl_splat` (`OvlCamera` in tonemap.cu): world
/// segments are projected on the device, so GPU providers never need the camera themselves.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuOverlayCamera {
    /// Camera position (world).
    pub eye: [f32; 3],
    /// `tan(fov_y / 2)`.
    pub tan_half_fov: f32,
    /// Forward axis.
    pub fwd: [f32; 3],
    /// Width / height.
    pub aspect: f32,
    /// Right axis.
    pub right: [f32; 3],
    /// 1 when the pinhole lens is active (world projection supported), else 0.
    pub pinhole: u32,
    /// Up axis.
    pub up: [f32; 3],
    /// Number of valid keys in the device selection table (`[u32; MAX_SELECTED]`).
    pub sel_count: u32,
    /// WithinRadius scope distance in metres (`<= 0` = off).
    pub radius: f32,
    /// Line LOD threshold ([`OverlayFilter::min_screen_px`]).
    pub min_px: f32,
    /// 1 = Selected scope: only records whose `inst_id` is in the selection table are drawn
    /// (an empty selection draws nothing), 0 = no selection filter.
    pub scope_selected: u32,
    /// Object-level / ungrouped-part LOD of the object axes ([`OverlayFilter::axes_min_px`]): a
    /// triad is drawn only when its projected bounds reach this size (the former pad word, so the
    /// record stays 80 bytes).
    pub axes_min_px: f32,
}
const _: () = assert!(std::mem::size_of::<GpuOverlayCamera>() == 80);

/// One device style (`OvlStyle` in tonemap.cu).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuStyle {
    /// Linear-light RGBA (alpha scales coverage); linear because the composite blends in
    /// linear light.
    pub color: [f32; 4],
    /// Stroke width in screen pixels, constant at any distance (an overlay reads as a drawing).
    pub width_px: f32,
    /// Dash length in pixels; 0 = solid.
    pub dash_on_px: f32,
    /// Gap length in pixels.
    pub dash_off_px: f32,
    /// [`DepthMode`] as `u32` (`OVL_DEPTH_*`).
    pub depth_mode: u32,
}
const _: () = assert!(std::mem::size_of::<GpuStyle>() == 32);

/// Largest style table (device buffer size, fixed).
pub const MAX_STYLES: usize = 64;
/// Largest selection the device filter and highlight see (`OVL_MAX_SELECTED` in tonemap.cu); a
/// bigger selection keeps its first keys on the device and says so in the status line.
pub const MAX_SELECTED: usize = 64;
/// Device segment capacity per pixel of the frame (grown with the frame size; the counter
/// reports dropped segments beyond it).
pub const SEGS_PER_PIXEL: f32 = 0.5;

/// Overlay families, one bit each in [`OverlayFilter::kinds`]. Later providers add variants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OverlayKind {
    /// Wireframe contour lines (silhouettes, creases, instance borders).
    Contours,
    /// Object axis triads (X red, Y green, Z blue): one triad per P42 logical object on its
    /// primary root pivot (or per ungrouped CSG instance), plus whole-object selection bounds on
    /// all parts of selected objects.
    Axes,
    /// Articulated crowd actor skeletons from device-resident `CrowdWorldJoints` (`ovl_skeletons`).
    Skeletons,
    /// Active flight track 3D trajectory polyline and shot-handover markers.
    FlightPath,
    /// Vehicle ADAS stopping-distance corridors and pedestrian hazard tethers (`ovl_adas`).
    Adas,
    /// Pedestrian forward brake corridors, body footprints, vehicle OBB avoidance boundaries,
    /// and yield-stop tethers (`ovl_ped_safety`).
    PedSafety,
    /// 3D camera frustum wireframes (near/far rectangles, 4 corner rays, up-triangle indicator)
    /// for curated scene viewpoints and Flight Lab keyframe / preview shot cameras.
    Frustum,
}

impl OverlayKind {
    /// Every kind, in toolbar order (one toggle each).
    pub const ALL: [Self; 7] = [
        Self::Contours,
        Self::Axes,
        Self::Skeletons,
        Self::FlightPath,
        Self::Adas,
        Self::PedSafety,
        Self::Frustum,
    ];

    /// Bit of this kind in [`OverlayFilter::kinds`] (a mask persists compactly and new kinds
    /// default to off in old configs).
    pub const fn bit(self) -> u32 {
        match self {
            Self::Contours => 1,
            Self::Axes => 2,
            Self::Skeletons => 1 << 2,
            Self::FlightPath => 1 << 3,
            Self::Adas => 1 << 4,
            Self::PedSafety => 1 << 5,
            Self::Frustum => 1 << 6,
        }
    }

    /// Toolbar tooltip.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Contours => "Contours",
            Self::Axes => "Object axes (X red, Y green, Z blue; the selection also shows its bounds)",
            Self::Skeletons => "Skeletons",
            Self::FlightPath => "Flight Path",
            Self::Adas => "ADAS Corridors (stopping distance & pedestrian AEB/yield tethers)",
            Self::PedSafety => {
                "Pedestrian Safety Zones (forward brake corridor, vehicle OBB avoidance & yield tethers)"
            }
            Self::Frustum => "Camera Frustums (curated viewpoints & Flight Lab keyframes)",
        }
    }
}

/// Which objects' overlays are drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OverlayScope {
    /// Everything in view.
    #[default]
    All,
    /// Only the selected objects (viewport click selection).
    Selected,
    /// Only primitives within [`OverlayFilter::radius_m`] of the camera.
    WithinRadius,
}

impl OverlayScope {
    /// Every scope, in toolbar order.
    pub const ALL: [Self; 3] = [Self::All, Self::Selected, Self::WithinRadius];

    /// Toolbar tooltip.
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All objects",
            Self::Selected => "Selected object",
            Self::WithinRadius => "Within radius",
        }
    }
}

/// The shared overlay visibility state (persisted with the settings).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OverlayFilter {
    /// Master switch, so every overlay can be hidden at once.
    pub enabled: bool,
    /// Captures (PNG / JPEG / MP4) include the overlay.
    pub in_captures: bool,
    /// Enabled [`OverlayKind`] bits.
    pub kinds: u32,
    /// Which objects' overlays are drawn (declutters busy scenes).
    pub scope: OverlayScope,
    /// Radius for [`OverlayScope::WithinRadius`], metres.
    pub radius_m: f32,
    /// Screen-size cull and line LOD: CPU polylines smaller than this many pixels are culled,
    /// and contour lines fade in between this projected object size and three times it (far
    /// features too small to resolve would otherwise shimmer).
    pub min_screen_px: f32,
    /// Temporal stabilisation of the line coverage (motion-reprojected history, clamped and
    /// blended), so lines do not flicker while the camera moves.
    pub temporal: bool,
    /// Object axis length in screen pixels, constant at any distance (a gizmo, not geometry).
    pub axis_px: f32,
    /// Screen-size LOD of the object axes: a triad is drawn only when its projected
    /// bounding-sphere diameter reaches this many pixels (it fades in up to three times that).
    /// Why: even with P42 `object_id` root-pivot grouping (one triad per logical object on its
    /// primary root, suppressing secondary sub-parts), small or distant ungrouped features
    /// (kerbs, walls, fences) would otherwise clutter street-level views.
    pub axes_min_px: f32,
}

impl Default for OverlayFilter {
    fn default() -> Self {
        Self {
            enabled: true,
            in_captures: true,
            kinds: OverlayKind::Contours.bit(),
            scope: OverlayScope::All,
            radius_m: 150.0,
            min_screen_px: 2.0,
            temporal: true,
            axis_px: AXIS_PX_DEFAULT,
            axes_min_px: AXES_MIN_PX_DEFAULT,
        }
    }
}

impl OverlayFilter {
    /// Whether providers of `kind` should emit at all this frame (they skip all work if not).
    pub const fn shows(&self, kind: OverlayKind) -> bool {
        self.enabled && (self.kinds & kind.bit()) != 0
    }
}

/// Depth test of a style against the primary-hit depth (`OVL_DEPTH_*` in tonemap.cu).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DepthMode {
    /// No depth test (screen-space annotations, contours).
    #[default]
    Always = 0,
    /// Hidden parts are not drawn.
    SkipHidden = 1,
    /// Hidden parts are drawn faded and dashed (object axes).
    FadeHidden = 2,
}

/// Index into [`OverlayList`]'s style table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StyleId(pub u32);

/// Coordinate space of CPU primitives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    /// Image pixels `(x, y)`; `z` is ignored.
    #[cfg_attr(not(test), expect(dead_code, reason = "CPU-provider API of the overlay renderer; its first CPU providers (rail path, gizmos) land in the next wave, the tests exercise it now"))]
    Screen,
    /// World metres, projected with the current camera.
    World,
}

#[derive(Clone, Copy, Debug)]
struct Polyline {
    class: SegmentClass,
    first: u32,
    count: u32,
    space: Space,
    style: StyleId,
    closed: bool,
    object: Option<u32>,
}

/// Default [`OverlayFilter::axis_px`].
pub const AXIS_PX_DEFAULT: f32 = 40.0;
/// Default [`OverlayFilter::axes_min_px`] (chosen on `gundo` street level, see AGENTS.md).
pub const AXES_MIN_PX_DEFAULT: f32 = 96.0;
/// Range of [`OverlayFilter::axes_min_px`] (toolbar drag value).
pub const AXES_MIN_PX_RANGE: std::ops::RangeInclusive<f32> = 0.0..=1000.0;
/// Range of [`OverlayFilter::axis_px`] (toolbar drag value and the provider clamp).
pub const AXIS_PX_RANGE: std::ops::RangeInclusive<f32> = 8.0..=200.0;

/// GPU-side overlay sources requested by providers (the renderer runs their kernels).
///
/// Why: large overlays (contours, later instance axes and skeletons) are generated where their
/// data lives, on the device, with no host copy of scene data.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GpuSource {
    /// Wireframe contours from the wireframe G-buffer (`wire_emit`).
    Contours { silhouette: StyleId, crease: StyleId },
    /// Object axes from the device CSG instance records (`ovl_axes` + P42 `inst_obj_keys`): one
    /// triad per logical object on its primary root pivot (keyed with
    /// [`crate::pick::OBJECT_KEY_BIT`]), whole-object selection bounds across all parts of a
    /// selected object, one style per axis plus the selection's bounding-box style, and the axis
    /// length in pixels.
    Axes { x: StyleId, y: StyleId, z: StyleId, bounds: StyleId, axis_px: f32 },
    /// Articulated actor skeletons from device-resident `BufId::CrowdWorldJoints` (`ovl_skeletons`).
    Skeletons {
        /// Style index for bone segments.
        style_bone: StyleId,
        /// Style index for joint/root accent ticks.
        style_joint: StyleId,
    },
    /// Vehicle ADAS forward stopping corridors and pedestrian AEB/yield tethers (`ovl_adas`),
    /// read directly from device-resident `TrafficInstanceOuts`, `TrafficHazards`, and optional
    /// `CrowdStates` with zero host readbacks.
    Adas {
        /// Style for nominal `CRUISE` / `FOLLOW` stopping corridors.
        style_cruise: StyleId,
        /// Style for `RED_LIGHT` / `STOP_SIGN` / `YIELD_JUNCTION` / `PED_YIELD` corridors.
        style_yield: StyleId,
        /// Style for emergency `PED_AEB` braking corridors.
        style_aeb: StyleId,
        /// Style for dashed hazard tether lines connecting vehicle nose to triggering pedestrian.
        style_tether: StyleId,
    },
    /// Pedestrian safety-zone corridors, body footprints, and vehicle OBB avoidance tethers
    /// (`ovl_ped_safety`), read directly from device-resident `CrowdStates`, `CrowdIntents`, and
    /// `TrafficCrowdVehicles` with zero host readbacks.
    PedSafety {
        /// Style for clear walking footprints and forward lookahead brackets.
        style_clear: StyleId,
        /// Style for pedestrians slowing down inside a vehicle's avoidance margin.
        style_yield: StyleId,
        /// Style for pedestrians stopped by `YIELD_STOP` or within hard vehicle stop distance.
        style_stop: StyleId,
        /// Style for dashed conflict tether lines connecting pedestrian to closest vehicle OBB point.
        style_tether: StyleId,
        /// Style for the interfering vehicle's OBB exclusion boundary.
        style_veh_box: StyleId,
    },
}

/// Per-frame camera, viewport and filter handed to providers.
#[derive(Clone, Copy, Debug)]
pub struct OverlayCtx<'a> {
    /// The camera that rendered this frame (world-space primitives project with it).
    pub camera: CameraFrame,
    /// Active lens; world-space projection supports [`CameraProjection::Pinhole`] only.
    pub projection: CameraProjection,
    /// Frame width in pixels (the overlay runs at the render resolution).
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// The shared visibility state every provider honours.
    pub filter: OverlayFilter,
    /// Keys of the selected objects (`inst_obj_keys` / [`crate::pick::csg_selection_key`] space,
    /// tagging P42 logical `object_id`s with [`crate::pick::OBJECT_KEY_BIT`]), for
    /// [`OverlayScope::Selected`] and the selection highlight.
    pub selected: &'a [u32],
    /// A primary-hit depth buffer is available for [`DepthMode`] tests this frame.
    #[cfg_attr(not(test), expect(dead_code, reason = "CPU-provider API of the overlay renderer; its first CPU providers (rail path, gizmos) land in the next wave, the tests exercise it now"))]
    pub depth_available: bool,
}

impl OverlayCtx<'_> {
    /// Projects a world point to image pixels and planar view depth (pinhole only).
    pub fn project(&self, p: [f32; 3]) -> Option<[f32; 3]> {
        if self.projection != CameraProjection::Pinhole || self.width == 0 || self.height == 0 {
            return None;
        }
        let c = &self.camera;
        let v = [p[0] - c.eye[0], p[1] - c.eye[1], p[2] - c.eye[2]];
        let dot = |a: [f32; 3]| v[0] * a[0] + v[1] * a[1] + v[2] * a[2];
        let z = dot(c.fwd);
        if z <= 1e-3 || c.tan_half_fov <= 0.0 {
            return None;
        }
        let aspect = self.width as f32 / self.height as f32;
        let xn = dot(c.right) / (z * c.tan_half_fov * aspect);
        let yn = dot(c.up) / (z * c.tan_half_fov);
        Some([
            (xn * 0.5 + 0.5) * self.width as f32,
            (0.5 - 0.5 * yn) * self.height as f32,
            z,
        ])
    }

    fn distance_to_eye(&self, p: [f32; 3]) -> f32 {
        let e = self.camera.eye;
        ((p[0] - e[0]).powi(2) + (p[1] - e[1]).powi(2) + (p[2] - e[2]).powi(2)).sqrt()
    }
}

/// An overlay provider: appends its primitives (or GPU sources) for this frame.
///
/// Why one trait: every overlay feature plugs into the same list, filter and raster pass, so
/// none needs its own drawing code.
pub trait OverlayProvider {
    /// Appends this frame's primitives to `out`; must honour `ctx.filter` and allocate nothing
    /// in steady state (reuse `out`'s buffers).
    fn emit(&mut self, ctx: &OverlayCtx<'_>, out: &mut OverlayList);
}

/// The per-frame primitive list. Every buffer is cleared, never freed, so steady state does
/// not allocate.
#[derive(Debug, Default)]
pub struct OverlayList {
    styles: Vec<GpuStyle>,
    verts: Vec<[f32; 3]>,
    lines: Vec<Polyline>,
    gpu: Vec<GpuSource>,
    segs: Vec<OverlaySegmentPod>,
    /// Why some requested primitives are not drawn this frame (shown in the status line).
    pub status: Option<&'static str>,
}

impl OverlayList {
    /// Starts a new frame, keeping every allocation.
    pub fn clear(&mut self) {
        self.styles.clear();
        self.verts.clear();
        self.lines.clear();
        self.gpu.clear();
        self.segs.clear();
        self.status = None;
    }

    /// Registers a style; `None` when the table is full ([`MAX_STYLES`]).
    pub fn style(&mut self, color: [f32; 4], width_px: f32, dash_px: [f32; 2], depth: DepthMode) -> Option<StyleId> {
        if self.styles.len() >= MAX_STYLES {
            self.status = Some("overlay style table full");
            return None;
        }
        self.styles.push(GpuStyle {
            color,
            width_px,
            dash_on_px: dash_px[0],
            dash_off_px: dash_px[1],
            depth_mode: depth as u32,
        });
        Some(StyleId(self.styles.len() as u32 - 1))
    }

    /// Adds a polyline; `object` ties it to an object id for the Selected scope.
    pub fn polyline(
        &mut self,
        class: SegmentClass,
        space: Space,
        pts: &[[f32; 3]],
        closed: bool,
        style: StyleId,
        object: Option<u32>,
    ) {
        if pts.len() < 2 {
            return;
        }
        let first = self.verts.len() as u32;
        self.verts.extend_from_slice(pts);
        self.lines.push(Polyline {
            class,
            first,
            count: pts.len() as u32,
            space,
            style,
            closed,
            object,
        });
    }

    /// Adds a point marker (a round dot of the style's width).
    pub fn point(&mut self, class: SegmentClass, space: Space, p: [f32; 3], style: StyleId, object: Option<u32>) {
        let first = self.verts.len() as u32;
        self.verts.push(p);
        self.lines.push(Polyline {
            class,
            first,
            count: 1,
            space,
            style,
            closed: false,
            object,
        });
    }

    /// Requests a GPU source.
    pub fn gpu_source(&mut self, src: GpuSource) {
        self.gpu.push(src);
    }

    /// This frame's style table (uploaded once per frame).
    pub fn styles(&self) -> &[GpuStyle] {
        &self.styles
    }

    /// GPU sources the renderer runs after uploading the CPU segments.
    pub fn gpu_sources(&self) -> &[GpuSource] {
        &self.gpu
    }

    /// Projects and filters the CPU primitives into device segments (`ovl_segs[0..n]`).
    pub fn flatten(&mut self, ctx: &OverlayCtx<'_>) -> &[OverlaySegmentPod] {
        self.segs.clear();
        let f = ctx.filter;
        for li in 0..self.lines.len() {
            let l = self.lines[li];
            if f.scope == OverlayScope::Selected && !l.object.is_some_and(|o| ctx.selected.contains(&o)) {
                continue;
            }
            let start = self.segs.len();
            let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
            let mut s = 0.0f32;
            let n = l.count as usize + usize::from(l.closed && l.count > 2);
            let mut prev: Option<[f32; 3]> = None;
            let mut dropped = false;
            for k in 0..n {
                let p = self.verts[l.first as usize + k % l.count as usize];
                if l.space == Space::World
                    && f.scope == OverlayScope::WithinRadius
                    && ctx.distance_to_eye(p) > f.radius_m
                {
                    prev = None;
                    continue;
                }
                let q = match l.space {
                    Space::Screen => Some([p[0], p[1], 0.0]),
                    Space::World => ctx.project(p),
                };
                let Some(q) = q else {
                    dropped = true;
                    prev = None;
                    continue;
                };
                lo = [lo[0].min(q[0]), lo[1].min(q[1])];
                hi = [hi[0].max(q[0]), hi[1].max(q[1])];
                if l.count == 1 {
                    self.segs.push(screen_pod(q, q, 0.0, &l));
                } else if let Some(a) = prev {
                    self.segs.push(screen_pod(a, q, s, &l));
                    s += (q[0] - a[0]).hypot(q[1] - a[1]);
                }
                prev = Some(q);
            }
            if dropped && l.space == Space::World && ctx.projection != CameraProjection::Pinhole {
                self.status = Some("world-space overlays need the Pinhole lens; not drawn");
            }
            // Screen-size cull: a polyline smaller than `min_screen_px` is noise (points keep
            // their marker size).
            let diag = (hi[0] - lo[0]).hypot(hi[1] - lo[1]);
            if l.count > 1 && self.segs.len() > start && diag < f.min_screen_px {
                self.segs.truncate(start);
            }
        }
        &self.segs
    }
}

/// A projected CPU segment (screen space, no fade).
fn screen_pod(a: [f32; 3], b: [f32; 3], s0: f32, l: &Polyline) -> OverlaySegmentPod {
    OverlaySegmentPod {
        a,
        flags: seg_flags::SCREEN_CONSTANT_WIDTH,
        b,
        kind: RecordKind::PolylineChunk as u32,
        cls: l.class as u32,
        inst_id: l.object.unwrap_or(u32::MAX),
        part_id: u32::MAX,
        style: l.style.0,
        s0,
        depth_bias: 0.0,
        proj_size_px: 0.0,
        reserved: 0,
    }
}

/// The wireframe contour provider: in Wireframe display mode it requests the GPU contour
/// source (`wire_emit` appends the segments on the device) with a dark silhouette and a lighter,
/// thinner crease style.
#[derive(Debug, Default)]
pub struct ContourProvider {
    /// `DisplayMode::Wireframe` is active this frame (the contour G-buffer exists only then).
    pub wireframe: bool,
    /// Silhouette width in px (`DemoSettings::wire_line_px`).
    pub line_px: f32,
}

impl OverlayProvider for ContourProvider {
    fn emit(&mut self, ctx: &OverlayCtx<'_>, out: &mut OverlayList) {
        if !self.wireframe || !ctx.filter.shows(OverlayKind::Contours) {
            return;
        }
        let w = self
            .line_px
            .clamp(crate::wireframe::WIRE_LINE_PX_MIN, crate::wireframe::WIRE_LINE_PX_MAX);
        let crease_w = w * crate::wireframe::WIRE_CREASE_WIDTH_RATIO;
        // Linear-light colours: near-black silhouettes, mid-grey creases.
        let sil = out.style([0.010, 0.010, 0.012, 1.0], w, [0.0, 0.0], DepthMode::Always);
        let crease = out.style([0.06, 0.06, 0.065, 0.85], crease_w, [0.0, 0.0], DepthMode::Always);
        if let (Some(silhouette), Some(crease)) = (sil, crease) {
            out.gpu_source(GpuSource::Contours { silhouette, crease });
        }
    }
}

/// The object axes provider: requests the GPU axes source (`ovl_axes` reads the device CSG
/// instance records and P42 `inst_obj_keys`, emitting one world-space axis triad per logical
/// object on its primary root pivot and whole-object selection bounds across all parts of
/// selected objects) with one style per axis and a bounds style for the selection.
///
/// Why GPU: the transforms and P42 `inst_obj_keys` ([`crate::pick::OBJECT_KEY_BIT`]-tagged
/// `object_id` or ungrouped `user_id`) already live on the device (`csg_instances`, also written
/// in place by the GPU crowd/traffic); a host copy of tens of thousands of instances per frame is
/// exactly what the overlay layer exists to avoid.
#[derive(Debug, Default)]
pub struct AxesProvider;

impl OverlayProvider for AxesProvider {
    fn emit(&mut self, ctx: &OverlayCtx<'_>, out: &mut OverlayList) {
        if !ctx.filter.shows(OverlayKind::Axes) {
            return;
        }
        // Occluded parts are drawn faded and dashed: an axis triad sits at the instance origin,
        // usually inside the object, so skipping hidden parts would hide most of it.
        let depth = DepthMode::FadeHidden;
        let x = out.style([0.90, 0.06, 0.05, 1.0], 1.5, [0.0, 0.0], depth);
        let y = out.style([0.10, 0.80, 0.08, 1.0], 1.5, [0.0, 0.0], depth);
        let z = out.style([0.08, 0.22, 1.00, 1.0], 1.5, [0.0, 0.0], depth);
        let bounds = out.style([1.00, 0.80, 0.05, 1.0], 1.5, [0.0, 0.0], depth);
        if let (Some(x), Some(y), Some(z), Some(bounds)) = (x, y, z, bounds) {
            let axis_px = ctx.filter.axis_px.clamp(*AXIS_PX_RANGE.start(), *AXIS_PX_RANGE.end());
            out.gpu_source(GpuSource::Axes { x, y, z, bounds, axis_px });
        }
    }
}

/// Articulated crowd skeleton provider: requests the GPU skeleton source (`ovl_skeletons` reads
/// device-resident `BufId::CrowdWorldJoints` and the static parent-to-child bone edge table) with
/// crisp lime/cyan bone strokes and warm-yellow joint accent dots.
///
/// Why GPU: crowd joint positions live in device-resident `CrowdWorldJoints` updated in place
/// every frame by `PlanKind::Crowd`; emitting bone segments on the device avoids any per-frame
/// host readback of articulated crowds.
#[derive(Debug, Default)]
pub struct SkeletonProvider;

impl OverlayProvider for SkeletonProvider {
    fn emit(&mut self, ctx: &OverlayCtx<'_>, out: &mut OverlayList) {
        if !ctx.filter.shows(OverlayKind::Skeletons) {
            return;
        }
        // Depth-tested with occluded bones faded and dashed: skeletons sit inside actor bodies,
        // so `FadeHidden` keeps interior bones readable while clearly separating front/back limbs.
        let depth = DepthMode::FadeHidden;
        let bone = out.style([0.15, 0.92, 0.72, 0.95], 1.6, [0.0, 0.0], depth);
        let joint = out.style([1.00, 0.85, 0.15, 1.00], 2.8, [0.0, 0.0], depth);
        if let (Some(style_bone), Some(style_joint)) = (bone, joint) {
            out.gpu_source(GpuSource::Skeletons { style_bone, style_joint });
        }
    }
}

/// GPU-direct ADAS vehicle corridor & pedestrian hazard tether provider (`ovl_adas`).
///
/// Off by default in [`OverlayFilter::default`]; when enabled, emits color-coded forward
/// stopping-distance brackets (cyan-green = cruise/follow, amber = yield/signal/stop, red = AEB)
/// and dashed tether lines to active pedestrian conflicts directly in VRAM.
#[derive(Debug, Default)]
pub struct AdasProvider;

impl OverlayProvider for AdasProvider {
    fn emit(&mut self, ctx: &OverlayCtx<'_>, out: &mut OverlayList) {
        if !ctx.filter.shows(OverlayKind::Adas) {
            return;
        }
        let depth = DepthMode::FadeHidden;
        let cruise = out.style([0.10, 0.86, 0.62, 0.85], 1.6, [0.0, 0.0], depth);
        let yield_st = out.style([1.00, 0.68, 0.08, 0.95], 2.0, [0.0, 0.0], depth);
        let aeb = out.style([1.00, 0.12, 0.12, 1.00], 2.6, [0.0, 0.0], depth);
        let tether = out.style([1.00, 0.25, 0.55, 0.95], 2.0, [8.0, 5.0], depth);
        if let (Some(style_cruise), Some(style_yield), Some(style_aeb), Some(style_tether)) =
            (cruise, yield_st, aeb, tether)
        {
            out.gpu_source(GpuSource::Adas {
                style_cruise,
                style_yield,
                style_aeb,
                style_tether,
            });
        }
    }
}

/// GPU-direct pedestrian safety-zone & vehicle-OBB avoidance provider (`ovl_ped_safety`).
///
/// Off by default in [`OverlayFilter::default`]; when enabled, renders each pedestrian's body
/// footprint, forward brake/lookahead corridor (`CROWD_K_BRAKE_*`), vehicle stop-distance marker,
/// dashed tether to the nearest blocking vehicle OBB, and that vehicle's exclusion OBB directly in
/// VRAM using the exact `csg_scene::crowd_gpu::crowd_steer_cuh_defines()` constants.
#[derive(Debug, Default)]
pub struct PedSafetyProvider;

impl OverlayProvider for PedSafetyProvider {
    fn emit(&mut self, ctx: &OverlayCtx<'_>, out: &mut OverlayList) {
        if !ctx.filter.shows(OverlayKind::PedSafety) {
            return;
        }
        let depth = DepthMode::FadeHidden;
        let clear = out.style([0.16, 0.88, 0.72, 0.82], 1.5, [0.0, 0.0], depth);
        let yield_st = out.style([1.00, 0.72, 0.12, 0.95], 1.9, [0.0, 0.0], depth);
        let stop = out.style([1.00, 0.18, 0.18, 1.00], 2.4, [0.0, 0.0], depth);
        let tether = out.style([1.00, 0.35, 0.65, 0.95], 1.9, [7.0, 5.0], depth);
        let veh_box = out.style([1.00, 0.52, 0.14, 0.90], 1.8, [0.0, 0.0], depth);
        if let (
            Some(style_clear),
            Some(style_yield),
            Some(style_stop),
            Some(style_tether),
            Some(style_veh_box),
        ) = (clear, yield_st, stop, tether, veh_box)
        {
            out.gpu_source(GpuSource::PedSafety {
                style_clear,
                style_yield,
                style_stop,
                style_tether,
                style_veh_box,
            });
        }
    }
}

/// Pre-sampled 3D trajectory and shot-handover markers of the active flight track for the
/// viewport `FlightPath` overlay (recomputed only when the active track/plan changes).
///
/// Why pre-sampled: flight tracks are small and immutable between edits, so sampling once on
/// track/plan change keeps per-frame overlay emission allocation-free and independent of spline
/// evaluation cost.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FlightPathOverlayData {
    /// World-space camera eye samples along the track (metres).
    pub points: Vec<[f32; 3]>,
    /// World-space positions where a hard `Cut` handover occurs.
    pub cut_markers: Vec<[f32; 3]>,
    /// World-space positions where a continuous `C2` handover begins.
    pub transition_markers: Vec<[f32; 3]>,
}

/// Samples `track` (and optional `plan` handovers) into [`FlightPathOverlayData`].
///
/// Why: separates one-time track sampling from per-frame `OverlayProvider::emit` so the viewport
/// draws the active flight rail and its cut/transition handovers with zero steady-state heap work.
pub fn sample_flight_path_overlay(
    track: &flight_navigator::fnav_core::Track,
    plan: Option<&flight_navigator::fnav_plan::RailPlan>,
    max_samples: usize,
) -> FlightPathOverlayData {
    let dur = track.duration_s();
    if track.segments.is_empty() || !dur.is_finite() || dur <= 0.0 || max_samples < 2 {
        return FlightPathOverlayData::default();
    }

    let mut points = Vec::with_capacity(max_samples);
    let denom = (max_samples - 1) as f64;
    for i in 0..max_samples {
        let t = (i as f64 / denom) * dur;
        let eye = track.eval(t).state.eye;
        if eye.is_finite() {
            points.push([eye.x, eye.y, eye.z]);
        }
    }

    let mut cut_markers = Vec::new();
    let mut transition_markers = Vec::new();
    if let Some(plan) = plan {
        for handover in &plan.handovers {
            let Some(from_shot) = plan.shots.get(handover.from_shot) else {
                continue;
            };
            let t_raw = from_shot.start_s + from_shot.duration_s;
            if !t_raw.is_finite() {
                continue;
            }
            let t_handover = t_raw.clamp(0.0, dur);
            let eye = track.eval(t_handover).state.eye;
            if !eye.is_finite() {
                continue;
            }
            let p = [eye.x, eye.y, eye.z];
            match handover.kind {
                flight_navigator::fnav_plan::HandoverKind::Cut(_) => cut_markers.push(p),
                flight_navigator::fnav_plan::HandoverKind::Continuous { .. } => {
                    transition_markers.push(p);
                }
            }
        }
    } else {
        // Standalone tracks without a `RailPlan` still carry explicit `Cut` and `Transition`
        // segments; extract their timestamps directly so loaded `.track` files show markers too.
        let mut t_acc = 0.0_f64;
        for seg in &track.segments {
            match seg {
                flight_navigator::fnav_core::Segment::Cut(_) => {
                    let eye = track.eval(t_acc).state.eye;
                    if eye.is_finite() {
                        cut_markers.push([eye.x, eye.y, eye.z]);
                    }
                }
                flight_navigator::fnav_core::Segment::Transition(tr) => {
                    let eye = track.eval(t_acc).state.eye;
                    if eye.is_finite() {
                        transition_markers.push([eye.x, eye.y, eye.z]);
                    }
                    t_acc += tr.duration_s.max(0.0);
                }
                flight_navigator::fnav_core::Segment::Shot(s) => {
                    t_acc += s.duration_s.max(0.0);
                }
            }
        }
    }

    FlightPathOverlayData {
        points,
        cut_markers,
        transition_markers,
    }
}

/// Emits the active flight track's 3D trajectory polyline and handover markers into `OverlayList`.
#[derive(Clone, Copy, Debug)]
pub struct FlightPathProvider<'a> {
    /// Pre-sampled trajectory points and handover markers for the active flight track.
    pub data: &'a FlightPathOverlayData,
}

impl OverlayProvider for FlightPathProvider<'_> {
    fn emit(&mut self, ctx: &OverlayCtx<'_>, out: &mut OverlayList) {
        if !ctx.filter.shows(OverlayKind::FlightPath) || self.data.points.len() < 2 {
            return;
        }
        // Depth-tested (`SkipHidden`) so trajectory segments occluded behind buildings do not
        // visually float over foreground architecture.
        let depth = DepthMode::SkipHidden;
        if let Some(path_style) = out.style([0.06, 0.85, 1.00, 0.95], 1.8, [0.0, 0.0], depth) {
            out.polyline(
                SegmentClass::Path,
                Space::World,
                &self.data.points,
                false,
                path_style,
                None,
            );
        }
        if !self.data.cut_markers.is_empty()
            && let Some(cut_style) = out.style([1.00, 0.62, 0.06, 1.00], 6.0, [0.0, 0.0], depth)
        {
            for &p in &self.data.cut_markers {
                out.point(SegmentClass::Path, Space::World, p, cut_style, None);
            }
        }
        if !self.data.transition_markers.is_empty()
            && let Some(trans_style) = out.style([0.12, 0.90, 0.28, 1.00], 5.0, [0.0, 0.0], depth)
        {
            for &p in &self.data.transition_markers {
                out.point(SegmentClass::Path, Space::World, p, trans_style, None);
            }
        }
    }
}

/// Eye-distance threshold (metres) below which a camera frustum is treated as coincident with the
/// active viewer eye and skipped so it never clutters the user's own lens.
pub const FRUSTUM_COINCIDENT_EYE_EPS_M: f32 = 0.35;

/// Upper bound on cached frustums emitted by [`FrustumProvider`] (`64 * 15 = 960` segments, well
/// inside the 16k CPU staging budget).
const MAX_OVERLAY_FRUSTUMS: usize = 64;

/// Default horizontal-to-vertical aspect ratio for curated scene viewpoint frustums (`16:9`).
const VIEWPOINT_FRUSTUM_ASPECT: f32 = 16.0 / 9.0;

/// Full-frame 35 mm aspect ratio (`36 / 24 = 1.5`) for Flight Lab manual keyframes and shots.
const KEYFRAME_FRUSTUM_ASPECT: f32 = 1.5;

/// Semantic role of a visualized camera frustum (drives stroke colour and width).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrustumRole {
    /// Curated scene viewpoint (`csg_scene::SceneViewpoint`).
    Viewpoint,
    /// Flight Lab manual keyframe or preview shot camera.
    Keyframe,
}

/// Pre-computed world-space camera frustum descriptor cached in [`FrustumOverlayData`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraFrustumSpec {
    /// World-space camera eye position (metres).
    pub eye: [f32; 3],
    /// Unit forward direction (world space).
    pub fwd: [f32; 3],
    /// Unit right axis (world space).
    pub right: [f32; 3],
    /// Unit up axis (world space).
    pub up: [f32; 3],
    /// `tan(vfov / 2)` (strictly positive).
    pub tan_half_fov: f32,
    /// Horizontal-to-vertical aspect ratio (`width / height`).
    pub aspect: f32,
    /// Visual near-plane distance from `eye` in metres.
    pub near_m: f32,
    /// Visual far-plane distance from `eye` in metres.
    pub far_m: f32,
    /// Role selecting stroke style (curated viewpoint vs Flight Lab keyframe/shot).
    pub role: FrustumRole,
}

impl CameraFrustumSpec {
    /// Builds a frustum descriptor from a curated [`csg_scene::SceneViewpoint`].
    #[must_use]
    pub fn from_viewpoint(vp: &csg_scene::SceneViewpoint) -> Option<Self> {
        let eye = glam::Vec3::new(vp.eye.x, vp.eye.y, vp.eye.z);
        let target = glam::Vec3::new(vp.target.x, vp.target.y, vp.target.z);
        if !eye.is_finite() || !target.is_finite() || !vp.vfov_deg.is_finite() {
            return None;
        }
        let delta = target - eye;
        let dist = delta.length();
        if !dist.is_finite() || dist <= 1.0e-4 {
            return None;
        }
        let fwd = delta / dist;
        let world_up = if fwd.y.abs() > 0.995 {
            glam::Vec3::Z
        } else {
            glam::Vec3::Y
        };
        let right = fwd.cross(world_up).normalize_or_zero();
        if right.length_squared() < 1.0e-6 {
            return None;
        }
        let up = right.cross(fwd).normalize_or_zero();
        let vfov = vp.vfov_deg.clamp(15.0, 110.0).to_radians();
        let far_m = (dist * 0.12).clamp(1.2, 6.0);
        let near_m = (far_m * 0.22).clamp(0.25, 1.2);
        Some(Self {
            eye: eye.to_array(),
            fwd: fwd.to_array(),
            right: right.to_array(),
            up: up.to_array(),
            tan_half_fov: (0.5 * vfov).tan(),
            aspect: VIEWPOINT_FRUSTUM_ASPECT,
            near_m,
            far_m,
            role: FrustumRole::Viewpoint,
        })
    }

    /// Builds a frustum descriptor from a [`camera::CameraPose`].
    #[must_use]
    pub fn from_pose(
        pose: camera::CameraPose,
        aspect: f32,
        near_m: f32,
        far_m: f32,
        role: FrustumRole,
    ) -> Option<Self> {
        let eye = pose.eye;
        let fwd = pose.forward();
        let right = pose.right();
        let up = pose.up();
        if !eye.is_finite()
            || !fwd.is_finite()
            || !right.is_finite()
            || !up.is_finite()
            || !pose.fov_y.is_finite()
            || !aspect.is_finite()
            || aspect <= 1.0e-3
            || !near_m.is_finite()
            || !far_m.is_finite()
            || near_m <= 0.0
            || far_m <= near_m
        {
            return None;
        }
        let tan_half_fov = (0.5 * pose.fov_y.clamp(0.1, 2.8)).tan();
        if !tan_half_fov.is_finite() || tan_half_fov <= 1.0e-4 {
            return None;
        }
        Some(Self {
            eye: eye.to_array(),
            fwd: fwd.to_array(),
            right: right.to_array(),
            up: up.to_array(),
            tan_half_fov,
            aspect,
            near_m,
            far_m,
            role,
        })
    }
}

/// World-space vertices of one 3D camera frustum wireframe (stack-only, zero heap allocations).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrustumWireframe {
    /// Near plane corners `[top-left, top-right, bottom-right, bottom-left]`.
    pub near: [[f32; 3]; 4],
    /// Far plane corners `[top-left, top-right, bottom-right, bottom-left]`.
    pub far: [[f32; 3]; 4],
    /// Up-orientation triangle `[base-left, base-right, tip]` sitting above the far top edge.
    pub up_tri: [[f32; 3]; 3],
}

/// Computes the world-space near/far rectangles and up-triangle indicator for `spec`.
///
/// Returns `None` if any basis component or frustum scalar is non-finite or degenerate.
#[must_use]
pub fn frustum_wireframe(spec: &CameraFrustumSpec) -> Option<FrustumWireframe> {
    let finite3 = |v: [f32; 3]| v[0].is_finite() && v[1].is_finite() && v[2].is_finite();
    if !finite3(spec.eye)
        || !finite3(spec.fwd)
        || !finite3(spec.right)
        || !finite3(spec.up)
        || !spec.tan_half_fov.is_finite()
        || spec.tan_half_fov <= 1.0e-4
        || !spec.aspect.is_finite()
        || spec.aspect <= 1.0e-3
        || !spec.near_m.is_finite()
        || !spec.far_m.is_finite()
        || spec.near_m <= 0.0
        || spec.far_m <= spec.near_m
    {
        return None;
    }
    let add = |a: [f32; 3], b: [f32; 3]| [a[0] + b[0], a[1] + b[1], a[2] + b[2]];
    let mul = |a: [f32; 3], s: f32| [a[0] * s, a[1] * s, a[2] * s];

    let plane = |dist: f32| -> ([[f32; 3]; 4], f32, f32) {
        let h = dist * spec.tan_half_fov;
        let w = h * spec.aspect;
        let c = add(spec.eye, mul(spec.fwd, dist));
        let rx = mul(spec.right, w);
        let uy = mul(spec.up, h);
        let tl = add(add(c, mul(rx, -1.0)), uy);
        let tr = add(add(c, rx), uy);
        let br = add(add(c, rx), mul(uy, -1.0));
        let bl = add(add(c, mul(rx, -1.0)), mul(uy, -1.0));
        ([tl, tr, br, bl], w, h)
    };

    let (near, _, _) = plane(spec.near_m);
    let (far, fw, fh) = plane(spec.far_m);

    // Classic DCC camera-up chevron sitting just above the top edge of the far rectangle.
    let far_center = add(spec.eye, mul(spec.fwd, spec.far_m));
    let base_y = fh * 1.08;
    let tip_y = fh * 1.44;
    let base_half_w = fw * 0.44;
    let up_base_l = add(
        add(far_center, mul(spec.right, -base_half_w)),
        mul(spec.up, base_y),
    );
    let up_base_r = add(
        add(far_center, mul(spec.right, base_half_w)),
        mul(spec.up, base_y),
    );
    let up_tip = add(far_center, mul(spec.up, tip_y));

    Some(FrustumWireframe {
        near,
        far,
        up_tri: [up_base_l, up_base_r, up_tip],
    })
}

/// Pre-computed camera frustum list cached between scene/Flight Lab edits so steady-state 60 Hz
/// UI frames and render-thread overlay emissions perform zero heap allocations.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrustumOverlayData {
    /// World-space camera frustums to visualize when [`OverlayKind::Frustum`] is enabled.
    pub frustums: Vec<CameraFrustumSpec>,
}

/// Builds a [`FrustumOverlayData`] snapshot from curated scene viewpoints, Flight Lab manual
/// keyframes, and optional preview [`flight_navigator::fnav_plan::RailPlan`] shot start cameras.
#[must_use]
pub fn build_frustum_overlay_data(
    viewpoints: &[csg_scene::SceneViewpoint],
    keyframes: &[crate::flight::lab::ManualKeyframe],
    plan: Option<&flight_navigator::fnav_plan::RailPlan>,
) -> FrustumOverlayData {
    let plan_shots = plan.map_or(0, |p| p.shots.len());
    let cap = (viewpoints.len() + keyframes.len() + plan_shots).min(MAX_OVERLAY_FRUSTUMS);
    let mut frustums = Vec::with_capacity(cap);

    for vp in viewpoints {
        if frustums.len() >= MAX_OVERLAY_FRUSTUMS {
            break;
        }
        if let Some(spec) = CameraFrustumSpec::from_viewpoint(vp) {
            frustums.push(spec);
        }
    }
    for &kf in keyframes {
        if frustums.len() >= MAX_OVERLAY_FRUSTUMS {
            break;
        }
        let pose = kf.to_pose(0.05, 2000.0);
        if let Some(spec) =
            CameraFrustumSpec::from_pose(pose, KEYFRAME_FRUSTUM_ASPECT, 0.45, 2.4, FrustumRole::Keyframe)
        {
            frustums.push(spec);
        }
    }
    if let Some(plan) = plan {
        let dur = plan.track.duration_s();
        if !plan.track.segments.is_empty() && dur.is_finite() && dur > 0.0 {
            for shot in &plan.shots {
                if frustums.len() >= MAX_OVERLAY_FRUSTUMS {
                    break;
                }
                if !shot.start_s.is_finite() {
                    continue;
                }
                let t = shot.start_s.clamp(0.0, dur);
                let pose = plan.track.eval(t).state.to_camera_pose(0.05, 2000.0);
                if let Some(spec) = CameraFrustumSpec::from_pose(
                    pose,
                    KEYFRAME_FRUSTUM_ASPECT,
                    0.50,
                    2.8,
                    FrustumRole::Keyframe,
                ) {
                    frustums.push(spec);
                }
            }
        }
    }

    FrustumOverlayData { frustums }
}

/// Zero-steady-state-allocation camera frustum wireframe provider for [`OverlayKind::Frustum`].
///
/// Emits near/far rectangles, 4 eye-to-far corner rays, and an up-orientation triangle for every
/// cached [`CameraFrustumSpec`], skipping any camera practically coincident with the current
/// viewer eye ([`FRUSTUM_COINCIDENT_EYE_EPS_M`]) so it never clutters the user's own lens.
#[derive(Clone, Copy, Debug)]
pub struct FrustumProvider<'a> {
    /// Cached scene viewpoint and Flight Lab camera frustums.
    pub data: &'a FrustumOverlayData,
}

impl OverlayProvider for FrustumProvider<'_> {
    fn emit(&mut self, ctx: &OverlayCtx<'_>, out: &mut OverlayList) {
        if !ctx.filter.shows(OverlayKind::Frustum) || self.data.frustums.is_empty() {
            return;
        }
        let depth = DepthMode::FadeHidden;
        let mut vp_style: Option<StyleId> = None;
        let mut kf_style: Option<StyleId> = None;
        let eps_sq = FRUSTUM_COINCIDENT_EYE_EPS_M * FRUSTUM_COINCIDENT_EYE_EPS_M;

        for spec in &self.data.frustums {
            let dx = spec.eye[0] - ctx.camera.eye[0];
            let dy = spec.eye[1] - ctx.camera.eye[1];
            let dz = spec.eye[2] - ctx.camera.eye[2];
            if dx * dx + dy * dy + dz * dz < eps_sq {
                continue;
            }
            let Some(wf) = frustum_wireframe(spec) else {
                continue;
            };
            let style = match spec.role {
                FrustumRole::Viewpoint => match vp_style {
                    Some(st) => st,
                    None => {
                        let Some(st) = out.style([0.18, 0.82, 1.00, 0.92], 1.6, [0.0, 0.0], depth)
                        else {
                            return;
                        };
                        vp_style = Some(st);
                        st
                    }
                },
                FrustumRole::Keyframe => match kf_style {
                    Some(st) => st,
                    None => {
                        let Some(st) = out.style([1.00, 0.72, 0.14, 0.96], 1.8, [0.0, 0.0], depth)
                        else {
                            return;
                        };
                        kf_style = Some(st);
                        st
                    }
                },
            };

            out.polyline(SegmentClass::Bounds, Space::World, &wf.near, true, style, None);
            out.polyline(SegmentClass::Bounds, Space::World, &wf.far, true, style, None);
            for corner in wf.far {
                out.polyline(
                    SegmentClass::Bounds,
                    Space::World,
                    &[spec.eye, corner],
                    false,
                    style,
                    None,
                );
            }
            out.polyline(
                SegmentClass::Bounds,
                Space::World,
                &wf.up_tri,
                true,
                style,
                None,
            );
        }
    }
}

/// Near limit (metres along the view axis) below which `ovl_axes` draws no axes: the triad
/// length scales with the origin depth and would collapse to nothing (`OVL_AXES_NEAR`).
#[cfg(test)]
pub const AXES_NEAR_M: f32 = 0.05;

/// What `ovl_axes` emits for one instance: the three axis end points from `origin` and the
/// projected size of the instance bounds that drives the screen-size cull and the line LOD.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxesEmit {
    /// Instance origin (translation column of the 3x4 transform), world metres.
    pub origin: [f32; 3],
    /// End point of the X / Y / Z axis; `None` for a degenerate (zero-scale) axis.
    pub ends: [Option<[f32; 3]>; 3],
    /// Projected diameter of the instance bounding sphere in pixels (`f32::INFINITY` when the
    /// camera is inside it).
    pub proj_px: f32,
}

/// CPU mirror of the per-instance math of `ovl_axes` (`shaders/tonemap.cu`); the unit tests pin
/// the formulas, so a change on one side without the other fails them.
///
/// `xform` is the row-major 3x4 object-to-world transform of the device instance record (under
/// P42 `object_id` root-pivot grouping, `ovl_axes` emits the triad only for each logical object's
/// primary root or ungrouped instances, while emitting selection bounds for every part whose
/// `inst_obj_keys` entry matches the selection table), and `aabb` is the compound's local bounds.
/// Returns `None` when the instance is culled: origin behind the near limit, bounds outside the
/// frustum, or bounds smaller than `min_px` on screen (unless `selected`). The axis length is
/// `axis_px` pixels at the origin depth, so it reads the same at any distance:
/// `L = axis_px * 2 tan(fov/2) z / height`. Test-only: the kernel is the production path; this
/// mirror exists so the formulas are pinned by unit tests.
#[cfg(test)]
pub fn axes_emit(
    cam: &GpuOverlayCamera,
    height: u32,
    xform: &[f32; 12],
    aabb: ([f32; 3], [f32; 3]),
    axis_px: f32,
    min_px: f32,
    selected: bool,
) -> Option<AxesEmit> {
    let m = xform;
    let sub = |a: [f32; 3], b: [f32; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let origin = [m[3], m[7], m[11]];
    let zo = dot(sub(origin, cam.eye), cam.fwd);
    if zo <= AXES_NEAR_M {
        return None;
    }
    let (lo, hi) = aabb;
    let c = [0.5 * (lo[0] + hi[0]), 0.5 * (lo[1] + hi[1]), 0.5 * (lo[2] + hi[2])];
    let h = [0.5 * (hi[0] - lo[0]), 0.5 * (hi[1] - lo[1]), 0.5 * (hi[2] - lo[2])];
    let mut wc = [0.0f32; 3];
    let mut e = [0.0f32; 3];
    for r in 0..3 {
        wc[r] = m[4 * r] * c[0] + m[4 * r + 1] * c[1] + m[4 * r + 2] * c[2] + m[4 * r + 3];
        e[r] = m[4 * r].abs() * h[0] + m[4 * r + 1].abs() * h[1] + m[4 * r + 2].abs() * h[2];
    }
    let rad = dot(e, e).sqrt();
    let p = sub(wc, cam.eye);
    let (x, y, z) = (dot(p, cam.right), dot(p, cam.up), dot(p, cam.fwd));
    // Sphere against the four side planes and the eye plane of the pinhole frustum.
    let tx = cam.tan_half_fov * cam.aspect;
    let ty = cam.tan_half_fov;
    let nx = (1.0 + tx * tx).sqrt();
    let ny = (1.0 + ty * ty).sqrt();
    if z + rad <= 0.0
        || (x - z * tx) / nx > rad
        || (-x - z * tx) / nx > rad
        || (y - z * ty) / ny > rad
        || (-y - z * ty) / ny > rad
    {
        return None;
    }
    let dist = dot(p, p).sqrt();
    let proj_px = if dist <= rad {
        f32::INFINITY
    } else {
        2.0 * rad * height as f32 / (2.0 * cam.tan_half_fov.max(1e-4) * z.max(1e-3))
    };
    if !selected && axes_lod_px(proj_px, min_px, cam.axes_min_px).is_none() {
        return None;
    }
    let len = axis_px * 2.0 * cam.tan_half_fov * zo / height.max(1) as f32;
    let mut ends = [None; 3];
    for (k, end) in ends.iter_mut().enumerate() {
        let col = [m[k], m[4 + k], m[8 + k]];
        let n = dot(col, col).sqrt();
        if n > 1e-8 {
            let s = len / n;
            *end = Some([origin[0] + col[0] * s, origin[1] + col[1] * s, origin[2] + col[2] * s]);
        }
    }
    Some(AxesEmit { origin, ends, proj_px })
}

/// CPU mirror of the part-level axes LOD of `ovl_axes`: `None` when a part whose bounds
/// project to `proj_px` is below `max(min_px, axes_min_px)`, else the record size handed to the
/// shared line-LOD fade (rescaled so the fade spans `[axes_min, 3 axes_min]`). Test-only.
#[cfg(test)]
pub fn axes_lod_px(proj_px: f32, min_px: f32, axes_min_px: f32) -> Option<f32> {
    let axes_min = min_px.max(axes_min_px);
    if proj_px < axes_min {
        return None;
    }
    Some(if min_px > 0.0 && axes_min > min_px { proj_px * (min_px / axes_min) } else { proj_px })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axes_part_lod_threshold_and_fade_window() {
        // Below the axes threshold: culled, even when above the line LOD.
        assert_eq!(axes_lod_px(50.0, 2.0, 96.0), None);
        // At the threshold the rescaled size sits at the start of the shared fade (min_px) ...
        assert_eq!(axes_lod_px(96.0, 2.0, 96.0), Some(2.0));
        // ... and at three times the threshold at its end (3 * min_px): fully drawn.
        assert_eq!(axes_lod_px(288.0, 2.0, 96.0), Some(6.0));
        // No axes threshold: the line LOD alone, size unchanged.
        assert_eq!(axes_lod_px(50.0, 2.0, 0.0), Some(50.0));
        assert_eq!(axes_lod_px(1.0, 2.0, 0.0), None);
        // Line LOD off: cull at the axes threshold, no fade rescale.
        assert_eq!(axes_lod_px(120.0, 0.0, 96.0), Some(120.0));
        let tonemap = include_str!("../shaders/tonemap.cu");
        assert!(tonemap.contains("const float axes_min = fmaxf(c.min_px, c.axes_min_px);"));
        assert!(tonemap.contains("proj_px * (c.min_px / axes_min)"));
        assert_eq!(OverlayFilter::default().axes_min_px, AXES_MIN_PX_DEFAULT);
    }

    fn ctx(projection: CameraProjection) -> OverlayCtx<'static> {
        OverlayCtx {
            camera: CameraFrame {
                eye: [0.0, 0.0, 0.0],
                fwd: [0.0, 0.0, 1.0],
                right: [1.0, 0.0, 0.0],
                up: [0.0, 1.0, 0.0],
                tan_half_fov: 1.0,
            },
            projection,
            width: 200,
            height: 100,
            filter: OverlayFilter::default(),
            selected: &[],
            depth_available: true,
        }
    }

    #[test]
    fn pinhole_projection_matches_the_raygen_convention() {
        let c = ctx(CameraProjection::Pinhole);
        // Straight ahead: image centre, depth = distance along fwd.
        assert_eq!(c.project([0.0, 0.0, 5.0]), Some([100.0, 50.0, 5.0]));
        // u = dot(right) / (z tan aspect) = 1 -> right edge; up -> top edge (y = 0).
        assert_eq!(c.project([10.0, 0.0, 5.0]), Some([200.0, 50.0, 5.0]));
        assert_eq!(c.project([0.0, 5.0, 5.0]), Some([100.0, 0.0, 5.0]));
        assert_eq!(c.project([0.0, 0.0, -1.0]), None, "behind the camera");
    }

    #[test]
    fn flatten_splits_polylines_with_arc_length_and_culls() {
        let c = ctx(CameraProjection::Pinhole);
        let mut l = OverlayList::default();
        let st = l.style([1.0; 4], 1.5, [4.0, 2.0], DepthMode::SkipHidden).expect("style");
        l.polyline(SegmentClass::Path, Space::Screen, &[[0.0, 0.0, 0.0], [3.0, 4.0, 0.0], [3.0, 10.0, 0.0]], false, st, None);
        // A 1 px squiggle is culled by `min_screen_px`.
        l.polyline(SegmentClass::Path, Space::Screen, &[[50.0, 50.0, 0.0], [50.5, 50.5, 0.0]], false, st, None);
        let segs = l.flatten(&c).to_vec();
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].s0, 0.0);
        assert_eq!(segs[1].s0, 5.0, "arc length continues across segments");
        assert_eq!(segs[1].b, [3.0, 10.0, 0.0]);
    }

    #[test]
    fn world_primitives_need_pinhole_and_respect_radius_and_selection() {
        let mut l = OverlayList::default();
        let st = l.style([1.0; 4], 1.0, [0.0, 0.0], DepthMode::Always).expect("style");
        l.polyline(SegmentClass::Path, Space::World, &[[0.0, 0.0, 5.0], [1.0, 0.0, 5.0]], false, st, Some(7));
        l.polyline(SegmentClass::Path, Space::World, &[[0.0, 0.0, 500.0], [200.0, 0.0, 500.0]], false, st, Some(8));

        let mut fish = ctx(CameraProjection::Fisheye180);
        assert!(l.flatten(&fish).is_empty());
        assert!(l.status.is_some(), "unsupported lens must be reported, not drawn wrong");

        let mut c = ctx(CameraProjection::Pinhole);
        l.status = None;
        assert_eq!(l.flatten(&c).len(), 2);
        c.filter.scope = OverlayScope::WithinRadius;
        c.filter.radius_m = 50.0;
        assert_eq!(l.flatten(&c).len(), 1);
        c.filter.scope = OverlayScope::Selected;
        c.selected = &[8];
        let segs = l.flatten(&c).to_vec();
        assert_eq!(segs.len(), 1);
        assert!(segs[0].a[2] > 400.0);
        // P42 OBJECT_KEY_BIT-tagged logical object key matches Selected scope cleanly without
        // aliasing the same numeric id in the ungrouped space.
        let obj_key = crate::pick::csg_selection_key(8, 8);
        let mut l2 = OverlayList::default();
        let st2 = l2.style([1.0; 4], 1.0, [0.0, 0.0], DepthMode::Always).expect("style");
        l2.polyline(SegmentClass::Path, Space::World, &[[0.0, 0.0, 5.0], [1.0, 0.0, 5.0]], false, st2, Some(8));
        l2.polyline(SegmentClass::Path, Space::World, &[[0.0, 0.0, 10.0], [2.0, 0.0, 10.0]], false, st2, Some(obj_key));
        let obj_sel = [obj_key];
        c.selected = &obj_sel;
        let obj_segs = l2.flatten(&c).to_vec();
        assert_eq!(obj_segs.len(), 1);
        assert_eq!(obj_segs[0].inst_id, obj_key);
        fish.filter.enabled = false;
        assert!(!fish.filter.shows(OverlayKind::Contours));
    }

    #[test]
    fn clearing_keeps_capacity_so_steady_state_does_not_allocate() {
        let c = ctx(CameraProjection::Pinhole);
        let mut l = OverlayList::default();
        let mut caps = None;
        for _ in 0..3 {
            l.clear();
            let st = l.style([1.0; 4], 1.0, [0.0, 0.0], DepthMode::Always).expect("style");
            l.polyline(SegmentClass::Path, Space::Screen, &[[0.0, 0.0, 0.0], [9.0, 0.0, 0.0], [9.0, 9.0, 0.0]], true, st, None);
            l.point(SegmentClass::Path, Space::Screen, [4.0, 4.0, 0.0], st, None);
            assert_eq!(l.flatten(&c).len(), 4, "closed triangle = 3 segments + 1 point");
            let now = (l.styles.capacity(), l.verts.capacity(), l.lines.capacity(), l.segs.capacity());
            if let Some(prev) = caps {
                assert_eq!(prev, now);
            }
            caps = Some(now);
        }
    }

    #[test]
    fn segment_contract_matches_the_cuda_header() {
        let h = OVERLAY_SEGMENT_CUH;
        assert!(h.contains("sizeof(NvOverlaySegment) == 64"));
        for (name, v) in [
            ("NV_OVERLAY_CLASS_CREASE", SegmentClass::Crease as u32),
            ("NV_OVERLAY_CLASS_BOUNDARY", SegmentClass::Boundary as u32),
            ("NV_OVERLAY_CLASS_SILHOUETTE_GENERATOR", SegmentClass::SilhouetteGenerator as u32),
            ("NV_OVERLAY_CLASS_BOOLEAN_INTERSECTION", SegmentClass::BooleanIntersection as u32),
            ("NV_OVERLAY_CLASS_CONTOUR", SegmentClass::Contour as u32),
            ("NV_OVERLAY_CLASS_AXIS", SegmentClass::Axis as u32),
            ("NV_OVERLAY_CLASS_BONE", SegmentClass::Bone as u32),
            ("NV_OVERLAY_CLASS_PATH", SegmentClass::Path as u32),
            ("NV_OVERLAY_CLASS_BOUNDS", SegmentClass::Bounds as u32),
            ("NV_OVERLAY_FLAG_WORLD", seg_flags::WORLD),
            ("NV_OVERLAY_FLAG_HIDDEN", seg_flags::HIDDEN),
            ("NV_OVERLAY_FLAG_DASHED", seg_flags::DASHED),
            ("NV_OVERLAY_FLAG_SELECTED", seg_flags::SELECTED),
            ("NV_OVERLAY_FLAG_NO_DEPTH_TEST", seg_flags::NO_DEPTH_TEST),
            ("NV_OVERLAY_FLAG_SCREEN_CONSTANT_WIDTH", seg_flags::SCREEN_CONSTANT_WIDTH),
            ("NV_OVERLAY_KIND_SEGMENT", RecordKind::Segment as u32),
            ("NV_OVERLAY_KIND_POLYLINE_CHUNK", RecordKind::PolylineChunk as u32),
            ("NV_OVERLAY_COUNTER_WORDS", COUNTER_WORDS as u32),
        ] {
            assert!(h.contains(&format!("#define {name} {v}u")), "{name} != {v}");
        }
    }

    #[test]
    fn depth_modes_match_the_kernel_constants() {
        // `OVL_DEPTH_ALWAYS` / `_SKIP_HIDDEN` / `_FADE_HIDDEN` in tonemap.cu.
        assert_eq!(
            [DepthMode::Always as u32, DepthMode::SkipHidden as u32, DepthMode::FadeHidden as u32],
            [0, 1, 2]
        );
        assert!(ctx(CameraProjection::Pinhole).depth_available);
    }

    #[test]
    fn contour_provider_requests_the_gpu_source_only_in_wireframe() {
        let c = ctx(CameraProjection::Pinhole);
        let mut l = OverlayList::default();
        let mut p = ContourProvider { wireframe: false, line_px: 1.5 };
        p.emit(&c, &mut l);
        assert!(l.gpu_sources().is_empty());
        p.wireframe = true;
        p.emit(&c, &mut l);
        assert_eq!(l.gpu_sources().len(), 1);
        assert_eq!(l.styles().len(), 2);
        assert!(l.styles()[0].width_px > l.styles()[1].width_px, "silhouettes are wider");
    }

    fn axes_cam() -> GpuOverlayCamera {
        GpuOverlayCamera {
            eye: [0.0, 0.0, 0.0],
            tan_half_fov: 0.5,
            fwd: [0.0, 0.0, 1.0],
            aspect: 2.0,
            right: [1.0, 0.0, 0.0],
            pinhole: 1,
            up: [0.0, 1.0, 0.0],
            sel_count: 0,
            radius: 0.0,
            min_px: 2.0,
            scope_selected: 0,
            axes_min_px: 0.0,
        }
    }

    /// Row-major 3x4 with uniform `scale` and translation `t`.
    fn xf(scale: f32, t: [f32; 3]) -> [f32; 12] {
        [scale, 0.0, 0.0, t[0], 0.0, scale, 0.0, t[1], 0.0, 0.0, scale, t[2]]
    }

    #[test]
    fn axes_have_a_constant_screen_length_at_any_distance_and_scale() {
        let cam = axes_cam();
        let c = OverlayCtx {
            camera: CameraFrame { eye: cam.eye, fwd: cam.fwd, right: cam.right, up: cam.up, tan_half_fov: cam.tan_half_fov },
            ..ctx(CameraProjection::Pinhole)
        };
        let (w, h) = (c.width, c.height);
        assert_eq!(cam.aspect, w as f32 / h as f32);
        let unit = ([-1.0; 3], [1.0; 3]);
        for (z, scale) in [(5.0, 1.0), (50.0, 1.0), (500.0, 3.0), (20.0, 0.1)] {
            // `min_px = 0`: this test pins the length, not the size cull.
            let e = axes_emit(&cam, h, &xf(scale, [0.3, -0.2, z]), unit, 40.0, 0.0, false).expect("in view");
            let o = c.project(e.origin).expect("origin projects");
            for (k, end) in e.ends.iter().enumerate() {
                let p = c.project(end.expect("non-degenerate axis")).expect("end projects");
                let px = (p[0] - o[0]).hypot(p[1] - o[1]);
                // X and Y lie in a plane parallel to the image (exactly 40 px); Z points along
                // the view axis and foreshortens, by design.
                if k < 2 {
                    assert!((px - 40.0).abs() < 1e-2, "z={z} scale={scale} axis {k}: {px} px");
                } else {
                    assert!(px < 40.0, "the view-axis Z arm is foreshortened: {px}");
                }
            }
        }
    }

    #[test]
    fn axes_cull_behind_outside_tiny_and_keep_the_selection() {
        let cam = axes_cam();
        let unit = ([-1.0; 3], [1.0; 3]);
        let tiny = ([-0.001; 3], [0.001; 3]);
        assert!(axes_emit(&cam, 100, &xf(1.0, [0.0, 0.0, -5.0]), unit, 40.0, 2.0, false).is_none(), "behind");
        assert!(axes_emit(&cam, 100, &xf(1.0, [500.0, 0.0, 10.0]), unit, 40.0, 2.0, false).is_none(), "outside");
        assert!(axes_emit(&cam, 100, &xf(1.0, [0.0, 0.0, 400.0]), tiny, 40.0, 2.0, false).is_none(), "sub-pixel");
        let sel = axes_emit(&cam, 100, &xf(1.0, [0.0, 0.0, 400.0]), tiny, 40.0, 2.0, true).expect("selected stays");
        assert!(sel.proj_px < 2.0);
        // Bounds partly on screen (centre just outside the right plane) are kept.
        let edge = axes_emit(&cam, 100, &xf(1.0, [10.6, 0.0, 10.0]), unit, 40.0, 2.0, false);
        assert!(edge.is_some(), "a sphere overlapping the frustum is not culled");
        // Inside the bounds: infinite projected size, never culled by size.
        let inside = axes_emit(&cam, 100, &xf(10.0, [0.0, 0.0, 1.0]), unit, 40.0, 2.0, false).expect("inside");
        assert!(inside.proj_px.is_infinite());
        // A zero-scale axis is dropped, the others stay.
        let mut m = xf(1.0, [0.0, 0.0, 10.0]);
        m[0] = 0.0;
        let e = axes_emit(&cam, 100, &m, unit, 40.0, 2.0, false).expect("in view");
        assert!(e.ends[0].is_none() && e.ends[1].is_some());
    }

    #[test]
    fn axes_provider_requests_the_gpu_source_only_when_enabled() {
        let mut c = ctx(CameraProjection::Pinhole);
        let mut l = OverlayList::default();
        AxesProvider.emit(&c, &mut l);
        assert!(l.gpu_sources().is_empty(), "axes are off by default");
        c.filter.kinds |= OverlayKind::Axes.bit();
        c.filter.axis_px = 1.0e4;
        AxesProvider.emit(&c, &mut l);
        match l.gpu_sources() {
            [GpuSource::Axes { axis_px, .. }] => assert_eq!(*axis_px, *AXIS_PX_RANGE.end()),
            other => panic!("expected one axes source, got {other:?}"),
        }
        assert_eq!(l.styles().len(), 4);
    }

    #[test]
    fn axes_kernel_constants_match_csg_and_the_cpu_mirror() {
        let tm = include_str!("../shaders/tonemap.cu");
        for (name, v) in [
            ("OVL_CSG_INST_VISIBLE", csg_scene::inst_flags::VISIBLE),
            ("OVL_CSG_INST_CROWD_BONE", csg_scene::inst_flags::CROWD_BONE),
            ("OVL_CSG_COMPOUND_UNBOUNDED", csg_core::abi::compound_flags::UNBOUNDED),
            ("OVL_MAX_SELECTED", MAX_SELECTED as u32),
        ] {
            assert!(tm.contains(&format!("#define {name} {v}u")), "{name} != {v}");
        }
        assert!(tm.contains(&format!("#define OVL_AXES_NEAR {AXES_NEAR_M:.2}f")));
        assert!(tm.contains("void ovl_skeletons("));
        assert!(tm.contains("void ovl_adas("));
    }

    #[test]
    fn overlay_kinds_have_seven_distinct_bits_and_labels() {
        assert_eq!(OverlayKind::ALL.len(), 7);
        let mut mask = 0u32;
        for kind in OverlayKind::ALL {
            let bit = kind.bit();
            assert_eq!(bit.count_ones(), 1, "{kind:?} bit must be single-bit");
            assert_eq!(mask & bit, 0, "{kind:?} bit must be distinct");
            mask |= bit;
            assert!(!kind.label().is_empty(), "{kind:?} must have a non-empty label");
        }
        assert_eq!(OverlayKind::Skeletons.bit(), 1 << 2);
        assert_eq!(OverlayKind::Skeletons.label(), "Skeletons");
        assert_eq!(OverlayKind::FlightPath.bit(), 1 << 3);
        assert_eq!(OverlayKind::FlightPath.label(), "Flight Path");
        assert_eq!(OverlayKind::Adas.bit(), 1 << 4);
        assert_eq!(OverlayKind::PedSafety.bit(), 1 << 5);
        assert!(OverlayKind::PedSafety.label().contains("Pedestrian Safety"));
        assert_eq!(OverlayKind::Frustum.bit(), 1 << 6);
        assert!(OverlayKind::Frustum.label().contains("Frustum"));
        assert!(
            !OverlayFilter::default().shows(OverlayKind::Frustum),
            "OverlayKind::Frustum must default to off"
        );
    }

    #[test]
    fn skeleton_provider_requests_gpu_source_only_when_enabled() {
        let mut c = ctx(CameraProjection::Pinhole);
        let mut l = OverlayList::default();
        SkeletonProvider.emit(&c, &mut l);
        assert!(l.gpu_sources().is_empty(), "skeletons are off by default");

        c.filter.kinds |= OverlayKind::Skeletons.bit();
        SkeletonProvider.emit(&c, &mut l);
        match l.gpu_sources() {
            [GpuSource::Skeletons { style_bone, style_joint }] => {
                assert_ne!(style_bone, style_joint);
                assert_eq!(l.styles()[style_bone.0 as usize].width_px, 1.6);
                assert_eq!(
                    l.styles()[style_bone.0 as usize].depth_mode,
                    DepthMode::FadeHidden as u32
                );
                assert_eq!(
                    l.styles()[style_joint.0 as usize].depth_mode,
                    DepthMode::FadeHidden as u32
                );
            }
            other => panic!("expected one skeletons source, got {other:?}"),
        }
        assert_eq!(l.styles().len(), 2);
    }

    #[test]
    fn flight_path_provider_emits_polyline_and_handover_markers_when_enabled() {
        let data = FlightPathOverlayData {
            points: vec![[0.0, 0.0, 5.0], [1.0, 0.0, 6.0], [2.0, 0.5, 7.0]],
            cut_markers: vec![[1.0, 0.0, 6.0]],
            transition_markers: vec![[2.0, 0.5, 7.0]],
        };
        let mut c = ctx(CameraProjection::Pinhole);
        let mut l = OverlayList::default();
        FlightPathProvider { data: &data }.emit(&c, &mut l);
        assert!(l.flatten(&c).is_empty(), "flight path is off by default");

        c.filter.kinds |= OverlayKind::FlightPath.bit();
        FlightPathProvider { data: &data }.emit(&c, &mut l);
        assert_eq!(l.styles().len(), 3, "path + cut + transition styles");
        assert_eq!(l.styles()[0].width_px, 1.8);
        assert_eq!(l.styles()[0].depth_mode, DepthMode::SkipHidden as u32);
        let segs = l.flatten(&c);
        // 3 polyline points -> 2 line segments + 1 cut dot + 1 transition dot = 4 segments.
        assert_eq!(segs.len(), 4);
        for seg in segs {
            assert_eq!(seg.cls, SegmentClass::Path as u32);
        }
    }

    #[test]
    fn sample_flight_path_overlay_samples_points_and_handover_markers() {
        use flight_navigator::fnav_core::{
            Aim, CameraState, Cut, CutEvidence, CutKind, Kinematic, Lens, Segment, Track,
            Transition,
        };
        use glam::Vec3;

        let empty = Track { segments: Vec::new(), looping: false };
        assert_eq!(sample_flight_path_overlay(&empty, None, 64), FlightPathOverlayData::default());

        let k0 = Kinematic {
            state: CameraState::from_look_at(
                Vec3::new(0.0, 4.0, 10.0),
                Vec3::ZERO,
                Vec3::Y,
                Lens::pinhole(35.0),
            ),
            ..Kinematic::default()
        };
        let k1 = Kinematic {
            state: CameraState::from_look_at(
                Vec3::new(10.0, 4.0, 10.0),
                Vec3::ZERO,
                Vec3::Y,
                Lens::pinhole(35.0),
            ),
            ..Kinematic::default()
        };
        let k2 = Kinematic {
            state: CameraState::from_look_at(
                Vec3::new(-12.0, 8.0, 15.0),
                Vec3::ZERO,
                Vec3::Y,
                Lens::pinhole(50.0),
            ),
            ..Kinematic::default()
        };
        let k3 = Kinematic {
            state: CameraState::from_look_at(
                Vec3::new(-4.0, 8.0, 15.0),
                Vec3::ZERO,
                Vec3::Y,
                Lens::pinhole(50.0),
            ),
            ..Kinematic::default()
        };
        let track = Track {
            segments: vec![
                Segment::Transition(Transition::direct(k0, k1, 2.0, Aim::Squad)),
                Segment::Cut(Cut {
                    kind: CutKind::Contrast,
                    score: 0.9,
                    evidence: CutEvidence {
                        metric_a: 45.0,
                        metric_b: 2.0,
                        note: "test cut".to_string(),
                    },
                }),
                Segment::Transition(Transition::direct(k2, k3, 2.0, Aim::Squad)),
            ],
            looping: false,
        };

        assert_eq!(sample_flight_path_overlay(&track, None, 1), FlightPathOverlayData::default());

        let sampled = sample_flight_path_overlay(&track, None, 17);
        assert_eq!(sampled.points.len(), 17);
        assert_eq!(sampled.cut_markers.len(), 1);
        assert_eq!(sampled.transition_markers.len(), 2);
        assert!((sampled.points[0][0] - 0.0).abs() < 1e-3);
        assert!((sampled.points[16][0] - (-4.0)).abs() < 1e-3);
    }

    #[test]
    fn adas_overlay_kind_bit_default_off_and_provider_emits_gpu_source() {
        assert_eq!(OverlayKind::Adas.bit(), 1 << 4);
        assert!(OverlayKind::ALL.contains(&OverlayKind::Adas));

        let default_filter = OverlayFilter::default();
        assert!(
            !default_filter.shows(OverlayKind::Adas),
            "OverlayKind::Adas must default to off"
        );

        let mut list = OverlayList::default();
        let mut c = ctx(CameraProjection::Pinhole);
        c.filter = default_filter;
        let mut prov = AdasProvider;
        prov.emit(&c, &mut list);
        assert!(list.gpu_sources().is_empty());

        c.filter.enabled = true;
        c.filter.kinds |= OverlayKind::Adas.bit();
        list.clear();
        prov.emit(&c, &mut list);
        assert_eq!(list.gpu_sources().len(), 1);
        assert!(matches!(list.gpu_sources()[0], GpuSource::Adas { .. }));
        assert_eq!(list.styles().len(), 4);
    }

    #[test]
    fn ped_safety_overlay_kind_bit_default_off_and_provider_emits_gpu_source() {
        assert_eq!(OverlayKind::PedSafety.bit(), 1 << 5);
        assert!(OverlayKind::ALL.contains(&OverlayKind::PedSafety));
        assert!(include_str!("../shaders/tonemap.cu").contains("void ovl_ped_safety("));

        let default_filter = OverlayFilter::default();
        assert!(
            !default_filter.shows(OverlayKind::PedSafety),
            "OverlayKind::PedSafety must default to off"
        );

        let mut list = OverlayList::default();
        let mut c = ctx(CameraProjection::Pinhole);
        c.filter = default_filter;
        let mut prov = PedSafetyProvider;
        prov.emit(&c, &mut list);
        assert!(list.gpu_sources().is_empty());

        c.filter.enabled = true;
        c.filter.kinds |= OverlayKind::PedSafety.bit();
        list.clear();
        prov.emit(&c, &mut list);
        assert_eq!(list.gpu_sources().len(), 1);
        assert!(matches!(list.gpu_sources()[0], GpuSource::PedSafety { .. }));
        assert_eq!(list.styles().len(), 5);
    }

    #[test]
    fn frustum_wireframe_geometry_and_up_triangle_math() {
        let spec = CameraFrustumSpec {
            eye: [0.0, 2.0, 10.0],
            fwd: [0.0, 0.0, 1.0],
            right: [1.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            tan_half_fov: 0.5,
            aspect: 2.0,
            near_m: 1.0,
            far_m: 4.0,
            role: FrustumRole::Viewpoint,
        };
        let wf = frustum_wireframe(&spec).expect("valid frustum");
        // Near plane at z = 11: nh = 0.5, nw = 1.0.
        assert_eq!(wf.near[0], [-1.0, 2.5, 11.0]); // TL
        assert_eq!(wf.near[1], [1.0, 2.5, 11.0]); // TR
        assert_eq!(wf.near[2], [1.0, 1.5, 11.0]); // BR
        assert_eq!(wf.near[3], [-1.0, 1.5, 11.0]); // BL
        // Far plane at z = 14: fh = 2.0, fw = 4.0.
        assert_eq!(wf.far[0], [-4.0, 4.0, 14.0]); // TL
        assert_eq!(wf.far[1], [4.0, 4.0, 14.0]); // TR
        assert_eq!(wf.far[2], [4.0, 0.0, 14.0]); // BR
        assert_eq!(wf.far[3], [-4.0, 0.0, 14.0]); // BL
        // Up triangle sits strictly above the far top edge (y = 4.0) and centred on x = 0.
        assert!(wf.up_tri[0][1] > 4.0 && wf.up_tri[1][1] > 4.0);
        assert!(wf.up_tri[2][1] > wf.up_tri[0][1]);
        assert!((wf.up_tri[2][0] - 0.0).abs() < 1e-6);
        assert!((wf.up_tri[0][0] + wf.up_tri[1][0]).abs() < 1e-6);

        // Degenerate specs return None.
        assert!(frustum_wireframe(&CameraFrustumSpec { near_m: 0.0, ..spec }).is_none());
        assert!(frustum_wireframe(&CameraFrustumSpec { far_m: 0.5, ..spec }).is_none());
        assert!(frustum_wireframe(&CameraFrustumSpec { tan_half_fov: 0.0, ..spec }).is_none());
        assert!(frustum_wireframe(&CameraFrustumSpec { aspect: f32::NAN, ..spec }).is_none());
    }

    #[test]
    fn frustum_provider_skips_coincident_eye_and_zero_steady_state_allocs() {
        let mut c = ctx(CameraProjection::Pinhole);
        // Viewer eye is at [0, 0, 0] looking along +Z.
        let coincident = CameraFrustumSpec {
            eye: [0.0, 0.0, 0.1], // within FRUSTUM_COINCIDENT_EYE_EPS_M (0.35 m)
            fwd: [0.0, 0.0, 1.0],
            right: [1.0, 0.0, 0.0],
            up: [0.0, 1.0, 0.0],
            tan_half_fov: 0.5,
            aspect: 16.0 / 9.0,
            near_m: 0.5,
            far_m: 2.0,
            role: FrustumRole::Viewpoint,
        };
        let visible_vp = CameraFrustumSpec {
            eye: [0.0, 0.0, 10.0],
            role: FrustumRole::Viewpoint,
            ..coincident
        };
        let visible_kf = CameraFrustumSpec {
            eye: [3.0, 1.0, 14.0],
            role: FrustumRole::Keyframe,
            ..coincident
        };
        let data = FrustumOverlayData {
            frustums: vec![coincident, visible_vp, visible_kf],
        };

        // Default filter has Frustum off -> emits nothing.
        let mut list = OverlayList::default();
        FrustumProvider { data: &data }.emit(&c, &mut list);
        assert!(list.flatten(&c).is_empty());

        c.filter.kinds |= OverlayKind::Frustum.bit();
        let mut caps = None;
        for _ in 0..3 {
            list.clear();
            FrustumProvider { data: &data }.emit(&c, &mut list);
            assert_eq!(list.styles().len(), 2, "one viewpoint style + one keyframe style");
            let segs = list.flatten(&c);
            // 2 non-coincident frustums * (4 near + 4 far + 4 corner rays + 3 up-tri) = 30 segs.
            assert_eq!(segs.len(), 30);
            for seg in segs {
                assert_eq!(seg.cls, SegmentClass::Bounds as u32);
            }
            let now = (
                list.styles.capacity(),
                list.verts.capacity(),
                list.lines.capacity(),
                list.segs.capacity(),
            );
            if let Some(prev) = caps {
                assert_eq!(prev, now, "steady-state FrustumProvider must not allocate");
            }
            caps = Some(now);
        }
    }

    #[test]
    fn build_frustum_overlay_data_collects_viewpoints_and_keyframes() {
        let vp = csg_scene::SceneViewpoint {
            id: "hero".to_string(),
            label: "Hero".to_string(),
            eye: csg_core::math::Vec3::new(0.0, 10.0, -20.0),
            target: csg_core::math::Vec3::new(0.0, 2.0, 0.0),
            vfov_deg: 55.0,
        };
        let kf = crate::flight::lab::ManualKeyframe {
            pos: [12.0, 6.0, 18.0],
            orientation: [0.0, 0.0, 0.0, 1.0],
            focal_mm: 35.0,
        };
        let data = build_frustum_overlay_data(&[vp], &[kf], None);
        assert_eq!(data.frustums.len(), 2);
        assert_eq!(data.frustums[0].role, FrustumRole::Viewpoint);
        assert_eq!(data.frustums[1].role, FrustumRole::Keyframe);
        assert!(frustum_wireframe(&data.frustums[0]).is_some());
        assert!(frustum_wireframe(&data.frustums[1]).is_some());
    }
}
