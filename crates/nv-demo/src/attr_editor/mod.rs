//! Vendored DCC Attribute Editor adapted from `csg-studio` (`sl-panels::attr_grid` ergonomics)
//! with zero private crate dependencies and native [`DemoAnimator`] integration.
//!
//! **What.** Provides [`AttrEditorState`], [`AttrEditorResponse`], [`ATTR_SCHEMA`], and
//! [`render_attr_editor`] — a searchable, filterable, collapsible-group attribute grid over
//! [`DemoSettings`].
//! **Why.** Delivers Maya/Houdini DCC attribute-editor ergonomics (live search, `Modified only`
//! and `Animated only` filters, collapsible groups, modified-from-default dot + 1-click and
//! right-click reset, scrubby numeric labels, right-aligned tabular numeric fields, per-attribute
//! sinusoidal animation toggles, and plain-English tooltips) directly in open-source `nv-demo`.
//! **How.** Declares one static [`ATTR_SCHEMA`] slice backed by zero-allocation direct field
//! accessors on [`DemoSettings`], filters in declaration order, and renders every row via
//! [`widgets::render_attr_row`] inside width-clamped UI rows.
//! **Uses.** `egui`, `egui_phosphor`, `crate::demo_anim`, `crate::renderer`, `crate::ui`.
//! **Used by.** `crate::ui` (`DockTab::Attributes`).

mod widgets;

use std::collections::HashSet;

use egui::{Align, Color32, Layout, RichText, Sense, Ui};
use egui_phosphor::regular as ic;

use crate::demo_anim::{DemoAnimator, EXPOSURE_RANGE};
use crate::renderer::{DemoSettings, FRACTAL_LABELS, MAX_SATELLITES, OMM_LABELS, SKY_LABELS};
use crate::ui::{
    FONT_BASE, FONT_MONO, FONT_SMALL, ROW_H, active_accent_tint, allocate_clamped_ui,
};

/// Typed widget metadata for one [`DemoSettings`] attribute row.
#[derive(Clone, Copy, Debug)]
pub enum AttrKind {
    /// Bounded floating-point slider + tabular numeric readout.
    Float {
        /// Minimum allowed value.
        min: f32,
        /// Maximum allowed value.
        max: f32,
        /// Drag scrub step size.
        step: f32,
        /// Fixed decimal places shown in the readout.
        decimals: usize,
        /// Unit suffix (e.g. `" deg"`, `" m"`, or `""`).
        suffix: &'static str,
        /// Uses logarithmic slider response for multi-decade epsilons.
        logarithmic: bool,
    },
    /// Bounded unsigned integer slider + tabular readout.
    Uint {
        /// Minimum allowed integer.
        min: u32,
        /// Maximum allowed integer.
        max: u32,
        /// Unit suffix.
        suffix: &'static str,
    },
    /// Boolean toggle checkbox.
    Bool,
    /// Discrete choice backed by a `u32` index into `labels`.
    Enum {
        /// Human-readable option labels indexed from `0`.
        labels: &'static [&'static str],
    },
    /// 3-component floating-point vector (`X / Y / Z`) with color-coded axis chips.
    Vec3 {
        /// Per-axis minimum.
        min: f32,
        /// Per-axis maximum.
        max: f32,
        /// Drag scrub step size.
        step: f32,
        /// Fixed decimal places.
        decimals: usize,
        /// Unit suffix.
        suffix: &'static str,
    },
}

/// Typed snapshot value read from or written to [`DemoSettings`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AttrValue {
    /// Scalar `f32`.
    Float(f32),
    /// Scalar `u32`.
    Uint(u32),
    /// Boolean flag.
    Bool(bool),
    /// Enum index.
    Enum(u32),
    /// 3-element float vector.
    Vec3([f32; 3]),
}

/// Static schema entry describing one attribute in [`DemoSettings`].
#[derive(Clone, Copy)]
pub struct AttrSpec {
    /// Stable unique key (matches [`crate::demo_anim::ANIM_PARAMS`] when animatable).
    pub key: &'static str,
    /// Concise display label in the left column.
    pub label: &'static str,
    /// Collapsible section group name.
    pub group: &'static str,
    /// Plain-English tooltip describing visual/runtime impact.
    pub tooltip: &'static str,
    /// Control type and range metadata.
    pub kind: AttrKind,
    /// Optional [`DemoAnimator`] key enabling the per-row sine animation toggle.
    pub anim_key: Option<&'static str>,
    /// Context visibility predicate (bypassed when a search query is active so users can always
    /// discover inactive-mode parameters).
    pub visible_when: fn(&DemoSettings) -> bool,
}

fn always(_: &DemoSettings) -> bool {
    true
}
fn is_mandelbulb(s: &DemoSettings) -> bool {
    s.fractal_kind == 0
}
fn is_mandelbulb_julia(s: &DemoSettings) -> bool {
    s.fractal_kind == 0 && s.bulb_julia
}
fn is_mandelbox(s: &DemoSettings) -> bool {
    s.fractal_kind == 1
}
fn is_kifs(s: &DemoSettings) -> bool {
    s.fractal_kind == 2
}
fn is_sat_on(s: &DemoSettings) -> bool {
    s.sat_on
}
fn is_sat_uv_mesh(s: &DemoSettings) -> bool {
    s.sat_on && !s.glass_analytic
}
fn is_sky_clouds(s: &DemoSettings) -> bool {
    s.sky_mode == 0 || s.sky_mode == 1
}
fn is_sky_softbox(s: &DemoSettings) -> bool {
    s.sky_mode == 2
}
fn is_sky_nebula(s: &DemoSettings) -> bool {
    s.sky_mode == 3
}
fn is_sky_grid(s: &DemoSettings) -> bool {
    s.sky_mode == 4
}
fn is_bloom_on(s: &DemoSettings) -> bool {
    s.bloom_on
}

/// Complete ordered schema of all editable scene, fractal, material, lighting, environment, and
/// optical attributes in `nv-demo`.
pub const ATTR_SCHEMA: &[AttrSpec] = &[
    // --- Hero SDF Fractal ---
    AttrSpec {
        key: "fractal_kind",
        label: "Formula",
        group: "Hero SDF Fractal",
        tooltip: "Selects the analytical custom-primitive SDF formula ray-marched on GPU.",
        kind: AttrKind::Enum {
            labels: &FRACTAL_LABELS,
        },
        anim_key: None,
        visible_when: always,
    },
    AttrSpec {
        key: "bulb_power",
        label: "Bulb Power",
        group: "Hero SDF Fractal",
        tooltip: "Spherical trigonometric exponent of the 3D Mandelbulb (classic = 8.0).",
        kind: AttrKind::Float {
            min: 2.0,
            max: 16.0,
            step: 0.05,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("bulb_power"),
        visible_when: is_mandelbulb,
    },
    AttrSpec {
        key: "bulb_iter",
        label: "Bulb Iterations",
        group: "Hero SDF Fractal",
        tooltip: "Maximum escape-time iterations for the Mandelbulb distance estimator.",
        kind: AttrKind::Uint {
            min: 2,
            max: 24,
            suffix: "",
        },
        anim_key: None,
        visible_when: is_mandelbulb,
    },
    AttrSpec {
        key: "bulb_bailout",
        label: "Bulb Bailout",
        group: "Hero SDF Fractal",
        tooltip: "Escape radius threshold before terminating the Mandelbulb iteration loop.",
        kind: AttrKind::Float {
            min: 2.0,
            max: 32.0,
            step: 0.1,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("bulb_bailout"),
        visible_when: is_mandelbulb,
    },
    AttrSpec {
        key: "bulb_julia",
        label: "Julia Mode",
        group: "Hero SDF Fractal",
        tooltip: "Replaces the position-dependent c term with the constant Julia vector below.",
        kind: AttrKind::Bool,
        anim_key: None,
        visible_when: is_mandelbulb,
    },
    AttrSpec {
        key: "bulb_c",
        label: "Julia Constant",
        group: "Hero SDF Fractal",
        tooltip: "3D Julia constant vector c used when Julia Mode is enabled.",
        kind: AttrKind::Vec3 {
            min: -1.5,
            max: 1.5,
            step: 0.01,
            decimals: 3,
            suffix: "",
        },
        anim_key: Some("bulb_c"),
        visible_when: is_mandelbulb_julia,
    },
    AttrSpec {
        key: "box_scale",
        label: "Box Scale",
        group: "Hero SDF Fractal",
        tooltip: "Mandelbox fold scaling factor (negative values create classic inversions).",
        kind: AttrKind::Float {
            min: -3.5,
            max: 3.5,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("box_scale"),
        visible_when: is_mandelbox,
    },
    AttrSpec {
        key: "box_iter",
        label: "Box Iterations",
        group: "Hero SDF Fractal",
        tooltip: "Maximum folding iterations for the Mandelbox distance estimator.",
        kind: AttrKind::Uint {
            min: 3,
            max: 24,
            suffix: "",
        },
        anim_key: None,
        visible_when: is_mandelbox,
    },
    AttrSpec {
        key: "box_fold",
        label: "Box Fold Limit",
        group: "Hero SDF Fractal",
        tooltip: "Axis reflection box-fold half-extent applied on every iteration.",
        kind: AttrKind::Float {
            min: 0.2,
            max: 2.2,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("box_fold"),
        visible_when: is_mandelbox,
    },
    AttrSpec {
        key: "box_min_r",
        label: "Sphere Min R",
        group: "Hero SDF Fractal",
        tooltip: "Inner sphere-fold clamping radius for Mandelbox inversion.",
        kind: AttrKind::Float {
            min: 0.05,
            max: 1.2,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("box_min_r"),
        visible_when: is_mandelbox,
    },
    AttrSpec {
        key: "box_fixed_r",
        label: "Sphere Fixed R",
        group: "Hero SDF Fractal",
        tooltip: "Outer sphere-fold inversion radius for Mandelbox.",
        kind: AttrKind::Float {
            min: 0.4,
            max: 2.5,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("box_fixed_r"),
        visible_when: is_mandelbox,
    },
    AttrSpec {
        key: "kifs_scale",
        label: "KIFS Scale",
        group: "Hero SDF Fractal",
        tooltip: "Kaleidoscopic IFS contraction factor per octahedral fold.",
        kind: AttrKind::Float {
            min: 1.3,
            max: 3.5,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("kifs_scale"),
        visible_when: is_kifs,
    },
    AttrSpec {
        key: "kifs_iter",
        label: "KIFS Iterations",
        group: "Hero SDF Fractal",
        tooltip: "Number of octahedral kaleidoscopic symmetry folds.",
        kind: AttrKind::Uint {
            min: 2,
            max: 24,
            suffix: "",
        },
        anim_key: None,
        visible_when: is_kifs,
    },
    AttrSpec {
        key: "kifs_rot1",
        label: "Fold Rot Y",
        group: "Hero SDF Fractal",
        tooltip: "Per-iteration Y-axis rotation applied between KIFS folds (degrees).",
        kind: AttrKind::Float {
            min: -180.0,
            max: 180.0,
            step: 0.5,
            decimals: 1,
            suffix: " deg",
            logarithmic: false,
        },
        anim_key: Some("kifs_rot1"),
        visible_when: is_kifs,
    },
    AttrSpec {
        key: "kifs_rot2",
        label: "Fold Rot X",
        group: "Hero SDF Fractal",
        tooltip: "Per-iteration X-axis rotation applied between KIFS folds (degrees).",
        kind: AttrKind::Float {
            min: -180.0,
            max: 180.0,
            step: 0.5,
            decimals: 1,
            suffix: " deg",
            logarithmic: false,
        },
        anim_key: Some("kifs_rot2"),
        visible_when: is_kifs,
    },
    AttrSpec {
        key: "kifs_offset",
        label: "Fold Offset",
        group: "Hero SDF Fractal",
        tooltip: "3D folding vertex offset vector for the KIFS octahedron.",
        kind: AttrKind::Vec3 {
            min: 0.1,
            max: 2.0,
            step: 0.01,
            decimals: 2,
            suffix: "",
        },
        anim_key: Some("kifs_offset"),
        visible_when: is_kifs,
    },
    AttrSpec {
        key: "kifs_thickness",
        label: "Bevel Thick",
        group: "Hero SDF Fractal",
        tooltip: "Strut bevel thickness of the folded KIFS octahedron.",
        kind: AttrKind::Float {
            min: 0.005,
            max: 0.25,
            step: 0.002,
            decimals: 3,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("kifs_thickness"),
        visible_when: is_kifs,
    },
    // --- Detail & Shading ---
    AttrSpec {
        key: "detail_eps",
        label: "Detail Eps",
        group: "Detail & Shading",
        tooltip: "Cone-traced SDF hit threshold; smaller values resolve finer tendrils.",
        kind: AttrKind::Float {
            min: 0.00005,
            max: 0.005,
            step: 0.00002,
            decimals: 5,
            suffix: "",
            logarithmic: true,
        },
        anim_key: Some("detail_eps"),
        visible_when: always,
    },
    AttrSpec {
        key: "fudge",
        label: "Step Fudge",
        group: "Detail & Shading",
        tooltip: "Sphere-trace relaxation multiplier (< 1 prevents overshooting steep folds).",
        kind: AttrKind::Float {
            min: 0.3,
            max: 1.1,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("fudge"),
        visible_when: always,
    },
    AttrSpec {
        key: "norm_eps",
        label: "Normal Eps",
        group: "Detail & Shading",
        tooltip: "Tetrahedral finite-difference epsilon for analytic surface normals.",
        kind: AttrKind::Float {
            min: 0.00005,
            max: 0.005,
            step: 0.00002,
            decimals: 5,
            suffix: "",
            logarithmic: true,
        },
        anim_key: Some("norm_eps"),
        visible_when: always,
    },
    AttrSpec {
        key: "march_steps",
        label: "March Steps",
        group: "Detail & Shading",
        tooltip: "Maximum GPU sphere-trace steps per ray inside the fractal AABB.",
        kind: AttrKind::Uint {
            min: 32,
            max: 320,
            suffix: "",
        },
        anim_key: None,
        visible_when: always,
    },
    AttrSpec {
        key: "metallic",
        label: "Metallic",
        group: "Detail & Shading",
        tooltip: "GGX conductor vs dielectric blend on the hero fractal surface.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 1.0,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("metallic"),
        visible_when: always,
    },
    AttrSpec {
        key: "roughness",
        label: "Roughness",
        group: "Detail & Shading",
        tooltip: "Microfacet GGX roughness of the hero fractal surface.",
        kind: AttrKind::Float {
            min: 0.02,
            max: 0.95,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("roughness"),
        visible_when: always,
    },
    AttrSpec {
        key: "trap_scale",
        label: "Trap Scale",
        group: "Detail & Shading",
        tooltip: "Spatial frequency of the cosine orbit-trap albedo coloring.",
        kind: AttrKind::Float {
            min: 0.1,
            max: 3.0,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("trap_scale"),
        visible_when: always,
    },
    AttrSpec {
        key: "palette_shift",
        label: "Palette Shift",
        group: "Detail & Shading",
        tooltip: "Phase rotation through the fractal orbit-trap cosine palette.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 1.0,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("palette_shift"),
        visible_when: always,
    },
    // --- Transform & Spin ---
    AttrSpec {
        key: "fractal_translate",
        label: "Translate",
        group: "Transform & Spin",
        tooltip: "Hero fractal world-space offset [X, Y, Z] in metres.",
        kind: AttrKind::Vec3 {
            min: -3.0,
            max: 3.0,
            step: 0.02,
            decimals: 2,
            suffix: " m",
        },
        anim_key: Some("fractal_translate"),
        visible_when: always,
    },
    AttrSpec {
        key: "rot_x",
        label: "Rotate X",
        group: "Transform & Spin",
        tooltip: "Hero fractal Euler X rotation (degrees).",
        kind: AttrKind::Float {
            min: -180.0,
            max: 180.0,
            step: 0.5,
            decimals: 1,
            suffix: " deg",
            logarithmic: false,
        },
        anim_key: Some("rot_x"),
        visible_when: always,
    },
    AttrSpec {
        key: "rot_y",
        label: "Rotate Y",
        group: "Transform & Spin",
        tooltip: "Hero fractal Euler Y rotation (degrees).",
        kind: AttrKind::Float {
            min: -180.0,
            max: 180.0,
            step: 0.5,
            decimals: 1,
            suffix: " deg",
            logarithmic: false,
        },
        anim_key: Some("rot_y"),
        visible_when: always,
    },
    AttrSpec {
        key: "rot_z",
        label: "Rotate Z",
        group: "Transform & Spin",
        tooltip: "Hero fractal Euler Z rotation (degrees).",
        kind: AttrKind::Float {
            min: -180.0,
            max: 180.0,
            step: 0.5,
            decimals: 1,
            suffix: " deg",
            logarithmic: false,
        },
        anim_key: Some("rot_z"),
        visible_when: always,
    },
    AttrSpec {
        key: "obj_scale",
        label: "Scale",
        group: "Transform & Spin",
        tooltip: "Uniform world-space scale of the hero fractal.",
        kind: AttrKind::Float {
            min: 0.2,
            max: 2.5,
            step: 0.01,
            decimals: 2,
            suffix: "x",
            logarithmic: false,
        },
        anim_key: Some("obj_scale"),
        visible_when: always,
    },
    AttrSpec {
        key: "auto_rotate",
        label: "Auto-Rotate",
        group: "Transform & Spin",
        tooltip: "Continuously spins the hero fractal around +Y.",
        kind: AttrKind::Bool,
        anim_key: None,
        visible_when: always,
    },
    AttrSpec {
        key: "rotate_speed",
        label: "Spin Speed",
        group: "Transform & Spin",
        tooltip: "Hero fractal Y-spin angular rate (degrees per second).",
        kind: AttrKind::Float {
            min: -90.0,
            max: 90.0,
            step: 0.5,
            decimals: 1,
            suffix: " deg/s",
            logarithmic: false,
        },
        anim_key: Some("rotate_speed"),
        visible_when: always,
    },
    // --- Stage Floor ---
    AttrSpec {
        key: "floor_rough",
        label: "Roughness",
        group: "Scratched Metal Floor",
        tooltip: "Base GGX roughness of the brushed/scratched stage floor.",
        kind: AttrKind::Float {
            min: 0.03,
            max: 0.85,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("floor_rough"),
        visible_when: always,
    },
    AttrSpec {
        key: "floor_scratch",
        label: "Scratches",
        group: "Scratched Metal Floor",
        tooltip: "Intensity of procedural brushed-metal micro-scratches.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 1.5,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("floor_scratch"),
        visible_when: always,
    },
    AttrSpec {
        key: "floor_scale",
        label: "Pattern Scale",
        group: "Scratched Metal Floor",
        tooltip: "Spatial scale of the procedural floor panel and scratch pattern.",
        kind: AttrKind::Float {
            min: 0.3,
            max: 5.0,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("floor_scale"),
        visible_when: always,
    },
    AttrSpec {
        key: "floor_metal",
        label: "Metallic",
        group: "Scratched Metal Floor",
        tooltip: "Metallic reflectance of the stage floor.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 1.0,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("floor_metal"),
        visible_when: always,
    },
    // --- Satellites, Glass & OMM Halo ---
    AttrSpec {
        key: "omm_mode",
        label: "OMM Halo",
        group: "Satellites & OMM Halo",
        tooltip: "Dual-GAS Opacity Micro-Map benchmark: Off, Hardware OMM, or Any-Hit.",
        kind: AttrKind::Enum {
            labels: &OMM_LABELS,
        },
        anim_key: None,
        visible_when: always,
    },
    AttrSpec {
        key: "neon_on",
        label: "Neon Ring",
        group: "Satellites & OMM Halo",
        tooltip: "Emissive pulsing neon accent torus ring around the stage.",
        kind: AttrKind::Bool,
        anim_key: None,
        visible_when: always,
    },
    AttrSpec {
        key: "sat_on",
        label: "Glass Satellites",
        group: "Satellites & OMM Halo",
        tooltip: "Enables orbiting refractive dielectric glass spheres.",
        kind: AttrKind::Bool,
        anim_key: None,
        visible_when: always,
    },
    AttrSpec {
        key: "sat_count",
        label: "Count",
        group: "Satellites & OMM Halo",
        tooltip: "Number of orbiting glass spheres (0..=24).",
        kind: AttrKind::Uint {
            min: 0,
            max: MAX_SATELLITES as u32,
            suffix: "",
        },
        anim_key: None,
        visible_when: is_sat_on,
    },
    AttrSpec {
        key: "sat_orbit",
        label: "Orbit Motion",
        group: "Satellites & OMM Halo",
        tooltip: "Continuously orbits the glass satellites around the hero fractal.",
        kind: AttrKind::Bool,
        anim_key: None,
        visible_when: is_sat_on,
    },
    AttrSpec {
        key: "sat_orbit_speed",
        label: "Orbit Speed",
        group: "Satellites & OMM Halo",
        tooltip: "Orbital angular velocity multiplier for the glass satellites.",
        kind: AttrKind::Float {
            min: -3.0,
            max: 3.0,
            step: 0.02,
            decimals: 2,
            suffix: "x",
            logarithmic: false,
        },
        anim_key: Some("sat_orbit_speed"),
        visible_when: is_sat_on,
    },
    AttrSpec {
        key: "glass_analytic",
        label: "Analytic Spheres",
        group: "Satellites & OMM Halo",
        tooltip: "Use exact custom-primitive ray-sphere intersection instead of UV triangle meshes.",
        kind: AttrKind::Bool,
        anim_key: None,
        visible_when: is_sat_on,
    },
    AttrSpec {
        key: "sat_u_segs",
        label: "UV Longitude",
        group: "Satellites & OMM Halo",
        tooltip: "Longitude segments when Analytic Spheres is off.",
        kind: AttrKind::Uint {
            min: 8,
            max: 64,
            suffix: "",
        },
        anim_key: None,
        visible_when: is_sat_uv_mesh,
    },
    AttrSpec {
        key: "sat_v_segs",
        label: "UV Latitude",
        group: "Satellites & OMM Halo",
        tooltip: "Latitude segments when Analytic Spheres is off.",
        kind: AttrKind::Uint {
            min: 6,
            max: 48,
            suffix: "",
        },
        anim_key: None,
        visible_when: is_sat_uv_mesh,
    },
    AttrSpec {
        key: "glass_ior",
        label: "Glass IOR",
        group: "Satellites & OMM Halo",
        tooltip: "Index of refraction for dielectric glass satellites (crown glass = 1.52).",
        kind: AttrKind::Float {
            min: 1.05,
            max: 2.40,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("glass_ior"),
        visible_when: is_sat_on,
    },
    AttrSpec {
        key: "glass_absorb",
        label: "Absorption",
        group: "Satellites & OMM Halo",
        tooltip: "Beer-Lambert volumetric tint density inside the glass spheres.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 6.0,
            step: 0.05,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("glass_absorb"),
        visible_when: is_sat_on,
    },
    AttrSpec {
        key: "glass_rough",
        label: "Glass Rough",
        group: "Satellites & OMM Halo",
        tooltip: "Microfacet roughness of the glass refraction and reflection lobes.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 0.35,
            step: 0.005,
            decimals: 3,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("glass_rough"),
        visible_when: is_sat_on,
    },
    // --- Sky & Lighting ---
    AttrSpec {
        key: "sky_mode",
        label: "Sky Preset",
        group: "Sky & Lighting",
        tooltip: "Procedural HDR environment map driving direct and indirect lighting.",
        kind: AttrKind::Enum {
            labels: &SKY_LABELS,
        },
        anim_key: None,
        visible_when: always,
    },
    AttrSpec {
        key: "sun_azimuth",
        label: "Sun Azimuth",
        group: "Sky & Lighting",
        tooltip: "Horizontal sun compass angle around the stage (degrees).",
        kind: AttrKind::Float {
            min: -180.0,
            max: 180.0,
            step: 0.5,
            decimals: 1,
            suffix: " deg",
            logarithmic: false,
        },
        anim_key: Some("sun_azimuth"),
        visible_when: always,
    },
    AttrSpec {
        key: "sun_elevation",
        label: "Sun Elevation",
        group: "Sky & Lighting",
        tooltip: "Sun altitude above the horizon (degrees).",
        kind: AttrKind::Float {
            min: 2.0,
            max: 88.0,
            step: 0.5,
            decimals: 1,
            suffix: " deg",
            logarithmic: false,
        },
        anim_key: Some("sun_elevation"),
        visible_when: always,
    },
    AttrSpec {
        key: "sun_intensity",
        label: "Sun Intensity",
        group: "Sky & Lighting",
        tooltip: "Direct directional sun radiance multiplier.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 6.0,
            step: 0.05,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("sun_intensity"),
        visible_when: always,
    },
    AttrSpec {
        key: "sky_intensity",
        label: "Sky Intensity",
        group: "Sky & Lighting",
        tooltip: "Ambient HDR sky dome radiance multiplier.",
        kind: AttrKind::Float {
            min: 0.1,
            max: 2.5,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("sky_intensity"),
        visible_when: always,
    },
    AttrSpec {
        key: "horizon_haze",
        label: "Horizon Haze",
        group: "Sky & Lighting",
        tooltip: "Atmospheric horizon scattering density.",
        kind: AttrKind::Float {
            min: 0.2,
            max: 2.5,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("horizon_haze"),
        visible_when: always,
    },
    AttrSpec {
        key: "exposure",
        label: "Exposure",
        group: "Sky & Lighting",
        tooltip: "Linear exposure multiplier applied before ACES / scRGB tonemapping.",
        kind: AttrKind::Float {
            min: *EXPOSURE_RANGE.start(),
            max: *EXPOSURE_RANGE.end(),
            step: 0.02,
            decimals: 2,
            suffix: " EV",
            logarithmic: true,
        },
        anim_key: Some("exposure"),
        visible_when: always,
    },
    // --- Environment (per sky_mode) ---
    AttrSpec {
        key: "env_cloud_cover",
        label: "Cloud Cover",
        group: "Environment",
        tooltip: "Sky coverage fraction for procedural cumulus clouds.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 1.0,
            step: 0.01,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_cloud_cover"),
        visible_when: is_sky_clouds,
    },
    AttrSpec {
        key: "env_cloud_density",
        label: "Cloud Density",
        group: "Environment",
        tooltip: "Optical thickness of procedural sky clouds.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 2.0,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_cloud_density"),
        visible_when: is_sky_clouds,
    },
    AttrSpec {
        key: "env_softbox_power",
        label: "Softbox Power",
        group: "Environment",
        tooltip: "Luminance multiplier of the Studio Softbox light panels.",
        kind: AttrKind::Float {
            min: 0.2,
            max: 3.0,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_softbox_power"),
        visible_when: is_sky_softbox,
    },
    AttrSpec {
        key: "env_softbox_softness",
        label: "Softbox Feather",
        group: "Environment",
        tooltip: "Edge feathering width of the Studio Softbox panels.",
        kind: AttrKind::Float {
            min: 0.02,
            max: 0.5,
            step: 0.005,
            decimals: 3,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_softbox_softness"),
        visible_when: is_sky_softbox,
    },
    AttrSpec {
        key: "env_nebula_density",
        label: "Nebula Density",
        group: "Environment",
        tooltip: "Volumetric glow intensity of the Deep Nebula backdrop.",
        kind: AttrKind::Float {
            min: 0.2,
            max: 2.5,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_nebula_density"),
        visible_when: is_sky_nebula,
    },
    AttrSpec {
        key: "env_nebula_contrast",
        label: "Nebula Contrast",
        group: "Environment",
        tooltip: "Exponent shaping the nebula emission filaments.",
        kind: AttrKind::Float {
            min: 0.5,
            max: 3.0,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_nebula_contrast"),
        visible_when: is_sky_nebula,
    },
    AttrSpec {
        key: "env_nebula_dust",
        label: "Nebula Dust",
        group: "Environment",
        tooltip: "Dark dust-lane absorption strength across the nebula.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 3.0,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_nebula_dust"),
        visible_when: is_sky_nebula,
    },
    AttrSpec {
        key: "env_nebula_scale",
        label: "Nebula Scale",
        group: "Environment",
        tooltip: "Spatial noise frequency of the nebula clouds.",
        kind: AttrKind::Float {
            min: 0.5,
            max: 4.0,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_nebula_scale"),
        visible_when: is_sky_nebula,
    },
    AttrSpec {
        key: "env_star_density",
        label: "Star Density",
        group: "Environment",
        tooltip: "Density of pinpoint stars in the Deep Nebula sky.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 2.0,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_star_density"),
        visible_when: is_sky_nebula,
    },
    AttrSpec {
        key: "env_star_brightness",
        label: "Star Glow",
        group: "Environment",
        tooltip: "Peak intensity of procedural stars.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 4.0,
            step: 0.05,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_star_brightness"),
        visible_when: is_sky_nebula,
    },
    AttrSpec {
        key: "env_grid_glow",
        label: "Grid Glow",
        group: "Environment",
        tooltip: "Emissive brightness of the Cyber Grid dome lines.",
        kind: AttrKind::Float {
            min: 0.1,
            max: 3.0,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_grid_glow"),
        visible_when: is_sky_grid,
    },
    AttrSpec {
        key: "env_grid_density",
        label: "Grid Density",
        group: "Environment",
        tooltip: "Angular frequency of Cyber Grid wireframe bands.",
        kind: AttrKind::Float {
            min: 4.0,
            max: 32.0,
            step: 0.25,
            decimals: 1,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("env_grid_density"),
        visible_when: is_sky_grid,
    },
    // --- Lens & cuFFT Bloom ---
    AttrSpec {
        key: "aperture",
        label: "Lens Aperture",
        group: "Lens & cuFFT Bloom",
        tooltip: "Thin-lens Depth of Field aperture radius (0.0 = pinhole sharp).",
        kind: AttrKind::Float {
            min: 0.0,
            max: 0.12,
            step: 0.001,
            decimals: 3,
            suffix: " m",
            logarithmic: false,
        },
        anim_key: Some("aperture"),
        visible_when: always,
    },
    AttrSpec {
        key: "focus_dist",
        label: "Focus Distance",
        group: "Lens & cuFFT Bloom",
        tooltip: "Thin-lens focal plane distance from the camera eye (metres).",
        kind: AttrKind::Float {
            min: 0.5,
            max: 12.0,
            step: 0.05,
            decimals: 2,
            suffix: " m",
            logarithmic: false,
        },
        anim_key: Some("focus_dist"),
        visible_when: always,
    },
    AttrSpec {
        key: "bloom_on",
        label: "cuFFT Bloom",
        group: "Lens & cuFFT Bloom",
        tooltip: "Enables 2D optical diffraction starburst bloom via cuFFT on GPU.",
        kind: AttrKind::Bool,
        anim_key: None,
        visible_when: always,
    },
    AttrSpec {
        key: "bloom_threshold",
        label: "Threshold",
        group: "Lens & cuFFT Bloom",
        tooltip: "Minimum HDR luminance extracted into the diffraction bloom pass.",
        kind: AttrKind::Float {
            min: 0.2,
            max: 5.0,
            step: 0.05,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("bloom_threshold"),
        visible_when: is_bloom_on,
    },
    AttrSpec {
        key: "bloom_intensity",
        label: "Intensity",
        group: "Lens & cuFFT Bloom",
        tooltip: "Additive blend strength of the cuFFT diffraction bloom pass.",
        kind: AttrKind::Float {
            min: 0.0,
            max: 2.0,
            step: 0.02,
            decimals: 2,
            suffix: "",
            logarithmic: false,
        },
        anim_key: Some("bloom_intensity"),
        visible_when: is_bloom_on,
    },
    AttrSpec {
        key: "bloom_blades",
        label: "Aperture Blades",
        group: "Lens & cuFFT Bloom",
        tooltip: "Diaphragm blade count controlling diffraction starburst spike symmetry.",
        kind: AttrKind::Uint {
            min: 4,
            max: 12,
            suffix: "",
        },
        anim_key: None,
        visible_when: is_bloom_on,
    },
];

/// Reads the current value of `key` from `s`.
pub fn get_attr(s: &DemoSettings, key: &str) -> Option<AttrValue> {
    Some(match key {
        "fractal_kind" => AttrValue::Enum(s.fractal_kind),
        "bulb_power" => AttrValue::Float(s.bulb_power),
        "bulb_iter" => AttrValue::Uint(s.bulb_iter),
        "bulb_bailout" => AttrValue::Float(s.bulb_bailout),
        "bulb_julia" => AttrValue::Bool(s.bulb_julia),
        "bulb_c" => AttrValue::Vec3(s.bulb_c),
        "box_scale" => AttrValue::Float(s.box_scale),
        "box_iter" => AttrValue::Uint(s.box_iter),
        "box_fold" => AttrValue::Float(s.box_fold),
        "box_min_r" => AttrValue::Float(s.box_min_r),
        "box_fixed_r" => AttrValue::Float(s.box_fixed_r),
        "kifs_scale" => AttrValue::Float(s.kifs_scale),
        "kifs_iter" => AttrValue::Uint(s.kifs_iter),
        "kifs_rot1" => AttrValue::Float(s.kifs_rot1),
        "kifs_rot2" => AttrValue::Float(s.kifs_rot2),
        "kifs_offset" => AttrValue::Vec3(s.kifs_offset),
        "kifs_thickness" => AttrValue::Float(s.kifs_thickness),
        "detail_eps" => AttrValue::Float(s.detail_eps),
        "fudge" => AttrValue::Float(s.fudge),
        "norm_eps" => AttrValue::Float(s.norm_eps),
        "march_steps" => AttrValue::Uint(s.march_steps),
        "metallic" => AttrValue::Float(s.metallic),
        "roughness" => AttrValue::Float(s.roughness),
        "trap_scale" => AttrValue::Float(s.trap_scale),
        "palette_shift" => AttrValue::Float(s.palette_shift),
        "fractal_translate" => AttrValue::Vec3(s.fractal_translate),
        "rot_x" => AttrValue::Float(s.rot_x),
        "rot_y" => AttrValue::Float(s.rot_y),
        "rot_z" => AttrValue::Float(s.rot_z),
        "obj_scale" => AttrValue::Float(s.obj_scale),
        "auto_rotate" => AttrValue::Bool(s.auto_rotate),
        "rotate_speed" => AttrValue::Float(s.rotate_speed),
        "floor_rough" => AttrValue::Float(s.floor_rough),
        "floor_scratch" => AttrValue::Float(s.floor_scratch),
        "floor_scale" => AttrValue::Float(s.floor_scale),
        "floor_metal" => AttrValue::Float(s.floor_metal),
        "omm_mode" => AttrValue::Enum(s.omm_mode),
        "neon_on" => AttrValue::Bool(s.neon_on),
        "sat_on" => AttrValue::Bool(s.sat_on),
        "sat_count" => AttrValue::Uint(s.sat_count),
        "sat_orbit" => AttrValue::Bool(s.sat_orbit),
        "sat_orbit_speed" => AttrValue::Float(s.sat_orbit_speed),
        "glass_analytic" => AttrValue::Bool(s.glass_analytic),
        "sat_u_segs" => AttrValue::Uint(s.sat_u_segs),
        "sat_v_segs" => AttrValue::Uint(s.sat_v_segs),
        "glass_ior" => AttrValue::Float(s.glass_ior),
        "glass_absorb" => AttrValue::Float(s.glass_absorb),
        "glass_rough" => AttrValue::Float(s.glass_rough),
        "sky_mode" => AttrValue::Enum(s.sky_mode),
        "sun_azimuth" => AttrValue::Float(s.sun_azimuth),
        "sun_elevation" => AttrValue::Float(s.sun_elevation),
        "sun_intensity" => AttrValue::Float(s.sun_intensity),
        "sky_intensity" => AttrValue::Float(s.sky_intensity),
        "horizon_haze" => AttrValue::Float(s.horizon_haze),
        "exposure" => AttrValue::Float(s.exposure),
        "env_cloud_cover" => AttrValue::Float(s.env.cloud_cover),
        "env_cloud_density" => AttrValue::Float(s.env.cloud_density),
        "env_softbox_power" => AttrValue::Float(s.env.softbox_power),
        "env_softbox_softness" => AttrValue::Float(s.env.softbox_softness),
        "env_nebula_density" => AttrValue::Float(s.env.nebula_density),
        "env_nebula_contrast" => AttrValue::Float(s.env.nebula_contrast),
        "env_nebula_dust" => AttrValue::Float(s.env.nebula_dust),
        "env_nebula_scale" => AttrValue::Float(s.env.nebula_scale),
        "env_star_density" => AttrValue::Float(s.env.star_density),
        "env_star_brightness" => AttrValue::Float(s.env.star_brightness),
        "env_grid_glow" => AttrValue::Float(s.env.grid_glow),
        "env_grid_density" => AttrValue::Float(s.env.grid_density),
        "aperture" => AttrValue::Float(s.aperture),
        "focus_dist" => AttrValue::Float(s.focus_dist),
        "bloom_on" => AttrValue::Bool(s.bloom_on),
        "bloom_threshold" => AttrValue::Float(s.bloom_threshold),
        "bloom_intensity" => AttrValue::Float(s.bloom_intensity),
        "bloom_blades" => AttrValue::Uint(s.bloom_blades),
        _ => return None,
    })
}

/// Writes `val` to field `key` on `s`, clamping floats/ints to valid bounds when finite.
pub fn set_attr(s: &mut DemoSettings, key: &str, val: AttrValue) -> bool {
    match (key, val) {
        ("fractal_kind", AttrValue::Enum(v)) => s.fractal_kind = v.min(2),
        ("bulb_power", AttrValue::Float(v)) if v.is_finite() => s.bulb_power = v.clamp(2.0, 16.0),
        ("bulb_iter", AttrValue::Uint(v)) => s.bulb_iter = v.clamp(2, 24),
        ("bulb_bailout", AttrValue::Float(v)) if v.is_finite() => {
            s.bulb_bailout = v.clamp(2.0, 32.0)
        }
        ("bulb_julia", AttrValue::Bool(v)) => s.bulb_julia = v,
        ("bulb_c", AttrValue::Vec3(v)) if v.iter().all(|x| x.is_finite()) => {
            s.bulb_c = v.map(|x| x.clamp(-1.5, 1.5))
        }
        ("box_scale", AttrValue::Float(v)) if v.is_finite() => s.box_scale = v.clamp(-3.5, 3.5),
        ("box_iter", AttrValue::Uint(v)) => s.box_iter = v.clamp(3, 24),
        ("box_fold", AttrValue::Float(v)) if v.is_finite() => s.box_fold = v.clamp(0.2, 2.2),
        ("box_min_r", AttrValue::Float(v)) if v.is_finite() => s.box_min_r = v.clamp(0.05, 1.2),
        ("box_fixed_r", AttrValue::Float(v)) if v.is_finite() => s.box_fixed_r = v.clamp(0.4, 2.5),
        ("kifs_scale", AttrValue::Float(v)) if v.is_finite() => s.kifs_scale = v.clamp(1.3, 3.5),
        ("kifs_iter", AttrValue::Uint(v)) => s.kifs_iter = v.clamp(2, 24),
        ("kifs_rot1", AttrValue::Float(v)) if v.is_finite() => s.kifs_rot1 = v.clamp(-180.0, 180.0),
        ("kifs_rot2", AttrValue::Float(v)) if v.is_finite() => s.kifs_rot2 = v.clamp(-180.0, 180.0),
        ("kifs_offset", AttrValue::Vec3(v)) if v.iter().all(|x| x.is_finite()) => {
            s.kifs_offset = v.map(|x| x.clamp(0.1, 2.0))
        }
        ("kifs_thickness", AttrValue::Float(v)) if v.is_finite() => {
            s.kifs_thickness = v.clamp(0.005, 0.25)
        }
        ("detail_eps", AttrValue::Float(v)) if v.is_finite() => {
            s.detail_eps = v.clamp(0.00005, 0.005)
        }
        ("fudge", AttrValue::Float(v)) if v.is_finite() => s.fudge = v.clamp(0.3, 1.1),
        ("norm_eps", AttrValue::Float(v)) if v.is_finite() => s.norm_eps = v.clamp(0.00005, 0.005),
        ("march_steps", AttrValue::Uint(v)) => s.march_steps = v.clamp(32, 320),
        ("metallic", AttrValue::Float(v)) if v.is_finite() => s.metallic = v.clamp(0.0, 1.0),
        ("roughness", AttrValue::Float(v)) if v.is_finite() => s.roughness = v.clamp(0.02, 0.95),
        ("trap_scale", AttrValue::Float(v)) if v.is_finite() => s.trap_scale = v.clamp(0.1, 3.0),
        ("palette_shift", AttrValue::Float(v)) if v.is_finite() => {
            s.palette_shift = v.clamp(0.0, 1.0)
        }
        ("fractal_translate", AttrValue::Vec3(v)) if v.iter().all(|x| x.is_finite()) => {
            s.fractal_translate = v.map(|x| x.clamp(-3.0, 3.0))
        }
        ("rot_x", AttrValue::Float(v)) if v.is_finite() => s.rot_x = v.clamp(-180.0, 180.0),
        ("rot_y", AttrValue::Float(v)) if v.is_finite() => s.rot_y = v.clamp(-180.0, 180.0),
        ("rot_z", AttrValue::Float(v)) if v.is_finite() => s.rot_z = v.clamp(-180.0, 180.0),
        ("obj_scale", AttrValue::Float(v)) if v.is_finite() => s.obj_scale = v.clamp(0.2, 2.5),
        ("auto_rotate", AttrValue::Bool(v)) => s.auto_rotate = v,
        ("rotate_speed", AttrValue::Float(v)) if v.is_finite() => {
            s.rotate_speed = v.clamp(-90.0, 90.0)
        }
        ("floor_rough", AttrValue::Float(v)) if v.is_finite() => {
            s.floor_rough = v.clamp(0.03, 0.85)
        }
        ("floor_scratch", AttrValue::Float(v)) if v.is_finite() => {
            s.floor_scratch = v.clamp(0.0, 1.5)
        }
        ("floor_scale", AttrValue::Float(v)) if v.is_finite() => s.floor_scale = v.clamp(0.3, 5.0),
        ("floor_metal", AttrValue::Float(v)) if v.is_finite() => s.floor_metal = v.clamp(0.0, 1.0),
        ("omm_mode", AttrValue::Enum(v)) => s.omm_mode = v.min(2),
        ("neon_on", AttrValue::Bool(v)) => s.neon_on = v,
        ("sat_on", AttrValue::Bool(v)) => s.sat_on = v,
        ("sat_count", AttrValue::Uint(v)) => s.sat_count = v.min(MAX_SATELLITES as u32),
        ("sat_orbit", AttrValue::Bool(v)) => s.sat_orbit = v,
        ("sat_orbit_speed", AttrValue::Float(v)) if v.is_finite() => {
            s.sat_orbit_speed = v.clamp(-3.0, 3.0)
        }
        ("glass_analytic", AttrValue::Bool(v)) => s.glass_analytic = v,
        ("sat_u_segs", AttrValue::Uint(v)) => s.sat_u_segs = v.clamp(8, 64),
        ("sat_v_segs", AttrValue::Uint(v)) => s.sat_v_segs = v.clamp(6, 48),
        ("glass_ior", AttrValue::Float(v)) if v.is_finite() => s.glass_ior = v.clamp(1.05, 2.40),
        ("glass_absorb", AttrValue::Float(v)) if v.is_finite() => {
            s.glass_absorb = v.clamp(0.0, 6.0)
        }
        ("glass_rough", AttrValue::Float(v)) if v.is_finite() => {
            s.glass_rough = v.clamp(0.0, 0.35)
        }
        ("sky_mode", AttrValue::Enum(v)) => s.sky_mode = v.min(4),
        ("sun_azimuth", AttrValue::Float(v)) if v.is_finite() => {
            s.sun_azimuth = v.clamp(-180.0, 180.0)
        }
        ("sun_elevation", AttrValue::Float(v)) if v.is_finite() => {
            s.sun_elevation = v.clamp(2.0, 88.0)
        }
        ("sun_intensity", AttrValue::Float(v)) if v.is_finite() => {
            s.sun_intensity = v.clamp(0.0, 6.0)
        }
        ("sky_intensity", AttrValue::Float(v)) if v.is_finite() => {
            s.sky_intensity = v.clamp(0.1, 2.5)
        }
        ("horizon_haze", AttrValue::Float(v)) if v.is_finite() => {
            s.horizon_haze = v.clamp(0.2, 2.5)
        }
        ("exposure", AttrValue::Float(v)) if v.is_finite() => {
            s.exposure = v.clamp(*EXPOSURE_RANGE.start(), *EXPOSURE_RANGE.end())
        }
        ("env_cloud_cover", AttrValue::Float(v)) if v.is_finite() => {
            s.env.cloud_cover = v.clamp(0.0, 1.0)
        }
        ("env_cloud_density", AttrValue::Float(v)) if v.is_finite() => {
            s.env.cloud_density = v.clamp(0.0, 2.0)
        }
        ("env_softbox_power", AttrValue::Float(v)) if v.is_finite() => {
            s.env.softbox_power = v.clamp(0.2, 3.0)
        }
        ("env_softbox_softness", AttrValue::Float(v)) if v.is_finite() => {
            s.env.softbox_softness = v.clamp(0.02, 0.5)
        }
        ("env_nebula_density", AttrValue::Float(v)) if v.is_finite() => {
            s.env.nebula_density = v.clamp(0.2, 2.5)
        }
        ("env_nebula_contrast", AttrValue::Float(v)) if v.is_finite() => {
            s.env.nebula_contrast = v.clamp(0.5, 3.0)
        }
        ("env_nebula_dust", AttrValue::Float(v)) if v.is_finite() => {
            s.env.nebula_dust = v.clamp(0.0, 3.0)
        }
        ("env_nebula_scale", AttrValue::Float(v)) if v.is_finite() => {
            s.env.nebula_scale = v.clamp(0.5, 4.0)
        }
        ("env_star_density", AttrValue::Float(v)) if v.is_finite() => {
            s.env.star_density = v.clamp(0.0, 2.0)
        }
        ("env_star_brightness", AttrValue::Float(v)) if v.is_finite() => {
            s.env.star_brightness = v.clamp(0.0, 4.0)
        }
        ("env_grid_glow", AttrValue::Float(v)) if v.is_finite() => {
            s.env.grid_glow = v.clamp(0.1, 3.0)
        }
        ("env_grid_density", AttrValue::Float(v)) if v.is_finite() => {
            s.env.grid_density = v.clamp(4.0, 32.0)
        }
        ("aperture", AttrValue::Float(v)) if v.is_finite() => s.aperture = v.clamp(0.0, 0.12),
        ("focus_dist", AttrValue::Float(v)) if v.is_finite() => s.focus_dist = v.clamp(0.5, 12.0),
        ("bloom_on", AttrValue::Bool(v)) => s.bloom_on = v,
        ("bloom_threshold", AttrValue::Float(v)) if v.is_finite() => {
            s.bloom_threshold = v.clamp(0.2, 5.0)
        }
        ("bloom_intensity", AttrValue::Float(v)) if v.is_finite() => {
            s.bloom_intensity = v.clamp(0.0, 2.0)
        }
        ("bloom_blades", AttrValue::Uint(v)) => s.bloom_blades = v.clamp(4, 12),
        _ => return false,
    }
    true
}

/// Returns `true` when `key`'s value in `s` differs from `defaults`.
pub fn is_attr_modified(s: &DemoSettings, defaults: &DemoSettings, key: &str) -> bool {
    match (get_attr(s, key), get_attr(defaults, key)) {
        (Some(AttrValue::Float(a)), Some(AttrValue::Float(b))) => (a - b).abs() > 1e-6,
        (Some(AttrValue::Vec3(a)), Some(AttrValue::Vec3(b))) => {
            (a[0] - b[0]).abs() > 1e-6 || (a[1] - b[1]).abs() > 1e-6 || (a[2] - b[2]).abs() > 1e-6
        }
        (Some(a), Some(b)) => a != b,
        _ => false,
    }
}

/// Resets `key` in `s` back to its default value.
pub fn reset_attr(s: &mut DemoSettings, defaults: &DemoSettings, key: &str) -> bool {
    get_attr(defaults, key).is_some_and(|v| set_attr(s, key, v))
}

/// Persistent UI state for the DCC Attribute Editor (search query, filter toggles, and collapsed
/// group names).
#[derive(Clone, Debug, Default)]
pub struct AttrEditorState {
    /// Case-insensitive substring filter over label, key, group, and tooltip.
    pub search: String,
    /// When `true`, shows only attributes whose base value differs from [`DemoSettings::default`].
    pub modified_only: bool,
    /// When `true`, shows only attributes currently armed in [`DemoAnimator`].
    pub animated_only: bool,
    collapsed_groups: HashSet<String>,
}

impl AttrEditorState {
    /// Returns `true` when `group` is currently expanded.
    #[inline]
    pub fn is_group_open(&self, group: &str) -> bool {
        !self.collapsed_groups.contains(group)
    }

    /// Toggles the open/collapsed state of `group`.
    pub fn toggle_group(&mut self, group: &str) {
        if !self.collapsed_groups.remove(group) {
            self.collapsed_groups.insert(group.to_owned());
        }
    }
}

/// Frame summary returned by [`render_attr_editor`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttrEditorResponse {
    /// `true` when at least one base parameter or animation toggle changed this frame.
    pub changed: bool,
    /// Total count of attributes currently differing from defaults.
    pub modified_count: usize,
}

fn spec_matches_query(spec: &AttrSpec, query_lc: &str) -> bool {
    if query_lc.is_empty() {
        return true;
    }
    spec.label.to_ascii_lowercase().contains(query_lc)
        || spec.key.to_ascii_lowercase().contains(query_lc)
        || spec.group.to_ascii_lowercase().contains(query_lc)
        || spec.tooltip.to_ascii_lowercase().contains(query_lc)
}

/// Renders the vendored DCC Attribute Editor over `base` settings, showing live animated values
/// from `live` and letting the user toggle per-attribute sinusoidal animation on `anim`.
pub fn render_attr_editor(
    ui: &mut Ui,
    id_salt: &str,
    base: &mut DemoSettings,
    live: &DemoSettings,
    anim: &mut DemoAnimator,
    state: &mut AttrEditorState,
) -> AttrEditorResponse {
    let defaults = DemoSettings::default();
    let mut changed = false;
    let total_modified = ATTR_SCHEMA
        .iter()
        .filter(|s| is_attr_modified(base, &defaults, s.key))
        .count();
    let total_animated = anim.active.len();

    // 1. Compact search / modified / animated / reset toolbar (strictly width-clamped).
    let bar_w = ui.available_width().max(1.0);
    let bar_h = ROW_H + 6.0;
    allocate_clamped_ui(
        ui,
        egui::vec2(bar_w, bar_h),
        Layout::left_to_right(Align::Center),
        |ui| {
            let gap = 3.0;
            ui.spacing_mut().item_spacing.x = gap;
            let clear_w = if state.search.is_empty() {
                0.0
            } else {
                20.0 + gap
            };
            let btn_w = 22.0;
            let edit_w = (bar_w - clear_w - btn_w * 3.0 - gap * 3.0).max(48.0);

            ui.add_sized(
                [edit_w, bar_h - 2.0],
                egui::TextEdit::singleline(&mut state.search)
                    .hint_text(format!("{} Filter attributes...", ic::MAGNIFYING_GLASS)),
            )
            .on_hover_text("Filter attributes by name, group, or description.");

            if !state.search.is_empty()
                && ui
                    .add_sized(
                        [20.0, bar_h - 2.0],
                        egui::Button::new(RichText::new(ic::X).size(FONT_MONO))
                            .min_size(egui::vec2(20.0, bar_h - 2.0)),
                    )
                    .on_hover_text("Clear attribute filter")
                    .clicked()
            {
                state.search.clear();
            }

            let mut mod_btn = egui::Button::new(RichText::new(ic::FUNNEL).size(FONT_BASE))
                .min_size(egui::vec2(btn_w, bar_h - 2.0));
            if state.modified_only {
                mod_btn = mod_btn
                    .fill(active_accent_tint(ui))
                    .stroke(egui::Stroke::new(1.0, ui.visuals().selection.stroke.color));
            }
            if ui
                .add_sized([btn_w, bar_h - 2.0], mod_btn)
                .on_hover_text(format!(
                    "Show only modified attributes ({total_modified} modified)"
                ))
                .clicked()
            {
                state.modified_only = !state.modified_only;
            }

            let mut anim_btn = egui::Button::new(RichText::new(ic::WAVE_SINE).size(FONT_BASE))
                .min_size(egui::vec2(btn_w, bar_h - 2.0));
            if state.animated_only {
                anim_btn = anim_btn
                    .fill(active_accent_tint(ui))
                    .stroke(egui::Stroke::new(1.0, ui.visuals().selection.stroke.color));
            }
            if ui
                .add_sized([btn_w, bar_h - 2.0], anim_btn)
                .on_hover_text(format!(
                    "Show only animated attributes ({total_animated} armed)"
                ))
                .clicked()
            {
                state.animated_only = !state.animated_only;
            }

            if ui
                .add_enabled(
                    total_modified > 0,
                    egui::Button::new(
                        RichText::new(ic::ARROW_COUNTER_CLOCKWISE).size(FONT_BASE),
                    )
                    .min_size(egui::vec2(btn_w, bar_h - 2.0)),
                )
                .on_hover_text("Reset all modified attributes back to defaults")
                .clicked()
            {
                for spec in ATTR_SCHEMA {
                    if is_attr_modified(base, &defaults, spec.key)
                        && reset_attr(base, &defaults, spec.key)
                    {
                        changed = true;
                    }
                }
            }
        },
    );
    ui.add_space(3.0);

    // 2. Group schema entries in declaration order (zero-alloc over small static group set).
    let query_lc = state.search.trim().to_ascii_lowercase();
    let mut group_order: Vec<&'static str> = Vec::with_capacity(12);
    for spec in ATTR_SCHEMA {
        if !group_order.contains(&spec.group) {
            group_order.push(spec.group);
        }
    }

    let mut any_visible = false;
    let accent_dot = ui.visuals().selection.stroke.color;
    let weak_col = ui.visuals().weak_text_color();

    ui.push_id(id_salt, |ui| {
        for group in group_order {
            let group_specs: Vec<&AttrSpec> = ATTR_SCHEMA
                .iter()
                .filter(|s| {
                    s.group == group
                        && (!query_lc.is_empty() || (s.visible_when)(base))
                        && spec_matches_query(s, &query_lc)
                        && (!state.modified_only || is_attr_modified(base, &defaults, s.key))
                        && (!state.animated_only
                            || s.anim_key.is_some_and(|k| anim.is_active(k)))
                })
                .collect();
            if group_specs.is_empty() {
                continue;
            }
            any_visible = true;
            let group_mod = group_specs
                .iter()
                .filter(|s| is_attr_modified(base, &defaults, s.key))
                .count();
            let group_anim = group_specs
                .iter()
                .filter(|s| s.anim_key.is_some_and(|k| anim.is_active(k)))
                .count();
            let open = !query_lc.is_empty()
                || state.modified_only
                || state.animated_only
                || state.is_group_open(group);

            // Collapsible group header bar.
            let hdr_w = ui.available_width().max(1.0);
            let hdr_h = ROW_H + 4.0;
            let (rect, resp) = ui.allocate_exact_size(egui::vec2(hdr_w, hdr_h), Sense::click());
            if ui.is_rect_visible(rect) {
                let bg = if resp.hovered() {
                    ui.visuals().widgets.hovered.bg_fill
                } else {
                    ui.visuals().faint_bg_color
                };
                ui.painter()
                    .rect_filled(rect, egui::CornerRadius::same(2), bg);
                let caret = if open {
                    ic::CARET_DOWN
                } else {
                    ic::CARET_RIGHT
                };
                let mut x = rect.min.x + 5.0;
                let cy = rect.center().y;
                let caret_galley = ui.painter().layout_no_wrap(
                    caret.to_owned(),
                    egui::FontId::proportional(FONT_SMALL),
                    weak_col,
                );
                ui.painter().galley(
                    egui::pos2(x, cy - caret_galley.size().y * 0.5),
                    caret_galley,
                    weak_col,
                );
                x += 13.0;
                let title_col = ui.visuals().strong_text_color();
                let title_galley = ui.painter().layout_no_wrap(
                    group.to_owned(),
                    egui::FontId::proportional(FONT_BASE),
                    title_col,
                );
                ui.painter().galley(
                    egui::pos2(x, cy - title_galley.size().y * 0.5),
                    title_galley,
                    title_col,
                );
                let mut rx = rect.max.x - 6.0;
                if group_anim > 0 {
                    let badge = format!("{} {group_anim}", ic::WAVE_SINE);
                    let g = ui.painter().layout_no_wrap(
                        badge,
                        egui::FontId::monospace(FONT_SMALL),
                        Color32::from_rgb(130, 210, 255),
                    );
                    rx -= g.size().x;
                    ui.painter().galley(
                        egui::pos2(rx, cy - g.size().y * 0.5),
                        g,
                        Color32::from_rgb(130, 210, 255),
                    );
                    rx -= 6.0;
                }
                if group_mod > 0 {
                    let badge = format!("{group_mod} mod");
                    let g = ui.painter().layout_no_wrap(
                        badge,
                        egui::FontId::monospace(FONT_SMALL),
                        accent_dot,
                    );
                    rx -= g.size().x;
                    ui.painter()
                        .galley(egui::pos2(rx, cy - g.size().y * 0.5), g, accent_dot);
                }
            }
            if resp.clicked() && query_lc.is_empty() && !state.modified_only && !state.animated_only
            {
                state.toggle_group(group);
            }
            if open {
                ui.add_space(2.0);
                for spec in group_specs {
                    if widgets::render_attr_row(ui, spec, base, live, &defaults, anim) {
                        changed = true;
                    }
                }
                ui.add_space(4.0);
            } else {
                ui.add_space(2.0);
            }
        }
    });

    if !any_visible {
        ui.add_space(4.0);
        let msg = if state.animated_only && total_animated == 0 {
            "No animated attributes armed — click the wave button on any float row."
        } else if state.modified_only && total_modified == 0 {
            "All attributes are at default values."
        } else {
            "No attributes match the active filter."
        };
        ui.label(RichText::new(msg).small().color(weak_col));
    }

    let modified_count = if changed {
        ATTR_SCHEMA
            .iter()
            .filter(|s| is_attr_modified(base, &defaults, s.key))
            .count()
    } else {
        total_modified
    };
    AttrEditorResponse {
        changed,
        modified_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo_anim::anim_range;

    #[test]
    fn every_schema_key_round_trips_and_anim_keys_exist_in_animator() {
        let defaults = DemoSettings::default();
        let mut s = defaults;
        for spec in ATTR_SCHEMA {
            let v = get_attr(&s, spec.key)
                .unwrap_or_else(|| panic!("missing get_attr for `{}`", spec.key));
            assert!(
                set_attr(&mut s, spec.key, v),
                "set_attr failed for `{}`",
                spec.key
            );
            assert!(
                !is_attr_modified(&s, &defaults, spec.key),
                "round-trip marked `{}` modified",
                spec.key
            );
            if let Some(ak) = spec.anim_key {
                assert!(
                    anim_range(ak).is_some(),
                    "schema `{}` references unknown DemoAnimator key `{ak}`",
                    spec.key
                );
            }
        }
    }

    #[test]
    fn modify_and_reset_tracks_modified_state_accurately() {
        let defaults = DemoSettings::default();
        let mut s = defaults;
        assert!(set_attr(&mut s, "bulb_power", AttrValue::Float(11.5)));
        assert!(is_attr_modified(&s, &defaults, "bulb_power"));
        assert!((s.bulb_power - 11.5).abs() < 1e-6);
        assert!(reset_attr(&mut s, &defaults, "bulb_power"));
        assert!(!is_attr_modified(&s, &defaults, "bulb_power"));
        assert!((s.bulb_power - defaults.bulb_power).abs() < 1e-6);
    }

    #[test]
    fn non_finite_float_edits_are_rejected() {
        let defaults = DemoSettings::default();
        let mut s = defaults;
        assert!(!set_attr(&mut s, "exposure", AttrValue::Float(f32::NAN)));
        assert!(!set_attr(
            &mut s,
            "exposure",
            AttrValue::Float(f32::INFINITY)
        ));
        assert_eq!(s.exposure, defaults.exposure);
    }
}
