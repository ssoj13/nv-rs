//! Pure-`glam` studio camera controller for `nv-demo` with smooth damped inertia, multiple
//! navigation modes (`Orbit`, `FreeFly`, `Spaceflight`), and DCC schemes (`Studio`, `Maya`).
//!
//! **What.** Defines [`OrbitFlyCamera`] (frame-rate-independent exponentially damped controller),
//! [`CameraFrame`] (immutable orthonormal basis snapshot sent to OptiX and DLSS-RR), [`NavMode`],
//! [`NavScheme`], [`NavFeel`], [`FlyInput`], [`DragAction`], and pure `Space`-key disambiguation
//! helpers ([`is_flight_nav_active`], [`should_space_toggle_playback`]).
//! **Why.** Matches `csg-studio`'s silky damped navigation feel, `Space`/`C` vertical flight,
//! `Studio`/`Maya` bindings, and gimbal-free 6-DOF spaceflight using only public `glam` with zero
//! private git dependencies.
//! **How.** Separates target pose/velocity from live rendered state (`eye`, `target`,
//! `orientation`), advancing via `1.0 - (-k * dt).exp()` in [`OrbitFlyCamera::tick`] and snapping
//! cleanly to exact rest below tight sub-pixel epsilons so OptiX progressive accumulation
//! converges with zero jitter.
//! **Uses.** `glam`.
//! **Used by.** `main.rs`, `renderer.rs`, `ui.rs`, `viewport_toolbar.rs`.

use glam::{Mat3, Quat, Vec2, Vec3};

/// Default hero fractal framing eye position.
const DEFAULT_EYE: Vec3 = Vec3::new(0.0, 1.15, 4.15);
/// Default hero fractal framing orbit target.
const DEFAULT_TARGET: Vec3 = Vec3::new(0.0, 0.05, 0.0);
/// Default vertical field of view in degrees.
const DEFAULT_FOV_Y_DEG: f32 = 45.0;
/// Default base flight speed in world units per second.
const DEFAULT_MOVE_SPEED: f32 = 3.0;

/// Maximum pitch angle from the horizontal plane in `Orbit` and `FreeFly` (prevents pole flip).
const MAX_PITCH_RAD: f32 = 88.0_f32.to_radians();
/// Minimum orbit distance between `eye` and `target`.
const MIN_ORBIT_DIST: f32 = 0.05;
/// Maximum orbit distance between `eye` and `target`.
const MAX_ORBIT_DIST: f32 = 500.0;
/// Radians per screen pixel for orbit tumble drags.
const ORBIT_RAD_PER_PX: f32 = 0.0055;
/// Radians per screen pixel for free-look / spaceflight drags.
const LOOK_RAD_PER_PX: f32 = 0.0045;
/// Exponential dolly scale per pixel for `Maya` `Alt+RMB` drag dolly.
const DOLLY_DRAG_RATE: f32 = 0.0045;
/// Base roll angular velocity in `Spaceflight` mode (rad/s at full `Q`/`E` input).
const SPACE_ROLL_RATE_RAD_S: f32 = 1.85;
/// Maximum `dt` integrated per tick (seconds) to guard against window-drag stalls.
const MAX_TICK_DT: f32 = 0.1;

/// Sub-pixel angular convergence threshold (radians, ~0.003 deg).
const ANGLE_EPS: f32 = 5e-5;
const ANGLE_EPS_SQ: f32 = ANGLE_EPS * ANGLE_EPS;
/// Sub-pixel positional convergence threshold (world units).
const POS_EPS: f32 = 2e-4;
const POS_EPS_SQ: f32 = POS_EPS * POS_EPS;
/// Sub-pixel orbit distance convergence threshold (world units).
const DIST_EPS: f32 = 2e-4;
/// Linear coast snap-to-rest threshold (world units/s).
const VEL_EPS: f32 = 3e-3;
const VEL_EPS_SQ: f32 = VEL_EPS * VEL_EPS;
/// Angular coast snap-to-rest threshold (rad/s).
const ANG_VEL_EPS: f32 = 3e-3;

/// Frame-rate-independent exponential smoothing factor `1 - exp(-k * dt)`.
#[inline]
fn exp_alpha(rate_k: f32, dt: f32) -> f32 {
    if !rate_k.is_finite() || rate_k <= 0.0 || !dt.is_finite() || dt <= 0.0 {
        return 0.0;
    }
    1.0 - (-rate_k * dt).exp()
}

/// Camera navigation mode (pose-preserving on switch).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NavMode {
    /// Turntable orbit around `target`, with `RMB` temporary FPS fly (`WASD`/`Space`/`C`).
    #[default]
    Orbit,
    /// Level-horizon drone/FPS flight (`WASD` + `Space`/`C`, damped yaw/pitch, wheel adjusts speed).
    FreeFly,
    /// 6-DOF zero-gravity quaternion flight (`WASD` + `Space`/`C` local thrust, `Q`/`E` roll, no gimbal lock).
    Spaceflight,
}

impl NavMode {
    /// All selectable navigation modes in cycle order.
    pub const ALL: [Self; 3] = [Self::Orbit, Self::FreeFly, Self::Spaceflight];

    /// Full UI display label.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Orbit => "Orbit",
            Self::FreeFly => "FreeFly",
            Self::Spaceflight => "Spaceflight",
        }
    }

    /// Compact toolbar pill label.
    #[inline]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Orbit => "Orbit",
            Self::FreeFly => "Fly",
            Self::Spaceflight => "Space",
        }
    }

    /// Steps forward (`+1`) or backward (`-1`) through [`Self::ALL`].
    #[inline]
    pub const fn step(self, delta: i32) -> Self {
        let idx = match self {
            Self::Orbit => 0i32,
            Self::FreeFly => 1i32,
            Self::Spaceflight => 2i32,
        };
        let next = (idx + delta).rem_euclid(3);
        match next {
            0 => Self::Orbit,
            1 => Self::FreeFly,
            _ => Self::Spaceflight,
        }
    }

    /// Returns `true` for persistent flight modes (`FreeFly` and `Spaceflight`).
    #[inline]
    pub const fn is_fly(self) -> bool {
        matches!(self, Self::FreeFly | Self::Spaceflight)
    }
}

/// Mouse and modifier navigation scheme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NavScheme {
    /// `LMB` orbit, `MMB` pan, `RMB + WASD/Space/C` fly, `Wheel` cursor-aware dolly.
    #[default]
    Studio,
    /// `Alt+LMB` orbit, `Alt+MMB`/`MMB` pan, `Alt+RMB` dolly, `RMB + WASD/Space/C` fly, `Wheel` zoom.
    Maya,
}

impl NavScheme {
    /// All selectable schemes in cycle order.
    pub const ALL: [Self; 2] = [Self::Studio, Self::Maya];

    /// UI display label.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Studio => "Studio",
            Self::Maya => "Maya",
        }
    }

    /// Toggles between [`Self::Studio`] and [`Self::Maya`].
    #[inline]
    pub const fn toggle(self) -> Self {
        match self {
            Self::Studio => Self::Maya,
            Self::Maya => Self::Studio,
        }
    }
}

/// Exponential damping & inertia preset controlling camera responsiveness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NavFeel {
    /// Snappy, immediate response with minimal settle glide.
    Crisp,
    /// Silky studio-default exponential damping (`csg-studio` default feel).
    #[default]
    Smooth,
    /// Heavy filmic inertia for sweeping cinematic glides.
    Cinematic,
}

/// Per-axis exponential damping rates `k` (1/s) for [`NavFeel`].
#[derive(Clone, Copy, Debug)]
struct DampingRates {
    look_k: f32,
    orbit_k: f32,
    pan_k: f32,
    dolly_k: f32,
    fly_lin_k: f32,
    fly_ang_k: f32,
}

impl NavFeel {
    /// All selectable feel presets in cycle order.
    pub const ALL: [Self; 3] = [Self::Crisp, Self::Smooth, Self::Cinematic];

    /// Full UI display label.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Crisp => "Crisp",
            Self::Smooth => "Smooth",
            Self::Cinematic => "Cinematic",
        }
    }

    /// Compact toolbar pill label.
    #[inline]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Crisp => "Crisp",
            Self::Smooth => "Smooth",
            Self::Cinematic => "Cine",
        }
    }

    /// Steps forward (`+1`) or backward (`-1`) through [`Self::ALL`].
    #[inline]
    pub const fn step(self, delta: i32) -> Self {
        let idx = match self {
            Self::Crisp => 0i32,
            Self::Smooth => 1i32,
            Self::Cinematic => 2i32,
        };
        let next = (idx + delta).rem_euclid(3);
        match next {
            0 => Self::Crisp,
            1 => Self::Smooth,
            _ => Self::Cinematic,
        }
    }

    /// Returns the exponential damping rates `k` (1/s) for this feel preset.
    #[inline]
    const fn rates(self) -> DampingRates {
        match self {
            Self::Crisp => DampingRates {
                look_k: 48.0,
                orbit_k: 48.0,
                pan_k: 48.0,
                dolly_k: 42.0,
                fly_lin_k: 26.0,
                fly_ang_k: 28.0,
            },
            Self::Smooth => DampingRates {
                look_k: 18.0,
                orbit_k: 18.0,
                pan_k: 18.0,
                dolly_k: 15.0,
                fly_lin_k: 10.0,
                fly_ang_k: 11.0,
            },
            Self::Cinematic => DampingRates {
                look_k: 6.0,
                orbit_k: 5.5,
                pan_k: 6.0,
                dolly_k: 5.0,
                fly_lin_k: 3.5,
                fly_ang_k: 3.8,
            },
        }
    }
}

/// Mouse button pressed in the viewport (decoupled from `winit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointerButton {
    /// Primary / left mouse button.
    Left,
    /// Middle / wheel click button.
    Middle,
    /// Secondary / right mouse button.
    Right,
}

/// Latched viewport mouse-drag role resolved on press from [`NavMode`] and [`NavScheme`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DragAction {
    /// Turntable orbit around target.
    Orbit,
    /// Image-plane pan / track.
    Pan,
    /// Exponential drag dolly (`Maya` `Alt+RMB`).
    Dolly,
    /// Free-look / fly (`RMB` in `Orbit`, or `LMB`/`RMB` in `FreeFly` / `Spaceflight`).
    FlyLook,
}

/// Per-frame continuous keyboard flight input sampled by the host.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlyInput {
    /// Forward (`+1`, `W`) / backward (`-1`, `S`) thrust.
    pub forward: f32,
    /// Strafe right (`+1`, `D`) / left (`-1`, `A`) thrust.
    pub right: f32,
    /// Ascend (`+1`, `Space`) / descend (`-1`, `C`) thrust.
    pub up: f32,
    /// Roll right (`+1`, `E`) / roll left (`-1`, `Q`) in [`NavMode::Spaceflight`].
    pub roll: f32,
    /// `Shift` fast boost multiplier (`3.0x`).
    pub fast: bool,
    /// `Ctrl` precision slow multiplier (`0.2x`).
    pub slow: bool,
}

impl FlyInput {
    /// Returns the active translational speed multiplier (`Shift` = `3.0x`, `Ctrl` = `0.2x`).
    #[inline]
    pub const fn speed_mult(self) -> f32 {
        match (self.fast, self.slow) {
            (true, false) => 3.0,
            (false, true) => 0.2,
            _ => 1.0,
        }
    }

    /// Returns `true` when all translational and roll axes are zero.
    #[inline]
    pub fn is_zero(self) -> bool {
        self.forward == 0.0 && self.right == 0.0 && self.up == 0.0 && self.roll == 0.0
    }
}

/// Returns `true` when keyboard flight controls (`WASD` / `Space` / `C` / `Q` / `E`) are actively
/// driving the camera rather than idle viewport shortcuts.
///
/// Matches `csg-studio`:
/// - Never active while `egui` wants keyboard input (typing in a text field or numeric widget).
/// - In [`NavMode::Orbit`], active only while holding `RMB` fly (`rmb_flying`).
/// - In [`NavMode::FreeFly`] and [`NavMode::Spaceflight`], active whenever the viewport is active
///   (hovered or being dragged) or `rmb_flying` is held.
#[inline]
pub const fn is_flight_nav_active(
    mode: NavMode,
    rmb_flying: bool,
    viewport_active: bool,
    egui_wants_kb: bool,
) -> bool {
    if egui_wants_kb {
        return false;
    }
    match mode {
        NavMode::Orbit => rmb_flying,
        NavMode::FreeFly | NavMode::Spaceflight => viewport_active || rmb_flying,
    }
}

/// Returns `true` when pressing `Space` should toggle animation Play/Pause instead of moving the
/// camera upward.
///
/// Matches `csg-studio`: while actively navigating (`RMB` fly in `Orbit`, or in `FreeFly` /
/// `Spaceflight` with the viewport active), `Space` moves UP and NEVER toggles playback. When idle
/// in `Orbit` (RMB not held) and `egui` does not want keyboard input, `Space` toggles Play/Pause.
#[inline]
pub const fn should_space_toggle_playback(
    mode: NavMode,
    rmb_flying: bool,
    viewport_active: bool,
    egui_wants_kb: bool,
) -> bool {
    if egui_wants_kb {
        return false;
    }
    !is_flight_nav_active(mode, rmb_flying, viewport_active, egui_wants_kb)
}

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
        let fov_y =
            (2.0 * self.tan_half_fov.max(1e-4).atan()).clamp(0.05, std::f32::consts::PI - 0.05);
        let proj =
            glam::camera::rh::proj::directx::perspective(fov_y, aspect.max(1e-3), 0.05, 2000.0);
        (view.to_cols_array(), proj.to_cols_array())
    }
}

/// Builds a level (roll-free) orientation quaternion from world-up yaw and local-right pitch
/// where local `-Z` is forward, `+X` is right, and `+Y` is up.
#[inline]
fn yaw_pitch_quat(yaw: f32, pitch: f32) -> Quat {
    (Quat::from_axis_angle(Vec3::Y, yaw) * Quat::from_axis_angle(Vec3::X, pitch)).normalize()
}

/// Extracts `(yaw, pitch)` matching [`yaw_pitch_quat`] from an orientation quaternion, preserving
/// heading via `right` when looking straight up or down.
fn extract_fly_yaw_pitch(orientation: Quat) -> (f32, f32) {
    let fwd = (orientation * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
    let right = (orientation * Vec3::X).normalize_or(Vec3::X);
    let horiz = Vec2::new(fwd.x, fwd.z).length();
    let yaw = if horiz <= 1e-4 && Vec2::new(right.x, right.z).length() > 1e-4 {
        (-right.z).atan2(right.x)
    } else {
        (-fwd.x).atan2(-fwd.z)
    };
    let pitch = fwd
        .y
        .atan2(horiz.max(1e-6))
        .clamp(-MAX_PITCH_RAD, MAX_PITCH_RAD);
    (yaw, pitch)
}

/// Computes orbit offset `(eye - target)` from spherical `(yaw, pitch, dist)`.
#[inline]
fn orbit_offset(yaw: f32, pitch: f32, dist: f32) -> Vec3 {
    let cp = pitch.cos();
    Vec3::new(
        dist * cp * yaw.sin(),
        dist * pitch.sin(),
        dist * cp * yaw.cos(),
    )
}

/// Computes an upright right-handed orientation quaternion looking along `fwd` (`-Z` forward).
fn upright_orientation_from_forward(fwd: Vec3) -> Quat {
    let forward = fwd.normalize_or(Vec3::NEG_Z);
    let world_up = if forward.y.abs() > 0.995 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    let right = forward.cross(world_up).normalize_or(Vec3::X);
    let up = right.cross(forward).normalize_or(Vec3::Y);
    Quat::from_mat3(&Mat3::from_cols(right, up, -forward)).normalize()
}

/// Interactive damped studio camera supporting `Orbit`, `FreeFly`, and 6-DOF `Spaceflight`,
/// `Studio` / `Maya` navigation schemes, and `Crisp` / `Smooth` / `Cinematic` damping presets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrbitFlyCamera {
    /// Live rendered camera eye position in world space.
    pub eye: Vec3,
    /// Live orbit pivot / look-at point in world space.
    pub target: Vec3,
    /// Vertical field of view in degrees.
    pub fov_y_deg: f32,
    /// Base free-fly / spaceflight translation speed in world units per second.
    pub move_speed: f32,
    /// Active mouse/modifier navigation scheme (`Studio` or `Maya`).
    pub scheme: NavScheme,
    /// Exponential damping / inertia feel preset (`Crisp`, `Smooth`, `Cinematic`).
    pub feel: NavFeel,

    mode: NavMode,
    orientation: Quat,

    // Orbit target & damped state.
    orbit_target: Vec3,
    cur_orbit_target: Vec3,
    orbit_yaw: f32,
    cur_orbit_yaw: f32,
    orbit_pitch: f32,
    cur_orbit_pitch: f32,
    orbit_dist: f32,
    cur_orbit_dist: f32,

    // FPS / FreeFly & Orbit-RMB-fly target & damped state.
    fly_yaw_target: f32,
    cur_fly_yaw: f32,
    fly_pitch_target: f32,
    cur_fly_pitch: f32,
    hold_fly: bool,
    fly_engaged_in_orbit: bool,

    // 6-DOF Spaceflight & shared translational/pan inertia.
    look_pending: Vec2,
    roll_vel: f32,
    lin_vel: Vec3,
    pan_pending: Vec3,
    fly_input: FlyInput,
}

impl Default for OrbitFlyCamera {
    fn default() -> Self {
        let mut cam = Self {
            eye: DEFAULT_EYE,
            target: DEFAULT_TARGET,
            fov_y_deg: DEFAULT_FOV_Y_DEG,
            move_speed: DEFAULT_MOVE_SPEED,
            scheme: NavScheme::default(),
            feel: NavFeel::default(),
            mode: NavMode::default(),
            orientation: Quat::IDENTITY,
            orbit_target: DEFAULT_TARGET,
            cur_orbit_target: DEFAULT_TARGET,
            orbit_yaw: 0.0,
            cur_orbit_yaw: 0.0,
            orbit_pitch: 0.0,
            cur_orbit_pitch: 0.0,
            orbit_dist: DEFAULT_EYE.distance(DEFAULT_TARGET),
            cur_orbit_dist: DEFAULT_EYE.distance(DEFAULT_TARGET),
            fly_yaw_target: 0.0,
            cur_fly_yaw: 0.0,
            fly_pitch_target: 0.0,
            cur_fly_pitch: 0.0,
            hold_fly: false,
            fly_engaged_in_orbit: false,
            look_pending: Vec2::ZERO,
            roll_vel: 0.0,
            lin_vel: Vec3::ZERO,
            pan_pending: Vec3::ZERO,
            fly_input: FlyInput::default(),
        };
        cam.sync_all_from_eye_target(DEFAULT_EYE, DEFAULT_TARGET);
        cam
    }
}

impl OrbitFlyCamera {
    /// Active navigation mode (`Orbit`, `FreeFly`, or `Spaceflight`).
    #[inline]
    pub const fn mode(&self) -> NavMode {
        self.mode
    }

    /// Switches navigation mode while preserving the current camera eye & view orientation.
    pub fn set_mode(&mut self, mode: NavMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.hold_fly = false;
        self.fly_engaged_in_orbit = false;
        self.look_pending = Vec2::ZERO;
        self.roll_vel = 0.0;
        self.lin_vel = Vec3::ZERO;
        self.pan_pending = Vec3::ZERO;
        self.fly_input = FlyInput::default();

        match mode {
            NavMode::Orbit => {
                let fwd = (self.orientation * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
                let dist = self.orbit_dist.clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
                let target = self.eye + fwd * dist;
                self.sync_all_from_eye_target(self.eye, target);
            }
            NavMode::FreeFly => {
                let (yaw, pitch) = extract_fly_yaw_pitch(self.orientation);
                self.fly_yaw_target = yaw;
                self.cur_fly_yaw = yaw;
                self.fly_pitch_target = pitch;
                self.cur_fly_pitch = pitch;
                self.orientation = yaw_pitch_quat(yaw, pitch);
                let fwd = (self.orientation * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
                self.target =
                    self.eye + fwd * self.orbit_dist.clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
                self.sync_orbit_from_pose();
            }
            NavMode::Spaceflight => {
                self.orientation = self.orientation.normalize();
                let fwd = (self.orientation * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
                self.target =
                    self.eye + fwd * self.orbit_dist.clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
            }
        }
    }

    /// Resets the camera pose to the default hero fractal framing while preserving the selected
    /// `mode`, `scheme`, and `feel`.
    pub fn reset(&mut self) {
        self.fov_y_deg = DEFAULT_FOV_Y_DEG;
        self.hold_fly = false;
        self.fly_engaged_in_orbit = false;
        self.look_pending = Vec2::ZERO;
        self.roll_vel = 0.0;
        self.lin_vel = Vec3::ZERO;
        self.pan_pending = Vec3::ZERO;
        self.fly_input = FlyInput::default();
        self.sync_all_from_eye_target(DEFAULT_EYE, DEFAULT_TARGET);
    }

    /// Engages or disengages temporary `RMB` FPS flight while in [`NavMode::Orbit`].
    pub fn set_hold_fly(&mut self, active: bool) {
        if self.mode != NavMode::Orbit {
            self.hold_fly = false;
            return;
        }
        if active && !self.hold_fly {
            self.orbit_dist = self
                .eye
                .distance(self.target)
                .clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
            self.cur_orbit_dist = self.orbit_dist;
            self.sync_fly_from_orientation();
            self.fly_engaged_in_orbit = true;
        }
        self.hold_fly = active;
    }

    /// Clears held keyboard and drag inputs (e.g. on window focus loss) while letting existing
    /// inertia damp cleanly to rest.
    pub fn release_inputs(&mut self) {
        self.hold_fly = false;
        self.fly_input = FlyInput::default();
    }

    /// Sets the continuous keyboard flight input sampled for the next [`Self::tick`].
    pub fn set_fly_input(&mut self, input: FlyInput) {
        self.fly_input = FlyInput {
            forward: if input.forward.is_finite() {
                input.forward.clamp(-1.0, 1.0)
            } else {
                0.0
            },
            right: if input.right.is_finite() {
                input.right.clamp(-1.0, 1.0)
            } else {
                0.0
            },
            up: if input.up.is_finite() {
                input.up.clamp(-1.0, 1.0)
            } else {
                0.0
            },
            roll: if input.roll.is_finite() {
                input.roll.clamp(-1.0, 1.0)
            } else {
                0.0
            },
            fast: input.fast,
            slow: input.slow,
        };
    }

    /// Resolves which [`DragAction`] starts when `button` is pressed in the viewport with
    /// `alt_held`, respecting [`Self::mode`] and [`Self::scheme`].
    #[inline]
    pub const fn resolve_drag(&self, button: PointerButton, alt_held: bool) -> Option<DragAction> {
        match self.mode {
            NavMode::Orbit => match self.scheme {
                NavScheme::Studio => match button {
                    PointerButton::Left => Some(DragAction::Orbit),
                    PointerButton::Middle => Some(DragAction::Pan),
                    PointerButton::Right => {
                        if alt_held {
                            Some(DragAction::Dolly)
                        } else {
                            Some(DragAction::FlyLook)
                        }
                    }
                },
                NavScheme::Maya => match (button, alt_held) {
                    (PointerButton::Left, true) => Some(DragAction::Orbit),
                    (PointerButton::Middle, _) => Some(DragAction::Pan),
                    (PointerButton::Right, true) => Some(DragAction::Dolly),
                    (PointerButton::Right, false) => Some(DragAction::FlyLook),
                    (PointerButton::Left, false) => None,
                },
            },
            NavMode::FreeFly | NavMode::Spaceflight => match button {
                PointerButton::Left | PointerButton::Right => Some(DragAction::FlyLook),
                PointerButton::Middle => Some(DragAction::Pan),
            },
        }
    }

    /// Distance between [`Self::eye`] and [`Self::target`], clamped to a safe positive floor.
    #[inline]
    pub fn distance(&self) -> f32 {
        self.eye.distance(self.target).max(MIN_ORBIT_DIST)
    }

    /// Computes the orthonormal `(forward, right, up)` basis vectors directly from the live
    /// camera quaternion (preserving 6-DOF roll in [`NavMode::Spaceflight`]).
    pub fn basis(&self) -> (Vec3, Vec3, Vec3) {
        let forward = (self.orientation * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
        let right = (self.orientation * Vec3::X).normalize_or(Vec3::X);
        let up = (self.orientation * Vec3::Y).normalize_or(Vec3::Y);
        (forward, right, up)
    }

    /// Exports an immutable [`CameraFrame`] snapshot for OptiX ray tracing and DLSS-RR.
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

    /// Queues an orbit tumble around `target` by screen-pixel deltas `(dx, dy)` (smoothed by
    /// [`Self::tick`]).
    pub fn orbit(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return;
        }
        if self.mode != NavMode::Orbit {
            self.look_free(dx, dy);
            return;
        }
        self.cancel_orbit_fly_residual();
        self.orbit_yaw -= dx * ORBIT_RAD_PER_PX;
        self.orbit_pitch =
            (self.orbit_pitch + dy * ORBIT_RAD_PER_PX).clamp(-MAX_PITCH_RAD, MAX_PITCH_RAD);
    }

    /// Queues an image-plane pan for a drag of `(dx, dy)` pixels inside a viewport of height
    /// `viewport_h` (smoothed by [`Self::tick`]).
    pub fn pan(&mut self, dx: f32, dy: f32, viewport_h: f32) {
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return;
        }
        let half_fov = self.fov_y_deg.clamp(10.0, 120.0).to_radians() * 0.5;
        let ref_dist = if self.mode == NavMode::Orbit {
            self.orbit_dist.max(MIN_ORBIT_DIST)
        } else {
            self.distance()
        };
        let world_per_px = 2.0 * ref_dist * half_fov.tan() / viewport_h.max(64.0);
        if self.mode == NavMode::Orbit {
            self.cancel_orbit_fly_residual();
            let target_orient = self.target_orbit_orientation();
            let right = (target_orient * Vec3::X).normalize_or(Vec3::X);
            let up = (target_orient * Vec3::Y).normalize_or(Vec3::Y);
            self.orbit_target += (-right * dx + up * dy) * world_per_px;
        } else {
            let (_, right, up) = self.basis();
            self.pan_pending += (-right * dx + up * dy) * world_per_px;
        }
    }

    /// Queues a smooth cursor-aware exponential dolly (`scroll_lines > 0` zooms toward
    /// `cursor_ndc` in `[-1, 1]^2` where `+x` is right and `+y` is up).
    pub fn dolly_at(&mut self, scroll_lines: f32, cursor_ndc: Option<[f32; 2]>, aspect: f32) {
        if !scroll_lines.is_finite() || scroll_lines == 0.0 {
            return;
        }
        if self.mode != NavMode::Orbit {
            self.adjust_speed(scroll_lines);
            return;
        }
        self.cancel_orbit_fly_residual();
        let old_dist = self.orbit_dist.clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
        let factor = 0.88_f32.powf(scroll_lines.clamp(-12.0, 12.0));
        let new_dist = (old_dist * factor).clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
        if new_dist < old_dist
            && let Some([nx, ny]) = cursor_ndc
            && nx.is_finite()
            && ny.is_finite()
        {
            let nx = nx.clamp(-1.0, 1.0);
            let ny = ny.clamp(-1.0, 1.0);
            let half_fov = self.fov_y_deg.clamp(10.0, 120.0).to_radians() * 0.5;
            let half_h = old_dist * half_fov.tan();
            let half_w = half_h * aspect.max(0.1);
            let orient = self.target_orbit_orientation();
            let right = (orient * Vec3::X).normalize_or(Vec3::X);
            let up = (orient * Vec3::Y).normalize_or(Vec3::Y);
            let shift_frac = 1.0 - (new_dist / old_dist);
            self.orbit_target += (right * (nx * half_w) + up * (ny * half_h)) * shift_frac;
        }
        self.orbit_dist = new_dist;
    }

    /// Queues an exponential drag dolly (`Maya` `Alt+RMB`: drag right or down zooms in).
    pub fn dolly_drag(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return;
        }
        if self.mode != NavMode::Orbit {
            return;
        }
        self.cancel_orbit_fly_residual();
        let factor = (-(dx + dy) * DOLLY_DRAG_RATE).exp().clamp(0.25, 4.0);
        self.orbit_dist = (self.orbit_dist * factor).clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
    }

    /// Queues free-look rotation in place around `eye` (clamped yaw/pitch in `Orbit`/`FreeFly`,
    /// full gimbal-free 6-DOF quaternion pitch/yaw in `Spaceflight`).
    pub fn look_free(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return;
        }
        let dyaw = -dx * LOOK_RAD_PER_PX;
        let dpitch = -dy * LOOK_RAD_PER_PX;
        match self.mode {
            NavMode::Spaceflight => {
                self.look_pending += Vec2::new(dyaw, dpitch);
            }
            NavMode::FreeFly => {
                self.fly_yaw_target += dyaw;
                self.fly_pitch_target =
                    (self.fly_pitch_target + dpitch).clamp(-MAX_PITCH_RAD, MAX_PITCH_RAD);
            }
            NavMode::Orbit => {
                if !self.fly_engaged_in_orbit {
                    self.orbit_dist = self
                        .eye
                        .distance(self.target)
                        .clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
                    self.cur_orbit_dist = self.orbit_dist;
                    self.sync_fly_from_orientation();
                    self.fly_engaged_in_orbit = true;
                }
                self.fly_yaw_target += dyaw;
                self.fly_pitch_target =
                    (self.fly_pitch_target + dpitch).clamp(-MAX_PITCH_RAD, MAX_PITCH_RAD);
            }
        }
    }

    /// Adjusts [`Self::move_speed`] multiplicatively via scroll wheel in fly modes or `RMB + Wheel`.
    pub fn adjust_speed(&mut self, scroll_lines: f32) {
        if !scroll_lines.is_finite() || scroll_lines == 0.0 {
            return;
        }
        self.move_speed =
            (self.move_speed * 1.25_f32.powf(scroll_lines.clamp(-8.0, 8.0))).clamp(0.1, 64.0);
    }

    /// Advances frame-rate-independent exponential damping and velocity integration by `dt`
    /// seconds.
    ///
    /// Returns `true` while the camera is actively moving or gliding (so OptiX accumulation
    /// resets smoothly), and snaps cleanly to the exact target + returns `false` once at rest
    /// below tight sub-pixel epsilons (so progressive accumulation converges with zero jitter).
    pub fn tick(&mut self, dt: f32) -> bool {
        if !dt.is_finite() || dt <= 0.0 {
            return false;
        }
        let dt = dt.min(MAX_TICK_DT);
        let rates = self.feel.rates();

        match self.mode {
            NavMode::Spaceflight => self.tick_spaceflight(dt, rates),
            NavMode::FreeFly => self.tick_free_fly(dt, rates, false),
            NavMode::Orbit => {
                if self.hold_fly || self.fly_engaged_in_orbit {
                    let moved = self.tick_free_fly(dt, rates, true);
                    if !self.hold_fly && !self.has_fly_residual() && self.fly_input.is_zero() {
                        self.fly_engaged_in_orbit = false;
                    }
                    moved
                } else {
                    self.tick_orbit(dt, rates)
                }
            }
        }
    }

    fn tick_orbit(&mut self, dt: f32, rates: DampingRates) -> bool {
        let dy = self.orbit_yaw - self.cur_orbit_yaw;
        let dp = self.orbit_pitch - self.cur_orbit_pitch;
        let dd = self.orbit_dist - self.cur_orbit_dist;
        let dtgt = self.orbit_target - self.cur_orbit_target;

        if dy == 0.0 && dp == 0.0 && dd == 0.0 && dtgt == Vec3::ZERO {
            return false;
        }

        let a_orbit = exp_alpha(rates.orbit_k, dt);
        let a_pan = exp_alpha(rates.pan_k, dt);
        let a_dolly = exp_alpha(rates.dolly_k, dt);

        if dy.abs() <= ANGLE_EPS {
            self.cur_orbit_yaw = self.orbit_yaw;
        } else {
            self.cur_orbit_yaw += dy * a_orbit;
        }
        if dp.abs() <= ANGLE_EPS {
            self.cur_orbit_pitch = self.orbit_pitch;
        } else {
            self.cur_orbit_pitch += dp * a_orbit;
        }
        if dd.abs() <= DIST_EPS {
            self.cur_orbit_dist = self.orbit_dist;
        } else {
            self.cur_orbit_dist += dd * a_dolly;
        }
        if dtgt.length_squared() <= POS_EPS_SQ {
            self.cur_orbit_target = self.orbit_target;
        } else {
            self.cur_orbit_target += dtgt * a_pan;
        }

        let offset = orbit_offset(
            self.cur_orbit_yaw,
            self.cur_orbit_pitch,
            self.cur_orbit_dist,
        );
        self.target = self.cur_orbit_target;
        self.eye = self.target + offset;
        self.orientation = upright_orientation_from_forward(-offset);
        true
    }

    fn tick_free_fly(&mut self, dt: f32, rates: DampingRates, sync_orbit: bool) -> bool {
        let prev_eye = self.eye;
        let prev_orient = self.orientation;
        let mut active = false;

        // 1. Damped yaw/pitch look.
        let dy = self.fly_yaw_target - self.cur_fly_yaw;
        let dp = self.fly_pitch_target - self.cur_fly_pitch;
        if dy != 0.0 || dp != 0.0 {
            let a_look = exp_alpha(rates.look_k, dt);
            if dy.abs() <= ANGLE_EPS {
                self.cur_fly_yaw = self.fly_yaw_target;
            } else {
                self.cur_fly_yaw += dy * a_look;
            }
            if dp.abs() <= ANGLE_EPS {
                self.cur_fly_pitch = self.fly_pitch_target;
            } else {
                self.cur_fly_pitch += dp * a_look;
            }
            self.orientation = yaw_pitch_quat(self.cur_fly_yaw, self.cur_fly_pitch);
            active = true;
        }

        // 2. Damped world-up FPS translation (`WASD` + `Space`/`C`).
        let (fwd, right, _) = self.basis();
        let raw_dir = fwd * self.fly_input.forward
            + right * self.fly_input.right
            + Vec3::Y * self.fly_input.up;
        let desired_vel = if raw_dir.length_squared() > 1e-10 {
            raw_dir.normalize() * (self.move_speed * self.fly_input.speed_mult())
        } else {
            Vec3::ZERO
        };

        if desired_vel != Vec3::ZERO || self.lin_vel != Vec3::ZERO {
            let a_lin = exp_alpha(rates.fly_lin_k, dt);
            self.lin_vel = self.lin_vel.lerp(desired_vel, a_lin);
            if desired_vel == Vec3::ZERO && self.lin_vel.length_squared() < VEL_EPS_SQ {
                self.lin_vel = Vec3::ZERO;
            } else {
                self.eye += self.lin_vel * dt;
                active = true;
            }
        }

        // 3. Damped MMB pan.
        if self.pan_pending != Vec3::ZERO {
            let a_pan = exp_alpha(rates.pan_k, dt);
            if self.pan_pending.length_squared() <= POS_EPS_SQ {
                self.eye += self.pan_pending;
                self.pan_pending = Vec3::ZERO;
            } else {
                let step = self.pan_pending * a_pan;
                self.eye += step;
                self.pan_pending -= step;
            }
            active = true;
        }

        if active {
            let new_fwd = (self.orientation * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
            self.target =
                self.eye + new_fwd * self.orbit_dist.clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
            if sync_orbit {
                self.sync_orbit_from_pose();
            }
        }

        active || self.eye != prev_eye || self.orientation != prev_orient
    }

    fn tick_spaceflight(&mut self, dt: f32, rates: DampingRates) -> bool {
        let prev_eye = self.eye;
        let prev_orient = self.orientation;
        let mut active = false;

        // 1. 6-DOF damped local-axis pitch/yaw look (zero gimbal lock).
        if self.look_pending != Vec2::ZERO {
            let a_look = exp_alpha(rates.look_k, dt);
            let step = if self.look_pending.length_squared() <= ANGLE_EPS_SQ {
                let s = self.look_pending;
                self.look_pending = Vec2::ZERO;
                s
            } else {
                let s = self.look_pending * a_look;
                self.look_pending -= s;
                s
            };
            if step.x != 0.0 {
                let local_up = (self.orientation * Vec3::Y).normalize_or(Vec3::Y);
                self.orientation =
                    (Quat::from_axis_angle(local_up, step.x) * self.orientation).normalize();
            }
            if step.y != 0.0 {
                let local_right = (self.orientation * Vec3::X).normalize_or(Vec3::X);
                self.orientation =
                    (Quat::from_axis_angle(local_right, step.y) * self.orientation).normalize();
            }
            active = true;
        }

        // 2. 6-DOF damped roll angular inertia (`Q` = -1 left, `E` = +1 right).
        let target_roll_vel = self.fly_input.roll * SPACE_ROLL_RATE_RAD_S;
        if target_roll_vel != 0.0 || self.roll_vel != 0.0 {
            let a_ang = exp_alpha(rates.fly_ang_k, dt);
            self.roll_vel += (target_roll_vel - self.roll_vel) * a_ang;
            if target_roll_vel == 0.0 && self.roll_vel.abs() < ANG_VEL_EPS {
                self.roll_vel = 0.0;
            } else {
                let local_fwd = (self.orientation * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
                self.orientation = (Quat::from_axis_angle(local_fwd, self.roll_vel * dt)
                    * self.orientation)
                    .normalize();
                active = true;
            }
        }

        // 3. 6-DOF local-space thrust (`WASD` + `Space`/`C` along ship's own `local_up`).
        let (fwd, right, local_up) = self.basis();
        let raw_dir = fwd * self.fly_input.forward
            + right * self.fly_input.right
            + local_up * self.fly_input.up;
        let desired_vel = if raw_dir.length_squared() > 1e-10 {
            raw_dir.normalize() * (self.move_speed * self.fly_input.speed_mult())
        } else {
            Vec3::ZERO
        };

        if desired_vel != Vec3::ZERO || self.lin_vel != Vec3::ZERO {
            let a_lin = exp_alpha(rates.fly_lin_k, dt);
            self.lin_vel = self.lin_vel.lerp(desired_vel, a_lin);
            if desired_vel == Vec3::ZERO && self.lin_vel.length_squared() < VEL_EPS_SQ {
                self.lin_vel = Vec3::ZERO;
            } else {
                self.eye += self.lin_vel * dt;
                active = true;
            }
        }

        // 4. Damped MMB pan.
        if self.pan_pending != Vec3::ZERO {
            let a_pan = exp_alpha(rates.pan_k, dt);
            if self.pan_pending.length_squared() <= POS_EPS_SQ {
                self.eye += self.pan_pending;
                self.pan_pending = Vec3::ZERO;
            } else {
                let step = self.pan_pending * a_pan;
                self.eye += step;
                self.pan_pending -= step;
            }
            active = true;
        }

        if active {
            let new_fwd = (self.orientation * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
            self.target =
                self.eye + new_fwd * self.orbit_dist.clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
        }

        active || self.eye != prev_eye || self.orientation != prev_orient
    }

    #[inline]
    fn has_fly_residual(&self) -> bool {
        self.fly_yaw_target != self.cur_fly_yaw
            || self.fly_pitch_target != self.cur_fly_pitch
            || self.lin_vel != Vec3::ZERO
            || self.pan_pending != Vec3::ZERO
    }

    fn cancel_orbit_fly_residual(&mut self) {
        if self.fly_engaged_in_orbit {
            self.fly_engaged_in_orbit = false;
            self.lin_vel = Vec3::ZERO;
            self.pan_pending = Vec3::ZERO;
            self.fly_yaw_target = self.cur_fly_yaw;
            self.fly_pitch_target = self.cur_fly_pitch;
            self.sync_orbit_from_pose();
        }
    }

    fn target_orbit_orientation(&self) -> Quat {
        let offset = orbit_offset(self.orbit_yaw, self.orbit_pitch, self.orbit_dist);
        upright_orientation_from_forward(-offset)
    }

    fn sync_fly_from_orientation(&mut self) {
        let (yaw, pitch) = extract_fly_yaw_pitch(self.orientation);
        self.fly_yaw_target = yaw;
        self.cur_fly_yaw = yaw;
        self.fly_pitch_target = pitch;
        self.cur_fly_pitch = pitch;
    }

    fn sync_orbit_from_pose(&mut self) {
        let offset = self.eye - self.target;
        let dist = offset.length().clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
        let yaw = offset.x.atan2(offset.z);
        let pitch = (offset.y / dist)
            .clamp(-1.0, 1.0)
            .asin()
            .clamp(-MAX_PITCH_RAD, MAX_PITCH_RAD);
        self.orbit_target = self.target;
        self.cur_orbit_target = self.target;
        self.orbit_yaw = yaw;
        self.cur_orbit_yaw = yaw;
        self.orbit_pitch = pitch;
        self.cur_orbit_pitch = pitch;
        self.orbit_dist = dist;
        self.cur_orbit_dist = dist;
    }

    fn sync_all_from_eye_target(&mut self, eye: Vec3, target: Vec3) {
        let offset = eye - target;
        let dist = offset.length().clamp(MIN_ORBIT_DIST, MAX_ORBIT_DIST);
        let yaw = offset.x.atan2(offset.z);
        let pitch = (offset.y / dist)
            .clamp(-1.0, 1.0)
            .asin()
            .clamp(-MAX_PITCH_RAD, MAX_PITCH_RAD);
        let clamped_offset = orbit_offset(yaw, pitch, dist);
        self.target = target;
        self.eye = target + clamped_offset;
        self.orientation = upright_orientation_from_forward(-clamped_offset);

        self.orbit_target = self.target;
        self.cur_orbit_target = self.target;
        self.orbit_yaw = yaw;
        self.cur_orbit_yaw = yaw;
        self.orbit_pitch = pitch;
        self.cur_orbit_pitch = pitch;
        self.orbit_dist = dist;
        self.cur_orbit_dist = dist;

        self.sync_fly_from_orientation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `cam.tick(dt)` until it reports rest (`false`), returning the number of moving ticks.
    fn settle(cam: &mut OrbitFlyCamera, dt: f32, max_steps: usize) -> usize {
        let mut steps = 0;
        while steps < max_steps && cam.tick(dt) {
            steps += 1;
        }
        steps
    }

    #[test]
    fn default_frame_is_orthonormal_finite_and_at_rest() {
        let mut cam = OrbitFlyCamera::default();
        assert_eq!(cam.mode(), NavMode::Orbit);
        assert_eq!(cam.scheme, NavScheme::Studio);
        assert_eq!(cam.feel, NavFeel::Smooth);
        assert!(!cam.tick(1.0 / 60.0), "fresh camera must start at rest");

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
    fn smooth_damping_glides_then_converges_cleanly_to_rest() {
        for feel in NavFeel::ALL {
            let mut cam = OrbitFlyCamera {
                feel,
                ..OrbitFlyCamera::default()
            };
            let d0 = cam.distance();
            cam.orbit(120.0, 40.0);

            // First tick MUST move and preserve orbit distance throughout the glide.
            assert!(cam.tick(1.0 / 60.0), "{feel:?} must move on first tick");
            assert!((cam.distance() - d0).abs() < 1e-4);

            // Must still glide across multiple frames before settling.
            let steps = settle(&mut cam, 1.0 / 60.0, 600);
            assert!(
                steps > 1 && steps < 600,
                "{feel:?} settled in {steps} ticks"
            );
            assert!((cam.distance() - d0).abs() < 1e-4);

            // Once settled, subsequent ticks MUST return false and produce bit-identical frames.
            let settled_frame = cam.frame();
            assert!(!cam.tick(1.0 / 60.0));
            assert_eq!(cam.frame(), settled_frame);
        }

        // Verify Crisp settles faster than Smooth, which settles faster than Cinematic.
        let mut counts = [0usize; 3];
        for (i, feel) in NavFeel::ALL.into_iter().enumerate() {
            let mut cam = OrbitFlyCamera {
                feel,
                ..OrbitFlyCamera::default()
            };
            cam.orbit(160.0, 0.0);
            counts[i] = settle(&mut cam, 1.0 / 60.0, 600);
        }
        assert!(
            counts[0] < counts[1] && counts[1] < counts[2],
            "expected Crisp < Smooth < Cinematic settle ticks, got {counts:?}"
        );
    }

    #[test]
    fn orbit_preserves_distance_and_clamps_pitch() {
        let mut cam = OrbitFlyCamera::default();
        let d0 = cam.distance();
        cam.orbit(120.0, 50_000.0);
        settle(&mut cam, 1.0 / 60.0, 400);
        assert!((cam.distance() - d0).abs() < 1e-4);
        let dir = (cam.eye - cam.target).normalize();
        assert!(dir.y <= MAX_PITCH_RAD.sin() + 1e-4);

        cam.orbit(-45.0, -100_000.0);
        settle(&mut cam, 1.0 / 60.0, 400);
        assert!((cam.distance() - d0).abs() < 1e-4);
        let dir_low = (cam.eye - cam.target).normalize();
        assert!(dir_low.y >= -MAX_PITCH_RAD.sin() - 1e-4);
    }

    #[test]
    fn space_and_c_vertical_movement_works_in_orbit_rmb_freefly_and_spaceflight() {
        // 1. Orbit + RMB hold-fly: Space moves UP (+Y), C moves DOWN (-Y).
        let mut cam = OrbitFlyCamera::default();
        cam.set_hold_fly(true);
        let y0 = cam.eye.y;
        let offset0 = cam.target - cam.eye;
        cam.set_fly_input(FlyInput {
            up: 1.0,
            ..FlyInput::default()
        });
        for _ in 0..20 {
            assert!(cam.tick(1.0 / 60.0));
        }
        assert!(cam.eye.y > y0 + 0.3, "Orbit+RMB Space must ascend");
        assert!(((cam.target - cam.eye) - offset0).length() < 1e-4);

        let y_high = cam.eye.y;
        cam.set_fly_input(FlyInput {
            up: -1.0,
            ..FlyInput::default()
        });
        for _ in 0..35 {
            assert!(cam.tick(1.0 / 60.0));
        }
        assert!(cam.eye.y < y_high - 0.3, "Orbit+RMB C must descend");

        // Release RMB + keys -> glides cleanly to rest (`tick == false`).
        cam.set_hold_fly(false);
        cam.set_fly_input(FlyInput::default());
        let coast = settle(&mut cam, 1.0 / 60.0, 400);
        assert!(coast > 0 && coast < 400);
        assert!(!cam.tick(1.0 / 60.0));

        // 2. FreeFly: Space ascends, C descends, Shift fast / Ctrl slow scale velocity.
        cam.reset();
        cam.set_mode(NavMode::FreeFly);
        let y_ff0 = cam.eye.y;
        cam.set_fly_input(FlyInput {
            up: 1.0,
            fast: true,
            ..FlyInput::default()
        });
        for _ in 0..15 {
            assert!(cam.tick(1.0 / 60.0));
        }
        let dy_fast = cam.eye.y - y_ff0;
        assert!(dy_fast > 0.5);

        cam.reset();
        let y_ff1 = cam.eye.y;
        cam.set_fly_input(FlyInput {
            up: 1.0,
            slow: true,
            ..FlyInput::default()
        });
        for _ in 0..15 {
            assert!(cam.tick(1.0 / 60.0));
        }
        let dy_slow = cam.eye.y - y_ff1;
        assert!(dy_slow > 0.0 && dy_fast > dy_slow * 10.0);

        // 3. Spaceflight: Space thrusts along local ship-up, C thrusts opposite.
        cam.reset();
        cam.set_mode(NavMode::Spaceflight);
        let (_, _, local_up) = cam.basis();
        let eye0 = cam.eye;
        cam.set_fly_input(FlyInput {
            up: 1.0,
            ..FlyInput::default()
        });
        for _ in 0..20 {
            assert!(cam.tick(1.0 / 60.0));
        }
        let delta_up = cam.eye - eye0;
        assert!(delta_up.normalize().dot(local_up) > 0.999);

        let eye1 = cam.eye;
        cam.set_fly_input(FlyInput {
            up: -1.0,
            ..FlyInput::default()
        });
        for _ in 0..40 {
            assert!(cam.tick(1.0 / 60.0));
        }
        assert!((cam.eye - eye1).dot(local_up) < -0.3);
    }

    #[test]
    fn maya_and_studio_drag_schemes_match_bindings() {
        // Studio scheme in Orbit mode.
        let mut cam = OrbitFlyCamera {
            scheme: NavScheme::Studio,
            ..OrbitFlyCamera::default()
        };
        assert_eq!(
            cam.resolve_drag(PointerButton::Left, false),
            Some(DragAction::Orbit)
        );
        assert_eq!(
            cam.resolve_drag(PointerButton::Middle, false),
            Some(DragAction::Pan)
        );
        assert_eq!(
            cam.resolve_drag(PointerButton::Right, false),
            Some(DragAction::FlyLook)
        );
        assert_eq!(
            cam.resolve_drag(PointerButton::Right, true),
            Some(DragAction::Dolly)
        );

        // Maya scheme in Orbit mode: Alt+LMB orbit, Alt+MMB/MMB pan, Alt+RMB dolly, RMB fly, plain LMB none.
        cam.scheme = NavScheme::Maya;
        assert_eq!(
            cam.resolve_drag(PointerButton::Left, true),
            Some(DragAction::Orbit)
        );
        assert_eq!(cam.resolve_drag(PointerButton::Left, false), None);
        assert_eq!(
            cam.resolve_drag(PointerButton::Middle, true),
            Some(DragAction::Pan)
        );
        assert_eq!(
            cam.resolve_drag(PointerButton::Middle, false),
            Some(DragAction::Pan)
        );
        assert_eq!(
            cam.resolve_drag(PointerButton::Right, true),
            Some(DragAction::Dolly)
        );
        assert_eq!(
            cam.resolve_drag(PointerButton::Right, false),
            Some(DragAction::FlyLook)
        );

        // Maya Alt+RMB drag dolly zooms in smoothly and settles.
        let d0 = cam.distance();
        cam.dolly_drag(40.0, 40.0);
        settle(&mut cam, 1.0 / 60.0, 400);
        assert!(cam.distance() < d0);

        // Cursor-aware dolly shifts target toward cursor when zooming in.
        cam.reset();
        let tgt0 = cam.target;
        cam.dolly_at(3.0, Some([0.8, 0.4]), 16.0 / 9.0);
        settle(&mut cam, 1.0 / 60.0, 400);
        assert!(cam.target.x > tgt0.x + 0.05);
        assert!(cam.target.y > tgt0.y + 0.02);
    }

    #[test]
    fn spaceflight_six_dof_roll_local_thrust_and_no_gimbal_lock() {
        let mut cam = OrbitFlyCamera::default();
        cam.set_mode(NavMode::Spaceflight);
        cam.feel = NavFeel::Crisp;

        // 1. Pitch well past +90 deg (no gimbal clamp or flip).
        cam.look_free(0.0, -450.0); // ~+2.025 rad (~116 deg) pitch up
        settle(&mut cam, 1.0 / 60.0, 400);
        let (fwd, right, up) = cam.basis();
        assert!(
            up.y < -0.1,
            "expected inverted camera past zenith, got up={up:?}"
        );
        assert!((fwd.length() - 1.0).abs() < 1e-5);
        assert!((right.length() - 1.0).abs() < 1e-5);
        assert!((up.length() - 1.0).abs() < 1e-5);
        assert!(fwd.dot(right).abs() < 1e-5);
        assert!(fwd.dot(up).abs() < 1e-5);
        assert!(right.dot(up).abs() < 1e-5);

        // 2. Roll 90 deg via E (`roll = +1.0`) -> fwd stays invariant, local up rotates toward right.
        cam.reset();
        let (fwd0, right0, up0) = cam.basis();
        cam.set_fly_input(FlyInput {
            roll: 1.0,
            ..FlyInput::default()
        });
        for _ in 0..55 {
            assert!(cam.tick(1.0 / 60.0));
        }
        cam.set_fly_input(FlyInput::default());
        settle(&mut cam, 1.0 / 60.0, 400);
        let (fwd_rolled, _, up_rolled) = cam.basis();
        assert!(fwd_rolled.dot(fwd0) > 0.999, "roll must preserve forward");
        assert!(
            up_rolled.dot(right0) > 0.5 && up_rolled.dot(up0) < 0.8,
            "E roll must tilt camera up toward right, got up_rolled={up_rolled:?}"
        );

        // 3. Local-space Space thrust after rolling moves along `up_rolled`, not world +Y.
        let eye0 = cam.eye;
        cam.set_fly_input(FlyInput {
            up: 1.0,
            ..FlyInput::default()
        });
        for _ in 0..20 {
            assert!(cam.tick(1.0 / 60.0));
        }
        let move_dir = (cam.eye - eye0).normalize();
        assert!(
            move_dir.dot(up_rolled) > 0.999,
            "Spaceflight thrust must use local up, got dot={}",
            move_dir.dot(up_rolled)
        );
    }

    #[test]
    fn space_key_disambiguation_matches_csg_studio() {
        // Idle in Orbit: Space toggles Play/Pause, NOT flight.
        assert!(!is_flight_nav_active(NavMode::Orbit, false, true, false));
        assert!(should_space_toggle_playback(
            NavMode::Orbit,
            false,
            true,
            false
        ));

        // RMB held in Orbit: Space flies UP and NEVER toggles playback.
        assert!(is_flight_nav_active(NavMode::Orbit, true, true, false));
        assert!(!should_space_toggle_playback(
            NavMode::Orbit,
            true,
            true,
            false
        ));

        // FreeFly / Spaceflight with active viewport: Space flies UP and NEVER toggles playback.
        for mode in [NavMode::FreeFly, NavMode::Spaceflight] {
            assert!(is_flight_nav_active(mode, false, true, false));
            assert!(!should_space_toggle_playback(mode, false, true, false));
            assert!(is_flight_nav_active(mode, true, false, false));
            assert!(!should_space_toggle_playback(mode, true, false, false));
        }

        // When egui wants keyboard input (typing), neither flight nor playback triggers.
        for mode in NavMode::ALL {
            assert!(!is_flight_nav_active(mode, true, true, true));
            assert!(!should_space_toggle_playback(mode, false, true, true));
        }
    }

    #[test]
    fn mode_switch_preserves_eye_and_view_direction() {
        let mut cam = OrbitFlyCamera::default();
        cam.orbit(80.0, 25.0);
        settle(&mut cam, 1.0 / 60.0, 400);
        let eye_a = cam.eye;
        let (fwd_a, _, _) = cam.basis();

        cam.set_mode(NavMode::FreeFly);
        assert!((cam.eye - eye_a).length() < 1e-4);
        assert!(cam.basis().0.dot(fwd_a) > 0.9999);

        cam.set_mode(NavMode::Spaceflight);
        assert!((cam.eye - eye_a).length() < 1e-4);
        assert!(cam.basis().0.dot(fwd_a) > 0.9999);

        cam.set_mode(NavMode::Orbit);
        assert!((cam.eye - eye_a).length() < 1e-4);
        assert!(cam.basis().0.dot(fwd_a) > 0.9999);
    }

    #[test]
    fn dolly_clamps_to_safe_bounds() {
        let mut cam = OrbitFlyCamera::default();
        for _ in 0..40 {
            cam.dolly_at(10.0, None, 1.0);
        }
        settle(&mut cam, 1.0 / 60.0, 400);
        assert!(cam.distance() >= MIN_ORBIT_DIST - 1e-5);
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
