//! In-process fastest-route plugin for GTA VI build 1.0.2.1 (LarpCity & VODKA).
//!
//! Routing RVAs, request flags, slot layout and best-side ring search are adapted
//! from Alexr03/x3GPS (MIT License).
//!
//! Behaviour:
//! - Always computes the fastest road route (one-way shortcuts allowed +
//!   perpendicular better-side probing near the pin, planned by travel time and
//!   testing shortest distance on short < 1 km trips) and exports its polyline
//!   to `%TEMP%\gtavimap_route_path.txt` for GTAVIMap Native.
//! - Reads `%TEMP%\gtavimap_route_cfg.txt` ("1" or "0"):
//!   - "1" (default): also applies the fastest route to the in-game GPS (slot 0).
//!   - "0": leaves slot 0 untouched while computing the app's fastest route
//!     invisibly in slot 3 (`kShow = 0`, leaving slot 2 free for RydeMe).

mod graph;
mod hook;
mod ipc;
mod natives;
mod planner;

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{CloseHandle, HMODULE, TRUE};
use windows_sys::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::System::Threading::{
    AcquireSRWLockExclusive, CreateThread, ReleaseSRWLockExclusive, SRWLOCK, SRWLOCK_INIT, Sleep,
};

use hook::{
    K_FRAME_HASH, K_FRAME_RVA, K_FRAME_STOLEN, K_START_ROUTE_HASH, K_START_ROUTE_RVA,
    K_START_ROUTE_STOLEN, K_TICK_NATIVES, caller_starts_tick, detour, dispatch_hooked,
    gpstools_present, gtavimap_tick_hook_0, gtavimap_tick_hook_1, gtavimap_tick_hook_2, in_self,
    in_title, record_self_image_range, through_a_hook, title_base, x3gps_present,
};
use ipc::{
    WaypointCmd, export_cleared, export_route, log_line, read_game_fastest_cfg, read_waypoint_cmd,
    reset_log,
};
use natives::{
    Frame, HandlerFn, K_BLIP_KIND, K_DESTINATION, K_DESTINATION_BYTES, K_PASS_FLAGS,
    K_REQUEST_BYTES, K_RULES, K_SLOT, K_TRIAL_SLOT, K_WAYPOINT_SLOT, StartRouteFn,
    apply_fastest_pass_flags, apply_fastest_rules, ask, blip_coords, clear_in_game_waypoint,
    create_hidden_helper, direct_icon_ops_ok, move_blip, read_route_points_into, remove_blip,
    route_end, route_length, route_point_count, route_ready, set_in_game_waypoint, slot_busy,
    stop_route, waypoint_active,
};
use planner::{Planner, RouteHost, Slot};

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Point {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct Seen {
    pub request: [u8; K_REQUEST_BYTES],
    pub destination: [u8; K_DESTINATION_BYTES],
    pub manager: *mut c_void,
    pub waypoint: i32,
    pub fresh: bool,
}

impl Seen {
    const fn zeroed() -> Self {
        Self {
            request: [0; K_REQUEST_BYTES],
            destination: [0; K_DESTINATION_BYTES],
            manager: ptr::null_mut(),
            waypoint: 0,
            fresh: false,
        }
    }
}

struct SharedState {
    seen: Seen,
    rules_for: i32,
    game_rules: u32,
    game_pass_flags: u32,
    answered_for: i32,
    answered_by_distance: bool,
    helper: i32,
}

impl SharedState {
    const fn new() -> Self {
        Self {
            seen: Seen::zeroed(),
            rules_for: 0,
            game_rules: 0,
            game_pass_flags: 0,
            answered_for: 0,
            answered_by_distance: false,
            helper: 0,
        }
    }
}

struct SyncSrwLock(std::cell::UnsafeCell<SRWLOCK>);
unsafe impl Sync for SyncSrwLock {}

static SEEN_LOCK: SyncSrwLock = SyncSrwLock(std::cell::UnsafeCell::new(SRWLOCK_INIT));
static mut SHARED: SharedState = SharedState::new();

const K_PAUSED_TICK_MS: u64 = 500;

pub(crate) static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
static START_ROUTE_ORIG: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static TICK_ORIG: [AtomicPtr<c_void>; 3] = [
    AtomicPtr::new(ptr::null_mut()),
    AtomicPtr::new(ptr::null_mut()),
    AtomicPtr::new(ptr::null_mut()),
];
static TICK_SEEN: [AtomicBool; 3] = [
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];
static FRAME_ORIG: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
static FRAME_TICK_SEEN: AtomicBool = AtomicBool::new(false);
static TICKING: AtomicBool = AtomicBool::new(false);
static LAST_TICK_MS: AtomicU64 = AtomicU64::new(0);
/// Last tick driven by the game's scripts; a gap of K_PAUSED_TICK_MS means paused
/// or that another mod's hooks keep script ticks from reaching us.
static LAST_SCRIPT_TICK_MS: AtomicU64 = AtomicU64::new(0);
pub(crate) static GAME_FASTEST: AtomicBool = AtomicBool::new(true);
pub(crate) static TRIAL_SLOT_PREEMPTED: AtomicBool = AtomicBool::new(false);
static GPSTOOLS_PRESENT: AtomicBool = AtomicBool::new(false);
static SELF_MODULE: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

thread_local! {
    static IN_TICK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn with_shared<R>(f: impl FnOnce(&mut SharedState) -> R) -> R {
    struct SrwGuard;
    impl Drop for SrwGuard {
        fn drop(&mut self) {
            unsafe { ReleaseSRWLockExclusive(SEEN_LOCK.0.get()) };
        }
    }
    unsafe {
        AcquireSRWLockExclusive(SEEN_LOCK.0.get());
        let _guard = SrwGuard;
        f(&mut *ptr::addr_of_mut!(SHARED))
    }
}

unsafe extern "C" fn start_route_hook(manager: *mut c_void, request: *mut u8) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut destination = ptr::null_mut::<u8>();
        if !request.is_null() {
            let mut ptr_bytes = [0u8; 8];
            ptr::copy_nonoverlapping(request.add(K_DESTINATION), ptr_bytes.as_mut_ptr(), 8);
            destination = usize::from_le_bytes(ptr_bytes) as *mut u8;
        }
        let game_fastest = GAME_FASTEST.load(Ordering::Relaxed);
        if !request.is_null() && *request.add(K_SLOT) == K_TRIAL_SLOT as u8 {
            TRIAL_SLOT_PREEMPTED.store(true, Ordering::Release);
        }
        let mut use_by_distance = false;
        let mut is_fresh = false;
        let gpstools = GPSTOOLS_PRESENT.load(Ordering::Relaxed);
        if !destination.is_null()
            && *request.add(K_SLOT) == K_WAYPOINT_SLOT as u8
            && *destination.add(8) == K_BLIP_KIND
        {
            let mut blip_bytes = [0u8; 4];
            ptr::copy_nonoverlapping(destination.add(0x10), blip_bytes.as_mut_ptr(), 4);
            let blip = i32::from_le_bytes(blip_bytes);

            with_shared(|sh| {
                if !gpstools {
                    let mut rules_bytes = [0u8; 4];
                    let mut pass_bytes = [0u8; 4];
                    if blip != sh.rules_for && blip != sh.helper {
                        sh.rules_for = blip;
                        ptr::copy_nonoverlapping(request.add(K_RULES), rules_bytes.as_mut_ptr(), 4);
                        sh.game_rules = u32::from_le_bytes(rules_bytes);
                        ptr::copy_nonoverlapping(request.add(K_PASS_FLAGS), pass_bytes.as_mut_ptr(), 4);
                        sh.game_pass_flags = u32::from_le_bytes(pass_bytes);
                    } else {
                        ptr::copy_nonoverlapping(sh.game_rules.to_le_bytes().as_ptr(), request.add(K_RULES), 4);
                        ptr::copy_nonoverlapping(
                            sh.game_pass_flags.to_le_bytes().as_ptr(),
                            request.add(K_PASS_FLAGS),
                            4,
                        );
                    }
                }

                if blip == sh.answered_for {
                    if !gpstools && game_fastest {
                        if sh.helper != 0 {
                            ptr::copy_nonoverlapping(sh.helper.to_le_bytes().as_ptr(), destination.add(0x10), 4);
                        }
                        use_by_distance = sh.answered_by_distance;
                    }
                } else if blip != sh.helper {
                    ptr::copy_nonoverlapping(request, sh.seen.request.as_mut_ptr(), K_REQUEST_BYTES);
                    ptr::copy_nonoverlapping(destination, sh.seen.destination.as_mut_ptr(), K_DESTINATION_BYTES);
                    sh.seen.manager = manager;
                    sh.seen.waypoint = blip;
                    sh.seen.fresh = true;
                    is_fresh = true;
                }
            });
            if is_fresh && !gpstools {
                // Clear stale hints synchronously before `orig` dispatches the new search so
                // `take_fresh_job()` on the later tick cannot wipe this search's own hint.
                graph::clear_shift_hints();
            }
        }
        if !request.is_null()
            && *request.add(K_SLOT) == K_WAYPOINT_SLOT as u8
            && game_fastest
            && !gpstools
        {
            let mut rules_bytes = [0u8; 4];
            ptr::copy_nonoverlapping(request.add(K_RULES), rules_bytes.as_mut_ptr(), 4);
            let rules = apply_fastest_rules(u32::from_le_bytes(rules_bytes), use_by_distance);
            ptr::copy_nonoverlapping(rules.to_le_bytes().as_ptr(), request.add(K_RULES), 4);

            let mut pass_bytes = [0u8; 4];
            ptr::copy_nonoverlapping(request.add(K_PASS_FLAGS), pass_bytes.as_mut_ptr(), 4);
            let pass = apply_fastest_pass_flags(u32::from_le_bytes(pass_bytes));
            ptr::copy_nonoverlapping(pass.to_le_bytes().as_ptr(), request.add(K_PASS_FLAGS), 4);
        }
    }));

    let orig = loop {
        let p = START_ROUTE_ORIG.load(Ordering::Acquire);
        if !p.is_null() {
            break p;
        }
        std::hint::spin_loop();
    };
    let f: StartRouteFn = std::mem::transmute(orig);
    f(manager, request);
}

fn paused_route_sig(count: i32, len: f32, pin: Point) -> (i32, i32, i32, i32) {
    (
        count,
        len.round() as i32,
        (pin.x * 10.0).round() as i32,
        (pin.y * 10.0).round() as i32,
    )
}

struct GameHost {
    now_ms: u64,
    job: Option<Seen>,
    wp_cmd_read_ms: Option<u64>,
    last_wp_cmd_seq: u64,
    cfg_read_ms: Option<u64>,
    paused_export_ms: u64,
    paused_exported_sig: Option<(i32, i32, i32, i32)>,
    paused_pts: Vec<(f32, f32)>,
}

impl GameHost {
    fn new() -> Self {
        Self {
            now_ms: 0,
            job: None,
            wp_cmd_read_ms: None,
            last_wp_cmd_seq: 0,
            cfg_read_ms: None,
            paused_export_ms: 0,
            paused_exported_sig: None,
            paused_pts: Vec::new(),
        }
    }

    /// Read-only slot-0 route export safe to call from `frame_hook` while paused
    /// (no `N_ADD_BLIP` / helper creation, which requires an active script thread).
    /// Leaves `sh.seen.fresh` untouched so `Planner` still optimizes on unpause.
    unsafe fn export_paused_slot0(&mut self, now: u64) {
        if now.saturating_sub(self.paused_export_ms) < 250 {
            return;
        }
        self.paused_export_ms = now;
        if !waypoint_active() {
            if self.paused_exported_sig != Some((0, 0, 0, 0)) {
                export_cleared();
                self.paused_exported_sig = Some((0, 0, 0, 0));
            }
            return;
        }
        if !route_ready(K_WAYPOINT_SLOT) {
            return;
        }
        let count = route_point_count(K_WAYPOINT_SLOT);
        let len = route_length(K_WAYPOINT_SLOT);
        if count < 2 {
            return;
        }
        let waypoint = with_shared(|sh| sh.seen.waypoint);
        let pin = (waypoint != 0)
            .then(|| blip_coords(waypoint))
            .flatten()
            .or_else(|| route_end(K_WAYPOINT_SLOT));
        let Some(pin) = pin else { return };
        let sig = paused_route_sig(count, len, pin);
        if self.paused_exported_sig == Some(sig) {
            return;
        }
        read_route_points_into(K_WAYPOINT_SLOT, &mut self.paused_pts);
        if self.paused_pts.len() >= 2 {
            export_route(pin, len, GAME_FASTEST.load(Ordering::Relaxed), &self.paused_pts);
            self.paused_exported_sig = Some(sig);
        }
    }

    unsafe fn poll_waypoint_cmd(&mut self, now: u64) -> bool {
        if self.wp_cmd_read_ms.is_some_and(|t| now.saturating_sub(t) < 100) {
            return false;
        }
        let seeded = self.wp_cmd_read_ms.is_some();
        self.wp_cmd_read_ms = Some(now);
        let Some(cmd) = read_waypoint_cmd() else {
            return false;
        };
        let seq = match cmd {
            WaypointCmd::Set(s, ..) | WaypointCmd::Clear(s) => s,
        };
        // Ignore stale commands left in %TEMP% from an earlier session before this game started.
        if !seeded {
            self.last_wp_cmd_seq = seq;
            return false;
        }
        if seq == self.last_wp_cmd_seq {
            return false;
        }
        self.last_wp_cmd_seq = seq;
        self.paused_exported_sig = None;
        match cmd {
            WaypointCmd::Set(_, x, y, z) => {
                set_in_game_waypoint(x, y, z);
                log_line(&format!("waypoint cmd set ({x:.1}, {y:.1}, z {z:.1})"));
            }
            WaypointCmd::Clear(_) => {
                clear_in_game_waypoint();
                log_line("waypoint cmd clear");
            }
        }
        true
    }
}

impl RouteHost for GameHost {
    fn now_ms(&self) -> u64 { self.now_ms }

    fn poll_cfg(&mut self) -> Option<bool> {
        if self.cfg_read_ms.is_some_and(|t| self.now_ms.saturating_sub(t) < 300) {
            return None;
        }
        self.cfg_read_ms = Some(self.now_ms);
        // When GpsTools owns routing, report game_fastest=true to Planner so it exports
        // GpsTools's slot-0 route passively without ever touching slot 3.
        let want = if GPSTOOLS_PRESENT.load(Ordering::Relaxed) {
            true
        } else {
            read_game_fastest_cfg()
        };
        GAME_FASTEST.store(want, Ordering::Relaxed);
        Some(want)
    }

    fn take_fresh_job(&mut self) -> Option<String> {
        let seen = with_shared(|sh| {
            if sh.seen.fresh {
                sh.seen.fresh = false;
                Some(sh.seen)
            } else {
                None
            }
        })?;
        self.job = Some(seen);
        Some(format!("{:x}", seen.waypoint))
    }

    fn clear_job(&mut self) { self.job = None; }

    fn job_pin(&self) -> Option<Point> {
        self.job.and_then(|s| unsafe { blip_coords(s.waypoint) })
    }

    fn waypoint_active(&self) -> bool {
        self.job.is_some() && unsafe { waypoint_active() }
    }

    fn route_meta(&self, slot: Slot) -> Option<(i32, f32)> {
        let s = slot as i32;
        unsafe {
            if !route_ready(s) {
                return None;
            }
            Some((route_point_count(s), route_length(s)))
        }
    }

    fn graph_active(&self) -> bool {
        graph::is_active() || GPSTOOLS_PRESENT.load(Ordering::Relaxed)
    }

    fn take_shift_hint(&mut self, slot: Slot, pin: Point) -> Option<Point> {
        if GPSTOOLS_PRESENT.load(Ordering::Relaxed) {
            return None;
        }
        unsafe { graph::take_shift_hint(slot as usize, pin) }
    }

    fn clear_shift_hints(&mut self) {
        if !GPSTOOLS_PRESENT.load(Ordering::Relaxed) {
            unsafe { graph::clear_shift_hints() }
        }
    }

    fn route_end(&self, slot: Slot) -> Option<Point> {
        unsafe { route_end(slot as i32) }
    }

    fn read_route_points(&self, slot: Slot, out: &mut Vec<(f32, f32)>) {
        unsafe { read_route_points_into(slot as i32, out) };
    }

    fn trial_busy(&self) -> bool {
        unsafe { slot_busy(K_TRIAL_SLOT) }
    }

    fn trial_preempted(&self) -> bool {
        TRIAL_SLOT_PREEMPTED.load(Ordering::Acquire)
    }

    fn clear_preempted(&mut self) {
        TRIAL_SLOT_PREEMPTED.store(false, Ordering::Release);
    }

    fn ask(&mut self, slot: Slot, use_helper: bool, fastest: bool, by_distance: bool) {
        if GPSTOOLS_PRESENT.load(Ordering::Relaxed) {
            return;
        }
        let Some(seen) = self.job else { return };
        let to = if use_helper {
            let h = with_shared(|sh| sh.helper);
            if h == 0 {
                return;
            }
            h
        } else {
            seen.waypoint
        };
        unsafe { ask(&seen, slot as i32, to, fastest, by_distance) };
    }

    fn stop_trial(&mut self) {
        unsafe { stop_route(K_TRIAL_SLOT) };
    }

    fn set_answered(&mut self, by_distance: bool) {
        if let Some(seen) = self.job {
            with_shared(|sh| {
                sh.answered_for = seen.waypoint;
                sh.answered_by_distance = by_distance;
            });
        }
    }

    fn clear_answered(&mut self) {
        with_shared(|sh| {
            sh.answered_for = 0;
            sh.answered_by_distance = false;
        });
    }

    fn create_helper(&mut self, at: Point) -> bool {
        let h = unsafe { create_hidden_helper(at) };
        if h == 0 {
            return false;
        }
        with_shared(|sh| sh.helper = h);
        true
    }

    fn move_helper(&mut self, to: Point) {
        let h = with_shared(|sh| sh.helper);
        if h != 0 {
            unsafe { move_blip(h, to) };
        }
    }

    fn drop_helper(&mut self) {
        let blip = with_shared(|sh| {
            let b = sh.helper;
            sh.helper = 0;
            b
        });
        unsafe { remove_blip(blip) };
    }

    fn export_route(&mut self, pin: Point, length_m: f32, game_fastest: bool, points: &[(f32, f32)]) {
        export_route(pin, length_m, game_fastest, points);
    }

    fn clear_export(&mut self) { export_cleared(); }

    fn log(&mut self, msg: &str) { log_line(msg); }
}

struct TickState {
    planner: Planner,
    host: GameHost,
}

impl TickState {
    fn new() -> Self {
        Self {
            planner: Planner::new(),
            host: GameHost::new(),
        }
    }
}

struct TickGuard;
impl Drop for TickGuard {
    fn drop(&mut self) {
        IN_TICK.with(|c| c.set(false));
        TICKING.store(false, Ordering::Release);
    }
}

// Single-owner tick state protected by the `TICKING` atomic gate below.
static mut GLOBAL_TICK: Option<TickState> = None;

unsafe fn tick_from(caller: usize, which: usize) {
    let base = GAME_BASE.load(Ordering::Acquire);
    if in_title(base, caller) || in_self(caller) {
        run_tick(Some(which));
        return;
    }
    // Calls arriving from another mod's code keep the dispatch check and stack
    // walk off the hot path: at most one check per tick interval.
    let now = GetTickCount64();
    if now.saturating_sub(LAST_TICK_MS.load(Ordering::Relaxed)) < 16 {
        return;
    }
    let by_dispatch = dispatch_hooked(base);
    let chained = !by_dispatch && through_a_hook(base);
    if !caller_starts_tick(false, false, by_dispatch, chained) {
        return;
    }
    run_tick(Some(which));
}

unsafe fn run_tick(source: Option<usize>) {
    if IN_TICK.with(|c| c.get()) {
        return;
    }
    let now = GetTickCount64();
    if now.saturating_sub(LAST_TICK_MS.load(Ordering::Relaxed)) < 16 {
        return;
    }
    if TICKING.swap(true, Ordering::Acquire) {
        return;
    }
    LAST_TICK_MS.store(now, Ordering::Relaxed);
    LAST_SCRIPT_TICK_MS.store(now, Ordering::Relaxed);
    IN_TICK.with(|c| c.set(true));
    let _guard = TickGuard;
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Some(which) = source {
            if !TICK_SEEN[which].swap(true, Ordering::Relaxed) {
                log_line(&format!("ticks active via {}", K_TICK_NATIVES[which].name));
            }
        }
        let state = (*ptr::addr_of_mut!(GLOBAL_TICK)).get_or_insert_with(TickState::new);
        state.host.now_ms = now;
        state.host.paused_exported_sig = None;
        state.host.poll_waypoint_cmd(now);
        state.planner.step(&mut state.host);
    }));
}

/// Waypoint commands and paused fastest-route planning on the pause map or when
/// unfocused. Uses direct icon-manager ops when available (no script thread
/// required), falling back to read-only slot-0 export if those bytes differ.
unsafe fn paused_cmd_tick(in_game: bool) {
    if IN_TICK.with(|c| c.get()) {
        return;
    }
    let now = GetTickCount64();
    if now.saturating_sub(LAST_TICK_MS.load(Ordering::Relaxed)) < 16 {
        return;
    }
    if TICKING.swap(true, Ordering::Acquire) {
        return;
    }
    LAST_TICK_MS.store(now, Ordering::Relaxed);
    IN_TICK.with(|c| c.set(true));
    let _guard = TickGuard;
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let state = (*ptr::addr_of_mut!(GLOBAL_TICK)).get_or_insert_with(TickState::new);
        state.host.now_ms = now;
        let cmd_ran = state.host.poll_waypoint_cmd(now);
        if in_game {
            if direct_icon_ops_ok() {
                state.host.paused_exported_sig = None;
                state.planner.step(&mut state.host);
            } else if !cmd_ran {
                state.host.export_paused_slot0(now);
            }
        }
    }));
}

type FrameTickFn = unsafe extern "C" fn();

unsafe extern "C" fn frame_hook() {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let now = GetTickCount64();
        let last_script = LAST_SCRIPT_TICK_MS.load(Ordering::Relaxed);
        if now.saturating_sub(last_script) >= K_PAUSED_TICK_MS {
            paused_cmd_tick(last_script != 0);
            if last_script != 0 && !FRAME_TICK_SEEN.swap(true, Ordering::Relaxed) {
                log_line(if direct_icon_ops_ok() {
                    "ticks active via paused frame (waypoint commands + fastest routing)"
                } else {
                    "ticks active via paused frame (waypoint commands + route export)"
                });
            }
        }
    }));
    let orig = loop {
        let p = FRAME_ORIG.load(Ordering::Acquire);
        if !p.is_null() {
            break p;
        }
        std::hint::spin_loop();
    };
    let f: FrameTickFn = std::mem::transmute(orig);
    f();
}

#[no_mangle]
pub(crate) unsafe extern "C" fn gtavimap_tick_dispatch(frame: *mut Frame, caller: usize, which: usize) {
    let orig = loop {
        let p = TICK_ORIG[which].load(Ordering::Acquire);
        if !p.is_null() {
            break p;
        }
        std::hint::spin_loop();
    };
    tick_from(caller, which);
    let f: HandlerFn = std::mem::transmute(orig);
    f(frame);
}

unsafe extern "system" fn init_thread(_param: *mut c_void) -> u32 {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        init_thread_inner();
    }));
    0
}

unsafe fn init_thread_inner() {
    reset_log();
    let initial_cfg = read_game_fastest_cfg();
    GAME_FASTEST.store(initial_cfg, Ordering::Relaxed);
    log_line(&format!("gtavimap_route starting (in-game route override={initial_cfg}, fastest routing)"));

    let mut base = 0usize;
    for _ in 0..12_000 {
        base = title_base();
        if base != 0 {
            break;
        }
        Sleep(50);
    }
    if base == 0 {
        log_line("GTA VI 1.0.2.1 title image not found; plugin inactive");
        return;
    }
    GAME_BASE.store(base, Ordering::Release);
    record_self_image_range();

    let self_mod = SELF_MODULE.load(Ordering::Acquire) as HMODULE;
    if x3gps_present(self_mod) {
        log_line("x3GPS detected; yielding hooks so x3GPS keeps routing and track glyphs");
        return;
    }
    let mut gpstools = gpstools_present(self_mod);
    GPSTOOLS_PRESENT.store(gpstools, Ordering::Release);

    let mut orig = ptr::null_mut();
    for _ in 0..1200 {
        if x3gps_present(self_mod) {
            log_line("x3GPS detected; yielding hooks so x3GPS keeps routing and track glyphs");
            return;
        }
        orig = detour(
            base + K_START_ROUTE_RVA,
            K_START_ROUTE_STOLEN,
            K_START_ROUTE_HASH,
            start_route_hook as *const () as usize,
        );
        if !orig.is_null() {
            break;
        }
        Sleep(50);
    }
    if orig.is_null() {
        log_line("start_route bytes did not match (unsupported build or already hooked by another GPS mod)");
        return;
    }
    START_ROUTE_ORIG.store(orig, Ordering::Release);

    let hooks: [usize; 3] = [
        gtavimap_tick_hook_0 as *const () as usize,
        gtavimap_tick_hook_1 as *const () as usize,
        gtavimap_tick_hook_2 as *const () as usize,
    ];
    let mut hooked_ticks = 0usize;
    for (i, n) in K_TICK_NATIVES.iter().enumerate() {
        let t_orig = detour(base + n.rva, n.stolen, n.hash, hooks[i]);
        if !t_orig.is_null() {
            TICK_ORIG[i].store(t_orig, Ordering::Release);
            hooked_ticks += 1;
        } else {
            log_line(&format!("{} bytes did not match; skipped", n.name));
        }
    }
    let frame_orig = detour(
        base + K_FRAME_RVA,
        K_FRAME_STOLEN,
        K_FRAME_HASH,
        frame_hook as *const () as usize,
    );
    if !frame_orig.is_null() {
        FRAME_ORIG.store(frame_orig, Ordering::Release);
        hooked_ticks += 1;
    } else {
        log_line("paused frame hook bytes did not match; skipped");
    }
    if !gpstools && gpstools_present(self_mod) {
        gpstools = true;
        GPSTOOLS_PRESENT.store(true, Ordering::Release);
    }
    let graph_ok = if gpstools {
        log_line("GpsTools detected; yielding routing hooks and slot-3 trials (keeping waypoint commands + route export)");
        false
    } else {
        graph::install(base)
    };
    log_line(&format!(
        "gtavimap_route ready (base=0x{base:x}, tick hooks={hooked_ticks}, graph_router={graph_ok})"
    ));
}

#[no_mangle]
pub unsafe extern "system" fn DllMain(self_mod: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        SELF_MODULE.store(self_mod as *mut c_void, Ordering::Release);
        DisableThreadLibraryCalls(self_mod);
        let thread = CreateThread(ptr::null(), 0, Some(init_thread), ptr::null(), 0, ptr::null_mut());
        if !thread.is_null() {
            CloseHandle(thread);
        }
    }
    TRUE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_route_sig_tracks_pin_moves_on_same_road_node() {
        let a = paused_route_sig(43, 392.7, Point { x: -6428.1, y: 3420.6, z: 5.2 });
        let b = paused_route_sig(43, 392.7, Point { x: -6429.7, y: 3416.6, z: 5.2 });
        assert_ne!(a, b, "moving the pin to a nearby point with identical route stats must re-export");
        assert_eq!(
            a,
            paused_route_sig(43, 392.7, Point { x: -6428.1, y: 3420.6, z: 0.0 })
        );
    }
}
