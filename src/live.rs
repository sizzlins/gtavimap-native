//! Read-only live game telemetry (larp.exe via ReadProcessMemory — zero edits to larp.exe,
//! so the shader/pipeline cache is never invalidated) and unencrypted ASAV save-header watcher.

use crate::coords::{game_to_uv, WORLD_LEFT, WORLD_SIZE, WORLD_TOP};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_BAD_LENGTH, FILETIME, HANDLE,
    INVALID_HANDLE_VALUE, STILL_ACTIVE,
};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW,
    MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Memory::{
    VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY,
    PAGE_READWRITE, PAGE_WRITECOPY,
};
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

use crate::runner::{self, RunnerLayout, TargetReport};

/// Supported runner executables (VODKA, VODKA Continued, LarpCity, Tequila,
/// and Darner), most preferred first.
pub(crate) const TARGET_EXES: &[&str] =
    &["vodka.exe", "vodka-continued.exe", "larp.exe", "tequila.exe", "darner.exe"];
/// GTA VI Xbox Series build 1.0.2.1 BLAKE3 prefix & PE header fingerprints.
const BUILD_1_0_2_1_PREFIX: &str = "b99f876b74d4a77f";
const BUILD_1_0_2_1_COFF_TIMESTAMP: u32 = 0x6AF7_83D4;
const BUILD_1_0_2_1_PE_IMAGE_SIZE: u32 = 184_995_840; // 0x0B06_D000
const LOCAL_PLAYER_RVA: usize = 0x0ab5_6e38;
/// CCollectableManager* singleton RVA for build 1.0.2.1 (from COLLECTABLE::_COLLECTABLE_GET_NUM_FOUND).
const COLLECTABLE_MGR_RVA: usize = 0x09dc_62b8;
/// Final rendered camera frame in `.data` for build 1.0.2.1 (`0x14A02CF40`).
/// `CAMERA::GET_FINAL_RENDERED_CAM_ROT` (impl `0x03CE1A50` -> `0x0520BD90`)
/// reads this basis; its first row is `[cos yaw, sin yaw, 0]` in RAGE radians.
const FINAL_RENDERED_CAM_BASIS_RVA: usize = 0x0A02_CF40;
const ENTITY_TYPE_PED: u8 = 3;
const SAVE_TITLE_SUBDIR: &str = r"saves\0009000000000001\00000000-0000-0000-0000-00007952987a";

#[derive(Debug, Clone, PartialEq)]
pub struct LivePlayer {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    /// Unit forward vector in game-world XY plane (fwd_x = East, fwd_y = North).
    pub fwd_x: f64,
    pub fwd_y: f64,
    pub u: f64,
    pub v: f64,
}

/// Cheap read-only sample for the present loop: player world position and the
/// direct camera forward vector when the rendered camera matrix is readable.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionSample {
    pub x: f64,
    pub y: f64,
    pub cam_fwd: Option<(f64, f64)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SaveInfo {
    pub mission: String,
    pub slot: String,
    pub chapter_hint: Option<u8>,
    pub completion_pct: f32,
    pub path: PathBuf,
    pub modified: SystemTime,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveRoute {
    pub waypoint: (f64, f64),
    pub length_m: f64,
    pub points_uv: Vec<(f64, f64)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LivePickup {
    pub hash: u32,
    pub meta_30: u32,
    pub meta_38: u32,
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveWishlistCar {
    pub model: String,
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub dist_m: i32,
    pub dir: String,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct LiveWishlistState {
    pub unlocked: bool,
    pub completed: bool,
    pub delivered_models: HashSet<String>,
    pub cars: Vec<LiveWishlistCar>,
}

/// Owns one game process handle. Cloned into background scan jobs through an
/// `Arc`, so closing is deferred until the last in-flight scan finishes.
struct ProcessHandle(HANDLE);

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

// SAFETY: Win32 process handles are kernel objects that may be used from any thread.
unsafe impl Send for ProcessHandle {}
unsafe impl Sync for ProcessHandle {}

struct AttachedGame {
    handle: Arc<ProcessHandle>,
    pid: u32,
    exe_name: String,
    game_base: usize,
    title_id: String,
    root: Option<PathBuf>,
    runner_root: Option<PathBuf>,
    session_started_at: SystemTime,
}

struct AttachOutcome {
    game: Option<AttachedGame>,
    access_denied: bool,
}

struct CollectibleScanJob {
    gen: u64,
    handle: Arc<ProcessHandle>,
    game_base: usize,
    vtable_kind: HashMap<u64, u8>,
    scan_pos: (f64, f64),
    proximity_ok: bool,
}

struct CollectibleScanOutcome {
    gen: u64,
    vtable_kind: HashMap<u64, u8>,
    snapshot: Option<HashMap<u32, (u32, u64)>>,
    scan_pos: (f64, f64),
    proximity_ok: bool,
}

enum ScanResult {
    Attach(AttachOutcome),
    Collectibles(CollectibleScanOutcome),
}

#[derive(Clone, Debug, PartialEq)]
pub enum RouteUpdate {
    Active(LiveRoute),
    Cleared,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WaypointTarget {
    Plugin,
    Script(PathBuf),
}

impl WaypointTarget {
    pub fn via(&self) -> &'static str {
        match self {
            Self::Plugin => "plugin",
            Self::Script(_) => "VISE mod",
        }
    }

    pub fn write(&self, live: &LiveTracker, pin: Option<(f64, f64)>) -> std::io::Result<()> {
        match self {
            Self::Plugin => match pin {
                Some((x, y)) => live.write_waypoint_cmd(x, y, false),
                None => live.write_waypoint_cmd(0.0, 0.0, true),
            },
            Self::Script(path) => match pin {
                Some((x, y)) => crate::waypoint::write_waypoint_request(path, x, y, false),
                None => crate::waypoint::write_waypoint_request(path, 0.0, 0.0, true),
            },
        }
    }
}

pub struct LiveTracker {
    proc_handle: Option<Arc<ProcessHandle>>,
    pid: u32,
    exe_name: String,
    /// Optional exact runner process names override (for GTA VI forks), joined by ", ".
    watch_exe: Option<String>,
    game_base: usize,
    title_id: String,
    layout: Option<RunnerLayout>,
    #[cfg(test)]
    test_candidate_layouts: Option<Vec<RunnerLayout>>,
    last_proc_scan: Option<Instant>,
    last_save_scan: Option<Instant>,
    last_collectible_scan: Option<Instant>,
    last_collectible_scan_player: Option<(f64, f64)>,
    mod_file: Option<PathBuf>,
    mod_file_mtime: Option<SystemTime>,
    /// Lower bound for mod writes from the current game session (game process
    /// start time, or attach time if the process timestamp is unavailable).
    pub session_started_at: Option<SystemTime>,
    /// Unit camera forward (East, North), read from the rendered camera matrix
    /// every poll when available; falls back to the mod's `cam_yaw`.
    pub cam_fwd: Option<(f64, f64)>,
    /// True once `cam_fwd` came from the 60 Hz game-memory camera matrix.
    pub cam_fwd_direct: bool,
    /// Waypoint the mod last reported: outer `None` = no report yet (old mod
    /// or mod absent), `Some(None)` = game has no destination,
    /// `Some(Some((x, y)))` = active destination in game-world metres.
    pub mod_waypoint: Option<Option<(f64, f64)>>,
    pub mod_waypoint_mtime: Option<SystemTime>,
    /// Ids the `gtavimap_sync.luau` VISE mod reports as done (robberies, stunts, gang ops, owned unique weapons).
    pub mod_done: HashSet<u32>,
    pub mod_done_dirty: bool,
    mod_done_loaded: bool,
    mod_done_ignore_before_ms: Option<u64>,
    /// Randy's Wish List live status and currently loaded cars reported by `gtavimap_sync.luau`.
    pub mod_wishlist: Option<LiveWishlistState>,
    route_file: PathBuf,
    route_file_mtime: Option<SystemTime>,
    last_route_scan: Option<Instant>,
    route_cfg_file: PathBuf,
    waypoint_cmd_file: PathBuf,
    route_observation: Option<RouteUpdate>,
    vtable_kind: HashMap<u64, u8>,
    collectibles_seeded: bool,
    pub player: Option<LivePlayer>,
    pub save: Option<SaveInfo>,
    pub live_found_counts: HashMap<u32, u32>,
    pub pending_pickups: Vec<LivePickup>,
    pub live_found_dirty: bool,
    pub game_running: bool,
    pub access_denied: bool,
    attach_in_flight: bool,
    scan_tx: Sender<ScanResult>,
    scan_rx: Receiver<ScanResult>,
    /// Bumped on every detach so results from an earlier game session are dropped.
    scan_gen: u64,
    /// Generation of the collectible scan currently running, 0 when none.
    collectible_scan_in_flight: u64,
}

impl Drop for LiveTracker {
    fn drop(&mut self) {
        self.detach();
    }
}

impl LiveTracker {
    /// Build a tracker with an optional custom process name and a remembered
    /// (or hand-set) runner root, used before auto-detection.
    pub fn with_config(watch_exe: Option<String>, runner_dir: Option<PathBuf>) -> Self {
        let mut tracker = Self::new();
        tracker.set_watch_exe(watch_exe);
        tracker.set_runner_root(runner_dir);
        tracker
    }

    /// Override the runner process names to watch (None keeps `TARGET_EXES`).
    pub fn set_watch_exe(&mut self, watch_exe: Option<String>) {
        let next = normalize_watch_exe(watch_exe.as_deref());
        if next != self.watch_exe {
            self.watch_exe = next;
            self.detach();
            self.last_proc_scan = None;
        }
    }

    pub fn watch_exe(&self) -> Option<&str> {
        self.watch_exe.as_deref()
    }

    pub fn set_mod_done_ignore_before_ms(&mut self, ms: Option<u64>) {
        self.mod_done_ignore_before_ms = ms;
        if ms.is_some() {
            self.mod_done.clear();
            self.mod_done_loaded = false;
            self.mod_done_dirty = false;
        }
    }

    pub fn mod_done_ignore_before_ms(&self) -> Option<u64> {
        self.mod_done_ignore_before_ms
    }

    pub fn mod_file_mtime_ms(&self) -> Option<u64> {
        self.mod_file_mtime
            .or_else(|| {
                self.mod_file
                    .as_ref()
                    .and_then(|p| fs::metadata(p).and_then(|m| m.modified()).ok())
            })
            .and_then(system_time_ms)
    }

    /// Override the runner root (folder holding `data\7952987A`, or the runner
    /// install with its exe/plugins/scripts for non-portable VODKA). Ignored
    /// when the folder is neither, so a wrong or stale `runner_dir` falls back
    /// to auto-detection.
    pub fn set_runner_root(&mut self, root: Option<PathBuf>) {
        let Some(root) = root.filter(|p| runner::has_game_data(p) || runner::is_runner_root(p)) else {
            return;
        };
        let data_root = if runner::has_game_data(&root) {
            Some(root.clone())
        } else {
            runner::resolve_data_root_for_runner(&root)
                .or_else(|| self.layout.as_ref().and_then(|l| l.data_root.clone()))
        };
        self.layout = Some(RunnerLayout::new(data_root, root));
    }

    fn candidate_layouts(&self) -> Vec<RunnerLayout> {
        #[cfg(test)]
        if let Some(ref override_layouts) = self.test_candidate_layouts {
            return override_layouts.clone();
        }
        runner::candidate_layouts(self.layout.as_ref())
    }

    /// Runner install folder currently known (remembered, resolved from the
    /// running game, or auto-detected). The UI persists it so custom folders
    /// work offline.
    pub fn runner_root(&self) -> Option<&Path> {
        self.layout.as_ref().map(|l| l.install_root.as_path())
    }

    pub fn new() -> Self {
        let layout = runner::discover_layout();
        let (scan_tx, scan_rx) = std::sync::mpsc::channel();
        Self {
            proc_handle: None,
            pid: 0,
            exe_name: String::new(),
            watch_exe: None,
            game_base: 0,
            title_id: "7952987A".into(),
            layout,
            #[cfg(test)]
            test_candidate_layouts: None,
            // None = due immediately on startup without subtracting from boot-time Instant.
            last_proc_scan: None,
            last_save_scan: None,
            last_collectible_scan: None,
            last_collectible_scan_player: None,
            vtable_kind: HashMap::new(),
            collectibles_seeded: false,
            player: None,
            save: None,
            live_found_counts: HashMap::new(),
            pending_pickups: Vec::new(),
            live_found_dirty: false,
            game_running: false,
            mod_file: None,
            mod_file_mtime: None,
            session_started_at: None,
            cam_fwd: None,
            cam_fwd_direct: false,
            mod_waypoint: None,
            mod_waypoint_mtime: None,
            mod_done: HashSet::new(),
            mod_done_dirty: false,
            mod_done_loaded: false,
            mod_done_ignore_before_ms: None,
            mod_wishlist: None,
            route_file: std::env::temp_dir().join("gtavimap_route_path.txt"),
            route_file_mtime: None,
            last_route_scan: None,
            route_cfg_file: std::env::temp_dir().join("gtavimap_route_cfg.txt"),
            waypoint_cmd_file: std::env::temp_dir().join("gtavimap_waypoint_cmd.txt"),
            route_observation: None,
            access_denied: false,
            attach_in_flight: false,
            scan_tx,
            scan_rx,
            scan_gen: 1,
            collectible_scan_in_flight: 0,
        }
    }

    fn handle(&self) -> HANDLE {
        self.proc_handle.as_ref().map_or(ptr::null_mut(), |h| h.0)
    }

    fn detach(&mut self) {
        // Dropping our Arc leaves any in-flight scan holding its own handle
        // until it finishes; bumping the generation makes its result stale.
        self.proc_handle = None;
        self.scan_gen = self.scan_gen.wrapping_add(1).max(1);
        self.collectible_scan_in_flight = 0;
        self.pid = 0;
        self.exe_name.clear();
        self.game_base = 0;
        self.last_collectible_scan = None;
        self.last_collectible_scan_player = None;
        self.vtable_kind.clear();
        self.collectibles_seeded = false;
        self.player = None;
        self.live_found_counts.clear();
        self.pending_pickups.clear();
        self.live_found_dirty = false;
        self.game_running = false;
        self.access_denied = false;
        self.session_started_at = None;
        self.cam_fwd = None;
        self.cam_fwd_direct = false;
        self.mod_waypoint = None;
        self.mod_waypoint_mtime = None;
        self.mod_done.clear();
        self.mod_done_loaded = false;
        self.mod_wishlist = None;
        self.mod_file_mtime = None;
        self.route_observation = Some(RouteUpdate::Cleared);
        self.route_file_mtime = None;
        self.last_route_scan = None;
    }

    fn start_attach_scan(&mut self) {
        if self.attach_in_flight {
            return;
        }
        self.attach_in_flight = true;
        let tx = self.scan_tx.clone();
        let watch = self.watch_exe.clone();
        let root = self.layout.as_ref().and_then(|l| l.data_root.clone());
        std::thread::spawn(move || {
            let outcome = attach_game(watch.as_deref(), root.as_deref());
            let _ = tx.send(ScanResult::Attach(outcome));
        });
    }

    /// Adopt a finished background attach. Returns true when visible state changed.
    fn apply_attach_outcome(&mut self, outcome: AttachOutcome) -> bool {
        let prev_denied = self.access_denied;
        self.access_denied = outcome.access_denied;
        let mut changed = self.access_denied != prev_denied;
        if let Some(game) = outcome.game {
            self.proc_handle = Some(game.handle);
            self.pid = game.pid;
            self.exe_name = game.exe_name;
            self.game_base = game.game_base;
            self.title_id = game.title_id;
            let prev = self.layout.take();
            let data_root = game
                .root
                .or_else(|| prev.as_ref().and_then(|l| l.data_root.clone()));
            let install_root = game
                .runner_root
                .or_else(|| prev.as_ref().map(|l| l.install_root.clone()))
                .or_else(|| data_root.clone());
            if let Some(install_root) = install_root {
                self.layout = Some(RunnerLayout::new(data_root, install_root));
            }
            self.game_running = true;
            self.access_denied = false;
            self.session_started_at = Some(game.session_started_at);
            self.mod_file_mtime = None;
            self.last_save_scan = None;
            changed = true;
        }
        changed
    }

    /// Apply a finished background collectible snapshot. Stale results from an
    /// earlier session are dropped.
    fn apply_collectible_outcome(&mut self, out: CollectibleScanOutcome) {
        if out.gen != self.scan_gen {
            return;
        }
        if self.collectible_scan_in_flight == out.gen {
            self.collectible_scan_in_flight = 0;
        }
        self.vtable_kind = out.vtable_kind;
        let Some(snapshot) = out.snapshot else { return; };
        let (px, py) = out.scan_pos;
        let new_metas: Vec<(u32, u64)> = snapshot
            .iter()
            .filter(|(&k, &(c, _))| c > self.live_found_counts.get(&k).copied().unwrap_or(0))
            .map(|(&k, &(_, meta_ptr))| (k, meta_ptr))
            .collect();
        let counts: HashMap<u32, u32> =
            snapshot.into_iter().map(|(k, (c, _))| (k, c)).collect();
        let pickups = apply_collectible_snapshot(
            &mut self.collectibles_seeded,
            &mut self.live_found_counts,
            &mut self.live_found_dirty,
            counts,
        );
        // Proximity matching uses the scan-time player position; at driving
        // speed that is too far from the pickup, so leave those to exact hashes.
        if out.proximity_ok {
            for key in pickups {
                let meta_ptr = new_metas
                    .iter()
                    .find(|&&(k, _)| k == key)
                    .map(|&(_, mp)| mp)
                    .unwrap_or(0);
                let (meta_30, meta_38) = self.read_meta_cats(meta_ptr);
                self.pending_pickups.push(LivePickup {
                    hash: key,
                    meta_30,
                    meta_38,
                    x: px,
                    y: py,
                });
            }
        }
    }

    /// Drain finished background scans without blocking.
    fn drain_scan_results(&mut self, now: Instant) -> bool {
        let mut changed = false;
        while let Ok(result) = self.scan_rx.try_recv() {
            match result {
                ScanResult::Attach(outcome) => {
                    self.attach_in_flight = false;
                    self.last_proc_scan = Some(now);
                    changed |= self.apply_attach_outcome(outcome);
                }
                ScanResult::Collectibles(outcome) => self.apply_collectible_outcome(outcome),
            }
        }
        changed
    }

    fn start_collectible_scan(&mut self, px: f64, py: f64) {
        let Some(handle) = self.proc_handle.clone() else { return; };
        let gen = self.scan_gen;
        let proximity_ok = self
            .last_collectible_scan_player
            .is_none_or(|(lx, ly)| (px - lx).hypot(py - ly) <= 25.0);
        self.last_collectible_scan_player = Some((px, py));
        self.collectible_scan_in_flight = gen;
        let tx = self.scan_tx.clone();
        let mut job = CollectibleScanJob {
            gen,
            handle,
            game_base: self.game_base,
            vtable_kind: std::mem::take(&mut self.vtable_kind),
            scan_pos: (px, py),
            proximity_ok,
        };
        std::thread::spawn(move || {
            let snapshot = scan_live_collectibles(job.handle.0, job.game_base, &mut job.vtable_kind);
            let _ = tx.send(ScanResult::Collectibles(CollectibleScanOutcome {
                gen: job.gen,
                vtable_kind: job.vtable_kind,
                snapshot,
                scan_pos: job.scan_pos,
                proximity_ok: job.proximity_ok,
            }));
        });
    }

    /// Poll live player position (every call) and latest save header (every 3s).
    /// Returns `true` if any visible live/save state changed and the UI should repaint.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let now = Instant::now();
        changed |= self.drain_scan_results(now);

        // 1. Live larp.exe telemetry. Attaching (process scan + PE header walk) and the
        // 1.5 s collectible table walk run on worker threads; the UI thread only does
        // the two small player and camera reads here.
        if self.proc_handle.is_none() {
            if self.last_proc_scan.map_or(true, |t| now.duration_since(t) >= Duration::from_secs(2)) {
                self.start_attach_scan();
            }
        }

        if self.proc_handle.is_some() {
            match self.read_live_player() {
                ReadStatus::Ok(p) => {
                    let moved = match &self.player {
                        Some(prev) => {
                            // Small thresholds: at 60 Hz a walking player moves ~3 cm per tick.
                            (prev.x - p.x).abs() > 0.01
                                || (prev.y - p.y).abs() > 0.01
                                || (prev.fwd_x - p.fwd_x).abs() > 0.002
                                || (prev.fwd_y - p.fwd_y).abs() > 0.002
                        }
                        None => true,
                    };
                    let (px, py) = (p.x, p.y);
                    if moved {
                        self.player = Some(p);
                        changed = true;
                    }
                    let scan_due = self
                        .last_collectible_scan
                        .map_or(true, |t| now.duration_since(t) >= Duration::from_millis(1500));
                    if scan_due && self.collectible_scan_in_flight == 0 {
                        self.last_collectible_scan = Some(now);
                        self.start_collectible_scan(px, py);
                    }
                }
                ReadStatus::NotInPlay => {
                    // Loading screen or save reload: clear cached RAM collectibles and bump
                    // scan_gen so an in-flight scan from an earlier playthrough cannot refill them.
                    self.collectibles_seeded = false;
                    self.live_found_counts.clear();
                    self.pending_pickups.clear();
                    self.live_found_dirty = false;
                    self.last_collectible_scan_player = None;
                    self.scan_gen = self.scan_gen.wrapping_add(1).max(1);
                    self.collectible_scan_in_flight = 0;
                    if self.player.take().is_some() {
                        changed = true;
                    }
                }
                ReadStatus::ProcessGone => {
                    self.detach();
                    changed = true;
                }
            }
            if self.proc_handle.is_some() {
                let sample = self.read_memory_cam_fwd();
                changed |= self.apply_memory_cam_sample(sample);
            }
        }

        // 2. Save header watcher (works whether game is running or closed)
        if self.last_save_scan.map_or(true, |t| now.duration_since(t) >= Duration::from_secs(3)) {
            self.last_save_scan = Some(now);
            if let Some(root) = self.layout.as_ref().and_then(|l| l.data_root.clone()) {
                let next_save = read_latest_save(&root, &self.title_id);
                if next_save != self.save {
                    self.save = next_save;
                    changed = true;
                }
            }
            if let Some(layout) = self.layout.as_ref() {
                self.mod_file = layout.mod_storage_file(self.exe_name.eq_ignore_ascii_case("larp.exe"));
            }
        }

        // 3. Mod storage: stat first so unchanged polls skip opening a kernel file handle.
        if let Some(path) = self.mod_file.as_ref() {
            if let Ok(mtime) = fs::metadata(path).and_then(|m| m.modified()) {
                if Some(mtime) != self.mod_file_mtime {
                    if let Ok(bytes) = fs::read(path) {
                        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                            self.mod_file_mtime = Some(mtime);
                            let fresh = self.session_started_at.is_some_and(|a| mtime >= a);
                            let mod_done_stale = !fresh
                                && self.mod_done_ignore_before_ms.is_some_and(|cut| {
                                    system_time_ms(mtime).is_some_and(|m| m <= cut)
                                });
                            if !mod_done_stale {
                                if let Some(done) = parse_mod_storage_value(&v) {
                                    self.mod_done_ignore_before_ms = None;
                                    if !self.mod_done_loaded || done != self.mod_done {
                                        self.mod_done_loaded = true;
                                        self.mod_done = done;
                                        self.mod_done_dirty = true;
                                    }
                                }
                            }
                            let cam_fwd = parse_mod_cam_yaw_value(&v).filter(|_| fresh).map(yaw_to_fwd);
                            if !self.cam_fwd_direct && cam_fwd != self.cam_fwd {
                                self.cam_fwd = cam_fwd;
                                changed = true;
                            }
                            if let Some(wp) = parse_mod_waypoint_value(&v) {
                                self.mod_waypoint_mtime = Some(mtime);
                                if self.mod_waypoint != Some(wp) {
                                    self.mod_waypoint = Some(wp);
                                    changed = true;
                                }
                            }
                            let wl_next = if fresh { parse_mod_wishlist_value(&v) } else { None };
                            if self.mod_wishlist != wl_next {
                                self.mod_wishlist = wl_next;
                                changed = true;
                            }
                        }
                    }
                }
            } else if self.mod_wishlist.take().is_some() {
                self.mod_file_mtime = None;
                changed = true;
            }
        } else if self.mod_wishlist.take().is_some() {
            changed = true;
        }

        // 4. Fastest route polyline exported by gtavimap_route.asi (stat-checked at ~7 Hz).
        if self.pid != 0
            && self
                .last_route_scan
                .map_or(true, |t| now.duration_since(t) >= Duration::from_millis(150))
        {
            self.last_route_scan = Some(now);
            if let Ok(mtime) = fs::metadata(&self.route_file).and_then(|m| m.modified()) {
                if Some(mtime) != self.route_file_mtime {
                    if let Ok(text) = fs::read_to_string(&self.route_file) {
                        if let Some(parsed) = parse_route_file(&text, self.pid) {
                            self.route_file_mtime = Some(mtime);
                            self.route_observation = Some(parsed);
                        } else if is_other_pid_route_header(&text, self.pid) {
                            self.route_file_mtime = Some(mtime);
                        }
                    }
                }
            }
        }

        changed
    }

    /// Route file read produced a fresh raw observation for the waypoint exchange.
    pub fn take_route_observation(&mut self) -> Option<RouteUpdate> {
        self.route_observation.take()
    }

    /// Persist the in-game route toggle so `gtavimap_route.asi` picks it up live.
    pub fn write_fastest_gps_setting(&self, enabled: bool) -> std::io::Result<()> {
        write_atomic(&self.route_cfg_file, if enabled { "1\n" } else { "0\n" })
    }

    /// Send a direct waypoint set or clear command to `gtavimap_route.asi`.
    pub fn write_waypoint_cmd(&self, gx: f64, gy: f64, clear: bool) -> std::io::Result<()> {
        if !clear && (!gx.is_finite() || !gy.is_finite()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "non-finite waypoint coordinates",
            ));
        }
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let now_ms = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1);
        let prev = SEQ.fetch_max(now_ms, std::sync::atomic::Ordering::Relaxed);
        let seq = if now_ms <= prev {
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
        } else {
            now_ms
        };
        let body = if clear {
            format!("{seq} clear\n")
        } else if let Some(z) = self.player.as_ref().map(|p| p.z).filter(|z| z.is_finite()) {
            // shortcut: player height stands in for ground height at the pin (no ground-z native RVA yet); hilly or elevated pins far from the player can still sit off-ground.
            format!("{seq} set {gx:.1} {gy:.1} {z:.1}\n")
        } else {
            format!("{seq} set {gx:.1} {gy:.1}\n")
        };
        write_atomic(&self.waypoint_cmd_file, &body)
    }

    #[cfg(test)]
    pub fn test_set_route_cfg_path(&mut self, path: PathBuf) {
        self.route_cfg_file = path;
    }

    #[cfg(test)]
    pub fn test_set_waypoint_cmd_path(&mut self, path: PathBuf) {
        self.waypoint_cmd_file = path;
    }

    /// True if `gtavimap_route.asi` (or `.dll`) is present in the current runner's plugins or mods folder.
    pub fn route_plugin_installed(&self) -> bool {
        if let Some(layout) = self.layout.as_ref() {
            return layout.route_plugin_installed();
        }
        self.candidate_layouts()
            .iter()
            .any(RunnerLayout::route_plugin_installed)
    }

    /// True if `x3GPS` is present in the current runner's plugins or mods folder.
    pub fn x3gps_installed(&self) -> bool {
        if let Some(layout) = self.layout.as_ref() {
            return layout.has_x3gps();
        }
        self.candidate_layouts().iter().any(RunnerLayout::has_x3gps)
    }

    pub fn waypoint_target(&self) -> Option<WaypointTarget> {
        if self.x3gps_installed() {
            return self
                .waypoint_script_path()
                .or_else(|| self.sync_sibling_waypoint_path())
                .map(WaypointTarget::Script);
        }
        if self.route_plugin_installed() {
            Some(WaypointTarget::Plugin)
        } else {
            self.waypoint_script_path().map(WaypointTarget::Script)
        }
    }

    /// When x3GPS owns routing, write `gtavimap_waypoint.luau` beside an already-installed
    /// `gtavimap_sync.luau` so waypoints from GTAVIMap still work via VISE without manual setup.
    fn sync_sibling_waypoint_path(&self) -> Option<PathBuf> {
        let pick = |layout: &RunnerLayout| {
            layout
                .script_dirs()
                .into_iter()
                .find(|d| d.join("gtavimap_sync.luau").is_file())
                .map(|d| d.join("gtavimap_waypoint.luau"))
        };
        if let Some(layout) = self.layout.as_ref() {
            return pick(layout);
        }
        self.candidate_layouts().iter().find_map(pick)
    }

    pub fn target_report(&self, expected_sync: &[u8], expected_asi_sha256: Option<&str>) -> TargetReport {
        runner::target_report(&self.candidate_layouts(), expected_sync, expected_asi_sha256)
    }

    /// Push Randy's Wish List config to every installed VISE `scripts\` directory
    /// that already has `gtavimap_sync.luau` (never drops scripts into folders where
    /// the user has not installed the sync mod).
    pub fn write_wishlist_cfg(
        &self,
        enabled: bool,
        unlocked: bool,
        completed: bool,
        snooze_seq: u32,
        delivered: &[String],
    ) {
        let mod_scripts = self
            .mod_file
            .as_ref()
            .and_then(|f| f.parent())
            .and_then(|d| d.parent());
        let layouts = self.candidate_layouts();
        let dirs: Vec<PathBuf> = runner::unique_script_dirs(&layouts, mod_scripts)
            .into_iter()
            .filter(|d| d.join("gtavimap_sync.luau").is_file())
            .collect();
        if dirs.is_empty() {
            return;
        }
        let body = format_wishlist_cfg_luau(enabled, unlocked, completed, snooze_seq, delivered);
        for dir in dirs {
            let path = dir.join("gtavimap_wishlist_cfg.luau");
            if fs::read_to_string(&path).ok().as_deref() == Some(body.as_str()) {
                continue;
            }
            let _ = write_atomic(&path, &body);
        }
    }

    /// Where the installed waypoint bridge script lives, beside the sync mod's storage.
    /// Requires the script file to already exist so double-clicking never drops an
    /// unsolicited executable script into the runner's scripts folder.
    pub fn waypoint_script_path(&self) -> Option<PathBuf> {
        self.layout.as_ref()?.waypoint_script_path()
    }

    fn read_mem(&self, addr: usize, buf: &mut [u8]) -> bool {
        read_mem_at(self.handle(), addr, buf)
    }

    /// Fast read-only sample of the player position and direct camera heading,
    /// used by the display-refresh present loop. Heavy scans stay in `poll`.
    pub fn sample_motion(&self) -> Option<MotionSample> {
        if self.proc_handle.is_none() {
            return None;
        }
        let ReadStatus::Ok(p) = self.read_live_player() else { return None; };
        Some(MotionSample {
            x: p.x,
            y: p.y,
            cam_fwd: self.read_memory_cam_fwd(),
        })
    }

    /// Read the final rendered camera basis directly from game memory (60 Hz).
    fn read_memory_cam_fwd(&self) -> Option<(f64, f64)> {
        if self.proc_handle.is_none() {
            return None;
        }
        let addr = self.game_base.checked_add(FINAL_RENDERED_CAM_BASIS_RVA)?;
        let mut bytes = [0u8; 8];
        if !self.read_mem(addr, &mut bytes) {
            return None;
        }
        cam_matrix_row0_to_fwd(&bytes)
    }

    /// Apply one direct camera sample from game memory. `None` (zero, corrupt,
    /// or unreadable matrix) drops a previous direct heading and forces the mod
    /// file to be re-read this poll, so the `cam_yaw` fallback takes over.
    fn apply_memory_cam_sample(&mut self, sample: Option<(f64, f64)>) -> bool {
        match sample {
            Some(fwd) => {
                self.cam_fwd_direct = true;
                if self.cam_fwd != Some(fwd) {
                    self.cam_fwd = Some(fwd);
                    return true;
                }
            }
            None if self.cam_fwd_direct => {
                self.cam_fwd_direct = false;
                self.cam_fwd = None;
                self.mod_file_mtime = None;
                return true;
            }
            None => {}
        }
        false
    }

    fn read_u64(&self, addr: usize) -> Option<u64> {
        read_u64_at(self.handle(), addr)
    }

    fn read_live_player(&self) -> ReadStatus {
        let Some(addr) = self.game_base.checked_add(LOCAL_PLAYER_RVA) else {
            return ReadStatus::ProcessGone;
        };
        let Some(player_ptr) = self.read_u64(addr) else {
            // Confirm whether the process actually exited or game_base wasn't mapped yet.
            return if process_is_alive(self.handle()) {
                ReadStatus::NotInPlay
            } else {
                ReadStatus::ProcessGone
            };
        };
        if !ptr_ok(player_ptr) {
            return ReadStatus::NotInPlay;
        }
        let mut head = [0u8; 0x100];
        if !self.read_mem(player_ptr as usize, &mut head) {
            return ReadStatus::NotInPlay;
        }
        if head[0x30] != ENTITY_TYPE_PED {
            return ReadStatus::NotInPlay;
        }

        // Confirmed live on GTA VI build 1.0.2.1: CPed Mat34V sits directly at +0x40..+0x80
        // (and the next ped in the pool starts at +0x100, so never scan past 0x100).
        if let Some(p) = parse_mat34v(&head[0x40..0x80]) {
            return ReadStatus::Ok(p);
        }

        ReadStatus::NotInPlay
    }

    fn read_meta_cats(&self, meta_ptr: u64) -> (u32, u32) {
        if !ptr_ok(meta_ptr) {
            return (0, 0);
        }
        let mut buf = [0u8; 12];
        if !self.read_mem((meta_ptr as usize).wrapping_add(0x30), &mut buf) {
            return (0, 0);
        }
        (
            u32::from_le_bytes(buf[0..4].try_into().unwrap()),
            u32::from_le_bytes(buf[8..12].try_into().unwrap()),
        )
    }
}

fn read_mem_at(handle: HANDLE, addr: usize, buf: &mut [u8]) -> bool {
    let mut read_n: usize = 0;
    let ok = unsafe {
        ReadProcessMemory(
            handle,
            addr as *const _,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut read_n,
        )
    };
    ok != 0 && read_n == buf.len()
}

fn read_u64_at(handle: HANDLE, addr: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    read_mem_at(handle, addr, &mut b).then(|| u64::from_le_bytes(b))
}

/// Walk `CCollectableManager`'s live `atMap` hash table in the game process (read-only).
/// Returns `hash -> (found_count, metadata_ptr)` for every collectible currently marked found.
/// Runs on a worker thread; `vtable_kind` is the caller's vtable classification cache.
fn scan_live_collectibles(
    handle: HANDLE,
    game_base: usize,
    vtable_kind: &mut HashMap<u64, u8>,
) -> Option<HashMap<u32, (u32, u64)>> {
    let mgr_addr = game_base.checked_add(COLLECTABLE_MGR_RVA)?;
    let mgr_ptr = read_u64_at(handle, mgr_addr)?;
    if !ptr_ok(mgr_ptr) {
        return None;
    }
    let mut mgr_hdr = [0u8; 0x58];
    if !read_mem_at(handle, mgr_ptr as usize, &mut mgr_hdr) {
        return None;
    }
    let buckets_ptr = u64::from_le_bytes(mgr_hdr[0x48..0x50].try_into().ok()?);
    let bucket_count = u32::from_le_bytes(mgr_hdr[0x50..0x54].try_into().ok()?) as usize;
    if !ptr_ok(buckets_ptr) || bucket_count == 0 || bucket_count > 65536 {
        return None;
    }
    let mut btable = vec![0u8; bucket_count * 8];
    if !read_mem_at(handle, buckets_ptr as usize, &mut btable) {
        return None;
    }

    let mut found = HashMap::new();
    let mut node_buf = [0u8; 24];
    let mut obj_buf = [0u8; 0x30];
    let mut total_nodes = 0u32;
    for chunk in btable.chunks_exact(8) {
        let mut node = u64::from_le_bytes(chunk.try_into().unwrap());
        let mut guard = 0u32;
        while ptr_ok(node) && guard < 64 {
            total_nodes += 1;
            if total_nodes > 8192 {
                return None;
            }
            if !read_mem_at(handle, node as usize, &mut node_buf) {
                // Partial snapshot: the caller must keep its old baseline,
                // or missing entries look like un-collect then re-collect.
                return None;
            }
            let key = u32::from_le_bytes(node_buf[0..4].try_into().unwrap());
            let val = u64::from_le_bytes(node_buf[8..16].try_into().unwrap());
            let next = u64::from_le_bytes(node_buf[16..24].try_into().unwrap());
            if ptr_ok(val) {
                if !read_mem_at(handle, val as usize, &mut obj_buf) {
                    return None;
                }
                let vt = u64::from_le_bytes(obj_buf[0..8].try_into().unwrap());
                let kind = classify_collectable_vtable(handle, vtable_kind, vt)?;
                let cnt = collectable_found_count(kind, &obj_buf);
                if cnt > 0 {
                    let meta_ptr = u64::from_le_bytes(obj_buf[8..16].try_into().unwrap());
                    found.insert(key, (cnt, meta_ptr));
                }
            } else if val != 0 {
                return None;
            }
            node = next;
            guard += 1;
        }
        if node != 0 {
            // Chain too long or a garbage non-null pointer: snapshot would be partial.
            return None;
        }
    }
    Some(found)
}

fn classify_collectable_vtable(handle: HANDLE, cache: &mut HashMap<u64, u8>, vt: u64) -> Option<u8> {
    if let Some(&k) = cache.get(&vt) {
        return Some(k);
    }
    if !ptr_ok(vt) {
        return None;
    }
    let fn_ptr = read_u64_at(handle, (vt as usize).wrapping_add(0x20))?;
    if !ptr_ok(fn_ptr) {
        return None;
    }
    let mut stub = [0u8; 4];
    if !read_mem_at(handle, fn_ptr as usize, &mut stub) {
        return None;
    }
    let kind = classify_get_num_found_stub(&stub);
    if cache.len() < 1024 {
        cache.insert(vt, kind);
    }
    Some(kind)
}

/// Write through `<path>.tmp` + rename so a game-side reader never sees a torn file;
/// falls back to a direct write if the rename is blocked.
fn write_atomic(path: &Path, body: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, body)?;
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(&tmp);
        fs::write(path, body)?;
    }
    Ok(())
}

/// Find the runner process, open it, and resolve the game image base. Runs on a
/// worker thread (attaching walks the process list and, without a valid play.log,
/// scans the game's address space for the 1.0.2.1 PE image).
fn attach_game(watch_exe: Option<&str>, larp_root: Option<&Path>) -> AttachOutcome {
    let candidates = find_game_processes(watch_exe);
    if candidates.is_empty() {
        return AttachOutcome {
            game: None,
            access_denied: false,
        };
    }
    let mut any_access_denied = false;
    for (pid, exe_name) in candidates {
        let handle = unsafe {
            let h = OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, 0, pid);
            if h.is_null() || h == INVALID_HANDLE_VALUE {
                OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
            } else {
                h
            }
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            if unsafe { GetLastError() } == ERROR_ACCESS_DENIED {
                any_access_denied = true;
            }
            continue;
        }
        // Owns the handle from here on; early continues below close it.
        let handle = Arc::new(ProcessHandle(handle));
        let exe_path = query_process_path(handle.0);
        let exe_data_root = exe_path.as_deref().and_then(runner::resolve_root_from_exe);
        let cfg_data_root = exe_path.as_deref().and_then(runner::resolve_data_root_for_exe);
        let runner_root = exe_path.as_deref().and_then(runner::resolve_runner_from_exe);
        // Prefer portable data in the normalized runner dir, then the matching
        // launcher-config.json's dataDir (so non-portable VODKA/Tequila ignore stale
        // parent `data\` folders), then LarpCity's parent `data\` tree, then the
        // previously discovered data root.
        let root = cfg_data_root
            .or_else(|| exe_data_root.as_ref().filter(|r| runner::has_game_data(r)).cloned())
            .or_else(|| larp_root.map(Path::to_path_buf))
            .or(exe_data_root);

        // 1. Try LarpCity's logs/play.log first, but verify the logged base against live memory
        //    so a stale log from an earlier run never pins a dead address.
        let from_log = [root.as_deref(), runner_root.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|r| {
                let log_path = r.join("logs").join("play.log");
                let log_txt = read_prefix_utf8(&log_path, 8192).ok()?;
                let parsed = parse_play_log(&log_txt)?;
                verify_game_base(handle.0, parsed.mapped_base).then_some(parsed)
            });

        // 2. Fallback (required for VODKA and stale/missing logs):
        //    scan the target process's virtual memory for the mapped GTA VI 1.0.2.1 PE image.
        let (mapped_base, title_id) = if let Some(parsed) = from_log {
            (parsed.mapped_base, parsed.title_id)
        } else if let Some(base) = find_game_base_in_memory(handle.0, pid) {
            (base, "7952987A".to_string())
        } else {
            continue;
        };
        let session_started_at = process_start_time(handle.0).unwrap_or_else(SystemTime::now);
        return AttachOutcome {
            game: Some(AttachedGame {
                pid,
                exe_name,
                game_base: mapped_base,
                title_id,
                root,
                runner_root,
                session_started_at,
                handle,
            }),
            access_denied: false,
        };
    }
    AttachOutcome {
        game: None,
        access_denied: any_access_denied,
    }
}

fn system_time_ms(t: SystemTime) -> Option<u64> {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
}

/// Apply a live RAM collectible snapshot, returning only individual pickup keys
/// that incremented during normal play. Initial loads, empty snapshots, and large
/// bulk jumps (> 8 items in 1.5 s, e.g. save load) re-seed without proximity spam.
fn apply_collectible_snapshot(
    seeded: &mut bool,
    prev: &mut HashMap<u32, u32>,
    dirty: &mut bool,
    next: HashMap<u32, u32>,
) -> Vec<u32> {
    if !*seeded {
        if next.is_empty() {
            prev.clear();
            return Vec::new();
        }
        *seeded = true;
        *prev = next;
        *dirty = true;
        return Vec::new();
    }
    let increased: Vec<u32> = next
        .iter()
        .filter(|(&k, &c)| c > prev.get(&k).copied().unwrap_or(0))
        .map(|(&k, _)| k)
        .collect();
    let changed = next != *prev;
    if changed {
        *prev = next;
        *dirty = true;
    }
    if increased.len() > 8 {
        Vec::new()
    } else {
        increased
    }
}

/// Parse VISE storage `{"done_json": "[\"0179139d\", ...]", ...}` written by `gtavimap_sync.luau`.
fn parse_mod_storage_value(v: &serde_json::Value) -> Option<HashSet<u32>> {
    let ids: Vec<String> = serde_json::from_str(v.get("done_json")?.as_str()?).ok()?;
    Some(ids.iter().filter_map(|h| u32::from_str_radix(h, 16).ok()).collect())
}

/// Parse the camera yaw (degrees) the mod stores as `"cam_yaw": "-87.5"`.
fn parse_mod_cam_yaw_value(v: &serde_json::Value) -> Option<f64> {
    v.get("cam_yaw")?.as_str()?.parse::<f64>().ok().filter(|y| y.is_finite())
}

/// Parse Randy's Wish List live status + nearby spawned cars from `gtavimap_sync.json` `"wishlist_json"`.
pub(crate) fn parse_mod_wishlist_value(v: &serde_json::Value) -> Option<LiveWishlistState> {
    let raw = v.get("wishlist_json")?.as_str()?;
    let doc: serde_json::Value = serde_json::from_str(raw).ok()?;
    let unlocked = doc.get("unlocked").and_then(|b| b.as_bool()).unwrap_or(false);
    let completed = doc.get("completed").and_then(|b| b.as_bool()).unwrap_or(false);
    let mut delivered_models = HashSet::new();
    if let Some(arr) = doc.get("delivered").and_then(|a| a.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                if !s.is_empty() {
                    delivered_models.insert(s.to_string());
                }
            }
        }
    }
    let mut cars = Vec::new();
    if let Some(arr) = doc.get("cars").and_then(|a| a.as_array()) {
        for c in arr {
            let Some(model) = c.get("model").and_then(|s| s.as_str()) else { continue };
            let Some(name) = c.get("name").and_then(|s| s.as_str()) else { continue };
            let Some(x) = c.get("x").and_then(|n| n.as_f64()).filter(|n| n.is_finite()) else { continue };
            let Some(y) = c.get("y").and_then(|n| n.as_f64()).filter(|n| n.is_finite()) else { continue };
            let z = c.get("z").and_then(|n| n.as_f64()).filter(|n| n.is_finite()).unwrap_or(0.0);
            let dist_m = c.get("dist").and_then(|n| n.as_i64()).unwrap_or(0).clamp(0, 99_999) as i32;
            let dir = c.get("dir").and_then(|s| s.as_str()).unwrap_or("").to_string();
            cars.push(LiveWishlistCar {
                model: model.to_string(),
                name: name.to_string(),
                x,
                y,
                z,
                dist_m,
                dir,
            });
        }
    }
    Some(LiveWishlistState {
        unlocked,
        completed,
        delivered_models,
        cars,
    })
}

pub(crate) fn format_wishlist_cfg_luau(
    enabled: bool,
    unlocked: bool,
    completed: bool,
    snooze_seq: u32,
    delivered: &[String],
) -> String {
    let mut sorted: Vec<&str> = delivered
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        .collect();
    sorted.sort_unstable();
    sorted.dedup();
    let del_lua = sorted
        .iter()
        .map(|s| format!("\"{s}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "-- Auto-written by GTAVIMap.exe to sync Randy's Wish List radar settings.\n\
         local CFG = {{ enabled = {}, unlocked = {}, completed = {}, snooze = {}, delivered = {{ {} }} }}\n\
         if vise.events ~= nil and type(vise.events.emit) == \"function\" then\n\
             vise.events.emit(\"gtavimap:wishlist_cfg\", CFG)\n\
             if type(vise.events.on) == \"function\" then\n\
                 vise.events.on(\"gtavimap:wishlist_sync_ready\", function()\n\
                     vise.events.emit(\"gtavimap:wishlist_cfg\", CFG)\n\
                 end)\n\
             end\n\
         end\n",
        if enabled { "true" } else { "false" },
        if unlocked { "true" } else { "false" },
        if completed { "true" } else { "false" },
        snooze_seq,
        del_lua,
    )
}

fn is_other_pid_route_header(text: &str, expected_pid: u32) -> bool {
    let mut parts = text.lines().next().unwrap_or("").split_whitespace();
    parts.next() == Some("v1")
        && parts
            .next()
            .and_then(|p| p.parse::<u32>().ok())
            .is_some_and(|pid| pid != expected_pid)
        && parts.next().is_some()
}

/// Parse the route file written by `gtavimap_route.asi`.
/// Returns `None` when the file is for a different PID or malformed.
fn parse_route_file(text: &str, expected_pid: u32) -> Option<RouteUpdate> {
    let mut lines = text.lines();
    let header = lines.next()?.trim();
    let mut parts = header.split_whitespace();
    if parts.next()? != "v1" {
        return None;
    }
    let pid: u32 = parts.next()?.parse().ok()?;
    if pid != expected_pid {
        return None;
    }
    let third = parts.next()?;
    if third == "none" {
        return Some(RouteUpdate::Cleared);
    }
    let wx: f64 = third.parse().ok()?;
    let wy: f64 = parts.next()?.parse().ok()?;
    let length_m: f64 = parts.next()?.parse().ok()?;
    if !wx.is_finite() || !wy.is_finite() || !length_m.is_finite() || length_m < 0.0 {
        return None;
    }
    let mut points_uv = Vec::with_capacity(text.len() / 16);
    for line in lines {
        let mut xy = line.split_whitespace();
        let (Some(xs), Some(ys)) = (xy.next(), xy.next()) else {
            continue;
        };
        if let (Ok(x), Ok(y)) = (xs.parse::<f64>(), ys.parse::<f64>()) {
            if x.is_finite() && y.is_finite() {
                points_uv.push(game_to_uv(x, y));
            }
        }
    }
    if points_uv.len() < 2 {
        return Some(RouteUpdate::Cleared);
    }
    points_uv.shrink_to_fit();
    Some(RouteUpdate::Active(LiveRoute {
        waypoint: (wx, wy),
        length_m,
        points_uv,
    }))
}

/// Parse the mod's `"waypoint"` report: `"x,y"` for an active destination or
/// `"none"` when the game has none. `None` (outer) means the key is absent,
/// so older sync mods simply never report and the saved pin stands.
fn parse_mod_waypoint_value(v: &serde_json::Value) -> Option<Option<(f64, f64)>> {
    let raw = v.get("waypoint")?.as_str()?;
    if raw.is_empty() || raw == "none" {
        return Some(None);
    }
    let (x, y) = raw.split_once(',')?;
    let x: f64 = x.trim().parse().ok()?;
    let y: f64 = y.trim().parse().ok()?;
    if x.is_finite() && y.is_finite() {
        Some(Some((x, y)))
    } else {
        None
    }
}

/// RAGE yaw: 0 faces North (+y), positive turns counter-clockwise (towards West, -x).
/// Verified live: camera yaw = ped heading + GET_GAMEPLAY_CAM_RELATIVE_HEADING.
fn yaw_to_fwd(yaw_deg: f64) -> (f64, f64) {
    let r = yaw_deg.to_radians();
    (-r.sin(), r.cos())
}

/// First basis row of the rendered camera frame is `[cos yaw, sin yaw, 0]`
/// in RAGE radians; convert it to a unit forward vector (East, North).
fn cam_matrix_row0_to_fwd(bytes: &[u8; 8]) -> Option<(f64, f64)> {
    let m00 = f32::from_le_bytes(bytes[0..4].try_into().ok()?) as f64;
    let m01 = f32::from_le_bytes(bytes[4..8].try_into().ok()?) as f64;
    let len = m00.hypot(m01);
    if !m00.is_finite() || !m01.is_finite() || !(0.5..=1.5).contains(&len) {
        return None;
    }
    Some((-m01 / len, m00 / len))
}

/// Inspect the first 4 bytes of `CCollectable::GetNumFound` (`vtable + 0x20`):
/// - `0F B6 41 20`: `movzx eax, byte ptr [rcx+0x20]; and eax, 1; ret` (Unique collectables)
/// - `8B 41 28 ..`: `mov eax, [rcx+0x28]; ret` (Infinite/counted collectables)
fn classify_get_num_found_stub(stub: &[u8; 4]) -> u8 {
    if stub == &[0x0F, 0xB6, 0x41, 0x20] {
        1
    } else if stub[0] == 0x8B && stub[1] == 0x41 && stub[2] == 0x28 {
        2
    } else {
        0
    }
}

fn collectable_found_count(kind: u8, obj: &[u8; 0x30]) -> u32 {
    match kind {
        1 => u32::from((obj[0x20] & 1) != 0),
        2 => u32::from_le_bytes(obj[0x28..0x2C].try_into().unwrap()),
        _ => 0,
    }
}

/// Match GTA VI `CCollectableMetadata` category hashes (`+0x38`, `+0x30`) to Open GTA 6 Map
/// category keys so live proximity matching never marks a neighboring wrong-category pin.
pub fn ram_category_matches(meta_38: u32, meta_30: u32, cat_key: &str) -> bool {
    match (meta_38, meta_30) {
        (0x4CB8_F167, _) | (_, 0xF00D_FD81) => cat_key == "magazine",
        (0x68DF_C7F8, 0x2F6D_591B) => cat_key == "doubloon",
        (0x68DF_C7F8, _) => matches!(cat_key, "card" | "package" | "loot"),
        (0x04AF_1D65, _) => cat_key == "flamingo",
        (0xFFD7_38EE, _) => cat_key == "watch",
        (_, 0x8C65_C9C9) => cat_key == "bookswap",
        (0xAA50_CECE, _) => matches!(cat_key, "waink" | "mural" | "streetart" | "magazine"),
        (_, 0xAEDA_7008) => cat_key == "hoop", // basketball hoops (verified live: 100 items)
        _ => false,
    }
}

enum ReadStatus {
    Ok(LivePlayer),
    NotInPlay,
    ProcessGone,
}

#[inline]
fn ptr_ok(at: u64) -> bool {
    at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
}

/// Windows FILETIME (100 ns ticks since 1601 UTC) to `SystemTime`.
fn filetime_to_system_time(ft: FILETIME) -> Option<SystemTime> {
    const WINDOWS_TO_UNIX_100NS: u64 = 116_444_736_000_000_000;
    let ticks = ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64;
    let unix_ticks = ticks.checked_sub(WINDOWS_TO_UNIX_100NS)?;
    let nanos = unix_ticks.checked_mul(100)?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::from_nanos(nanos))
}

fn process_start_time(handle: HANDLE) -> Option<SystemTime> {
    let (mut creation, mut exit, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    let ok = unsafe {
        GetProcessTimes(
            handle,
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        None
    } else {
        filetime_to_system_time(creation)
    }
}

fn read_f32_le(b: &[u8], off: usize) -> f32 {
    f32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

/// Validate a 64-byte RAGE 9 CPed Mat34V (`right, forward, up, sector-relative pos`).
/// `+0x30..+0x3B` hold `(local_x, local_y, world_z)`, and `+0x3C..+0x3F` pack two signed
/// `i16` 32m sector indices `(sector_x, sector_y)`:
/// `world_x = sector_x * 32.0 + local_x`, `world_y = sector_y * 32.0 + local_y`.
fn parse_mat34v(b: &[u8]) -> Option<LivePlayer> {
    if b.len() < 64 {
        return None;
    }
    let rx = read_f32_le(b, 0);
    let ry = read_f32_le(b, 4);
    let rz = read_f32_le(b, 8);
    let fx = read_f32_le(b, 16);
    let fy = read_f32_le(b, 20);
    let fz = read_f32_le(b, 24);
    let ux = read_f32_le(b, 32);
    let uy = read_f32_le(b, 36);
    let uz = read_f32_le(b, 40);
    let lx = read_f32_le(b, 48) as f64;
    let ly = read_f32_le(b, 52) as f64;
    let pz = read_f32_le(b, 56) as f64;
    let sector_x = i16::from_le_bytes([b[60], b[61]]) as f64;
    let sector_y = i16::from_le_bytes([b[62], b[63]]) as f64;
    let px = sector_x * 32.0 + lx;
    let py = sector_y * 32.0 + ly;

    let vals = [rx, ry, rz, fx, fy, fz, ux, uy, uz];
    if !vals.iter().all(|v| v.is_finite()) || !px.is_finite() || !py.is_finite() || !pz.is_finite() {
        return None;
    }
    // Check orthonormal 3x3 basis (unit columns, mutually orthogonal).
    let r_len2 = rx * rx + ry * ry + rz * rz;
    let f_len2 = fx * fx + fy * fy + fz * fz;
    let u_len2 = ux * ux + uy * uy + uz * uz;
    if !(0.85..=1.15).contains(&r_len2)
        || !(0.85..=1.15).contains(&f_len2)
        || !(0.85..=1.15).contains(&u_len2)
    {
        return None;
    }
    let dot_rf = (rx * fx + ry * fy + rz * fz).abs();
    let dot_fu = (fx * ux + fy * uy + fz * uz).abs();
    let dot_ru = (rx * ux + ry * uy + rz * uz).abs();
    if dot_rf > 0.08 || dot_fu > 0.08 || dot_ru > 0.08 {
        return None;
    }
    // World bounds check (Leonida) + exclude uninitialized (0,0,0) matrices.
    if px < WORLD_LEFT || px > WORLD_LEFT + WORLD_SIZE || py > WORLD_TOP || py < WORLD_TOP - WORLD_SIZE {
        return None;
    }
    if !(-500.0..=5000.0).contains(&pz) || (px == 0.0 && py == 0.0 && pz == 0.0) {
        return None;
    }

    let (u, v) = game_to_uv(px, py);
    let flen = (fx as f64).hypot(fy as f64);
    let (fwd_x, fwd_y) = if flen > 0.05 {
        (fx as f64 / flen, fy as f64 / flen)
    } else {
        (0.0, 1.0)
    };
    Some(LivePlayer {
        x: px,
        y: py,
        z: pz,
        fwd_x,
        fwd_y,
        u,
        v,
    })
}

#[derive(Debug, PartialEq)]
struct PlayLogInfo {
    mapped_base: usize,
    title_id: String,
}

fn parse_play_log(text: &str) -> Option<PlayLogInfo> {
    let mut build_ok = false;
    let mut mapped_base = None;
    let mut title_id = "7952987A".to_string();

    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("build ") && t.to_ascii_lowercase().contains(BUILD_1_0_2_1_PREFIX) {
            build_ok = true;
        } else if let Some(rest) = t.strip_prefix("mapped at") {
            if let Some(hex_start) = rest.find("0x") {
                let hex = &rest[hex_start + 2..];
                let hex_end = hex
                    .find(|c: char| !c.is_ascii_hexdigit())
                    .unwrap_or(hex.len());
                if let Ok(addr) = usize::from_str_radix(&hex[..hex_end], 16) {
                    if addr >= 0x1_0000 {
                        mapped_base = Some(addr);
                    }
                }
            }
        } else if let Some(rest) = t.strip_prefix("title ") {
            if let Some(tok) = rest.trim().split(|c: char| c == ',' || c.is_whitespace()).next() {
                if tok.len() == 8 && tok.chars().all(|c| c.is_ascii_hexdigit()) {
                    title_id = tok.to_string();
                }
            }
        }
    }

    if build_ok {
        mapped_base.map(|mapped_base| PlayLogInfo { mapped_base, title_id })
    } else {
        None
    }
}

fn read_prefix_utf8(path: &Path, max_bytes: usize) -> Result<String, std::io::Error> {
    use std::io::Read;
    let mut f = fs::File::open(path)?;
    let mut buf = vec![0u8; max_bytes];
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn process_is_alive(handle: HANDLE) -> bool {
    let mut code: u32 = 0;
    unsafe { GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32 }
}

fn verify_game_base(handle: HANDLE, base: usize) -> bool {
    if !ptr_ok(base as u64) {
        return false;
    }
    let Some(probe_addr) = base.checked_add(LOCAL_PLAYER_RVA) else {
        return false;
    };
    let mut header = [0u8; 0x1000];
    let mut read_n: usize = 0;
    let ok = unsafe {
        ReadProcessMemory(
            handle,
            base as *const _,
            header.as_mut_ptr().cast(),
            header.len(),
            &mut read_n,
        )
    };
    if ok == 0 || read_n < 0x200 || !is_gta_vi_1_0_2_1_pe_header(&header[..read_n]) {
        return false;
    }
    let mut probe = [0u8; 8];
    let mut probe_n: usize = 0;
    let rva_ok = unsafe {
        ReadProcessMemory(
            handle,
            probe_addr as *const _,
            probe.as_mut_ptr().cast(),
            probe.len(),
            &mut probe_n,
        )
    };
    rva_ok != 0 && probe_n == 8
}

/// `watch_exe` holds one process name or several separated by commas, most preferred first.
fn normalize_watch_exe(input: Option<&str>) -> Option<String> {
    let names: Vec<String> = input?.split(',').filter_map(normalize_exe_name).collect();
    (!names.is_empty()).then(|| names.join(", "))
}

fn normalize_exe_name(input: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() {
        return None;
    }
    let base = Path::new(text).file_name()?.to_string_lossy();
    let base = base.trim();
    if base.is_empty() {
        return None;
    }
    if base.to_ascii_lowercase().ends_with(".exe") {
        Some(base.to_string())
    } else {
        Some(format!("{base}.exe"))
    }
}

fn matched_process_exe(name: &str, custom_exe: Option<&str>) -> Option<(usize, String)> {
    if let Some(custom) = custom_exe {
        return custom
            .split(", ")
            .enumerate()
            .find(|(_, exe)| name.eq_ignore_ascii_case(exe))
            .map(|(prio, exe)| (prio, exe.to_string()));
    }
    TARGET_EXES
        .iter()
        .enumerate()
        .find(|(_, &exe)| name.eq_ignore_ascii_case(exe))
        .map(|(prio, &exe)| (prio, exe.to_string()))
}

fn find_game_processes(custom_exe: Option<&str>) -> Vec<(u32, String)> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return Vec::new();
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut matches: Vec<(usize, u32, String)> = Vec::new();
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if let Some((prio, exe)) = matched_process_exe(&name, custom_exe) {
                    matches.push((prio, entry.th32ProcessID, exe));
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        matches.sort_by_key(|(prio, _, _)| *prio);
        matches.into_iter().map(|(_, pid, exe)| (pid, exe)).collect()
    }
}

#[cfg(test)]
fn find_game_process(custom_exe: Option<&str>) -> Option<(u32, String)> {
    find_game_processes(custom_exe).into_iter().next()
}

fn is_gta_vi_1_0_2_1_pe_header(buf: &[u8]) -> bool {
    if buf.len() < 0x100 || &buf[0..2] != b"MZ" {
        return false;
    }
    let e_lfanew = u32::from_le_bytes(buf[0x3C..0x40].try_into().unwrap()) as usize;
    if e_lfanew < 0x40 || e_lfanew + 0x54 > buf.len() {
        return false;
    }
    if &buf[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
        return false;
    }
    let machine = u16::from_le_bytes(buf[e_lfanew + 4..e_lfanew + 6].try_into().unwrap());
    let coff_ts = u32::from_le_bytes(buf[e_lfanew + 8..e_lfanew + 12].try_into().unwrap());
    let opt_magic = u16::from_le_bytes(buf[e_lfanew + 24..e_lfanew + 26].try_into().unwrap());
    let size_of_image = u32::from_le_bytes(buf[e_lfanew + 0x50..e_lfanew + 0x54].try_into().unwrap());
    machine == 0x8664
        && opt_magic == 0x020B
        && coff_ts == BUILD_1_0_2_1_COFF_TIMESTAMP
        // Tequila Native keeps its appended .pcdata/.pctext sections in the header's size.
        && size_of_image >= BUILD_1_0_2_1_PE_IMAGE_SIZE
}

/// Scan the target process's virtual memory for the mapped GTA VI 1.0.2.1 PE image.
/// Read-only (VirtualQueryEx + ReadProcessMemory) and independent of launcher log files.
/// The image can be mapped more than once (VODKA also keeps a second, idle view of it whose
/// player pointer stays null), so every match is collected and the loader's copy wins.
fn find_game_base_in_memory(handle: HANDLE, pid: u32) -> Option<usize> {
    let mut found = Vec::new();
    let mut addr: usize = 0x1_0000;
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let mbi_size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();

    while addr < 0x0000_7FFF_FFFF_0000 {
        let queried = unsafe { VirtualQueryEx(handle, addr as *const _, &mut mbi, mbi_size) };
        if queried == 0 || mbi.RegionSize == 0 {
            break;
        }
        let base = mbi.BaseAddress as usize;
        let next = match base.checked_add(mbi.RegionSize) {
            Some(n) if n > addr => n,
            _ => break,
        };
        addr = next;

        if mbi.State != MEM_COMMIT || mbi.RegionSize < 0x1000 {
            continue;
        }
        if mbi.BaseAddress != mbi.AllocationBase {
            continue;
        }
        let prot = mbi.Protect;
        if (prot & (PAGE_GUARD | PAGE_NOACCESS)) != 0 {
            continue;
        }
        let base_prot = prot & 0xFF;
        let readable = matches!(
            base_prot,
            PAGE_READONLY
                | PAGE_READWRITE
                | PAGE_WRITECOPY
                | PAGE_EXECUTE_READ
                | PAGE_EXECUTE_READWRITE
                | PAGE_EXECUTE_WRITECOPY
        );
        if !readable {
            continue;
        }

        if verify_game_base(handle, base) {
            found.push(base);
        }
    }
    let loaded = if found.len() > 1 {
        loaded_module_bases(pid)?
    } else {
        Vec::new()
    };
    pick_game_base(&found, &loaded)
}

/// Prefer the match the Windows loader lists as a module; otherwise keep the old first-match rule
/// (LarpCity maps the image itself, so there it is never a listed module).
fn pick_game_base(found: &[usize], loaded: &[usize]) -> Option<usize> {
    found.iter().copied().find(|b| loaded.contains(b)).or_else(|| found.first().copied())
}

fn loaded_module_bases(pid: u32) -> Option<Vec<usize>> {
    let mut bases = Vec::new();
    unsafe {
        let mut snap = INVALID_HANDLE_VALUE;
        for attempt in 0..5 {
            snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid);
            if !snap.is_null() && snap != INVALID_HANDLE_VALUE {
                break;
            }
            if GetLastError() != ERROR_BAD_LENGTH {
                return Some(bases);
            }
            if attempt < 4 {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return None;
        }
        let mut entry: MODULEENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<MODULEENTRY32W>() as u32;
        if Module32FirstW(snap, &mut entry) != 0 {
            loop {
                bases.push(entry.modBaseAddr as usize);
                if Module32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
    }
    Some(bases)
}

fn query_process_path(handle: HANDLE) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &mut len) };
    if ok != 0 && len > 0 {
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
    } else {
        None
    }
}

/// Parse the unencrypted UTF-16LE mission title at offset `0x28` of a GTA VI `ASAV` save container.
pub fn parse_asav_title(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 0x30 || &bytes[0..4] != b"ASAV" {
        return None;
    }
    let end = bytes.len().min(0x160);
    let mut u16s = Vec::new();
    let mut i = 0x28;
    while i + 1 < end {
        let code = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
        if code == 0 {
            break;
        }
        u16s.push(code);
        i += 2;
    }
    let s = String::from_utf16_lossy(&u16s).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Infer story chapter for known early-game missions so Ch.3-locked tools can be flagged accurately.
fn infer_chapter(mission: &str) -> Option<u8> {
    let m = mission
        .trim()
        .trim_start_matches("(Autosave)")
        .trim()
        .to_ascii_lowercase();
    match m.as_str() {
        "gone fishing"
        | "gear up"
        | "just a scratch"
        | "island dreams"
        | "coming home"
        | "buck me"
        | "building a life"
        | "day release"
        | "recalibration" => Some(1),
        _ => None,
    }
}

fn read_latest_save(larp_root: &Path, title_id: &str) -> Option<SaveInfo> {
    let save_dir = larp_root.join("data").join(title_id).join(SAVE_TITLE_SUBDIR);
    let mut candidates: Vec<(SystemTime, String, PathBuf, u64)> = Vec::new();

    for slot_entry in fs::read_dir(&save_dir).ok()?.flatten() {
        let slot_name = slot_entry.file_name().to_string_lossy().into_owned();
        if !slot_name.starts_with("SARC") {
            continue;
        }
        let slot_prefix = slot_name.split('~').next().unwrap_or(&slot_name);
        let slot_label = if slot_prefix == "SARC0015" {
            "Autosave".to_string()
        } else if let Some(num) = slot_prefix.strip_prefix("SARC").and_then(|s| s.parse::<u32>().ok()) {
            format!("Slot {}", num.saturating_add(1))
        } else {
            slot_prefix.to_string()
        };

        let Ok(ver_entries) = fs::read_dir(slot_entry.path()) else {
            continue;
        };
        for ver in ver_entries.flatten() {
            let hdr = ver.path().join("0");
            let Ok(meta) = fs::metadata(&hdr) else { continue };
            let Ok(mtime) = meta.modified() else { continue };
            candidates.push((mtime, slot_label.clone(), hdr, meta.len()));
        }
    }

    // Newest first, but a corrupt or truncated newest save must not hide
    // older valid slots: require a full 0x170 ASAV header and stored <= file length.
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    use std::io::Read;
    for (modified, slot, hdr_path, file_len) in candidates {
        if file_len < 0x170 {
            continue;
        }
        let mut buf = [0u8; 0x170];
        let Ok(mut f) = fs::File::open(&hdr_path) else { continue };
        if f.read_exact(&mut buf).is_err() {
            continue;
        }
        let hdr_len = u32::from_le_bytes([buf[0x14], buf[0x15], buf[0x16], buf[0x17]]) as u64;
        let stored = u32::from_le_bytes([buf[0x168], buf[0x169], buf[0x16A], buf[0x16B]]) as u64;
        if hdr_len != 0x170 || stored < 0x170 || stored > file_len {
            continue;
        }
        let Some(raw_title) = parse_asav_title(&buf) else { continue };
        let v = f32::from_le_bytes([buf[0x158], buf[0x159], buf[0x15A], buf[0x15B]]);
        let completion_pct = if v.is_finite() { v } else { 0.0 };
        let clean_mission = raw_title
            .trim_start_matches("(Autosave)")
            .trim()
            .to_string();
        let chapter_hint = infer_chapter(&clean_mission);
        return Some(SaveInfo {
            mission: clean_mission,
            slot,
            chapter_hint,
            completion_pct,
            path: hdr_path,
            modified,
        });
    }
    None
}

#[cfg(test)]
impl LiveTracker {
    pub(crate) fn test_set_candidate_layouts(&mut self, layouts: Vec<RunnerLayout>) {
        self.test_candidate_layouts = Some(layouts);
    }

    pub(crate) fn test_set_mod_roots(&mut self, mod_file: Option<PathBuf>, larp_root: Option<PathBuf>) {
        self.mod_file = mod_file.clone();
        let install_root = mod_file
            .as_ref()
            .and_then(|f| f.parent())
            .and_then(|d| d.parent())
            .and_then(|d| d.parent())
            .map(Path::to_path_buf)
            .or(larp_root);
        self.layout = install_root.map(|root| {
            let data_root = runner::has_game_data(&root).then(|| root.clone());
            RunnerLayout::new(data_root, root)
        });
        self.test_candidate_layouts = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_mod_storage_reads_done_ids() {
        let v: serde_json::Value =
            serde_json::from_slice(br#"{"done_json":"[\"0179139d\",\"9164bfef\"]"}"#).unwrap();
        assert_eq!(parse_mod_storage_value(&v).unwrap(), HashSet::from([0x0179_139D, 0x9164_BFEF]));
        let v: serde_json::Value = serde_json::from_slice(br#"{"seq":0}"#).unwrap();
        assert!(parse_mod_storage_value(&v).is_none());
    }

    #[test]
    fn pick_game_base_prefers_loader_module_over_earlier_view() {
        let stale = 0x1D2C_0C00_000usize;
        let live = 0x7FFC_0072_0000usize;
        assert_eq!(pick_game_base(&[stale, live], &[0x7FF6_0000_0000, live]), Some(live));
        assert_eq!(pick_game_base(&[stale, live], &[]), Some(stale));
        assert_eq!(pick_game_base(&[], &[live]), None);
    }

    #[test]
    fn filetime_converts_unix_epoch_and_rejects_pre_epoch() {
        let ticks = 116_444_736_000_000_000u64 + 1_700_000_000 * 10_000_000;
        let ft = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        assert_eq!(
            filetime_to_system_time(ft),
            Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        );
        assert_eq!(filetime_to_system_time(FILETIME::default()), None);
    }

    #[test]
    fn parse_mod_cam_yaw_reads_yaw_and_maps_rage_heading() {
        let v: serde_json::Value =
            serde_json::from_slice(br#"{"done_json":"[]","cam_yaw":"90.0"}"#).unwrap();
        let (x, y) = yaw_to_fwd(parse_mod_cam_yaw_value(&v).unwrap());
        assert!((x + 1.0).abs() < 1e-9 && y.abs() < 1e-9, "90 deg faces West: ({x}, {y})");
        let v: serde_json::Value = serde_json::from_slice(br#"{"done_json":"[]"}"#).unwrap();
        assert!(parse_mod_cam_yaw_value(&v).is_none());
    }

    #[test]
    fn rendered_camera_matrix_row_maps_to_same_heading_as_yaw() {
        // Live values from game_scarlett_master.exe 1.0.2.1 `.data+0xA02CF40`
        // while the mod reported cam_yaw -30.7 degrees.
        let row0 = [0.85952f32.to_le_bytes(), (-0.5111f32).to_le_bytes()].concat();
        let row0: [u8; 8] = row0.try_into().unwrap();
        let (fx, fy) = cam_matrix_row0_to_fwd(&row0).expect("valid matrix row");
        let yaw = (f32::from_le_bytes(row0[4..8].try_into().unwrap()) as f64)
            .atan2(f32::from_le_bytes(row0[0..4].try_into().unwrap()) as f64)
            .to_degrees();
        let (ex, ey) = yaw_to_fwd(yaw);
        assert!((fx - ex).abs() < 1e-9 && (fy - ey).abs() < 1e-9, "({fx},{fy}) vs ({ex},{ey})");
        assert!(fx > 0.4 && fy > 0.8);
        // Unset (zero) or corrupted matrices are rejected so the mod fallback applies.
        assert!(cam_matrix_row0_to_fwd(&[0u8; 8]).is_none());
        let huge: [u8; 8] = [100.0f32.to_le_bytes(), 0.0f32.to_le_bytes()].concat().try_into().unwrap();
        assert!(cam_matrix_row0_to_fwd(&huge).is_none());
        let nan: [u8; 8] = [f32::NAN.to_le_bytes(), 1.0f32.to_le_bytes()].concat().try_into().unwrap();
        assert!(cam_matrix_row0_to_fwd(&nan).is_none());
    }

    #[test]
    fn parse_mod_waypoint_reports_active_cleared_and_absent() {
        let wp = |b: &[u8]| {
            let v: serde_json::Value = serde_json::from_slice(b).unwrap();
            parse_mod_waypoint_value(&v)
        };
        assert_eq!(wp(br#"{"done_json":"[]"}"#), None);
        assert_eq!(wp(br#"{"waypoint":"none"}"#), Some(None));
        assert_eq!(
            wp(br#"{"waypoint":"-525.3,1016.6"}"#),
            Some(Some((-525.3, 1016.6)))
        );
        assert_eq!(wp(br#"{"waypoint":"garbage"}"#), None);
    }

    #[test]
    fn parse_play_log_extracts_base_and_title_for_build_1_0_2_1() {
        let sample = "\
larp           build dev, commit 65c6f80e9eb2\n\
build          Xbox Series master (b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93)\n\
mapped at      0x7ff927a00000 (preferred 0x140000000)\n\
title          7952987A, storage D:\\Games\\Larp\\data\\7952987A/storage (2048 MB)\n";
        let info = parse_play_log(sample).expect("parsed");
        assert_eq!(info.mapped_base, 0x7ff9_27a0_0000);
        assert_eq!(info.title_id, "7952987A");
    }

    #[test]
    fn parse_asav_title_reads_utf16_mission_header() {
        let mut bytes = vec![0u8; 0x80];
        bytes[0..4].copy_from_slice(b"ASAV");
        let title: Vec<u16> = "(Autosave) Recalibration\0".encode_utf16().collect();
        for (i, ch) in title.iter().enumerate() {
            bytes[0x28 + i * 2..0x28 + i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
        }
        assert_eq!(parse_asav_title(&bytes).as_deref(), Some("(Autosave) Recalibration"));
        assert_eq!(infer_chapter("(Autosave) Recalibration"), Some(1));
    }

    #[test]
    fn parse_mat34v_decodes_rage9_32m_sector_packed_position() {
        // Real live capture from Key Lento / Gambit Bay:
        // sector_x = -75 (0xFFB5), sector_y = -175 (0xFF51), local = (-7.53, -16.64, 3.50)
        // => world = (-2407.53, -5616.64, 3.50)
        let mut buf = [0u8; 64];
        let rows: [[f32; 4]; 3] = [
            [-0.45456, 0.88897, 0.05578, 0.0],
            [-0.88882, -0.45679, 0.03672, 0.0],
            [0.05813, -0.03288, 0.99777, 0.0],
        ];
        for (r, row) in rows.iter().enumerate() {
            for (c, val) in row.iter().enumerate() {
                buf[r * 16 + c * 4..r * 16 + c * 4 + 4].copy_from_slice(&val.to_le_bytes());
            }
        }
        buf[48..52].copy_from_slice(&(-7.5288_f32).to_le_bytes());
        buf[52..56].copy_from_slice(&(-16.637_f32).to_le_bytes());
        buf[56..60].copy_from_slice(&(3.5014_f32).to_le_bytes());
        buf[60..62].copy_from_slice(&(-75_i16).to_le_bytes());
        buf[62..64].copy_from_slice(&(-175_i16).to_le_bytes());

        let p = parse_mat34v(&buf).expect("parsed");
        assert!((p.x - (-2407.5288)).abs() < 0.01);
        assert!((p.y - (-5616.637)).abs() < 0.01);
        assert!((p.z - 3.5014).abs() < 0.01);
        assert!(p.fwd_x < -0.8);
    }

    #[test]
    fn classify_collectable_vtable_stubs_and_flags() {
        assert_eq!(classify_get_num_found_stub(&[0x0F, 0xB6, 0x41, 0x20]), 1);
        assert_eq!(classify_get_num_found_stub(&[0x8B, 0x41, 0x28, 0xC3]), 2);
        assert_eq!(classify_get_num_found_stub(&[0x31, 0xC0, 0xC3, 0xCC]), 0);

        let mut obj = [0u8; 0x30];
        assert_eq!(collectable_found_count(1, &obj), 0);
        assert_eq!(collectable_found_count(2, &obj), 0);
        obj[0x20] = 0x05;
        assert_eq!(collectable_found_count(1, &obj), 1);
        assert_eq!(collectable_found_count(2, &obj), 0);
        obj[0x28..0x2C].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(collectable_found_count(2, &obj), 2);
        assert_eq!(collectable_found_count(0, &obj), 0);

        // Verified live: RX Men magazine (m30=0xF00DFD81) matches magazine, not nearby card.
        assert!(ram_category_matches(0, 0xF00D_FD81, "magazine"));
        assert!(!ram_category_matches(0, 0xF00D_FD81, "card"));
        // Verified live: Marquise card (m38=0x68DFC7F8) matches card/loot, not magazine.
        assert!(ram_category_matches(0x68DF_C7F8, 0xC8CB_CEF0, "card"));
        assert!(!ram_category_matches(0x68DF_C7F8, 0xC8CB_CEF0, "magazine"));
    }

    #[test]
    fn pe_header_fingerprint_matches_gta_vi_1_0_2_1() {
        let mut buf = vec![0u8; 0x200];
        buf[0..2].copy_from_slice(b"MZ");
        let lfanew: usize = 0x80;
        buf[0x3C..0x40].copy_from_slice(&(lfanew as u32).to_le_bytes());
        buf[lfanew..lfanew + 4].copy_from_slice(b"PE\0\0");
        buf[lfanew + 4..lfanew + 6].copy_from_slice(&0x8664u16.to_le_bytes());
        buf[lfanew + 8..lfanew + 12].copy_from_slice(&BUILD_1_0_2_1_COFF_TIMESTAMP.to_le_bytes());
        buf[lfanew + 24..lfanew + 26].copy_from_slice(&0x020Bu16.to_le_bytes());
        buf[lfanew + 0x50..lfanew + 0x54]
            .copy_from_slice(&BUILD_1_0_2_1_PE_IMAGE_SIZE.to_le_bytes());
        assert!(is_gta_vi_1_0_2_1_pe_header(&buf));

        // Tequila Native's image is larger (0x0B07_3000)
        buf[lfanew + 0x50..lfanew + 0x54].copy_from_slice(&0x0B07_3000u32.to_le_bytes());
        assert!(is_gta_vi_1_0_2_1_pe_header(&buf));

        // Wrong image size must not match
        buf[lfanew + 0x50..lfanew + 0x54].copy_from_slice(&0x1000u32.to_le_bytes());
        assert!(!is_gta_vi_1_0_2_1_pe_header(&buf));
    }

    #[test]
    fn custom_watch_exe_normalizes_and_matches_fork_names() {
        assert_eq!(normalize_watch_exe(None), None);
        assert_eq!(normalize_watch_exe(Some("   ")), None);
        assert_eq!(normalize_watch_exe(Some("MyGame")), Some("MyGame.exe".into()));
        assert_eq!(
            normalize_watch_exe(Some(r"C:\Forks\MyGame.exe")),
            Some("MyGame.exe".into())
        );
        assert_eq!(
            matched_process_exe("mygame.EXE", Some("MyGame.exe")).map(|(_, e)| e),
            Some("MyGame.exe".into())
        );
        assert_eq!(matched_process_exe("vodka.exe", Some("MyGame.exe")), None);
        assert_eq!(matched_process_exe("vodka.exe", None).unwrap().0, 0);
        assert_eq!(matched_process_exe("VODKA-Continued.exe", None).unwrap().0, 1);
        assert_eq!(matched_process_exe("larp.exe", None).unwrap().0, 2);
        assert_eq!(matched_process_exe("tequila.exe", None).unwrap().0, 3);
        assert_eq!(matched_process_exe("TEQUILA.EXE", None), Some((3, "tequila.exe".into())));
        assert_eq!(matched_process_exe("darner.exe", None).unwrap().0, 4);
        assert_eq!(matched_process_exe("DARNER.EXE", None), Some((4, "darner.exe".into())));
        let tracker = LiveTracker::with_config(Some("MyGame".into()), None);
        assert_eq!(tracker.watch_exe.as_deref(), Some("MyGame.exe"));
    }

    #[test]
    fn watch_exe_accepts_several_names_in_order_of_preference() {
        let list = normalize_watch_exe(Some(r" vodka.exe,Tequila ,, C:\Forks\clancy.exe,"));
        assert_eq!(list.as_deref(), Some("vodka.exe, Tequila.exe, clancy.exe"));
        let list = list.as_deref();
        assert_eq!(matched_process_exe("vodka.exe", list), Some((0, "vodka.exe".into())));
        assert_eq!(matched_process_exe("TEQUILA.EXE", list), Some((1, "Tequila.exe".into())));
        assert_eq!(matched_process_exe("clancy.exe", list), Some((2, "clancy.exe".into())));
        assert_eq!(matched_process_exe("larp.exe", list), None);
        assert_eq!(normalize_watch_exe(Some(" , ")), None);
        assert_eq!(
            LiveTracker::with_config(Some(r" C:\Forks\vodka.exe, tequila ".into()), None).watch_exe(),
            Some("vodka.exe, tequila.exe")
        );
        assert_eq!(LiveTracker::with_config(Some(" , ".into()), None).watch_exe(), None);
    }

    #[test]
    fn runner_root_override_accepts_only_folders_with_game_data() {
        let base = std::env::temp_dir().join(format!("gtavimap_runner_root_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let good = base.join("CustomVodka");
        let bad = base.join("NotARunner");
        fs::create_dir_all(good.join("data").join("7952987A")).unwrap();
        fs::create_dir_all(&bad).unwrap();
        let mut t = LiveTracker::new();
        t.layout = None;
        t.test_candidate_layouts = Some(Vec::new());
        t.set_runner_root(Some(bad.clone()));
        assert!(t.runner_root().is_none(), "a folder without data\\7952987A or runner files is ignored");
        t.set_runner_root(Some(good.clone()));
        assert_eq!(t.runner_root(), Some(good.as_path()));
        let t2 = LiveTracker::with_config(Some("fork.exe".into()), Some(good.clone()));
        assert_eq!(t2.runner_root(), Some(good.as_path()));
        assert_eq!(t2.watch_exe.as_deref(), Some("fork.exe"));
        // A runner-only folder (non-portable VODKA) is accepted as the runner
        // root without clobbering the separate data root.
        let installed = base.join("InstalledVodka");
        fs::create_dir_all(installed.join("plugins")).unwrap();
        fs::create_dir_all(installed.join("scripts")).unwrap();
        fs::write(installed.join("vodka.exe"), b"x").unwrap();
        t.set_runner_root(Some(installed.clone()));
        assert_eq!(t.runner_root(), Some(installed.as_path()));
        assert_eq!(
            t.layout.as_ref().and_then(|l| l.data_root.as_deref()),
            Some(good.as_path())
        );
        // A stale/bad remembered folder does not override auto-detection.
        let t3 = LiveTracker::with_config(None, Some(bad));
        assert_ne!(t3.runner_root(), Some(base.join("NotARunner").as_path()));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn find_game_process_matches_a_renamed_custom_exe() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let ping = PathBuf::from(root).join("System32").join("ping.exe");
        if !ping.is_file() {
            return;
        }
        let name = format!("gtavimap_customfork_{}.exe", std::process::id());
        let dst = std::env::temp_dir().join(&name);
        let _ = fs::remove_file(&dst);
        fs::copy(&ping, &dst).unwrap();
        let mut child = std::process::Command::new(&dst)
            .args(["-n", "20", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let want_pid = child.id();
        let mut got = None;
        for _ in 0..40 {
            if let Some((pid, exe)) = find_game_process(Some(&name)) {
                got = Some((pid, exe));
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_file(&dst);
        let (pid, exe) = got.expect("snapshot should find the renamed test exe");
        assert_eq!(pid, want_pid);
        assert_eq!(exe, name);
        assert_ne!(find_game_process(None).map(|(p, _)| p), Some(want_pid));
    }

    #[test]
    fn collectible_snapshot_handles_empty_seed_bulk_jump_and_decrease() {
        let mut seeded = false;
        let mut prev = HashMap::new();
        let mut dirty = false;

        // Empty initial RAM scan does not mark seeded.
        assert!(apply_collectible_snapshot(&mut seeded, &mut prev, &mut dirty, HashMap::new()).is_empty());
        assert!(!seeded);

        // First non-empty scan seeds baseline without emitting proximity pickups.
        let s1 = HashMap::from([(1u32, 1u32), (2, 2)]);
        assert!(apply_collectible_snapshot(&mut seeded, &mut prev, &mut dirty, s1).is_empty());
        assert!(seeded && dirty);

        // Single real pickup emits its key.
        dirty = false;
        let s2 = HashMap::from([(1u32, 1u32), (2, 2), (3, 1)]);
        assert_eq!(apply_collectible_snapshot(&mut seeded, &mut prev, &mut dirty, s2), vec![3]);
        assert!(dirty);

        // Count decrease (same key count) updates baseline so a later re-collect is noticed.
        dirty = false;
        let s3 = HashMap::from([(1u32, 1u32), (2, 1), (3, 1)]);
        assert!(apply_collectible_snapshot(&mut seeded, &mut prev, &mut dirty, s3).is_empty());
        assert_eq!(prev.get(&2), Some(&1));

        // Large bulk jump (> 8 new items, e.g. save load) suppresses proximity spam.
        let mut bulk = prev.clone();
        for k in 10..25 {
            bulk.insert(k, 1);
        }
        assert!(apply_collectible_snapshot(&mut seeded, &mut prev, &mut dirty, bulk).is_empty());
        assert_eq!(prev.len(), 18);

        // Unseeded empty scan (e.g. Chapter 1 after switching playthroughs in-session)
        // clears stale previous-playthrough hashes without marking seeded.
        seeded = false;
        assert!(apply_collectible_snapshot(&mut seeded, &mut prev, &mut dirty, HashMap::new()).is_empty());
        assert!(!seeded && prev.is_empty());
    }

    #[test]
    fn read_latest_save_skips_truncated_newest_header() {
        let root = std::env::temp_dir().join(format!("gtavimap_saves_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let save_dir = root.join("data").join("7952987A").join(SAVE_TITLE_SUBDIR);
        let old_dir = save_dir.join("SARC0000").join("v1");
        let new_dir = save_dir.join("SARC0015").join("v2");
        fs::create_dir_all(&old_dir).unwrap();
        fs::create_dir_all(&new_dir).unwrap();

        let make_hdr = |title: &str, stored: u32| {
            let mut b = vec![0u8; 0x180];
            b[..4].copy_from_slice(b"ASAV");
            b[0x14..0x18].copy_from_slice(&0x170u32.to_le_bytes());
            for (i, u) in title.encode_utf16().enumerate() {
                b[0x28 + i * 2..0x2A + i * 2].copy_from_slice(&u.to_le_bytes());
            }
            b[0x158..0x15C].copy_from_slice(&12.5f32.to_le_bytes());
            b[0x168..0x16C].copy_from_slice(&stored.to_le_bytes());
            b
        };
        // Older valid save.
        fs::write(old_dir.join("0"), make_hdr("Valid Mission", 0x180)).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        // Newer truncated save (stored > file len).
        fs::write(new_dir.join("0"), make_hdr("Mid Write", 0x9999)).unwrap();

        let got = read_latest_save(&root, "7952987A").expect("falls back to valid save");
        assert_eq!(got.mission, "Valid Mission");
        assert_eq!(got.slot, "Slot 1");
        assert_eq!(got.completion_pct, 12.5);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tracker_detach_resets_live_state_including_direct_camera_flag() {
        let mut t = LiveTracker::new();
        assert!(t.cam_fwd.is_none() && !t.cam_fwd_direct);
        t.pid = 1234;
        t.exe_name = "larp.exe".into();
        t.game_base = 0x1400_0000;
        t.player = Some(LivePlayer {
            x: 1.0,
            y: 2.0,
            z: 3.0,
            fwd_x: 0.0,
            fwd_y: 1.0,
            u: 0.5,
            v: 0.5,
        });
        t.cam_fwd = Some((1.0, 0.0));
        t.cam_fwd_direct = true;
        t.mod_waypoint = Some(Some((1.0, 2.0)));
        t.mod_done.insert(7);
        t.mod_done_dirty = true;
        t.mod_file_mtime = Some(SystemTime::UNIX_EPOCH);
        t.session_started_at = Some(SystemTime::UNIX_EPOCH);
        t.vtable_kind.insert(0x1000, 3);
        t.collectibles_seeded = true;
        t.live_found_counts.insert(42, 1);
        t.pending_pickups.push(LivePickup {
            hash: 42,
            meta_30: 1,
            meta_38: 2,
            x: 1.0,
            y: 2.0,
        });
        t.live_found_dirty = true;
        t.game_running = true;
        t.access_denied = true;
        t.detach();
        assert!(t.proc_handle.is_none());
        assert_eq!(t.pid, 0);
        assert!(t.exe_name.is_empty());
        assert_eq!(t.game_base, 0);
        assert!(t.player.is_none());
        assert!(t.cam_fwd.is_none() && !t.cam_fwd_direct);
        assert!(t.mod_waypoint.is_none());
        assert!(t.mod_done.is_empty());
        assert!(t.mod_file_mtime.is_none());
        assert!(t.session_started_at.is_none());
        assert!(t.vtable_kind.is_empty());
        assert!(!t.collectibles_seeded);
        assert!(t.live_found_counts.is_empty());
        assert!(t.pending_pickups.is_empty());
        assert!(!t.live_found_dirty);
        assert!(!t.game_running);
        assert!(!t.access_denied);
    }

    #[test]
    fn attach_outcome_populates_fields_and_stale_collectible_results_are_dropped() {
        let mut t = LiveTracker::new();
        // A null handle holder is enough for the state-only checks below (Drop skips null).
        let fake_handle = || Arc::new(ProcessHandle(ptr::null_mut()));
        assert!(t.apply_attach_outcome(AttachOutcome {
            game: Some(AttachedGame {
                handle: fake_handle(),
                pid: 4242,
                exe_name: "vodka.exe".into(),
                game_base: 0x7FF6_0000_0000,
                title_id: "7952987A".into(),
                root: Some(PathBuf::from(r"C:\Games\Vodka")),
                runner_root: Some(PathBuf::from(r"C:\Games\Vodka")),
                session_started_at: SystemTime::UNIX_EPOCH,
            }),
            access_denied: false,
        }));
        assert_eq!(t.pid, 4242);
        assert_eq!(t.exe_name, "vodka.exe");
        assert_eq!(t.game_base, 0x7FF6_0000_0000);
        assert_eq!(
            t.layout.as_ref().and_then(|l| l.data_root.as_deref()),
            Some(Path::new(r"C:\Games\Vodka"))
        );
        assert_eq!(t.runner_root(), Some(Path::new(r"C:\Games\Vodka")));
        assert!(t.game_running && !t.access_denied);
        assert_eq!(t.session_started_at, Some(SystemTime::UNIX_EPOCH));
        assert_eq!(t.handle(), ptr::null_mut());

        let gen = t.scan_gen;
        t.collectibles_seeded = true;
        t.live_found_counts.insert(7, 1);
        t.collectible_scan_in_flight = gen;
        t.vtable_kind.insert(0x1111, 2);

        // Current-generation snapshot: new count becomes a pending pickup at the scan-time position.
        t.apply_collectible_outcome(CollectibleScanOutcome {
            gen,
            vtable_kind: HashMap::from([(0x2222, 1)]),
            snapshot: Some(HashMap::from([(7, (2, 0x1000))])),
            scan_pos: (1.0, 2.0),
            proximity_ok: true,
        });
        assert_eq!(t.collectible_scan_in_flight, 0);
        assert_eq!(t.live_found_counts.get(&7), Some(&2));
        assert!(t.live_found_dirty);
        assert_eq!(t.vtable_kind, HashMap::from([(0x2222, 1)]));
        assert_eq!(
            t.pending_pickups,
            vec![LivePickup { hash: 7, meta_30: 0, meta_38: 0, x: 1.0, y: 2.0 }]
        );

        // A late result from an earlier generation (after detach) must be ignored.
        t.detach();
        let stale_gen = gen;
        assert_ne!(t.scan_gen, stale_gen);
        t.apply_collectible_outcome(CollectibleScanOutcome {
            gen: stale_gen,
            vtable_kind: HashMap::from([(0x3333, 1)]),
            snapshot: Some(HashMap::from([(7, (99, 0x1000))])),
            scan_pos: (0.0, 0.0),
            proximity_ok: true,
        });
        assert!(t.live_found_counts.is_empty(), "stale snapshot must not refill counts after detach");
        assert!(t.vtable_kind.is_empty());
        assert!(t.pending_pickups.is_empty());
    }

    #[test]
    fn waypoint_script_path_falls_back_to_larp_root_layouts() {
        let root = std::env::temp_dir().join(format!("gtavimap_wp_larp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut t = LiveTracker::new();
        t.layout = Some(RunnerLayout::new(
            Some(root.clone()),
            root.clone(),
        ));
        t.mod_file = None;
        assert!(t.waypoint_script_path().is_none());

        let scripts = root.join("scripts");
        let bin_scripts = root.join("bin").join("scripts");
        fs::create_dir_all(&bin_scripts).unwrap();
        let bin_script = bin_scripts.join("gtavimap_waypoint.luau");
        fs::write(&bin_script, b"-- bin").unwrap();
        assert_eq!(t.waypoint_script_path(), Some(bin_script));

        fs::create_dir_all(&scripts).unwrap();
        let script = scripts.join("gtavimap_waypoint.luau");
        fs::write(&script, b"-- scripts").unwrap();
        assert_eq!(t.waypoint_script_path(), Some(script));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_prefix_utf8_reads_bounded_prefix_and_handles_errors() {
        let dir = std::env::temp_dir().join(format!("gtavimap_prefix_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.txt");
        fs::write(&path, b"hello world").unwrap();
        assert_eq!(read_prefix_utf8(&path, 5).unwrap(), "hello");
        assert_eq!(read_prefix_utf8(&path, 64).unwrap(), "hello world");
        assert_eq!(read_prefix_utf8(&path, 0).unwrap(), "");
        fs::write(&path, [0xFF, 0xFE, b'A']).unwrap();
        assert!(read_prefix_utf8(&path, 8).unwrap().contains('A'));
        assert!(read_prefix_utf8(&dir.join("missing.txt"), 8).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn waypoint_script_path_requires_bridge_beside_mod_storage() {
        let root = std::env::temp_dir().join(format!("gtavimap_wp_path_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let scripts = root.join("scripts");
        let data = scripts.join(".data");
        fs::create_dir_all(&data).unwrap();
        let mod_file = data.join("gtavimap_sync.json");
        fs::write(&mod_file, b"{}").unwrap();
        let mut t = LiveTracker::new();
        t.test_set_mod_roots(Some(mod_file.clone()), None);
        assert!(t.waypoint_script_path().is_none());
        let script = scripts.join("gtavimap_waypoint.luau");
        fs::write(&script, b"-- test").unwrap();
        assert_eq!(t.waypoint_script_path(), Some(script));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn poll_reads_fresh_mod_camera_and_waypoint_and_respects_direct_priority() {
        let dir = std::env::temp_dir().join(format!("gtavimap_poll_mod_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gtavimap_sync.json");
        fs::write(
            &path,
            br#"{"done_json":"[\"0179139d\"]","cam_yaw":"90.0","waypoint":"12.3,45.6"}"#,
        )
        .unwrap();
        let mut t = LiveTracker::new();
        t.last_proc_scan = Some(Instant::now());
        t.last_save_scan = Some(Instant::now());
        t.mod_file = Some(path.clone());
        t.session_started_at = Some(SystemTime::UNIX_EPOCH);
        assert!(t.poll());
        assert!(!t.cam_fwd_direct);
        let (fx, fy) = t.cam_fwd.expect("mod cam_yaw parsed");
        assert!((fx + 1.0).abs() < 1e-9 && fy.abs() < 1e-9, "90 deg -> West ({fx},{fy})");
        assert_eq!(t.mod_waypoint, Some(Some((12.3, 45.6))));
        assert!(t.mod_done.contains(&0x0179_139D));
        assert!(t.mod_done_dirty);

        // Once direct 60 Hz memory is available, mod cam_yaw no longer overrides cam_fwd.
        t.cam_fwd_direct = true;
        t.cam_fwd = Some((0.0, 1.0));
        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            &path,
            br#"{"done_json":"[\"9164bfef\"]","cam_yaw":"180.0","waypoint":"99.0,100.0"}"#,
        )
        .unwrap();
        assert!(t.poll());
        assert!(t.cam_fwd_direct);
        assert_eq!(t.cam_fwd, Some((0.0, 1.0)));
        assert_eq!(t.mod_waypoint, Some(Some((99.0, 100.0))));
        assert_eq!(t.mod_done, HashSet::from([0x9164_BFEF]));

        // Writes older than the game session are rejected as stale for camera, but
        // the raw mod waypoint and its mtime are still reported for the exchange.
        t.cam_fwd_direct = false;
        t.session_started_at = Some(SystemTime::now() + Duration::from_secs(3600));
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&path, br#"{"done_json":"[]","cam_yaw":"45.0","waypoint":"none"}"#).unwrap();
        assert!(t.poll());
        assert!(t.cam_fwd.is_none());
        assert_eq!(t.mod_done, HashSet::new());
        assert_eq!(t.mod_waypoint, Some(None));
        assert!(t.mod_waypoint_mtime.is_some());

        // A fresh tracker reading an empty done_json ("[]") still marks mod_done_dirty
        // once so stale Playthrough 1 mod_synced pins are reconciled away.
        let mut fresh_t = LiveTracker::new();
        fresh_t.last_proc_scan = Some(Instant::now());
        fresh_t.last_save_scan = Some(Instant::now());
        fresh_t.mod_file = Some(path.clone());
        fresh_t.poll();
        assert!(fresh_t.mod_done.is_empty());
        assert!(fresh_t.mod_done_dirty);

        // Offline cutoff skips untouched pre-rollback gtavimap_sync.json across restarts,
        // then resumes once a newer write lands (or during a live game session).
        fs::write(&path, br#"{"done_json":"[\"0179139d\"]"}"#).unwrap();
        let cutoff = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(system_time_ms)
            .unwrap();
        let mut offline_t = LiveTracker::new();
        offline_t.last_proc_scan = Some(Instant::now());
        offline_t.last_save_scan = Some(Instant::now());
        offline_t.mod_file = Some(path.clone());
        offline_t.set_mod_done_ignore_before_ms(Some(cutoff));
        offline_t.poll();
        assert!(offline_t.mod_done.is_empty());
        assert!(!offline_t.mod_done_dirty);
        assert_eq!(offline_t.mod_done_ignore_before_ms(), Some(cutoff));

        std::thread::sleep(Duration::from_millis(20));
        fs::write(&path, br#"{"done_json":"[\"9164bfef\"]"}"#).unwrap();
        offline_t.poll();
        assert_eq!(offline_t.mod_done, HashSet::from([0x9164_BFEF]));
        assert!(offline_t.mod_done_dirty);
        assert_eq!(offline_t.mod_done_ignore_before_ms(), None);

        // Setting a cutoff after mod_done was already loaded clears cached mod_done so
        // a later fresh write with the exact same IDs still re-syncs and clears the cutoff.
        offline_t.mod_done_dirty = false;
        let cutoff2 = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(system_time_ms)
            .unwrap();
        offline_t.set_mod_done_ignore_before_ms(Some(cutoff2));
        assert!(offline_t.mod_done.is_empty() && !offline_t.mod_done_dirty);
        std::thread::sleep(Duration::from_millis(20));
        fs::write(&path, br#"{"done_json":"[\"9164bfef\"]"}"#).unwrap();
        offline_t.poll();
        assert_eq!(offline_t.mod_done, HashSet::from([0x9164_BFEF]));
        assert!(offline_t.mod_done_dirty);
        assert_eq!(offline_t.mod_done_ignore_before_ms(), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn poll_clears_stale_wishlist_mod_state_and_missing_key() {
        let dir = std::env::temp_dir().join(format!("gtavimap_poll_wishlist_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gtavimap_sync.json");
        let wl_json = r#"{"unlocked":true,"completed":true,"delivered":["dubsta"],"cars":[{"model":"dubsta","name":"Benefactor Dubsta","x":1.0,"y":2.0,"z":3.0,"dist":4,"dir":"N"}]}"#;
        fs::write(&path, serde_json::json!({"wishlist_json": wl_json}).to_string()).unwrap();
        let mut t = LiveTracker::new();
        t.last_proc_scan = Some(Instant::now());
        t.last_save_scan = Some(Instant::now());
        t.mod_file = Some(path.clone());
        t.session_started_at = Some(SystemTime::now() + Duration::from_secs(3600));
        t.poll();
        assert!(t.mod_wishlist.is_none(), "stale wishlist state must be ignored");

        t.session_started_at = Some(SystemTime::UNIX_EPOCH);
        t.mod_file_mtime = None;
        assert!(t.poll());
        let wl = t.mod_wishlist.clone().expect("fresh wishlist parsed");
        assert!(wl.unlocked && wl.completed);
        assert!(wl.delivered_models.contains("dubsta"));
        assert_eq!(wl.cars.len(), 1);

        std::thread::sleep(Duration::from_millis(20));
        fs::write(&path, r#"{"cam_yaw":"1.0"}"#).unwrap();
        assert!(t.poll());
        assert!(t.mod_wishlist.is_none(), "missing wishlist_json clears old state");

        std::thread::sleep(Duration::from_millis(20));
        t.mod_file_mtime = None;
        fs::write(&path, serde_json::json!({"wishlist_json": wl_json}).to_string()).unwrap();
        t.session_started_at = Some(SystemTime::UNIX_EPOCH);
        assert!(t.poll());
        assert!(t.mod_wishlist.is_some());
        fs::remove_file(&path).unwrap();
        assert!(t.poll());
        assert!(t.mod_wishlist.is_none(), "missing mod storage clears old state");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unattached_tracker_has_no_motion_sample() {
        assert!(LiveTracker::new().sample_motion().is_none());
    }

    #[test]
    fn direct_camera_sample_falls_back_when_matrix_becomes_unavailable() {
        let mut t = LiveTracker::new();
        let east = (1.0, 0.0);
        assert!(t.apply_memory_cam_sample(Some(east)));
        assert!(t.cam_fwd_direct);
        assert_eq!(t.cam_fwd, Some(east));
        assert!(!t.apply_memory_cam_sample(Some(east)), "same heading is not a change");
        // A rejected/unreadable matrix drops the stale direct heading and asks
        // the mod-file step to re-read `cam_yaw` this poll.
        t.mod_file_mtime = Some(SystemTime::UNIX_EPOCH);
        assert!(t.apply_memory_cam_sample(None));
        assert!(!t.cam_fwd_direct);
        assert_eq!(t.cam_fwd, None);
        assert_eq!(t.mod_file_mtime, None);
        // Not in direct mode: an empty sample must not touch the mod fallback.
        t.cam_fwd = Some((0.0, -1.0));
        t.mod_file_mtime = Some(SystemTime::UNIX_EPOCH);
        assert!(!t.apply_memory_cam_sample(None));
        assert_eq!(t.cam_fwd, Some((0.0, -1.0)));
        assert_eq!(t.mod_file_mtime, Some(SystemTime::UNIX_EPOCH));
        // Direct memory recovering takes priority again.
        assert!(t.apply_memory_cam_sample(Some((0.6, 0.8))));
        assert!(t.cam_fwd_direct);
        assert_eq!(t.cam_fwd, Some((0.6, 0.8)));
    }

    #[test]
    fn mod_and_matrix_parsers_reject_invalid_payloads() {
        assert!(parse_mod_storage_value(&serde_json::json!({"done_json": "not-json"})).is_none());
        assert!(parse_mod_storage_value(&serde_json::json!({"done_json": 5})).is_none());
        assert_eq!(
            parse_mod_storage_value(&serde_json::json!({"done_json": "[\"zzzz\",\"0000000a\"]"})),
            Some(HashSet::from([10]))
        );
        for bad in ["NaN", "inf", "nope", ""] {
            let v = serde_json::json!({"cam_yaw": bad});
            assert!(parse_mod_cam_yaw_value(&v).is_none(), "{bad}");
        }
        assert!(parse_mod_cam_yaw_value(&serde_json::json!({"cam_yaw": 45.0})).is_none());
        assert_eq!(parse_mod_waypoint_value(&serde_json::json!({"waypoint": ""})), Some(None));
        assert_eq!(
            parse_mod_waypoint_value(&serde_json::json!({"waypoint": " -5.5 , 6.5 "})),
            Some(Some((-5.5, 6.5)))
        );
        assert_eq!(parse_mod_waypoint_value(&serde_json::json!({"waypoint": "NaN,1"})), None);
        assert_eq!(parse_mod_waypoint_value(&serde_json::json!({"waypoint": "1"})), None);
        assert!(parse_play_log("build wrong-prefix\nmapped at 0x7ff927a00000").is_none());
        assert!(parse_play_log("build b99f876b74d4a77f").is_none());
        assert!(parse_asav_title(b"").is_none());
        assert!(parse_asav_title(b"ASAV").is_none());
        assert!(parse_mat34v(&[0u8; 63]).is_none());
        assert!(parse_mat34v(&[0u8; 64]).is_none());
        let mut short = vec![0u8; 0x200];
        short[0..2].copy_from_slice(b"MZ");
        assert!(!is_gta_vi_1_0_2_1_pe_header(&short));
        assert!(!ptr_ok(0));
        assert!(ptr_ok(0x10000));
        assert!(!ptr_ok(0x10002));
    }

    #[test]
    fn ram_metadata_mapping_covers_live_collectible_categories() {
        assert!(ram_category_matches(0x4CB8_F167, 0, "magazine"));
        assert!(ram_category_matches(0, 0xF00D_FD81, "magazine"));
        assert!(!ram_category_matches(0x4CB8_F167, 0, "card"));
        assert!(ram_category_matches(0x68DF_C7F8, 0x2F6D_591B, "doubloon"));
        assert!(!ram_category_matches(0x68DF_C7F8, 0x2F6D_591B, "card"));
        for key in ["card", "package", "loot"] {
            assert!(ram_category_matches(0x68DF_C7F8, 0, key));
        }
        assert!(!ram_category_matches(0x68DF_C7F8, 0, "magazine"));
        assert!(ram_category_matches(0x04AF_1D65, 0, "flamingo"));
        assert!(ram_category_matches(0xFFD7_38EE, 0, "watch"));
        assert!(ram_category_matches(0, 0x8C65_C9C9, "bookswap"));
        for key in ["waink", "mural", "streetart", "magazine"] {
            assert!(ram_category_matches(0xAA50_CECE, 0, key));
        }
        assert!(ram_category_matches(0, 0xAEDA_7008, "hoop"));
        assert!(!ram_category_matches(1, 2, "anything"));
        assert!(!ram_category_matches(0, 0, "card"));
    }

    #[test]
    fn parse_route_file_checks_pid_clear_and_points() {
        let valid = "v1 1234 100.00 -200.00 1321.5 0\n10.00 20.00\n50.00 -50.00\n100.00 -200.00\n";
        let Some(RouteUpdate::Active(got)) = parse_route_file(valid, 1234) else {
            panic!("expected active route");
        };
        assert_eq!(got.waypoint, (100.0, -200.0));
        assert!((got.length_m - 1321.5).abs() < 1e-6);
        assert_eq!(got.points_uv.len(), 3);
        assert!(parse_route_file(valid, 9999).is_none());
        assert!(is_other_pid_route_header(valid, 9999));
        assert!(!is_other_pid_route_header(valid, 1234));
        assert!(!is_other_pid_route_header("v1 1234", 9999));
        assert_eq!(parse_route_file("v1 1234 none\n", 1234), Some(RouteUpdate::Cleared));
        assert!(parse_route_file("garbage", 1234).is_none());
    }

    #[test]
    fn wishlist_mod_json_and_cfg_formatter_roundtrip() {
        let v: serde_json::Value = serde_json::json!({
            "wishlist_json": r#"{"unlocked":true,"completed":false,"delivered":["zorrusso"],"cars":[{"model":"italirsx","name":"Grotti Itali RSX","x":120.5,"y":-45.0,"z":12.0,"dist":140,"dir":"NE"}]}"#
        });
        let wl = parse_mod_wishlist_value(&v).expect("parsed wishlist");
        assert!(wl.unlocked && !wl.completed);
        assert!(wl.delivered_models.contains("zorrusso"));
        assert_eq!(wl.cars.len(), 1);
        assert_eq!(wl.cars[0].name, "Grotti Itali RSX");
        assert_eq!(wl.cars[0].dist_m, 140);
        assert_eq!(wl.cars[0].dir, "NE");

        let lua = format_wishlist_cfg_luau(
            true,
            true,
            false,
            3,
            &["dubsta".into(), "bad\"inj".into(), "zorrusso".into()],
        );
        assert!(lua.contains("enabled = true"));
        assert!(lua.contains("snooze = 3"));
        assert!(lua.contains("\"dubsta\",\"zorrusso\""));
        assert!(!lua.contains("bad"));
    }

    #[test]
    fn waypoint_cmd_carries_player_z_only_when_finite() {
        let dir = std::env::temp_dir().join(format!("gtavimap_wp_z_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut tracker = LiveTracker::new();
        tracker.test_set_waypoint_cmd_path(dir.join("cmd.txt"));
        tracker.player = Some(LivePlayer {
            x: 1.0,
            y: 2.0,
            z: 31.5,
            fwd_x: 0.0,
            fwd_y: 1.0,
            u: 0.0,
            v: 0.0,
        });
        tracker.write_waypoint_cmd(-5953.0, 1632.0, false).unwrap();
        assert!(fs::read_to_string(dir.join("cmd.txt")).unwrap().ends_with(" set -5953.0 1632.0 31.5\n"));
        tracker.player.as_mut().unwrap().z = f64::NAN;
        tracker.write_waypoint_cmd(1.0, 2.0, false).unwrap();
        assert!(fs::read_to_string(dir.join("cmd.txt")).unwrap().ends_with(" set 1.0 2.0\n"));
        tracker.write_waypoint_cmd(0.0, 0.0, true).unwrap();
        assert!(fs::read_to_string(dir.join("cmd.txt")).unwrap().ends_with(" clear\n"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn runner_root_separate_from_data_root_finds_plugin_and_scripts() {
        let dir = std::env::temp_dir().join(format!("gtavimap_runner_sep_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let data = dir.join("larp");
        let runner = dir.join("VODKA");
        fs::create_dir_all(data.join("data").join("7952987A")).unwrap();
        fs::create_dir_all(runner.join("plugins")).unwrap();
        fs::create_dir_all(runner.join("scripts").join(".data")).unwrap();
        fs::write(runner.join("plugins").join("gtavimap_route.asi"), b"asi").unwrap();
        let script = runner.join("scripts").join("gtavimap_waypoint.luau");
        fs::write(&script, b"-- wp").unwrap();
        let mod_file = runner.join("scripts").join(".data").join("gtavimap_sync.json");
        fs::write(&mod_file, b"{}").unwrap();

        let mut t = LiveTracker::new();
        t.layout = Some(RunnerLayout::new(Some(data), runner));
        t.mod_file = None;
        assert!(t.route_plugin_installed());
        assert_eq!(t.waypoint_script_path(), Some(script));

        // Offline poll finds the sync mod under the runner folder, not the data root.
        t.last_proc_scan = Some(Instant::now());
        t.last_save_scan = None;
        t.exe_name = "vodka.exe".into();
        t.poll();
        assert_eq!(t.mod_file, Some(mod_file));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn route_plugin_is_checked_only_in_the_current_runner() {
        let dir = std::env::temp_dir().join(format!("gtavimap_plugin_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let current = dir.join("Current");
        let scripts = current.join("scripts");
        fs::create_dir_all(&scripts).unwrap();
        fs::create_dir_all(current.join("plugins")).unwrap();
        let other = dir.join("Other");
        fs::create_dir_all(other.join("plugins")).unwrap();
        fs::write(other.join("plugins").join("gtavimap_route.asi"), b"asi").unwrap();
        let mut tracker = LiveTracker::new();
        tracker.test_set_mod_roots(Some(scripts.join(".data").join("gtavimap_sync.json")), Some(other));
        assert!(!tracker.route_plugin_installed());
        fs::write(current.join("plugins").join("gtavimap_route.asi"), b"asi").unwrap();
        assert!(tracker.route_plugin_installed());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn vodka_inside_a_game_data_folder_resolves_to_the_vodka_folder() {
        let dir = std::env::temp_dir().join(format!("gtavimap_vodka_in_game_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let game = dir.join("game");
        fs::create_dir_all(game.join("data")).unwrap();
        let vodka = game.join("vodka");
        fs::create_dir_all(vodka.join("plugins")).unwrap();
        fs::create_dir_all(vodka.join("scripts").join(".data")).unwrap();
        fs::write(vodka.join("vodka.exe"), b"x").unwrap();
        fs::write(vodka.join("plugins").join("gtavimap_route.asi"), b"asi").unwrap();
        let exe = vodka.join("vodka.exe");
        assert_eq!(runner::resolve_runner_from_exe(&exe), Some(vodka.clone()));
        let cfg = serde_json::json!({
            "paths": { "larpExe": exe }
        });
        assert_eq!(runner::roots_from_config_json(cfg.to_string().as_bytes()).1, Some(vodka.clone()));
        // Waypoint from GTAVIMap.exe placed under <runner>\mods also finds the runner.
        let mods = vodka.join("mods");
        fs::create_dir_all(&mods).unwrap();
        let app = mods.join("GTAVIMap.exe");
        fs::write(&app, b"x").unwrap();
        assert_eq!(runner::runner_dir_from_path(&app), Some(vodka.clone()));
        let mut t = LiveTracker::new();
        t.test_set_mod_roots(Some(vodka.join("scripts").join(".data").join("gtavimap_sync.json")), None);
        assert!(t.route_plugin_installed());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn x3gps_routes_waypoints_through_vise_script_even_if_route_asi_present() {
        let dir = std::env::temp_dir().join(format!("gtavimap_x3gps_wp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("plugins")).unwrap();
        fs::create_dir_all(dir.join("scripts")).unwrap();
        fs::write(dir.join("plugins").join("x3GPS.dll"), b"x3").unwrap();
        fs::write(dir.join("plugins").join("gtavimap_route.asi"), b"asi").unwrap();
        fs::write(dir.join("scripts").join("gtavimap_sync.luau"), b"--sync").unwrap();

        let mut t = LiveTracker::new();
        t.layout = Some(RunnerLayout::for_root(&dir));
        assert!(t.x3gps_installed());
        assert_eq!(
            t.waypoint_target(),
            Some(WaypointTarget::Script(dir.join("scripts").join("gtavimap_waypoint.luau")))
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
