//! Persistent user preferences and window geometry stored in `~/.nv-rs/nv-demo.json`.
//!
//! What: serializes window position/size/maximized state, [`DemoSettings`], camera navigation
//! settings/pose, the selected scene (by descriptor id), the viewport toolbar edge and the
//! `egui_dock` panel layout (APP:F19) to JSON using atomic write-and-rename.
//! Why: preserves scene tuning across sessions without losing defaults when new fields are
//! added (`#[serde(default)]`).
//! How: [`load_from`] reads the file section by section (one top-level key at a time), so one
//! unreadable section (renamed enum variant, type change) only resets that section. When the file
//! exists but cannot be read in full, [`LoadReport::problem`] says why and the caller must not
//! overwrite it: `DemoApp` then runs a [`PersistWorker`] without a target path, which writes
//! nowhere for the whole session, so the user's file stays byte-for-byte intact until they fix or
//! delete it.
//! Used by: `crate::main` (`Runner` and `DemoApp`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use camera::input::NavScheme;
use camera::{CameraPose, NavFeel, NavMode};
use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};

use crate::demo_anim::DemoAnimator;
use crate::renderer::DemoSettings;
use crate::ui::{DockTab, UiTheme};
use crate::viewport_toolbar::ToolbarEdge;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: 1280,
            height: 720,
            maximized: false,
        }
    }
}

impl WindowState {
    pub fn sanitized(self) -> Self {
        Self {
            x: self.x.filter(|&v| (-16384..=16384).contains(&v)),
            y: self.y.filter(|&v| (-16384..=16384).contains(&v)),
            width: self.width.clamp(320, 16384),
            height: self.height.clamp(240, 16384),
            maximized: self.maximized,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedPose {
    pub eye: [f32; 3],
    pub orientation: [f32; 4],
    pub fov_y: f32,
    pub znear: f32,
    pub zfar: f32,
}

impl SavedPose {
    pub fn from_pose(pose: CameraPose) -> Self {
        Self {
            eye: pose.eye.to_array(),
            orientation: pose.orientation.to_array(),
            fov_y: pose.fov_y,
            znear: pose.znear,
            zfar: pose.zfar,
        }
    }

    pub fn to_pose(self) -> Option<CameraPose> {
        let eye = Vec3::from_array(self.eye);
        let q = Quat::from_array(self.orientation);
        if !eye.is_finite()
            || !q.is_finite()
            || q.length_squared() < 1e-6
            || !self.fov_y.is_finite()
            || self.fov_y <= 0.0
            || !self.znear.is_finite()
            || self.znear <= 0.0
            || !self.zfar.is_finite()
            || self.zfar <= self.znear
        {
            return None;
        }
        Some(CameraPose {
            eye,
            orientation: q.normalize(),
            fov_y: self.fov_y,
            znear: self.znear,
            zfar: self.zfar,
        })
    }
}

/// Serde remote definition for [`NavMode`] keeping exact PascalCase on-disk JSON compatibility
/// (`"FpsFly"`, `"Turntable"`, ...) while also accepting `camera`'s native `snake_case` aliases.
#[derive(Serialize, Deserialize)]
#[serde(remote = "NavMode")]
enum NavModeDef {
    #[serde(alias = "turntable")]
    Turntable,
    #[serde(alias = "euler_turntable")]
    EulerTurntable,
    #[serde(alias = "trackball")]
    Trackball,
    #[serde(alias = "fps_fly")]
    FpsFly,
    #[serde(alias = "space_sim")]
    SpaceSim,
    #[serde(alias = "space_sim_locked")]
    SpaceSimLocked,
    #[serde(alias = "quat_flight")]
    QuatFlight,
    #[serde(alias = "quat_flight_locked")]
    QuatFlightLocked,
}

/// Serde remote definition for [`NavScheme`] keeping exact PascalCase on-disk JSON compatibility
/// while also accepting `camera`'s native `snake_case` aliases.
#[derive(Serialize, Deserialize)]
#[serde(remote = "NavScheme")]
enum NavSchemeDef {
    #[serde(alias = "default")]
    Default,
    #[serde(alias = "studio")]
    Studio,
    #[serde(alias = "maya")]
    Maya,
    #[serde(alias = "houdini")]
    Houdini,
    #[serde(alias = "blender")]
    Blender,
    #[serde(alias = "unreal")]
    Unreal,
}

/// Serde remote definition for [`NavFeel`] keeping exact PascalCase on-disk JSON compatibility
/// while also accepting `camera`'s native `snake_case` aliases.
#[derive(Serialize, Deserialize)]
#[serde(remote = "NavFeel")]
enum NavFeelDef {
    #[serde(alias = "sharp")]
    Sharp,
    #[serde(alias = "smooth")]
    Smooth,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraState {
    #[serde(with = "NavModeDef")]
    pub mode: NavMode,
    #[serde(with = "NavModeDef")]
    pub fly_mode: NavMode,
    #[serde(with = "NavSchemeDef")]
    pub scheme: NavScheme,
    #[serde(with = "NavFeelDef")]
    pub feel: NavFeel,
    pub pose: Option<SavedPose>,
}

impl Default for CameraState {
    fn default() -> Self {
        Self {
            mode: NavMode::Turntable,
            fly_mode: NavMode::FpsFly,
            scheme: NavScheme::Default,
            feel: NavFeel::Sharp,
            pose: None,
        }
    }
}

impl CameraState {
    #[inline]
    pub const fn nav_mode(&self) -> NavMode {
        self.mode
    }

    #[inline]
    pub const fn nav_fly_mode(&self) -> NavMode {
        self.fly_mode
    }

    #[inline]
    pub const fn nav_scheme(&self) -> NavScheme {
        self.scheme
    }

    #[inline]
    pub const fn nav_feel(&self) -> NavFeel {
        self.feel
    }

    pub fn from_runtime(
        mode: NavMode,
        fly_mode: NavMode,
        scheme: NavScheme,
        feel: NavFeel,
        pose: CameraPose,
    ) -> Self {
        Self {
            mode,
            fly_mode,
            scheme,
            feel,
            pose: Some(SavedPose::from_pose(pose)),
        }
    }
}

/// Selected CSG scene stored by stable descriptor id and variant label, so a registry reorder in
/// `csg-scenes` does not open a different scene than the one saved (`settings.csg_mode` is only
/// a 1-based registry index and is kept as the fallback for files written before this field).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedScene {
    /// `SceneDescriptor::id` (`""` = Classic fractal, no CSG scene).
    pub id: String,
    /// Selected entry of `SceneDescriptor::variant_labels` (`""` when the scene has none).
    pub variant: String,
}

/// Persisted part of `viewport_toolbar::ToolbarState` (the measured extents are runtime-only).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedToolbar {
    pub edge: ToolbarEdge,
    pub expanded: bool,
    /// The user's possession-toolbar choices (manual collapse, pin).
    pub possess_bar: crate::viewport_toolbar::PossessBarPrefs,
    /// Active Maya-style viewport tool (`Q` Select / `W` Move / `E` Rotate / `R` Scale).
    pub viewport_tool: crate::gizmo_host::ViewportTool,
    /// Coordinate space for the 3D transform gizmo (`Local` / `Global`).
    pub gizmo_space: crate::gizmo_host::GizmoSpaceMode,
}

impl Default for PersistedToolbar {
    fn default() -> Self {
        let d = crate::viewport_toolbar::ToolbarState::default();
        Self {
            edge: d.edge,
            expanded: d.expanded,
            possess_bar: crate::viewport_toolbar::PossessBarPrefs::default(),
            viewport_tool: crate::gizmo_host::ViewportTool::default(),
            gizmo_space: crate::gizmo_host::GizmoSpaceMode::default(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedState {
    pub window: WindowState,
    pub theme: UiTheme,
    pub settings: DemoSettings,
    pub ocean: crate::app_events::OceanParams,
    pub demo_anim: DemoAnimator,
    pub camera: CameraState,
    pub flight_lab: crate::flight::lab::PersistedLabPrefs,
    pub flight_player: crate::flight::player::PersistedPlayerPrefs,
    pub scene: Option<SavedScene>,
    pub viewport_toolbar: PersistedToolbar,
    /// `egui_dock::DockState<DockTab>` as JSON (`DockState` has no `PartialEq`, which the
    /// save-on-change check needs). [`load_from`] only keeps a layout that
    /// [`dock_state_from_value`] accepts.
    pub dock: Option<serde_json::Value>,
}

/// Serializes the live dock layout for [`PersistedState::dock`].
///
/// Node rectangles are layout output that `DockArea` recomputes every frame: they are zeroed, so
/// a resize alone does not mark the file dirty, and a node not shown yet (`Rect::NOTHING`, made of
/// infinities, which JSON writes as `null` and cannot read back) still saves. The result is
/// decoded once more, so a layout this module could not load is never written.
pub fn dock_state_to_value(
    dock: &egui_dock::DockState<DockTab>,
) -> Result<serde_json::Value, String> {
    let mut dock = dock.clone();
    for (_, node) in dock.iter_all_nodes_mut() {
        node.set_rect(egui::Rect::ZERO);
        if let Some(leaf) = node.get_leaf_mut() {
            leaf.viewport = egui::Rect::ZERO;
        }
    }
    let value = serde_json::to_value(&dock)
        .map_err(|e| format!("dock layout serialization failed: {e}"))?;
    dock_state_from_value(&value)
        .map_err(|e| format!("dock layout does not read back ({e}); not saved"))?;
    Ok(value)
}

/// Outcome of inspecting and normalizing a persisted `egui_dock` JSON tree for legacy
/// `FlightLab` / `FlightPlayer` tabs (merged into `DockTab::Flight`).
struct LegacyDockMigration {
    saw_legacy: bool,
    inserted_flight: bool,
    emptied_leaf: bool,
}

/// Recursively rewrites legacy `"FlightPlayer"` / `"FlightLab"` tab entries inside an
/// `egui_dock::DockState` JSON value into the unified `"Flight"` tab while clamping each leaf's
/// `"active"` index.
fn migrate_legacy_dock_node(val: &mut serde_json::Value, state: &mut LegacyDockMigration) {
    match val {
        serde_json::Value::Array(items) => {
            for item in items {
                migrate_legacy_dock_node(item, state);
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::Array(tabs)) = map.get_mut("tabs") {
                let has_player = tabs.iter().any(|t| t.as_str() == Some("FlightPlayer"));
                let has_lab = tabs.iter().any(|t| t.as_str() == Some("FlightLab"));
                if has_player || has_lab {
                    state.saw_legacy = true;
                    let had_tabs = !tabs.is_empty();
                    let mut out = Vec::with_capacity(tabs.len());
                    for tab in tabs.drain(..) {
                        match tab.as_str() {
                            Some("FlightPlayer") => {
                                if !state.inserted_flight {
                                    out.push(serde_json::Value::String("Flight".to_string()));
                                    state.inserted_flight = true;
                                }
                            }
                            Some("FlightLab") => {
                                if !has_player && !state.inserted_flight {
                                    out.push(serde_json::Value::String("Flight".to_string()));
                                    state.inserted_flight = true;
                                }
                            }
                            _ => out.push(tab),
                        }
                    }
                    let new_len = out.len();
                    *tabs = out;
                    if had_tabs && new_len == 0 {
                        state.emptied_leaf = true;
                    }
                    if let Some(active) = map.get_mut("active")
                        && let Some(idx) = active.as_u64()
                    {
                        let clamped = if new_len == 0 {
                            0
                        } else {
                            (idx as usize).min(new_len - 1)
                        };
                        *active = serde_json::Value::from(clamped);
                    }
                }
            }
            for child in map.values_mut() {
                migrate_legacy_dock_node(child, state);
            }
        }
        _ => {}
    }
}

/// Returns `(migrated_value, migration_status)` after normalizing any legacy `FlightPlayer` /
/// `FlightLab` tab references into `"Flight"`.
fn migrate_legacy_dock_value(value: &serde_json::Value) -> (serde_json::Value, LegacyDockMigration) {
    let mut cloned = value.clone();
    let mut state = LegacyDockMigration {
        saw_legacy: false,
        inserted_flight: false,
        emptied_leaf: false,
    };
    migrate_legacy_dock_node(&mut cloned, &mut state);
    (cloned, state)
}

/// Decodes a persisted dock layout. It must hold every [`DockTab`] exactly once: tabs cannot be
/// closed in the UI, so a layout missing one (or holding one twice) was not written by us and
/// would leave a panel unreachable.
///
/// Legacy `nv-demo.json` layouts containing `"FlightPlayer"` and `"FlightLab"` are migrated
/// transparently in-place to `"Flight"` when doing so leaves no empty dock leaves.
pub fn dock_state_from_value(
    value: &serde_json::Value,
) -> Result<egui_dock::DockState<DockTab>, String> {
    let (normalized, mig) = migrate_legacy_dock_value(value);
    if mig.emptied_leaf {
        return Err(
            "legacy FlightLab/FlightPlayer split layout leaves an empty dock leaf".to_string(),
        );
    }
    let dock: egui_dock::DockState<DockTab> =
        serde_json::from_value(normalized).map_err(|e| e.to_string())?;
    for tab in DockTab::ALL {
        let n = dock.iter_all_tabs().filter(|(_, t)| **t == tab).count();
        if n != 1 {
            return Err(format!("layout holds the {tab:?} tab {n} times (expected once)"));
        }
    }
    Ok(dock)
}

/// Result of reading the config file.
#[derive(Debug)]
pub struct LoadReport {
    /// Everything that could be read; unreadable sections keep their defaults.
    pub state: PersistedState,
    /// `Some` when the file exists but could not be read in full. The caller must not overwrite
    /// the file in this case (it would replace the unreadable sections with defaults).
    pub problem: Option<String>,
}

pub fn config_path() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    Some(PathBuf::from(home).join(".nv-rs").join("nv-demo.json"))
}

pub fn load() -> LoadReport {
    let Some(path) = config_path() else {
        return LoadReport {
            state: PersistedState::default(),
            problem: None,
        };
    };
    load_from(&path)
}

pub fn load_from(path: &Path) -> LoadReport {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return LoadReport {
                state: PersistedState::default(),
                problem: None,
            };
        }
        Err(e) => {
            return LoadReport {
                state: PersistedState::default(),
                problem: Some(format!("cannot read '{}': {e}", path.display())),
            };
        }
    };
    let (state, errors) = parse_sections(&text);
    let problem = (!errors.is_empty()).then(|| {
        format!(
            "'{}' is not fully readable ({}); it is left untouched and settings are not saved this session",
            path.display(),
            errors.join("; ")
        )
    });
    LoadReport { state, problem }
}

/// Deserializes every top-level section on its own so one bad section only resets itself.
fn parse_sections(text: &str) -> (PersistedState, Vec<String>) {
    let mut st = PersistedState::default();
    let mut errors = Vec::new();
    let root: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            errors.push(format!("invalid JSON: {e}"));
            return (st, errors);
        }
    };
    let Some(obj) = root.as_object() else {
        errors.push("top level is not a JSON object".to_string());
        return (st, errors);
    };
    fn section<T: serde::de::DeserializeOwned>(
        obj: &serde_json::Map<String, serde_json::Value>,
        key: &str,
        slot: &mut T,
        errors: &mut Vec<String>,
    ) {
        if let Some(v) = obj.get(key) {
            match serde_json::from_value::<T>(v.clone()) {
                Ok(parsed) => *slot = parsed,
                Err(e) => errors.push(format!("section '{key}': {e}")),
            }
        }
    }
    section(obj, "window", &mut st.window, &mut errors);
    section(obj, "theme", &mut st.theme, &mut errors);
    section(obj, "settings", &mut st.settings, &mut errors);
    section(obj, "ocean", &mut st.ocean, &mut errors);
    st.ocean = st.ocean.sanitized();
    section(obj, "demo_anim", &mut st.demo_anim, &mut errors);
    section(obj, "camera", &mut st.camera, &mut errors);
    section(obj, "flight_lab", &mut st.flight_lab, &mut errors);
    section(obj, "flight_player", &mut st.flight_player, &mut errors);
    section(obj, "scene", &mut st.scene, &mut errors);
    section(obj, "viewport_toolbar", &mut st.viewport_toolbar, &mut errors);
    section(obj, "dock", &mut st.dock, &mut errors);
    if let Some(raw_dock) = st.dock.as_ref() {
        let (_, mig) = migrate_legacy_dock_value(raw_dock);
        match dock_state_from_value(raw_dock) {
            Ok(dock) if mig.saw_legacy => match dock_state_to_value(&dock) {
                Ok(migrated) => st.dock = Some(migrated),
                Err(e) => {
                    errors.push(format!("section 'dock': {e}"));
                    st.dock = None;
                }
            },
            Ok(_) => {}
            Err(_) if mig.saw_legacy && mig.emptied_leaf => {
                // Legacy split-pane FlightLab layout cannot be collapsed in place without
                // leaving an empty leaf; reset to the default dock layout cleanly without
                // treating a schema upgrade as file corruption.
                st.dock = None;
            }
            Err(e) => {
                errors.push(format!("section 'dock': {e}"));
                st.dock = None;
            }
        }
    }
    (st, errors)
}

pub fn save_to(path: &Path, state: &PersistedState) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_string_pretty(state).map_err(std::io::Error::other)?;
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(json.as_bytes())?;
        file.flush()?;
        file.sync_all()?;
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        if let Err(rm_err) = std::fs::remove_file(&tmp) {
            eprintln!(
                "nv-demo persist cleanup failed for '{}': {rm_err}",
                tmp.display()
            );
        }
        return Err(err);
    }
    Ok(())
}

#[derive(Default)]
struct PersistSlot {
    pending: Option<PersistedState>,
    shutdown: bool,
}

/// Asynchronous background persistence worker coalescing [`PersistedState`] saves off the UI thread.
///
/// Guarantees that `serde_json` formatting and `File::sync_all` (`FlushFileBuffers`) never stall
/// the 60 Hz UI loop, while flushing the latest snapshot cleanly on shutdown.
pub struct PersistWorker {
    slot: Arc<(Mutex<PersistSlot>, Condvar)>,
    handle: Option<JoinHandle<()>>,
    /// Same target as the thread's; used for synchronous saves when the thread failed to spawn.
    target_path: Option<PathBuf>,
}

impl PersistWorker {
    /// Spawns a background persistence thread targeting the default [`config_path`].
    pub fn spawn() -> Self {
        Self::spawn_for_path(config_path())
    }

    /// Spawns a background persistence thread writing to `target_path` (`None` writes nowhere).
    pub fn spawn_for_path(target_path: Option<PathBuf>) -> Self {
        let slot = Arc::new((Mutex::new(PersistSlot::default()), Condvar::new()));
        let worker_slot = Arc::clone(&slot);
        let thread_target = target_path.clone();
        let spawned = std::thread::Builder::new()
            .name("nv-demo-persist".to_string())
            .spawn(move || {
                let (lock, cvar) = &*worker_slot;
                loop {
                    let next = {
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.pending.is_none() && !guard.shutdown {
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        match guard.pending.take() {
                            Some(st) => Some(st),
                            None if guard.shutdown => None,
                            None => continue,
                        }
                    };
                    let Some(state) = next else {
                        break;
                    };
                    if let Some(ref path) = thread_target
                        && let Err(e) = save_to(path, &state)
                    {
                        eprintln!("nv-demo persist save failed ('{}'): {e}", path.display());
                    }
                }
            });
        let handle = match spawned {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!("nv-demo persist thread spawn failed ({e}); saving synchronously");
                None
            }
        };
        Self {
            slot,
            handle,
            target_path,
        }
    }

    /// Synchronous save to `target_path` (only used when the worker thread is unavailable).
    fn save_now(&self, state: &PersistedState) {
        if let Some(ref path) = self.target_path
            && let Err(e) = save_to(path, state)
        {
            eprintln!("nv-demo persist save failed ('{}'): {e}", path.display());
        }
    }

    /// Coalesces `state` as the latest pending save and wakes the background worker (non-blocking).
    pub fn enqueue(&self, state: PersistedState) {
        if self.handle.is_none() {
            self.save_now(&state);
            return;
        }
        let (lock, cvar) = &*self.slot;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.pending = Some(state);
        cvar.notify_one();
    }

    /// Enqueues an optional final state, signals shutdown, and waits for durable completion.
    pub fn flush_and_join(&mut self, final_state: Option<PersistedState>) {
        if self.handle.is_none() {
            if let Some(st) = final_state {
                self.save_now(&st);
            }
            return;
        }
        {
            let (lock, cvar) = &*self.slot;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(st) = final_state {
                guard.pending = Some(st);
            }
            guard.shutdown = true;
            cvar.notify_one();
        }
        if let Some(handle) = self.handle.take()
            && let Err(e) = handle.join()
        {
            eprintln!("nv-demo persist worker join error: {e:?}");
        }
    }
}

impl Drop for PersistWorker {
    fn drop(&mut self) {
        self.flush_and_join(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_preserves_window_settings_and_camera() {
        let mut state = PersistedState {
            window: WindowState {
                x: Some(120),
                y: Some(80),
                width: 1600,
                height: 900,
                maximized: true,
            },
            ..PersistedState::default()
        };
        state.settings.sat_count = 6;
        state.settings.sat_seed = 777;
        state.settings.glass_absorb = 5.5;
        state.settings.csg_mode = 2;
        state.settings.csg_asset_idx = 5;
        state.settings.csg_time_of_day = 2;
        state.settings.csg_wetness = 0.72;
        state.settings.csg_traffic_on = true;
        state.settings.csg_traffic_speed = 1.4;
        state.settings.capture_source = crate::renderer::CaptureSource::FullWindow;
        state.settings.cam_smooth_tau = 0.25;
        state.settings.time_scale = 0.5;
        state.settings.record_shutter_subframes = 4;
        state.settings.exv_profile = crate::exv_export::ExvProfile::Hybrid;
        state.settings.exv_routing = crate::exv_export::ExvRouting::new(
            crate::exv_export::ExvLayerMask::PRESET_COMP_VFX,
            crate::exv_export::ExvBeautySource::RawLinear,
        );
        state.settings.overlay.kinds |= crate::overlay::OverlayKind::Frustum.bit();
        state.settings.hidden_semantics = 0b101;
        state.settings.hidden_osm_classes = 0b1101;
        state.flight_player.selected_track_id = "landmark_slalom".to_string();
        state.flight_player.shuffle = true;
        state.flight_player.shuffle_seed = 99;
        state.flight_lab.duration_s = 22.0;
        state.flight_lab.manual_looping = false;
        state.flight_lab.manual_keyframes = vec![
            crate::flight::lab::ManualKeyframe {
                pos: [-12.0, 4.0, -30.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
                focal_mm: 35.0,
            },
            crate::flight::lab::ManualKeyframe {
                pos: [18.0, 8.0, 40.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
                focal_mm: 50.0,
            },
        ];
        state.camera = CameraState::from_runtime(
            NavMode::Trackball,
            NavMode::QuatFlightLocked,
            NavScheme::Blender,
            NavFeel::Smooth,
            CameraPose::from_eye_forward_up(
                Vec3::new(1.0, 2.0, 3.0),
                Vec3::NEG_Z,
                Vec3::Y,
                0.8,
                0.05,
                200.0,
            ),
        );

        let dir = std::env::temp_dir().join(format!("nv_demo_persist_{}", std::process::id()));
        let path = dir.join("nv-demo.json");
        state.scene = Some(SavedScene {
            id: "inspector".to_string(),
            variant: "Robotaxi".to_string(),
        });
        state.viewport_toolbar = PersistedToolbar {
            edge: ToolbarEdge::Left,
            expanded: false,
            possess_bar: crate::viewport_toolbar::PossessBarPrefs {
                user_collapsed: true,
                pinned: true,
            },
            viewport_tool: crate::gizmo_host::ViewportTool::Rotate,
            gizmo_space: crate::gizmo_host::GizmoSpaceMode::Global,
        };
        save_to(&path, &state).expect("save_to");
        let report = load_from(&path);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(report.problem, None);
        let loaded = report.state;
        assert_eq!(loaded, state);
        assert_eq!(
            loaded.settings.exv_profile,
            crate::exv_export::ExvProfile::Hybrid
        );
        assert_eq!(
            loaded.settings.exv_routing,
            crate::exv_export::ExvRouting::new(
                crate::exv_export::ExvLayerMask::PRESET_COMP_VFX,
                crate::exv_export::ExvBeautySource::RawLinear,
            )
        );
        assert!(loaded.settings.overlay.shows(crate::overlay::OverlayKind::Frustum));
        assert_eq!(loaded.settings.hidden_semantics, 0b101);
        assert_eq!(loaded.settings.hidden_osm_classes, 0b1101);
        assert_eq!(loaded.flight_player.selected_track_id, "landmark_slalom");
        assert_eq!(loaded.flight_lab.manual_keyframes.len(), 2);
        assert_eq!(loaded.camera.nav_mode(), NavMode::Trackball);
        assert_eq!(loaded.camera.nav_fly_mode(), NavMode::QuatFlightLocked);
        assert_eq!(loaded.camera.nav_scheme(), NavScheme::Blender);
        assert_eq!(loaded.camera.nav_feel(), NavFeel::Smooth);
        assert!(loaded.camera.pose.and_then(|p| p.to_pose()).is_some());
    }

    #[test]
    fn partial_json_falls_back_to_defaults() {
        let dir = std::env::temp_dir().join(format!("nv_demo_partial_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("nv-demo.json");
        std::fs::write(
            &path,
            r#"{"window":{"width":1440},"settings":{"sat_count":9}}"#,
        )
        .expect("write");

        let report = load_from(&path);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(report.problem, None);
        let loaded = report.state;
        assert_eq!(loaded.scene, None);
        assert_eq!(loaded.viewport_toolbar, PersistedToolbar::default());
        assert_eq!(loaded.window.width, 1440);
        assert_eq!(loaded.window.height, 720);
        assert_eq!(loaded.settings.sat_count, 9);
        assert_eq!(loaded.settings.sat_seed, DemoSettings::default().sat_seed);
        assert_eq!(
            loaded.settings.capture_source,
            crate::renderer::CaptureSource::Viewport
        );
        assert_eq!(loaded.settings.cam_smooth_tau, 0.0);
        assert_eq!(loaded.settings.time_scale, 1.0);
        assert_eq!(loaded.settings.record_shutter_subframes, 1);
        assert_eq!(
            loaded.settings.exv_profile,
            crate::exv_export::ExvProfile::default()
        );
        assert_eq!(
            loaded.settings.exv_routing,
            crate::exv_export::ExvRouting::default()
        );
        assert!(!loaded.settings.overlay.shows(crate::overlay::OverlayKind::Frustum));
        assert_eq!(loaded.settings.hidden_semantics, 0);
        assert_eq!(loaded.settings.hidden_osm_classes, 0);
        assert!(loaded.flight_player.selected_track_id.is_empty());
        assert!(loaded.flight_lab.manual_keyframes.is_empty());
        assert_eq!(loaded.camera.nav_fly_mode(), NavMode::FpsFly);
    }

    #[test]
    fn persist_worker_coalesces_and_flushes_latest_state_on_shutdown() {
        let dir = std::env::temp_dir().join(format!(
            "nv_demo_persist_worker_{}",
            std::process::id()
        ));
        let path = dir.join("nv-demo.json");
        let mut worker = PersistWorker::spawn_for_path(Some(path.clone()));
        for i in 1..=5u32 {
            let mut st = PersistedState::default();
            st.settings.sat_count = i;
            worker.enqueue(st);
        }
        let mut final_st = PersistedState::default();
        final_st.settings.sat_count = 17;
        worker.flush_and_join(Some(final_st.clone()));

        let loaded = load_from(&path).state;
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            eprintln!("test cleanup warning: {e}");
        }
        assert_eq!(loaded.settings.sat_count, 17);
    }

    /// F07: a corrupt file is reported, never overwritten, and a session without a target path
    /// writes nowhere.
    #[test]
    fn corrupt_config_is_reported_and_left_untouched() {
        let dir = std::env::temp_dir().join(format!("nv_demo_corrupt_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("nv-demo.json");
        let corrupt = r#"{"window":{"width":1440},"settings":{"sat_count":9"#;
        std::fs::write(&path, corrupt).expect("write");

        let report = load_from(&path);
        assert!(report.problem.is_some());
        assert_eq!(report.state, PersistedState::default());

        // What `DemoApp` does when `problem` is `Some`: a worker without a target path.
        let mut worker = PersistWorker::spawn_for_path(None);
        worker.enqueue(PersistedState::default());
        worker.flush_and_join(Some(PersistedState::default()));
        let after = std::fs::read_to_string(&path).expect("read back");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(after, corrupt);
    }

    /// F07: one unreadable section (unknown enum variant) only resets itself; the rest (here the
    /// Flight Lab manual keyframes and the window) still loads, and the problem is reported.
    #[test]
    fn unreadable_section_keeps_the_other_sections() {
        let dir = std::env::temp_dir().join(format!("nv_demo_section_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("nv-demo.json");
        let mut good = PersistedState::default();
        good.window.width = 1500;
        good.flight_lab.manual_keyframes = vec![
            crate::flight::lab::ManualKeyframe {
                pos: [0.0, 2.0, -9.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
                focal_mm: 35.0,
            },
            crate::flight::lab::ManualKeyframe {
                pos: [5.0, 3.0, 4.0],
                orientation: [0.0, 0.0, 0.0, 1.0],
                focal_mm: 50.0,
            },
        ];
        let mut json: serde_json::Value = serde_json::to_value(&good).expect("to_value");
        json["theme"] = serde_json::Value::String("NoSuchThemeVariant".to_string());
        std::fs::write(&path, serde_json::to_string(&json).expect("to_string")).expect("write");

        let report = load_from(&path);
        let _ = std::fs::remove_dir_all(&dir);
        let problem = report.problem.expect("problem reported");
        assert!(problem.contains("theme"), "{problem}");
        assert_eq!(report.state.window.width, 1500);
        assert_eq!(report.state.flight_lab.manual_keyframes.len(), 2);
        assert_eq!(report.state.theme, UiTheme::default());
    }

    /// F07: an existing path that cannot be read (here: a directory) is a problem, not a default.
    #[test]
    fn unreadable_path_is_a_problem_but_missing_file_is_not() {
        let dir = std::env::temp_dir().join(format!("nv_demo_unreadable_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("nv-demo.json")).expect("mkdir");
        let report = load_from(&dir.join("nv-demo.json"));
        let missing = load_from(&dir.join("absent.json"));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(report.problem.is_some());
        assert_eq!(missing.problem, None);
    }

    /// F20: without a worker thread the final state is saved synchronously, not dropped.
    #[test]
    fn flush_without_worker_thread_saves_synchronously() {
        let dir = std::env::temp_dir().join(format!("nv_demo_nothread_{}", std::process::id()));
        let path = dir.join("nv-demo.json");
        let mut worker = PersistWorker {
            slot: Arc::new((Mutex::new(PersistSlot::default()), Condvar::new())),
            handle: None,
            target_path: Some(path.clone()),
        };
        let mut st = PersistedState::default();
        st.settings.sat_count = 23;
        worker.flush_and_join(Some(st));
        let loaded = load_from(&path).state;
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(loaded.settings.sat_count, 23);
    }

    /// Serializes `dock` like [`dock_state_to_value`] but without its read-back check, to build
    /// layouts that the loader must reject.
    fn unchecked_dock_value(dock: &egui_dock::DockState<DockTab>) -> serde_json::Value {
        let mut dock = dock.clone();
        for (_, node) in dock.iter_all_nodes_mut() {
            node.set_rect(egui::Rect::ZERO);
            if let Some(leaf) = node.get_leaf_mut() {
                leaf.viewport = egui::Rect::ZERO;
            }
        }
        serde_json::to_value(&dock).expect("serialize")
    }

    /// APP:F19: a rearranged dock layout survives save + load through the atomic writer.
    #[test]
    fn dock_layout_round_trips() {
        // A never-shown layout (infinite `Rect::NOTHING` node rectangles) still saves and loads.
        let default_layout = dock_state_to_value(&crate::ui::default_dock_state())
            .expect("default layout serializes and reads back");
        dock_state_from_value(&default_layout).expect("default layout decodes");
        // A layout holding a tab twice is rejected on load and never written.
        let mut doubled = crate::ui::default_dock_state();
        let _ = doubled.main_surface_mut().split_above(
            egui_dock::NodeIndex::root(),
            0.25,
            vec![DockTab::Fractal],
        );
        assert!(dock_state_from_value(&unchecked_dock_value(&doubled)).is_err());
        assert!(dock_state_to_value(&doubled).is_err());

        let mut state = PersistedState::default();
        let dir = std::env::temp_dir().join(format!("nv_demo_dock_{}", std::process::id()));
        let path = dir.join("nv-demo.json");
        let custom = {
            let mut d = egui_dock::DockState::new(vec![
                DockTab::Viewport,
                DockTab::CameraStats,
                DockTab::Flight,
            ]);
            let s = d.main_surface_mut();
            let [_, right] =
                s.split_right(egui_dock::NodeIndex::root(), 0.6, vec![DockTab::Fractal]);
            let _ = s.split_below(right, 0.5, vec![DockTab::RenderFloor]);
            d
        };
        state.dock = Some(dock_state_to_value(&custom).expect("serialize"));
        save_to(&path, &state).expect("save_to");
        let report = load_from(&path);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(report.problem, None);
        assert_eq!(report.state, state);
        let restored =
            dock_state_from_value(report.state.dock.as_ref().expect("dock")).expect("decode");
        let tabs: Vec<DockTab> = restored.iter_all_tabs().map(|(_, t)| *t).collect();
        let expected: Vec<DockTab> = custom.iter_all_tabs().map(|(_, t)| *t).collect();
        assert_eq!(tabs, expected);
    }

    /// Legacy `nv-demo.json` layouts storing separate `FlightPlayer` + `FlightLab` tabs migrate
    /// cleanly to unified `DockTab::Flight` without disabling settings persistence.
    #[test]
    fn legacy_flight_lab_and_player_dock_migrates_cleanly() {
        fn replace_flight_with_legacy(val: &mut serde_json::Value) {
            match val {
                serde_json::Value::Array(items) => {
                    for item in items {
                        replace_flight_with_legacy(item);
                    }
                }
                serde_json::Value::Object(map) => {
                    if let Some(serde_json::Value::Array(tabs)) = map.get_mut("tabs")
                        && let Some(pos) = tabs.iter().position(|t| t.as_str() == Some("Flight"))
                    {
                        tabs[pos] = serde_json::Value::String("FlightPlayer".to_string());
                        tabs.insert(pos + 1, serde_json::Value::String("FlightLab".to_string()));
                        if let Some(active) = map.get_mut("active") {
                            *active = serde_json::Value::from(pos + 1);
                        }
                    }
                    for child in map.values_mut() {
                        replace_flight_with_legacy(child);
                    }
                }
                _ => {}
            }
        }

        // Case 1: same-leaf legacy dock (`[CameraStats, FlightPlayer, FlightLab]`) migrates in place.
        let mut legacy_same_leaf =
            dock_state_to_value(&crate::ui::default_dock_state()).expect("serialize default");
        replace_flight_with_legacy(&mut legacy_same_leaf);
        let json = serde_json::json!({ "dock": legacy_same_leaf });
        let (st, errs) = parse_sections(&json.to_string());
        assert!(errs.is_empty(), "same-leaf legacy dock must not error: {errs:?}");
        let dock_val = st.dock.expect("migrated dock must be preserved");
        let decoded = dock_state_from_value(&dock_val).expect("migrated dock must decode");
        let tabs: Vec<DockTab> = decoded.iter_all_tabs().map(|(_, t)| *t).collect();
        assert!(tabs.contains(&DockTab::Flight));
        assert_eq!(tabs.len(), DockTab::ALL.len());

        // Case 2: split-leaf legacy dock where `FlightPlayer` and `FlightLab` each lived alone
        // in their own standalone leaves cannot be collapsed without leaving an empty leaf; it
        // resets cleanly to `None` without poisoning the session (`errs.is_empty()`).
        let split_base = {
            let mut d = egui_dock::DockState::new(vec![DockTab::Viewport]);
            let s = d.main_surface_mut();
            let [vp, left] = s.split_left(
                egui_dock::NodeIndex::root(),
                0.2,
                vec![DockTab::CameraStats],
            );
            let [_, right] = s.split_right(vp, 0.7, vec![DockTab::Fractal]);
            let [_, bot_right] = s.split_below(right, 0.4, vec![DockTab::RenderFloor]);
            let _ = s.split_below(left, 0.5, vec![DockTab::Flight]);
            let _ = s.split_below(bot_right, 0.5, vec![DockTab::Flight]);
            d
        };
        let mut split_val = unchecked_dock_value(&split_base);
        // Rewrite the two standalone `"Flight"` leaves to `"FlightPlayer"` and `"FlightLab"`.
        let mut seen = 0usize;
        fn rewrite_split(v: &mut serde_json::Value, seen: &mut usize) {
            match v {
                serde_json::Value::Array(a) => {
                    for x in a {
                        rewrite_split(x, seen);
                    }
                }
                serde_json::Value::Object(m) => {
                    for x in m.values_mut() {
                        rewrite_split(x, seen);
                    }
                }
                serde_json::Value::String(s) if s == "Flight" => {
                    *s = if *seen == 0 {
                        "FlightPlayer".to_string()
                    } else {
                        "FlightLab".to_string()
                    };
                    *seen += 1;
                }
                _ => {}
            }
        }
        rewrite_split(&mut split_val, &mut seen);
        assert_eq!(seen, 2);
        let split_json = serde_json::json!({ "dock": split_val });
        let (st2, errs2) = parse_sections(&split_json.to_string());
        assert!(
            errs2.is_empty(),
            "split-leaf legacy dock must fall back without error: {errs2:?}"
        );
        assert_eq!(st2.dock, None);
    }

    /// APP:F19 + F07: an invalid dock section is a load problem (so the file is not overwritten)
    /// and only that section falls back to the default layout.
    #[test]
    fn invalid_dock_section_is_reported_and_dropped() {
        let dir = std::env::temp_dir().join(format!("nv_demo_baddock_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("nv-demo.json");
        let only_viewport = egui_dock::DockState::new(vec![DockTab::Viewport]);
        let mut json = serde_json::to_value(PersistedState {
            window: WindowState {
                width: 1500,
                ..WindowState::default()
            },
            ..PersistedState::default()
        })
        .expect("to_value");
        json["dock"] = unchecked_dock_value(&only_viewport);
        std::fs::write(&path, serde_json::to_string(&json).expect("to_string")).expect("write");

        let report = load_from(&path);
        let _ = std::fs::remove_dir_all(&dir);
        let problem = report.problem.expect("problem reported");
        assert!(problem.contains("section 'dock'"), "{problem}");
        assert!(problem.contains("0 times"), "{problem}");
        assert_eq!(report.state.dock, None);
        assert_eq!(report.state.window.width, 1500);
    }

    /// APP:F21: `CameraState` uses typed `serde(remote = ...)` derives instead of hand-written
    /// string tables while keeping exact PascalCase on-disk JSON compatibility (and accepting
    /// `camera`'s native `snake_case` aliases as well).
    #[test]
    fn nav_serde_remote_round_trips_pascal_and_snake_case() {
        for m in NavMode::ALL {
            let st = CameraState {
                mode: m,
                fly_mode: m,
                ..CameraState::default()
            };
            let json = serde_json::to_value(&st).expect("serialize mode");
            let back: CameraState = serde_json::from_value(json.clone()).expect("deserialize mode");
            assert_eq!(back.nav_mode(), m);
            assert_eq!(back.nav_fly_mode(), m);
            if m == NavMode::FpsFly {
                assert_eq!(json["mode"], "FpsFly");
                assert_eq!(json["fly_mode"], "FpsFly");
            }
        }
        for s in NavScheme::ALL {
            let st = CameraState {
                scheme: s,
                ..CameraState::default()
            };
            let json = serde_json::to_value(&st).expect("serialize scheme");
            let back: CameraState =
                serde_json::from_value(json.clone()).expect("deserialize scheme");
            assert_eq!(back.nav_scheme(), s);
            if s == NavScheme::Studio {
                assert_eq!(json["scheme"], "Studio");
            }
        }
        for f in NavFeel::ALL {
            let st = CameraState {
                feel: f,
                ..CameraState::default()
            };
            let json = serde_json::to_value(&st).expect("serialize feel");
            let back: CameraState = serde_json::from_value(json.clone()).expect("deserialize feel");
            assert_eq!(back.nav_feel(), f);
            if f == NavFeel::Smooth {
                assert_eq!(json["feel"], "Smooth");
            }
        }

        // Legacy on-disk PascalCase JSON and `camera`-native snake_case JSON both decode identically.
        let pascal: CameraState = serde_json::from_str(
            r#"{"mode":"EulerTurntable","fly_mode":"QuatFlightLocked","scheme":"Houdini","feel":"Smooth"}"#,
        )
        .expect("pascal");
        let snake: CameraState = serde_json::from_str(
            r#"{"mode":"euler_turntable","fly_mode":"quat_flight_locked","scheme":"houdini","feel":"smooth"}"#,
        )
        .expect("snake");
        assert_eq!(pascal, snake);
        assert_eq!(pascal.nav_mode(), NavMode::EulerTurntable);
        assert_eq!(pascal.nav_fly_mode(), NavMode::QuatFlightLocked);
        assert_eq!(pascal.nav_scheme(), NavScheme::Houdini);
        assert_eq!(pascal.nav_feel(), NavFeel::Smooth);
    }

    #[test]
    fn ocean_section_persists_sanitizes_and_defaults_on_legacy_json() {
        let legacy = parse_sections("{}");
        assert!(legacy.1.is_empty());
        assert_eq!(legacy.0.ocean, crate::app_events::OceanParams::default());

        let custom = crate::app_events::OceanParams {
            mode: crate::app_events::OceanMode::Analytical,
            wind_speed: 14.5,
            wind_dir_deg: 180.0,
            choppiness: 1.6,
            swell: 0.4,
            foam: 1.35,
            clarity: 2.1,
        };
        let state = PersistedState {
            ocean: custom,
            ..PersistedState::default()
        };
        let json = serde_json::to_string(&state).expect("serialize");
        let (back, errs) = parse_sections(&json);
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(back.ocean, custom.sanitized());
    }
}
