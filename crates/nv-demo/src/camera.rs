//! Pure-`glam` smooth orbit, pan, zoom, and RMB WASD/QE free-fly camera for `nv-demo`.
//!
//! **What.** Defines [`OrbitFlyCamera`] (interactive controller) and [`CameraFrame`] (immutable
//! orthonormal basis snapshot sent to OptiX and DLSS-RR).
//! **Why.** Provides responsive DCC-style viewport navigation (`LMB` orbit, `MMB` pan, scroll
//! zoom, `RMB` + `WASD`/`QE` free-fly, `RMB` + wheel speed tuning) using only public `glam` with
//! zero external camera crate dependencies.
//! **How.** Stores world-space `eye`, `target`, vertical field of view (`fov_y_deg`), and
//! `move_speed`; derives a right-handed Y-up basis with pole guards and column-major
//! `world_to_view` / `view_to_clip` matrices for NGX DLSS-RR.
//! **Uses.** `glam`.
//! **Used by.** `main.rs`, `renderer.rs`, `ui.rs`.

use glam::Vec3;

/// Maximum pitch angle from the horizontal plane (prevents gimbal flip at ±90°).
const MAX_PITCH_RAD: f32 = 88.0_f32.to_radians();
/// Minimum orbit distance between `eye` and `target`.
const MIN_ORBIT_DIST: f32 = 0.05;
/// Maximum orbit distance between `eye` and `target`.
const MAX_ORBIT_DIST: f32 = 500.0;

/// Immutable orthonormal camera frame passed to the OptiX renderer and DLSS-RR.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CameraFrame {
    /// Camera eye position in world space.
    pub pos: [f32; 3],
    /// Unit forward look direction.
    pub forward: [f32; 3],
    /// Unit screen-right vector.
    pub right: [f32; 3],
    /// Unit screen-up vector.
    pub up: [f32; 3],
    /// `tan(fov_y / 2)` for pinhole projection.
    pub tan_half_fov: f32,
}

impl Default for CameraFrame {
    fn default() -> Self {
        OrbitFlyCamera::default().frame()
    }
}

impl CameraFrame {
    /// Computes column-major `world_to_view` and `view_to_clip` matrices (packed as `[f32; 16]`)
    /// matching `raytracer.cu`'s pinhole projection for NGX DLSS-RR.
    #[cfg(any(feature = "ngx", test))]
    pub fn dlss_rr_matrices(&self, aspect: f32) -> ([f32; 16], [f32; 16]) {
        let eye = Vec3::from_array(self.pos);
        let fwd = Vec3::from_array(self.forward).normalize_or(Vec3::NEG_Z);
        let up = Vec3::from_array(self.up).normalize_or(Vec3::Y);
        let view = glam::camera::rh::view::look_to_mat4(eye, fwd, up);
        let fov_y = (2.0 * self.tan_half_fov.max(1e-4).atan()).clamp(0.05, std::f32::consts::PI - 0.05);
        let proj = glam::camera::rh::proj::directx::perspective(fov_y, aspect.max(1e-3), 0.05, 2000.0);
        (view.to_cols_array(), proj.to_cols_array())
    }
}

/// Interactive viewport camera supporting orbit (`LMB`), pan (`MMB`), zoom (wheel), and free-fly
/// (`RMB` + `WASD`/`QE`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrbitFlyCamera {
    /// Camera eye position in world space.
    pub eye: Vec3,
    /// Orbit pivot target in world space.
    pub target: Vec3,
    /// Vertical field of view in degrees.
    pub fov_y_deg: f32,
    /// Base free-fly translation speed in world units per second.
    pub move_speed: f32,
}

impl Default for OrbitFlyCamera {
    fn default() -> Self {
        Self {
            eye: Vec3::new(0.0, 1.15, 4.15),
            target: Vec3::new(0.0, 0.05, 0.0),
            fov_y_deg: 45.0,
            move_speed: 3.0,
        }
    }
}

impl OrbitFlyCamera {
    /// Resets the camera to its default hero fractal framing.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Distance between [`Self::eye`] and [`Self::target`], clamped to a safe positive floor.
    #[inline]
    pub fn distance(&self) -> f32 {
        self.eye.distance(self.target).max(MIN_ORBIT_DIST)
    }

    /// Computes the orthonormal `(forward, right, up)` basis vectors.
    pub fn basis(&self) -> (Vec3, Vec3, Vec3) {
        let forward = (self.target - self.eye).normalize_or(Vec3::NEG_Z);
        let world_up = if forward.y.abs() > 0.995 {
            Vec3::Z
        } else {
            Vec3::Y
        };
        let right = forward.cross(world_up).normalize_or(Vec3::X);
        let up = right.cross(forward).normalize_or(Vec3::Y);
        (forward, right, up)
    }

    /// Exports an immutable [`CameraFrame`] snapshot for ray tracing.
    pub fn frame(&self) -> CameraFrame {
        let (forward, right, up) = self.basis();
        let half_fov = self.fov_y_deg.clamp(10.0, 120.0).to_radians() * 0.5;
        CameraFrame {
            pos: self.eye.to_array(),
            forward: forward.to_array(),
            right: right.to_array(),
            up: up.to_array(),
            tan_half_fov: half_fov.tan(),
        }
    }

    /// Orbits `eye` around `target` by screen-pixel deltas `(dx, dy)` (radians per pixel `0.0055`).
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let offset = self.eye - self.target;
        let dist = offset.length().clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
        let yaw = offset.x.atan2(offset.z) - dx * 0.0055;
        let pitch = (offset.y / dist)
            .clamp(-1.0, 1.0)
            .asin()
            + dy * 0.0055;
        let pitch = pitch.clamp(-MAX_PITCH_RAD, MAX_PITCH_RAD);
        let cp = pitch.cos();
        self.eye = self.target + Vec3::new(dist * cp * yaw.sin(), dist * pitch.sin(), dist * cp * yaw.cos());
    }

    /// Pans `eye` and `target` parallel to the image plane for a drag of `(dx, dy)` pixels inside
    /// a viewport of height `viewport_h`.
    pub fn pan(&mut self, dx: f32, dy: f32, viewport_h: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let (_, right, up) = self.basis();
        let half_fov = self.fov_y_deg.clamp(10.0, 120.0).to_radians() * 0.5;
        let world_per_px = 2.0 * self.distance() * half_fov.tan() / viewport_h.max(64.0);
        let delta = (-right * dx + up * dy) * world_per_px;
        self.eye += delta;
        self.target += delta;
    }

    /// Zooms `eye` exponentially toward or away from `target` (`scroll_lines > 0` zooms in).
    pub fn dolly(&mut self, scroll_lines: f32) {
        if !scroll_lines.is_finite() || scroll_lines == 0.0 {
            return;
        }
        let offset = self.eye - self.target;
        let dist = offset.length().max(MIN_ORBIT_DIST);
        let dir = offset / dist;
        let factor = 0.88_f32.powf(scroll_lines.clamp(-12.0, 12.0));
        let new_dist = (dist * factor).clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
        self.eye = self.target + dir * new_dist;
    }

    /// Rotates the camera view direction in place around `eye` (`RMB` free-look).
    pub fn look_free(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let dist = self.distance();
        let fwd = (self.target - self.eye).normalize_or(Vec3::NEG_Z);
        let yaw = fwd.x.atan2(fwd.z) - dx * 0.0045;
        let pitch = (fwd.y.clamp(-1.0, 1.0).asin() - dy * 0.0045).clamp(-MAX_PITCH_RAD, MAX_PITCH_RAD);
        let cp = pitch.cos();
        let new_fwd = Vec3::new(cp * yaw.sin(), pitch.sin(), cp * yaw.cos());
        self.target = self.eye + new_fwd * dist;
    }

    /// Advances free-fly translation along local `(forward, right, world_up)` axes for `dt` seconds.
    ///
    /// Returns `true` when the camera actually moved.
    pub fn fly_step(&mut self, forward_in: f32, right_in: f32, up_in: f32, boost: bool, dt: f32) -> bool {
        if !dt.is_finite() || dt <= 0.0 {
            return false;
        }
        let (forward, right, _) = self.basis();
        let dir = forward * forward_in + right * right_in + Vec3::Y * up_in;
        let len = dir.length();
        if len <= 1e-5 {
            return false;
        }
        let mult = if boost { 3.0 } else { 1.0 };
        let step = (dir / len) * (self.move_speed * mult * dt.min(0.1));
        self.eye += step;
        self.target += step;
        true
    }

    /// Adjusts [`Self::move_speed`] multiplicatively via `RMB + Wheel`.
    pub fn adjust_speed(&mut self, scroll_lines: f32) {
        if !scroll_lines.is_finite() || scroll_lines == 0.0 {
            return;
        }
        self.move_speed = (self.move_speed * 1.25_f32.powf(scroll_lines.clamp(-8.0, 8.0))).clamp(0.1, 64.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_frame_is_orthonormal_and_finite() {
        let cam = OrbitFlyCamera::default();
        let f = cam.frame();
        let fwd = Vec3::from_array(f.forward);
        let rgt = Vec3::from_array(f.right);
        let up = Vec3::from_array(f.up);
        assert!((fwd.length() - 1.0).abs() < 1e-5);
        assert!((rgt.length() - 1.0).abs() < 1e-5);
        assert!((up.length() - 1.0).abs() < 1e-5);
        assert!(fwd.dot(rgt).abs() < 1e-5);
        assert!(fwd.dot(up).abs() < 1e-5);
        assert!(rgt.dot(up).abs() < 1e-5);
        assert!(f.tan_half_fov > 0.0 && f.tan_half_fov.is_finite());
    }

    #[test]
    fn orbit_preserves_distance_and_clamps_pitch() {
        let mut cam = OrbitFlyCamera::default();
        let d0 = cam.distance();
        cam.orbit(120.0, 50_000.0);
        assert!((cam.distance() - d0).abs() < 1e-4);
        let dir = (cam.eye - cam.target).normalize();
        assert!(dir.y <= MAX_PITCH_RAD.sin() + 1e-4);

        cam.orbit(-45.0, -100_000.0);
        assert!((cam.distance() - d0).abs() < 1e-4);
        let dir_low = (cam.eye - cam.target).normalize();
        assert!(dir_low.y >= -MAX_PITCH_RAD.sin() - 1e-4);
    }

    #[test]
    fn dolly_clamps_and_fly_step_translates_eye_and_target_equally() {
        let mut cam = OrbitFlyCamera::default();
        for _ in 0..40 {
            cam.dolly(10.0);
        }
        assert!(cam.distance() >= MIN_ORBIT_DIST - 1e-5);

        cam.reset();
        let prev_offset = cam.target - cam.eye;
        let moved = cam.fly_step(1.0, 0.0, 0.5, true, 0.05);
        assert!(moved);
        let new_offset = cam.target - cam.eye;
        assert!((new_offset - prev_offset).length() < 1e-5);
        assert!(!cam.fly_step(0.0, 0.0, 0.0, false, 0.05));
    }

    #[test]
    fn dlss_rr_matrices_are_finite_and_project_target_to_center() {
        let cam = OrbitFlyCamera::default();
        let (v_arr, p_arr) = cam.frame().dlss_rr_matrices(16.0 / 9.0);
        assert!(v_arr.iter().all(|x| x.is_finite()));
        assert!(p_arr.iter().all(|x| x.is_finite()));
        let view = glam::Mat4::from_cols_array(&v_arr);
        let proj = glam::Mat4::from_cols_array(&p_arr);
        let clip = proj * view * cam.target.extend(1.0);
        assert!(clip.w > 0.0);
        assert!((clip.x / clip.w).abs() < 1e-4);
        assert!((clip.y / clip.w).abs() < 1e-4);
    }
}
