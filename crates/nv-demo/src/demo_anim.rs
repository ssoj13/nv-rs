//! Sinusoidal parameter animator ("Demo Mode") for float and vector attributes in
//! [`DemoSettings`].
//!
//! **What.** Maintains a set of armed parameter keys (`active`), global period `period_s`,
//! amplitude multiplier `amp`, and `playing`/`enabled` switches, evaluating
//! `clamp(base + 0.10 * (max - min) * amp * sin(2*pi*t / period_s), min, max)` onto a cloned
//! [`DemoSettings`] each frame.
//! **Why.** Keeps [`DemoSettings`] as the user's editable base values so enabling/disabling
//! animation or dragging sliders never overwrites or loses the center of oscillation.
//! **How.** One `anim_params!` table is the Single Source of Truth for every animatable key,
//! display label, `[min, max]` range, and field accessor, preventing drift between the animator
//! and the Attribute Editor UI.
//! **Uses.** `std::collections::BTreeSet`, `crate::renderer::DemoSettings`.
//! **Used by.** `crate::main`, `crate::ui`, `crate::attr_editor`, `crate::viewport_toolbar`.

use std::collections::BTreeSet;
use std::f32::consts::TAU;
use std::ops::RangeInclusive;

use crate::renderer::DemoSettings;

/// Exposure multiplier range shared by the viewport toolbar `EV` box, the Attribute Editor
/// slider, and the animator clamp so widgets and oscillation never fight.
pub const EXPOSURE_RANGE: RangeInclusive<f32> = 0.05..=8.0;

/// One animatable [`DemoSettings`] parameter: its stable key, human-readable label, and
/// `[min, max]` clamp range shared with the UI slider.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnimParam {
    /// Stable parameter key used by [`DemoAnimator::active`] and `attr_editor`.
    pub key: &'static str,
    /// Human-readable label shown in the Play/Animation popover.
    pub label: &'static str,
    /// Lower oscillation clamp bound.
    pub min: f32,
    /// Upper oscillation clamp bound.
    pub max: f32,
}

/// Returns the `[min, max]` range of `key`, or `None` if `key` is not animatable.
pub fn anim_range(key: &str) -> Option<RangeInclusive<f32>> {
    ANIM_PARAMS
        .iter()
        .find(|p| p.key == key)
        .map(|p| p.min..=p.max)
}

/// Returns the human-readable label of `key`, falling back to `key` itself.
pub fn anim_label(key: &str) -> &str {
    ANIM_PARAMS
        .iter()
        .find(|p| p.key == key)
        .map_or(key, |p| p.label)
}

/// Sinusoidal attribute animator preserving editable base [`DemoSettings`].
#[derive(Clone, Debug)]
pub struct DemoAnimator {
    /// Master playback toggle (also shared with the Play/Pause toolbar button and `Space`).
    pub playing: bool,
    /// Enables sinusoidal attribute offsets when `playing` is also `true`.
    pub enabled: bool,
    /// Full sine cycle period in seconds (`0.5..=60.0`).
    pub period_s: f32,
    /// Amplitude multiplier (`0.0..=3.0`, where `1.0` = `±10%` of the parameter range).
    pub amp: f32,
    /// Set of armed attribute keys currently oscillating.
    pub active: BTreeSet<String>,
    /// Accumulated playback clock in seconds (not mutated when paused).
    pub time_s: f64,
}

impl Default for DemoAnimator {
    fn default() -> Self {
        Self {
            playing: false,
            enabled: false,
            period_s: 8.0,
            amp: 1.0,
            active: BTreeSet::new(),
            time_s: 0.0,
        }
    }
}

impl DemoAnimator {
    /// Returns `true` when sinusoidal attribute animation is actively advancing and applying
    /// offsets to at least one armed key.
    #[inline]
    pub fn is_running(&self) -> bool {
        self.playing && self.enabled && !self.active.is_empty()
    }

    /// Returns `true` when `key` is armed in the active animation set.
    #[inline]
    pub fn is_active(&self, key: &str) -> bool {
        self.active.contains(key)
    }

    /// Arms or disarms `key`. Unknown keys are ignored (with a debug assertion to flag typos)
    /// so `active` never holds a stale key that silently does nothing.
    pub fn toggle(&mut self, key: &str) {
        if !self.active.remove(key) {
            let known = anim_range(key).is_some();
            debug_assert!(known, "unknown DemoAnimator key `{key}`");
            if !known {
                return;
            }
            self.active.insert(key.to_owned());
            if !self.enabled {
                self.enabled = true;
                self.time_s = 0.0;
            }
            self.playing = true;
        }
    }

    /// Disarms every animated attribute without touching `base` settings.
    pub fn clear(&mut self) {
        self.active.clear();
    }

    /// Toggles master playback (`Space` or Play button); if resuming with nothing animated,
    /// enables `enabled` (when keys are armed) or `auto_rotate` so Play always yields motion.
    pub fn toggle_play(&mut self, settings: &mut DemoSettings) {
        let next = !self.playing;
        self.playing = next;
        if next
            && !settings.auto_rotate
            && !(settings.sat_on && settings.sat_orbit)
            && !self.enabled
        {
            if !self.active.is_empty() {
                self.enabled = true;
            } else {
                settings.auto_rotate = true;
            }
        }
    }

    /// Advances the sinusoidal clock by `dt` seconds while [`Self::is_running`] holds.
    pub fn tick(&mut self, dt: f32) {
        if self.is_running() && dt.is_finite() && dt > 0.0 {
            self.time_s += f64::from(dt);
        }
    }

    /// Evaluates sinusoidal offsets for all armed parameters onto a copy of `base`.
    pub fn apply(&self, base: &DemoSettings) -> DemoSettings {
        if !self.is_running() {
            return *base;
        }
        let mut out = *base;
        let period = self.period_s.max(0.1);
        let phase = TAU * ((self.time_s as f32) / period);
        for key in &self.active {
            apply_key(&mut out, key, phase, self.amp);
        }
        out
    }
}

fn anim_f32(val: &mut f32, amp: f32, phase: f32, min: f32, max: f32) {
    let excursion = 0.10 * (max - min) * amp;
    *val = (*val + excursion * phase.sin()).clamp(min, max);
}

fn anim_vec3(v: &mut [f32; 3], amp: f32, phase: f32, min: f32, max: f32) {
    let excursion = 0.10 * (max - min) * amp;
    let offsets = [0.0, TAU / 3.0, 2.0 * TAU / 3.0];
    for (item, off) in v.iter_mut().zip(offsets) {
        *item = (*item + excursion * (phase + off).sin()).clamp(min, max);
    }
}

/// Generates [`ANIM_PARAMS`] and `apply_key` from ONE table so keys, labels, `DemoSettings`
/// fields, and clamp ranges cannot drift apart.
macro_rules! anim_params {
    ($($key:literal, $label:literal => $anim:ident($($field:ident).+), $min:expr, $max:expr;)*) => {
        /// Every animatable key with its label and range (SSOT for animator and UI).
        pub const ANIM_PARAMS: &[AnimParam] = &[$(AnimParam {
            key: $key,
            label: $label,
            min: $min,
            max: $max,
        }),*];

        fn apply_key(s: &mut DemoSettings, key: &str, phase: f32, amp: f32) -> bool {
            match key {
                $($key => $anim(&mut s.$($field).+, amp, phase, $min, $max),)*
                _ => return false,
            }
            true
        }
    };
}

anim_params! {
    // Mandelbulb
    "bulb_power", "Bulb Power" => anim_f32(bulb_power), 2.0, 16.0;
    "bulb_bailout", "Bulb Bailout" => anim_f32(bulb_bailout), 2.0, 32.0;
    "bulb_c", "Julia Constant" => anim_vec3(bulb_c), -1.5, 1.5;
    // Mandelbox
    "box_scale", "Box Scale" => anim_f32(box_scale), -3.5, 3.5;
    "box_fold", "Box Fold" => anim_f32(box_fold), 0.2, 2.2;
    "box_min_r", "Box Min R" => anim_f32(box_min_r), 0.05, 1.2;
    "box_fixed_r", "Box Fixed R" => anim_f32(box_fixed_r), 0.4, 2.5;
    // KIFS Octahedron
    "kifs_scale", "KIFS Scale" => anim_f32(kifs_scale), 1.3, 3.5;
    "kifs_rot1", "KIFS Fold Rot Y" => anim_f32(kifs_rot1), -180.0, 180.0;
    "kifs_rot2", "KIFS Fold Rot X" => anim_f32(kifs_rot2), -180.0, 180.0;
    "kifs_offset", "KIFS Offset" => anim_vec3(kifs_offset), 0.1, 2.0;
    "kifs_thickness", "KIFS Thickness" => anim_f32(kifs_thickness), 0.005, 0.25;
    // Detail & Shading
    "detail_eps", "Detail Epsilon" => anim_f32(detail_eps), 0.00005, 0.005;
    "fudge", "Step Fudge" => anim_f32(fudge), 0.3, 1.1;
    "norm_eps", "Normal Epsilon" => anim_f32(norm_eps), 0.00005, 0.005;
    "metallic", "Metallic" => anim_f32(metallic), 0.0, 1.0;
    "roughness", "Roughness" => anim_f32(roughness), 0.02, 0.95;
    "trap_scale", "Trap Scale" => anim_f32(trap_scale), 0.1, 3.0;
    "palette_shift", "Palette Shift" => anim_f32(palette_shift), 0.0, 1.0;
    // Transform & Spin
    "fractal_translate", "Translate" => anim_vec3(fractal_translate), -3.0, 3.0;
    "rot_x", "Rotate X" => anim_f32(rot_x), -180.0, 180.0;
    "rot_y", "Rotate Y" => anim_f32(rot_y), -180.0, 180.0;
    "rot_z", "Rotate Z" => anim_f32(rot_z), -180.0, 180.0;
    "obj_scale", "Scale" => anim_f32(obj_scale), 0.2, 2.5;
    "rotate_speed", "Spin Speed" => anim_f32(rotate_speed), -90.0, 90.0;
    // Floor
    "floor_rough", "Floor Roughness" => anim_f32(floor_rough), 0.03, 0.85;
    "floor_scratch", "Floor Scratches" => anim_f32(floor_scratch), 0.0, 1.5;
    "floor_scale", "Floor Pattern Scale" => anim_f32(floor_scale), 0.3, 5.0;
    "floor_metal", "Floor Metallic" => anim_f32(floor_metal), 0.0, 1.0;
    // Satellites & Glass
    "sat_orbit_speed", "Orbit Speed" => anim_f32(sat_orbit_speed), -3.0, 3.0;
    "glass_ior", "Glass IOR" => anim_f32(glass_ior), 1.05, 2.40;
    "glass_absorb", "Glass Absorption" => anim_f32(glass_absorb), 0.0, 6.0;
    "glass_rough", "Glass Roughness" => anim_f32(glass_rough), 0.0, 0.35;
    // Sky & Lighting
    "sky_intensity", "Sky Intensity" => anim_f32(sky_intensity), 0.1, 2.5;
    "horizon_haze", "Horizon Haze" => anim_f32(horizon_haze), 0.2, 2.5;
    "sun_azimuth", "Sun Azimuth" => anim_f32(sun_azimuth), -180.0, 180.0;
    "sun_elevation", "Sun Elevation" => anim_f32(sun_elevation), 2.0, 88.0;
    "sun_intensity", "Sun Intensity" => anim_f32(sun_intensity), 0.0, 6.0;
    // Environment (per sky_mode)
    "env_cloud_cover", "Cloud Cover" => anim_f32(env.cloud_cover), 0.0, 1.0;
    "env_cloud_density", "Cloud Density" => anim_f32(env.cloud_density), 0.0, 2.0;
    "env_softbox_power", "Softbox Power" => anim_f32(env.softbox_power), 0.2, 3.0;
    "env_softbox_softness", "Softbox Softness" => anim_f32(env.softbox_softness), 0.02, 0.5;
    "env_nebula_density", "Nebula Density" => anim_f32(env.nebula_density), 0.2, 2.5;
    "env_nebula_contrast", "Nebula Contrast" => anim_f32(env.nebula_contrast), 0.5, 3.0;
    "env_nebula_dust", "Nebula Dust" => anim_f32(env.nebula_dust), 0.0, 3.0;
    "env_nebula_scale", "Nebula Scale" => anim_f32(env.nebula_scale), 0.5, 4.0;
    "env_star_density", "Star Density" => anim_f32(env.star_density), 0.0, 2.0;
    "env_star_brightness", "Star Brightness" => anim_f32(env.star_brightness), 0.0, 4.0;
    "env_grid_glow", "Grid Glow" => anim_f32(env.grid_glow), 0.1, 3.0;
    "env_grid_density", "Grid Density" => anim_f32(env.grid_density), 4.0, 32.0;
    // Exposure, Lens DoF, Bloom, Split, DLSS
    "exposure", "Exposure" => anim_f32(exposure), *EXPOSURE_RANGE.start(), *EXPOSURE_RANGE.end();
    "aperture", "Lens Aperture" => anim_f32(aperture), 0.0, 0.12;
    "focus_dist", "Focus Distance" => anim_f32(focus_dist), 0.5, 12.0;
    "bloom_threshold", "Bloom Threshold" => anim_f32(bloom_threshold), 0.2, 5.0;
    "bloom_intensity", "Bloom Intensity" => anim_f32(bloom_intensity), 0.0, 2.0;
    "split_x", "Split Divider" => anim_f32(split_x), 0.05, 0.95;
    "dlss_sharpness", "DLSS Sharpness" => anim_f32(dlss_sharpness), 0.0, 1.0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_oscillation_hits_plus_minus_ten_percent_and_clamps() {
        let base = DemoSettings {
            metallic: 0.5,
            palette_shift: 0.95,
            ..Default::default()
        };
        let mut anim = DemoAnimator {
            playing: true,
            enabled: true,
            period_s: 4.0,
            amp: 1.0,
            active: [
                "bulb_power".to_owned(),
                "metallic".to_owned(),
                "palette_shift".to_owned(),
            ]
            .into_iter()
            .collect(),
            time_s: 1.0, // quarter period -> sin(pi/2) = +1.0
        };
        let pos = anim.apply(&base);
        assert!((pos.metallic - 0.6).abs() < 1e-5);
        assert!((pos.palette_shift - 1.0).abs() < 1e-5);
        assert!((pos.bulb_power - (base.bulb_power + 1.4)).abs() < 1e-4);

        anim.time_s = 3.0; // three-quarter period -> sin(3pi/2) = -1.0
        let neg = anim.apply(&base);
        assert!((neg.metallic - 0.4).abs() < 1e-5);
        assert!((neg.palette_shift - 0.85).abs() < 1e-5);
        assert!((base.metallic - 0.5).abs() < 1e-6);
    }

    #[test]
    fn toggle_arms_and_starts_playback_without_mutating_base() {
        let mut anim = DemoAnimator::default();
        assert!(!anim.is_running());
        anim.toggle("exposure");
        assert!(anim.is_active("exposure"));
        assert!(anim.is_running());
        anim.tick(2.0);
        let base = DemoSettings::default();
        let eff = anim.apply(&base);
        assert!((eff.exposure - base.exposure).abs() > 0.1);
        anim.toggle("exposure");
        assert!(!anim.is_active("exposure"));
        assert!(!anim.is_running());
        assert_eq!(anim.apply(&base).exposure, base.exposure);
    }

    #[test]
    fn vec3_oscillation_applies_three_phase_offsets() {
        let base = DemoSettings::default();
        let anim = DemoAnimator {
            playing: true,
            enabled: true,
            period_s: 4.0,
            amp: 1.0,
            active: ["fractal_translate".to_owned()].into_iter().collect(),
            time_s: 1.0,
        };
        let eff = anim.apply(&base);
        assert!((eff.fractal_translate[0] - (base.fractal_translate[0] + 0.6)).abs() < 1e-4);
        assert!((eff.fractal_translate[1] - (base.fractal_translate[1] - 0.3)).abs() < 1e-4);
        assert!((eff.fractal_translate[2] - (base.fractal_translate[2] - 0.3)).abs() < 1e-4);
    }

    #[test]
    fn toggle_play_activates_auto_rotate_when_idle() {
        let mut settings = DemoSettings {
            auto_rotate: false,
            sat_orbit: false,
            ..Default::default()
        };
        let mut anim = DemoAnimator::default();
        anim.toggle_play(&mut settings);
        assert!(anim.playing);
        assert!(settings.auto_rotate);
    }
}
