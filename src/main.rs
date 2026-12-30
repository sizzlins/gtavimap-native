#![windows_subsystem = "windows"]

mod coords;
mod data;
mod found;
mod http;
mod icons;
mod live;
mod prompts;
mod render;
mod runner;
mod save;
mod search;
mod tiles;
mod update;
mod waypoint;

use coords::{
    aimed_point, distance_m, format_distance, game_to_uv, heading_rotation, hit_test,
    nearest_point, route_distance_m, uv_to_game, Camera, PlayerTrail,
};
use data::{
    is_permanent_category, load_map_data, migrate_enabled_categories, next_default_preset_name,
    parked_enabled_categories, upsert_category_preset, CustomPin, LoadQa, MapData, UserProgress,
    CACHE_TTL, MAX_CUSTOM_PINS, TEXT_SCALE_MAX, TEXT_SCALE_MIN,
};
use http::HttpClient;
use live::{ram_category_matches, LivePlayer, LiveTracker, LiveWishlistCar};
use prompts::{BulkChoice, PromptAction, PromptCard, PromptOutcome};
use render::{rgb_to_colorref, PixelCanvas};
use runner::TargetReport;
use save::{
    load_crypto_params, read_save_collectibles, CryptoParams, SaveBridge, SaveSummary,
    WishlistSaveState,
};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tiles::{ScreenshotCache, TileManager};
use waypoint::{WaypointExchange, WaypointReport};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::SetProcessWorkingSetSizeEx;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS,
};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForSystem, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_DELETE, VK_DOWN,
    VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WM_TILE_READY: u32 = WM_APP + 1;
const WM_DATA_READY: u32 = WM_APP + 2;
const WM_SAVE_SYNC: u32 = WM_APP + 3;
const WM_BRIDGE_READY: u32 = WM_APP + 4;
const WM_UPDATE_READY: u32 = WM_APP + 5;
const WM_MOD_INSTALL_DONE: u32 = WM_APP + 6;
const WM_PRECACHE_PROGRESS: u32 = WM_APP + 7;
const IDT_LIVE_POLL: usize = 1;

const IDC_SEARCH_EDIT: isize = 101;
const IDC_FONT_SLIDER: isize = 102;
const IDC_FIRST_RESULT: isize = 103;
const SIDEBAR_WIDTH: i32 = 336;
const BASE_STATUS_HEIGHT: i32 = 26;
// Trackbar messages (commctrl.h; windows-sys does not export them here).
const TBM_GETPOS: u32 = 0x0400;
const TBM_SETPOS: u32 = 0x0405;
const TBM_SETRANGE: u32 = 0x0406;
const TBM_SETPAGESIZE: u32 = 0x0415;

/// Clamp a persisted text scale into the slider range; anything unusable
/// (missing key, zero, negative, NaN, a hand-edited file) reads as 100%.
/// Layout size in physical pixels: the designed-for-96-DPI size times the
/// user's text scale times the monitor DPI scale.
fn scaled_px(v: i32, text_scale: f32, dpi_scale: f32) -> i32 {
    (v as f32 * text_scale * dpi_scale).round() as i32
}

/// Sidebar top-section geometry at a given text scale. At scale 1.0 this is
/// the original layout plus one slider row between the buttons and the
/// progress bar.
#[derive(Clone, Copy, Debug, PartialEq)]
struct TopLayout {
    title_y: i32,
    title_h: i32,
    edit_y: i32,
    edit_h: i32,
    btn1_y: i32,
    btn2_y: i32,
    btn_h: i32,
    slider_y: i32,
    slider_h: i32,
    progress_y: i32,
    progress_h: i32,
    live_y: i32,
    live_h: i32,
    list_top: i32,
}

fn compute_top_layout(scale: f32) -> TopLayout {
    let s = |v: i32| (v as f32 * scale).round() as i32;
    let title_y = s(6);
    let title_h = s(20);
    let edit_y = title_y + title_h + s(4);
    let edit_h = s(24);
    let btn1_y = edit_y + edit_h + s(8);
    let btn_h = s(24);
    let btn2_y = btn1_y + btn_h + s(6);
    let slider_y = btn2_y + btn_h + s(6);
    let slider_h = s(24);
    let progress_y = slider_y + slider_h + s(8);
    let progress_h = s(20);
    let live_y = progress_y + progress_h + s(4);
    let live_h = s(22);
    let list_top = live_y + live_h + s(6);
    TopLayout {
        title_y,
        title_h,
        edit_y,
        edit_h,
        btn1_y,
        btn2_y,
        btn_h,
        slider_y,
        slider_h,
        progress_y,
        progress_h,
        live_y,
        live_h,
        list_top,
    }
}

// Dark UI palette (0x00RRGGBB)
const COL_BG: u32 = 0x131720;
const COL_PANEL: u32 = 0x1A202C;
const COL_BTN: u32 = 0x263042;
const COL_BTN_ACTIVE: u32 = 0x2F6BFF;
const COL_BORDER: u32 = 0x2E384B;
const COL_TEXT: u32 = 0xEDF2F7;
const COL_MUTED: u32 = 0x94A3B8;
const COL_GREEN: u32 = 0x22C55E;
const COL_AMBER: u32 = 0xFBBF24;
const COL_ROW_HOVER: u32 = 0x232C3D;

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn tooltip_screenshot_note(has_image: bool, has_path: bool, failed: bool) -> &'static str {
    if has_image {
        ""
    } else if has_path && !failed {
        "Loading screenshot..."
    } else {
        "No image"
    }
}

#[derive(Clone, Copy)]
struct BtnRect {
    id: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    label: &'static str,
}

const BTN_COLLECTIBLES: u32 = 1;
const BTN_ALL: u32 = 2;
const BTN_NONE: u32 = 3;
const BTN_HIDE_FOUND: u32 = 4;
const BTN_DAY_NIGHT: u32 = 5;
const BTN_REFRESH: u32 = 6;
const BTN_TOGGLE_SIDEBAR: u32 = 7;
const BTN_FOLLOW: u32 = 8;
const BTN_TRAIL: u32 = 9;
const BTN_NEAREST: u32 = 10;
const BTN_AUTO_OPEN: u32 = 11;
const BTN_AIM_MODE: u32 = 12;
const BTN_PRESETS: u32 = 13;
const BTN_FASTEST_GPS: u32 = 14;
const BTN_GITHUB_STAR: u32 = 15;
const MENU_AIM_CAMERA: usize = 1;
const MENU_AIM_PLAYER: usize = 2;
const MENU_COMPASS: usize = 3;
const COMPASS_SMOOTH_SECS: f64 = 0.14;
const COMPASS_SMOOTH_EPS: f64 = 1e-5;
const MENU_PRESET_SAVE: usize = 1;
const MENU_PRESET_UNDO: usize = 2;
const MENU_PRESET_LOAD_BASE: usize = 100;
const MENU_PRESET_OVERWRITE_BASE: usize = 200;
const MENU_PRESET_DELETE_BASE: usize = 300;
const MENU_REFRESH_NOW: usize = 1;
const MENU_REFRESH_OFFLINE: usize = 2;
const MENU_REFRESH_PRECACHE: usize = 3;

/// Result handed from a background save-sync thread to the UI thread.
struct PendingSaveSync {
    matched: HashSet<String>,
    summary: Option<SaveSummary>,
    wishlist: Option<WishlistSaveState>,
    /// The save stamp that actually decoded successfully, if any.
    synced: Option<(PathBuf, SystemTime)>,
    /// The save stamp whose decode attempt failed, if any.
    failed: Option<(PathBuf, SystemTime)>,
}

fn save_summary_text(s: &SaveSummary) -> String {
    format!(
        "Save {:.1}% · pins {} · locations {} · gang cleared {} · vehicles {}",
        s.completion_pct, s.matched_pins, s.discovery_count, s.gang_cleared_count,
        s.discovered_vehicles_count
    )
}

#[derive(Debug, PartialEq, Eq)]
enum ListRow {
    Section(String),
    Category(usize),
    Marker(search::MarkerHit),
}

const GITHUB_REPO_URL: &str = "https://github.com/sizzlins/gtavimap-native";
const EMBEDDED_SYNC_LUAU: &str = include_str!("../mod/gtavimap_sync.luau");
/// GitHub Primer Dark `--button-star-iconColor` yellow (`#eac54f`) and muted outline (`#8b949e`).
const COL_GITHUB_STAR_FILLED: u32 = 0xEAC54F;
const COL_GITHUB_STAR_OUTLINE: u32 = 0x8B949E;
const TIP_FOLLOW: u8 = 0;
const TIP_WAYPOINT: u8 = 1;
const TIP_FASTEST_GPS: u8 = 2;
const TIP_STAR: u8 = 3;
const TIP_STAR_REMINDER: u8 = 4;
const TIP_STAR_THANKS: u8 = 5;
const TIP_STAR_THANKS_2ND: u8 = 6;

fn tip_content(step: u8) -> (&'static str, &'static str) {
    match step {
        TIP_FOLLOW => (
            "Follow (G) — Live Player Tracking (1/4)",
            "Launch GTA via VODKA, Tequila, LarpCity, or Darner to auto-track your live position & arrow. Click card for next tip.",
        ),
        TIP_WAYPOINT => (
            "Double-Click to Pin Live Waypoint (2/4)",
            "Double-click anywhere on the map to drop a waypoint and send it straight to the live game. Press Delete to clear. Click card for next tip.",
        ),
        TIP_FASTEST_GPS => (
            "Fastest GPS — Live Game Routing (3/4)",
            "GTAVIMap draws a live route to your pin. Click Fastest GPS to switch between fastest routing (wrong-way shortcuts + perpendicular better-side search, default) and vanilla GPS. RydeMe stays untouched either way. Click card for next tip.",
        ),
        TIP_STAR => (
            "Star GTAVIMap on GitHub (4/4)",
            "Click the star icon above (or this card) to star sizzlins/gtavimap-native on GitHub and light up the star. Click outside to dismiss.",
        ),
        TIP_STAR_REMINDER => (
            "Still enjoying GTAVIMap?",
            "Looks like you haven't clicked the star yet. Click the star icon above to star sizzlins/gtavimap-native on GitHub. This reminder only shows once.",
        ),
        TIP_STAR_THANKS => (
            "Thank you for starring GTAVIMap!",
            "Your star is lit up and helps more players find the map. Click anywhere to dismiss.",
        ),
        _ => (
            "Thanks again for starring GTAVIMap!",
            "Appreciate the support — have a great run across Leonida. Click anywhere to dismiss.",
        ),
    }
}

const ONBOARDING_REV: u32 = 1;

/// One-time onboarding reset keyed by `ONBOARDING_REV`. Preserves all collectibles/settings,
/// resets onboarding/reminder flags once whenever a user upgrades from an older revision,
/// and stays untouched on future versions until `ONBOARDING_REV` is bumped again.
fn apply_one_time_onboarding_reset(progress: &mut UserProgress) {
    if progress.onboarding_rev < ONBOARDING_REV {
        progress.onboarding_rev = ONBOARDING_REV;
        progress.open_count = 0;
        progress.seen_follow_tip = false;
        progress.seen_tips_v2 = false;
        progress.seen_star_reminder = false;
        progress.declined_mod_install = false;
        progress.declined_mod_version = None;
    }
    if !progress.fastest_gps_default_migrated {
        progress.fastest_gps_default_migrated = true;
        progress.fastest_game_gps = true;
    }
}

struct RestoredProgress {
    progress: UserProgress,
    waypoints: WaypointExchange,
    enabled_cats: HashSet<String>,
    enabled_cats_unset: bool,
    cam: Camera,
}

fn restore_progress(mut progress: UserProgress) -> RestoredProgress {
    apply_one_time_onboarding_reset(&mut progress);
    progress.bump_open_count();
    progress.normalize_text_scale();
    let waypoints = WaypointExchange::new(progress.waypoint);
    let (enabled_cats, enabled_cats_unset) = progress.enabled_categories_split();
    let mut cam = Camera::default();
    progress.load_camera(&mut cam.center_u, &mut cam.center_v, &mut cam.zoom);
    cam.clamp();
    RestoredProgress {
        progress,
        waypoints,
        enabled_cats,
        enabled_cats_unset,
        cam,
    }
}

fn startup_tip_step(
    player_live: bool,
    seen_follow_tip: bool,
    seen_tips_v2: bool,
    open_count: u32,
    github_starred: bool,
    seen_star_reminder: bool,
    hide_star: bool,
) -> Option<u8> {
    if !seen_follow_tip && !player_live {
        return Some(TIP_FOLLOW);
    }
    if !seen_tips_v2 {
        return Some(TIP_WAYPOINT);
    }
    if !hide_star && open_count == 2 && !seen_star_reminder {
        return Some(if github_starred {
            TIP_STAR_THANKS_2ND
        } else {
            TIP_STAR_REMINDER
        });
    }
    None
}

enum ClickAction {
    None,
    OpenUrl(&'static str),
    AimMenu {
        x: i32,
        y: i32,
        aim_camera: bool,
        compass_rotate: bool,
    },
    StackMenu {
        x: i32,
        y: i32,
        items: Vec<(String, String)>,
        total: usize,
    },
    PresetsMenu {
        x: i32,
        y: i32,
        presets: Vec<(String, usize, bool)>,
        has_prev: bool,
        default_name: String,
        font: HFONT,
        scale: f32,
    },
    RefreshMenu {
        x: i32,
        y: i32,
        offline: bool,
        offline_forced: bool,
        night_mode: bool,
        precache: Option<tiles::PrecacheStatus>,
    },
}

fn resolve_offline_forced(env_val: Option<&std::ffi::OsStr>, args: &[String]) -> bool {
    env_val.is_some_and(|v| !v.is_empty() && v != "0") || args.iter().any(|a| a == "--offline")
}

fn precache_status_message(st: tiles::PrecacheStatus) -> String {
    let style = if st.night { "Night" } else { "Day" };
    if st.running {
        format!(
            "Caching {style} map (z8-{}): {}/{} ({} downloaded)...",
            tiles::PRECACHE_MAX_ZOOM,
            st.done,
            st.total,
            st.downloaded
        )
    } else if st.cancelled {
        format!(
            "Offline {style} map download cancelled ({}/{} checked, {} downloaded)",
            st.done, st.total, st.downloaded
        )
    } else if st.failed == 0 {
        format!(
            "Offline {style} map ready (z8-{}: {} tiles cached)",
            tiles::PRECACHE_MAX_ZOOM,
            st.total
        )
    } else {
        let ok = st.done.saturating_sub(st.failed);
        format!(
            "Offline {style} map cached ({ok}/{} tiles; {} failed)",
            st.total, st.failed
        )
    }
}

fn compass_target(
    compass_rotate: bool,
    follow_player: bool,
    aim: Option<(f64, f64)>,
    current_rotation: f64,
) -> f64 {
    if !compass_rotate {
        0.0
    } else if follow_player {
        aim.map_or(0.0, |(fx, fy)| heading_rotation(fx, fy))
    } else {
        current_rotation
    }
}

#[derive(Clone, Copy)]
struct CompassTween {
    target: f64,
    velocity: f64,
    remaining: f64,
}

#[inline]
fn wrap_angle(rad: f64) -> f64 {
    (rad + std::f64::consts::PI).rem_euclid(std::f64::consts::TAU) - std::f64::consts::PI
}

#[inline]
fn shortest_angle_delta(from: f64, to: f64) -> f64 {
    wrap_angle(to - from)
}

/// Advance the compass rotation toward `target`. Each new heading is tweened at
/// constant angular speed; 0.14 s slightly exceeds the VISE mod's 0.1 s cam_yaw write
/// interval (including 30 fps tick quantization) so continuous turns keep a steady speed.
fn step_compass_rotation(
    current: f64,
    target: f64,
    dt: f64,
    tween: Option<CompassTween>,
) -> (f64, Option<CompassTween>) {
    let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
    let mut tween = match tween {
        Some(t) if shortest_angle_delta(t.target, target).abs() <= COMPASS_SMOOTH_EPS => t,
        _ => {
            let delta = shortest_angle_delta(current, target);
            if delta.abs() <= COMPASS_SMOOTH_EPS {
                return (target, None);
            }
            CompassTween {
                target,
                velocity: delta / COMPASS_SMOOTH_SECS,
                remaining: COMPASS_SMOOTH_SECS,
            }
        }
    };
    if dt == 0.0 {
        return (current, Some(tween));
    }
    let step_secs = dt.min(tween.remaining);
    let next = wrap_angle(current + tween.velocity * step_secs);
    tween.remaining -= step_secs;
    if tween.remaining <= 1e-9 {
        (target, None)
    } else {
        (next, Some(tween))
    }
}

/// Window of change events (seconds) used to estimate camera/player velocity.
const TRACK_EVENT_WINDOW: f64 = 0.12;
/// No memory change for this long means motion stopped: stop extrapolating.
const TRACK_STALE: f64 = 0.05;
/// Never predict further ahead than this from the last detected change.
const TRACK_HORIZON: f64 = 0.02;
/// Display value catches up to the predicted target with this time constant.
const TRACK_SMOOTH_TAU: f64 = 0.02;
const TRACK_MAX_EVENTS: usize = 8;

/// One smoothed scalar stream fed by sampled game memory (camera yaw or a player
/// coordinate). Game values step once per game frame; a short least-squares slope
/// over recent changes predicts between frames, and `shown` eases toward that
/// prediction so the value advances a little every display refresh instead of
/// jumping in game-frame steps.
struct MotionTrack {
    wrap: bool,
    snap_step: f64,
    eps: f64,
    events: std::collections::VecDeque<(f64, f64)>,
    latest: f64,
    last_sample: f64,
    last_event_t: f64,
    last_read_t: f64,
    shown: f64,
    last_predict_t: f64,
    initialized: bool,
}

impl MotionTrack {
    fn new(wrap: bool, snap_step: f64, eps: f64) -> Self {
        Self {
            wrap,
            snap_step,
            eps,
            events: std::collections::VecDeque::new(),
            latest: 0.0,
            last_sample: 0.0,
            last_event_t: 0.0,
            last_read_t: 0.0,
            shown: 0.0,
            last_predict_t: 0.0,
            initialized: false,
        }
    }

    fn reset(&mut self) {
        self.initialized = false;
        self.events.clear();
    }

    /// Feed one sampled value. Returns true when the value changed (or snapped).
    fn sample(&mut self, now: f64, raw: f64) -> bool {
        if !raw.is_finite() {
            return false;
        }
        if !self.initialized {
            self.initialized = true;
            self.latest = raw;
            self.last_sample = raw;
            self.last_event_t = now;
            self.last_read_t = now;
            self.shown = raw;
            self.last_predict_t = now;
            self.events.clear();
            return false;
        }
        let new = if self.wrap {
            self.latest + shortest_angle_delta(self.last_sample, raw)
        } else {
            raw
        };
        self.last_sample = raw;
        if (new - self.latest).abs() <= self.eps {
            self.last_read_t = now;
            return false;
        }
        // The memory write happened between the previous read and this one.
        let t_ev = if self.last_read_t < now { 0.5 * (self.last_read_t + now) } else { now };
        let delta = new - self.latest;
        self.latest = new;
        self.last_read_t = now;
        if delta.abs() > self.snap_step {
            // Camera cut, respawn or teleport: jump instead of extrapolating.
            self.events.clear();
            self.last_event_t = now;
            self.shown = new;
            self.last_predict_t = now;
            return true;
        }
        self.last_event_t = t_ev;
        self.events.push_back((t_ev, new));
        while self.events.len() > TRACK_MAX_EVENTS
            || self.events.front().is_some_and(|&(t, _)| t < t_ev - TRACK_EVENT_WINDOW)
        {
            self.events.pop_front();
        }
        true
    }

    fn slope(&mut self, now: f64, max_slope: f64) -> f64 {
        while self.events.front().is_some_and(|&(t, _)| t < now - TRACK_EVENT_WINDOW) {
            self.events.pop_front();
        }
        if self.events.len() < 2 || now - self.last_event_t > TRACK_STALE {
            return 0.0;
        }
        let n = self.events.len() as f64;
        let (mut st, mut sv) = (0.0, 0.0);
        for &(t, v) in &self.events {
            st += t;
            sv += v;
        }
        let (mt, mv) = (st / n, sv / n);
        let (mut num, mut den) = (0.0, 0.0);
        for &(t, v) in &self.events {
            let dt = t - mt;
            num += dt * (v - mv);
            den += dt * dt;
        }
        if den <= 1e-12 {
            0.0
        } else {
            (num / den).clamp(-max_slope, max_slope)
        }
    }

    /// Update the displayed value for time `now`; returns (shown, settled).
    fn predict(
        &mut self,
        now: f64,
        max_slope: f64,
        settle_slope: f64,
        settle_eps: f64,
    ) -> (f64, bool) {
        if !self.initialized {
            return (self.shown, true);
        }
        let slope = self.slope(now, max_slope);
        let age = (now - self.last_event_t).max(0.0);
        let target = self.latest + slope * age.min(TRACK_HORIZON);
        let dt = (now - self.last_predict_t).clamp(0.0, 0.05);
        self.last_predict_t = now;
        let k = 1.0 - (-dt / TRACK_SMOOTH_TAU).exp();
        self.shown += (target - self.shown) * k;
        let settled = slope.abs() < settle_slope && (target - self.shown).abs() < settle_eps;
        if settled {
            self.shown = target;
        }
        (self.shown, settled)
    }
}

/// Target interval between live-follow frames: ~60 Hz while focused, ~30 Hz
/// while unfocused (playing GTA VI on another monitor) so CPU rendering and
/// DWM composition never compete with the game on 120-240 Hz displays.
fn follow_frame_interval(focused: bool) -> Duration {
    if focused {
        Duration::from_millis(16)
    } else {
        Duration::from_millis(33)
    }
}

/// Next frame deadline after a paint spanning `paint_start..paint_end`.
/// Always leaves a small idle gap after slow paints so high-refresh monitors
/// or heavy frames never spin a CPU core back-to-back.
fn next_frame_deadline(paint_start: Instant, paint_end: Instant, focused: bool) -> Instant {
    let interval = follow_frame_interval(focused);
    let min_gap = if focused {
        Duration::from_millis(4)
    } else {
        Duration::from_millis(12)
    };
    (paint_start + interval).max(paint_end + min_gap)
}

fn rect_contains(outer: [i32; 4], inner: [i32; 4]) -> bool {
    outer[0] <= inner[0]
        && outer[1] <= inner[1]
        && outer[2] >= inner[2]
        && outer[3] >= inner[3]
}

fn rect_intersect(a: [i32; 4], b: [i32; 4]) -> Option<[i32; 4]> {
    let l = a[0].max(b[0]);
    let t = a[1].max(b[1]);
    let r = a[2].min(b[2]);
    let bo = a[3].min(b[3]);
    (r > l && bo > t).then_some([l, t, r, bo])
}

fn should_defer_paint(due: bool, was_animating: bool, paint_pending: bool, focused: bool) -> bool {
    !due && (was_animating || (paint_pending && !focused))
}

unsafe fn visible_window_rect(hwnd: HWND) -> Option<[i32; 4]> {
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let got_dwm = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS as u32,
        (&mut rc as *mut RECT).cast(),
        std::mem::size_of::<RECT>() as u32,
    ) == 0;
    if !got_dwm && GetWindowRect(hwnd, &mut rc) == 0 {
        return None;
    }
    if rc.right <= rc.left || rc.bottom <= rc.top {
        return None;
    }
    Some([rc.left, rc.top, rc.right, rc.bottom])
}

unsafe fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED as u32,
        (&mut cloaked as *mut u32).cast(),
        std::mem::size_of::<u32>() as u32,
    ) == 0
        && cloaked != 0
}

unsafe fn is_opaque_cover_candidate(cur: HWND) -> bool {
    if IsWindowVisible(cur) == 0 || IsIconic(cur) != 0 {
        return false;
    }
    let ex = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
    let skip =
        (ex & (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE)) != 0;
    !skip && !is_window_cloaked(cur)
}

/// True when `hwnd` is completely covered by an opaque top-level window above
/// it (for example borderless-fullscreen GTA VI on the same monitor).
unsafe fn is_window_occluded(hwnd: HWND) -> bool {
    let fg = GetForegroundWindow();
    if fg == hwnd {
        return false;
    }
    let Some(mut our_rc) = visible_window_rect(hwnd) else {
        return true;
    };
    // Clip to the virtual desktop so pixels sticking past a monitor edge
    // don't stop a fullscreen game from counting as full coverage.
    let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if vw > 0 && vh > 0 {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let Some(on_screen) = rect_intersect(our_rc, [vx, vy, vx + vw, vy + vh]) else {
            return true;
        };
        our_rc = on_screen;
    }
    // GTAVIMap is never topmost, so an opaque foreground window covering our
    // rect is above us without walking Z-order at all.
    if !fg.is_null()
        && is_opaque_cover_candidate(fg)
        && visible_window_rect(fg).is_some_and(|rc| rect_contains(rc, our_rc))
    {
        return true;
    }
    let mut cur = GetWindow(hwnd, GW_HWNDPREV);
    let mut visible_checked = 0usize;
    let mut total_steps = 0usize;
    while !cur.is_null() && visible_checked < 64 && total_steps < 1024 {
        total_steps += 1;
        if cur != fg && IsWindowVisible(cur) != 0 && IsIconic(cur) == 0 {
            visible_checked += 1;
            if is_opaque_cover_candidate(cur)
                && visible_window_rect(cur).is_some_and(|rc| rect_contains(rc, our_rc))
            {
                return true;
            }
        }
        cur = GetWindow(cur, GW_HWNDPREV);
    }
    false
}

/// Full-window GDI memory DC reused only while live-follow frames are animating,
/// so each refresh skips allocating a new screen-compatible bitmap. Dropped as
/// soon as motion settles (idle RAM stays as before).
struct FrameBuffer {
    dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    w: i32,
    h: i32,
}

impl FrameBuffer {
    unsafe fn new(hdc: HDC, w: i32, h: i32) -> Option<Self> {
        let dc = CreateCompatibleDC(hdc);
        if dc.is_null() {
            return None;
        }
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        if bmp.is_null() {
            DeleteDC(dc);
            return None;
        }
        let old_bmp = SelectObject(dc, bmp);
        Some(Self { dc, bmp, old_bmp, w, h })
    }
}

impl Drop for FrameBuffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bmp);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct RowsCacheKey {
    sw: i32,
    top: i32,
    rows_h: i32,
    scroll: i32,
    hovered_row: Option<usize>,
    search_cursor: Option<usize>,
    rows_rev: u64,
    enabled_hash: u64,
    text_bits: u32,
    dpi_bits: u32,
    dist_bucket: Option<(i32, i32)>,
}

/// Offscreen bitmap for the scrollable sidebar list rows, which change far less
/// often than the map while following. Redrawn only when its key changes, then BitBlt'd.
struct SidebarRowsCache {
    dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    key: RowsCacheKey,
}

impl SidebarRowsCache {
    unsafe fn new(hdc: HDC, w: i32, rows_h: i32, key: RowsCacheKey) -> Option<Self> {
        if w <= 0 || rows_h <= 0 {
            return None;
        }
        let dc = CreateCompatibleDC(hdc);
        if dc.is_null() {
            return None;
        }
        let bmp = CreateCompatibleBitmap(hdc, w, rows_h);
        if bmp.is_null() {
            DeleteDC(dc);
            return None;
        }
        let old_bmp = SelectObject(dc, bmp);
        Some(Self { dc, bmp, old_bmp, key })
    }
}

impl Drop for SidebarRowsCache {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bmp);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

/// Hand unused pages back to Windows after a heavy load (JSON parse buffers,
/// growth slack), so idle working set reflects what is actually in use.
fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSizeEx(GetCurrentProcess(), usize::MAX, usize::MAX, 0);
    }
}

fn enabled_cats_hash(set: &HashSet<String>) -> u64 {
    let mut acc = set.len() as u64;
    for key in set {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for &b in key.as_bytes() {
            h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
        }
        acc = acc.wrapping_add(h);
    }
    acc
}

#[allow(clippy::too_many_arguments)]
fn compute_map_buttons(
    mx: i32,
    win_w: i32,
    text_scale: f32,
    dpi_scale: f32,
    sidebar_open: bool,
    follow_player: bool,
    show_trail: bool,
    aim_camera: bool,
    fastest_label: &'static str,
) -> [BtnRect; 8] {
    let s = |v: i32| scaled_px(v, text_scale, dpi_scale);
    let margin = s(8);
    let h = s(28);
    let toggle_d = h.max(16);
    let toggle = BtnRect {
        id: BTN_TOGGLE_SIDEBAR,
        x: mx + margin,
        y: margin,
        w: toggle_d,
        h: toggle_d,
        label: if sidebar_open { "<" } else { ">" },
    };
    let follow = BtnRect {
        id: BTN_FOLLOW,
        x: toggle.x + toggle.w + s(6),
        y: margin,
        w: s(84),
        h,
        label: if follow_player { "Following" } else { "Follow (G)" },
    };
    let next = |prev: BtnRect, id: u32, w: i32, gap: i32, label: &'static str| {
        let cand_x = prev.x + prev.w + gap;
        let (x, y) = if cand_x + w > win_w - margin {
            (mx + margin, prev.y + prev.h + margin)
        } else {
            (cand_x, prev.y)
        };
        BtnRect { id, x, y, w, h, label }
    };
    let trail = next(
        follow,
        BTN_TRAIL,
        s(92),
        margin,
        if show_trail { "Trail (T)" } else { "Trail off" },
    );
    let nearest = next(trail, BTN_NEAREST, s(104), margin, "Nearest (N)");
    let auto_open = next(nearest, BTN_AUTO_OPEN, s(116), margin, "Auto-open (A)");
    let aim_mode = next(
        auto_open,
        BTN_AIM_MODE,
        s(84),
        s(4),
        if aim_camera { "Camera \u{25BE}" } else { "Player \u{25BE}" },
    );
    let fastest_gps = next(aim_mode, BTN_FASTEST_GPS, s(96), margin, fastest_label);
    let github_star = next(fastest_gps, BTN_GITHUB_STAR, toggle_d, margin, "");
    [toggle, follow, trail, nearest, auto_open, aim_mode, fastest_gps, github_star]
}

fn fastest_gps_label(enabled: bool) -> &'static str {
    if enabled {
        "Fastest GPS"
    } else {
        "Fastest off"
    }
}

struct AppState {
    hwnd: HWND,
    search_hwnd: HWND,
    slider_hwnd: HWND,
    dpi_scale: f32,
    waypoints: WaypointExchange,
    font_regular: HFONT,
    font_bold: HFONT,
    font_small: HFONT,
    edit_bg_brush: HBRUSH,

    client: Arc<HttpClient>,
    offline_forced: bool,
    tiles: TileManager,
    screenshots: ScreenshotCache,
    precache: Option<tiles::TilePrecache>,
    data: MapData,
    pending_data: Arc<Mutex<Option<Result<MapData, String>>>>,
    /// Whether the in-flight data load was a Refresh; the save bridge rebuild
    /// that follows it re-fetches its cached datasets too.
    data_force_refresh: bool,
    data_load_in_flight: bool,
    /// When the last data load finished (ok or failed). Used to re-run the
    /// non-forced load once the cache TTL expires while the app stays open.
    data_loaded_at: Option<Instant>,
    loading_msg: String,

    exe_dir: PathBuf,
    progress_path: PathBuf,
    progress: UserProgress,
    enabled_cats: HashSet<String>,
    /// Saved category keys missing from the current upstream dataset (partial
    /// or renamed data). Kept out of the visible selection but still saved, and
    /// merged back if the category returns.
    parked_cats: HashSet<String>,
    /// Previous category selection captured before a bulk change (All/None/Collectibles/Solo/Preset).
    prev_enabled_cats: Option<HashSet<String>>,
    sidebar_open: bool,

    cam: Camera,
    canvas: PixelCanvas,
    win_w: i32,
    win_h: i32,

    cat_found_counts: Vec<usize>,
    collectible_found: usize,
    collectible_total: usize,

    search_text: String,
    search_cursor: Option<usize>,
    search_hidden_found: usize,
    list_scroll: i32,
    list_rows: Vec<ListRow>,

    dragging: bool,
    drag_moved: bool,
    last_down_on_map: bool,
    drag_start_x: i32,
    drag_start_y: i32,
    drag_last_x: i32,
    drag_last_y: i32,

    mouse_x: i32,
    mouse_y: i32,
    hovered_marker: Option<usize>,
    hovered_wishlist: Option<String>,
    hovered_stack: usize,
    selected_marker: Option<usize>,
    hovered_row: Option<usize>,

    live: LiveTracker,
    follow_player: bool,
    auto_followed_session: bool,
    install_targets: TargetReport,
    update_slot: Arc<Mutex<Option<String>>>,
    route_asi_slot: Arc<Mutex<Option<update::ReleaseAsset>>>,
    route_asi_asset: Option<update::ReleaseAsset>,
    mod_install_slot: Arc<Mutex<Option<Result<(usize, usize), String>>>>,
    mod_install_in_flight: bool,
    pending_update: Option<String>,
    update_install_approved: bool,
    pending_bulk_action: Option<BulkChoice>,
    was_game_running: bool,
    tip_step: Option<u8>,
    tip_rect: Option<(i32, i32, i32, i32)>,

    save_bridge: Arc<Mutex<Option<Arc<SaveBridge>>>>,
    save_crypto: Arc<Mutex<Option<CryptoParams>>>,
    pending_save_sync: Arc<Mutex<Option<PendingSaveSync>>>,
    last_synced_save: Option<(PathBuf, SystemTime)>,
    save_sync_in_flight: bool,
    bridge_init_in_flight: bool,
    bridge_init_recheck: bool,
    /// Save stamp whose decode failed; it is not retried until the save file changes.
    save_sync_failed: Option<(PathBuf, SystemTime)>,
    save_summary: Option<SaveSummary>,
    save_blocked: bool,
    load_warning: Option<String>,
    enabled_cats_unset: bool,

    trail: PlayerTrail,
    show_trail: bool,
    wishlist_hwnd: HWND,
    wishlist_popup_visible: bool,
    wishlist_popup_hover_row: Option<usize>,
    wishlist_save_ready: bool,
    wishlist_save: WishlistSaveState,
    wishlist_snoozed: HashSet<String>,
    wishlist_toggle_btn: Option<BtnRect>,
    compass_tween: Option<CompassTween>,
    compass_last_tick: Option<Instant>,
    aimed_marker: Option<usize>,
    /// Counts timer ticks between recomputing the ahead-of-you marker (the scan
    /// walks every enabled marker, so 20 Hz is plenty and saves idle CPU).
    aimed_tick: u8,
    idle_trimmed: bool,
    last_idle_trim: Option<Instant>,
    // Smooth live-follow motion, advanced in the display-refresh present loop.
    motion_clock: Instant,
    motion_last_frame: Option<Instant>,
    motion_player_x: MotionTrack,
    motion_player_y: MotionTrack,
    motion_cam_yaw: MotionTrack,
    smooth_player: Option<(f64, f64)>,
    smooth_cam_fwd: Option<(f64, f64)>,
    motion_animating: bool,
    cached_occluded: bool,
    occlusion_checked_at: Option<Instant>,
    frame_buffer: Option<FrameBuffer>,
    rows_rev: u64,
    rows_cache: Option<SidebarRowsCache>,
}

impl AppState {
    /// True when the map window should paint. Uses cheap local checks every
    /// call and caches DWM cloak/occlusion queries for 200 ms while unfocused.
    fn visible_for_paint(&mut self) -> bool {
        if self.hwnd.is_null() {
            return false;
        }
        unsafe {
            if IsWindowVisible(self.hwnd) == 0 || IsIconic(self.hwnd) != 0 {
                self.cached_occluded = true;
                self.occlusion_checked_at = None;
                return false;
            }
            if GetForegroundWindow() == self.hwnd {
                self.cached_occluded = false;
                self.occlusion_checked_at = None;
                return true;
            }
            let stale = self
                .occlusion_checked_at
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(200));
            if stale {
                self.cached_occluded =
                    is_window_cloaked(self.hwnd) || is_window_occluded(self.hwnd);
                self.occlusion_checked_at = Some(Instant::now());
            }
            !self.cached_occluded
        }
    }
    fn sidebar_w(&self) -> i32 {
        if self.sidebar_open {
            // Grow with the text scale so labels keep room, but always leave
            // at least 200 px of map (the original small-window clamp).
            let scaled_w = (SIDEBAR_WIDTH as f32 * self.progress.text_scale * self.dpi_scale).round() as i32;
            scaled_w.min((self.win_w - self.scaled(200)).max(0))
        } else {
            0
        }
    }

    fn scaled(&self, v: i32) -> i32 {
        scaled_px(v, self.progress.text_scale, self.dpi_scale)
    }

    fn row_height(&self) -> i32 {
        self.scaled(26).max(16)
    }

    fn status_height(&self) -> i32 {
        self.scaled(BASE_STATUS_HEIGHT)
    }

    fn top_layout(&self) -> TopLayout {
        compute_top_layout(self.progress.text_scale * self.dpi_scale)
    }

    fn list_top(&self) -> i32 {
        self.top_layout().list_top
    }

    /// Where the font-size slider sits (label drawn to its left by the paint).
    fn slider_rect(&self) -> (i32, i32, i32, i32) {
        let t = self.top_layout();
        let label_w = self.scaled(64);
        let x = self.scaled(14) + label_w;
        (x, t.slider_y, (self.sidebar_w() - x - self.scaled(8)).max(self.scaled(40)), t.slider_h)
    }

    /// Recreate the three UI fonts at the current text × DPI scale.
    unsafe fn refresh_fonts(&mut self) {
        let s = self.progress.text_scale * self.dpi_scale;
        let regular = make_font((15.0 * s).round().max(6.0) as i32, false);
        let bold = make_font((15.0 * s).round().max(6.0) as i32, true);
        let small = make_font((13.0 * s).round().max(6.0) as i32, false);
        let (old_regular, old_bold, old_small) =
            (self.font_regular, self.font_bold, self.font_small);
        self.font_regular = regular;
        self.font_bold = bold;
        self.font_small = small;
        // Drop the cached sidebar bitmap first: its DC still has the old fonts selected,
        // and DeleteObject fails on a font that is selected into a DC.
        self.rows_cache = None;
        // Reassign the EDIT control's font before deleting the old HFONT.
        SendMessageW(self.search_hwnd, WM_SETFONT, self.font_regular as WPARAM, 1);
        DeleteObject(old_regular);
        DeleteObject(old_bold);
        DeleteObject(old_small);
    }

    unsafe fn apply_text_scale(&mut self, scale: f32, save: bool) {
        let previous = self.progress.text_scale;
        let scale = self.progress.set_text_scale(scale);
        if (scale - previous).abs() < 0.001 {
            if save {
                self.save_progress();
            }
            return;
        }
        self.refresh_fonts();
        self.layout_controls();
        if self.list_scroll > self.max_list_scroll() {
            self.list_scroll = self.max_list_scroll();
        }
        if save {
            self.save_progress();
        }
        self.invalidate();
    }

    fn map_rect(&self) -> (i32, i32, i32, i32) {
        let sx = self.sidebar_w();
        let mw = (self.win_w - sx).max(1);
        let mh = (self.win_h - self.status_height()).max(1);
        (sx, 0, mw, mh)
    }

    /// Whether a marker passes the current category and Hide Found filters.
    fn marker_visible(&self, mi: usize) -> bool {
        let Some(m) = self.data.markers.get(mi) else { return false };
        let Some(cat) = self.data.categories.get(m.cat_idx) else { return false };
        if !self.enabled_cats.contains(&cat.key) {
            return false;
        }
        let found = self.progress.found.contains(&m.key);
        !(found
            && self.progress.hide_collected
            && !crate::data::is_permanent_category(cat)
            && Some(mi) != self.selected_marker)
    }

    fn sidebar_buttons(&self) -> [BtnRect; 7] {
        let pad = 10;
        let gap = 6;
        let inner1 = (self.sidebar_w() - pad * 2 - gap * 3).max(4);
        let w_col = inner1 * 32 / 100;
        let w_all = inner1 * 16 / 100;
        let w_none = inner1 * 19 / 100;
        let w_pre = inner1 - w_col - w_all - w_none;
        let bw = (self.sidebar_w() - pad * 2 - gap * 2) / 3;
        let t = self.top_layout();
        let x_all = pad + w_col + gap;
        let x_none = x_all + w_all + gap;
        let x_pre = x_none + w_none + gap;
        [
            BtnRect { id: BTN_COLLECTIBLES, x: pad, y: t.btn1_y, w: w_col, h: t.btn_h, label: "Collectibles" },
            BtnRect { id: BTN_ALL, x: x_all, y: t.btn1_y, w: w_all, h: t.btn_h, label: "All" },
            BtnRect { id: BTN_NONE, x: x_none, y: t.btn1_y, w: w_none, h: t.btn_h, label: "None" },
            BtnRect { id: BTN_PRESETS, x: x_pre, y: t.btn1_y, w: w_pre, h: t.btn_h, label: "Presets \u{25BE}" },
            BtnRect { id: BTN_HIDE_FOUND, x: pad, y: t.btn2_y, w: bw, h: t.btn_h, label: if self.progress.hide_collected { "Show Found" } else { "Hide Found" } },
            BtnRect { id: BTN_DAY_NIGHT, x: pad + bw + gap, y: t.btn2_y, w: bw, h: t.btn_h, label: if self.progress.night_mode { "Day Map" } else { "Night Map" } },
            BtnRect {
                id: BTN_REFRESH,
                x: pad + (bw + gap) * 2,
                y: t.btn2_y,
                w: bw,
                h: t.btn_h,
                label: if self.precache_running() {
                    "Caching..."
                } else if self.is_offline() {
                    "Offline \u{25BE}"
                } else {
                    "Refresh"
                },
            },
        ]
    }

    fn map_buttons(&self) -> [BtnRect; 8] {
        let (mx, _, _, _) = self.map_rect();
        compute_map_buttons(
            mx,
            self.win_w,
            self.progress.text_scale,
            self.dpi_scale,
            self.sidebar_open,
            self.follow_player,
            self.show_trail,
            self.progress.aims_at_camera(),
            fastest_gps_label(self.progress.fastest_game_gps),
        )
    }

    /// Direction auto-open aims along and the map arrow points: the camera (direct game memory, mod yaw fallback) or the character.
    fn aim_dir(&self, p: &LivePlayer) -> (f64, f64) {
        match self.live.cam_fwd {
            Some(fwd) if self.progress.aims_at_camera() => self.smooth_cam_fwd.unwrap_or(fwd),
            _ => (p.fwd_x, p.fwd_y),
        }
    }

    /// Keep the map rotated to the live look direction while Compass is on and Following.
    /// With Compass on but Follow off, freeze at the current heading; Compass off is north-up.
    /// Direct camera memory is smoothed by advance_smooth_motion() and snapped here to that
    /// smoothed heading; the 10 Hz mod yaw fallback uses the smooth tween. `dt: None` snaps
    /// immediately (toggles/startup).
    fn update_compass_rotation(&mut self, dt: Option<f64>) -> bool {
        let aim = if self.progress.compass_rotate && self.follow_player {
            self.live.player.as_ref().map(|p| self.aim_dir(p))
        } else {
            None
        };
        let live_follow = self.progress.compass_rotate && self.follow_player && self.live.player.is_some();
        let camera_direct = self.progress.aims_at_camera() && self.live.cam_fwd_direct;
        let target = compass_target(
            self.progress.compass_rotate,
            self.follow_player,
            aim,
            self.cam.rotation,
        );
        if !target.is_finite() {
            self.compass_tween = None;
            return false;
        }
        let old = self.cam.rotation;
        let (next, tween) = match dt {
            Some(dt) if live_follow && !camera_direct => {
                step_compass_rotation(old, target, dt, self.compass_tween)
            }
            _ => (target, None),
        };
        self.compass_tween = tween;
        if next != old {
            self.cam.rotation = next;
            true
        } else {
            false
        }
    }

    fn reset_motion(&mut self) {
        self.motion_player_x.reset();
        self.motion_player_y.reset();
        self.motion_cam_yaw.reset();
        self.smooth_player = None;
        self.smooth_cam_fwd = None;
        self.motion_last_frame = None;
        self.motion_animating = false;
        self.frame_buffer = None;
    }

    /// Advance the live-follow view for the current display frame. Runs in the
    /// present loop instead of WM_TIMER: samples the player position and direct
    /// camera yaw from game memory, predicts between game-frame updates and eases
    /// the view so it moves every refresh. Returns true while frames should be
    /// presented (motion, settling, or a running compass tween).
    fn advance_smooth_motion(&mut self) -> bool {
        let following = self.follow_player && self.live.player.is_some();
        if !following || self.win_w <= 0 || self.win_h <= 0 {
            self.reset_motion();
            return false;
        }
        let Some(sample) = self.live.sample_motion() else {
            self.motion_animating = false;
            self.frame_buffer = None;
            return false;
        };
        let now_i = Instant::now();
        let now = now_i.duration_since(self.motion_clock).as_secs_f64();
        let frame_dt = self
            .motion_last_frame
            .map_or(1.0 / 60.0, |t| (now_i - t).as_secs_f64().clamp(0.0, 0.1));
        self.motion_last_frame = Some(now_i);

        self.motion_player_x.sample(now, sample.x);
        self.motion_player_y.sample(now, sample.y);
        let (px, settled_x) = self.motion_player_x.predict(now, 250.0, 0.05, 0.002);
        let (py, settled_y) = self.motion_player_y.predict(now, 250.0, 0.05, 0.002);
        let (u, v) = game_to_uv(px, py);
        let old_center = (self.cam.center_u, self.cam.center_v);
        self.cam.center_u = u;
        self.cam.center_v = v;
        self.cam.clamp();
        self.smooth_player = Some((self.cam.center_u, self.cam.center_v));
        let center_moved = (old_center.0 - self.cam.center_u).abs() > 1e-9
            || (old_center.1 - self.cam.center_v).abs() > 1e-9;

        let direct_cam = self.progress.aims_at_camera() && self.live.cam_fwd_direct;
        let mut settled_yaw = true;
        if direct_cam {
            if let Some((fx, fy)) = sample.cam_fwd {
                self.motion_cam_yaw.sample(now, heading_rotation(fx, fy));
            }
            if self.motion_cam_yaw.initialized {
                let (yaw, settled) = self.motion_cam_yaw.predict(now, 20.0, 0.01, 2e-4);
                settled_yaw = settled;
                self.smooth_cam_fwd = Some((-yaw.sin(), yaw.cos()));
            }
        } else {
            self.motion_cam_yaw.reset();
            self.smooth_cam_fwd = None;
        }

        let old_rotation = self.cam.rotation;
        let rot_changed = self.update_compass_rotation(Some(frame_dt));
        let compass_tweening = self.compass_tween.is_some();
        let rotation_moved = rot_changed || self.cam.rotation != old_rotation;
        if (center_moved || rotation_moved) && !self.dragging && self.hovered_marker.is_some() {
            let (mx, my) = (self.mouse_x, self.mouse_y);
            self.update_hover(mx, my);
        }
        let moving = !(settled_x && settled_y) || (direct_cam && !settled_yaw) || compass_tweening;
        let keep = moving || center_moved || rotation_moved;
        self.motion_animating = keep;
        if keep {
            self.idle_trimmed = false;
        } else {
            self.frame_buffer = None;
        }
        keep
    }

    fn toggle_compass(&mut self) {
        self.progress.compass_rotate = !self.progress.compass_rotate;
        if self.progress.compass_rotate {
            self.loading_msg =
                "Compass on: map turns with your look direction while following".into();
        } else {
            self.cam.rotation = 0.0;
            self.loading_msg = "Compass off: north up".into();
        }
        self.update_compass_rotation(None);
        self.save_progress();
        self.invalidate();
    }

    fn toggle_auto_open(&mut self) {
        self.progress.auto_open = !self.progress.auto_open;
        self.update_aimed();
        self.save_progress();
        self.invalidate();
    }

    /// Toggle the live fastest route, writing the plugin config.
    fn toggle_fastest_game_gps(&mut self) {
        self.progress.fastest_game_gps = !self.progress.fastest_game_gps;
        let write_res = self.live.write_fastest_gps_setting(self.progress.fastest_game_gps);
        self.loading_msg = match write_res {
            Err(e) => format!("Fastest GPS setting write failed: {e}"),
            Ok(()) if self.live.x3gps_installed() => {
                "x3GPS detected: x3GPS handles in-game routing (map waypoints use VISE)".into()
            }
            Ok(()) if !self.live.route_plugin_installed() => {
                "Fastest GPS needs gtavimap_route.asi in your runner's plugins or mods folder".into()
            }
            Ok(()) if self.progress.fastest_game_gps => {
                "Fastest GPS on: travel-time route with wrong-way shortcuts (RydeMe untouched)".into()
            }
            Ok(()) => {
                "Fastest GPS off: in-game map uses vanilla routing (app keeps the route)".into()
            }
        };
        self.save_progress();
        self.invalidate();
    }

    fn is_overlay_hit(&self, cards: &[PromptCard], x: i32, y: i32) -> bool {
        if self
            .map_buttons()
            .iter()
            .any(|&b| !(self.progress.hide_star && b.id == BTN_GITHUB_STAR) && hit_rect(b, x, y))
        {
            return true;
        }
        if self
            .tip_rect
            .is_some_and(|(l, t, r, b)| x >= l && x < r && y >= t && y < b)
        {
            return true;
        }
        self.pending_bulk_action.is_some() || cards.iter().any(|c| c.rect.contains(x, y))
    }

    fn handle_lbutton_down(&mut self, x: i32, y: i32) -> (bool, ClickAction) {
        self.progress.found.clear_undo();
        let cards = self.prompt_layout_gdi();
        let on_overlay = self.is_overlay_hit(&cards, x, y);
        if x >= self.sidebar_w() && !on_overlay && y < self.win_h - self.status_height() {
            self.dragging = true;
            self.drag_moved = false;
            self.last_down_on_map = true;
            self.drag_start_x = x;
            self.drag_start_y = y;
            self.drag_last_x = x;
            self.drag_last_y = y;
            (true, ClickAction::None)
        } else {
            self.last_down_on_map = false;
            (false, self.handle_click_with_cards(x, y, false, &cards))
        }
    }

    /// Recompute the marker ahead of the player; returns true when it changed.
    fn update_aimed(&mut self) -> bool {
        let next = match (&self.live.player, self.progress.auto_open && self.follow_player) {
            (Some(p), true) => {
                let markers = &self.data.markers;
                let found = &self.progress.found;
                let hide = self.progress.hide_collected;
                let pts = self
                    .data
                    .categories
                    .iter()
                    .filter(|cat| self.enabled_cats.contains(&cat.key))
                    .flat_map(|cat| {
                        let perm = is_permanent_category(cat);
                        cat.marker_indices.iter().filter_map(move |&i| {
                            let m = &markers[i];
                            let hidden = hide && !perm && found.contains(&m.key);
                            (!hidden).then_some((i, m.game_x, m.game_y))
                        })
                    });
                let (fx, fy) = self.aim_dir(p);
                aimed_point(pts, p.x, p.y, fx, fy, 500.0, 15.0)
            }
            _ => None,
        };
        if next == self.aimed_marker {
            return false;
        }
        self.aimed_marker = next;
        if let Some(mi) = next {
            let shot = &self.data.markers[mi].screenshot;
            if !shot.is_empty() {
                let _ = self.screenshots.get_or_request(shot);
            }
        }
        true
    }

    fn route_points(&self) -> Vec<(f64, f64)> {
        self.progress.custom_pins.iter().map(|p| (p.u, p.v)).collect()
    }

    fn route_text(&self) -> String {
        if self.progress.custom_pins.len() >= 2 {
            format!(
                "{} across {} pins",
                format_distance(route_distance_m(&self.route_points())),
                self.progress.custom_pins.len()
            )
        } else {
            String::new()
        }
    }

    /// Double-click on the map: send waypoint coordinates via `gtavimap_route.asi`
    /// (preferred, no script hot-reload) or fall back to `gtavimap_waypoint.luau`.
    fn set_waypoint(&mut self, gx: f64, gy: f64) -> bool {
        let Some(target) = self.live.waypoint_target() else {
            self.waypoints.clear_pending();
            self.loading_msg =
                "Waypoint needs gtavimap_route.asi in your runner's plugins or mods folder".into();
            self.invalidate();
            return false;
        };
        let live = &self.live;
        let ok = match self
            .waypoints
            .request((gx, gy), Instant::now(), |pin| target.write(live, Some(pin)))
        {
            Ok(()) => {
                self.save_progress();
                self.loading_msg =
                    format!("Waypoint requested at ({:.0}, {:.0}) via {}", gx, gy, target.via());
                true
            }
            Err(e) => {
                self.loading_msg = format!("Waypoint write failed: {e}");
                false
            }
        };
        self.invalidate();
        ok
    }

    /// Delete key: drop the app pin and clear the in-game waypoint.
    fn clear_waypoint(&mut self) {
        if self.waypoints.waypoint().is_none() {
            return;
        }
        let target = self.live.waypoint_target();
        let live = &self.live;
        let res = self.waypoints.clear(
            Instant::now(),
            target.as_ref().map(|t| move || t.write(live, None)),
        );
        match res {
            Ok(true) => self.loading_msg = "Waypoint cleared".into(),
            Ok(false) => {
                self.loading_msg =
                    "Waypoint needs gtavimap_route.asi in your runner's plugins folder".into();
            }
            Err(e) => self.loading_msg = format!("Waypoint clear failed: {e}"),
        }
        self.save_progress();
        self.invalidate();
    }

    fn add_custom_pin_at(&mut self, u: f64, v: f64) {
        if self.progress.custom_pins.len() >= MAX_CUSTOM_PINS {
            self.loading_msg = format!("Pin limit reached ({MAX_CUSTOM_PINS}); press X to clear");
            self.invalidate();
            return;
        }
        let n = self.progress.custom_pins.len() + 1;
        self.progress.custom_pins.push(CustomPin { u, v, label: format!("Pin {n}") });
        self.loading_msg = format!("Pin {n} dropped · Route: {}", self.route_text());
        self.save_progress();
        self.invalidate();
    }

    fn clear_custom_pins(&mut self) {
        if !self.progress.custom_pins.is_empty() {
            self.progress.custom_pins.clear();
            self.loading_msg = "Custom pins cleared".into();
            self.save_progress();
            self.invalidate();
        }
    }

    fn jump_to_nearest_uncollected(&mut self) {
        let Some(p) = self.live.player.clone() else {
            self.loading_msg = "Nearest: live player not active".into();
            self.invalidate();
            return;
        };
        let pts = self.data.markers.iter().enumerate().filter_map(|(i, m)| {
            let cat = &self.data.categories[m.cat_idx];
            if self.enabled_cats.contains(&cat.key) && !self.progress.found.contains(&m.key) {
                Some((i, m.game_x, m.game_y))
            } else {
                None
            }
        });
        match nearest_point(pts, p.x, p.y) {
            Some(idx) => {
                let m = &self.data.markers[idx];
                let d = distance_m((p.x, p.y), (m.game_x, m.game_y));
                let msg = format!("Nearest uncollected: {} ({})", m.name, format_distance(d));
                self.jump_to_marker(idx);
                self.loading_msg = msg;
            }
            None => {
                self.loading_msg = "Nearest: no uncollected marker in enabled categories".into();
                self.invalidate();
            }
        }
    }

    fn toggle_follow_player(&mut self) {
        self.follow_player = !self.follow_player;
        if self.follow_player {
            if let Some(ref p) = self.live.player {
                self.cam.center_u = p.u;
                self.cam.center_v = p.v;
                if self.cam.zoom < 13.5 {
                    self.cam.zoom = 13.5;
                }
                self.cam.clamp();
            }
        }
        self.update_compass_rotation(None);
        self.invalidate();
    }

    /// Persist the runner root the live tracker resolved (for example from a
    /// running game installed in a custom folder) into `progress.json`, so the
    /// next offline launch finds that folder's saves and scripts. Returns true
    /// when it changed.
    fn adopt_live_runner_root(&mut self) -> bool {
        let Some(root) = self.live.runner_root().map(|p| p.to_string_lossy().into_owned()) else {
            return false;
        };
        if self.progress.runner_dir.as_deref() == Some(root.as_str()) {
            return false;
        }
        self.progress.runner_dir = Some(root);
        self.save_progress();
        true
    }

    fn save_progress(&mut self) {
        if self.save_blocked {
            return;
        }
        self.progress.waypoint = self.waypoints.waypoint();
        // Parked keys (categories missing from the current upstream data) stay
        // in progress.json so a partial or renamed dataset never erases them.
        // Before first data load populates defaults, leave enabled_categories as None.
        if !self.enabled_cats_unset {
            self.progress.store_enabled_categories(&self.enabled_cats, &self.parked_cats);
        }
        self.progress.store_camera(self.cam.center_u, self.cam.center_v, self.cam.zoom);
        if let Err(e) = self.progress.save(&self.progress_path) {
            self.loading_msg = format!("Progress save failed: {e}");
        }
    }

    fn wishlist_unlocked(&self) -> bool {
        self.wishlist_save.unlocked
            || self.live.mod_wishlist.as_ref().is_some_and(|w| w.unlocked)
    }

    fn wishlist_completed(&self) -> bool {
        self.wishlist_save.completed
            || self.live.mod_wishlist.as_ref().is_some_and(|w| w.completed)
    }

    fn prompt_toolbar_bottom(&self) -> i32 {
        self.map_buttons()
            .iter()
            .filter(|b| !(b.id == BTN_GITHUB_STAR && self.progress.hide_star))
            .map(|b| b.y + b.h)
            .max()
            .unwrap_or(self.scaled(8))
    }

    fn prompt_layout(&self, measure: impl FnMut(&str, i32, bool) -> i32) -> Vec<PromptCard> {
        prompts::layout(
            Some(&self.install_targets),
            self.pending_update.as_deref(),
            self.should_show_wishlist_prompt(),
            self.pending_bulk_action,
            self.map_rect(),
            self.prompt_toolbar_bottom(),
            self.progress.text_scale * self.dpi_scale,
            measure,
        )
    }

    fn prompt_layout_for_dc(&self, hdc: HDC) -> Vec<PromptCard> {
        let (fb, fs) = (self.font_bold, self.font_small);
        self.prompt_layout(|text, max_w, bold| unsafe {
            measure_gdi_wrapped(hdc, fb, fs, text, max_w, bold)
        })
    }

    fn prompt_layout_gdi(&self) -> Vec<PromptCard> {
        if self.install_targets.is_empty()
            && self.pending_update.is_none()
            && !self.should_show_wishlist_prompt()
            && self.pending_bulk_action.is_none()
        {
            return Vec::new();
        }
        let hdc = unsafe { GetDC(self.hwnd) };
        let cards = self.prompt_layout_for_dc(hdc);
        if !hdc.is_null() {
            unsafe {
                ReleaseDC(self.hwnd, hdc);
            }
        }
        cards
    }
    fn should_show_wishlist_prompt(&self) -> bool {
        self.wishlist_save_ready && !self.progress.wishlist_radar_prompted && !self.wishlist_completed()
    }

    fn visible_wishlist_cars(&self) -> impl Iterator<Item = &LiveWishlistCar> {
        let active = self.progress.wishlist_radar_enabled
            && self.wishlist_unlocked()
            && !self.wishlist_completed();
        let w = if active { self.live.mod_wishlist.as_ref() } else { None };
        w.into_iter().flat_map(move |w| {
            w.cars.iter().filter(move |c| {
                !self.wishlist_snoozed.contains(&c.model)
                    && !self.wishlist_save.delivered_models.contains(&c.model)
                    && !w.delivered_models.contains(&c.model)
            })
        })
    }

    fn sync_wishlist_snooze(&mut self) {
        if self.wishlist_snoozed.is_empty() {
            return;
        }
        let active: HashSet<&str> = self
            .live
            .mod_wishlist
            .as_ref()
            .map(|w| w.cars.iter().map(|c| c.model.as_str()).collect())
            .unwrap_or_default();
        self.wishlist_snoozed.retain(|m| active.contains(m.as_str()));
    }

    fn push_wishlist_cfg(&self) {
        if !self.wishlist_save_ready
            || (self.live.save.is_some() && self.last_synced_save.is_none())
        {
            return;
        }
        let mut delivered: Vec<String> =
            self.wishlist_save.delivered_models.iter().cloned().collect();
        delivered.sort_unstable();
        self.live.write_wishlist_cfg(
            self.progress.wishlist_radar_enabled,
            self.wishlist_save.unlocked,
            self.wishlist_save.completed,
            self.progress.wishlist_snooze_seq,
            &delivered,
        );
    }

    fn snooze_wishlist_cars(&mut self) {
        let models: Vec<String> = self.visible_wishlist_cars().map(|c| c.model.clone()).collect();
        if !models.is_empty() {
            for m in models {
                self.wishlist_snoozed.insert(m);
            }
            self.progress.wishlist_snooze_seq = self.progress.wishlist_snooze_seq.wrapping_add(1);
            self.save_progress();
            self.push_wishlist_cfg();
        }
        self.sync_wishlist_window();
        self.invalidate();
    }

    fn set_wishlist_radar_enabled(&mut self, enabled: bool) {
        self.progress.wishlist_radar_prompted = true;
        self.progress.wishlist_radar_enabled = enabled;
        if enabled {
            self.wishlist_snoozed.clear();
            let report = self.live.target_report(
                EMBEDDED_SYNC_LUAU.as_bytes(),
                self.route_asi_asset.as_ref().map(|a| a.sha256.as_str()),
            );
            if !report.is_empty() {
                self.progress.declined_mod_install = false;
                self.progress.declined_mod_version = None;
                self.install_targets = report;
                self.loading_msg =
                    "Randy's Wish List radar enabled · install/update VISE script below to activate".into();
            } else if !self.wishlist_unlocked() {
                self.loading_msg =
                    "Randy's Wish List radar enabled (will activate once you unlock the mission)".into();
            } else if self.wishlist_completed() {
                self.loading_msg = "Randy's Wish List is already complete".into();
            } else {
                self.loading_msg = "Randy's Wish List radar: ON".into();
            }
        } else {
            self.loading_msg = "Randy's Wish List radar: OFF".into();
        }
        self.save_progress();
        self.push_wishlist_cfg();
        self.sync_wishlist_window();
        self.invalidate();
    }

    fn sync_wishlist_window(&mut self) {
        if self.wishlist_hwnd.is_null() {
            self.wishlist_popup_visible = false;
            return;
        }
        let car_count = self.visible_wishlist_cars().count();
        let main_hidden = !self.hwnd.is_null()
            && unsafe { IsIconic(self.hwnd) != 0 || IsWindowVisible(self.hwnd) == 0 };
        if wishlist_window_should_hide(car_count == 0, main_hidden, self.progress.wishlist_over_game) {
            if self.wishlist_popup_visible {
                self.wishlist_popup_visible = false;
                self.wishlist_popup_hover_row = None;
                unsafe {
                    ShowWindow(self.wishlist_hwnd, SW_HIDE);
                }
            }
            return;
        }
        let (ww, wh) = self.wishlist_popup_size(car_count);
        let first_show = !self.wishlist_popup_visible;
        let (wx, wy) = if first_show {
            let mut main_rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            let has_main = !self.hwnd.is_null()
                && !main_hidden
                && unsafe { GetWindowRect(self.hwnd, &mut main_rc) } != 0;
            let def_x = if has_main {
                main_rc.right - ww - 16
            } else {
                (unsafe { GetSystemMetrics(SM_CXSCREEN) }) - ww - 24
            };
            let def_y = if has_main { main_rc.top + 48 } else { 48 };
            let x = self.progress.wishlist_win_x.unwrap_or(def_x);
            let y = self.progress.wishlist_win_y.unwrap_or(def_y);
            clamp_wishlist_pos(x, y, ww, wh)
        } else {
            (0, 0)
        };
        let (insert_after, z_flag) = if self.progress.wishlist_over_game {
            (HWND_TOPMOST, 0)
        } else {
            (ptr::null_mut(), SWP_NOZORDER)
        };
        let mut flags = SWP_NOACTIVATE | z_flag;
        if first_show {
            flags |= SWP_SHOWWINDOW;
        } else {
            flags |= SWP_NOMOVE;
        }
        // Default: owned by main window, stays above the map only. With hidden
        // `wishlist_over_game: true`, unowned + HWND_TOPMOST so it pops over GTA VI.
        unsafe {
            SetWindowPos(self.wishlist_hwnd, insert_after, wx, wy, ww, wh, flags);
            InvalidateRect(self.wishlist_hwnd, ptr::null(), 0);
        }
        self.wishlist_popup_visible = true;
    }

    fn wishlist_popup_size(&self, count: usize) -> (i32, i32) {
        let rows = count.clamp(1, 8) as i32;
        let ww = self.scaled(288).max(240);
        let hdr = self.scaled(28).max(24);
        let row_h = self.scaled(24).max(20);
        let pad = self.scaled(6).max(4);
        (ww, hdr + rows * row_h + pad)
    }

    fn refresh_install_prompt(&mut self) {
        if self.mod_install_in_flight {
            return;
        }
        let declined_this_version = self.progress.declined_mod_install
            && self.progress.declined_mod_version.as_deref() == Some(env!("CARGO_PKG_VERSION"));
        if declined_this_version {
            self.install_targets = TargetReport::default();
            return;
        }
        self.install_targets = self.live.target_report(
            EMBEDDED_SYNC_LUAU.as_bytes(),
            self.route_asi_asset.as_ref().map(|a| a.sha256.as_str()),
        );
    }

    fn local_route_asi_bytes(&self) -> Option<Vec<u8>> {
        let bytes = std::fs::read(self.exe_dir.join("gtavimap_route.asi")).ok()?;
        if bytes.is_empty() {
            return None;
        }
        if let Some(ref asset) = self.route_asi_asset {
            use sha2::Digest;
            if format!("{:x}", sha2::Sha256::digest(&bytes)) != asset.sha256 {
                return None;
            }
        }
        Some(bytes)
    }

    fn finish_mod_install(&mut self, res: Result<(usize, usize), String>) {
        self.mod_install_in_flight = false;
        match res {
            Ok((n_files, n_asi)) => {
                let note = if n_asi > 0 && self.live.game_running {
                    " (restart game once to load gtavimap_route.asi)"
                } else {
                    ""
                };
                self.loading_msg = format!("Installed {n_files} live mod file(s){note}");
                self.push_wishlist_cfg();
                self.live.poll();
            }
            Err(e) => {
                self.loading_msg = format!("Mod install failed: {e}");
            }
        }
        self.refresh_install_prompt();
        self.invalidate();
    }

    fn accept_mod_install(&mut self) {
        if self.mod_install_in_flight {
            return;
        }
        if !self.install_targets.need_asi() {
            let res = self.install_targets.install(EMBEDDED_SYNC_LUAU.as_bytes(), &[]);
            self.finish_mod_install(res);
            return;
        }
        if let Some(local_asi) = self.local_route_asi_bytes() {
            let res = self
                .install_targets
                .install(EMBEDDED_SYNC_LUAU.as_bytes(), &local_asi);
            self.finish_mod_install(res);
            return;
        }
        let targets = std::mem::take(&mut self.install_targets);
        let client = Arc::clone(&self.client);
        let cached = self.route_asi_asset.clone();
        let slot = Arc::clone(&self.mod_install_slot);
        let hwnd_val = self.hwnd as isize;
        self.mod_install_in_flight = true;
        self.loading_msg = "Downloading gtavimap_route.asi...".into();
        self.invalidate();
        std::thread::spawn(move || {
            let res = update::fetch_route_asi(&client, env!("CARGO_PKG_VERSION"), cached.as_ref())
                .and_then(|asi| targets.install(EMBEDDED_SYNC_LUAU.as_bytes(), &asi));
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
            if hwnd_val != 0 {
                unsafe {
                    PostMessageW(hwnd_val as HWND, WM_MOD_INSTALL_DONE, 0, 0);
                }
            }
        });
    }

    fn apply_mod_install_done(&mut self) {
        let taken = self.mod_install_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(res) = taken {
            self.finish_mod_install(res);
        }
    }

    fn decline_mod_install(&mut self) {
        self.progress.declined_mod_install = true;
        self.progress.declined_mod_version = Some(env!("CARGO_PKG_VERSION").to_string());
        self.install_targets = TargetReport::default();
        self.save_progress();
        self.invalidate();
    }

    fn apply_update_checked(&mut self) {
        let mut dirty = false;
        let tag = self.update_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tag) = tag {
            self.pending_update = Some(tag);
            dirty = true;
        }
        let asi = self.route_asi_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(asi) = asi {
            self.route_asi_asset = Some(asi);
            self.refresh_install_prompt();
            dirty = true;
        }
        if dirty {
            self.invalidate();
        }
    }

    fn accept_update(&mut self) {
        if let Some(tag) = self.pending_update.take() {
            self.update_install_approved = true;
            self.loading_msg = format!("GTAVIMap v{tag} will install when you exit");
            self.invalidate();
        }
    }

    fn decline_update(&mut self) {
        if let Some(tag) = self.pending_update.take() {
            self.update_install_approved = false;
            self.progress.skipped_update = Some(tag.clone());
            if let Ok(exe) = std::env::current_exe() {
                update::discard_staged(&exe);
            }
            self.save_progress();
            self.loading_msg =
                format!("Update skipped; v{tag} will not be offered again unless a newer release appears");
            self.invalidate();
        }
    }

    fn dismiss_follow_tip(&mut self) {
        if let Some(step) = self.tip_step {
            self.progress.seen_follow_tip = true;
            if step >= TIP_WAYPOINT {
                self.progress.seen_tips_v2 = true;
            }
            if step == TIP_STAR_REMINDER || step == TIP_STAR_THANKS_2ND {
                self.progress.seen_star_reminder = true;
            }
            self.tip_step = None;
            self.tip_rect = None;
            self.save_progress();
            self.invalidate();
        }
    }

    fn click_github_star(&mut self) -> ClickAction {
        let was_reminder = self.tip_step == Some(TIP_STAR_REMINDER);
        self.progress.github_starred = true;
        self.progress.seen_follow_tip = true;
        self.progress.seen_tips_v2 = true;
        if was_reminder || self.progress.open_count >= 2 {
            self.progress.seen_star_reminder = true;
        }
        self.tip_step = Some(if was_reminder || self.progress.open_count == 2 {
            TIP_STAR_THANKS_2ND
        } else {
            TIP_STAR_THANKS
        });
        self.tip_rect = None;
        self.loading_msg = "Thanks for starring GTAVIMap on GitHub!".into();
        self.save_progress();
        self.invalidate();
        ClickAction::OpenUrl(GITHUB_REPO_URL)
    }

    fn advance_or_dismiss_tip(&mut self, inside_card: bool) -> ClickAction {
        let Some(step) = self.tip_step else {
            return ClickAction::None;
        };
        if !inside_card {
            self.dismiss_follow_tip();
            return ClickAction::None;
        }
        match step {
            TIP_FOLLOW => {
                self.progress.seen_follow_tip = true;
                self.tip_step = if self.progress.seen_tips_v2 { None } else { Some(TIP_WAYPOINT) };
                self.tip_rect = None;
                self.save_progress();
                self.invalidate();
                ClickAction::None
            }
            TIP_WAYPOINT => {
                self.tip_step = Some(TIP_FASTEST_GPS);
                self.tip_rect = None;
                self.invalidate();
                ClickAction::None
            }
            TIP_FASTEST_GPS => {
                if self.progress.hide_star {
                    self.progress.seen_tips_v2 = true;
                    self.tip_step = None;
                } else {
                    self.tip_step = if self.progress.github_starred {
                        self.progress.seen_tips_v2 = true;
                        Some(TIP_STAR_THANKS)
                    } else {
                        Some(TIP_STAR)
                    };
                }
                self.tip_rect = None;
                self.save_progress();
                self.invalidate();
                ClickAction::None
            }
            TIP_STAR | TIP_STAR_REMINDER => self.click_github_star(),
            _ => {
                self.dismiss_follow_tip();
                ClickAction::None
            }
        }
    }

    fn enable_collectibles_only(&mut self) {
        self.enabled_cats.clear();
        for c in &self.data.categories {
            if c.collectible {
                self.enabled_cats.insert(c.key.clone());
            }
        }
        // Fallback if upstream ever clears collectible flags: enable first 5 categories.
        if self.enabled_cats.is_empty() {
            for c in self.data.categories.iter().take(5) {
                self.enabled_cats.insert(c.key.clone());
            }
        }
    }

    fn rebuild_list_rows(&mut self) {
        self.rows_rev = self.rows_rev.wrapping_add(1);
        self.list_rows.clear();
        if self.search_text.trim().is_empty() {
            self.search_cursor = None;
            self.search_hidden_found = 0;
            for i in 0..self.data.categories.len() {
                self.list_rows.push(ListRow::Category(i));
            }
        } else {
            let ref_xy = self
                .live
                .player
                .as_ref()
                .map(|p| (p.x, p.y))
                .unwrap_or_else(|| crate::coords::uv_to_game(self.cam.center_u, self.cam.center_v));
            let res = search::run_search(
                &self.data,
                &self.search_text,
                self.progress.found.collected(),
                self.progress.hide_collected,
                ref_xy,
            );
            self.search_hidden_found = res.hidden_found_markers;
            if !res.categories.is_empty() {
                let mut hdr = format!("Categories ({})", res.categories.len());
                if res.used_typo_fallback && res.markers.is_empty() {
                    hdr.push_str(" · typo match");
                }
                self.list_rows.push(ListRow::Section(hdr));
                for ci in res.categories {
                    self.list_rows.push(ListRow::Category(ci));
                }
            }
            if !res.markers.is_empty() {
                let mut hdr = if res.total_markers > res.markers.len() {
                    format!("Markers ({} · top {})", res.total_markers, res.markers.len())
                } else {
                    format!("Markers ({})", res.total_markers)
                };
                if res.hidden_found_markers > 0 {
                    hdr.push_str(&format!(" · {} found hidden", res.hidden_found_markers));
                }
                if res.used_typo_fallback {
                    hdr.push_str(" · typo match");
                }
                self.list_rows.push(ListRow::Section(hdr));
                for hit in res.markers {
                    self.list_rows.push(ListRow::Marker(hit));
                }
            }
            self.search_cursor = self
                .list_rows
                .iter()
                .position(|r| matches!(r, ListRow::Marker(_)))
                .or_else(|| self.list_rows.iter().position(|r| matches!(r, ListRow::Category(_))));
        }
        let max_scroll = self.max_list_scroll();
        self.list_scroll = self.list_scroll.clamp(0, max_scroll);
        if self
            .hovered_row
            .is_some_and(|i| matches!(self.list_rows.get(i), None | Some(ListRow::Section(_))))
        {
            self.hovered_row = None;
        }
    }

    fn search_clear_rect(&self) -> Option<BtnRect> {
        if !self.sidebar_open || self.search_text.is_empty() {
            return None;
        }
        let t = self.top_layout();
        let btn_w = t.edit_h.max(20);
        Some(BtnRect {
            id: 0,
            x: self.sidebar_w() - 10 - btn_w,
            y: t.edit_y,
            w: btn_w,
            h: t.edit_h,
            label: "×",
        })
    }

    fn clear_search(&mut self) {
        if self.search_text.is_empty() {
            return;
        }
        self.search_text.clear();
        self.list_scroll = 0;
        self.rebuild_list_rows();
        if !self.search_hwnd.is_null() {
            let empty = to_wide("");
            unsafe { SetWindowTextW(self.search_hwnd, empty.as_ptr()) };
        }
        self.layout_controls();
        self.invalidate();
    }

    fn move_search_cursor(&mut self, delta: i32) {
        if self.search_text.trim().is_empty() || delta == 0 {
            return;
        }
        let clickable: Vec<usize> = self
            .list_rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| (!matches!(r, ListRow::Section(_))).then_some(i))
            .collect();
        if clickable.is_empty() {
            self.search_cursor = None;
            return;
        }
        let next = match self.search_cursor.and_then(|c| clickable.iter().position(|&i| i == c)) {
            Some(pos) => {
                let target = (pos as isize + delta as isize).clamp(0, clickable.len() as isize - 1) as usize;
                clickable[target]
            }
            None if delta > 0 => clickable[0],
            None => *clickable.last().unwrap(),
        };
        if self.search_cursor == Some(next) {
            return;
        }
        self.search_cursor = Some(next);
        let rh = self.row_height();
        let visible_h = (self.win_h - self.status_height() - self.list_top()).max(rh);
        let row_top = next as i32 * rh;
        let row_bot = row_top + rh;
        if row_top < self.list_scroll {
            self.list_scroll = row_top;
        } else if row_bot > self.list_scroll + visible_h {
            self.list_scroll = (row_bot - visible_h).clamp(0, self.max_list_scroll());
        }
        self.invalidate();
    }

    fn toggle_category_row(&mut self, ci: usize, right_click: bool) {
        let Some(cat) = self.data.categories.get(ci) else { return };
        let key = cat.key.clone();
        self.parked_cats.clear();
        if right_click {
            self.prev_enabled_cats = Some(self.enabled_cats.clone());
            // Right-click solos category; right-clicking soloed category resets to collectibles.
            if self.enabled_cats.len() == 1 && self.enabled_cats.contains(&key) {
                self.enable_collectibles_only();
            } else {
                self.enabled_cats.clear();
                self.enabled_cats.insert(key);
            }
        } else if !self.enabled_cats.remove(&key) {
            self.enabled_cats.insert(key);
        }
        self.enabled_cats_unset = false;
        self.save_progress();
        self.invalidate();
    }

    fn max_list_scroll(&self) -> i32 {
        let visible_h = (self.win_h - self.status_height() - self.list_top()).max(1);
        let content_h = self.list_rows.len() as i32 * self.row_height();
        (content_h - visible_h).max(0)
    }

    fn is_offline(&self) -> bool {
        self.offline_forced || self.progress.offline_mode
    }

    fn precache_status(&self) -> Option<tiles::PrecacheStatus> {
        self.precache.as_ref().map(|p| p.status())
    }

    fn precache_running(&self) -> bool {
        self.precache_status().is_some_and(|s| s.running)
    }

    fn refresh_menu_action(&self, b: BtnRect) -> ClickAction {
        ClickAction::RefreshMenu {
            x: b.x,
            y: b.y + b.h,
            offline: self.is_offline(),
            offline_forced: self.offline_forced,
            night_mode: self.progress.night_mode,
            precache: self.precache_status().filter(|s| s.running),
        }
    }

    fn set_offline_mode(&mut self, offline: bool) {
        if self.offline_forced {
            self.loading_msg = "Offline mode is forced by --offline / GTAVIMAP_OFFLINE".into();
            self.invalidate();
            return;
        }
        if self.progress.offline_mode == offline {
            return;
        }
        self.progress.offline_mode = offline;
        self.client.set_offline(offline);
        if offline {
            if let Some(ref pc) = self.precache {
                pc.cancel();
            }
            self.loading_msg = "Offline mode: ON (all network requests blocked)".into();
        } else {
            self.tiles.clear_failed();
            self.screenshots.clear_failed();
            self.loading_msg = "Offline mode: OFF (network requests enabled)".into();
        }
        self.save_progress();
        self.invalidate();
    }

    fn start_tile_precache(&mut self) {
        if self.is_offline() {
            self.loading_msg = "Turn off Offline mode before downloading tiles".into();
            self.invalidate();
            return;
        }
        if self.precache_running() {
            return;
        }
        if self.data.markers.is_empty() && !self.data_load_in_flight {
            self.start_data_load(false);
        } else if !self.bridge_init_in_flight
            && self
                .save_crypto
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
        {
            self.start_save_bridge_init();
        }
        let pc = tiles::TilePrecache::start(
            Arc::clone(&self.client),
            self.exe_dir.join("cache").join("tiles"),
            self.progress.night_mode,
            self.hwnd as isize,
            WM_PRECACHE_PROGRESS,
        );
        let st = pc.status();
        self.precache = Some(pc);
        self.loading_msg = precache_status_message(st);
        self.invalidate();
    }

    fn cancel_tile_precache(&mut self) {
        if let Some(ref pc) = self.precache {
            pc.cancel();
            self.loading_msg = "Cancelling offline map download...".into();
            self.invalidate();
        }
    }

    fn apply_precache_progress(&mut self) {
        let Some(st) = self.precache_status() else { return };
        self.loading_msg = precache_status_message(st);
        if !st.running {
            self.precache = None;
        }
        self.invalidate();
    }

    fn start_data_load(&mut self, force_refresh: bool) {
        if force_refresh && self.is_offline() {
            self.loading_msg = "Offline mode: using cached data (click Offline to go online)".into();
            self.invalidate();
            return;
        }
        if self.data_load_in_flight {
            self.loading_msg = "Data load already in progress...".into();
            return;
        }
        self.data_load_in_flight = true;
        self.data_force_refresh = force_refresh;
        self.loading_msg = if force_refresh {
            "Refreshing GTAVIMap datasets...".into()
        } else {
            "Loading GTAVIMap datasets...".into()
        };
        let client = Arc::clone(&self.client);
        let cache_dir = self.exe_dir.join("cache").join("data");
        let slot = Arc::clone(&self.pending_data);
        let hwnd_val = self.hwnd as isize;
        std::thread::spawn(move || {
            let res = load_map_data(client, &cache_dir, force_refresh);
            *slot.lock().unwrap() = Some(res);
            unsafe {
                PostMessageW(hwnd_val as HWND, WM_DATA_READY, 0, 0);
            }
        });
    }

    /// True once the 24 h cache window has rolled over while the app stays
    /// open. The reload is non-forced (fresh files are reused, stale ones are
    /// re-fetched) and waits while a load is running or the map is being dragged.
    fn auto_refresh_due(&self, now: Instant) -> bool {
        if self.is_offline() {
            return false;
        }
        let Some(loaded) = self.data_loaded_at else {
            return false;
        };
        !self.data_load_in_flight
            && !self.dragging
            && now.saturating_duration_since(loaded) >= CACHE_TTL
    }

    fn apply_loaded_data(&mut self) {
        let taken = self.pending_data.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(res) = taken else { return };
        self.data_load_in_flight = false;
        self.data_loaded_at = Some(Instant::now());
        match res {
            Ok(map_data) => {
                let total_markers = map_data.markers.len();
                let total_cats = map_data.categories.len();
                // Expand pre-v0.4.0 parent keys (weapon/other/vehicle/gang) once.
                // Keys missing from this dataset are parked, not dropped, and merged
                // back in automatically if upstream returns them later.
                let legacy_cats = !self.progress.categories_migrated;
                let mut saved = self.enabled_cats.clone();
                saved.extend(self.parked_cats.iter().cloned());
                let (migrated, parked) = split_enabled_categories(
                    &saved,
                    &self.parked_cats,
                    &map_data.categories,
                    legacy_cats,
                );
                let mut progress_dirty = legacy_cats || migrated != self.enabled_cats;
                self.enabled_cats = migrated;
                self.parked_cats = parked;
                self.progress.categories_migrated = true;
                self.loading_msg = loaded_status_message(
                    total_markers,
                    total_cats,
                    map_data.qa,
                    map_data.warning.as_deref(),
                    self.load_warning.as_deref(),
                );
                self.data = map_data;
                self.aimed_marker = None;
                self.hovered_marker = None;
                self.selected_marker = None;
                if self.progress.found.migrate_aliases(&self.data.key_aliases) {
                    progress_dirty = true;
                }
                self.recompute_found_counts();
                if self.enabled_cats_unset {
                    self.enable_collectibles_only();
                    self.enabled_cats_unset = false;
                    progress_dirty = true;
                }
                self.rebuild_list_rows();
                if self.data_force_refresh {
                    self.last_synced_save = None;
                    self.save_sync_failed = None;
                }
                self.start_save_bridge_init();
                if progress_dirty {
                    self.save_progress();
                }
                trim_working_set();
                self.invalidate();
            }
            Err(e) => {
                self.loading_msg = format!("Data load failed: {e}");
                self.wishlist_save_ready = true;
                self.invalidate();
            }
        }
    }

    fn start_save_bridge_init(&mut self) {
        if self.bridge_init_in_flight {
            self.bridge_init_recheck = true;
            return;
        }
        self.bridge_init_in_flight = true;
        self.bridge_init_recheck = false;
        let client = Arc::clone(&self.client);
        let cache_dir = self.exe_dir.join("cache");
        let markers = self.data.markers.clone();
        let categories = self.data.categories.clone();
        let bridge_slot = Arc::clone(&self.save_bridge);
        let crypto_slot = Arc::clone(&self.save_crypto);
        let force_refresh = self.data_force_refresh;
        let hwnd_val = self.hwnd as isize;
        std::thread::spawn(move || {
            let bridge = Arc::new(SaveBridge::build(&client, &cache_dir, &markers, &categories, force_refresh));
            *bridge_slot.lock().unwrap() = Some(bridge);
            if let Ok(params) = load_crypto_params(&client, &cache_dir) {
                *crypto_slot.lock().unwrap() = Some(params);
            }
            unsafe {
                PostMessageW(hwnd_val as HWND, WM_BRIDGE_READY, 0, 0);
            }
        });
    }

    /// Bridge/crypto are ready: start the save sync now, or rebuild the bridge
    /// first if another data load landed while this init was running.
    fn apply_bridge_ready(&mut self) {
        self.bridge_init_in_flight = false;
        if self.bridge_init_recheck {
            self.bridge_init_recheck = false;
            self.start_save_bridge_init();
            return;
        }
        self.maybe_start_save_sync();
        if !self.save_sync_in_flight && !self.wishlist_save_ready {
            // No save to decode, or save sync cannot start: stop hiding the first-open card.
            self.wishlist_save_ready = true;
            if self.live.save.is_none() {
                self.push_wishlist_cfg();
            }
            self.invalidate();
        }
        trim_working_set();
    }

    fn maybe_start_save_sync(&mut self) {
        if self.save_sync_in_flight || self.bridge_init_in_flight {
            return;
        }
        let Some(ref s) = self.live.save else {
            return;
        };
        let stamp = (s.path.clone(), s.modified);
        if self.last_synced_save.as_ref() == Some(&stamp)
            || self.save_sync_failed.as_ref() == Some(&stamp)
        {
            return;
        }
        let bridge = self.save_bridge.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let params = self.save_crypto.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let (Some(bridge), Some(params)) = (bridge, params) else {
            return;
        };
        self.save_sync_in_flight = true;
        let pending_slot = Arc::clone(&self.pending_save_sync);
        let hwnd_val = self.hwnd as isize;
        std::thread::spawn(move || {
            let outcome = match std::fs::read(&stamp.0)
                .ok()
                .and_then(|raw| read_save_collectibles(&params, &raw).ok())
            {
                Some(dec) => {
                    let matched = bridge.match_save(&dec);
                    let summary = dec.summary(matched.len());
                    PendingSaveSync {
                        matched,
                        summary: Some(summary),
                        wishlist: Some(dec.wishlist),
                        synced: Some(stamp),
                        failed: None,
                    }
                }
                None => PendingSaveSync {
                    matched: HashSet::new(),
                    summary: None,
                    wishlist: None,
                    synced: None,
                    failed: Some(stamp),
                },
            };
            *pending_slot.lock().unwrap() = Some(outcome);
            unsafe {
                PostMessageW(hwnd_val as HWND, WM_SAVE_SYNC, 0, 0);
            }
        });
    }

    fn apply_save_sync(&mut self) {
        self.save_sync_in_flight = false;
        let Some(outcome) = self.pending_save_sync.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let first_wishlist_save = self.last_synced_save.is_none();
        if !self.wishlist_save_ready {
            self.wishlist_save_ready = true;
            self.invalidate();
        }
        if let Some(stamp) = outcome.synced.clone() {
            self.last_synced_save = Some(stamp);
            self.save_sync_failed = None;
        } else {
            // Do not retry the same broken save every few seconds; wait until
            // the save file actually changes (new write or game patch save).
            let newly_failed = self.save_sync_failed != outcome.failed;
            self.save_sync_failed = outcome.failed.clone();
            if newly_failed {
                self.loading_msg = "Save sync failed; waiting for the save file to change".into();
                self.invalidate();
            }
        }
        let had_summary = outcome.summary.is_some();
        if let Some(summary) = outcome.summary {
            self.save_summary = Some(summary);
        }
        if let Some(wl) = outcome.wishlist {
            let changed_wl = self.wishlist_save != wl;
            self.wishlist_save = wl;
            if self.wishlist_completed() && !self.progress.wishlist_radar_prompted {
                self.progress.wishlist_radar_prompted = true;
                self.save_progress();
            }
            if first_wishlist_save || changed_wl {
                self.push_wishlist_cfg();
                self.sync_wishlist_window();
            }
        }
        let synced = outcome.synced.is_some();
        let mut stale_save_not_in_live = false;
        let (added, mut removed) = if synced {
            let live_keys: HashSet<String> =
                if self.live.game_running && !self.live.live_found_counts.is_empty() {
                    self.save_bridge
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .as_ref()
                        .map(|b| {
                            b.match_hashes(self.live.live_found_counts.keys())
                                .into_iter()
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    HashSet::new()
                };
            stale_save_not_in_live = self
                .progress
                .found
                .save_synced()
                .iter()
                .any(|k| !outcome.matched.contains(k) && !live_keys.contains(k));
            self.progress.found.apply_save_snapshot(&outcome.matched)
        } else {
            (0, 0)
        };
        let mut save_pct_changed = false;
        if synced {
            let new_pct = self
                .save_summary
                .map(|s| s.completion_pct)
                .filter(|p| p.is_finite());
            let pct_dropped = match (self.progress.last_save_pct, new_pct) {
                (Some(prev), Some(curr)) => prev > curr + 0.5,
                _ => false,
            };
            if let Some(curr) = new_pct {
                if self
                    .progress
                    .last_save_pct
                    .map_or(true, |prev| (prev - curr).abs() > 0.05)
                {
                    self.progress.last_save_pct = Some(curr);
                    save_pct_changed = true;
                }
            }
            if pct_dropped || stale_save_not_in_live {
                removed += self.progress.found.clear_live_synced();
                if !self.live.game_running {
                    removed += self.progress.found.clear_mod_synced();
                    // Persist cutoff so reopening offline never re-imports Playthrough 1's untouched gtavimap_sync.json.
                    self.live.mod_done_dirty = false;
                    let save_ms = self
                        .last_synced_save
                        .as_ref()
                        .and_then(|(_, m)| m.duration_since(SystemTime::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as u64);
                    let cut = match (self.live.mod_file_mtime_ms(), save_ms) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    if let Some(ms) = cut {
                        if self
                            .progress
                            .mod_done_ignore_before_ms
                            .map_or(true, |prev| ms > prev)
                        {
                            self.progress.mod_done_ignore_before_ms = Some(ms);
                            self.live.set_mod_done_ignore_before_ms(Some(ms));
                            save_pct_changed = true;
                        }
                    }
                }
            }
        }
        if added > 0 || removed > 0 {
            self.recompute_found_counts();
            let change = match (added, removed) {
                (a, 0) => format!("+{a} found item(s)"),
                (0, r) => format!("-{r} stale item(s)"),
                (a, r) => format!("+{a} / -{r} item(s)"),
            };
            self.loading_msg = match self.save_summary {
                Some(s) => format!("Auto-synced {change} from save · {}", save_summary_text(&s)),
                None => format!("Auto-synced {change} from save"),
            };
            self.save_progress();
            self.invalidate();
        } else {
            if save_pct_changed {
                self.save_progress();
            }
            if had_summary {
                if let Some(s) = self.save_summary {
                    self.loading_msg = format!("Save synced · {}", save_summary_text(&s));
                }
                self.invalidate();
            }
        }
        // Re-check live RAM hashes in case they arrived before SaveBridge finished loading.
        if !self.live.live_found_counts.is_empty() {
            self.live.live_found_dirty = true;
            self.sync_live_collectibles();
        }
    }

    /// Reconcile pins for the ids `gtavimap_sync.luau` reports done (exact, via SaveBridge).
    fn sync_mod_done(&mut self) {
        if !self.live.mod_done_dirty {
            return;
        }
        let Some(bridge) = self.save_bridge.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return };
        self.live.mod_done_dirty = false;
        let matched: HashSet<String> = bridge
            .match_hashes(self.live.mod_done.iter())
            .into_iter()
            .collect();
        let (added, removed) = self.progress.found.apply_mod_snapshot(&matched);
        let cutoff_changed =
            self.progress.mod_done_ignore_before_ms != self.live.mod_done_ignore_before_ms();
        if cutoff_changed {
            self.progress.mod_done_ignore_before_ms = self.live.mod_done_ignore_before_ms();
        }
        if added > 0 || removed > 0 {
            self.recompute_found_counts();
            self.loading_msg = match (added, removed) {
                (a, 0) => format!("Mod synced +{a} robbery/stunt/gang/weapon item(s)"),
                (0, r) => format!("Mod cleared -{r} stale robbery/stunt/gang/weapon item(s)"),
                (a, r) => format!("Mod synced +{a} / -{r} robbery/stunt/gang/weapon item(s)"),
            };
            self.save_progress();
            self.invalidate();
        } else if cutoff_changed {
            self.save_progress();
        }
    }

    fn sync_live_collectibles(&mut self) {
        self.sync_mod_done();
        if self.bridge_init_in_flight
            || (!self.live.live_found_dirty && self.live.pending_pickups.is_empty())
        {
            return;
        }
        let bridge = self.save_bridge.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut added = 0usize;
        let mut last_name: Option<String> = None;

        if self.live.live_found_dirty {
            if let Some(ref b) = bridge {
                self.live.live_found_dirty = false;
                for &h in self.live.live_found_counts.keys() {
                    for key in b.match_hashes(std::iter::once(&h)) {
                        if self.progress.found.mark_save_synced(&key) {
                            added += 1;
                        }
                    }
                }
            }
        }

        // Category-filtered live proximity fallback for real-time pickups whose JOAAT hash isn't
        // in SaveBridge (e.g. Readable Magazines, Luxury Watches, Basketball Hoops, RNG yellow-box cards).
        if !self.data.markers.is_empty() && !self.live.pending_pickups.is_empty() {
            let pickups = std::mem::take(&mut self.live.pending_pickups);
            for p in pickups {
                if bridge
                    .as_ref()
                    .is_some_and(|b| !b.match_hashes(std::iter::once(&p.hash)).is_empty())
                {
                    continue;
                }
                let mut best: Option<(usize, f64)> = None;
                let mut candidates = 0usize;
                for (i, m) in self.data.markers.iter().enumerate() {
                    if self.progress.found.contains(&m.key) {
                        continue;
                    }
                    let cat = &self.data.categories[m.cat_idx];
                    if !ram_category_matches(p.meta_38, p.meta_30, &cat.key) {
                        continue;
                    }
                    let dx = m.game_x - p.x;
                    let dy = m.game_y - p.y;
                    let d2 = dx * dx + dy * dy;
                    if d2 <= 30.0 * 30.0 {
                        candidates += 1;
                        if best.map_or(true, |(_, bd2)| d2 < bd2) {
                            best = Some((i, d2));
                        }
                    }
                }
                let Some((mi, _)) = best.filter(|_| candidates == 1) else { continue };
                let m = &self.data.markers[mi];
                if self.progress.found.mark_live_synced(&m.key) {
                    added += 1;
                    last_name = Some(m.name.clone());
                }
            }
        }

        if added > 0 {
            self.recompute_found_counts();
            self.loading_msg = match (added, last_name) {
                (1, Some(name)) => format!("Live pickup synced: {name}"),
                _ => format!("Live synced +{added} found item(s) from game RAM"),
            };
            self.save_progress();
            self.invalidate();
        }
    }

    fn update_hover(&mut self, x: i32, y: i32) {
        self.mouse_x = x;
        self.mouse_y = y;
        let (mx, my, mw, mh) = self.map_rect();
        if x < mx {
            let prev_marker = self.hovered_marker;
            let prev_wl = self.hovered_wishlist.take();
            let prev_row = self.hovered_row;
            let prev_stack = self.hovered_stack;
            self.hovered_marker = None;
            self.hovered_stack = 0;
            if y >= self.list_top() && y < self.win_h - self.status_height() {
                let idx = ((y - self.list_top() + self.list_scroll) / self.row_height()) as usize;
                self.hovered_row = match self.list_rows.get(idx) {
                    Some(ListRow::Category(_) | ListRow::Marker(_)) => Some(idx),
                    _ => None,
                };
            } else {
                self.hovered_row = None;
            }
            if prev_marker != self.hovered_marker
                || prev_wl.is_some()
                || prev_row != self.hovered_row
                || prev_stack != self.hovered_stack
            {
                self.invalidate();
            }
            return;
        }
        let prev_row = self.hovered_row;
        self.hovered_row = None;
        if x >= mx + mw || y < my || y >= my + mh {
            let changed = self.hovered_marker.take().is_some()
                || self.hovered_wishlist.take().is_some()
                || prev_row.is_some()
                || self.hovered_stack != 0;
            self.hovered_stack = 0;
            if changed {
                self.invalidate();
            }
            return;
        }
        let vx = (x - mx) as f64;
        let vy = (y - my) as f64;
        let vp_w = mw as f64;
        let vp_h = mh as f64;
        // Hoist zoom and rotation out of the per-marker loop.
        let wp = self.cam.world_pixels();
        let (sin, cos) = self.cam.rotation.sin_cos();
        let (cu, cv) = (self.cam.center_u, self.cam.center_v);
        let mut near_shots: Vec<(f64, usize)> = Vec::new();
        let mut hits: Vec<(usize, f64, f64)> = Vec::new();
        let prefetch_r2 = 140.0 * 140.0;
        let allow_prefetch = self.cam.zoom >= 12.0;
        for cat in &self.data.categories {
            if !self.enabled_cats.contains(&cat.key) {
                continue;
            }
            for &i in &cat.marker_indices {
                let m = &self.data.markers[i];
                let ex = (m.u - cu) * wp;
                let ey = (m.v - cv) * wp;
                let sx = ex * cos - ey * sin + vp_w * 0.5;
                let sy = ex * sin + ey * cos + vp_h * 0.5;
                if sx < -12.0 || sy < -12.0 || sx > vp_w + 12.0 || sy > vp_h + 12.0 {
                    continue;
                }
                let dx = sx - vx;
                let dy = sy - vy;
                let d2 = dx * dx + dy * dy;
                let in_hit = d2 <= 121.0;
                let in_prefetch = allow_prefetch && !m.screenshot.is_empty() && d2 <= prefetch_r2;
                if (!in_hit && !in_prefetch) || !self.marker_visible(i) {
                    continue;
                }
                if in_hit {
                    hits.push((i, sx, sy));
                }
                if in_prefetch {
                    near_shots.push((d2, i));
                }
            }
        }
        let next_wl = self
            .visible_wishlist_cars()
            .filter_map(|c| {
                let (u, v) = game_to_uv(c.x, c.y);
                let (sx, sy) = self.cam.uv_to_viewport(u, v, vp_w, vp_h);
                let d2 = (sx - vx).powi(2) + (sy - vy).powi(2);
                (d2 <= 196.0).then_some((d2, c.model.clone()))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, model)| model);
        let next = if next_wl.is_some() {
            None
        } else {
            hit_test(hits.iter().copied(), vx, vy, 11.0)
        };
        let next_stack = if next.is_some() { hits.len().max(1) } else { 0 };
        if !near_shots.is_empty() {
            near_shots.sort_by(|a, b| a.0.total_cmp(&b.0));
            for &(_, mi) in near_shots.iter().take(4) {
                if Some(mi) != next {
                    self.screenshots.prefetch(&self.data.markers[mi].screenshot);
                }
            }
        }
        if next != self.hovered_marker
            || next_wl != self.hovered_wishlist
            || prev_row != self.hovered_row
            || next_stack != self.hovered_stack
        {
            self.hovered_marker = next;
            self.hovered_wishlist = next_wl;
            self.hovered_stack = next_stack;
            if let Some(mi) = next {
                // Start fetching hovered pin's screenshot immediately (don't wait for WM_PAINT).
                let shot = &self.data.markers[mi].screenshot;
                if !shot.is_empty() {
                    let _ = self.screenshots.get_or_request(shot);
                }
            }
            self.invalidate();
        }
    }

    fn toggle_marker_found(&mut self, mi: usize, record_undo: bool) {
        if let Some(m) = self.data.markers.get(mi) {
            let key = m.key.clone();
            self.progress.found.toggle_manual(&key, record_undo);
            self.recompute_found_counts();
            self.selected_marker = Some(mi);
            self.save_progress();
            self.invalidate();
        }
    }

    /// Visible markers under a map point, nearest first.
    fn markers_at(&self, x: i32, y: i32) -> Vec<usize> {
        let (mx, my, mw, mh) = self.map_rect();
        if x < mx || y < my || x >= mx + mw || y >= my + mh {
            return Vec::new();
        }
        let vx = (x - mx) as f64;
        let vy = (y - my) as f64;
        let vp_w = mw as f64;
        let vp_h = mh as f64;
        // Hoist zoom and rotation out of the per-marker loop.
        let wp = self.cam.world_pixels();
        let (sin, cos) = self.cam.rotation.sin_cos();
        let (cu, cv) = (self.cam.center_u, self.cam.center_v);
        let mut hits: Vec<(f64, usize)> = Vec::new();
        for cat in &self.data.categories {
            if !self.enabled_cats.contains(&cat.key) {
                continue;
            }
            for &i in &cat.marker_indices {
                let m = &self.data.markers[i];
                let ex = (m.u - cu) * wp;
                let ey = (m.v - cv) * wp;
                let sx = ex * cos - ey * sin + vp_w * 0.5;
                let sy = ex * sin + ey * cos + vp_h * 0.5;
                let dx = sx - vx;
                let dy = sy - vy;
                let d2 = dx * dx + dy * dy;
                if d2 <= 121.0 && self.marker_visible(i) {
                    hits.push((d2, i));
                }
            }
        }
        hits.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        hits.into_iter().map(|(_, i)| i).collect()
    }

    fn prepare_marker_stack_menu(&self, x: i32, y: i32) -> ClickAction {
        let hits = self.markers_at(x, y);
        if hits.len() < 2 {
            return ClickAction::None;
        }
        let mut ordered = hits;
        // Unfound pins first, nearest first within each group.
        ordered.sort_by_key(|&mi| self.progress.found.contains(&self.data.markers[mi].key));
        let total = ordered.len();
        ordered.truncate(12);
        // Snapshot marker keys before TrackPopupMenu: WM_DATA_READY can replace
        // self.data while the modal menu loop runs, invalidating raw indices.
        let items = ordered
            .into_iter()
            .map(|mi| {
                let m = &self.data.markers[mi];
                let cat = &self.data.categories[m.cat_idx];
                let label = marker_menu_label(&m.name, &cat.name, self.progress.found.contains(&m.key));
                (m.key.clone(), label)
            })
            .collect();
        ClickAction::StackMenu { x, y, items, total }
    }

    fn jump_first_result(&mut self) {
        let target = self
            .search_cursor
            .filter(|&i| i < self.list_rows.len() && !matches!(self.list_rows[i], ListRow::Section(_)))
            .or_else(|| self.list_rows.iter().position(|r| matches!(r, ListRow::Marker(_))))
            .or_else(|| {
                (!self.search_text.trim().is_empty())
                    .then(|| self.list_rows.iter().position(|r| matches!(r, ListRow::Category(_))))
                    .flatten()
            });
        match target.and_then(|i| self.list_rows.get(i)) {
            Some(ListRow::Marker(hit)) => {
                let mi = hit.idx;
                self.jump_to_marker(mi);
            }
            Some(ListRow::Category(ci)) => {
                let ci = *ci;
                self.toggle_category_row(ci, false);
            }
            _ => {}
        }
    }

    fn jump_to_marker(&mut self, marker_idx: usize) {
        if let Some(m) = self.data.markers.get(marker_idx) {
            self.follow_player = false;
            let cat_key = self.data.categories[m.cat_idx].key.clone();
            self.enabled_cats.insert(cat_key);
            self.enabled_cats_unset = false;
            self.cam.center_u = m.u;
            self.cam.center_v = m.v;
            if self.cam.zoom < 14.0 {
                self.cam.zoom = 14.0;
            }
            self.cam.clamp();
            self.selected_marker = Some(marker_idx);
            self.save_progress();
            self.invalidate();
        }
    }

    fn layout_controls(&self) {
        let t = self.top_layout();
        unsafe {
            if !self.search_hwnd.is_null() {
                if self.sidebar_open {
                    ShowWindow(self.search_hwnd, SW_SHOW);
                    let clear_reserve = self.search_clear_rect().map_or(0, |b| b.w + 4);
                    let edit_w = (self.sidebar_w() - 20 - clear_reserve).max(0);
                    MoveWindow(self.search_hwnd, 10, t.edit_y, edit_w, t.edit_h, 1);
                } else {
                    ShowWindow(self.search_hwnd, SW_HIDE);
                }
            }
            if !self.slider_hwnd.is_null() {
                if self.sidebar_open {
                    ShowWindow(self.slider_hwnd, SW_SHOW);
                    let (sx, sy, sw2, sh2) = self.slider_rect();
                    MoveWindow(self.slider_hwnd, sx, sy, sw2, sh2, 1);
                } else {
                    ShowWindow(self.slider_hwnd, SW_HIDE);
                }
            }
        }
    }

    fn invalidate(&self) {
        unsafe {
            InvalidateRect(self.hwnd, ptr::null(), 0);
        }
    }

    fn recompute_found_counts(&mut self) {
        self.rows_rev = self.rows_rev.wrapping_add(1);
        self.cat_found_counts.clear();
        self.cat_found_counts.reserve(self.data.categories.len());
        let mut col_found = 0usize;
        let mut col_total = 0usize;
        for c in &self.data.categories {
            let found = c
                .marker_indices
                .iter()
                .filter(|&&mi| self.progress.found.contains(&self.data.markers[mi].key))
                .count();
            self.cat_found_counts.push(found);
            if c.collectible {
                col_found += found;
                col_total += c.marker_indices.len();
            }
        }
        self.collectible_found = col_found;
        self.collectible_total = col_total;
        if !self.search_text.trim().is_empty() {
            self.rebuild_list_rows();
        }
    }

    fn collectible_counts(&self) -> (usize, usize) {
        (self.collectible_found, self.collectible_total)
    }

    fn apply_bulk_category_action(&mut self, choice: BulkChoice) {
        self.pending_bulk_action = None;
        self.parked_cats.clear();
        self.prev_enabled_cats = Some(self.enabled_cats.clone());
        match choice {
            BulkChoice::Collectibles => self.enable_collectibles_only(),
            BulkChoice::All => {
                self.enabled_cats = self.data.categories.iter().map(|c| c.key.clone()).collect();
            }
            BulkChoice::None => self.enabled_cats.clear(),
        }
        self.enabled_cats_unset = false;
        self.save_progress();
        self.invalidate();
    }

    fn handle_click(&mut self, x: i32, y: i32, right_click: bool) -> ClickAction {
        let cards = self.prompt_layout_gdi();
        self.handle_click_with_cards(x, y, right_click, &cards)
    }

    fn handle_click_with_cards(
        &mut self,
        x: i32,
        y: i32,
        right_click: bool,
        cards: &[PromptCard],
    ) -> ClickAction {
        match prompts::hit_test(cards, x, y, right_click) {
            PromptOutcome::PassThrough => {}
            PromptOutcome::Swallow => return ClickAction::None,
            PromptOutcome::DismissBulk => {
                self.pending_bulk_action = None;
                self.invalidate();
                return ClickAction::None;
            }
            PromptOutcome::Action(action) => {
                match action {
                    PromptAction::AcceptInstall => self.accept_mod_install(),
                    PromptAction::DeclineInstall => self.decline_mod_install(),
                    PromptAction::AcceptUpdate => self.accept_update(),
                    PromptAction::DeclineUpdate => self.decline_update(),
                    PromptAction::EnableWishlist => self.set_wishlist_radar_enabled(true),
                    PromptAction::DisableWishlist => self.set_wishlist_radar_enabled(false),
                    PromptAction::ConfirmBulk(choice) => self.apply_bulk_category_action(choice),
                }
                return ClickAction::None;
            }
        }
        if self.tip_step.is_some() {
            let inside = !right_click
                && self
                    .tip_rect
                    .is_some_and(|(x0, y0, x1, y1)| x >= x0 && x < x1 && y >= y0 && y < y1);
            // If clicking the star button directly while a tip is open, let the button handler own the thank-you transition.
            let on_star_btn = !right_click && !self.progress.hide_star && hit_rect(self.map_buttons()[7], x, y);
            if !on_star_btn {
                let action = self.advance_or_dismiss_tip(inside);
                if inside {
                    return action;
                }
            }
        }
        // Floating toolbar buttons on top-left of map
        if !right_click {
            for b in self.map_buttons() {
                if b.id == BTN_GITHUB_STAR && self.progress.hide_star {
                    continue;
                }
                if hit_rect(b, x, y) {
                    match b.id {
                        BTN_TOGGLE_SIDEBAR => {
                            self.sidebar_open = !self.sidebar_open;
                            self.layout_controls();
                            self.invalidate();
                        }
                        BTN_FOLLOW => self.toggle_follow_player(),
                        BTN_TRAIL => {
                            self.show_trail = !self.show_trail;
                            self.invalidate();
                        }
                        BTN_NEAREST => self.jump_to_nearest_uncollected(),
                        BTN_AUTO_OPEN => self.toggle_auto_open(),
                        BTN_AIM_MODE => {
                            return ClickAction::AimMenu {
                                x: b.x,
                                y: b.y + b.h,
                                aim_camera: self.progress.aims_at_camera(),
                                compass_rotate: self.progress.compass_rotate,
                            };
                        }
                        BTN_FASTEST_GPS => self.toggle_fastest_game_gps(),
                        BTN_GITHUB_STAR => return self.click_github_star(),
                        _ => {}
                    }
                    return ClickAction::None;
                }
            }
        }

        let sw = self.sidebar_w();
        if x < sw {
            if right_click {
                if let Some(b) = self
                    .sidebar_buttons()
                    .into_iter()
                    .find(|b| b.id == BTN_REFRESH && hit_rect(*b, x, y))
                {
                    return self.refresh_menu_action(b);
                }
            }
            if !right_click {
                if self.search_clear_rect().is_some_and(|b| hit_rect(b, x, y)) {
                    self.clear_search();
                    return ClickAction::None;
                }
                if self.wishlist_toggle_btn.is_some_and(|b| hit_rect(b, x, y)) {
                    self.set_wishlist_radar_enabled(!self.progress.wishlist_radar_enabled);
                    return ClickAction::None;
                }
                for b in self.sidebar_buttons() {
                    if hit_rect(b, x, y) {
                        match b.id {
                            BTN_COLLECTIBLES | BTN_ALL | BTN_NONE => {
                                self.pending_bulk_action = Some(match b.id {
                                    BTN_COLLECTIBLES => BulkChoice::Collectibles,
                                    BTN_ALL => BulkChoice::All,
                                    _ => BulkChoice::None,
                                });
                                self.invalidate();
                                return ClickAction::None;
                            }
                            BTN_PRESETS => {
                                let presets = self
                                    .progress.category_presets
                                    .iter()
                                    .map(|p| {
                                        let active = p.categories.len() == self.enabled_cats.len()
                                            && p.categories
                                                .iter()
                                                .all(|k| self.enabled_cats.contains(k));
                                        (p.name.clone(), p.categories.len(), active)
                                    })
                                    .collect();
                                return ClickAction::PresetsMenu {
                                    x: b.x,
                                    y: b.y + b.h,
                                    presets,
                                    has_prev: self.prev_enabled_cats.is_some(),
                                    default_name: next_default_preset_name(&self.progress.category_presets),
                                    font: self.font_regular,
                                    scale: self.progress.text_scale * self.dpi_scale,
                                };
                            }
                            BTN_HIDE_FOUND => {
                                self.progress.hide_collected = !self.progress.hide_collected;
                                if !self.search_text.trim().is_empty() {
                                    self.rebuild_list_rows();
                                }
                            }
                            BTN_DAY_NIGHT => self.progress.night_mode = !self.progress.night_mode,
                            BTN_REFRESH => {
                                if self.is_offline() || self.precache_running() {
                                    return self.refresh_menu_action(b);
                                }
                                self.start_data_load(true);
                            }
                            _ => {}
                        }
                        self.save_progress();
                        self.invalidate();
                        return ClickAction::None;
                    }
                }
            }
            if y >= self.list_top() && y < self.win_h - self.status_height() {
                let idx = ((y - self.list_top() + self.list_scroll) / self.row_height()) as usize;
                match self.list_rows.get(idx) {
                    Some(ListRow::Category(ci)) => {
                        let ci = *ci;
                        if !self.search_text.trim().is_empty() {
                            self.search_cursor = Some(idx);
                        }
                        self.toggle_category_row(ci, right_click);
                    }
                    Some(ListRow::Marker(hit)) => {
                        let mi = hit.idx;
                        self.search_cursor = Some(idx);
                        self.jump_to_marker(mi);
                    }
                    _ => {}
                }
            }
            return ClickAction::None;
        }

        // Right-click on stacked map pins -> pick which pin to toggle.
        if right_click {
            return self.prepare_marker_stack_menu(x, y);
        }
        // Map click -> toggle collected status of hovered marker
        self.update_hover(x, y);
        if let Some(mi) = self.hovered_marker {
            self.toggle_marker_found(mi, true);
        } else {
            self.selected_marker = None;
            self.invalidate();
        }
        ClickAction::None
    }

    fn paint(&mut self, hdc: HDC) {
        let w = self.win_w.max(1);
        let h = self.win_h.max(1);
        unsafe {
            // One-off paints create and release a window backbuffer so idle RAM stays low;
            // live-follow animation keeps one resident to skip per-frame GDI allocation.
            let mut mem_dc: HDC = ptr::null_mut();
            let mut owned = false;
            let mut unique_bmp: HBITMAP = ptr::null_mut();
            let mut old_bmp: HGDIOBJ = ptr::null_mut();
            if self.motion_animating {
                if self.frame_buffer.as_ref().is_none_or(|fb| fb.w != w || fb.h != h) {
                    self.frame_buffer = FrameBuffer::new(hdc, w, h);
                }
                if let Some(ref fb) = self.frame_buffer {
                    mem_dc = fb.dc;
                }
            }
            if mem_dc.is_null() {
                mem_dc = CreateCompatibleDC(hdc);
                if mem_dc.is_null() {
                    return;
                }
                unique_bmp = CreateCompatibleBitmap(hdc, w, h);
                if unique_bmp.is_null() {
                    DeleteDC(mem_dc);
                    return;
                }
                old_bmp = SelectObject(mem_dc, unique_bmp);
                owned = true;
            }
            SelectObject(mem_dc, GetStockObject(DC_BRUSH));
            let old_font = SelectObject(mem_dc, self.font_regular);

            // 1. Render map viewport on CPU and blit via StretchDIBits
            let (mx, my, mw, mh) = self.map_rect();
            self.canvas.resize(mw as usize, mh as usize);
            self.canvas.draw_tiles(&self.cam, &self.tiles, self.progress.night_mode);
            self.canvas.draw_markers(
                &self.cam,
                &self.data,
                &self.enabled_cats,
                self.progress.found.collected(),
                self.progress.hide_collected,
                self.hovered_marker.or(self.aimed_marker),
                self.selected_marker,
            );
            if self.show_trail {
                self.canvas.draw_trail(&self.cam, &self.trail);
            }
            self.canvas.draw_custom_pins(&self.cam, &self.progress.custom_pins);
            let wl_pts: Vec<(f64, f64)> = self.visible_wishlist_cars().map(|c| (c.x, c.y)).collect();
            if !wl_pts.is_empty() {
                self.canvas.draw_wishlist_cars(&self.cam, &wl_pts);
            }
            let player_uv = self
                .smooth_player
                .or_else(|| self.live.player.as_ref().map(|p| (p.u, p.v)));
            let active_route_len = self.waypoints.active_route().map(|route| {
                self.canvas.draw_gps_route(&self.cam, &route.points_uv, player_uv);
                route.length_m
            });
            if let Some((gx, gy)) = self.waypoints.waypoint() {
                self.canvas
                    .draw_waypoint(&self.cam, gx, gy, self.scaled(9).max(6));
            }
            if let Some(ref p) = self.live.player {
                let mut shown = p.clone();
                (shown.fwd_x, shown.fwd_y) = self.aim_dir(p);
                if let Some((u, v)) = self.smooth_player {
                    shown.u = u;
                    shown.v = v;
                }
                self.canvas.draw_player(&self.cam, &shown);
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: mw,
                    biHeight: -mh, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD {
                    rgbBlue: 0,
                    rgbGreen: 0,
                    rgbRed: 0,
                    rgbReserved: 0,
                }],
            };
            StretchDIBits(
                mem_dc,
                mx,
                my,
                mw,
                mh,
                0,
                0,
                mw,
                mh,
                self.canvas.pixels.as_ptr().cast(),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );

            SetBkMode(mem_dc, TRANSPARENT as i32);

            // Compact short-name tag next to each live Randy's Wish List pin (expands on hover).
            if !wl_pts.is_empty() {
                SelectObject(mem_dc, self.font_small);
                let pad = self.scaled(5);
                for c in self.visible_wishlist_cars() {
                    let (u, v) = game_to_uv(c.x, c.y);
                    let (sx, sy) = self.cam.uv_to_viewport(u, v, mw as f64, mh as f64);
                    if sx < 0.0 || sy < 0.0 || sx > mw as f64 || sy > mh as f64 {
                        continue;
                    }
                    let hovered = self.hovered_wishlist.as_deref() == Some(c.model.as_str());
                    let lbl = if hovered {
                        format!("Randy's Wish List: {} · {}m {}", c.name, c.dist_m, c.dir)
                    } else {
                        c.name
                            .split_once(' ')
                            .map_or(c.name.as_str(), |(_, rest)| rest)
                            .to_string()
                    };
                    let max_lw = (mw - self.scaled(8)).max(self.scaled(40));
                    let lw = (measure_line_width(mem_dc, &lbl) + pad * 2).min(max_lw);
                    let lh = self.scaled(if hovered { 20 } else { 16 });
                    let lx = (mx + sx.round() as i32 + self.scaled(12))
                        .clamp(mx + 4, (mx + mw - lw - 4).max(mx + 4));
                    let ly = (my + sy.round() as i32 - lh / 2)
                        .clamp(my + 4, (my + mh - lh - 4).max(my + 4));
                    fill_rect_rgb(mem_dc, lx, ly, lx + lw, ly + lh, 0x111622);
                    frame_rect_rgb(mem_dc, lx, ly, lx + lw, ly + lh, if hovered { 0xF5B82E } else { 0xB88A24 });
                    SetTextColor(mem_dc, rgb_to_colorref(0xF5B82E));
                    draw_text_line(
                        mem_dc,
                        &lbl,
                        lx + pad,
                        ly,
                        lx + lw - pad,
                        ly + lh,
                        DT_LEFT | DT_END_ELLIPSIS,
                    );
                }
            }

            // 2. Sidebar toggle & Follow pills on top-left of map
            let map_btns = self.map_buttons();
            for b in map_btns {
                if b.id == BTN_GITHUB_STAR {
                    if !self.progress.hide_star {
                        draw_star_button(mem_dc, b, self.progress.github_starred);
                    }
                    continue;
                }
                let active = (b.id == BTN_FOLLOW && self.follow_player)
                    || (b.id == BTN_TRAIL && self.show_trail)
                    || (b.id == BTN_AUTO_OPEN && self.progress.auto_open)
                    || (b.id == BTN_AIM_MODE && self.progress.compass_rotate)
                    || (b.id == BTN_FASTEST_GPS && self.progress.fastest_game_gps);
                let font = if b.id == BTN_TOGGLE_SIDEBAR { self.font_bold } else { self.font_small };
                draw_button(mem_dc, b, active, font);
            }
            let fb = map_btns[1];
            let first_row_right = map_btns
                .iter()
                .filter(|b| !(b.id == BTN_GITHUB_STAR && self.progress.hide_star) && b.y == fb.y)
                .map(|b| b.x + b.w)
                .max()
                .unwrap_or(mx);
            let all_btns_bottom = map_btns
                .iter()
                .filter(|b| !(b.id == BTN_GITHUB_STAR && self.progress.hide_star))
                .map(|b| b.y + b.h)
                .max()
                .unwrap_or(self.scaled(8));
            let top_badge_w = if self.progress.custom_pins.len() >= 2 {
                self.scaled(204)
            } else {
                self.scaled(180)
            }
            .min((mw - self.scaled(16)).max(120));
            let top_badge_x = mx + mw - top_badge_w - self.scaled(8);
            let mut badge_y = if top_badge_x < first_row_right + self.scaled(8) {
                all_btns_bottom + self.scaled(8)
            } else {
                self.scaled(8)
            };
            if self.progress.custom_pins.len() >= 2 {
                let rw = self.scaled(204).min((mw - self.scaled(16)).max(120));
                let ry = badge_y;
                let rh = self.scaled(28);
                let rx = mx + mw - rw - self.scaled(8);
                fill_rect_rgb(mem_dc, rx, ry, rx + rw, ry + rh, COL_PANEL);
                frame_rect_rgb(mem_dc, rx, ry, rx + rw, ry + rh, COL_BORDER);
                SelectObject(mem_dc, self.font_small);
                SetTextColor(mem_dc, rgb_to_colorref(COL_TEXT));
                let route_txt = format!(
                    "Route {} · {} pins (X clears)",
                    format_distance(route_distance_m(&self.route_points())),
                    self.progress.custom_pins.len()
                );
                draw_text_line(mem_dc, &route_txt, rx + self.scaled(6), ry, rx + rw - self.scaled(6), ry + rh, DT_CENTER);
                badge_y = ry + rh + self.scaled(6);
            }
            if let Some(len_m) = active_route_len {
                let rw = self.scaled(180).min((mw - self.scaled(16)).max(120));
                let ry = badge_y;
                let rh = self.scaled(28);
                let rx = mx + mw - rw - self.scaled(8);
                fill_rect_rgb(mem_dc, rx, ry, rx + rw, ry + rh, COL_PANEL);
                frame_rect_rgb(mem_dc, rx, ry, rx + rw, ry + rh, 0x2EE6C8);
                SelectObject(mem_dc, self.font_small);
                SetTextColor(mem_dc, rgb_to_colorref(COL_TEXT));
                let txt = format!("Fastest route · {}", format_distance(len_m));
                draw_text_line(mem_dc, &txt, rx + self.scaled(6), ry, rx + rw - self.scaled(6), ry + rh, DT_CENTER);
            }
            if let Some(step) = self.tip_step {
                let pad = self.scaled(10);
                let arrow_h = self.scaled(7).max(5);
                let anchor = match step {
                    TIP_FASTEST_GPS => map_btns[6],
                    TIP_STAR | TIP_STAR_REMINDER | TIP_STAR_THANKS | TIP_STAR_THANKS_2ND => map_btns[7],
                    _ => fb,
                };
                let max_tw = (mw - self.scaled(16)).max(self.scaled(180));
                let tw = self.scaled(330).min(max_tw);
                let tx = anchor.x.min(mx + mw - tw - self.scaled(8)).max(mx + self.scaled(8));
                let ty = anchor.y + anchor.h + arrow_h + self.scaled(3);
                let inner_w = (tw - pad * 2).max(self.scaled(120));
                let (title, body) = tip_content(step);
                SelectObject(mem_dc, self.font_bold);
                let title_h = measure_wrapped_height(mem_dc, title, inner_w).max(self.scaled(18));
                SelectObject(mem_dc, self.font_small);
                let body_h = measure_wrapped_height(mem_dc, body, inner_w).max(self.scaled(28));
                let gap = self.scaled(4);
                let th = pad + title_h + gap + body_h + pad;
                let is_star_tip = matches!(
                    step,
                    TIP_STAR | TIP_STAR_REMINDER | TIP_STAR_THANKS | TIP_STAR_THANKS_2ND
                );
                let border = if is_star_tip { COL_GITHUB_STAR_FILLED } else { COL_BTN_ACTIVE };
                self.tip_rect = Some((tx, ty, tx + tw, ty + th));
                fill_rect_rgb(mem_dc, tx, ty, tx + tw, ty + th, 0x111622);
                frame_rect_rgb(mem_dc, tx, ty, tx + tw, ty + th, border);
                if step != TIP_WAYPOINT {
                    let tip_x = (anchor.x + anchor.w / 2).clamp(tx + pad + arrow_h, tx + tw - pad - arrow_h);
                    draw_up_pointer(mem_dc, tip_x, ty, arrow_h, 0x111622, border);
                }
                SelectObject(mem_dc, self.font_bold);
                SetTextColor(
                    mem_dc,
                    rgb_to_colorref(if is_star_tip { COL_GITHUB_STAR_FILLED } else { COL_TEXT }),
                );
                draw_text_wrapped(mem_dc, title, tx + pad, ty + pad, tx + tw - pad, ty + pad + title_h);
                SelectObject(mem_dc, self.font_small);
                SetTextColor(mem_dc, rgb_to_colorref(COL_MUTED));
                draw_text_wrapped(
                    mem_dc,
                    body,
                    tx + pad,
                    ty + pad + title_h + gap,
                    tx + tw - pad,
                    ty + th - pad,
                );
            } else {
                self.tip_rect = None;
            }

            // 2b. Consent cards (install, update, Wish List, bulk confirm) share one layout with clicks.
            for card in self.prompt_layout_for_dc(mem_dc) {
                draw_prompt_card(mem_dc, self.font_bold, self.font_small, &card);
                for button in &card.buttons {
                    let rect = BtnRect {
                        id: 0,
                        x: button.rect.x,
                        y: button.rect.y,
                        w: button.rect.w,
                        h: button.rect.h,
                        label: button.label,
                    };
                    draw_button(mem_dc, rect, button.primary, self.font_small);
                }
            }
            // 3. Hover tooltip card over map
            if let Some(mi) = self.hovered_marker.filter(|&mi| self.marker_visible(mi)) {
                self.draw_tooltip(mem_dc, mi, mx, my, mw, mh, false);
            }
            if let Some(mi) = self
                .aimed_marker
                .filter(|&mi| Some(mi) != self.hovered_marker && self.marker_visible(mi))
            {
                self.draw_tooltip(mem_dc, mi, mx, my, mw, mh, true);
            }

            // 4. Sidebar panel
            if self.sidebar_open {
                self.draw_sidebar(mem_dc);
            }

            // 5. Bottom status bar
            self.draw_status_bar(mem_dc);

            BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_font);
            if owned {
                SelectObject(mem_dc, old_bmp);
                DeleteObject(unique_bmp);
                DeleteDC(mem_dc);
            }
        }
    }

    unsafe fn draw_sidebar(&mut self, hdc: HDC) {
        let sw = self.sidebar_w();
        let sh = (self.win_h - self.status_height()).max(1);
        let t = self.top_layout();
        fill_rect_rgb(hdc, 0, 0, sw, sh, COL_PANEL);
        fill_rect_rgb(hdc, sw - 1, 0, sw, sh, COL_BORDER);

        // Title + compact Randy's Wish List toggle in the empty right half of the header
        let wl_btn_w = self.scaled(84).max(74).min((sw / 3).max(60));
        let wl_btn = BtnRect {
            id: 0,
            x: sw - 10 - wl_btn_w,
            y: t.title_y,
            w: wl_btn_w,
            h: t.title_h.max(18),
            label: if self.progress.wishlist_radar_enabled {
                "Wish List: On"
            } else {
                "Wish List: Off"
            },
        };
        SelectObject(hdc, self.font_bold);
        SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
        draw_text_line(
            hdc,
            "GTA VI Collectible Tracker",
            10,
            t.title_y,
            (wl_btn.x - 6).max(16),
            t.title_y + t.title_h,
            DT_LEFT | DT_END_ELLIPSIS,
        );
        draw_button(hdc, wl_btn, self.progress.wishlist_radar_enabled, self.font_small);
        self.wishlist_toggle_btn = Some(wl_btn);

        if let Some(cb) = self.search_clear_rect() {
            draw_button(hdc, cb, false, self.font_bold);
        }

        // Action buttons
        for b in self.sidebar_buttons() {
            let active = (b.id == BTN_HIDE_FOUND && self.progress.hide_collected)
                || (b.id == BTN_DAY_NIGHT && self.progress.night_mode)
                || (b.id == BTN_REFRESH && (self.is_offline() || self.precache_running()));
            draw_button(hdc, b, active, self.font_small);
        }

        // Font-size slider label (the trackbar child window sits to its right)
        SelectObject(hdc, self.font_small);
        SetTextColor(hdc, rgb_to_colorref(COL_MUTED));
        let (slider_x, _, _, _) = self.slider_rect();
        draw_text_line(
            hdc,
            &format!("Text {:.0}%", self.progress.text_scale * 100.0),
            10,
            t.slider_y,
            slider_x - 4,
            t.slider_y + t.slider_h,
            DT_LEFT,
        );

        // Collectible progress bar
        let (found, total) = self.collectible_counts();
        let pct = if total > 0 { (found * 100) / total } else { 0 };
        fill_rect_rgb(hdc, 10, t.progress_y, sw - 10, t.progress_y + t.progress_h, COL_BG);
        if total > 0 {
            let fill_w = (((sw - 20) as f64) * (found as f64 / total as f64)).round() as i32;
            if fill_w > 0 {
                fill_rect_rgb(hdc, 10, t.progress_y, 10 + fill_w, t.progress_y + t.progress_h, 0x1D6F42);
            }
        }
        SelectObject(hdc, self.font_small);
        SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
        let prog_txt = match self.save_summary {
            Some(s) if s.completion_pct > 0.0 => format!(
                "Collectibles: {found} / {total} ({pct}%) · Save {:.1}%",
                s.completion_pct
            ),
            _ => format!("Collectibles: {found} / {total} ({pct}%)"),
        };
        draw_text_line(hdc, &prog_txt, 14, t.progress_y, sw - 14, t.progress_y + t.progress_h, DT_CENTER);

        // Live telemetry + current save strip
        fill_rect_rgb(hdc, 10, t.live_y, sw - 10, t.live_y + t.live_h, COL_BG);
        frame_rect_rgb(hdc, 10, t.live_y, sw - 10, t.live_y + t.live_h, COL_BORDER);
        let (dot_col, live_txt) = if let Some(ref p) = self.live.player {
            let save_part = self.live.save.as_ref().map(|s| {
                let pct = if s.completion_pct > 0.0 {
                    format!(" · {:.1}%", s.completion_pct)
                } else {
                    String::new()
                };
                if let Some(ch) = s.chapter_hint {
                    format!("{pct} · Ch.{ch} {}", s.mission)
                } else {
                    format!("{pct} · {}", s.mission)
                }
            }).unwrap_or_default();
            (COL_GREEN, format!("LIVE ({:.0}, {:.0}){save_part}", p.x, p.y))
        } else if self.live.game_running {
            let save_part = self.live.save.as_ref().map(|s| format!(" · {}", s.mission)).unwrap_or_default();
            (COL_AMBER, format!("Game running (menu){save_part}"))
        } else if let Some(ref s) = self.live.save {
            let ch = s.chapter_hint.map(|c| format!("Ch.{c} ")).unwrap_or_default();
            let pct = if s.completion_pct > 0.0 {
                format!(" ({:.1}%)", s.completion_pct)
            } else {
                format!(" ({})", s.slot)
            };
            (COL_MUTED, format!("Save: {ch}{}{pct}", s.mission))
        } else if self.live.access_denied {
            (COL_AMBER, "Live: run map as Admin (game elevated)".into())
        } else {
            let wait_for = self
                .live
                .watch_exe()
                .unwrap_or("vodka.exe / vodka-continued.exe / larp.exe / tequila.exe / darner.exe");
            (COL_MUTED, format!("Live: waiting for {wait_for}"))
        };
        let dot_d = self.scaled(8).max(6);
        let dot_y = t.live_y + (t.live_h - dot_d) / 2;
        fill_rect_rgb(hdc, 16, dot_y, 16 + dot_d, dot_y + dot_d, dot_col);
        SelectObject(hdc, self.font_small);
        SetTextColor(hdc, rgb_to_colorref(if self.live.player.is_some() { COL_TEXT } else { COL_MUTED }));
        draw_text_line(hdc, &live_txt, 22 + dot_d, t.live_y, sw - 14, t.live_y + t.live_h, DT_LEFT | DT_END_ELLIPSIS);

        // Scrollable category/search list (guard against inverted rect when short)
        let list_top = self.list_top();
        let row_h = self.row_height();
        let rows_h = sh - list_top;
        if rows_h <= 0 || sw <= 1 {
            return;
        }
        let dist_bucket = if self.search_text.trim().is_empty() {
            None
        } else {
            self.live
                .player
                .as_ref()
                .map(|p| ((p.x / 25.0).round() as i32, (p.y / 25.0).round() as i32))
        };
        let key = RowsCacheKey {
            sw,
            top: list_top,
            rows_h,
            scroll: self.list_scroll,
            hovered_row: self.hovered_row,
            search_cursor: self.search_cursor,
            rows_rev: self.rows_rev,
            enabled_hash: enabled_cats_hash(&self.enabled_cats),
            text_bits: self.progress.text_scale.to_bits(),
            dpi_bits: self.dpi_scale.to_bits(),
            dist_bucket,
        };
        if self.rows_cache.as_ref().is_none_or(|c| c.key != key) {
            self.rows_cache = SidebarRowsCache::new(hdc, sw, rows_h, key);
            let cdc = self.rows_cache.as_ref().map_or(ptr::null_mut(), |c| c.dc);
            if !cdc.is_null() {
                // Fonts selected into this cached DC must be unselected before the
                // cache is replaced or the app swaps fonts; otherwise the old fonts
                // stay selected in a DC and DeleteObject cannot free them.
                let old_font = SelectObject(cdc, self.font_small);
                fill_rect_rgb(cdc, 0, 0, sw, rows_h, COL_PANEL);
                // Transparent glyph backgrounds, matching the backbuffer DC's text mode.
                SetBkMode(cdc, TRANSPARENT as i32);
                let searching = !self.search_text.trim().is_empty();
                if self.list_rows.is_empty() && searching {
                    let y0 = self.scaled(18);
                    SelectObject(cdc, self.font_regular);
                    SetTextColor(cdc, rgb_to_colorref(COL_MUTED));
                    let msg = format!("No matches for \"{}\"", self.search_text.trim());
                    draw_text_line(cdc, &msg, 12, y0, sw - 12, y0 + row_h, DT_CENTER | DT_END_ELLIPSIS);
                    SelectObject(cdc, self.font_small);
                    let (sub_col, sub_msg) = if self.search_hidden_found > 0 {
                        (
                            COL_AMBER,
                            format!("{} found hidden · press H to show", self.search_hidden_found),
                        )
                    } else {
                        (COL_MUTED, "Try a shorter word, area, or $ for cash".to_string())
                    };
                    SetTextColor(cdc, rgb_to_colorref(sub_col));
                    draw_text_line(
                        cdc,
                        &sub_msg,
                        12,
                        y0 + row_h + 2,
                        sw - 12,
                        y0 + row_h * 2 + 2,
                        DT_CENTER | DT_END_ELLIPSIS,
                    );
                }
                let first_row = (self.list_scroll / row_h).max(0) as usize;
                let visible_rows = (rows_h / row_h + 2).max(1) as usize;
                let last_row = (first_row + visible_rows).min(self.list_rows.len());

                for idx in first_row..last_row {
                    let ry = idx as i32 * row_h - self.list_scroll;
                    let is_cursor = searching && self.search_cursor == Some(idx);
                    let is_section = matches!(self.list_rows[idx], ListRow::Section(_));
                    let highlighted = !is_section && (self.hovered_row == Some(idx) || is_cursor);
                    if highlighted {
                        fill_rect_rgb(cdc, 2, ry, sw - 3, ry + row_h, COL_ROW_HOVER);
                    }
                    if is_cursor && !is_section {
                        fill_rect_rgb(cdc, 2, ry + 2, 5, ry + row_h - 2, COL_BTN_ACTIVE);
                    }
                    let row_bg = if highlighted { COL_ROW_HOVER } else { COL_PANEL };
                    match &self.list_rows[idx] {
                        ListRow::Section(title) => {
                            SelectObject(cdc, self.font_small);
                            SetTextColor(cdc, rgb_to_colorref(COL_MUTED));
                            draw_text_line(
                                cdc,
                                title,
                                10,
                                ry,
                                sw - 10,
                                ry + row_h - 1,
                                DT_LEFT | DT_END_ELLIPSIS,
                            );
                            fill_rect_rgb(cdc, 10, ry + row_h - 1, sw - 10, ry + row_h, COL_BORDER);
                        }
                        ListRow::Category(ci) => {
                            let ci = *ci;
                            let c = &self.data.categories[ci];
                            let enabled = self.enabled_cats.contains(&c.key);
                            let c_found = self.cat_found_counts.get(ci).copied().unwrap_or(0);
                            let c_total = c.marker_indices.len();

                            // Checkbox
                            let bx = 10;
                            let cb = self.scaled(14).max(10);
                            let by = ry + (row_h - cb) / 2;
                            fill_rect_rgb(cdc, bx, by, bx + cb, by + cb, if enabled { COL_BTN_ACTIVE } else { COL_BG });
                            frame_rect_rgb(cdc, bx, by, bx + cb, by + cb, COL_BORDER);
                            if enabled {
                                SelectObject(cdc, self.font_small);
                                SetTextColor(cdc, rgb_to_colorref(COL_TEXT));
                                draw_text_line(cdc, "✓", bx, by, bx + cb, by + cb, DT_CENTER);
                            }

                            let icon_sz = self.scaled(16);
                            let icon_x = bx + cb + self.scaled(3);
                            blit_icon(cdc, icon_x, ry + (row_h - icon_sz) / 2, icons::icon_row(&c.key), row_bg, icon_sz);

                            // Category name + optional $ / lock tag before count
                            let is_ch_locked = c.unlock_note.starts_with("Locked");
                            let badge_space = self.scaled(if c.pays_money && is_ch_locked {
                                30
                            } else if c.pays_money || is_ch_locked {
                                16
                            } else {
                                0
                            });
                            let count_w = self.scaled(54).max(54);
                            let name_right = sw - 10 - count_w - badge_space;
                            SelectObject(cdc, if c.collectible { self.font_bold } else { self.font_regular });
                            SetTextColor(cdc, rgb_to_colorref(if enabled { COL_TEXT } else { COL_MUTED }));
                            draw_text_line(cdc, &c.name, icon_x + icon_sz + self.scaled(3), ry, name_right, ry + row_h, DT_LEFT | DT_END_ELLIPSIS);

                            let mut bx_tag = name_right + 2;
                            SelectObject(cdc, self.font_small);
                            if c.pays_money {
                                SetTextColor(cdc, rgb_to_colorref(COL_GREEN));
                                draw_text_line(cdc, "$", bx_tag, ry, bx_tag + self.scaled(12), ry + row_h, DT_CENTER);
                                bx_tag += self.scaled(14);
                            }
                            if is_ch_locked {
                                SetTextColor(cdc, rgb_to_colorref(COL_AMBER));
                                draw_text_line(cdc, "!", bx_tag, ry, bx_tag + self.scaled(12), ry + row_h, DT_CENTER);
                            }

                            // Count right-aligned
                            let cnt_col = if c_total > 0 && c_found == c_total { COL_GREEN } else { COL_MUTED };
                            SetTextColor(cdc, rgb_to_colorref(cnt_col));
                            let cnt = format!("{c_found}/{c_total}");
                            draw_text_line(cdc, &cnt, sw - 10 - count_w, ry, sw - 10, ry + row_h, DT_RIGHT);
                        }
                        ListRow::Marker(hit) => {
                            let m = &self.data.markers[hit.idx];
                            let cat = &self.data.categories[m.cat_idx];
                            let found = self.progress.found.contains(&m.key);
                            let icon_sz = self.scaled(16);
                            let ix = self.scaled(9);
                            blit_icon(cdc, ix, ry + (row_h - icon_sz) / 2, icons::icon_row(&cat.key), row_bg, icon_sz);
                            SelectObject(cdc, self.font_small);
                            let dist_str = self.live.player.as_ref().map(|p| {
                                format_distance(distance_m((p.x, p.y), (m.game_x, m.game_y)))
                            });
                            let dist_w = if dist_str.is_some() { self.scaled(48).max(44) } else { 0 };
                            let text_x = ix + icon_sz + self.scaled(3);
                            let text_right = sw - 10 - dist_w;
                            let suffix = if !hit.hint.is_empty() {
                                format!(" · {}", hit.hint)
                            } else {
                                format!(" ({})", cat.name)
                            };
                            let name_w = measure_line_width(cdc, &m.name);
                            let name_right = (text_x + name_w).min(text_right);
                            SetTextColor(cdc, rgb_to_colorref(if found { COL_GREEN } else { COL_TEXT }));
                            draw_text_line(
                                cdc,
                                &m.name,
                                text_x,
                                ry,
                                name_right,
                                ry + row_h,
                                DT_LEFT | DT_END_ELLIPSIS,
                            );
                            if name_right + self.scaled(12) < text_right {
                                SetTextColor(cdc, rgb_to_colorref(COL_MUTED));
                                draw_text_line(
                                    cdc,
                                    &suffix,
                                    name_right,
                                    ry,
                                    text_right,
                                    ry + row_h,
                                    DT_LEFT | DT_END_ELLIPSIS,
                                );
                            }
                            if let Some(ds) = dist_str {
                                SetTextColor(cdc, rgb_to_colorref(COL_MUTED));
                                draw_text_line(cdc, &ds, sw - 10 - dist_w, ry, sw - 10, ry + row_h, DT_RIGHT);
                            }
                        }
                    }
                }
                SelectObject(cdc, old_font);
            }
        }
        if let Some(cdc) = self.rows_cache.as_ref().map(|c| c.dc) {
            BitBlt(hdc, 0, list_top, sw, rows_h, cdc, 0, 0, SRCCOPY);
        }
    }

    unsafe fn draw_tooltip(&self, hdc: HDC, mi: usize, mx: i32, my: i32, mw: i32, mh: i32, bottom_right: bool) {
        let Some(m) = self.data.markers.get(mi) else { return };
        let cat = &self.data.categories[m.cat_idx];
        let found = self.progress.found.contains(&m.key);
        let (status_text, done_label, status_col) = marker_status(cat, found);

        let pad = 10;
        let card_w = self.scaled(370).min((mw - 16).max(240));
        let inner_w = (card_w - pad * 2).max(120);
        SelectObject(hdc, self.font_small);
        let status_w = measure_line_width(hdc, status_text).max(self.scaled(50));
        let title_w = (inner_w - status_w - 6).max(100);

        let dist_part = self.live.player.as_ref().map(|p| {
            format!(
                " · {} away",
                format_distance(distance_m((p.x, p.y), (m.game_x, m.game_y)))
            )
        }).unwrap_or_default();
        let sub = if m.area.is_empty() {
            format!("{}  ({:.0}, {:.0}){dist_part}", cat.name, m.game_x, m.game_y)
        } else {
            format!("{} · {}  ({:.0}, {:.0}){dist_part}", cat.name, m.area, m.game_x, m.game_y)
        };
        let reward_txt: &str = if !cat.reward.is_empty() {
            cat.reward
        } else if m.pays_money {
            "$ Cash / drugs mentioned in description"
        } else {
            ""
        };
        let mut note_parts: Vec<&str> = Vec::new();
        let mode_note = m.spawn_mode.note();
        if !mode_note.is_empty() {
            note_parts.push(mode_note);
        }
        if m.rng_warning {
            note_parts.push("RNG loot container — card drop not guaranteed");
        }
        if !cat.unlock_note.is_empty() {
            note_parts.push(cat.unlock_note);
        }
        let unlock_txt = if note_parts.is_empty() {
            String::new()
        } else {
            format!("Note: {}", note_parts.join(" · "))
        };

        let shot_img = if !m.screenshot.is_empty() {
            self.screenshots.get_or_request(&m.screenshot)
        } else {
            None
        };
        let shot_failed = !m.screenshot.is_empty() && self.screenshots.is_failed(&m.screenshot);
        let shot_note = tooltip_screenshot_note(shot_img.is_some(), !m.screenshot.is_empty(), shot_failed);
        let shot_h = if let Some(ref img) = shot_img {
            ((inner_w as f64) * (img.height as f64 / img.width.max(1) as f64))
                .round()
                .clamp(80.0, 196.0) as i32
        } else if !shot_note.is_empty() {
            self.scaled(18)
        } else {
            0
        };

        SelectObject(hdc, self.font_bold);
        let title_h = measure_wrapped_height(hdc, &m.name, title_w).max(18);
        SelectObject(hdc, self.font_small);
        let sub_h = measure_wrapped_height(hdc, &sub, inner_w).max(16);
        let reward_h = if reward_txt.is_empty() {
            0
        } else {
            measure_wrapped_height(hdc, reward_txt, inner_w).max(16)
        };
        let unlock_h = if unlock_txt.is_empty() {
            0
        } else {
            measure_wrapped_height(hdc, &unlock_txt, inner_w).max(16)
        };
        let desc_h = if m.desc.is_empty() {
            0
        } else {
            measure_wrapped_height(hdc, &m.desc, inner_w).max(16)
        };

        let mut card_h = 8 + title_h + 4 + sub_h + 6;
        if reward_h > 0 {
            card_h += reward_h + 4;
        }
        if unlock_h > 0 {
            card_h += unlock_h + 4;
        }
        if desc_h > 0 {
            card_h += desc_h + 6;
        }
        if shot_h > 0 {
            card_h += shot_h + 6;
        }
        card_h += self.scaled(18) + 8; // click hint + bottom padding

        let mut tx = self.mouse_x + 16;
        let mut ty = self.mouse_y + 16;
        if bottom_right {
            tx = mx + mw - card_w - 8;
            ty = (my + mh - card_h - 8).max(my + 44);
        } else {
            if tx + card_w > mx + mw - 8 {
                tx = (self.mouse_x - card_w - 14).max(mx + 8);
            }
            if ty + card_h > my + mh - 8 {
                ty = (self.mouse_y - card_h - 14).max(my + 8);
            }
        }

        fill_rect_rgb(hdc, tx, ty, tx + card_w, ty + card_h, 0x111622);
        frame_rect_rgb(hdc, tx, ty, tx + card_w, ty + card_h, if found { COL_GREEN } else { cat.color_rgb });

        let mut y = ty + 8;
        SelectObject(hdc, self.font_bold);
        SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
        draw_text_wrapped(hdc, &m.name, tx + pad, y, tx + pad + title_w, y + title_h);

        SelectObject(hdc, self.font_small);
        SetTextColor(hdc, rgb_to_colorref(status_col));
        draw_text_line(
            hdc,
            status_text,
            tx + card_w - pad - status_w,
            y,
            tx + card_w - pad,
            y + title_h,
            DT_RIGHT,
        );
        y += title_h + 4;

        SetTextColor(hdc, rgb_to_colorref(cat.color_rgb));
        draw_text_wrapped(hdc, &sub, tx + pad, y, tx + card_w - pad, y + sub_h);
        y += sub_h + 6;

        if reward_h > 0 {
            SetTextColor(hdc, rgb_to_colorref(if m.pays_money { COL_GREEN } else { COL_MUTED }));
            draw_text_wrapped(hdc, reward_txt, tx + pad, y, tx + card_w - pad, y + reward_h);
            y += reward_h + 4;
        }

        if unlock_h > 0 {
            SetTextColor(hdc, rgb_to_colorref(COL_AMBER));
            draw_text_wrapped(hdc, &unlock_txt, tx + pad, y, tx + card_w - pad, y + unlock_h);
            y += unlock_h + 4;
        }

        if desc_h > 0 {
            SetTextColor(hdc, rgb_to_colorref(0xCBD5E1));
            draw_text_wrapped(hdc, &m.desc, tx + pad, y, tx + card_w - pad, y + desc_h);
            y += desc_h + 6;
        }

        if let Some(ref img) = shot_img {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: img.width as i32,
                    biHeight: -(img.height as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }],
            };
            let prev_mode = SetStretchBltMode(hdc, HALFTONE as i32);
            StretchDIBits(
                hdc,
                tx + pad,
                y,
                inner_w,
                shot_h,
                0,
                0,
                img.width as i32,
                img.height as i32,
                img.pixels.as_ptr().cast(),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            SetStretchBltMode(hdc, prev_mode);
            frame_rect_rgb(hdc, tx + pad, y, tx + pad + inner_w, y + shot_h, COL_BORDER);
            y += shot_h + 6;
        } else if !shot_note.is_empty() {
            SetTextColor(hdc, rgb_to_colorref(COL_MUTED));
            draw_text_line(hdc, shot_note, tx + pad, y, tx + card_w - pad, y + self.scaled(18), DT_LEFT);
            y += self.scaled(18) + 6;
        }

        SetTextColor(hdc, rgb_to_colorref(COL_MUTED));
        let hint = if bottom_right {
            "Ahead of you · A turns auto-open off".to_string()
        } else if self.hovered_stack > 1 {
            format!("{} stacked pins · Right-click to pick", self.hovered_stack)
        } else if found {
            "Left-click to unmark".to_string()
        } else {
            format!("Left-click to mark {}", done_label.trim_matches(['[', ']']).to_ascii_lowercase())
        };
        draw_text_line(
            hdc,
            &hint,
            tx + pad,
            y,
            tx + card_w - pad,
            y + self.scaled(18),
            DT_LEFT,
        );
    }

    unsafe fn draw_status_bar(&self, hdc: HDC) {
        let y0 = self.win_h - self.status_height();
        fill_rect_rgb(hdc, 0, y0, self.win_w, self.win_h, 0x0E121A);
        fill_rect_rgb(hdc, 0, y0, self.win_w, y0 + 1, COL_BORDER);

        SelectObject(hdc, self.font_small);
        SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
        let left_msg = if let Some(ri) = self.hovered_row {
            match self.list_rows.get(ri) {
                Some(ListRow::Category(ci)) => {
                    let c = &self.data.categories[*ci];
                    let mut parts = vec![c.name.clone()];
                    if !c.reward.is_empty() {
                        parts.push(c.reward.to_string());
                    }
                    if !c.unlock_note.is_empty() {
                        parts.push(c.unlock_note.to_string());
                    }
                    parts.join("  |  ")
                }
                Some(ListRow::Marker(hit)) => {
                    let m = &self.data.markers[hit.idx];
                    let c = &self.data.categories[m.cat_idx];
                    if hit.hint.is_empty() {
                        format!("{} — {} ({:.0}, {:.0})", m.name, c.name, m.game_x, m.game_y)
                    } else {
                        format!(
                            "{} — {} ({:.0}, {:.0}) · {}",
                            m.name, c.name, m.game_x, m.game_y, hit.hint
                        )
                    }
                }
                Some(ListRow::Section(_)) | None => self.loading_msg.clone(),
            }
        } else if let Some(mi) = self.selected_marker.filter(|&mi| self.marker_visible(mi)) {
            let m = &self.data.markers[mi];
            let c = &self.data.categories[m.cat_idx];
            let st = if self.progress.found.contains(&m.key) { "FOUND" } else { "NOT FOUND" };
            let mode = m.spawn_mode.short_tag();
            if mode.is_empty() {
                format!("[{st}] {} — {} ({:.0}, {:.0})", m.name, c.name, m.game_x, m.game_y)
            } else {
                format!("[{st}] [{mode}] {} — {} ({:.0}, {:.0})", m.name, c.name, m.game_x, m.game_y)
            }
        } else {
            self.loading_msg.clone()
        };
        let left_right = status_left_rect_right(self.win_w, measure_line_width(hdc, &left_msg));
        draw_text_line(hdc, &left_msg, 10, y0, left_right, self.win_h, DT_LEFT | DT_END_ELLIPSIS);

        let right_left = left_right + 6;
        if self.win_w - 10 - right_left >= 80 {
            SetTextColor(hdc, rgb_to_colorref(COL_MUTED));
            let right_msg = format!(
                "Zoom {:.1} | $ = Cash | Click: Toggle | Shift+RClick: Pin | Dbl-click: Waypoint | Del: Clear WP | N: Nearest | Tab: Panel",
                self.cam.zoom
            );
            draw_text_line(hdc, &right_msg, right_left, y0, self.win_w - 10, self.win_h, DT_RIGHT | DT_END_ELLIPSIS);
        }
    }
}

/// Keep the usual half-width split for short messages; let long status/warning
/// text borrow space from the hotkey hint so it is not ellipsized at large text sizes.
fn status_left_rect_right(win_w: i32, left_need: i32) -> i32 {
    let left_pad = 10;
    let max_right = (win_w - 10).max(left_pad + 1);
    let default_right = (win_w / 2 + 120).clamp(left_pad + 1, max_right);
    (left_pad + left_need + 8).clamp(default_right, max_right)
}

fn hit_rect(r: BtnRect, x: i32, y: i32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

/// Clamp a popup rectangle into the work area of its nearest valid monitor
fn wishlist_window_ex_style(over_game: bool) -> u32 {
    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | if over_game { WS_EX_TOPMOST } else { 0 }
}

fn wishlist_window_should_hide(cars_empty: bool, main_hidden: bool, over_game: bool) -> bool {
    cars_empty || (!over_game && main_hidden)
}

/// (handles secondary/missing monitors without forcing everything onto primary).
fn clamp_wishlist_pos(x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    unsafe {
        let rc = RECT {
            left: x,
            top: y,
            right: x.saturating_add(w),
            bottom: y.saturating_add(h),
        };
        let mon = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        let (left, top, right, bottom) = if !mon.is_null() && GetMonitorInfoW(mon, &mut mi) != 0 {
            (mi.rcWork.left, mi.rcWork.top, mi.rcWork.right, mi.rcWork.bottom)
        } else {
            let sw = GetSystemMetrics(SM_CXSCREEN).max(1);
            let sh = GetSystemMetrics(SM_CYSCREEN).max(1);
            (0, 0, sw, sh)
        };
        let nx = x.clamp(left, (right - w).max(left));
        let ny = y.clamp(top, (bottom - h).max(top));
        (nx, ny)
    }
}

unsafe fn fill_rect_rgb(hdc: HDC, l: i32, t: i32, r: i32, b: i32, rgb: u32) {
    let brush = GetStockObject(DC_BRUSH) as HBRUSH;
    SetDCBrushColor(hdc, rgb_to_colorref(rgb));
    let rc = RECT { left: l, top: t, right: r, bottom: b };
    FillRect(hdc, &rc, brush);
}

/// Draw a category icon with its top-left at (x, y), pre-blended over the solid `bg`.
unsafe fn blit_icon(hdc: HDC, x: i32, y: i32, row: usize, bg: u32, size: i32) {
    let mut px = [bg; 16 * 16];
    icons::blit(&mut px, 16, 16, row, 0, 8, 8);
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 16,
            biHeight: -16, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }],
    };
    StretchDIBits(hdc, x, y, size, size, 0, 0, 16, 16, px.as_ptr().cast(), &bmi, DIB_RGB_COLORS, SRCCOPY);
}

unsafe fn frame_rect_rgb(hdc: HDC, l: i32, t: i32, r: i32, b: i32, rgb: u32) {
    let brush = GetStockObject(DC_BRUSH) as HBRUSH;
    SetDCBrushColor(hdc, rgb_to_colorref(rgb));
    let rc = RECT { left: l, top: t, right: r, bottom: b };
    FrameRect(hdc, &rc, brush);
}

unsafe fn draw_button(hdc: HDC, b: BtnRect, active: bool, font: HFONT) {
    fill_rect_rgb(hdc, b.x, b.y, b.x + b.w, b.y + b.h, if active { COL_BTN_ACTIVE } else { COL_BTN });
    frame_rect_rgb(hdc, b.x, b.y, b.x + b.w, b.y + b.h, COL_BORDER);
    SelectObject(hdc, font);
    SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
    draw_text_line(hdc, b.label, b.x, b.y, b.x + b.w, b.y + b.h, DT_CENTER);
}

/// Draw the GitHub star toolbar button: muted `#8b949e` outline when unstarred,
/// filled Primer Dark `#eac54f` yellow when starred.
unsafe fn draw_star_button(hdc: HDC, b: BtnRect, starred: bool) {
    fill_rect_rgb(hdc, b.x, b.y, b.x + b.w, b.y + b.h, COL_BTN);
    frame_rect_rgb(
        hdc,
        b.x,
        b.y,
        b.x + b.w,
        b.y + b.h,
        if starred { COL_GITHUB_STAR_FILLED } else { COL_BORDER },
    );
    let cx = b.x as f64 + b.w as f64 * 0.5;
    let cy = b.y as f64 + b.h as f64 * 0.52;
    let outer_r = (b.w.min(b.h) as f64 * 0.34).max(5.0);
    let inner_r = outer_r * 0.44;
    let mut pts = [POINT { x: 0, y: 0 }; 10];
    for (i, pt) in pts.iter_mut().enumerate() {
        let angle = -std::f64::consts::FRAC_PI_2 + (i as f64) * (std::f64::consts::PI / 5.0);
        let r = if i % 2 == 0 { outer_r } else { inner_r };
        pt.x = (cx + r * angle.cos()).round() as i32;
        pt.y = (cy + r * angle.sin()).round() as i32;
    }
    let color = rgb_to_colorref(if starred {
        COL_GITHUB_STAR_FILLED
    } else {
        COL_GITHUB_STAR_OUTLINE
    });
    let pen = CreatePen(PS_SOLID as i32, if starred { 1 } else { 2 }, color);
    let old_pen = SelectObject(hdc, pen as HGDIOBJ);
    if starred {
        let brush = CreateSolidBrush(color);
        let old_brush = SelectObject(hdc, brush as HGDIOBJ);
        Polygon(hdc, pts.as_ptr(), pts.len() as i32);
        SelectObject(hdc, old_brush);
        DeleteObject(brush as HGDIOBJ);
    } else {
        let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        Polygon(hdc, pts.as_ptr(), pts.len() as i32);
        SelectObject(hdc, old_brush);
    }
    SelectObject(hdc, old_pen);
    DeleteObject(pen as HGDIOBJ);
}

/// Upward callout triangle anchored on the top border of a tip card at `(tip_x, card_y)`.
unsafe fn draw_up_pointer(hdc: HDC, tip_x: i32, card_y: i32, h: i32, fill_rgb: u32, border_rgb: u32) {
    let fill_pts = [
        POINT { x: tip_x, y: card_y - h },
        POINT { x: tip_x - h, y: card_y + 1 },
        POINT { x: tip_x + h, y: card_y + 1 },
    ];
    let fill_pen = CreatePen(PS_SOLID as i32, 1, rgb_to_colorref(fill_rgb));
    let fill_brush = CreateSolidBrush(rgb_to_colorref(fill_rgb));
    let old_pen = SelectObject(hdc, fill_pen as HGDIOBJ);
    let old_brush = SelectObject(hdc, fill_brush as HGDIOBJ);
    Polygon(hdc, fill_pts.as_ptr(), 3);
    SelectObject(hdc, old_brush);
    DeleteObject(fill_brush as HGDIOBJ);
    SelectObject(hdc, old_pen);
    DeleteObject(fill_pen as HGDIOBJ);

    let border_pen = CreatePen(PS_SOLID as i32, 1, rgb_to_colorref(border_rgb));
    let old_pen = SelectObject(hdc, border_pen as HGDIOBJ);
    let outline = [
        POINT { x: tip_x - h, y: card_y },
        POINT { x: tip_x, y: card_y - h },
        POINT { x: tip_x + h, y: card_y },
    ];
    Polyline(hdc, outline.as_ptr(), 3);
    SelectObject(hdc, old_pen);
    DeleteObject(border_pen as HGDIOBJ);
}

unsafe fn draw_text_line(hdc: HDC, s: &str, l: i32, t: i32, r: i32, b: i32, flags: u32) {
    let mut rc = RECT { left: l, top: t, right: r, bottom: b };
    let w = to_wide(s);
    DrawTextW(hdc, w.as_ptr(), -1, &mut rc, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
}

fn marker_status(cat: &crate::data::Category, found: bool) -> (&'static str, &'static str, u32) {
    let (todo, done, todo_col) = if is_permanent_category(cat) {
        let label = if cat.group == "Places" { "[PLACE]" } else { "[SPOT]" };
        (label, "[VISITED]", COL_MUTED)
    } else {
        match cat.key.as_str() {
            "flamingo" => ("[SMASH]", "[SMASHED]", COL_AMBER),
            "kittylab" => ("[BUST]", "[BUSTED]", COL_AMBER),
            "gang" | "gang-compound" => ("[CLEAR]", "[CLEARED]", COL_AMBER),
            "bank" | "store" | "smash" | "towatm" | "payday" => ("[ROB]", "[ROBBED]", COL_AMBER),
            "safe" | "loot" | "scoop" => ("[LOOT]", "[LOOTED]", COL_AMBER),
            "waink" => ("[SCAN]", "[SCANNED]", COL_AMBER),
            "mural" | "streetart" => ("[PHOTO]", "[SNAPPED]", COL_AMBER),
            "event" => ("[EVENT]", "[SEEN]", COL_MUTED),
            "fishing" | "hunting" => ("[SPOT]", "[VISITED]", COL_MUTED),
            "race" | "drone" => ("[RACE]", "[DONE]", COL_AMBER),
            "easteregg" => ("[FIND]", "[FOUND]", COL_AMBER),
            k if k.starts_with("vehicle-request") => ("[CAR]", "[DELIVERED]", COL_AMBER),
            _ if cat.group == "Activities" => ("[TODO]", "[DONE]", COL_AMBER),
            _ if cat.group == "Other" => ("[SPOT]", "[VISITED]", COL_MUTED),
            _ => ("[FIND]", "[FOUND]", COL_AMBER),
        }
    };
    if found {
        (done, done, COL_GREEN)
    } else {
        (todo, done, todo_col)
    }
}

unsafe fn measure_line_width(hdc: HDC, s: &str) -> i32 {
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let w = to_wide(s);
    DrawTextW(hdc, w.as_ptr(), -1, &mut rc, DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT);
    rc.right - rc.left
}

unsafe fn measure_wrapped_height(hdc: HDC, s: &str, max_w: i32) -> i32 {
    let mut rc = RECT { left: 0, top: 0, right: max_w.max(1), bottom: 0 };
    let w = to_wide(s);
    DrawTextW(hdc, w.as_ptr(), -1, &mut rc, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT);
    rc.bottom - rc.top
}

unsafe fn draw_text_wrapped(hdc: HDC, s: &str, l: i32, t: i32, r: i32, b: i32) {
    let mut rc = RECT { left: l, top: t, right: r, bottom: b };
    let w = to_wide(s);
    DrawTextW(hdc, w.as_ptr(), -1, &mut rc, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX);
}

unsafe fn measure_gdi_wrapped(
    hdc: HDC,
    font_bold: HFONT,
    font_small: HFONT,
    text: &str,
    max_w: i32,
    bold: bool,
) -> i32 {
    if hdc.is_null() {
        return 0;
    }
    let font = if bold { font_bold } else { font_small };
    if font.is_null() {
        return 0;
    }
    let old = SelectObject(hdc, font);
    let h = measure_wrapped_height(hdc, text, max_w);
    SelectObject(hdc, old);
    h
}

unsafe fn draw_prompt_card(hdc: HDC, font_bold: HFONT, font_small: HFONT, card: &PromptCard) {
    let r = card.rect;
    fill_rect_rgb(hdc, r.x, r.y, r.x + r.w, r.y + r.h, 0x111622);
    frame_rect_rgb(hdc, r.x, r.y, r.x + r.w, r.y + r.h, card.style.border_rgb);
    SelectObject(hdc, font_bold);
    SetTextColor(hdc, rgb_to_colorref(card.style.title_rgb));
    draw_text_wrapped(
        hdc,
        &card.title,
        r.x + card.pad,
        r.y + card.pad,
        r.x + r.w - card.pad,
        r.y + card.pad + card.title_h,
    );
    SelectObject(hdc, font_small);
    SetTextColor(hdc, rgb_to_colorref(card.style.body_rgb));
    draw_text_wrapped(
        hdc,
        &card.body,
        r.x + card.pad,
        r.y + card.pad + card.title_h + card.gap,
        r.x + r.w - card.pad,
        r.y + card.pad + card.title_h + card.gap + card.body_h,
    );
}
unsafe fn make_font(height: i32, bold: bool) -> HFONT {
    let face = to_wide("Segoe UI");
    CreateFontW(
        -height,
        0,
        0,
        0,
        if bold { FW_SEMIBOLD as i32 } else { FW_NORMAL as i32 },
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32,
        CLEARTYPE_QUALITY as u32,
        FF_DONTCARE as u32,
        face.as_ptr(),
    )
}

/// Split saved category keys into the visible selection (valid keys plus
/// legacy parent expansion) and parked keys that the current dataset lacks.
/// Parked legacy parents (`weapon`, `other`, `vehicle`, `gang`) expand as soon
/// as their child categories reappear, even after the one-time legacy pass.
fn split_enabled_categories(
    saved: &HashSet<String>,
    parked: &HashSet<String>,
    categories: &[data::Category],
    run_legacy: bool,
) -> (HashSet<String>, HashSet<String>) {
    let expand_legacy =
        run_legacy || parked.iter().any(|k| data::SPLIT_PARENTS.contains(&k.as_str()));
    (
        migrate_enabled_categories(saved, categories, expand_legacy),
        parked_enabled_categories(saved, categories),
    )
}

fn marker_menu_label(name: &str, cat_name: &str, found: bool) -> String {
    format!(
        "{} {} ({})",
        if found { "[x]" } else { "[ ]" },
        name.replace('&', "&&"),
        cat_name.replace('&', "&&")
    )
}

/// Keep the attribution and warnings ahead of the QA counters: the status bar
/// ellipsizes at the end, so anything after the counters can disappear.
fn loaded_status_message(
    total_markers: usize,
    total_cats: usize,
    qa: LoadQa,
    warning: Option<&str>,
    save_warning: Option<&str>,
) -> String {
    let warn_suffix = warning
        .map(|w| format!(" · WARNING: {w}"))
        .unwrap_or_default();
    let save_warn = save_warning
        .map(|w| format!(" · {w}"))
        .unwrap_or_default();
    format!(
        "Loaded {total_markers} pins ({total_cats} categories) · Data: Open GTA 6 Map (CC BY 4.0){warn_suffix}{save_warn} · snap {}/{} · {} dropped, {} merged, {} moved",
        qa.snap_matched,
        qa.snap_eligible,
        qa.cards_dropped,
        qa.cards_merged,
        qa.cards_moved
    )
}

fn loword_i16(v: isize) -> i32 {
    (v as u16 as i16) as i32
}

fn hiword_i16(v: isize) -> i32 {
    (((v >> 16) as u16) as i16) as i32
}

struct PromptState {
    edit_hwnd: HWND,
    done: bool,
    accepted: bool,
}

unsafe extern "system" fn prompt_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PromptState;
    if !ptr.is_null() {
        let st = &mut *ptr;
        match msg {
            WM_COMMAND => {
                let id = (wparam & 0xFFFF) as i32;
                if id == IDOK {
                    st.accepted = true;
                    st.done = true;
                    return 0;
                } else if id == IDCANCEL {
                    st.done = true;
                    return 0;
                }
            }
            WM_CLOSE => {
                st.done = true;
                return 0;
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Tiny native modal input prompt for naming a category preset.
unsafe fn prompt_preset_name(
    owner: HWND,
    font: HFONT,
    scale: f32,
    default_name: &str,
) -> Option<String> {
    static REG: std::sync::Once = std::sync::Once::new();
    let cls = to_wide("GTAVIMapPresetPrompt");
    let hinst = GetModuleHandleW(ptr::null());
    REG.call_once(|| {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(prompt_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_BTNFACE + 1) as HBRUSH,
            lpszMenuName: ptr::null(),
            lpszClassName: cls.as_ptr(),
        };
        RegisterClassW(&wc);
    });

    let s = |v: i32| (v as f32 * scale.clamp(0.75, 2.5)).round() as i32;
    let cw = s(310);
    let ch = s(112);
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
    let mut wr = RECT { left: 0, top: 0, right: cw, bottom: ch };
    AdjustWindowRectEx(&mut wr, style, 0, WS_EX_DLGMODALFRAME);
    let ww = wr.right - wr.left;
    let wh = wr.bottom - wr.top;
    let mut orc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    GetWindowRect(owner, &mut orc);
    let wx = orc.left + ((orc.right - orc.left) - ww) / 2;
    let wy = orc.top + ((orc.bottom - orc.top) - wh) / 2;

    let title = to_wide("Save Category Preset");
    let dlg = CreateWindowExW(
        WS_EX_DLGMODALFRAME,
        cls.as_ptr(),
        title.as_ptr(),
        style,
        wx,
        wy,
        ww,
        wh,
        owner,
        ptr::null_mut(),
        hinst,
        ptr::null(),
    );
    if dlg.is_null() {
        return None;
    }

    let pad = s(12);
    let lbl_cls = to_wide("STATIC");
    let lbl_txt = to_wide("Preset name (existing name overwrites):");
    let lbl = CreateWindowExW(
        0,
        lbl_cls.as_ptr(),
        lbl_txt.as_ptr(),
        WS_CHILD | WS_VISIBLE,
        pad,
        pad,
        cw - pad * 2,
        s(20),
        dlg,
        ptr::null_mut(),
        hinst,
        ptr::null(),
    );
    let edit_cls = to_wide("EDIT");
    let init_w = to_wide(default_name);
    let edit = CreateWindowExW(
        WS_EX_CLIENTEDGE,
        edit_cls.as_ptr(),
        init_w.as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL as u32,
        pad,
        pad + s(24),
        cw - pad * 2,
        s(26),
        dlg,
        ptr::null_mut(),
        hinst,
        ptr::null(),
    );
    let btn_cls = to_wide("BUTTON");
    let ok_txt = to_wide("Save");
    let cancel_txt = to_wide("Cancel");
    let btn_w = s(84);
    let btn_h = s(28);
    let btn_y = ch - pad - btn_h;
    let ok_btn = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        ok_txt.as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
        cw - pad - btn_w * 2 - s(8),
        btn_y,
        btn_w,
        btn_h,
        dlg,
        IDOK as HMENU,
        hinst,
        ptr::null(),
    );
    let cancel_btn = CreateWindowExW(
        0,
        btn_cls.as_ptr(),
        cancel_txt.as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        cw - pad - btn_w,
        btn_y,
        btn_w,
        btn_h,
        dlg,
        IDCANCEL as HMENU,
        hinst,
        ptr::null(),
    );
    for child in [lbl, edit, ok_btn, cancel_btn] {
        if !child.is_null() {
            SendMessageW(child, WM_SETFONT, font as WPARAM, 0);
        }
    }

    let mut st = PromptState { edit_hwnd: edit, done: false, accepted: false };
    SetWindowLongPtrW(dlg, GWLP_USERDATA, (&mut st as *mut PromptState) as isize);
    EnableWindow(owner, 0);
    ShowWindow(dlg, SW_SHOW);
    SetFocus(edit);
    SendMessageW(edit, 0x00B1, 0, -1); // EM_SETSEL all

    let mut msg = std::mem::zeroed::<MSG>();
    while !st.done && GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
        if msg.message == WM_KEYDOWN {
            let vk = msg.wParam as u16;
            if vk == VK_RETURN {
                st.accepted = true;
                st.done = true;
                break;
            } else if vk == VK_ESCAPE {
                st.done = true;
                break;
            }
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    let result = if st.accepted && !st.edit_hwnd.is_null() {
        let mut buf = [0u16; 128];
        let len = GetWindowTextW(st.edit_hwnd, buf.as_mut_ptr(), buf.len() as i32);
        let text = String::from_utf16_lossy(&buf[..len.max(0) as usize]).trim().to_string();
        (!text.is_empty()).then_some(text)
    } else {
        None
    };

    SetWindowLongPtrW(dlg, GWLP_USERDATA, 0);
    EnableWindow(owner, 1);
    DestroyWindow(dlg);
    SetForegroundWindow(owner);
    result
}

/// Run a modal popup menu outside any `RefCell<AppState>` borrow so nested
/// Win32 messages (WM_PAINT, WM_TIMER, WM_DATA_READY) can re-enter `wnd_proc`
/// without aliasing `&mut AppState`.
unsafe fn run_click_action(hwnd: HWND, cell: &RefCell<AppState>, action: ClickAction) {
    match action {
        ClickAction::None => {}
        ClickAction::OpenUrl(url) => {
            let op = to_wide("open");
            let target = to_wide(url);
            ShellExecuteW(hwnd, op.as_ptr(), target.as_ptr(), ptr::null(), ptr::null(), SW_SHOWNORMAL);
        }
        ClickAction::AimMenu { x, y, aim_camera, compass_rotate } => {
            let mut pt = POINT { x, y };
            let cam_txt = to_wide("Track camera");
            let ped_txt = to_wide("Track player");
            let compass_txt = to_wide("Compass rotation (C)");
            let check = |on: bool| if on { MF_CHECKED } else { MF_UNCHECKED };
            ClientToScreen(hwnd, &mut pt);
            let menu = CreatePopupMenu();
            AppendMenuW(menu, MF_STRING | check(aim_camera), MENU_AIM_CAMERA, cam_txt.as_ptr());
            AppendMenuW(menu, MF_STRING | check(!aim_camera), MENU_AIM_PLAYER, ped_txt.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
            AppendMenuW(menu, MF_STRING | check(compass_rotate), MENU_COMPASS, compass_txt.as_ptr());
            let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, hwnd, ptr::null()) as usize;
            DestroyMenu(menu);
            if picked == MENU_COMPASS {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    state.toggle_compass();
                }
            } else if picked == MENU_AIM_CAMERA || picked == MENU_AIM_PLAYER {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    state.progress.aim_with_player = picked != MENU_AIM_CAMERA;
                    state.update_aimed();
                    state.update_compass_rotation(None);
                    state.save_progress();
                    state.invalidate();
                }
            }
        }
        ClickAction::StackMenu { x, y, items, total } => {
            let mut pt = POINT { x, y };
            ClientToScreen(hwnd, &mut pt);
            let menu = CreatePopupMenu();
            for (slot, (_, label)) in items.iter().enumerate() {
                let text = to_wide(label);
                AppendMenuW(menu, MF_STRING, slot + 1, text.as_ptr());
            }
            if total > items.len() {
                let more = to_wide(&format!("... and {} more (zoom in)", total - items.len()));
                AppendMenuW(menu, MF_STRING | MF_DISABLED | MF_GRAYED, 0, more.as_ptr());
            }
            let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, hwnd, ptr::null()) as usize;
            DestroyMenu(menu);
            if picked >= 1 && picked <= items.len() {
                let key = &items[picked - 1].0;
                if let Ok(mut state) = cell.try_borrow_mut() {
                    if let Some(mi) = state.data.markers.iter().position(|m| &m.key == key) {
                        state.toggle_marker_found(mi, false);
                    }
                }
            }
        }
        ClickAction::PresetsMenu {
            x,
            y,
            presets,
            has_prev,
            default_name,
            font,
            scale,
        } => {
            let mut pt = POINT { x, y };
            ClientToScreen(hwnd, &mut pt);
            let menu = CreatePopupMenu();
            if presets.is_empty() {
                let empty_txt = to_wide("(No saved presets yet)");
                AppendMenuW(menu, MF_STRING | MF_DISABLED | MF_GRAYED, 0, empty_txt.as_ptr());
            } else {
                for (i, (name, count, active)) in presets.iter().enumerate() {
                    let label = to_wide(&format!(
                        "{} ({count})",
                        name.replace('&', "&&")
                    ));
                    let flags = MF_STRING | if *active { MF_CHECKED } else { MF_UNCHECKED };
                    AppendMenuW(menu, flags, MENU_PRESET_LOAD_BASE + i, label.as_ptr());
                }
            }
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
            let save_txt = to_wide("Save current selection...");
            AppendMenuW(menu, MF_STRING, MENU_PRESET_SAVE, save_txt.as_ptr());
            if !presets.is_empty() {
                let ow_menu = CreatePopupMenu();
                let del_menu = CreatePopupMenu();
                for (i, (name, count, _)) in presets.iter().enumerate() {
                    let label = to_wide(&format!("{} ({count})", name.replace('&', "&&")));
                    AppendMenuW(ow_menu, MF_STRING, MENU_PRESET_OVERWRITE_BASE + i, label.as_ptr());
                    AppendMenuW(del_menu, MF_STRING, MENU_PRESET_DELETE_BASE + i, label.as_ptr());
                }
                let ow_txt = to_wide("Overwrite preset");
                let del_txt = to_wide("Delete preset");
                AppendMenuW(menu, MF_POPUP, ow_menu as usize, ow_txt.as_ptr());
                AppendMenuW(menu, MF_POPUP, del_menu as usize, del_txt.as_ptr());
            }
            if has_prev {
                AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
                let undo_txt = to_wide("Undo last category change");
                AppendMenuW(menu, MF_STRING, MENU_PRESET_UNDO, undo_txt.as_ptr());
            }
            let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, hwnd, ptr::null()) as usize;
            DestroyMenu(menu);

            if picked == MENU_PRESET_SAVE {
                if let Some(name) = prompt_preset_name(hwnd, font, scale, &default_name) {
                    if let Ok(mut state) = cell.try_borrow_mut() {
                        let s = &mut *state;
                        match upsert_category_preset(&mut s.progress.category_presets, &name, &s.enabled_cats) {
                            Ok(updated) => {
                                let count = s.enabled_cats.len();
                                let verb = if updated { "Updated" } else { "Saved" };
                                s.loading_msg = format!("{verb} preset \"{name}\" ({count} categories)");
                                s.save_progress();
                                s.invalidate();
                            }
                            Err(msg) => {
                                s.loading_msg = msg.into();
                                s.invalidate();
                            }
                        }
                    }
                }
            } else if picked == MENU_PRESET_UNDO {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    if let Some(prev) = state.prev_enabled_cats.take() {
                        let cur = std::mem::replace(&mut state.enabled_cats, prev);
                        state.prev_enabled_cats = Some(cur);
                        state.parked_cats.clear();
                        state.enabled_cats_unset = false;
                        state.loading_msg = format!(
                            "Restored previous selection ({} categories)",
                            state.enabled_cats.len()
                        );
                        state.save_progress();
                        state.invalidate();
                    }
                }
            } else if picked >= MENU_PRESET_LOAD_BASE && picked < MENU_PRESET_LOAD_BASE + presets.len() {
                let idx = picked - MENU_PRESET_LOAD_BASE;
                if let Ok(mut state) = cell.try_borrow_mut() {
                    if let Some(preset) = state.progress.category_presets.get(idx).cloned() {
                        state.prev_enabled_cats = Some(state.enabled_cats.clone());
                        let raw: HashSet<String> = preset.categories.into_iter().collect();
                        state.enabled_cats = if state.data.categories.is_empty() {
                            raw
                        } else {
                            migrate_enabled_categories(&raw, &state.data.categories, false)
                        };
                        state.parked_cats.clear();
                        state.enabled_cats_unset = false;
                        state.loading_msg = format!(
                            "Loaded preset \"{}\" ({} categories)",
                            preset.name,
                            state.enabled_cats.len()
                        );
                        state.save_progress();
                        state.invalidate();
                    }
                }
            } else if picked >= MENU_PRESET_OVERWRITE_BASE && picked < MENU_PRESET_OVERWRITE_BASE + presets.len() {
                let idx = picked - MENU_PRESET_OVERWRITE_BASE;
                if let Ok(mut state) = cell.try_borrow_mut() {
                    let s = &mut *state;
                    if let Some(name) = s.progress.category_presets.get(idx).map(|p| p.name.clone()) {
                        let _ = upsert_category_preset(&mut s.progress.category_presets, &name, &s.enabled_cats);
                        s.loading_msg = format!(
                            "Updated preset \"{name}\" ({} categories)",
                            s.enabled_cats.len()
                        );
                        s.save_progress();
                        s.invalidate();
                    }
                }
            } else if picked >= MENU_PRESET_DELETE_BASE && picked < MENU_PRESET_DELETE_BASE + presets.len() {
                let idx = picked - MENU_PRESET_DELETE_BASE;
                if let Ok(mut state) = cell.try_borrow_mut() {
                    if idx < state.progress.category_presets.len() {
                        let removed = state.progress.category_presets.remove(idx);
                        state.loading_msg = format!("Deleted preset \"{}\"", removed.name);
                        state.save_progress();
                        state.invalidate();
                    }
                }
            }
        }
        ClickAction::RefreshMenu {
            x,
            y,
            offline,
            offline_forced,
            night_mode,
            precache,
        } => {
            let mut pt = POINT { x, y };
            ClientToScreen(hwnd, &mut pt);
            let menu = CreatePopupMenu();
            let refresh_txt = to_wide("Refresh datasets now");
            let refresh_flags = MF_STRING | if offline { MF_DISABLED | MF_GRAYED } else { 0 };
            AppendMenuW(menu, refresh_flags, MENU_REFRESH_NOW, refresh_txt.as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
            let offline_txt = to_wide(if offline_forced {
                "Offline mode (CLI/env)"
            } else {
                "Offline mode"
            });
            let offline_flags = MF_STRING
                | if offline { MF_CHECKED } else { MF_UNCHECKED }
                | if offline_forced { MF_DISABLED | MF_GRAYED } else { 0 };
            AppendMenuW(menu, offline_flags, MENU_REFRESH_OFFLINE, offline_txt.as_ptr());
            let style = if night_mode { "Night" } else { "Day" };
            let precache_label = if let Some(st) = precache {
                format!("Cancel offline map download ({}/{})", st.done, st.total)
            } else {
                format!(
                    "Download {style} map for offline (z8-{}, ~45 MB)",
                    tiles::PRECACHE_MAX_ZOOM
                )
            };
            let precache_txt = to_wide(&precache_label);
            let precache_flags =
                MF_STRING | if offline && precache.is_none() { MF_DISABLED | MF_GRAYED } else { 0 };
            AppendMenuW(menu, precache_flags, MENU_REFRESH_PRECACHE, precache_txt.as_ptr());
            let picked =
                TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, pt.x, pt.y, 0, hwnd, ptr::null())
                    as usize;
            DestroyMenu(menu);
            if let Ok(mut state) = cell.try_borrow_mut() {
                match picked {
                    MENU_REFRESH_NOW => state.start_data_load(true),
                    MENU_REFRESH_OFFLINE => state.set_offline_mode(!offline),
                    MENU_REFRESH_PRECACHE => {
                        if state.precache_running() {
                            state.cancel_tile_precache();
                        } else {
                            state.start_tile_precache();
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

unsafe extern "system" fn child_wheel_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEWHEEL {
        let parent = GetParent(hwnd);
        if !parent.is_null() {
            return SendMessageW(parent, msg, wparam, lparam);
        }
    }
    if GetDlgCtrlID(hwnd) == IDC_SEARCH_EDIT as i32 {
        if msg == WM_KEYDOWN {
            let vk = wparam as u16;
            if vk == VK_DOWN || vk == VK_UP || vk == VK_ESCAPE {
                let parent = GetParent(hwnd);
                if !parent.is_null() {
                    return SendMessageW(parent, WM_KEYDOWN, wparam, lparam);
                }
            }
        } else if msg == WM_CHAR && (wparam == 0x0D || wparam == 0x1B) {
            return 0; // Suppress single-line EDIT ding on Enter / Esc.
        }
    }
    let old = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if old != 0 {
        let old_proc: WNDPROC = std::mem::transmute(old);
        CallWindowProcW(old_proc, hwnd, msg, wparam, lparam)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// Windows routes WM_MOUSEWHEEL to the focused child; forward it so the wheel
/// still zooms/scrolls the main map while the search box or slider has focus.
unsafe fn forward_wheel_to_parent(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    let old = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, child_wheel_proc as *const () as isize);
    if old != 0 {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, old);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<AppState>;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let cell = &*state_ptr;

    // Handle messages that synchronously re-enter `wnd_proc` with the borrow released.
    match msg {
        WM_DPICHANGED => {
            let new_dpi = ((wparam >> 16) & 0xFFFF) as f32 / 96.0;
            let should_apply = {
                let Ok(mut state) = cell.try_borrow_mut() else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                if new_dpi > 0.0 && (new_dpi - state.dpi_scale).abs() > 0.001 {
                    state.dpi_scale = new_dpi;
                    true
                } else {
                    false
                }
            };
            if should_apply {
                let rect = &*(lparam as *const RECT);
                SetWindowPos(
                    hwnd,
                    ptr::null_mut(),
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                if let Ok(mut state) = cell.try_borrow_mut() {
                    state.refresh_fonts();
                    state.layout_controls();
                    if state.list_scroll > state.max_list_scroll() {
                        state.list_scroll = state.max_list_scroll();
                    }
                    state.invalidate();
                }
            }
            return 0;
        }
        WM_LBUTTONDOWN => {
            let x = loword_i16(lparam);
            let y = hiword_i16(lparam);
            SetFocus(hwnd);
            let (start_drag, action) = {
                let Ok(mut state) = cell.try_borrow_mut() else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                state.handle_lbutton_down(x, y)
            };
            if start_drag {
                SetCapture(hwnd);
            } else {
                run_click_action(hwnd, cell, action);
            }
            return 0;
        }
        WM_LBUTTONUP => {
            let x = loword_i16(lparam);
            let y = hiword_i16(lparam);
            let (was_dragging, drag_moved) = {
                let Ok(mut state) = cell.try_borrow_mut() else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                if !state.dragging {
                    return 0;
                }
                state.dragging = false;
                (true, state.drag_moved)
            };
            if was_dragging {
                ReleaseCapture();
                let action = {
                    let Ok(mut state) = cell.try_borrow_mut() else {
                        return 0;
                    };
                    if !drag_moved {
                        state.handle_click(x, y, false)
                    } else {
                        state.save_progress();
                        state.update_hover(x, y);
                        ClickAction::None
                    }
                };
                run_click_action(hwnd, cell, action);
            }
            return 0;
        }
        WM_RBUTTONUP => {
            let x = loword_i16(lparam);
            let y = hiword_i16(lparam);
            let action = {
                let Ok(mut state) = cell.try_borrow_mut() else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                // Shift+Right-Click on the map drops a custom pin (MK_SHIFT = 0x0004);
                // plain Right-Click keeps its existing behaviour (sidebar category solo).
                if wparam & 0x0004 != 0
                    && x >= state.sidebar_w()
                    && y < state.win_h - state.status_height()
                {
                    let (mx, my, mw, mh) = state.map_rect();
                    let (u, v) = state.cam.viewport_to_uv(
                        (x - mx) as f64,
                        (y - my) as f64,
                        mw as f64,
                        mh as f64,
                    );
                    if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                        state.add_custom_pin_at(u, v);
                    }
                    ClickAction::None
                } else {
                    state.handle_click(x, y, true)
                }
            };
            run_click_action(hwnd, cell, action);
            return 0;
        }
        WM_CLOSE => {
            KillTimer(hwnd, IDT_LIVE_POLL);
            let mut update_approved = false;
            {
                if let Ok(mut state) = cell.try_borrow_mut() {
                    update_approved = state.update_install_approved;
                    if state.tip_step.is_some() {
                        state.progress.seen_follow_tip = true;
                        state.progress.seen_tips_v2 = true;
                        if matches!(state.tip_step, Some(TIP_STAR_REMINDER | TIP_STAR_THANKS_2ND)) {
                            state.progress.seen_star_reminder = true;
                        }
                    }
                    state.save_progress();
                    if let Some(ref pc) = state.precache {
                        pc.cancel();
                    }
                    state.tiles.shutdown();
                    state.screenshots.shutdown();
                    if !state.wishlist_hwnd.is_null() {
                        let wh = state.wishlist_hwnd;
                        state.wishlist_hwnd = ptr::null_mut();
                        DestroyWindow(wh);
                    }
                }
            }
            if let Ok(exe) = std::env::current_exe() {
                if update_approved {
                    update::spawn_swap_on_exit(&exe);
                } else {
                    update::discard_staged(&exe);
                }
            }
            DestroyWindow(hwnd);
            return 0;
        }
        WM_ERASEBKGND => return 1,
        WM_DESTROY => {
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }

    let Ok(mut state) = cell.try_borrow_mut() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };

    match msg {
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = state.scaled(336) + state.scaled(200);
            mmi.ptMinTrackSize.y =
                state.list_top() + state.row_height() * 2 + state.status_height();
            0
        }
        WM_CAPTURECHANGED => {
            if state.dragging {
                state.dragging = false;
                if state.drag_moved {
                    state.save_progress();
                }
                let (mx, my) = (state.mouse_x, state.mouse_y);
                state.update_hover(mx, my);
                state.invalidate();
            }
            0
        }
        WM_SIZE => {
            state.win_w = (lparam & 0xFFFF) as i32;
            state.win_h = ((lparam >> 16) & 0xFFFF) as i32;
            state.layout_controls();
            state.list_scroll = state.list_scroll.min(state.max_list_scroll());
            state.sync_wishlist_window();
            state.invalidate();
            0
        }
        WM_PAINT => {
            let mut ps = std::mem::zeroed::<PAINTSTRUCT>();
            let hdc = BeginPaint(hwnd, &mut ps);
            state.paint(hdc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_TILE_READY => {
            state.invalidate();
            0
        }
        WM_DATA_READY => {
            state.apply_loaded_data();
            0
        }
        WM_SAVE_SYNC => {
            state.apply_save_sync();
            0
        }
        WM_BRIDGE_READY => {
            state.apply_bridge_ready();
            0
        }
        WM_UPDATE_READY => {
            state.apply_update_checked();
            0
        }
        WM_MOD_INSTALL_DONE => {
            state.apply_mod_install_done();
            0
        }
        WM_PRECACHE_PROGRESS => {
            state.apply_precache_progress();
            0
        }
        WM_TIMER => {
            if wparam == IDT_LIVE_POLL {
                let mut dirty = state.live.poll();
                if let Some(observed) = state.live.take_route_observation() {
                    if state.waypoints.observe_route(observed) {
                        dirty = true;
                    }
                }
                state.adopt_live_runner_root();
                if state.live.game_running && !state.was_game_running {
                    state.was_game_running = true;
                    state.refresh_install_prompt();
                    state.push_wishlist_cfg();
                    dirty = true;
                } else if !state.live.game_running {
                    state.was_game_running = false;
                }
                if state.wishlist_completed() && !state.progress.wishlist_radar_prompted {
                    state.progress.wishlist_radar_prompted = true;
                    state.save_progress();
                    dirty = true;
                }
                state.sync_wishlist_snooze();
                if dirty {
                    state.sync_wishlist_window();
                }
                // The game's own destination wins over the pin we last sent:
                // adopt whatever the mod reports (within a metre of rounding),
                // including a cleared destination set inside the game.
                if let Some(reported) = state.live.mod_waypoint {
                    let mtime = state.live.mod_waypoint_mtime;
                    let session_started_at = state.live.session_started_at;
                    let changed = state.waypoints.observe_report(
                        WaypointReport {
                            reported,
                            mtime,
                            session_started_at,
                        },
                        Instant::now(),
                    );
                    if changed {
                        state.save_progress();
                        dirty = true;
                    }
                }
                state.sync_live_collectibles();
                state.maybe_start_save_sync();
                if state.auto_refresh_due(Instant::now()) {
                    state.start_data_load(false);
                }
                if let Some((pu, pv)) = state.live.player.as_ref().map(|p| (p.u, p.v)) {
                    if state.trail.record(pu, pv) {
                        dirty = true;
                    }
                    if state.tip_step == Some(TIP_FOLLOW) {
                        state.progress.seen_follow_tip = true;
                        state.tip_step = if state.progress.seen_tips_v2 { None } else { Some(TIP_WAYPOINT) };
                        state.tip_rect = None;
                        state.save_progress();
                        dirty = true;
                    }
                    // Auto-enable Follow once per live gameplay session (startup or game launch).
                    if !state.auto_followed_session {
                        state.auto_followed_session = true;
                        state.follow_player = true;
                        if state.cam.zoom < 13.5 {
                            state.cam.zoom = 13.5;
                        }
                        dirty = true;
                    }
                    if state.aimed_tick == 0 && state.update_aimed() {
                        dirty = true;
                    }
                    state.aimed_tick = state.aimed_tick.wrapping_add(1) % 3;
                } else {
                    state.auto_followed_session = false;
                    state.aimed_tick = 0;
                    dirty |= state.update_aimed();
                }
                // Follow centering and live compass animation run at display refresh in
                // advance_smooth_motion(); the timer only handles non-following snaps.
                let live_follow =
                    state.progress.compass_rotate && state.follow_player && state.live.player.is_some();
                if !live_follow {
                    let now = Instant::now();
                    let compass_dt = state
                        .compass_last_tick
                        .map_or(1.0 / 60.0, |t| (now - t).as_secs_f64().clamp(0.0, 0.1));
                    state.compass_last_tick = Some(now);
                    if state.update_compass_rotation(Some(compass_dt)) {
                        dirty = true;
                        if !state.dragging && state.hovered_marker.is_some() {
                            let (mx, my) = (state.mouse_x, state.mouse_y);
                            state.update_hover(mx, my);
                        }
                    }
                }
                // Also step here so live follow keeps moving inside modal menu/prompt loops,
                // which block the present loop but still dispatch WM_TIMER.
                let visible = state.visible_for_paint();
                if visible
                    && state.follow_player
                    && state.live.player.is_some()
                    && state
                        .motion_last_frame
                        .is_none_or(|t| t.elapsed() >= Duration::from_millis(33))
                    && state.advance_smooth_motion()
                {
                    dirty = true;
                }
                if dirty && visible {
                    state.invalidate();
                }
            }
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
            SetBkColor(hdc, rgb_to_colorref(COL_BG));
            state.edit_bg_brush as LRESULT
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as isize;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            if id == IDC_FIRST_RESULT {
                state.jump_first_result();
            } else if id == IDC_SEARCH_EDIT && code == EN_CHANGE {
                let was_empty = state.search_text.is_empty();
                let mut buf = [0u16; 256];
                let len = GetWindowTextW(state.search_hwnd, buf.as_mut_ptr(), buf.len() as i32);
                state.search_text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
                if was_empty != state.search_text.is_empty() {
                    state.layout_controls();
                }
                state.list_scroll = 0;
                state.rebuild_list_rows();
                state.invalidate();
            }
            0
        }
        WM_HSCROLL => {
            if lparam as HWND == state.slider_hwnd {
                // SB_THUMBTRACK (5) fires continuously while dragging; apply the
                // new size live but only write progress.json on release/other ends.
                let code = (wparam & 0xFFFF) as u32;
                let pos = SendMessageW(state.slider_hwnd, TBM_GETPOS, 0, 0) as i32;
                state.apply_text_scale(pos as f32 / 100.0, code != 5);
            }
            0
        }
        WM_LBUTTONDBLCLK => {
            let x = loword_i16(lparam);
            let y = hiword_i16(lparam);
            let cards = state.prompt_layout_gdi();
            let on_overlay = state.is_overlay_hit(&cards, x, y);
            if x >= state.sidebar_w()
                && y < state.win_h - state.status_height()
                && !on_overlay
                && state.last_down_on_map
            {
                // The first click of a double-click toggled a marker; undo it.
                if state.progress.found.undo() {
                    state.recompute_found_counts();
                    state.save_progress();
                }
                let (mx, my, mw, mh) = state.map_rect();
                let snapped_wl = state
                    .visible_wishlist_cars()
                    .filter_map(|c| {
                        let (cu, cv) = game_to_uv(c.x, c.y);
                        let (sx, sy) = state.cam.uv_to_viewport(cu, cv, mw as f64, mh as f64);
                        let dx = (x - mx) as f64 - sx;
                        let dy = (y - my) as f64 - sy;
                        let d2 = dx * dx + dy * dy;
                        (d2 <= 16.0 * 16.0).then_some((d2, (c.x, c.y)))
                    })
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, p)| p);
                if let Some((gx, gy)) = snapped_wl {
                    state.set_waypoint(gx, gy);
                } else {
                    let (u, v) = state
                        .cam
                        .viewport_to_uv((x - mx) as f64, (y - my) as f64, mw as f64, mh as f64);
                    if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
                        let (gx, gy) = uv_to_game(u, v);
                        state.set_waypoint(gx, gy);
                    }
                }
            } else if y < state.win_h - state.status_height()
                && (x < state.sidebar_w() || on_overlay)
            {
                let action = state.handle_click_with_cards(x, y, false, &cards);
                drop(state);
                run_click_action(hwnd, cell, action);
            }
            0
        }
        WM_MOUSEMOVE => {
            let x = loword_i16(lparam);
            let y = hiword_i16(lparam);
            if state.dragging {
                if !state.drag_moved
                    && (x - state.drag_start_x).abs() <= 4
                    && (y - state.drag_start_y).abs() <= 4
                {
                    // Under the drag threshold: keep drag_last at the press point
                    // so click jitter neither pans nor carries into the first drag delta.
                    state.mouse_x = x;
                    state.mouse_y = y;
                } else {
                    if !state.drag_moved {
                        state.drag_moved = true;
                        state.follow_player = false;
                        state.hovered_marker = None;
                        state.hovered_stack = 0;
                    }
                    let dx = x - state.drag_last_x;
                    let dy = y - state.drag_last_y;
                    state.cam.pan_by_pixels(dx as f64, dy as f64);
                    state.drag_last_x = x;
                    state.drag_last_y = y;
                    state.mouse_x = x;
                    state.mouse_y = y;
                    state.invalidate();
                }
            } else {
                let prev_row = state.hovered_row;
                state.update_hover(x, y);
                if state.hovered_row != prev_row {
                    state.invalidate();
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as u16 as i16) as i32;
            let mut pt = POINT {
                x: loword_i16(lparam),
                y: hiword_i16(lparam),
            };
            ScreenToClient(hwnd, &mut pt);
            if pt.x < state.sidebar_w() {
                // Touchpads send many small deltas (< 120): scale, don't divide first, or they round to 0.
                let step = -delta * state.row_height() * 3 / 120;
                state.list_scroll = (state.list_scroll + step).clamp(0, state.max_list_scroll());
                state.invalidate();
            } else {
                let (mx, my, mw, mh) = state.map_rect();
                let zoom_step = delta as f64 / 120.0 * 0.6;
                state.cam.zoom_at(
                    zoom_step,
                    (pt.x - mx) as f64,
                    (pt.y - my) as f64,
                    mw as f64,
                    mh as f64,
                );
                state.update_hover(pt.x, pt.y);
                state.invalidate();
            }
            0
        }
        WM_KEYDOWN => {
            let vk = wparam as u16;
            match vk {
                x if x == VK_TAB => {
                    state.sidebar_open = !state.sidebar_open;
                    state.layout_controls();
                    state.invalidate();
                }
                x if x == VK_DOWN => {
                    state.move_search_cursor(1);
                }
                x if x == VK_UP => {
                    state.move_search_cursor(-1);
                }
                x if x == VK_ESCAPE => {
                    if !state.search_text.is_empty() {
                        state.clear_search();
                    } else {
                        state.pending_bulk_action = None;
                        state.dismiss_follow_tip();
                        state.selected_marker = None;
                        state.invalidate();
                    }
                    drop(state);
                    SetFocus(hwnd);
                }
                x if x == VK_DELETE => {
                    state.clear_waypoint();
                }
                0x44 => {
                    // D -> Day/Night toggle
                    state.progress.night_mode = !state.progress.night_mode;
                    state.save_progress();
                    state.invalidate();
                }
                0x48 => {
                    // H -> Hide/Show Found toggle
                    state.progress.hide_collected = !state.progress.hide_collected;
                    if !state.search_text.trim().is_empty() {
                        state.rebuild_list_rows();
                    }
                    state.save_progress();
                    state.invalidate();
                }
                0x52 => {
                    // R -> Reset camera
                    state.follow_player = false;
                    state.cam = Camera::default();
                    state.update_compass_rotation(None);
                    state.save_progress();
                    state.invalidate();
                }
                0x46 => {
                    // F -> Focus search box
                    if !state.sidebar_open {
                        state.sidebar_open = true;
                        state.layout_controls();
                    }
                    let search_hwnd = state.search_hwnd;
                    state.invalidate();
                    drop(state);
                    SetFocus(search_hwnd);
                }
                0x47 => {
                    // G -> Toggle Follow Live Player
                    state.dismiss_follow_tip();
                    state.toggle_follow_player();
                }
                0x54 => {
                    // T -> Toggle breadcrumb trail; Shift+T clears it
                    if unsafe { GetKeyState(VK_SHIFT as i32) } < 0 {
                        state.trail.clear();
                        state.show_trail = true;
                        state.loading_msg = "Breadcrumb trail cleared".into();
                    } else {
                        state.show_trail = !state.show_trail;
                    }
                    state.invalidate();
                }
                0x4E => {
                    // N -> Jump camera to nearest uncollected marker in enabled categories
                    state.jump_to_nearest_uncollected();
                }
                0x41 => {
                    // A -> Toggle auto-open of the marker ahead while following
                    state.toggle_auto_open();
                }
                0x43 => {
                    // C -> Toggle compass rotation (look direction up while following)
                    state.toggle_compass();
                }
                0x58 => {
                    // X -> Clear custom pins / route
                    state.clear_custom_pins();
                }
                _ => {}
            }
            0
        }
        _ => {
            // Release the borrow before DefWindowProcW: WM_SYSCOMMAND / WM_NCLBUTTONDOWN
            // synchronously re-enter wnd_proc with WM_SIZE / WM_GETMINMAXINFO / WM_PAINT.
            drop(state);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

unsafe extern "system" fn wishlist_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<AppState>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let cell = &*ptr;
    match msg {
        WM_ERASEBKGND => return 1,
        WM_NCHITTEST => {
            let Ok(state) = cell.try_borrow() else {
                return HTCLIENT as LRESULT;
            };
            let mut pt = POINT {
                x: loword_i16(lparam),
                y: hiword_i16(lparam),
            };
            ScreenToClient(hwnd, &mut pt);
            let mut rc = std::mem::zeroed::<RECT>();
            GetClientRect(hwnd, &mut rc);
            let hdr_h = state.scaled(28).max(24);
            let close_w = state.scaled(28).max(24);
            if pt.y >= 0 && pt.y < hdr_h && pt.x >= 0 && pt.x < rc.right - close_w {
                return HTCAPTION as LRESULT;
            }
            return HTCLIENT as LRESULT;
        }
        WM_EXITSIZEMOVE => {
            let mut move_to = None;
            if let Ok(mut state) = cell.try_borrow_mut() {
                let mut rc = std::mem::zeroed::<RECT>();
                if GetWindowRect(hwnd, &mut rc) != 0 {
                    let (nx, ny) = clamp_wishlist_pos(rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top);
                    state.progress.wishlist_win_x = Some(nx);
                    state.progress.wishlist_win_y = Some(ny);
                    if nx != rc.left || ny != rc.top {
                        move_to = Some((nx, ny));
                    }
                    state.save_progress();
                }
            }
            if let Some((nx, ny)) = move_to {
                SetWindowPos(
                    hwnd,
                    ptr::null_mut(),
                    nx,
                    ny,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            return 0;
        }
        WM_MOUSEMOVE => {
            if let Ok(mut state) = cell.try_borrow_mut() {
                let y = hiword_i16(lparam);
                let hdr_h = state.scaled(28).max(24);
                let row_h = state.scaled(24).max(20);
                let next = if y >= hdr_h {
                    Some(((y - hdr_h) / row_h) as usize)
                } else {
                    None
                };
                if next != state.wishlist_popup_hover_row {
                    state.wishlist_popup_hover_row = next;
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            return 0;
        }
        WM_LBUTTONUP => {
            if let Ok(mut state) = cell.try_borrow_mut() {
                let x = loword_i16(lparam);
                let y = hiword_i16(lparam);
                let mut rc = std::mem::zeroed::<RECT>();
                GetClientRect(hwnd, &mut rc);
                let hdr_h = state.scaled(28).max(24);
                let close_w = state.scaled(28).max(24);
                if y >= 0 && y < hdr_h && x >= rc.right - close_w {
                    state.snooze_wishlist_cars();
                    return 0;
                }
                let row_h = state.scaled(24).max(20);
                if y >= hdr_h {
                    let idx = ((y - hdr_h) / row_h) as usize;
                    let clicked = state
                        .visible_wishlist_cars()
                        .nth(idx)
                        .map(|c| (c.x, c.y, c.name.clone(), c.dist_m, c.dir.clone()));
                    if let Some((cx, cy, name, dist_m, dir)) = clicked {
                        if state.set_waypoint(cx, cy) {
                            state.loading_msg = format!("Route set to {name} ({dist_m}m {dir})");
                            state.invalidate();
                        }
                    }
                }
            }
            return 0;
        }
        WM_CLOSE => {
            if let Ok(mut state) = cell.try_borrow_mut() {
                state.snooze_wishlist_cars();
            }
            return 0;
        }
        WM_PAINT => {
            let mut ps = std::mem::zeroed::<PAINTSTRUCT>();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Ok(state) = cell.try_borrow() {
                let mut rc = std::mem::zeroed::<RECT>();
                GetClientRect(hwnd, &mut rc);
                let w = (rc.right - rc.left).max(1);
                let h = (rc.bottom - rc.top).max(1);
                let mem_dc = CreateCompatibleDC(hdc);
                let bmp = CreateCompatibleBitmap(hdc, w, h);
                let old_bmp = SelectObject(mem_dc, bmp);
                let old_font = SelectObject(mem_dc, state.font_small);
                SetBkMode(mem_dc, TRANSPARENT as i32);

                fill_rect_rgb(mem_dc, 0, 0, w, h, 0x111622);
                frame_rect_rgb(mem_dc, 0, 0, w, h, 0xF5B82E);

                let hdr_h = state.scaled(28).max(24);
                let close_w = state.scaled(28).max(24);
                fill_rect_rgb(mem_dc, 1, 1, w - 1, hdr_h, 0x182032);
                fill_rect_rgb(mem_dc, 1, hdr_h - 1, w - 1, hdr_h, 0x2B3447);
                SelectObject(mem_dc, state.font_bold);
                SetTextColor(mem_dc, rgb_to_colorref(0xF5B82E));
                draw_text_line(
                    mem_dc,
                    "Randy's Wish List · Nearby",
                    8,
                    1,
                    w - close_w - 4,
                    hdr_h - 1,
                    DT_LEFT | DT_END_ELLIPSIS,
                );
                SetTextColor(mem_dc, rgb_to_colorref(COL_MUTED));
                draw_text_line(mem_dc, "X", w - close_w, 1, w - 2, hdr_h - 1, DT_CENTER);

                let row_h = state.scaled(24).max(20);
                let dist_w = state.scaled(72).max(60);
                SelectObject(mem_dc, state.font_small);
                for (i, car) in state.visible_wishlist_cars().take(8).enumerate() {
                    let ry = hdr_h + i as i32 * row_h;
                    let hovered = state.wishlist_popup_hover_row == Some(i);
                    let row_bg = if hovered { COL_ROW_HOVER } else { 0x111622 };
                    if hovered {
                        fill_rect_rgb(mem_dc, 2, ry, w - 2, ry + row_h, row_bg);
                    }
                    let icon_sz = state.scaled(14).max(12);
                    blit_icon(
                        mem_dc,
                        8,
                        ry + (row_h - icon_sz) / 2,
                        icons::icon_row("vehicle-request-randy"),
                        row_bg,
                        icon_sz,
                    );
                    SetTextColor(mem_dc, rgb_to_colorref(COL_TEXT));
                    draw_text_line(
                        mem_dc,
                        &car.name,
                        10 + icon_sz + 4,
                        ry,
                        w - 8 - dist_w,
                        ry + row_h,
                        DT_LEFT | DT_END_ELLIPSIS,
                    );
                    SetTextColor(mem_dc, rgb_to_colorref(0xF5B82E));
                    let dist_txt = format!("{}m {}", car.dist_m, car.dir);
                    draw_text_line(mem_dc, &dist_txt, w - 8 - dist_w, ry, w - 8, ry + row_h, DT_RIGHT);
                }

                BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                SelectObject(mem_dc, old_font);
                SelectObject(mem_dc, old_bmp);
                DeleteObject(bmp);
                DeleteDC(mem_dc);
            }
            EndPaint(hwnd, &ps);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn main() {
    unsafe { SetLastError(0) };
    let instance_mutex = unsafe {
        CreateMutexW(ptr::null(), 0, to_wide("Local\\GTAVIMapNative").as_ptr())
    };
    if instance_mutex.is_null() {
        return;
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let class_name = to_wide("GTAVIMapNativeClass");
        let existing = unsafe { FindWindowW(class_name.as_ptr(), ptr::null()) };
        if !existing.is_null() {
            unsafe {
                ShowWindow(existing, SW_RESTORE);
                SetForegroundWindow(existing);
            }
        }
        unsafe { CloseHandle(instance_mutex) };
        return;
    }
    let _instance_mutex = instance_mutex;
    unsafe {
        // Yield CPU scheduling to GTA VI / VODKA / LarpCity when the game needs cores.
        SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mut dpi_scale = {
        let d = unsafe { GetDpiForSystem() } as f32 / 96.0;
        if d.is_finite() && d > 0.0 { d } else { 1.0 }
    };

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let progress_path = exe_dir.join("progress.json");
    let (progress, load_warning) = UserProgress::load(&progress_path);
    let RestoredProgress {
        progress,
        waypoints,
        enabled_cats,
        enabled_cats_unset,
        cam,
    } = restore_progress(progress);
    icons::set_new_icons(progress.new_icons);
    icons::set_found_icon_style(progress.found_icon_style);

    let cli_args: Vec<String> = std::env::args().skip(1).collect();
    let offline_forced =
        resolve_offline_forced(std::env::var_os("GTAVIMAP_OFFLINE").as_deref(), &cli_args);
    let startup_offline = offline_forced || progress.offline_mode;
    let client = Arc::new(HttpClient::with_offline(startup_offline).expect("WinHTTP init failed"));

    let class_name = to_wide("GTAVIMapNativeClass");
    let title = to_wide(concat!("GTA VI Collectible Tracker v", env!("CARGO_PKG_VERSION")));
    let hinst = unsafe { GetModuleHandleW(ptr::null()) };

    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: unsafe { LoadIconW(hinst, 1 as _) }, // resource 1 from app.rc
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_name.as_ptr(),
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            (1280.0 * dpi_scale) as i32,
            (800.0 * dpi_scale) as i32,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    let win_dpi = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
    if win_dpi.is_finite() && win_dpi > 0.0 && (win_dpi - dpi_scale).abs() > 0.001 {
        dpi_scale = win_dpi;
        unsafe {
            SetWindowPos(
                hwnd,
                ptr::null_mut(),
                0,
                0,
                (1280.0 * dpi_scale) as i32,
                (800.0 * dpi_scale) as i32,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    let text_scale = progress.text_scale;
    let font_regular = unsafe { make_font((15.0 * text_scale * dpi_scale).round().max(6.0) as i32, false) };
    let font_bold = unsafe { make_font((15.0 * text_scale * dpi_scale).round().max(6.0) as i32, true) };
    let font_small = unsafe { make_font((13.0 * text_scale * dpi_scale).round().max(6.0) as i32, false) };
    let edit_bg_brush = unsafe { CreateSolidBrush(rgb_to_colorref(COL_BG)) };

    let edit_cls = to_wide("EDIT");
    let empty_w = to_wide("");
    let search_hwnd = unsafe {
        let h = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            edit_cls.as_ptr(),
            empty_w.as_ptr(),
            WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
            10,
            30,
            SIDEBAR_WIDTH - 20,
            24,
            hwnd,
            IDC_SEARCH_EDIT as HMENU,
            hinst,
            ptr::null(),
        );
        SendMessageW(h, WM_SETFONT, font_regular as WPARAM, 1);
        // Set placeholder banner text (EM_SETCUEBANNER = 0x1501)
        let cue = to_wide("Search categories or collectibles... (F)");
        SendMessageW(h, 0x1501, 1, cue.as_ptr() as LPARAM);
        forward_wheel_to_parent(h);
        h
    };

    let slider_cls = to_wide("msctls_trackbar32");
    let slider_hwnd = unsafe {
        let h = CreateWindowExW(
            0,
            slider_cls.as_ptr(),
            empty_w.as_ptr(),
            WS_CHILD | WS_VISIBLE,
            104,
            122,
            200,
            24,
            hwnd,
            IDC_FONT_SLIDER as HMENU,
            hinst,
            ptr::null(),
        );
        // Range 75..=250 percent, MAKELPARAM(min, max) in the lparam.
        SendMessageW(h, TBM_SETRANGE, 1, (((TEXT_SCALE_MAX * 100.0) as isize) << 16) | ((TEXT_SCALE_MIN * 100.0) as isize));
        SendMessageW(h, TBM_SETPAGESIZE, 0, 10);
        SendMessageW(h, TBM_SETPOS, 1, (text_scale * 100.0).round() as isize);
        forward_wheel_to_parent(h);
        h
    };

    let tiles = TileManager::new(
        Arc::clone(&client),
        exe_dir.join("cache").join("tiles"),
        hwnd as isize,
        WM_TILE_READY,
        !startup_offline,
    );
    let screenshots = ScreenshotCache::new(
        Arc::clone(&client),
        exe_dir.join("cache").join("screenshots"),
        hwnd as isize,
        WM_TILE_READY,
        !startup_offline,
    );

    let wl_cls = to_wide("GTAVIMapWishlistPopup");
    let wl_title = to_wide("Randy's Wish List");
    let wishlist_hwnd = unsafe {
        let wwc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wishlist_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: ptr::null_mut(),
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: wl_cls.as_ptr(),
        };
        RegisterClassW(&wwc);
        // Unowned + topmost when `wishlist_over_game` is set so minimizing the map
        // does not auto-hide the popup over borderless GTA VI.
        let wl_owner = if progress.wishlist_over_game { ptr::null_mut() } else { hwnd };
        CreateWindowExW(
            wishlist_window_ex_style(progress.wishlist_over_game),
            wl_cls.as_ptr(),
            wl_title.as_ptr(),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            288,
            64,
            wl_owner,
            ptr::null_mut(),
            hinst,
            ptr::null(),
        )
    };

    let mut rc = RECT { left: 0, top: 0, right: 1280, bottom: 800 };
    unsafe { GetClientRect(hwnd, &mut rc) };
    let update_slot = Arc::new(Mutex::new(None::<String>));
    let route_asi_slot = Arc::new(Mutex::new(None::<update::ReleaseAsset>));
    let startup_skipped_update = progress.skipped_update.clone();
    let startup_watch_exe = progress.watch_exe.clone();
    let startup_runner = progress.runner_dir.clone().map(PathBuf::from);

    let mut state = Box::new(AppState {
        hwnd,
        search_hwnd,
        slider_hwnd,
        dpi_scale,
        waypoints,
        font_regular,
        font_bold,
        font_small,
        edit_bg_brush,
        client: Arc::clone(&client),
        offline_forced,
        tiles,
        screenshots,
        precache: None,
        data: MapData::default(),
        pending_data: Arc::new(Mutex::new(None)),
        data_force_refresh: false,
        data_load_in_flight: false,
        data_loaded_at: None,
        loading_msg: load_warning
            .clone()
            .unwrap_or_else(|| "Starting...".into()),
        exe_dir,
        progress_path,
        progress,
        enabled_cats,
        enabled_cats_unset,
        parked_cats: HashSet::new(),
        prev_enabled_cats: None,
        sidebar_open: true,
        cam,
        canvas: PixelCanvas::new(),
        win_w: rc.right - rc.left,
        win_h: rc.bottom - rc.top,
        cat_found_counts: Vec::new(),
        collectible_found: 0,
        collectible_total: 0,
        search_text: String::new(),
        search_cursor: None,
        search_hidden_found: 0,
        list_scroll: 0,
        list_rows: Vec::new(),
        dragging: false,
        drag_moved: false,
        last_down_on_map: false,
        drag_start_x: 0,
        drag_start_y: 0,
        drag_last_x: 0,
        drag_last_y: 0,
        mouse_x: 0,
        mouse_y: 0,
        hovered_marker: None,
        hovered_wishlist: None,
        hovered_stack: 0,
        selected_marker: None,
        hovered_row: None,
        live: LiveTracker::with_config(startup_watch_exe, startup_runner),
        follow_player: false,
        auto_followed_session: false,
        install_targets: TargetReport::default(),
        update_slot: Arc::clone(&update_slot),
        route_asi_slot: Arc::clone(&route_asi_slot),
        route_asi_asset: None,
        mod_install_slot: Arc::new(Mutex::new(None)),
        mod_install_in_flight: false,
        pending_update: None,
        update_install_approved: false,
        pending_bulk_action: None,
        was_game_running: false,
        tip_step: None,
        tip_rect: None,
        save_bridge: Arc::new(Mutex::new(None)),
        save_crypto: Arc::new(Mutex::new(None)),
        pending_save_sync: Arc::new(Mutex::new(None)),
        last_synced_save: None,
        save_sync_in_flight: false,
        bridge_init_in_flight: false,
        bridge_init_recheck: false,
        save_sync_failed: None,
        save_summary: None,
        save_blocked: load_warning.is_some(),
        load_warning,
        trail: PlayerTrail::default(),
        show_trail: true,
        wishlist_hwnd,
        wishlist_popup_visible: false,
        wishlist_popup_hover_row: None,
        wishlist_save_ready: false,
        wishlist_save: WishlistSaveState::default(),
        wishlist_snoozed: HashSet::new(),
        wishlist_toggle_btn: None,
        compass_tween: None,
        compass_last_tick: None,
        aimed_marker: None,
        aimed_tick: 0,
        idle_trimmed: false,
        last_idle_trim: None,
        motion_clock: Instant::now(),
        motion_last_frame: None,
        motion_player_x: MotionTrack::new(false, 40.0, 0.002),
        motion_player_y: MotionTrack::new(false, 40.0, 0.002),
        motion_cam_yaw: MotionTrack::new(true, 0.35, 1e-5),
        smooth_player: None,
        smooth_cam_fwd: None,
        motion_animating: false,
        cached_occluded: false,
        occlusion_checked_at: None,
        frame_buffer: None,
        rows_rev: 0,
        rows_cache: None,
    });

    state
        .live
        .set_mod_done_ignore_before_ms(state.progress.mod_done_ignore_before_ms);
    let _ = state.live.write_fastest_gps_setting(state.progress.fastest_game_gps);
    state.live.poll();
    if let Some(ref p) = state.live.player.clone() {
        state.trail.record(p.u, p.v);
    }
    let player_live = state.live.player.is_some();
    if let Some(ref p) = state.live.player {
        state.auto_followed_session = true;
        state.follow_player = true;
        state.cam.center_u = p.u;
        state.cam.center_v = p.v;
        if state.cam.zoom < 13.5 {
            state.cam.zoom = 13.5;
        }
        state.cam.clamp();
    }
    state.tip_step = startup_tip_step(
        player_live,
        state.progress.seen_follow_tip,
        state.progress.seen_tips_v2,
        state.progress.open_count,
        state.progress.github_starred,
        state.progress.seen_star_reminder,
        state.progress.hide_star,
    );
    state.was_game_running = state.live.game_running;
    state.refresh_install_prompt();
    state.push_wishlist_cfg();
    state.save_progress();
    state.update_compass_rotation(None);
    state.layout_controls();
    state.start_data_load(false);
    let state_ptr = Box::into_raw(Box::new(RefCell::new(*state)));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        if !wishlist_hwnd.is_null() {
            SetWindowLongPtrW(wishlist_hwnd, GWLP_USERDATA, state_ptr as isize);
        }
        let update_slot_thread = Arc::clone(&update_slot);
        let route_asi_slot_thread = Arc::clone(&route_asi_slot);
        let update_client = Arc::clone(&client);
        if !startup_offline {
            if let Ok(exe_path) = std::env::current_exe() {
                let version = env!("CARGO_PKG_VERSION").to_string();
                let hwnd_val = hwnd as isize;
                std::thread::spawn(move || {
                    if let Ok((tag, route_asi)) = update::check_and_stage(
                        &update_client,
                        &exe_path,
                        &version,
                        startup_skipped_update.as_deref(),
                    ) {
                        let mut notify = false;
                        if let Some(tag) = tag {
                            *update_slot_thread.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(tag);
                            notify = true;
                        }
                        if let Some(asi) = route_asi {
                            *route_asi_slot_thread.lock().unwrap_or_else(|e| e.into_inner()) =
                                Some(asi);
                            notify = true;
                        }
                        if notify {
                            PostMessageW(hwnd_val as HWND, WM_UPDATE_READY, 0, 0);
                        }
                    }
                });
            }
        }
        // ~60 Hz logic/telemetry poll; live-follow frames are paced in the present loop below.
        SetTimer(hwnd, IDT_LIVE_POLL, 16, None);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let accel = ACCEL { fVirt: 1, key: VK_RETURN as u16, cmd: IDC_FIRST_RESULT as u16 };
        let accel_table = CreateAcceleratorTableW(&accel, 1);
        let cell = &*state_ptr;
        let mut msg = std::mem::zeroed::<MSG>();
        let mut paint_pending = false;
        let mut was_visible = true;
        let mut was_animating = false;
        let mut last_paint: Option<(Instant, Instant)> = None;
        'messages: loop {
            // Drain queued messages; WM_PAINT is coalesced into the paced repaint below.
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) > 0 {
                if msg.message == WM_QUIT {
                    break 'messages;
                }
                // Coalesce only the main window's WM_PAINT; child controls (search
                // box, font slider) must repaint through DispatchMessageW below.
                if msg.message == WM_PAINT && msg.hwnd == hwnd {
                    ValidateRect(hwnd, ptr::null());
                    paint_pending = true;
                    continue;
                }
                if !accel_table.is_null() && TranslateAcceleratorW(hwnd, accel_table, &msg) != 0 {
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let visible = match cell.try_borrow_mut() {
                Ok(mut state) => {
                    let v = state.visible_for_paint();
                    if !v {
                        state.reset_motion();
                    }
                    v
                }
                Err(_) => false,
            };
            if !visible {
                was_visible = false;
                was_animating = false;
                paint_pending = false;
                last_paint = None;
            } else {
                if !was_visible {
                    // Force a fresh frame when uncovered or unminimized (DWM may skip WM_PAINT).
                    was_visible = true;
                    paint_pending = true;
                    last_paint = None;
                }
                let focused = GetForegroundWindow() == hwnd;
                let now = Instant::now();
                let deadline = last_paint.map(|(s, e)| next_frame_deadline(s, e, focused));
                let due = deadline.is_none_or(|d| now >= d);
                if should_defer_paint(due, was_animating, paint_pending, focused) {
                    let wait_ms = deadline
                        .map_or(1, |d| d.saturating_duration_since(now).as_millis().clamp(1, 33) as u32);
                    MsgWaitForMultipleObjects(0, ptr::null(), 0, wait_ms, QS_ALLINPUT);
                    continue;
                }
                let animating = match cell.try_borrow_mut() {
                    Ok(mut state) => {
                        let animating = state.advance_smooth_motion();
                        if animating || paint_pending {
                            state.idle_trimmed = false;
                            state.invalidate();
                        }
                        animating
                    }
                    Err(_) => false,
                };
                was_animating = animating;
                if animating || paint_pending {
                    let paint_start = Instant::now();
                    paint_pending = false;
                    UpdateWindow(hwnd);
                    let paint_end = Instant::now();
                    last_paint = if animating || !focused {
                        Some((paint_start, paint_end))
                    } else {
                        None
                    };
                    continue;
                }
            }

            // While idle in the background, hand unused pages back so the game
            // keeps the RAM; foreground activity is never trimmed under the user.
            let now = Instant::now();
            let mut trim_now = false;
            if let Ok(mut state) = cell.try_borrow_mut() {
                if !state.idle_trimmed
                    && GetForegroundWindow() != hwnd
                    && state
                        .last_idle_trim
                        .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(30))
                {
                    state.idle_trimmed = true;
                    state.last_idle_trim = Some(now);
                    // Release transient render buffers while idle in the background; WM_PAINT rebuilds them on return.
                    state.frame_buffer = None;
                    state.rows_cache = None;
                    state.canvas.release_scratch();
                    state.tiles.trim_idle();
                    state.screenshots.release_cached();
                    trim_now = true;
                }
            }
            if trim_now {
                trim_working_set();
            }
            if WaitMessage() == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        if !accel_table.is_null() {
            DestroyAcceleratorTable(accel_table);
        }

        // Clear GWLP_USERDATA before freeing AppState so late messages cannot UAF.
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        // Clean up boxed state and GDI handles.
        let s = Box::from_raw(state_ptr).into_inner();
        DeleteObject(s.font_regular);
        DeleteObject(s.font_bold);
        DeleteObject(s.font_small);
        DeleteObject(s.edit_bg_brush);
    }
}

#[cfg(test)]
mod font_scale_tests {
    use super::*;
    use crate::waypoint::{waypoint_report_matches, waypoint_script, write_waypoint_request};

    #[test]
    fn sanitize_text_scale_clamps_and_defaults() {
        assert_eq!(UserProgress::sanitize_text_scale(1.0), 1.0);
        assert_eq!(UserProgress::sanitize_text_scale(0.0), 1.0);
        assert_eq!(UserProgress::sanitize_text_scale(-2.0), 1.0);
        assert_eq!(UserProgress::sanitize_text_scale(f32::NAN), 1.0);
        assert_eq!(UserProgress::sanitize_text_scale(f32::INFINITY), 1.0);
        assert_eq!(UserProgress::sanitize_text_scale(0.5), TEXT_SCALE_MIN);
        assert_eq!(UserProgress::sanitize_text_scale(9.0), TEXT_SCALE_MAX);
        assert_eq!(UserProgress::sanitize_text_scale(1.5), 1.5);
    }

    #[test]
    fn scaled_px_combines_text_and_dpi_scales() {
        assert_eq!(scaled_px(100, 1.0, 1.0), 100);
        assert_eq!(scaled_px(100, 1.0, 1.25), 125);
        assert_eq!(scaled_px(100, 2.0, 1.0), 200);
        assert_eq!(scaled_px(26, 0.75, 1.5), 29);
    }

    #[test]
    fn top_layout_at_full_scale_matches_the_original_rows() {
        let t = compute_top_layout(1.0);
        assert_eq!(t.edit_y, 30);
        assert_eq!(t.btn1_y, 62);
        assert_eq!(t.btn2_y, 92);
        assert_eq!(t.slider_y, 122);
        assert_eq!(t.progress_y, 154);
        assert_eq!(t.live_y, 178);
        assert_eq!(t.list_top, 206);
    }

    #[test]
    fn top_layout_grows_with_scale() {
        let small = compute_top_layout(0.75);
        let big = compute_top_layout(2.0);
        assert!(big.list_top > small.list_top);
        assert!(big.btn_h > small.btn_h);
        assert_eq!(big.btn_h, 48);
        assert_eq!(small.btn_h, 18);
    }

    #[test]
    fn text_scale_defaults_for_old_progress_files() {
        let p: UserProgress =
            serde_json::from_str(r#"{"collected":[],"enabled_categories":null}"#).unwrap();
        assert_eq!(p.text_scale, 1.0);
        assert_eq!(p.waypoint, None);
        assert!(!p.compass_rotate);
        let p: UserProgress =
            serde_json::from_str(r#"{"collected":[],"enabled_categories":null,"text_scale":1.75}"#)
                .unwrap();
        assert_eq!(p.text_scale, 1.75);
        let p: UserProgress = serde_json::from_str(
            r#"{"collected":[],"enabled_categories":null,"compass_rotate":true}"#,
        )
        .unwrap();
        assert!(p.compass_rotate);
    }

    #[test]
    fn marker_menu_label_marks_found_and_escapes_ampersands() {
        assert_eq!(
            marker_menu_label("B&G Ark Royal", "Collectible cards", true),
            "[x] B&&G Ark Royal (Collectible cards)"
        );
        assert_eq!(
            marker_menu_label("Pin", "Shops & services", false),
            "[ ] Pin (Shops && services)"
        );
    }

    #[test]
    fn loaded_status_message_puts_credit_and_warnings_before_qa() {
        let qa = LoadQa {
            cards_dropped: 7,
            cards_merged: 2,
            cards_moved: 43,
            snap_eligible: 3096,
            snap_matched: 2631,
        };
        let normal = loaded_status_message(9296, 64, qa, None, None);
        assert_eq!(
            normal,
            "Loaded 9296 pins (64 categories) · Data: Open GTA 6 Map (CC BY 4.0) · snap 2631/3096 · 7 dropped, 2 merged, 43 moved"
        );
        let warned = loaded_status_message(
            9296,
            64,
            qa,
            Some("native snap matched 0 pins for kind-a"),
            Some("progress backup used"),
        );
        let credit = warned.find("Data: Open GTA 6 Map (CC BY 4.0)").unwrap();
        let warning = warned.find("WARNING: native snap matched 0 pins for kind-a").unwrap();
        let save = warned.find("progress backup used").unwrap();
        let counts = warned.find("snap 2631/3096").unwrap();
        assert!(credit < warning && warning < save && save < counts, "{warned}");
    }

    #[test]
    fn status_left_rect_keeps_default_split_until_text_needs_room() {
        assert_eq!(status_left_rect_right(1280, 120), 760);
        assert_eq!(status_left_rect_right(1280, 720), 760);
        assert_eq!(status_left_rect_right(1280, 900), 918);
        assert_eq!(status_left_rect_right(1280, 5000), 1270);
        assert_eq!(status_left_rect_right(200, 500), 190);
    }

    #[test]
    fn waypoint_script_carries_the_clicked_coords() {
        let s = waypoint_script(-1234.56, 789.04, false);
        assert!(s.contains("local ENABLED = true"), "{s}");
        assert!(s.contains("local CLEAR_WAYPOINT = false"), "{s}");
        assert!(s.contains("local WAYPOINT_X = -1234.6"), "{s}");
        assert!(s.contains("local WAYPOINT_Y = 789.0"), "{s}");
        assert!(s.contains("HUD::_SET_NEW_WAYPOINT_AT_COORD"), "{s}");
        assert!(s.contains("\"f32,f32,f32,i32->\""), "{s}");
        let clear = waypoint_script(0.0, 0.0, true);
        assert!(clear.contains("local CLEAR_WAYPOINT = true"), "{clear}");
        assert!(clear.contains("MAP::_CLEAR_ACTIVE_WAYPOINTS"), "{clear}");
    }

    #[test]
    fn waypoint_request_writes_and_rewrites_the_bridge_file() {
        let dir = std::env::temp_dir().join(format!("gtavimap-wp-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gtavimap_waypoint.luau");
        write_waypoint_request(&path, 100.0, -200.0, false).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(first.contains("local WAYPOINT_X = 100.0"), "{first}");
        write_waypoint_request(&path, 300.0, -400.0, false).unwrap();
        let second = std::fs::read_to_string(&path).unwrap();
        assert!(second.contains("local WAYPOINT_X = 300.0"), "{second}");
        assert!(second.contains("local WAYPOINT_Y = -400.0"), "{second}");
        assert_ne!(first, second, "each request carries a fresh REQ_ID");
        assert!(write_waypoint_request(&path, f64::NAN, 0.0, false).is_err());
        assert!(write_waypoint_request(&path, f64::INFINITY, 0.0, false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compass_target_follows_only_when_enabled_and_following() {
        let east = Some((1.0, 0.0));
        assert_eq!(compass_target(false, true, east, 0.7), 0.0);
        assert_eq!(compass_target(true, false, east, 0.7), 0.7);
        assert_eq!(
            compass_target(true, true, east, 0.0),
            -std::f64::consts::FRAC_PI_2
        );
        assert_eq!(compass_target(true, true, None, 0.7), 0.0);
    }

    #[test]
    fn compass_smoothing_tweens_heading_updates_at_constant_speed() {
        let target = -std::f64::consts::FRAC_PI_2;
        // First 35 ms of a 140 ms tween covers a quarter of the turn, not a snap.
        let (r1, tw1) = step_compass_rotation(0.0, target, 0.035, None);
        assert!((r1 - target * 0.25).abs() < 1e-12, "r1={r1}");
        let tw1 = tw1.expect("tween should be active");
        assert!((tw1.remaining - 0.105).abs() < 1e-12);
        // Finishing the remaining 105 ms lands exactly on the target and clears the tween.
        let (r2, tw2) = step_compass_rotation(r1, target, 0.105, Some(tw1));
        assert_eq!(r2, target);
        assert!(tw2.is_none());
        // A retarget mid-tween restarts from the displayed angle over a full interval
        // at the same speed (1.37 / 0.14 rad/s): current + new_delta * 0.035 / 0.14.
        let (r, tw) = step_compass_rotation(0.0, 1.37, 0.035, None);
        let tw = tw.unwrap();
        assert!((r - 0.25 * 1.37).abs() < 1e-12);
        let new_target = 1.37 + 0.14 * 0.2;
        let (r2, tw2) = step_compass_rotation(r, new_target, 0.035, Some(tw));
        let expected = r + (new_target - r) * 0.25;
        assert!((r2 - expected).abs() < 1e-12, "r2={r2}");
        assert!((tw2.unwrap().remaining - 0.105).abs() < 1e-12);
        // Equal time slices move the same angular distance (constant speed).
        let (a, twa) = step_compass_rotation(0.0, 1.0, 0.035, None);
        let (b, twb) = step_compass_rotation(a, 1.0, 0.035, twa);
        let (c, _) = step_compass_rotation(b, 1.0, 0.035, twb);
        assert!(((b - a) - (c - b)).abs() < 1e-12);
        // Turns across the +/-pi seam take the short way around and actually wrap.
        let (wrapped, _) = step_compass_rotation(3.1, -3.1, 0.105, None);
        assert!((wrapped + 3.1207963267948966).abs() < 1e-9, "wrapped={wrapped}");
        // Zero/invalid frame times do not skip ahead; the tween waits for a clock tick.
        let (held, tw) = step_compass_rotation(0.5, 1.0, 0.0, None);
        assert_eq!(held, 0.5);
        let (held, tw) = step_compass_rotation(0.5, 1.0, f64::NAN, tw);
        assert_eq!(held, 0.5);
        assert!(tw.is_some());
        let (done, tw) = step_compass_rotation(held, 1.0, 0.14, tw);
        assert_eq!(done, 1.0);
        assert!(tw.is_none());
    }

    #[test]
    fn motion_track_predicts_between_60hz_game_steps_at_144hz() {
        let mut track = MotionTrack::new(true, 0.35, 1e-5);
        let rate = 1.5f64; // rad/s camera turn
        let dt_read = 1.0 / 144.0;
        let mut max_step_ratio = 0.0f64;
        let mut min_step_ratio = f64::INFINITY;
        let mut prev = 0.0;
        let mut settled = true;
        // 0.5 s of a steady turn: game memory changes every 1/60 s, read at 144 Hz.
        for i in 0..72 {
            let now = i as f64 * dt_read;
            let game_t = (now * 60.0).floor() / 60.0;
            let raw = wrap_angle(rate * game_t);
            track.sample(now, raw);
            let (shown, s) = track.predict(now, 20.0, 0.01, 2e-4);
            settled = s;
            if i >= 36 {
                let ideal = rate * dt_read;
                let ratio = (shown - prev) / ideal;
                max_step_ratio = max_step_ratio.max(ratio);
                min_step_ratio = min_step_ratio.min(ratio);
            }
            prev = shown;
        }
        assert!(!settled, "steady turn must keep animating");
        assert!(max_step_ratio < 1.4, "max step ratio {max_step_ratio}");
        assert!(min_step_ratio > 0.6, "min step ratio {min_step_ratio}");

        // Position track: stepped 2 m/s walk at 60 Hz predicted at 60 Hz reads.
        let mut x = MotionTrack::new(false, 40.0, 0.002);
        let mut shown_x = 0.0;
        for i in 0..200 {
            let now = 0.5 + i as f64 / 60.0;
            let raw = 10.0 + 2.0 * ((now - 0.5) * 60.0).floor() / 60.0;
            x.sample(now, raw);
            shown_x = x.predict(now, 250.0, 0.05, 0.002).0;
        }
        let expected = 10.0 + 2.0 * 199.0 / 60.0;
        assert!((shown_x - expected).abs() < 0.1, "shown_x {shown_x} expected {expected}");
    }

    #[test]
    fn motion_track_handles_angle_wrap_stops_and_snaps() {
        let mut yaw = MotionTrack::new(true, 0.35, 1e-5);
        let mut shown = 0.0;
        let last_i = 119;
        for i in 0..=last_i {
            let now = i as f64 / 144.0;
            let game_t = (now * 60.0).floor() / 60.0;
            let raw = wrap_angle(3.0 + 9.0 * game_t);
            yaw.sample(now, raw);
            shown = yaw.predict(now, 20.0, 0.01, 2e-4).0;
        }
        let base = 3.0 + 9.0 * ((last_i as f64 / 144.0 * 60.0).floor() / 60.0);
        // Crossing +/-pi stays continuous in unwrapped space (no 2*pi jump);
        // the display sits near the latest game value with smoothing/prediction offset.
        assert!(shown > 3.5 && (shown - base).abs() < 0.3, "shown {shown} base {base}");

        // Once the game stops updating, the slope decays and the track settles.
        let last_raw = wrap_angle(base);
        let mut settled = false;
        for j in 1..=90 {
            let now = last_i as f64 / 144.0 + j as f64 / 144.0;
            yaw.sample(now, last_raw);
            let (v, s) = yaw.predict(now, 20.0, 0.01, 2e-4);
            shown = v;
            settled = s;
        }
        assert!(settled, "stopped camera must settle");
        assert!((shown - base).abs() < 2e-4, "settled at {shown}, expected {base}");

        // A camera cut (> snap step) jumps straight to the new heading.
        let cut_raw = 1.0;
        assert!(yaw.sample(2.0, cut_raw));
        let (after, _) = yaw.predict(2.0, 20.0, 0.01, 2e-4);
        let cut_unwrapped = base + shortest_angle_delta(last_raw, cut_raw);
        assert!((after - cut_unwrapped).abs() < 1e-9, "cut snaps: {after} vs {cut_unwrapped}");

        // Player position teleport snaps the same way.
        let mut px = MotionTrack::new(false, 40.0, 0.002);
        px.sample(0.0, 100.0);
        px.sample(0.01, 100.1);
        px.sample(0.02, 250.0);
        let (v, _) = px.predict(0.02, 250.0, 0.05, 0.002);
        assert!((v - 250.0).abs() < 1e-9, "teleport snaps: {v}");
    }

    #[test]
    fn waypoint_reports_match_with_one_metre_rounding_tolerance() {
        assert!(waypoint_report_matches(None, None));
        assert!(!waypoint_report_matches(None, Some((0.0, 0.0))));
        assert!(!waypoint_report_matches(Some((0.0, 0.0)), None));
        assert!(waypoint_report_matches(Some((10.0, -20.0)), Some((10.8, -20.9))));
        assert!(!waypoint_report_matches(Some((10.0, -20.0)), Some((11.1, -20.0))));
        assert!(!waypoint_report_matches(Some((10.0, -20.0)), Some((10.0, -18.9))));
    }

    #[test]
    fn map_buttons_stay_inline_when_wide_and_wrap_when_narrow() {
        let wide = compute_map_buttons(336, 1280, 1.0, 1.0, true, false, true, true, "Fastest GPS");
        assert_eq!(wide.map(|b| b.id), [
            BTN_TOGGLE_SIDEBAR,
            BTN_FOLLOW,
            BTN_TRAIL,
            BTN_NEAREST,
            BTN_AUTO_OPEN,
            BTN_AIM_MODE,
            BTN_FASTEST_GPS,
            BTN_GITHUB_STAR,
        ]);
        // All 8 fit on the first row at 1280px with a 336px sidebar.
        assert!(wide.iter().all(|b| b.y == 8));
        assert_eq!(wide[0].x, 344);
        assert_eq!(wide[1].x, 344 + 28 + 6);
        assert_eq!(wide[5].x, wide[4].x + wide[4].w + 4);

        // Narrow map forces wrapping onto a second row aligned with mx + margin.
        let narrow = compute_map_buttons(336, 600, 1.0, 1.0, false, true, false, false, "Fastest GPS");
        assert_eq!(narrow[0].label, ">");
        assert_eq!(narrow[1].label, "Following");
        assert_eq!(narrow[2].label, "Trail off");
        assert_eq!(narrow[5].label, "Player \u{25BE}");
        assert_eq!(narrow[2].y, 8);
        assert_eq!(narrow[3].x, 344);
        assert_eq!(narrow[3].y, 8 + 28 + 8);
    }

    #[test]
    fn save_summary_text_formats_percent_and_counts() {
        let summary = SaveSummary {
            completion_pct: 49.5,
            matched_pins: 123,
            discovery_count: 224,
            gang_cleared_count: 11,
            discovered_vehicles_count: 114,
        };
        assert_eq!(
            save_summary_text(&summary),
            "Save 49.5% \u{00b7} pins 123 \u{00b7} locations 224 \u{00b7} gang cleared 11 \u{00b7} vehicles 114"
        );
    }

    #[test]
    fn loword_hiword_extract_signed_client_coordinates() {
        let packed = ((1234isize) << 16) | 0xFFFF;
        assert_eq!(loword_i16(packed), -1);
        assert_eq!(hiword_i16(packed), 1234);
        let negative_y = ((-5isize) << 16) | 42;
        assert_eq!(loword_i16(negative_y), 42);
        assert_eq!(hiword_i16(negative_y), -5);
    }

    #[test]
    fn hit_rect_includes_edges_and_excludes_outside() {
        let b = BtnRect { id: 1, x: 10, y: 20, w: 30, h: 10, label: "x" };
        assert!(hit_rect(b, 10, 20));
        assert!(hit_rect(b, 39, 29));
        assert!(hit_rect(b, 25, 25));
        assert!(!hit_rect(b, 9, 20));
        assert!(!hit_rect(b, 10, 19));
        assert!(!hit_rect(b, 40, 20));
        assert!(!hit_rect(b, 10, 30));
    }

    #[test]
    fn top_layout_is_ordered_and_monotonic_for_every_text_scale() {
        let scales = [TEXT_SCALE_MIN, 0.75, 1.0, 1.25, 1.75, 2.0, 2.5, TEXT_SCALE_MAX];
        let mut prev_list_top = 0;
        for &scale in &scales {
            let t = compute_top_layout(scale);
            assert!(t.title_y >= 0 && t.title_h > 0 && t.edit_h > 0 && t.btn_h > 0);
            assert!(t.title_y < t.edit_y && t.edit_y < t.btn1_y);
            assert!(t.btn1_y < t.btn2_y && t.btn2_y < t.slider_y);
            assert!(t.slider_y < t.progress_y && t.progress_y < t.live_y);
            assert!(t.live_y < t.list_top);
            assert!(t.list_top >= prev_list_top);
            prev_list_top = t.list_top;
        }
        let max = compute_top_layout(2.5);
        assert_eq!(max.list_top, 515);
        assert_eq!(max.btn_h, 60);
    }

    #[test]
    fn map_buttons_labels_scale_and_unique_ids() {
        let btns = compute_map_buttons(100, 4000, 1.5, 1.0, false, true, false, false, "Fastest GPS");
        assert_eq!(btns.map(|b| b.label), [
            ">",
            "Following",
            "Trail off",
            "Nearest (N)",
            "Auto-open (A)",
            "Player \u{25BE}",
            "Fastest GPS",
            "",
        ]);
        let ids: HashSet<u32> = btns.iter().map(|b| b.id).collect();
        assert_eq!(ids.len(), btns.len());
        assert!(btns.iter().all(|b| b.w > 0 && b.h > 0 && b.x >= 0 && b.y >= 0));
        // scaled_px(8, 1.5, 1.0) = 12; the toggle button is 42 px tall/wide.
        assert_eq!(btns[0].x, 112);
        assert_eq!(btns[0].y, 12);
        assert_eq!((btns[0].w, btns[0].h), (42, 42));
        assert_eq!(btns[1].x, 112 + 42 + 9);
        assert_eq!(btns[1].w, 126);
    }

    #[test]
    fn compass_target_covers_cardinals_and_freeze_states() {
        let pi = std::f64::consts::PI;
        assert_eq!(compass_target(true, true, Some((0.0, 1.0)), 0.5), 0.0);
        assert!((compass_target(true, true, Some((-1.0, 0.0)), 0.0) - pi / 2.0).abs() < 1e-12);
        assert!((compass_target(true, true, Some((0.0, -1.0)), 0.0).abs() - pi).abs() < 1e-12);
        assert!((compass_target(true, true, Some((1.0, 1.0)), 0.0) + pi / 4.0).abs() < 1e-12);
        assert_eq!(compass_target(false, true, Some((0.0, 1.0)), 1.2), 0.0);
        assert_eq!(compass_target(false, false, None, 1.2), 0.0);
        assert_eq!(compass_target(true, false, Some((0.0, 1.0)), -0.7), -0.7);
        assert_eq!(compass_target(true, true, None, 2.0), 0.0);
    }

    #[test]
    fn wrap_angle_and_shortest_delta_stay_in_range() {
        let pi = std::f64::consts::PI;
        let tau = std::f64::consts::TAU;
        for v in [-20.0, -2.0 * pi, -3.2, -pi, 0.0, pi, 3.2, 2.0 * pi, 20.0] {
            let w = wrap_angle(v);
            assert!((-pi..pi).contains(&w), "wrap({v})={w}");
            assert!((((w - v) / tau).round() * tau - (w - v)).abs() < 1e-9);
        }
        for a in [-7.0, -1.0, 0.0, 1.0, 7.0] {
            for b in [-7.0, 0.5, 7.0] {
                let d = shortest_angle_delta(a, b);
                assert!(d.abs() <= pi + 1e-12);
                assert!((wrap_angle(a + d) - wrap_angle(b)).abs() < 1e-12);
            }
        }
        assert!((shortest_angle_delta(3.1, -3.1) - (tau - 6.2)).abs() < 1e-12);
        assert!((shortest_angle_delta(-3.1, 3.1) + (tau - 6.2)).abs() < 1e-12);
    }

    #[test]
    fn main_to_wide_terminates_and_mod_assets_keep_required_contracts() {
        assert_eq!(to_wide(""), vec![0u16]);
        let w = to_wide("Aé");
        assert_eq!(w.last().copied(), Some(0));
        assert_eq!(&w[..w.len() - 1], "Aé".encode_utf16().collect::<Vec<_>>().as_slice());

        let waypoint = include_str!("../mod/gtavimap_waypoint.luau");
        assert!(waypoint.contains("local ENABLED = false"));
        assert!(waypoint.contains("MAP::_CLEAR_ACTIVE_WAYPOINTS"));
        assert!(waypoint.contains("HUD::_SET_NEW_WAYPOINT_AT_COORD"));
        let sync = include_str!("../mod/gtavimap_sync.luau");
        assert!(sync.contains("vise.storage.set(\"done_json\""));
        assert!(sync.contains("vise.storage.set(\"cam_yaw\""));
        assert!(sync.contains("vise.storage.set(\"waypoint\""));
        assert!(sync.contains("CAM_WRITE_INTERVAL = 0.1"));
        assert!(sync.contains("WP_POLL_INTERVAL = 0.25"));
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;
    use crate::data::{Category, CategoryPreset, Marker};
    use crate::live::{LivePickup, SaveInfo};
    use crate::prompts::{CardRect, PromptKind};
    use crate::save::CryptoParams;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use windows_sys::Win32::System::Threading::{GetGuiResources, GR_GDIOBJECTS};

    fn prompt_center(rect: CardRect) -> (i32, i32) {
        (rect.x + rect.w / 2, rect.y + rect.h / 2)
    }

    fn click_prompt_button(
        st: &mut AppState,
        kind: PromptKind,
        button: usize,
        right_click: bool,
    ) -> ClickAction {
        let cards = st.prompt_layout(|_, _, _| 0);
        let card = cards.iter().find(|c| c.kind == kind).expect("prompt card layout");
        let (x, y) = prompt_center(card.buttons[button].rect);
        st.handle_click_with_cards(x, y, right_click, &cards)
    }

    fn set_found(st: &mut AppState, keys: &[&str]) {
        st.progress.found = found::FoundLedger::default();
        for key in keys {
            st.progress.found.mark_found(key);
        }
    }

    fn clear_found(st: &mut AppState) {
        st.progress.found = found::FoundLedger::default();
    }

    fn mark_found(st: &mut AppState, key: &str) {
        st.progress.found.mark_found(key);
    }

    fn found_keys(st: &AppState) -> HashSet<String> {
        st.progress.found.collected().clone()
    }

    fn test_state(id: &str) -> AppState {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gtavimap_state_{}_{}_{}",
            std::process::id(),
            id,
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let client = Arc::new(HttpClient::new().expect("WinHTTP session"));
        let tiles = TileManager::test_new_with_tiles(Vec::new());
        let screenshots = ScreenshotCache::test_new_with_shots(Vec::new());
        let mut progress = UserProgress::default();
        progress.seen_tips_v2 = true;
        progress.open_count = 1;
        progress.declined_mod_install = true;
        progress.declined_mod_version = Some(env!("CARGO_PKG_VERSION").to_string());
        progress.onboarding_rev = ONBOARDING_REV;
        progress.fastest_game_gps = false;
        progress.fastest_gps_default_migrated = true;
        progress.wishlist_radar_prompted = true;
        progress.aim_with_player = true;        AppState {
            hwnd: 1 as HWND,
            search_hwnd: std::ptr::null_mut(),
            slider_hwnd: std::ptr::null_mut(),
            dpi_scale: 1.0,
            waypoints: WaypointExchange::new(None),
            font_regular: std::ptr::null_mut(),
            font_bold: std::ptr::null_mut(),
            font_small: std::ptr::null_mut(),
            edit_bg_brush: std::ptr::null_mut(),
            client,
            offline_forced: false,
            tiles,
            screenshots,
            precache: None,
            data: MapData::default(),
            pending_data: Arc::new(Mutex::new(None)),
            data_force_refresh: false,
            data_load_in_flight: false,
            data_loaded_at: None,
            loading_msg: String::new(),
            exe_dir: dir.clone(),
            progress_path: dir.join("progress.json"),
            progress,
            enabled_cats: HashSet::new(),
            parked_cats: HashSet::new(),
            prev_enabled_cats: None,
            sidebar_open: true,
            cam: Camera::default(),
            canvas: PixelCanvas::new(),
            win_w: 1280,
            win_h: 800,
            cat_found_counts: Vec::new(),
            collectible_found: 0,
            collectible_total: 0,
            search_text: String::new(),
            search_cursor: None,
            search_hidden_found: 0,
            list_scroll: 0,
            list_rows: Vec::new(),
            dragging: false,
            drag_moved: false,
            last_down_on_map: false,
            drag_start_x: 0,
            drag_start_y: 0,
            drag_last_x: 0,
            drag_last_y: 0,
            mouse_x: 0,
            mouse_y: 0,
            hovered_marker: None,
            hovered_wishlist: None,
            hovered_stack: 0,
            selected_marker: None,
            hovered_row: None,
            live: LiveTracker::new(),
            follow_player: false,
            auto_followed_session: false,
            install_targets: TargetReport::default(),
            update_slot: Arc::new(Mutex::new(None)),
            route_asi_slot: Arc::new(Mutex::new(None)),
            route_asi_asset: None,
            mod_install_slot: Arc::new(Mutex::new(None)),
            mod_install_in_flight: false,
            pending_update: None,
            update_install_approved: false,
            pending_bulk_action: None,
            was_game_running: false,
            tip_step: None,
            tip_rect: None,
            save_bridge: Arc::new(Mutex::new(None)),
            save_crypto: Arc::new(Mutex::new(None)),
            pending_save_sync: Arc::new(Mutex::new(None)),
            last_synced_save: None,
            save_sync_in_flight: false,
            bridge_init_in_flight: false,
            bridge_init_recheck: false,
            save_sync_failed: None,
            save_summary: None,
            save_blocked: false,
            load_warning: None,
            enabled_cats_unset: false,
            trail: PlayerTrail::default(),
            show_trail: true,
            wishlist_hwnd: ptr::null_mut(),
            wishlist_popup_visible: false,
            wishlist_popup_hover_row: None,
            wishlist_save_ready: true,
            wishlist_save: WishlistSaveState::default(),
            wishlist_snoozed: HashSet::new(),
            wishlist_toggle_btn: None,
            compass_tween: None,
            compass_last_tick: None,
            aimed_marker: None,
            aimed_tick: 0,
            idle_trimmed: false,
            last_idle_trim: None,
            motion_clock: Instant::now(),
            motion_last_frame: None,
            motion_player_x: MotionTrack::new(false, 40.0, 0.002),
            motion_player_y: MotionTrack::new(false, 40.0, 0.002),
            motion_cam_yaw: MotionTrack::new(true, 0.35, 1e-5),
            smooth_player: None,
            smooth_cam_fwd: None,
            motion_animating: false,
            cached_occluded: false,
            occlusion_checked_at: None,
            frame_buffer: None,
            rows_rev: 0,
            rows_cache: None,
        }
    }

    fn category(key: &str, group: &str, collectible: bool, marker_indices: Vec<usize>) -> Category {
        Category {
            key: key.into(),
            name: key.into(),
            group: group.into(),
            collectible,
            pays_money: false,
            reward: "",
            unlock_note: "",
            color_rgb: 0,
            marker_indices,
        }
    }

    fn marker(key: &str, cat_idx: usize, u: f64, v: f64) -> Marker {
        Marker {
            key: key.into(),
            cat_idx,
            name: key.into(),
            area: String::new(),
            desc: String::new(),
            screenshot: String::new(),
            rng_warning: false,
            pays_money: false,
            spawn_mode: data::SpawnMode::Any,
            game_x: 0.0,
            game_y: 0.0,
            u,
            v,
        }
    }

    #[test]
    fn compass_rotation_snaps_direct_camera_and_tweens_mod_fallback() {
        let mut st = test_state("compass");
        let pi = std::f64::consts::PI;
        st.progress.compass_rotate = true;
        st.follow_player = true;
        st.progress.aim_with_player = false;
        st.live.player = Some(LivePlayer {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            fwd_x: 1.0,
            fwd_y: 0.0,
            u: 0.5,
            v: 0.5,
        });
        // Mod cam_yaw fallback (10 Hz): tween at constant speed, not a snap.
        st.live.cam_fwd = Some((1.0, 0.0));
        st.live.cam_fwd_direct = false;
        st.cam.rotation = 0.0;
        assert!(st.update_compass_rotation(Some(0.035)));
        assert!((st.cam.rotation + pi / 8.0).abs() < 1e-12, "{}", st.cam.rotation);
        assert!(st.compass_tween.is_some());
        // dt = None (toggle/startup) snaps straight to the target.
        st.cam.rotation = 0.0;
        st.compass_tween = None;
        assert!(st.update_compass_rotation(None));
        assert!((st.cam.rotation + pi / 2.0).abs() < 1e-12);
        assert!(st.compass_tween.is_none());
        // Direct 60 Hz camera memory snaps even when a frame dt is supplied.
        st.cam.rotation = 0.0;
        st.live.cam_fwd_direct = true;
        st.live.cam_fwd = Some((0.0, -1.0));
        let expected = compass_target(true, true, Some((0.0, -1.0)), 0.0);
        assert!(st.update_compass_rotation(Some(0.016)));
        assert_eq!(st.cam.rotation, expected);
        assert!(st.compass_tween.is_none());
        // Player-aim mode ignores the direct camera flag and tweens player heading.
        st.progress.aim_with_player = true;
        st.cam.rotation = 0.0;
        let east = heading_rotation(1.0, 0.0);
        assert!(st.update_compass_rotation(Some(0.035)));
        assert!((st.cam.rotation - east * 0.25).abs() < 1e-12);
        assert!(st.compass_tween.is_some());
        // Compass off resets north-up immediately.
        st.progress.compass_rotate = false;
        assert!(st.update_compass_rotation(Some(0.016)));
        assert_eq!(st.cam.rotation, 0.0);
        assert!(st.compass_tween.is_none());
        // Compass on with Follow off freezes at the current heading.
        st.progress.compass_rotate = true;
        st.follow_player = false;
        st.cam.rotation = 0.7;
        st.compass_tween = None;
        assert!(!st.update_compass_rotation(Some(0.016)));
        assert_eq!(st.cam.rotation, 0.7);
        assert!(st.compass_tween.is_none());
        // Compass on + Following without a live player falls back north-up.
        st.follow_player = true;
        st.live.player = None;
        st.live.cam_fwd_direct = true;
        assert!(st.update_compass_rotation(Some(0.016)));
        assert_eq!(st.cam.rotation, 0.0);
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn app_state_marker_filters_routes_layout_and_hit_testing() {
        let mut st = test_state("features");
        st.cam.center_u = 0.5;
        st.cam.center_v = 0.5;
        st.cam.zoom = 10.0;
        st.cam.rotation = 0.0;
        st.data = MapData {
            categories: vec![
                category("card", "Collectibles", true, vec![0, 1]),
                category("shop", "Places", false, vec![2]),
            ],
            markers: vec![
                marker("m0", 0, 0.5, 0.5),
                marker("m1", 0, 0.5, 0.5),
                marker("m2", 1, 0.5, 0.5),
            ],
            ..MapData::default()
        };
        st.enabled_cats = ["card", "shop"].into_iter().map(String::from).collect();
        set_found(&mut st, &["m0", "m2"]);

        // Hide Found hides collected collectibles, keeps permanent places, and
        // leaves the selected pin visible. Category filter gates everything.
        st.progress.hide_collected = true;
        assert!(!st.marker_visible(0));
        assert!(st.marker_visible(1));
        assert!(st.marker_visible(2));
        assert!(!st.marker_visible(3));
        assert!(!st.marker_visible(usize::MAX));
        st.selected_marker = Some(0);
        assert!(st.marker_visible(0));
        st.selected_marker = None;
        st.enabled_cats.remove("card");
        assert!(!st.marker_visible(1));
        assert!(st.marker_visible(2));
        st.enabled_cats.insert("card".into());

        st.recompute_found_counts();
        assert_eq!(st.collectible_counts(), (1, 2));
        assert_eq!(st.cat_found_counts, vec![1, 1]);

        // Default layout at 1280x800, text scale 1.0, DPI 1.0.
        st.progress.hide_collected = false;
        assert_eq!(st.sidebar_w(), 336);
        assert_eq!(st.map_rect(), (336, 0, 944, 774));
        assert_eq!(st.row_height(), 26);
        assert_eq!(st.status_height(), 26);
        assert_eq!(st.slider_rect(), (78, 122, 250, 24));
        let btns = st.sidebar_buttons();
        assert_eq!(
            btns.map(|b| b.label),
            [
                "Collectibles",
                "All",
                "None",
                "Presets \u{25BE}",
                "Hide Found",
                "Night Map",
                "Refresh"
            ]
        );
        assert!(btns.iter().all(|b| b.x >= 0 && b.y >= 0 && b.w > 0 && b.h > 0 && b.x + b.w <= 336));
        st.progress.hide_collected = true;
        st.progress.night_mode = true;
        let toggled = st.sidebar_buttons();
        assert_eq!(toggled[4].label, "Show Found");
        assert_eq!(toggled[5].label, "Day Map");

        // Narrow windows keep at least 200 px of map and a 40 px slider floor.
        st.win_w = 400;
        assert_eq!(st.sidebar_w(), 200);
        assert_eq!(st.map_rect(), (200, 0, 200, 774));
        assert_eq!(st.slider_rect(), (78, 122, 114, 24));
        st.win_w = 100;
        assert_eq!(st.sidebar_w(), 0);
        assert_eq!(st.slider_rect().2, 40);
        st.win_w = 1280;
        st.sidebar_open = false;
        assert_eq!(st.sidebar_w(), 0);
        assert_eq!(st.map_rect(), (0, 0, 1280, 774));
        st.sidebar_open = true;

        // Aim direction: camera when aim_camera and camera vector exist, else player.
        let p = LivePlayer {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            fwd_x: 0.3,
            fwd_y: 0.4,
            u: 0.5,
            v: 0.5,
        };
        st.live.cam_fwd = Some((0.0, 1.0));
        st.progress.aim_with_player = false;
        assert_eq!(st.aim_dir(&p), (0.0, 1.0));
        st.live.cam_fwd = None;
        assert_eq!(st.aim_dir(&p), (0.3, 0.4));
        st.live.cam_fwd = Some((1.0, 0.0));
        st.progress.aim_with_player = true;
        assert_eq!(st.aim_dir(&p), (0.3, 0.4));

        // Custom pin route text only appears at 2+ pins.
        st.progress.custom_pins = vec![CustomPin { u: 0.0, v: 0.0, label: "Pin 1".into() }];
        assert_eq!(st.route_points(), vec![(0.0, 0.0)]);
        assert_eq!(st.route_text(), "");
        st.progress.custom_pins.push(CustomPin { u: 0.1, v: 0.0, label: "Pin 2".into() });
        let dist = route_distance_m(&st.route_points());
        assert_eq!(st.route_text(), format!("{} across 2 pins", format_distance(dist)));

        // Hit testing: overlapping markers ordered by distance then index,
        // filtered by visibility, and out-of-map/sidebar clicks return nothing.
        st.progress.hide_collected = false;
        let (mx, my, mw, mh) = st.map_rect();
        let (sx, sy) = st.cam.uv_to_viewport(0.5, 0.5, mw as f64, mh as f64);
        let hx = mx + sx.round() as i32;
        let hy = my + sy.round() as i32;
        assert_eq!(st.markers_at(hx, hy), vec![0, 1, 2]);
        assert!(st.markers_at(mx - 1, hy).is_empty());
        assert!(st.markers_at(hx, st.win_h).is_empty());
        st.enabled_cats.remove("shop");
        assert_eq!(st.markers_at(hx, hy), vec![0, 1]);
        st.enabled_cats.insert("shop".into());
        st.progress.hide_collected = true;
        assert_eq!(st.markers_at(hx, hy), vec![1, 2]);
        st.selected_marker = Some(0);
        assert_eq!(st.markers_at(hx, hy), vec![0, 1, 2]);

        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    fn center_btn(b: BtnRect) -> (i32, i32) {
        (b.x + b.w / 2, b.y + b.h / 2)
    }

    fn row_tags(rows: &[ListRow]) -> Vec<(bool, usize)> {
        rows.iter()
            .filter_map(|r| match r {
                ListRow::Section(_) => None,
                ListRow::Category(i) => Some((true, *i)),
                ListRow::Marker(h) => Some((false, h.idx)),
            })
            .collect()
    }

    #[test]
    fn update_aimed_tracks_auto_open_heading_and_filters() {
        let mut st = test_state("aimed");
        st.follow_player = true;
        st.progress.auto_open = true;
        st.progress.aim_with_player = true;
        st.enabled_cats = ["card"].into_iter().map(String::from).collect();
        let mut m0 = marker("ahead", 0, 0.5, 0.5);
        m0.game_x = 10.0;
        m0.game_y = 100.0;
        m0.name = "Ahead Pin".into();
        let mut m1 = marker("behind", 0, 0.51, 0.5);
        m1.game_x = 0.0;
        m1.game_y = -100.0;
        let mut m2 = marker("disabled", 1, 0.52, 0.5);
        m2.game_x = 0.0;
        m2.game_y = 50.0;
        st.data = MapData {
            categories: vec![
                category("card", "Collectibles", true, vec![0, 1]),
                category("off", "Collectibles", true, vec![2]),
            ],
            markers: vec![m0, m1, m2],
            ..MapData::default()
        };
        let p = LivePlayer {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            fwd_x: 0.0,
            fwd_y: 1.0,
            u: 0.5,
            v: 0.5,
        };
        st.live.player = Some(p.clone());
        assert!(st.update_aimed());
        assert_eq!(st.aimed_marker, Some(0));
        assert!(!st.update_aimed(), "unchanged aimed marker returns false");

        // Hiding the found aimed pin clears it; un-hiding restores it.
        st.progress.hide_collected = true;
        mark_found(&mut st, "ahead");
        assert!(st.update_aimed());
        assert_eq!(st.aimed_marker, None);
        st.progress.hide_collected = false;
        clear_found(&mut st);
        assert!(st.update_aimed());
        assert_eq!(st.aimed_marker, Some(0));

        // Camera aim direction overrides player facing; missing camera falls back.
        st.progress.aim_with_player = false;
        st.live.cam_fwd = Some((0.0, -1.0));
        assert!(st.update_aimed());
        assert_eq!(st.aimed_marker, Some(1));
        st.live.cam_fwd = None;
        assert!(st.update_aimed());
        assert_eq!(st.aimed_marker, Some(0));

        // Aiming only runs while auto-open + following with a live player.
        st.progress.auto_open = false;
        assert!(st.update_aimed());
        assert_eq!(st.aimed_marker, None);
        st.progress.auto_open = true;
        st.follow_player = false;
        assert!(!st.update_aimed());
        assert_eq!(st.aimed_marker, None);
        st.follow_player = true;
        assert!(st.update_aimed());
        assert_eq!(st.aimed_marker, Some(0));
        st.live.player = None;
        assert!(st.update_aimed());
        assert_eq!(st.aimed_marker, None);

        // toggle_auto_open flips the flag, recomputes aim, and persists progress.
        st.live.player = Some(p);
        st.progress.auto_open = false;
        st.aimed_marker = None;
        st.toggle_auto_open();
        assert!(st.progress.auto_open);
        assert_eq!(st.aimed_marker, Some(0));
        st.toggle_auto_open();
        assert!(!st.progress.auto_open);
        assert_eq!(st.aimed_marker, None);
        let (prog, warn) = UserProgress::load(&st.progress_path);
        assert!(warn.is_none());
        assert!(!prog.auto_open);
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn list_search_rows_scroll_and_row_click_paths() {
        let mut st = test_state("list");
        let mut c0 = category("card", "Collectibles", true, vec![0, 1]);
        c0.name = "Collectible cards".into();
        c0.pays_money = true;
        c0.reward = "$ Cash \u{2014} sell cards";
        let mut c1 = category("shop", "Places", false, vec![2]);
        c1.name = "Shops".into();
        let mut c2 = category("bank", "Crime", false, vec![]);
        c2.name = "Heist vaults".into();
        c2.pays_money = true;
        let mut m0 = marker("needle-card", 0, 0.5, 0.5);
        m0.name = "Needle Card".into();
        m0.area = "Vice Beach".into();
        m0.desc = "hidden under pier".into();
        let mut m1 = marker("plain-card", 0, 0.51, 0.5);
        m1.name = "Plain Card".into();
        m1.area = "Downtown".into();
        m1.desc = "roof".into();
        let mut m2 = marker("corner-shop", 1, 0.52, 0.5);
        m2.name = "Corner Shop".into();
        m2.area = "Little Haiti".into();
        m2.desc = "open 24h".into();
        let base_data = || MapData {
            categories: vec![c0.clone(), c1.clone(), c2.clone()],
            markers: vec![m0.clone(), m1.clone(), m2.clone()],
            ..MapData::default()
        };
        st.data = base_data();
        st.enabled_cats = ["card", "shop"].into_iter().map(String::from).collect();

        st.search_text.clear();
        st.rebuild_list_rows();
        assert_eq!(row_tags(&st.list_rows), vec![(true, 0), (true, 1), (true, 2)]);

        st.search_text = "  MONEY ".into();
        st.rebuild_list_rows();
        assert_eq!(row_tags(&st.list_rows), vec![(true, 0), (true, 2)]);
        st.search_text = "NEEDLE".into();
        st.rebuild_list_rows();
        assert_eq!(row_tags(&st.list_rows), vec![(false, 0)]);
        st.search_text = "little haiti".into();
        st.rebuild_list_rows();
        assert_eq!(row_tags(&st.list_rows), vec![(false, 2)]);
        st.search_text = "places".into();
        st.rebuild_list_rows();
        assert_eq!(row_tags(&st.list_rows), vec![(true, 1)]);
        st.search_text = "vault".into();
        st.rebuild_list_rows();
        assert_eq!(row_tags(&st.list_rows), vec![(true, 2)]);
        st.search_text = "nothing-matches".into();
        st.rebuild_list_rows();
        assert!(st.list_rows.is_empty());

        // Marker results cap at 120 and scroll clamps to the new content height.
        st.data.markers = (0..130)
            .map(|i| {
                let mut m = marker(&format!("cap-{i}"), 0, 0.5, 0.5);
                m.name = format!("Cap Match {i:03}");
                m
            })
            .collect();
        st.data.categories = vec![category("bulk", "Other", false, vec![])];
        st.search_text = "cap match".into();
        st.rebuild_list_rows();
        assert_eq!(st.list_rows.len(), 121);
        assert!(matches!(st.list_rows.first(), Some(ListRow::Section(_))));
        assert!(matches!(st.list_rows.get(1), Some(ListRow::Marker(h)) if h.idx == 0));
        assert!(matches!(st.list_rows.last(), Some(ListRow::Marker(h)) if h.idx == 119));
        let max_scroll = st.max_list_scroll();
        assert!(max_scroll > 0);
        st.list_scroll = 1_000_000;
        st.rebuild_list_rows();
        assert_eq!(st.list_scroll, max_scroll);

        // Row click toggles a category and saves; right-click solos, second right-click resets.
        st.data = base_data();
        st.enabled_cats = ["card", "shop"].into_iter().map(String::from).collect();
        st.search_text.clear();
        st.list_scroll = 0;
        st.rebuild_list_rows();
        let top = st.list_top();
        let rh = st.row_height();
        assert!(matches!(st.handle_click(10, top + 5, false), ClickAction::None));
        assert!(!st.enabled_cats.contains("card"));
        assert!(st.enabled_cats.contains("shop"));
        st.handle_click(10, top + 5, false);
        assert!(st.enabled_cats.contains("card"));
        st.handle_click(10, top + rh + 5, true);
        assert_eq!(st.enabled_cats, HashSet::from(["shop".to_string()]));
        assert_eq!(
            st.prev_enabled_cats,
            Some(HashSet::from(["card".to_string(), "shop".to_string()]))
        );
        st.handle_click(10, top + rh + 5, true);
        assert_eq!(st.enabled_cats, HashSet::from(["card".to_string()]));

        // Marker search row jumps to the marker, enables its category, and stops following.
        st.search_text = "needle".into();
        st.rebuild_list_rows();
        assert!(matches!(st.list_rows.first(), Some(ListRow::Section(_))));
        assert!(matches!(st.list_rows.get(1), Some(ListRow::Marker(h)) if h.idx == 0));
        st.follow_player = true;
        // Clicking the section header is a no-op; clicking the marker row below it jumps.
        st.handle_click(10, top + 5, false);
        assert!(st.follow_player);
        st.handle_click(10, top + rh + 5, false);
        assert!(!st.follow_player);
        assert_eq!(st.selected_marker, Some(0));
        assert!(st.enabled_cats.contains("card"));
        assert_eq!((st.cam.center_u, st.cam.center_v), (0.5, 0.5));
        assert!(st.cam.zoom >= 14.0);

        // Hide Found filters found markers out of search results and reports hidden count.
        mark_found(&mut st, "needle-card");
        st.progress.hide_collected = true;
        st.rebuild_list_rows();
        assert!(st.list_rows.is_empty());
        assert_eq!(st.search_hidden_found, 1);

        // Clicking the clear ("×") button resets search back to the full category list.
        let clear_btn = st.search_clear_rect().expect("clear button shown when searching");
        let (cx, cy) = center_btn(clear_btn);
        st.handle_click(cx, cy, false);
        assert!(st.search_text.is_empty());
        assert_eq!(st.search_hidden_found, 0);
        assert_eq!(st.search_cursor, None);
        assert_eq!(row_tags(&st.list_rows), vec![(true, 0), (true, 1), (true, 2)]);
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn handle_click_buttons_presets_map_toggle_and_stack_menu() {
        let mut st = test_state("clicks");
        let mut c0 = category("card", "Collectibles", true, vec![0, 1]);
        c0.name = "Cards".into();
        let c1 = category("shop", "Places", false, vec![2]);
        let mut m0 = marker("m0", 0, 0.5, 0.5);
        m0.name = "A&B Pin".into();
        let mut m1 = marker("m1", 0, 0.5, 0.5);
        m1.name = "Other Pin".into();
        let mut m2 = marker("m2", 1, 0.5, 0.5);
        m2.name = "Shop Pin".into();
        st.data = MapData {
            categories: vec![c0, c1],
            markers: vec![m0, m1, m2],
            ..MapData::default()
        };
        st.enabled_cats = ["card", "shop"].into_iter().map(String::from).collect();
        st.cam.center_u = 0.5;
        st.cam.center_v = 0.5;
        st.cam.zoom = 10.0;
        st.cam.rotation = 0.0;
        st.progress.category_presets = vec![CategoryPreset {
            name: "Cards".into(),
            categories: vec!["card".into()],
        }];
        st.search_text.clear();
        st.rebuild_list_rows();

        let side_btn = |st: &AppState, id: u32| {
            st.sidebar_buttons().into_iter().find(|b| b.id == id).expect("sidebar button")
        };
        let confirm_bulk = |st: &mut AppState, yes: bool| {
            click_prompt_button(st, PromptKind::Bulk, if yes { 0 } else { 1 }, false);
        };
        // Clicking None opens confirmation without changing categories; No cancels; Yes applies.
        let (x, y) = center_btn(side_btn(&st, BTN_NONE));
        st.handle_click(x, y, false);
        assert_eq!(st.pending_bulk_action, Some(BulkChoice::None));
        assert_eq!(st.enabled_cats.len(), 2);
        confirm_bulk(&mut st, false);
        assert_eq!(st.pending_bulk_action, None);
        assert_eq!(st.enabled_cats.len(), 2);
        st.handle_click(x, y, false);
        confirm_bulk(&mut st, true);
        assert!(st.enabled_cats.is_empty());
        assert!(st.prev_enabled_cats.is_some());

        let (x, y) = center_btn(side_btn(&st, BTN_ALL));
        st.handle_click(x, y, false);
        assert_eq!(st.pending_bulk_action, Some(BulkChoice::All));
        confirm_bulk(&mut st, true);
        assert_eq!(
            st.enabled_cats,
            HashSet::from(["card".to_string(), "shop".to_string()])
        );

        let (x, y) = center_btn(side_btn(&st, BTN_COLLECTIBLES));
        st.handle_click(x, y, false);
        assert_eq!(st.pending_bulk_action, Some(BulkChoice::Collectibles));
        confirm_bulk(&mut st, true);
        assert_eq!(st.enabled_cats, HashSet::from(["card".to_string()]));

        let pb = side_btn(&st, BTN_PRESETS);
        match st.handle_click(pb.x + 1, pb.y + 1, false) {
            ClickAction::PresetsMenu { x, y, presets, has_prev, default_name, .. } => {
                assert_eq!((x, y), (pb.x, pb.y + pb.h));
                assert_eq!(presets, vec![("Cards".to_string(), 1, true)]);
                assert!(has_prev);
                assert_eq!(default_name, "Preset 1");
            }
            _ => panic!("expected preset menu"),
        }

        let hb = side_btn(&st, BTN_HIDE_FOUND);
        let (x, y) = center_btn(hb);
        st.handle_click(x, y, false);
        assert!(st.progress.hide_collected);
        st.handle_click(x, y, false);
        assert!(!st.progress.hide_collected);
        let db = side_btn(&st, BTN_DAY_NIGHT);
        let (x, y) = center_btn(db);
        st.handle_click(x, y, false);
        assert!(st.progress.night_mode);
        st.handle_click(x, y, false);
        assert!(!st.progress.night_mode);

        // Map toolbar: sidebar toggle changes map rect; reopen using recomputed button.
        let toggle = |st: &AppState| {
            *st.map_buttons()
                .iter()
                .find(|b| b.id == BTN_TOGGLE_SIDEBAR)
                .expect("toggle button")
        };
        let b = toggle(&st);
        let (x, y) = center_btn(b);
        st.handle_click(x, y, false);
        assert!(!st.sidebar_open);
        assert_eq!(st.map_rect(), (0, 0, 1280, 774));
        let b = toggle(&st);
        let (x, y) = center_btn(b);
        st.handle_click(x, y, false);
        assert!(st.sidebar_open);
        assert_eq!(st.map_rect(), (336, 0, 944, 774));

        let tb = *st
            .map_buttons()
            .iter()
            .find(|b| b.id == BTN_TRAIL)
            .expect("trail button");
        let (x, y) = center_btn(tb);
        st.handle_click(x, y, false);
        assert!(!st.show_trail);
        st.handle_click(x, y, false);
        assert!(st.show_trail);

        st.live.player = Some(LivePlayer {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            fwd_x: 0.0,
            fwd_y: 1.0,
            u: 0.7,
            v: 0.3,
        });
        let fb = *st
            .map_buttons()
            .iter()
            .find(|b| b.id == BTN_FOLLOW)
            .expect("follow button");
        let (x, y) = center_btn(fb);
        st.handle_click(x, y, false);
        assert!(st.follow_player);
        assert_eq!((st.cam.center_u, st.cam.center_v), (0.7, 0.3));
        assert!(st.cam.zoom >= 13.5);
        st.handle_click(x, y, false);
        assert!(!st.follow_player);

        let ab = *st
            .map_buttons()
            .iter()
            .find(|b| b.id == BTN_AUTO_OPEN)
            .expect("auto-open button");
        let (x, y) = center_btn(ab);
        st.handle_click(x, y, false);
        assert!(st.progress.auto_open);

        st.progress.compass_rotate = true;
        st.progress.aim_with_player = true;
        let am = *st
            .map_buttons()
            .iter()
            .find(|b| b.id == BTN_AIM_MODE)
            .expect("aim menu button");
        let (x, y) = center_btn(am);
        match st.handle_click(x, y, false) {
            ClickAction::AimMenu { x, y, aim_camera, compass_rotate } => {
                assert_eq!((x, y), (am.x, am.y + am.h));
                assert!(!aim_camera);
                assert!(compass_rotate);
            }
            _ => panic!("expected aim menu"),
        }
        st.progress.compass_rotate = false;
        st.progress.auto_open = false;

        // Map click toggles found at the hovered pin; right-click opens a stack menu.
        st.enabled_cats = ["card", "shop"].into_iter().map(String::from).collect();
        st.cam.rotation = 0.0;
        st.cam.center_u = 0.5;
        st.cam.center_v = 0.5;
        st.cam.zoom = 10.0;
        let (mx, my, mw, mh) = st.map_rect();
        let (sx, sy) = st.cam.uv_to_viewport(0.5, 0.5, mw as f64, mh as f64);
        let (hx, hy) = (mx + sx.round() as i32, my + sy.round() as i32);
        st.progress.hide_collected = false;
        st.handle_click(hx, hy, false);
        assert!(st.progress.found.contains("m0"));
        assert_eq!(st.selected_marker, Some(0));

        match st.handle_click(hx, hy, true) {
            ClickAction::StackMenu { items, total, .. } => {
                assert_eq!(total, 3);
                let keys: Vec<&str> = items.iter().map(|(k, _)| k.as_str()).collect();
                assert_eq!(keys, vec!["m1", "m2", "m0"]);
                assert_eq!(items[0].1, "[ ] Other Pin (Cards)");
                assert_eq!(items[1].1, "[ ] Shop Pin (shop)");
                assert_eq!(items[2].1, "[x] A&&B Pin (Cards)");
            }
            _ => panic!("expected stack menu"),
        }
        // A single visible hit returns no stack menu.
        st.enabled_cats = HashSet::from(["shop".to_string()]);
        match st.handle_click(hx, hy, true) {
            ClickAction::None => {}
            _ => panic!("single hit should not open a stack menu"),
        }
        st.enabled_cats = ["card", "shop"].into_iter().map(String::from).collect();

        // Clicking the pin again un-marks it; clicking empty map clears selection.
        st.handle_click(hx, hy, false);
        assert!(!st.progress.found.contains("m0"));
        assert_eq!(st.selected_marker, Some(0));
        st.handle_click(mx + 5, my + 5, false);
        assert_eq!(st.selected_marker, None);
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn stack_menu_sorts_unfound_first_and_caps_at_twelve() {
        let mut st = test_state("stack");
        let mut c = category("card", "Collectibles", true, (0..15).collect());
        c.name = "Cards".into();
        let markers = (0..15)
            .map(|i| {
                let mut m = marker(&format!("k{i}"), 0, 0.5, 0.5);
                m.name = format!("Pin{i}");
                m
            })
            .collect();
        st.data = MapData {
            categories: vec![c],
            markers,
            ..MapData::default()
        };
        st.enabled_cats = HashSet::from(["card".to_string()]);
        st.cam.center_u = 0.5;
        st.cam.center_v = 0.5;
        st.cam.zoom = 10.0;
        st.cam.rotation = 0.0;
        let (mx, _, mw, mh) = st.map_rect();
        let (sx, sy) = st.cam.uv_to_viewport(0.5, 0.5, mw as f64, mh as f64);
        let (hx, hy) = (mx + sx.round() as i32, sy.round() as i32);
        mark_found(&mut st, "k2");
        match st.prepare_marker_stack_menu(hx, hy) {
            ClickAction::StackMenu { items, total, .. } => {
                assert_eq!(total, 15);
                assert_eq!(items.len(), 12);
                let keys: Vec<&str> = items.iter().map(|(k, _)| k.as_str()).collect();
                assert_eq!(
                    keys,
                    vec!["k0", "k1", "k3", "k4", "k5", "k6", "k7", "k8", "k9", "k10", "k11", "k12"]
                );
                assert_eq!(items[0].1, "[ ] Pin0 (Cards)");
            }
            _ => panic!("expected stack menu"),
        }
        match st.prepare_marker_stack_menu(mx - 1, hy) {
            ClickAction::None => {}
            _ => panic!("outside map should return no stack menu"),
        }
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn custom_pins_waypoints_compass_and_progress_persistence() {
        let mut st = test_state("persist");

        st.add_custom_pin_at(0.2, 0.4);
        assert_eq!(
            st.progress.custom_pins,
            vec![CustomPin { u: 0.2, v: 0.4, label: "Pin 1".into() }]
        );
        st.add_custom_pin_at(0.3, 0.6);
        assert_eq!(st.progress.custom_pins[1].label, "Pin 2");
        assert!(
            st.loading_msg.starts_with("Pin 2 dropped") && st.loading_msg.contains("across 2 pins"),
            "{}",
            st.loading_msg
        );
        for i in st.progress.custom_pins.len()..MAX_CUSTOM_PINS {
            st.progress.custom_pins.push(CustomPin {
                u: 0.0,
                v: 0.0,
                label: format!("Pin {}", i + 1),
            });
        }
        st.add_custom_pin_at(0.9, 0.9);
        assert_eq!(st.progress.custom_pins.len(), MAX_CUSTOM_PINS);
        assert!(st.loading_msg.contains("Pin limit reached (64)"), "{}", st.loading_msg);
        st.clear_custom_pins();
        assert!(st.progress.custom_pins.is_empty());
        assert_eq!(st.loading_msg, "Custom pins cleared");

        // Waypoint bridge: writes coords/clear request beside the sync mod storage.
        let scripts = st.exe_dir.join("scripts");
        std::fs::create_dir_all(scripts.join(".data")).unwrap();
        let sync = scripts.join(".data").join("gtavimap_sync.json");
        std::fs::write(&sync, b"{}").unwrap();
        let script = scripts.join("gtavimap_waypoint.luau");
        std::fs::write(&script, b"-- test").unwrap();
        st.live.test_set_mod_roots(Some(sync), None);
        st.live.mod_waypoint = Some(Some((1.0, 2.0)));
        st.set_waypoint(123.4, -567.8);
        assert_eq!(st.waypoints.waypoint(), Some((123.4, -567.8)));
        assert_eq!(st.live.mod_waypoint, Some(Some((1.0, 2.0))));
        assert!(
            st.loading_msg.contains("Waypoint requested at (123, -568) via VISE mod"),
            "{}",
            st.loading_msg
        );
        let content = std::fs::read_to_string(&script).unwrap();
        assert!(content.contains("local ENABLED = true"));
        assert!(content.contains("local WAYPOINT_X = 123.4"));
        assert!(content.contains("local WAYPOINT_Y = -567.8"));
        let (prog, warn) = UserProgress::load(&st.progress_path);
        assert!(warn.is_none());
        assert_eq!(prog.waypoint, Some((123.4, -567.8)));

        st.clear_waypoint();
        assert_eq!(st.waypoints.waypoint(), None);
        assert_eq!(st.loading_msg, "Waypoint cleared");
        let content = std::fs::read_to_string(&script).unwrap();
        assert!(content.contains("local CLEAR_WAYPOINT = true"));
        let (prog, _) = UserProgress::load(&st.progress_path);
        assert_eq!(prog.waypoint, None);

        std::fs::remove_file(&script).unwrap();
        st.set_waypoint(1.0, 2.0);
        assert_eq!(st.waypoints.waypoint(), None);
        assert!(st.loading_msg.contains("needs gtavimap_route.asi"), "{}", st.loading_msg);
        st.waypoints = WaypointExchange::new(Some((5.0, 6.0)));
        st.clear_waypoint();
        assert_eq!(st.waypoints.waypoint(), None);
        assert!(st.loading_msg.contains("needs gtavimap_route.asi"));

        // Compass toggle snaps to the direct camera while following and saves state.
        st.follow_player = true;
        st.progress.compass_rotate = false;
        st.cam.rotation = 0.0;
        st.live.player = Some(LivePlayer {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            fwd_x: 1.0,
            fwd_y: 0.0,
            u: 0.5,
            v: 0.5,
        });
        st.live.cam_fwd = Some((1.0, 0.0));
        st.live.cam_fwd_direct = true;
        st.progress.aim_with_player = false;
        st.toggle_compass();
        assert!(st.progress.compass_rotate);
        assert!((st.cam.rotation - heading_rotation(1.0, 0.0)).abs() < 1e-12);
        assert!(st.loading_msg.contains("Compass on"));
        let (prog, _) = UserProgress::load(&st.progress_path);
        assert!(prog.compass_rotate);
        st.toggle_compass();
        assert!(!st.progress.compass_rotate);
        assert_eq!(st.cam.rotation, 0.0);
        assert_eq!(st.loading_msg, "Compass off: north up");
        let (prog, _) = UserProgress::load(&st.progress_path);
        assert!(!prog.compass_rotate);

        // Route toggle switches Correct side on/off, writing the plugin config and progress.json.
        let cfg_path = st.exe_dir.join("route_cfg.txt");
        st.live.test_set_route_cfg_path(cfg_path.clone());
        let fastest_btn = *st.map_buttons().iter().find(|b| b.id == BTN_FASTEST_GPS).unwrap();
        st.handle_click(fastest_btn.x + 4, fastest_btn.y + 4, false);
        assert!(st.progress.fastest_game_gps);
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), "1\n");
        assert_eq!(st.map_buttons().iter().find(|b| b.id == BTN_FASTEST_GPS).unwrap().label, "Fastest GPS");
        let (prog, _) = UserProgress::load(&st.progress_path);
        assert!(prog.fastest_game_gps);
        st.handle_click(fastest_btn.x + 4, fastest_btn.y + 4, false);
        assert!(!st.progress.fastest_game_gps);
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), "0\n");
        assert_eq!(st.map_buttons().iter().find(|b| b.id == BTN_FASTEST_GPS).unwrap().label, "Fastest off");
        let (prog, _) = UserProgress::load(&st.progress_path);
        assert!(!prog.fastest_game_gps);
        st.handle_click(fastest_btn.x + 4, fastest_btn.y + 4, false);
        assert!(st.progress.fastest_game_gps);
        assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), "1\n");
        assert_eq!(fastest_gps_label(false), "Fastest off");
        assert_eq!(fastest_gps_label(true), "Fastest GPS");

        // Full progress round-trip through save_progress.
        set_found(&mut st, &["a", "b"]);
        st.enabled_cats = HashSet::from(["card".to_string()]);
        st.progress.hide_collected = true;
        st.progress.night_mode = true;
        st.cam.center_u = 0.4;
        st.cam.center_v = 0.6;
        st.cam.zoom = 12.5;
        st.progress.seen_follow_tip = true;
        st.tip_step = Some(TIP_FOLLOW);
        st.progress.custom_pins = vec![CustomPin { u: 0.1, v: 0.2, label: "Pin 1".into() }];
        st.progress.auto_open = true;
        st.progress.aim_with_player = true;
        st.progress.compass_rotate = true;
        st.progress.new_icons = true;
        st.progress.found_icon_style = crate::data::FoundIconStyle::Outlined;
        st.progress.text_scale = 1.5;
        st.waypoints = WaypointExchange::new(Some((10.0, 20.0)));
        st.progress.category_presets = vec![CategoryPreset {
            name: "P".into(),
            categories: vec!["card".into()],
        }];
        st.progress.categories_migrated = true;
        st.save_progress();
        let (p, warn) = UserProgress::load(&st.progress_path);
        assert!(warn.is_none());
        assert_eq!(p.found.collected(), &found_keys(&st));
        assert_eq!(p.enabled_categories, Some(st.enabled_cats.clone()));
        assert!(p.hide_collected && p.night_mode && p.seen_follow_tip && p.auto_open);
        assert!(p.aim_with_player && p.compass_rotate && p.new_icons && p.categories_migrated);
        assert_eq!(p.found_icon_style, crate::data::FoundIconStyle::Outlined);
        assert_eq!((p.center_u, p.center_v, p.zoom), (Some(0.4), Some(0.6), Some(12.5)));
        assert_eq!(p.custom_pins, st.progress.custom_pins);
        assert_eq!(p.text_scale, 1.5);
        assert_eq!(p.waypoint, Some((10.0, 20.0)));
        assert_eq!(p.category_presets, st.progress.category_presets);

        // save_blocked suppresses writes until cleared.
        st.save_blocked = true;
        mark_found(&mut st, "blocked");
        st.save_progress();
        let (p, _) = UserProgress::load(&st.progress_path);
        assert!(!p.found.contains("blocked"));
        st.save_blocked = false;
        st.save_progress();
        let (p, _) = UserProgress::load(&st.progress_path);
        assert!(p.found.contains("blocked"));

        st.tip_step = Some(TIP_FOLLOW);
        st.progress.seen_follow_tip = false;
        st.save_progress();
        st.dismiss_follow_tip();
        assert!(st.tip_step.is_none() && st.progress.seen_follow_tip);
        let (p, _) = UserProgress::load(&st.progress_path);
        assert!(p.seen_follow_tip);

        // Startup save_progress before data load must keep enabled_categories as None.
        let unset_path = st.progress_path.with_file_name("unset_progress.json");
        let _ = std::fs::remove_file(&unset_path);
        let mut fresh = test_state("unset_progress");
        fresh.progress_path = unset_path.clone();
        fresh.enabled_cats.clear();
        fresh.enabled_cats_unset = true;
        fresh.progress.enabled_categories = None;
        fresh.save_progress();
        let (reloaded, _) = UserProgress::load(&unset_path);
        assert!(
            reloaded.enabled_categories.is_none(),
            "startup save before data load must not persist empty enabled_categories"
        );
        let _ = std::fs::remove_file(&unset_path);

        // Prompt cards, tip cards, and visible map buttons block map drags/double-clicks.
        let mut ov = test_state("overlay_hit");
        ov.pending_update = Some("0.9.0".into());
        let cards = ov.prompt_layout(|_, _, _| 0);
        let r = cards[0].rect;
        assert!(ov.is_overlay_hit(&cards, r.x + 10, r.y + 10));
        ov.pending_update = None;
        ov.tip_rect = Some((350, 120, 500, 180));
        assert!(ov.is_overlay_hit(&[], 400, 150));
        assert!(!ov.is_overlay_hit(&[], 500, 180), "exclusive bottom-right boundary matches click");
        ov.tip_rect = None;
        let star = ov.map_buttons().into_iter().find(|b| b.id == BTN_GITHUB_STAR).unwrap();
        ov.progress.hide_star = false;
        assert!(ov.is_overlay_hit(&[], star.x + 2, star.y + 2));
        ov.progress.hide_star = true;
        assert!(!ov.is_overlay_hit(&[], star.x + 2, star.y + 2));

        // Multi-step onboarding tour: Follow -> Waypoint -> Fastest GPS -> Star -> Thanks.
        st.progress.seen_follow_tip = false;
        st.progress.seen_tips_v2 = false;
        st.progress.github_starred = false;
        st.progress.seen_star_reminder = false;
        st.progress.open_count = 1;
        st.tip_step = Some(TIP_FOLLOW);
        st.tip_rect = Some((100, 100, 400, 200));
        assert!(matches!(st.handle_click(150, 150, false), ClickAction::None));
        assert_eq!(st.tip_step, Some(TIP_WAYPOINT));
        st.tip_rect = Some((100, 100, 400, 200));
        assert!(matches!(st.handle_click(150, 150, false), ClickAction::None));
        assert_eq!(st.tip_step, Some(TIP_FASTEST_GPS));
        st.tip_rect = Some((100, 100, 400, 200));
        assert!(matches!(st.handle_click(150, 150, false), ClickAction::None));
        assert_eq!(st.tip_step, Some(TIP_STAR));
        st.tip_rect = Some((100, 100, 400, 200));
        assert!(matches!(st.handle_click(150, 150, false), ClickAction::OpenUrl(GITHUB_REPO_URL)));
        assert!(st.progress.github_starred);
        assert_eq!(st.tip_step, Some(TIP_STAR_THANKS));
        assert!(st.progress.seen_tips_v2);
        // Clicking anywhere dismisses the thank-you card.
        assert!(matches!(st.handle_click(50, 50, false), ClickAction::None));
        assert_eq!(st.tip_step, None);
        // Second open: unstarred shows one-time reminder; starred shows 2nd thank-you; 3rd open shows nothing; hide_star skips star tips.
        assert_eq!(startup_tip_step(true, true, true, 2, false, false, false), Some(TIP_STAR_REMINDER));
        assert_eq!(startup_tip_step(true, true, true, 2, true, false, false), Some(TIP_STAR_THANKS_2ND));
        assert_eq!(startup_tip_step(true, true, true, 2, false, true, false), None);
        assert_eq!(startup_tip_step(true, true, true, 3, false, false, false), None);
        assert_eq!(startup_tip_step(true, true, true, 2, false, false, true), None);

        // Secret hide_star JSON flag suppresses toolbar star clicks and skips TIP_STAR after TIP_FASTEST_GPS.
        st.progress.hide_star = true;
        st.progress.github_starred = false;
        let star_btn = st.map_buttons()[7];
        assert!(matches!(st.handle_click(star_btn.x + 4, star_btn.y + 4, false), ClickAction::None));
        assert!(!st.progress.github_starred);
        st.tip_step = Some(TIP_FASTEST_GPS);
        st.tip_rect = Some((100, 100, 400, 200));
        assert!(matches!(st.handle_click(150, 150, false), ClickAction::None));
        assert_eq!(st.tip_step, None);
        st.progress.hide_star = false;

        // Search sorts matching categories A->Z and matching markers A->Z then closest to player.
        let mut s_far = marker("safe-far", 0, 0.5, 0.5);
        s_far.name = "Safe".into();
        s_far.game_x = 1000.0;
        s_far.game_y = 0.0;
        let mut s_near = marker("safe-near", 0, 0.5, 0.5);
        s_near.name = "Safe".into();
        s_near.game_x = 50.0;
        s_near.game_y = 0.0;
        let mut s_alpha = marker("alpha-safe", 1, 0.5, 0.5);
        s_alpha.name = "Alpha Safe".into();
        s_alpha.game_x = 2000.0;
        s_alpha.game_y = 0.0;
        st.data = MapData {
            categories: vec![
                { let mut c = category("zcat", "Crime", false, vec![]); c.name = "Zebra Safe".into(); c },
                { let mut c = category("acat", "Crime", false, vec![]); c.name = "Apple Safe".into(); c },
            ],
            markers: vec![s_far, s_near, s_alpha],
            ..MapData::default()
        };
        st.live.player = Some(LivePlayer {
            x: 0.0, y: 0.0, z: 0.0, fwd_x: 1.0, fwd_y: 0.0, u: 0.5, v: 0.5,
        });
        st.search_text = "safe".into();
        st.rebuild_list_rows();
        assert_eq!(
            row_tags(&st.list_rows),
            vec![
                (true, 1),  // Apple Safe before Zebra Safe
                (true, 0),
                (false, 1), // Exact "Safe" (50 m) before exact "Safe" (1000 m)
                (false, 0),
                (false, 2), // Word-boundary "Alpha Safe" after exact matches
            ]
        );
        // Searching a category name also lists its markers even if their own names don't repeat it.
        st.search_text = "apple".into();
        st.rebuild_list_rows();
        assert_eq!(row_tags(&st.list_rows), vec![(true, 1), (false, 2)]);

        // One-time upgrade reset keyed by ONBOARDING_REV: resets legacy/dev users once
        // while keeping collected pins; future versions with same rev are unaffected.
        let mut legacy: UserProgress = serde_json::from_str(
            r#"{"collected":["card-1"],"seen_follow_tip":true,"open_count":5}"#,
        )
        .unwrap();
        apply_one_time_onboarding_reset(&mut legacy);
        assert_eq!(legacy.onboarding_rev, ONBOARDING_REV);
        assert_eq!(legacy.open_count, 0);
        assert!(!legacy.seen_follow_tip && !legacy.seen_tips_v2 && !legacy.seen_star_reminder);
        assert!(legacy.found.contains("card-1"));
        assert!(legacy.fastest_game_gps && legacy.fastest_gps_default_migrated);
        // Existing v0.6.0-0.6.2 users with fastest_game_gps=false flip on once, then can turn it off normally.
        let mut prior_off: UserProgress = serde_json::from_str(
            r#"{"collected":[],"onboarding_rev":1,"open_count":3,"seen_follow_tip":true,"seen_tips_v2":true,"fastest_game_gps":false}"#,
        )
        .unwrap();
        apply_one_time_onboarding_reset(&mut prior_off);
        assert!(prior_off.fastest_game_gps && prior_off.fastest_gps_default_migrated);
        assert!(prior_off.seen_follow_tip && prior_off.seen_tips_v2);
        prior_off.fastest_game_gps = false;
        apply_one_time_onboarding_reset(&mut prior_off);
        assert!(!prior_off.fastest_game_gps);
        legacy.open_count = 1;
        legacy.seen_follow_tip = true;
        legacy.seen_tips_v2 = true;
        legacy.seen_star_reminder = true;
        apply_one_time_onboarding_reset(&mut legacy);
        assert_eq!(legacy.open_count, 1);
        assert!(legacy.seen_follow_tip && legacy.seen_tips_v2 && legacy.seen_star_reminder);
        // Clicking the star toolbar button directly during the 2nd-open reminder lights it up and thanks them.
        st.progress.open_count = 2;
        st.progress.github_starred = false;
        st.progress.seen_star_reminder = false;
        st.tip_step = Some(TIP_STAR_REMINDER);
        st.tip_rect = Some((100, 100, 400, 200));
        let star_btn = st.map_buttons()[7];
        assert!(matches!(
            st.handle_click(star_btn.x + 4, star_btn.y + 4, false),
            ClickAction::OpenUrl(GITHUB_REPO_URL)
        ));
        assert!(st.progress.github_starred && st.progress.seen_star_reminder);
        assert_eq!(st.tip_step, Some(TIP_STAR_THANKS_2ND));

        // One-click Yes / No mod installer card: Yes installs sync + embedded asi without overwriting;
        // No dismisses permanently in progress.json.
        let runner = st.exe_dir.join("RunnerTest");
        std::fs::create_dir_all(runner.join("scripts")).unwrap();
        std::fs::create_dir_all(runner.join("plugins")).unwrap();
        let only_layout = vec![runner::RunnerLayout::for_root(&runner)];
        st.live.test_set_candidate_layouts(only_layout.clone());
        st.progress.declined_mod_install = false;
        st.refresh_install_prompt();
        assert!(!st.install_targets.is_empty());
        std::fs::write(st.exe_dir.join("gtavimap_route.asi"), b"FAKEASI").unwrap();
        st.accept_mod_install();
        assert!(st.install_targets.is_empty());
        assert!(runner.join("scripts").join("gtavimap_sync.luau").is_file());
        assert_eq!(
            std::fs::read(runner.join("plugins").join("gtavimap_route.asi")).unwrap(),
            b"FAKEASI"
        );
        // Outdated gtavimap_sync.luau and gtavimap_route.asi both update in place,
        // keeping a .bak copy of the replaced sync script.
        std::fs::write(runner.join("scripts").join("gtavimap_sync.luau"), b"OLD_SYNC").unwrap();
        let new_asi_sha = {
            use sha2::Digest;
            format!("{:x}", sha2::Sha256::digest(b"NEW_ASI"))
        };
        let report = runner::target_report(&only_layout, EMBEDDED_SYNC_LUAU.as_bytes(), Some(&new_asi_sha));
        assert_eq!(report.install(EMBEDDED_SYNC_LUAU.as_bytes(), b"NEW_ASI").unwrap(), (2, 1));
        assert_eq!(
            std::fs::read(runner.join("scripts").join("gtavimap_sync.luau")).unwrap(),
            EMBEDDED_SYNC_LUAU.as_bytes()
        );
        assert_eq!(
            std::fs::read(runner.join("scripts").join("gtavimap_sync.luau.bak")).unwrap(),
            b"OLD_SYNC"
        );
        assert_eq!(
            std::fs::read(runner.join("plugins").join("gtavimap_route.asi")).unwrap(),
            b"NEW_ASI"
        );
        // Identical sync script + route plugin is a no-op.
        let report = runner::target_report(&only_layout, EMBEDDED_SYNC_LUAU.as_bytes(), Some(&new_asi_sha));
        assert!(report.is_empty());
        // Direct waypoint command path when route plugin is installed.
        let wp_cmd = st.exe_dir.join("wp_cmd.txt");
        st.live.test_set_waypoint_cmd_path(wp_cmd.clone());
        st.live.test_set_mod_roots(None, Some(runner.clone()));
        st.set_waypoint(321.5, -654.2);
        assert!(std::fs::read_to_string(&wp_cmd).unwrap().contains(" set 321.5 -654.2"));
        st.clear_waypoint();
        assert!(std::fs::read_to_string(&wp_cmd).unwrap().contains(" clear"));
        // Clicking No persists declined_mod_install.
        st.live.test_set_candidate_layouts(only_layout.clone());
        std::fs::write(runner.join("scripts").join("gtavimap_sync.luau"), b"OLD_SYNC").unwrap();
        st.install_targets = runner::target_report(&only_layout, EMBEDDED_SYNC_LUAU.as_bytes(), None);
        assert!(!st.install_targets.is_empty());
        st.tip_step = None;
        click_prompt_button(&mut st, PromptKind::Install, 1, false);
        assert!(st.progress.declined_mod_install && st.install_targets.is_empty());
        let (p, _) = UserProgress::load(&st.progress_path);
        assert!(p.declined_mod_install);
        assert_eq!(p.declined_mod_version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
        // A new app version prompts again for an outdated installed mod.
        std::fs::write(runner.join("scripts").join("gtavimap_sync.luau"), b"OLD_SYNC").unwrap();
        st.progress.declined_mod_version = Some("0.0.0".into());
        st.refresh_install_prompt();
        assert!(!st.install_targets.is_empty());
        st.progress.declined_mod_version = Some(env!("CARGO_PKG_VERSION").into());
        st.refresh_install_prompt();
        assert!(st.install_targets.is_empty());
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);

        // A blocked fresh state never creates progress.json.
        let mut blocked = test_state("blocked");
        blocked.save_blocked = true;
        blocked.save_progress();
        assert!(!blocked.progress_path.exists());
        blocked.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&blocked.exe_dir);

        // enable_collectibles_only keeps collectible categories, with a first-5 fallback.
        let mut coll = test_state("collectibles");
        coll.data = MapData {
            categories: vec![
                category("card", "Collectibles", true, vec![]),
                category("shop", "Places", false, vec![]),
                category("watch", "Collectibles", true, vec![]),
            ],
            ..MapData::default()
        };
        coll.enabled_cats = HashSet::from(["shop".to_string()]);
        coll.enable_collectibles_only();
        assert_eq!(
            coll.enabled_cats,
            HashSet::from(["card".to_string(), "watch".to_string()])
        );
        coll.data.categories = (0..7)
            .map(|i| category(&format!("cat{i}"), "Other", false, vec![]))
            .collect();
        coll.enabled_cats = HashSet::from(["stale".to_string()]);
        coll.enable_collectibles_only();
        let expected: HashSet<String> = (0..5).map(|i| format!("cat{i}")).collect();
        assert_eq!(coll.enabled_cats, expected);
        coll.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&coll.exe_dir);
    }

    #[test]
    fn overlapping_data_and_bridge_init_are_skipped() {
        let mut st = test_state("inflight");
        // Refresh during an in-flight data load is ignored instead of spawning another.
        st.data_load_in_flight = true;
        st.loading_msg = "Loading GTAVIMap datasets...".into();
        st.start_data_load(true);
        assert_eq!(st.loading_msg, "Data load already in progress...");
        assert!(st.data_load_in_flight);
        // Save sync waits while the bridge/crypto init is still running.
        st.data_load_in_flight = false;
        let save_path = st.exe_dir.join("ASAVE");
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(200);
        st.live.save = Some(SaveInfo {
            mission: String::new(),
            slot: String::new(),
            chapter_hint: None,
            completion_pct: 50.0,
            path: save_path.clone(),
            modified,
        });
        st.save_bridge = Arc::new(Mutex::new(Some(Arc::new(SaveBridge::test_with_mapping(&[])))));
        st.save_crypto = Arc::new(Mutex::new(Some(CryptoParams {
            key: [0; 32],
            counter: [0; 16],
            inner_state: [0; 8],
            outer_state: [0; 8],
        })));
        st.bridge_init_in_flight = true;
        st.maybe_start_save_sync();
        assert!(!st.save_sync_in_flight, "sync must wait for bridge init");
        // Once the bridge is ready and the stamp is current, no sync thread starts.
        st.last_synced_save = Some((save_path, modified));
        st.apply_bridge_ready();
        assert!(!st.bridge_init_in_flight);
        assert!(!st.save_sync_in_flight);
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn live_pickups_mod_done_and_save_sync_apply() {
        let mut st = test_state("sync");
        let make_marker = |key: &str, gx: f64, gy: f64, name: &str| {
            let mut m = marker(key, 0, 0.5, 0.5);
            m.game_x = gx;
            m.game_y = gy;
            m.name = name.into();
            m
        };
        st.data = MapData {
            categories: vec![category("card", "Collectibles", true, vec![0, 1, 2, 3])],
            markers: vec![
                make_marker("near", 100.0, 100.0, "Near Pin"),
                make_marker("second", 200.0, 200.0, "Second Pin"),
                make_marker("third", 300.0, 300.0, "Third Pin"),
                make_marker("fourth", 400.0, 400.0, "Fourth Pin"),
            ],
            ..MapData::default()
        };

        // Live proximity pickups snap to the nearest matching marker within 30 m.
        st.live.pending_pickups = vec![
            LivePickup { hash: 0, meta_30: 0, meta_38: 0x68DF_C7F8, x: 105.0, y: 100.0 },
            LivePickup { hash: 0, meta_30: 0, meta_38: 0x68DF_C7F8, x: 500.0, y: 500.0 },
        ];
        st.sync_live_collectibles();
        assert_eq!(found_keys(&st), HashSet::from(["near".to_string()]));
        assert_eq!(st.loading_msg, "Live pickup synced: Near Pin");
        assert!(st.live.pending_pickups.is_empty());
        let (prog, _) = UserProgress::load(&st.progress_path);
        assert!(prog.found.contains("near"));

        st.live.pending_pickups = vec![
            LivePickup { hash: 0, meta_30: 0, meta_38: 0x68DF_C7F8, x: 201.0, y: 200.0 },
            LivePickup { hash: 0, meta_30: 0, meta_38: 0x68DF_C7F8, x: 300.0, y: 301.0 },
            // Magazine metadata does not match a card marker, so this pickup is skipped.
            LivePickup { hash: 0, meta_30: 1, meta_38: 0x4CB8_F167, x: 400.0, y: 400.0 },
        ];
        st.sync_live_collectibles();
        assert_eq!(found_keys(&st).len(), 3);
        assert!(!st.progress.found.contains("fourth"));
        assert_eq!(st.loading_msg, "Live synced +2 found item(s) from game RAM");

        // Mod done hashes mark mapped pins once per dirty flag; unknown hashes add nothing.
        clear_found(&mut st);
        let bridge =
            Arc::new(SaveBridge::test_with_mapping(&[(0x1234, "near"), (0x5678, "second")]));
        st.save_bridge = Arc::new(Mutex::new(Some(Arc::clone(&bridge))));
        st.live.mod_done = HashSet::from([0x1234, 0x5678, 0x9999]);
        st.live.mod_done_dirty = true;
        st.sync_mod_done();
        assert_eq!(
            found_keys(&st),
            HashSet::from(["near".to_string(), "second".to_string()])
        );
        assert!(!st.live.mod_done_dirty);
        assert_eq!(st.loading_msg, "Mod synced +2 robbery/stunt/gang/weapon item(s)");
        clear_found(&mut st);
        st.sync_mod_done();
        assert!(st.progress.found.collected().is_empty());
        st.loading_msg = "unchanged".into();
        st.live.mod_done = HashSet::from([0x9999]);
        st.live.mod_done_dirty = true;
        st.sync_mod_done();
        assert!(!st.live.mod_done_dirty);
        assert_eq!(st.loading_msg, "unchanged");

        // RAM found hashes use the bridge; a pending pickup with the same exact hash is skipped.
        clear_found(&mut st);
        st.live.live_found_counts = HashMap::from([(0x1234, 2)]);
        st.live.live_found_dirty = true;
        st.live.pending_pickups = vec![
            LivePickup { hash: 0x1234, meta_30: 1, meta_38: 2, x: 300.0, y: 300.0 },
        ];
        st.sync_live_collectibles();
        assert_eq!(found_keys(&st), HashSet::from(["near".to_string()]));
        assert!(!st.live.live_found_dirty);
        assert!(st.live.pending_pickups.is_empty());
        assert_eq!(st.loading_msg, "Live synced +1 found item(s) from game RAM");

        // apply_save_sync adds matched pins, stores summary/stamp, and persists progress.
        clear_found(&mut st);
        let save_path = st.exe_dir.join("ASAVE");
        let stamp1 = (save_path.clone(), SystemTime::UNIX_EPOCH + Duration::from_secs(100));
        let summary = SaveSummary {
            completion_pct: 50.0,
            discovery_count: 20,
            gang_cleared_count: 1,
            discovered_vehicles_count: 3,
            matched_pins: 2,
        };
        *st.pending_save_sync.lock().unwrap() = Some(PendingSaveSync {
            matched: ["near", "second"].into_iter().map(String::from).collect(),
            summary: Some(summary),
            wishlist: None,
            synced: Some(stamp1.clone()),
            failed: None,
        });
        st.save_sync_in_flight = true;
        st.apply_save_sync();
        assert!(!st.save_sync_in_flight);
        assert_eq!(
            found_keys(&st),
            HashSet::from(["near".to_string(), "second".to_string()])
        );
        let got = st.save_summary.expect("summary stored");
        assert_eq!(
            (got.completion_pct, got.discovered_vehicles_count, got.matched_pins),
            (50.0, 3, 2)
        );
        assert_eq!(st.last_synced_save, Some(stamp1));
        assert!(st.save_sync_failed.is_none());
        assert!(st.loading_msg.contains("Auto-synced +2 found item(s) from save"));
        assert!(st.loading_msg.contains("Save 50.0%"));
        let (prog, _) = UserProgress::load(&st.progress_path);
        assert!(prog.found.contains("near") && prog.found.contains("second"));

        // No pending outcome is a no-op besides clearing the in-flight flag.
        st.save_sync_in_flight = true;
        st.apply_save_sync();
        assert!(!st.save_sync_in_flight);

        // Failed outcome records the failed stamp (no timed retry loop) and keeps the
        // previous stamp/summary, with one short message so the user knows why.
        let stamp_before = st.last_synced_save.clone();
        st.loading_msg = "before failure".into();
        let failed_stamp = (save_path.clone(), SystemTime::UNIX_EPOCH + Duration::from_secs(150));
        *st.pending_save_sync.lock().unwrap() = Some(PendingSaveSync {
            matched: HashSet::new(),
            summary: None,
            wishlist: None,
            synced: None,
            failed: Some(failed_stamp.clone()),
        });
        st.save_sync_in_flight = true;
        st.apply_save_sync();
        assert!(!st.save_sync_in_flight);
        assert_eq!(st.last_synced_save, stamp_before);
        assert_eq!(st.save_sync_failed, Some(failed_stamp.clone()));
        assert!(st.loading_msg.contains("Save sync failed"));
        assert_eq!(st.save_summary.unwrap().completion_pct, 50.0);

        // Successful sync with no newly added pins refreshes summary and message.
        let stamp2 = (save_path.clone(), SystemTime::UNIX_EPOCH + Duration::from_secs(200));
        let summary2 = SaveSummary {
            completion_pct: 62.5,
            discovery_count: 30,
            gang_cleared_count: 2,
            discovered_vehicles_count: 4,
            matched_pins: 5,
        };
        *st.pending_save_sync.lock().unwrap() = Some(PendingSaveSync {
            matched: HashSet::from(["near".to_string()]),
            summary: Some(summary2),
            wishlist: None,
            synced: Some(stamp2.clone()),
            failed: None,
        });
        mark_found(&mut st, "manual");
        st.apply_save_sync();
        assert_eq!(st.last_synced_save, Some(stamp2));
        assert!(st.save_sync_failed.is_none());
        assert_eq!(
            found_keys(&st),
            HashSet::from(["near".to_string(), "manual".to_string()]),
            "stale save-synced keys are removed, manual pins stay"
        );
        assert!(st.loading_msg.contains("Auto-synced -1 stale item(s)"));
        assert!(st.loading_msg.contains("62.5%"));
        assert_eq!(st.save_summary.unwrap().completion_pct, 62.5);

        // maybe_start_save_sync guard branches never spawn a worker.
        st.live.save = Some(SaveInfo {
            mission: String::new(),
            slot: String::new(),
            chapter_hint: None,
            completion_pct: 50.0,
            path: save_path.clone(),
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(200),
        });
        st.save_bridge = Arc::new(Mutex::new(None));
        st.save_crypto = Arc::new(Mutex::new(None));
        st.last_synced_save = None;
        st.save_sync_failed = None;
        st.save_sync_in_flight = false;
        st.maybe_start_save_sync();
        assert!(!st.save_sync_in_flight);
        st.save_bridge = Arc::new(Mutex::new(Some(Arc::clone(&bridge))));
        st.maybe_start_save_sync();
        assert!(!st.save_sync_in_flight, "missing crypto params must not start sync");
        st.save_crypto = Arc::new(Mutex::new(Some(CryptoParams {
            key: [0; 32],
            counter: [0; 16],
            inner_state: [0; 8],
            outer_state: [0; 8],
        })));
        st.last_synced_save = Some((save_path.clone(), SystemTime::UNIX_EPOCH + Duration::from_secs(200)));
        st.maybe_start_save_sync();
        assert!(!st.save_sync_in_flight, "already synced stamp must not resync");
        st.last_synced_save = None;
        st.save_sync_failed = Some((save_path.clone(), SystemTime::UNIX_EPOCH + Duration::from_secs(200)));
        st.maybe_start_save_sync();
        assert!(!st.save_sync_in_flight, "a failed stamp must not be retried until the save changes");
        st.save_sync_failed = None;
        st.save_sync_in_flight = true;
        st.maybe_start_save_sync();
        assert!(st.save_sync_in_flight, "in-flight guard leaves flag untouched");
        // A save whose stamp changed since the failure is decoded again.
        st.save_sync_in_flight = false;
        st.save_sync_failed = Some((save_path.clone(), SystemTime::UNIX_EPOCH + Duration::from_secs(100)));
        st.live.save.as_mut().unwrap().modified = SystemTime::UNIX_EPOCH + Duration::from_secs(300);
        st.maybe_start_save_sync();
        assert!(st.save_sync_in_flight, "new save stamp bypasses the failed-stamp guard");

        // Playthrough switch: live RAM exact hash ("near"), proximity pickup ("third",
        // not in bridge), and mod sync ("second") from Playthrough 1 all clear when
        // Playthrough 2 saves, while manual pins remain.
        clear_found(&mut st);
        st.progress.last_save_pct = Some(77.5);
        st.live.game_running = true;
        st.live.live_found_counts = HashMap::from([(0x1234, 1)]);
        st.live.live_found_dirty = true;
        st.live.pending_pickups = vec![
            LivePickup { hash: 0, meta_30: 0, meta_38: 0x68DF_C7F8, x: 301.0, y: 300.0 },
        ];
        st.live.mod_done = HashSet::from([0x5678]);
        st.live.mod_done_dirty = true;
        st.sync_live_collectibles();
        mark_found(&mut st, "manual");
        assert!(st.progress.found.is_save_owned("near"));
        assert!(st.progress.found.is_mod_owned("second"));
        assert!(st.progress.found.is_live_owned("third"));
        assert_eq!(
            found_keys(&st),
            HashSet::from([
                "near".to_string(),
                "second".to_string(),
                "third".to_string(),
                "manual".to_string(),
            ])
        );

        // Same-playthrough save race (old save missing just-picked RAM hash "near") must
        // keep the proximity pickup ("third") while "near" is still in live RAM.
        let p1_race_stamp = (save_path.clone(), SystemTime::UNIX_EPOCH + Duration::from_secs(350));
        *st.pending_save_sync.lock().unwrap() = Some(PendingSaveSync {
            matched: HashSet::new(),
            summary: Some(SaveSummary {
                completion_pct: 77.5,
                discovery_count: 10,
                gang_cleared_count: 1,
                discovered_vehicles_count: 2,
                matched_pins: 0,
            }),
            wishlist: None,
            synced: Some(p1_race_stamp),
            failed: None,
        });
        st.apply_save_sync();
        assert!(st.progress.found.contains("near"));
        assert!(st.progress.found.contains("third"));

        // New playthrough (9.9% save, empty live RAM + empty mod sweep) clears live
        // proximity ("third") and save-owned ("near") during apply_save_sync, then
        // clears mod-owned ("second") on empty mod sweep while keeping manual pins.
        st.live.live_found_counts.clear();
        let p2_stamp = (save_path.clone(), SystemTime::UNIX_EPOCH + Duration::from_secs(400));
        *st.pending_save_sync.lock().unwrap() = Some(PendingSaveSync {
            matched: HashSet::new(),
            summary: Some(SaveSummary {
                completion_pct: 9.9,
                discovery_count: 1,
                gang_cleared_count: 0,
                discovered_vehicles_count: 0,
                matched_pins: 0,
            }),
            wishlist: Some(crate::save::WishlistSaveState::default()),
            synced: Some(p2_stamp),
            failed: None,
        });
        st.apply_save_sync();
        assert!(!st.progress.found.contains("near"));
        assert!(!st.progress.found.contains("third"));
        assert!(st.progress.found.contains("second"));
        st.live.mod_done.clear();
        st.live.mod_done_dirty = true;
        st.sync_mod_done();
        assert_eq!(found_keys(&st), HashSet::from(["manual".to_string()]));
        assert_eq!(st.progress.last_save_pct, Some(9.9));
        assert!(st.loading_msg.contains("Mod cleared -1 stale"));

        // Offline rollback (even with last_save_pct unset) clears mod_synced and
        // persists mod_done_ignore_before_ms so reopening offline stays clean.
        st.live.game_running = false;
        st.progress.last_save_pct = None;
        st.progress.mod_done_ignore_before_ms = None;
        st.progress.found.mark_save_synced("near");
        st.progress.found.apply_mod_snapshot(&HashSet::from(["second".to_string()]));
        let offline_stamp = (save_path.clone(), SystemTime::UNIX_EPOCH + Duration::from_secs(500));
        *st.pending_save_sync.lock().unwrap() = Some(PendingSaveSync {
            matched: HashSet::new(),
            summary: Some(SaveSummary {
                completion_pct: 9.9,
                discovery_count: 1,
                gang_cleared_count: 0,
                discovered_vehicles_count: 0,
                matched_pins: 0,
            }),
            wishlist: None,
            synced: Some(offline_stamp),
            failed: None,
        });
        st.apply_save_sync();
        assert_eq!(found_keys(&st), HashSet::from(["manual".to_string()]));
        assert_eq!(st.progress.mod_done_ignore_before_ms, Some(500_000));
        let (reloaded, _) = UserProgress::load(&st.progress_path);
        assert_eq!(reloaded.mod_done_ignore_before_ms, Some(500_000));

        // push_wishlist_cfg stays silent before wishlist_save_ready so startup never
        // overwrites an existing gtavimap_wishlist_cfg.luau with empty defaults.
        let scripts_dir = st.exe_dir.join("scripts");
        std::fs::create_dir_all(scripts_dir.join(".data")).unwrap();
        std::fs::write(scripts_dir.join("gtavimap_sync.luau"), b"--sync").unwrap();
        let wl_cfg_path = scripts_dir.join("gtavimap_wishlist_cfg.luau");
        std::fs::write(&wl_cfg_path, "--keep-me").unwrap();
        st.live.test_set_mod_roots(
            Some(scripts_dir.join(".data").join("gtavimap_sync.json")),
            Some(st.exe_dir.clone()),
        );
        st.wishlist_save_ready = false;
        st.push_wishlist_cfg();
        assert_eq!(std::fs::read_to_string(&wl_cfg_path).unwrap(), "--keep-me");
        // Even after wishlist_save_ready flips true (e.g. failed first read), an
        // undecoded save on disk still blocks empty default writes until decoded.
        st.wishlist_save_ready = true;
        st.last_synced_save = None;
        st.push_wishlist_cfg();
        assert_eq!(std::fs::read_to_string(&wl_cfg_path).unwrap(), "--keep-me");
        // Once the first Playthrough 2 save decodes (even with default wishlist state),
        // first_wishlist_save pushes and overwrites the stale Playthrough 1 config.
        let wl_sync_stamp = (save_path.clone(), SystemTime::UNIX_EPOCH + Duration::from_secs(600));
        *st.pending_save_sync.lock().unwrap() = Some(PendingSaveSync {
            matched: HashSet::new(),
            summary: Some(SaveSummary {
                completion_pct: 9.9,
                discovery_count: 1,
                gang_cleared_count: 0,
                discovered_vehicles_count: 0,
                matched_pins: 0,
            }),
            wishlist: Some(crate::save::WishlistSaveState::default()),
            synced: Some(wl_sync_stamp),
            failed: None,
        });
        st.apply_save_sync();
        assert!(std::fs::read_to_string(&wl_cfg_path).unwrap().contains("unlocked = false"));

        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn jumps_hover_follow_and_nearest_paths() {
        let mut st = test_state("hover");
        st.cam.center_u = 0.5;
        st.cam.center_v = 0.5;
        st.cam.zoom = 10.0;
        st.cam.rotation = 0.0;
        let mut c0 = category("card", "Collectibles", true, vec![0, 1]);
        c0.name = "Cards".into();
        let c1 = category("shop", "Places", false, vec![2]);
        let mut m0 = marker("m0", 0, 0.5, 0.5);
        m0.name = "Center Pin".into();
        let mut m1 = marker("m1", 0, 0.42, 0.58);
        m1.name = "Near Pin".into();
        m1.game_x = 120.0;
        m1.game_y = -80.0;
        let mut m2 = marker("m2", 1, 0.5, 0.5);
        m2.name = "Shop Pin".into();
        st.data = MapData {
            categories: vec![c0, c1],
            markers: vec![m0, m1, m2],
            ..MapData::default()
        };
        st.enabled_cats = ["card", "shop"].into_iter().map(String::from).collect();

        let (mx, my, mw, mh) = st.map_rect();
        let (sx, sy) = st.cam.uv_to_viewport(0.5, 0.5, mw as f64, mh as f64);
        let (hx, hy) = (mx + sx.round() as i32, my + sy.round() as i32);
        st.update_hover(hx, hy);
        assert_eq!(st.hovered_marker, Some(0));
        assert_eq!(st.hovered_stack, 2);

        st.search_text.clear();
        st.rebuild_list_rows();
        st.update_hover(10, st.list_top() + 5);
        assert_eq!(st.hovered_marker, None);
        assert_eq!(st.hovered_stack, 0);
        assert_eq!(st.hovered_row, Some(0));
        st.update_hover(10, 5);
        assert_eq!(st.hovered_row, None);
        st.update_hover(mx + 3, my + 3);
        assert_eq!(st.hovered_marker, None);
        assert_eq!(st.hovered_stack, 0);
        st.update_hover(mx + mw + 5, hy);
        assert_eq!(st.hovered_marker, None);

        // Hiding a found collectible exposes the next visible marker under the cursor.
        st.progress.hide_collected = true;
        mark_found(&mut st, "m0");
        st.update_hover(hx, hy);
        assert_eq!(st.hovered_marker, Some(2));
        assert_eq!(st.hovered_stack, 1);
        st.progress.hide_collected = false;
        clear_found(&mut st);

        // Nearest uncollected jump messages for no-player, success, and none-left.
        st.live.player = None;
        st.loading_msg = "x".into();
        st.jump_to_nearest_uncollected();
        assert_eq!(st.loading_msg, "Nearest: live player not active");
        st.live.player = Some(LivePlayer {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            fwd_x: 0.0,
            fwd_y: 1.0,
            u: 0.5,
            v: 0.5,
        });
        st.enabled_cats = HashSet::from(["card".to_string()]);
        mark_found(&mut st, "m0");
        st.jump_to_nearest_uncollected();
        assert_eq!(st.selected_marker, Some(1));
        let expected = format!(
            "Nearest uncollected: Near Pin ({})",
            format_distance(distance_m((0.0, 0.0), (120.0, -80.0)))
        );
        assert_eq!(st.loading_msg, expected);
        assert_eq!((st.cam.center_u, st.cam.center_v), (0.42, 0.58));
        assert!(st.cam.zoom >= 14.0);
        mark_found(&mut st, "m1");
        st.loading_msg = "x".into();
        st.jump_to_nearest_uncollected();
        assert_eq!(st.loading_msg, "Nearest: no uncollected marker in enabled categories");

        // Toolbar Nearest button jumps to the closest uncollected pin (m0 at 0,0).
        st.cam.center_u = 0.5;
        st.cam.center_v = 0.5;
        st.cam.zoom = 10.0;
        clear_found(&mut st);
        let nb = *st
            .map_buttons()
            .iter()
            .find(|b| b.id == BTN_NEAREST)
            .expect("nearest button");
        let (x, y) = center_btn(nb);
        st.handle_click(x, y, false);
        assert_eq!(st.selected_marker, Some(0));

        // jump_first_result + Up/Down keyboard cursor navigate across Categories and Markers.
        let hit = |idx| search::MarkerHit {
            idx,
            source: search::MatchSource::Name,
            hint: String::new(),
            typo: false,
        };
        st.selected_marker = None;
        st.enabled_cats.clear();
        st.search_text = "pin".into();
        st.list_rows = vec![
            ListRow::Section("Categories (1)".into()),
            ListRow::Category(0),
            ListRow::Section("Markers (2)".into()),
            ListRow::Marker(hit(2)),
            ListRow::Marker(hit(1)),
        ];
        st.search_cursor = Some(3);
        st.jump_first_result();
        assert_eq!(st.selected_marker, Some(2));
        assert!(st.enabled_cats.contains("shop"));
        // Up skips the Markers section header and lands on Category(0); Enter toggles it on.
        st.move_search_cursor(-1);
        assert_eq!(st.search_cursor, Some(1));
        st.jump_first_result();
        assert!(st.enabled_cats.contains("card"));
        // Down twice moves past Category(0) and Markers header to Marker(2) then Marker(1).
        st.move_search_cursor(1);
        assert_eq!(st.search_cursor, Some(3));
        st.move_search_cursor(1);
        assert_eq!(st.search_cursor, Some(4));
        st.jump_first_result();
        assert_eq!(st.selected_marker, Some(1));
        st.search_text.clear();
        st.search_cursor = None;

        // Follow toggle without a player still flips flags; with one it centers/clamps zoom.
        st.live.player = None;
        st.follow_player = false;
        st.toggle_follow_player();
        assert!(st.follow_player);
        st.toggle_follow_player();
        assert!(!st.follow_player);
        st.live.player = Some(LivePlayer {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            fwd_x: 0.0,
            fwd_y: 1.0,
            u: 0.8,
            v: 0.2,
        });
        st.cam.zoom = 9.0;
        st.toggle_follow_player();
        assert!(st.follow_player);
        assert_eq!((st.cam.center_u, st.cam.center_v), (0.8, 0.2));
        assert!(st.cam.zoom >= 13.5);

        // Out-of-range jump is a no-op; programmatic toggle clears undo tracking.
        st.selected_marker = None;
        st.jump_to_marker(999);
        assert_eq!(st.selected_marker, None);
        clear_found(&mut st);
        st.progress.found.toggle_manual("m0", true);
        st.toggle_marker_found(0, false);
        assert!(!st.progress.found.contains("m0"));
        assert!(!st.progress.found.undo());
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn apply_loaded_data_handles_missing_and_failed_results() {
        let mut st = test_state("load");
        st.loading_msg = "starting".into();
        st.apply_loaded_data();
        assert_eq!(st.loading_msg, "starting");
        *st.pending_data.lock().unwrap() = Some(Err("network offline".into()));
        st.apply_loaded_data();
        assert_eq!(st.loading_msg, "Data load failed: network offline");
        assert!(st.pending_data.lock().unwrap().is_none());
        assert!(st.data.markers.is_empty());
        assert!(st.data_loaded_at.is_some(), "completed load records its time");
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn auto_refresh_due_fires_after_cache_ttl_and_waits_for_idle() {
        let mut st = test_state("auto_refresh");
        let now = Instant::now();
        assert!(!st.auto_refresh_due(now), "no completed load yet");
        st.data_loaded_at = Some(now);
        assert!(!st.auto_refresh_due(now + CACHE_TTL - Duration::from_secs(1)));
        let due = now + CACHE_TTL + Duration::from_secs(1);
        assert!(st.auto_refresh_due(due));
        st.data_load_in_flight = true;
        assert!(!st.auto_refresh_due(due), "in-flight load blocks another");
        st.data_load_in_flight = false;
        st.dragging = true;
        assert!(!st.auto_refresh_due(due), "map drag defers the reload");
        st.dragging = false;
        // A completed load (even a failed one) restarts the 24 h window.
        *st.pending_data.lock().unwrap() = Some(Err("offline".into()));
        st.apply_loaded_data();
        let loaded = st.data_loaded_at.expect("load time recorded");
        assert!(!st.auto_refresh_due(loaded + CACHE_TTL - Duration::from_secs(1)));
        assert!(st.auto_refresh_due(loaded + CACHE_TTL));
        st.set_offline_mode(true);
        assert!(!st.auto_refresh_due(loaded + CACHE_TTL), "offline mode suppresses auto refresh");
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn offline_mode_cli_env_ui_and_refresh_menu() {
        assert!(!resolve_offline_forced(None, &[]));
        assert!(!resolve_offline_forced(Some(std::ffi::OsStr::new("0")), &[]));
        assert!(!resolve_offline_forced(Some(std::ffi::OsStr::new("")), &[]));
        assert!(resolve_offline_forced(Some(std::ffi::OsStr::new("1")), &[]));
        assert!(resolve_offline_forced(None, &["--offline".into()]));

        let mut st = test_state("offline_ui");
        let rb = st.sidebar_buttons().into_iter().find(|b| b.id == BTN_REFRESH).unwrap();
        assert_eq!(rb.label, "Refresh");
        assert!(matches!(
            st.handle_click(rb.x + 2, rb.y + 2, true),
            ClickAction::RefreshMenu { offline: false, offline_forced: false, precache: None, .. }
        ));

        st.set_offline_mode(true);
        assert!(st.is_offline() && st.client.is_offline() && st.progress.offline_mode);
        let rb_off = st.sidebar_buttons().into_iter().find(|b| b.id == BTN_REFRESH).unwrap();
        assert_eq!(rb_off.label, "Offline \u{25BE}");
        assert!(matches!(
            st.handle_click(rb_off.x + 2, rb_off.y + 2, false),
            ClickAction::RefreshMenu { offline: true, offline_forced: false, .. }
        ));
        st.start_data_load(true);
        assert!(!st.data_load_in_flight);
        assert!(st.loading_msg.contains("Offline mode"), "{}", st.loading_msg);

        st.offline_forced = true;
        st.set_offline_mode(false);
        assert!(st.is_offline(), "CLI/env forced offline mode cannot be toggled off");

        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn paint_smoke_covers_map_sidebar_tooltips_status_and_route_overlay() {
        let mut st = test_state("paint");
        st.font_regular = unsafe { make_font(15, false) };
        st.font_bold = unsafe { make_font(15, true) };
        st.font_small = unsafe { make_font(13, false) };
        assert!(!st.font_regular.is_null() && !st.font_bold.is_null() && !st.font_small.is_null());

        let mut c0 = category("card", "Collectibles", true, vec![0, 1]);
        c0.name = "Collectible cards".into();
        c0.pays_money = true;
        c0.reward = "$ Cash";
        let c1 = category("shop", "Places", false, vec![2]);
        let mut m0 = marker("m0", 0, 0.5, 0.5);
        m0.name = "A&B Marker".into();
        m0.area = "Vice Beach".into();
        m0.desc = "A long description that wraps across lines in the tooltip card.".into();
        let mut m1 = marker("m1", 0, 0.45, 0.45);
        m1.name = "Second Marker".into();
        m1.desc = "Another tooltip body".into();
        let m2 = marker("m2", 1, 0.5, 0.5);
        st.data = MapData {
            categories: vec![c0, c1],
            markers: vec![m0, m1, m2],
            ..MapData::default()
        };
        st.enabled_cats = ["card", "shop"].into_iter().map(String::from).collect();
        mark_found(&mut st, "m2");
        st.cam.center_u = 0.5;
        st.cam.center_v = 0.5;
        st.cam.zoom = 10.0;
        st.cam.rotation = 0.0;
        st.search_text.clear();
        st.rebuild_list_rows();
        st.recompute_found_counts();
        st.hovered_marker = Some(0);
        st.aimed_marker = Some(1);
        st.selected_marker = Some(0);
        st.tip_step = Some(TIP_FOLLOW);
        st.progress.custom_pins = vec![
            CustomPin { u: 0.4, v: 0.4, label: "Pin 1".into() },
            CustomPin { u: 0.6, v: 0.6, label: "Pin 2".into() },
        ];
        st.waypoints = WaypointExchange::new(Some((0.0, 0.0)));
        st.live.player = Some(LivePlayer {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            fwd_x: 0.0,
            fwd_y: 1.0,
            u: 0.5,
            v: 0.5,
        });
        st.trail.record(0.49, 0.50);
        st.trail.record(0.50, 0.50);
        // Exercise every shared consent-card variant in this paint.
        st.install_targets = TargetReport {
            targets: vec![runner::InstallTarget {
                scripts_dir: PathBuf::from(r"C:\Runner\scripts"),
                sync_path: PathBuf::from(r"C:\Runner\scripts\gtavimap_sync.luau"),
                plugin_dir: PathBuf::from(r"C:\Runner\plugins"),
                asi_path: PathBuf::from(r"C:\Runner\plugins\gtavimap_route.asi"),
                needs_sync: true,
                needs_asi: true,
                mod_dll_present: false,
            }],
        };
        st.progress.wishlist_radar_prompted = false;
        st.pending_update = Some("0.6.13".into());
        st.pending_bulk_action = Some(BulkChoice::All);

        unsafe {
            let screen = GetDC(std::ptr::null_mut());
            assert!(!screen.is_null(), "screen DC for smoke paint");
            let mem = CreateCompatibleDC(screen);
            let bmp = CreateCompatibleBitmap(screen, 1280, 800);
            let old = SelectObject(mem, bmp);
            st.paint(mem);
            let cards = st.prompt_layout_for_dc(mem);
            assert_eq!(cards.len(), 4, "all four consent cards laid out");
            for card in &cards {
                assert_eq!(
                    GetPixel(mem, card.rect.x + 2, card.rect.y + 2),
                    rgb_to_colorref(0x111622),
                    "card body rendered: {:?}",
                    card.kind
                );
            }
            st.pending_bulk_action = None;
            let cards = st.prompt_layout_for_dc(mem);
            let wishlist = cards.iter().find(|c| c.kind == PromptKind::Wishlist).unwrap();
            let no = prompt_center(wishlist.buttons[1].rect);
            assert!(matches!(
                st.handle_click_with_cards(no.0, no.1, false, &cards),
                ClickAction::None
            ));
            assert!(st.progress.wishlist_radar_prompted && !st.progress.wishlist_radar_enabled);
            let map_px = GetPixel(mem, 900, 600);
            let sidebar_px = GetPixel(mem, 5, 300);
            let status_px = GetPixel(mem, 5, 790);
            assert_eq!(map_px, rgb_to_colorref(render::DAY_BG), "empty map shows day background");
            assert_ne!(sidebar_px, u32::MAX, "sidebar painted");
            assert_ne!(status_px, u32::MAX, "status bar painted");
            // Cached sidebar rows must use transparent glyph backgrounds, like the backbuffer.
            assert_eq!(
                GetBkMode(st.rows_cache.as_ref().expect("sidebar rows cache").dc),
                TRANSPARENT as i32,
                "cached sidebar rows draw text with opaque white boxes without this"
            );

            // Text-scale slider path recreates fonts, clamps the scale, and repaints.
            st.apply_text_scale(1.5, false);
            assert_eq!(st.progress.text_scale, 1.5);
            assert!(!st.font_regular.is_null() && !st.font_bold.is_null() && !st.font_small.is_null());
            st.apply_text_scale(1.5, false);
            st.apply_text_scale(9.0, false);
            assert_eq!(st.progress.text_scale, TEXT_SCALE_MAX);
            st.paint(mem);
            // Repeated text-scale changes with a live cached sidebar must not leak GDI
            // objects: old fonts used to stay selected in the cache DC, so DeleteObject failed.
            let gdi_before = GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS);
            for i in 0..12 {
                st.apply_text_scale(1.0 + i as f32 * 0.06, false);
                st.paint(mem);
            }
            let gdi_after = GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS);
            assert!(
                gdi_after <= gdi_before + 2,
                "GDI objects grew from {gdi_before} to {gdi_after} across text-scale changes"
            );
            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
            ReleaseDC(std::ptr::null_mut(), screen);
            DeleteObject(st.font_regular);
            DeleteObject(st.font_bold);
            DeleteObject(st.font_small);
        }
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn parked_categories_survive_partial_upstream_data_and_return_when_restored() {
        let mut st = test_state("parked_cats");
        let cards = category("card", "Collectibles", true, vec![]);
        let future = category("future-kind", "Collectibles", true, vec![]);

        // Saved selection has a key the current upstream data lacks.
        let saved: HashSet<String> = ["card", "future-kind"].into_iter().map(String::from).collect();
        let none = HashSet::new();
        let (enabled, parked) = split_enabled_categories(&saved, &none, std::slice::from_ref(&cards), false);
        assert_eq!(enabled, HashSet::from(["card".to_string()]));
        assert_eq!(parked, HashSet::from(["future-kind".to_string()]));
        st.enabled_cats = enabled;
        st.parked_cats = parked;
        st.save_progress();
        let (prog, _) = UserProgress::load(&st.progress_path);
        let on_disk = prog.enabled_categories.expect("enabled saved");
        assert!(on_disk.contains("card") && on_disk.contains("future-kind"), "parked key stays in progress.json");

        // Upstream returns the key: it is enabled again without user action.
        let mut again = st.enabled_cats.clone();
        again.extend(st.parked_cats.iter().cloned());
        let (enabled2, parked2) = split_enabled_categories(&again, &st.parked_cats, &[cards, future], false);
        assert_eq!(enabled2, HashSet::from(["card".to_string(), "future-kind".to_string()]));
        assert!(parked2.is_empty());

        // A parked legacy parent expands once its child kinds return, even after the one-time pass.
        let legacy: HashSet<String> = ["card", "weapon"].into_iter().map(String::from).collect();
        let legacy_parked: HashSet<String> = ["weapon"].into_iter().map(String::from).collect();
        let no_children = vec![category("card", "Collectibles", true, vec![])];
        let (en, pk) = split_enabled_categories(&legacy, &legacy_parked, &no_children, false);
        assert_eq!(en, HashSet::from(["card".to_string()]));
        assert_eq!(pk, HashSet::from(["weapon".to_string()]), "legacy parent waits while its kinds are missing");
        let with_weapons = vec![
            category("card", "Collectibles", true, vec![]),
            category("weapon-unique", "Collectibles", true, vec![]),
            category("weapon-pickup", "Other", false, vec![]),
        ];
        let (en2, pk2) = split_enabled_categories(&legacy, &pk, &with_weapons, false);
        assert_eq!(
            en2,
            HashSet::from(["card".to_string(), "weapon-unique".to_string(), "weapon-pickup".to_string()])
        );
        assert!(pk2.is_empty(), "expanded legacy parent is no longer parked");

        // An explicit user change (bulk action) clears parked keys.
        st.parked_cats = HashSet::from(["future-kind".to_string()]);
        st.apply_bulk_category_action(BulkChoice::All);
        assert!(st.parked_cats.is_empty());

        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn live_runner_root_from_custom_folder_is_persisted_to_progress() {
        let mut st = test_state("runner_root");
        let root = st.exe_dir.join("CustomVodka");
        std::fs::create_dir_all(root.join("data").join("7952987A")).unwrap();
        st.live.set_runner_root(Some(root.clone()));
        assert!(st.adopt_live_runner_root());
        assert_eq!(st.progress.runner_dir.as_deref(), Some(root.to_string_lossy().as_ref()));
        let (prog, _) = UserProgress::load(&st.progress_path);
        assert_eq!(prog.runner_dir.as_deref(), st.progress.runner_dir.as_deref());
        assert!(!st.adopt_live_runner_root(), "unchanged root does not rewrite progress");
        // An invalid folder is ignored and leaves the remembered root alone.
        st.live.set_runner_root(Some(st.exe_dir.join("missing")));
        assert_eq!(st.live.runner_root().map(|p| p.to_path_buf()), Some(root));
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn wishlist_radar_prompt_gating_snooze_and_toggle() {
        let mut st = test_state("wishlist");
        st.progress.wishlist_radar_prompted = false;
        st.progress.wishlist_radar_enabled = false;
        // Prompt waits until save state is known so complete saves never flash it.
        st.wishlist_save_ready = false;
        assert!(!st.should_show_wishlist_prompt());
        st.wishlist_save_ready = true;
        assert!(st.should_show_wishlist_prompt());

        // Completed save suppresses prompt silently.
        st.wishlist_save.completed = true;
        assert!(!st.should_show_wishlist_prompt());
        st.wishlist_save.completed = false;
        assert!(st.should_show_wishlist_prompt());

        // Clicking inside the prompt card body is swallowed instead of toggling the map.
        let cards = st.prompt_layout(|_, _, _| 0);
        let card = cards.iter().find(|c| c.kind == PromptKind::Wishlist).expect("wishlist prompt card");
        assert!(matches!(
            st.handle_click_with_cards(card.rect.x + 4, card.rect.y + 4, false, &cards),
            ClickAction::None
        ));
        assert!(!st.progress.wishlist_radar_enabled && !st.progress.wishlist_radar_prompted);

        // Clicking Yes on the first-open card enables radar & persists, but stays hidden while locked.
        let car = LiveWishlistCar {
            model: "italirsx".into(),
            name: "Grotti Itali RSX".into(),
            x: 100.0,
            y: 200.0,
            z: 10.0,
            dist_m: 120,
            dir: "NE".into(),
        };
        st.live.mod_wishlist = Some(live::LiveWishlistState {
            unlocked: false,
            completed: false,
            delivered_models: HashSet::new(),
            cars: vec![car.clone()],
        });
        click_prompt_button(&mut st, PromptKind::Wishlist, 0, false);
        assert!(st.progress.wishlist_radar_prompted && st.progress.wishlist_radar_enabled);
        assert!(st.visible_wishlist_cars().next().is_none(), "hidden until mission unlocked");

        // Unlocking mission reveals the spotted car.
        st.wishlist_save.unlocked = true;
        assert_eq!(st.visible_wishlist_cars().cloned().collect::<Vec<_>>(), vec![car.clone()]);

        // Snoozing hides the current car until it leaves the loaded area, then resets.
        st.snooze_wishlist_cars();
        assert!(st.visible_wishlist_cars().next().is_none());
        assert_eq!(st.progress.wishlist_snooze_seq, 1);
        let (saved, _) = UserProgress::load(&st.progress_path);
        assert_eq!(saved.wishlist_snooze_seq, 1, "snooze seq persists across app restart");
        st.live.mod_wishlist.as_mut().unwrap().cars.clear();
        st.sync_wishlist_snooze();
        assert!(st.wishlist_snoozed.is_empty());
        st.live.mod_wishlist.as_mut().unwrap().cars.push(car.clone());
        assert_eq!(st.visible_wishlist_cars().cloned().collect::<Vec<_>>(), vec![car.clone()]);

        // Delivered model or completed mission never shows again.
        st.wishlist_save.delivered_models.insert("italirsx".into());
        assert!(st.visible_wishlist_cars().next().is_none());
        st.wishlist_save.delivered_models.clear();
        st.wishlist_save.completed = true;
        assert!(st.visible_wishlist_cars().next().is_none());
        st.wishlist_save.completed = false;

        // Disabling via toggle hides and persists to progress.json.
        st.set_wishlist_radar_enabled(false);
        assert!(!st.progress.wishlist_radar_enabled && st.visible_wishlist_cars().next().is_none());
        let (p, _) = UserProgress::load(&st.progress_path);
        assert!(p.wishlist_radar_prompted && !p.wishlist_radar_enabled);
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn wishlist_popup_position_clamps_to_a_valid_monitor() {
        let (x, y) = clamp_wishlist_pos(1_000_000, -1_000_000, 288, 96);
        let rc = RECT { left: x, top: y, right: x + 288, bottom: y + 96 };
        unsafe {
            let mon = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
            assert!(!mon.is_null());
            let mut mi: MONITORINFO = std::mem::zeroed();
            mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            assert!(GetMonitorInfoW(mon, &mut mi) != 0);
            assert!(x >= mi.rcWork.left && x + 288 <= mi.rcWork.right);
            assert!(y >= mi.rcWork.top && y + 96 <= mi.rcWork.bottom);
        }
    }

    #[test]
    fn wishlist_over_game_secret_flag_controls_topmost_and_minimized_visibility() {
        assert_eq!(wishlist_window_ex_style(false), WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW);
        assert_eq!(
            wishlist_window_ex_style(true),
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST
        );
        assert!(wishlist_window_should_hide(false, true, false));
        assert!(!wishlist_window_should_hide(false, true, true));
        assert!(wishlist_window_should_hide(true, false, true));

        let mut st = test_state("wl_over_game");
        st.progress.wishlist_over_game = true;
        st.save_progress();
        let (p, _) = UserProgress::load(&st.progress_path);
        assert!(p.wishlist_over_game);
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn tooltip_screenshot_note_labels_missing_loading_and_failed_images() {
        assert_eq!(tooltip_screenshot_note(true, true, false), "");
        assert_eq!(tooltip_screenshot_note(false, true, false), "Loading screenshot...");
        assert_eq!(tooltip_screenshot_note(false, false, false), "No image");
        assert_eq!(tooltip_screenshot_note(false, true, true), "No image");
        assert_eq!(tooltip_screenshot_note(false, false, true), "No image");
    }

    #[test]
    fn update_card_requires_install_click_before_swap() {
        let mut st = test_state("update_consent");
        st.update_slot.lock().unwrap().replace("0.6.13".into());
        st.apply_update_checked();
        assert_eq!(st.pending_update.as_deref(), Some("0.6.13"));
        assert!(!st.update_install_approved);

        click_prompt_button(&mut st, PromptKind::Update, 0, false);
        assert_eq!(st.pending_update, None);
        assert!(st.update_install_approved);
        assert!(st.loading_msg.contains("0.6.13"));

        st.update_install_approved = false;
        st.pending_update = Some("0.6.14".into());
        click_prompt_button(&mut st, PromptKind::Update, 1, false);
        assert_eq!(st.pending_update, None);
        assert!(!st.update_install_approved);
        assert!(st.loading_msg.contains("skipped"));
        assert_eq!(st.progress.skipped_update.as_deref(), Some("0.6.14"));
        let (saved, _) = UserProgress::load(&st.progress_path);
        assert_eq!(saved.skipped_update.as_deref(), Some("0.6.14"), "skipped tag persists across launches");

        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn app_state_built_from_progress_file_round_trips_change_save_reload() {
        let mut st = test_state("progress_file");
        let mut seeded = UserProgress::default();
        seeded.found.mark_found("seed");
        seeded.fastest_game_gps = true;
        seeded.hide_collected = true;
        seeded.center_u = Some(0.25);
        seeded.center_v = Some(0.75);
        seeded.zoom = Some(11.5);
        seeded.enabled_categories = Some(HashSet::from(["card".to_string()]));
        seeded.waypoint = Some((10.0, 20.0));
        seeded.text_scale = 9.0;
        seeded.open_count = 4;
        seeded.aim_with_player = true;
        seeded.onboarding_rev = ONBOARDING_REV;
        seeded.fastest_gps_default_migrated = true;
        seeded.save(&st.progress_path).unwrap();

        let (loaded, warn) = UserProgress::load(&st.progress_path);
        assert!(warn.is_none());
        let restored = restore_progress(loaded);
        st.waypoints = restored.waypoints;
        st.progress = restored.progress;
        st.enabled_cats = restored.enabled_cats;
        st.parked_cats = HashSet::new();
        st.enabled_cats_unset = restored.enabled_cats_unset;
        st.cam = restored.cam;
        assert_eq!(st.waypoints.waypoint(), Some((10.0, 20.0)));
        assert_eq!(st.progress.open_count, 5);
        assert_eq!(st.progress.text_scale, TEXT_SCALE_MAX);
        assert_eq!((st.cam.center_u, st.cam.center_v, st.cam.zoom), (0.25, 0.75, 11.5));

        st.progress.fastest_game_gps = false;
        st.progress.hide_collected = false;
        st.progress.aim_with_player = false;
        st.progress.found.mark_found("next");
        st.enabled_cats = HashSet::from(["card".to_string()]);
        st.parked_cats = HashSet::from(["parked-key".to_string()]);
        st.cam.center_u = 0.4;
        st.cam.center_v = 0.6;
        st.cam.zoom = 12.0;
        st.waypoints = WaypointExchange::new(Some((30.0, 40.0)));
        st.save_progress();

        let (reloaded, warn) = UserProgress::load(&st.progress_path);
        assert!(warn.is_none());
        assert!(!reloaded.fastest_game_gps && !reloaded.hide_collected);
        assert!(reloaded.aims_at_camera());
        assert!(reloaded.found.contains("seed") && reloaded.found.contains("next"));
        assert_eq!((reloaded.center_u, reloaded.center_v, reloaded.zoom), (Some(0.4), Some(0.6), Some(12.0)));
        assert_eq!(
            reloaded.enabled_categories,
            Some(HashSet::from(["card".to_string(), "parked-key".to_string()]))
        );
        assert_eq!(reloaded.waypoint, Some((30.0, 40.0)));
        assert_eq!(reloaded.open_count, 5);
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn jump_to_marker_preserves_parked_cats_and_refresh_resets_save_sync() {
        let mut st = test_state("jump_refresh");
        st.data = MapData {
            categories: vec![category("card", "Collectibles", true, vec![0])],
            markers: vec![marker("m1", 0, 0.5, 0.5)],
            ..MapData::default()
        };
        st.parked_cats = HashSet::from(["parked-cat".to_string()]);
        st.jump_to_marker(0);
        assert!(st.parked_cats.contains("parked-cat"));
        let (reloaded, _) = UserProgress::load(&st.progress_path);
        assert!(reloaded
            .enabled_categories
            .as_ref()
            .is_some_and(|c| c.contains("card") && c.contains("parked-cat")));

        let stamp = (PathBuf::from("save0"), SystemTime::UNIX_EPOCH);
        st.last_synced_save = Some(stamp.clone());
        st.save_sync_failed = Some(stamp.clone());
        st.data_force_refresh = false;
        *st.pending_data.lock().unwrap() = Some(Ok(MapData::default()));
        st.apply_loaded_data();
        assert_eq!(st.last_synced_save, Some(stamp.clone()));
        assert_eq!(st.save_sync_failed, Some(stamp.clone()));

        st.data_force_refresh = true;
        *st.pending_data.lock().unwrap() = Some(Ok(MapData::default()));
        st.apply_loaded_data();
        assert!(st.last_synced_save.is_none());
        assert!(st.save_sync_failed.is_none());
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn pickup_during_bridge_refresh_does_not_mark_nearby_unfound_pin() {
        let mut st = test_state("bridge_refresh_pickup");
        let make_marker = |key: &str, gx: f64, gy: f64| {
            let mut m = marker(key, 0, 0.5, 0.5);
            m.game_x = gx;
            m.game_y = gy;
            m
        };
        st.data = MapData {
            categories: vec![category("card", "Collectibles", true, vec![0, 1])],
            markers: vec![make_marker("m1", 100.0, 100.0), make_marker("m2", 110.0, 100.0)],
            ..MapData::default()
        };
        let bridge = Arc::new(SaveBridge::test_with_mapping(&[(0xABCD, "m1")]));
        st.save_bridge = Arc::new(Mutex::new(Some(bridge)));
        st.bridge_init_in_flight = true;
        st.live.live_found_counts.insert(0xABCD, 1);
        st.live.live_found_dirty = true;
        st.live.pending_pickups = vec![LivePickup {
            hash: 0xABCD,
            meta_30: 0,
            meta_38: 0x68DF_C7F8,
            x: 105.0,
            y: 100.0,
        }];

        st.sync_live_collectibles();
        assert!(st.progress.found.collected().is_empty());
        assert!(st.live.live_found_dirty);
        assert_eq!(st.live.pending_pickups.len(), 1);

        st.bridge_init_in_flight = false;
        st.sync_live_collectibles();
        assert_eq!(found_keys(&st), HashSet::from(["m1".to_string()]));
        assert!(!st.progress.found.contains("m2"));
        assert!(st.live.pending_pickups.is_empty());
        st.tiles.shutdown();
        let _ = std::fs::remove_dir_all(&st.exe_dir);
    }

    #[test]
    fn marker_status_varies_by_category_type() {
        let cases = [
            ("safehouse", "Places", "[PLACE]", "[VISITED]", COL_MUTED),
            ("fence", "Crime", "[SPOT]", "[VISITED]", COL_MUTED),
            ("flamingo", "Collectibles", "[SMASH]", "[SMASHED]", COL_AMBER),
            ("bank", "Crime", "[ROB]", "[ROBBED]", COL_AMBER),
            ("gang-compound", "Crime", "[CLEAR]", "[CLEARED]", COL_AMBER),
            ("waink", "Collectibles", "[SCAN]", "[SCANNED]", COL_AMBER),
            ("loot", "Collectibles", "[LOOT]", "[LOOTED]", COL_AMBER),
            ("vehicle-request-randy", "Collectibles", "[CAR]", "[DELIVERED]", COL_AMBER),
            ("race", "Activities", "[RACE]", "[DONE]", COL_AMBER),
            ("stunt", "Activities", "[TODO]", "[DONE]", COL_AMBER),
            ("fishing", "Activities", "[SPOT]", "[VISITED]", COL_MUTED),
            ("event", "Activities", "[EVENT]", "[SEEN]", COL_MUTED),
            ("card", "Collectibles", "[FIND]", "[FOUND]", COL_AMBER),
            ("easteregg", "Other", "[FIND]", "[FOUND]", COL_AMBER),
        ];
        for (key, group, todo, done, col) in cases {
            let c = category(key, group, true, vec![]);
            assert_eq!(marker_status(&c, false), (todo, done, col), "{key} unmarked");
            assert_eq!(marker_status(&c, true), (done, done, COL_GREEN), "{key} marked");
        }
    }

    #[test]
    fn follow_frame_pacing_caps_rate_and_leaves_idle_gap() {
        assert_eq!(follow_frame_interval(true), Duration::from_millis(16));
        assert_eq!(follow_frame_interval(false), Duration::from_millis(33));

        let t0 = Instant::now();
        // Fast 3 ms paint hits the target cadence (60 Hz focused, 30 Hz unfocused).
        let fast_end = t0 + Duration::from_millis(3);
        assert_eq!(next_frame_deadline(t0, fast_end, true), t0 + Duration::from_millis(16));
        assert_eq!(next_frame_deadline(t0, fast_end, false), t0 + Duration::from_millis(33));

        // Slow 28 ms paint still enforces a breather so CPU never spins back-to-back.
        let slow_end = t0 + Duration::from_millis(28);
        assert_eq!(next_frame_deadline(t0, slow_end, true), slow_end + Duration::from_millis(4));
        assert_eq!(next_frame_deadline(t0, slow_end, false), slow_end + Duration::from_millis(12));

        // Unfocused non-animating repaints (e.g. WM_TIMER / WM_TILE_READY) defer until due;
        // focused non-animating repaints (clicks/drags) paint immediately.
        assert!(should_defer_paint(false, false, true, false));
        assert!(!should_defer_paint(false, false, true, true));
        assert!(should_defer_paint(false, true, false, true));
        assert!(!should_defer_paint(true, true, true, false));
    }

    #[test]
    fn rect_contains_distinguishes_same_monitor_cover_from_side_monitor() {
        let monitor1 = [0, 0, 1920, 1080];
        let map_on_m1 = [100, 100, 1380, 900];
        let map_on_m2 = [1920, 0, 3200, 800];
        let map_split = [1500, 0, 2200, 800];
        assert!(rect_contains(monitor1, map_on_m1));
        assert!(rect_contains(monitor1, monitor1));
        assert!(!rect_contains(monitor1, map_on_m2));
        assert!(!rect_contains(monitor1, map_split));
        // A window hanging slightly past the bottom edge of a 1080p screen still
        // counts as covered by a 1080p fullscreen game once clipped to screen bounds.
        let hanging_off_bottom = [133, 125, 1717, 1117];
        let clipped = rect_intersect(hanging_off_bottom, monitor1).unwrap();
        assert_eq!(clipped, [133, 125, 1717, 1080]);
        assert!(rect_contains(monitor1, clipped));
        assert!(rect_intersect([2000, 0, 2500, 500], monitor1).is_none());
    }
}
