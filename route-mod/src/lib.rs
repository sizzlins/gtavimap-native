//! In-process fastest-route plugin for GTA VI build 1.0.2.1 (LarpCity & VODKA).
//!
//! Routing RVAs, request flags, slot layout and best-side ring search are adapted
//! from Alexr03/x3GPS (MIT License).
//!
//! Behaviour:
//! - Always computes the fastest road route (wrong-way streets allowed + better
//!   side of the road near the pin, planned by travel time) and exports its
//!   polyline to `%TEMP%\gtavimap_route_path.txt` for GTAVIMap Native.
//! - Reads `%TEMP%\gtavimap_route_cfg.txt` ("1" or "0"):
//!   - "1" (default): also applies the fastest route to the in-game GPS (slot 0).
//!   - "0": leaves slot 0 untouched so the game keeps its own routing,
//!     while computing the app's fastest route invisibly in slot 3 (`kShow = 0`,
//!     leaving slot 2 free for RydeMe).

use std::ffi::c_void;
use std::fmt::Write as _;
use std::fs;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{CloseHandle, HMODULE, TRUE};
use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};
use windows_sys::Win32::System::Diagnostics::Debug::{
    FlushInstructionCache, RtlCaptureStackBackTrace,
};
use windows_sys::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE,
    VirtualAlloc, VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::ProcessStatus::{
    EnumProcessModules, GetModuleInformation, MODULEINFO,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows_sys::Win32::System::Threading::{
    AcquireSRWLockExclusive, CreateThread, GetCurrentProcess, GetCurrentProcessId,
    ReleaseSRWLockExclusive, SRWLOCK, SRWLOCK_INIT, Sleep,
};

mod planner;
use planner::{
    Action, BlipRef, FreshJob, HelperId, JobId, Observation, Planner, RouteObservation, Slot,
};

// Build 1.0.2.1 image & hook constants (from Alexr03/x3GPS, MIT).
const K_IMAGE_SIZE: u32 = 0x0B06_D000;
const K_COFF_TIMESTAMP: u32 = 0x6AF7_83D4;
const K_NATIVE_LOCK_RVA: usize = 0x0AAD_44E0;
const K_LOCK_ENTER_RVA: usize = 0x0000_4B40;
const K_LOCK_LEAVE_RVA: usize = 0x04D9_DAB0;

const K_START_ROUTE_RVA: usize = 0x02A7_80B0;
const K_START_ROUTE_STOLEN: usize = 8;
const K_START_ROUTE_HASH: u64 = 0x08a8_aa05_6261_37bb;
const K_START_INNER_RVA: usize = 0x02A7_80E0;

const K_REQUEST_BYTES: usize = 0x58;
const K_SLOT: usize = 0x00;
const K_SHOW: usize = 0x01;
const K_RULES: usize = 0x18;
const K_DESTINATION: usize = 0x48;
const K_ONE_WAY: u32 = 1 << 1;
const K_BY_DISTANCE: u32 = 1 << 2;

const K_DESTINATION_BYTES: usize = 0x18;
const K_BLIP_KIND: u8 = 4;

const K_WAYPOINT_SLOT: i32 = 0;
// Slot 1 is mission/script GPS and slot 2 is used by RydeMe; slot 3 is free
// (verified live on 1.0.2.1; slot 4+ is out-of-bounds).
const K_TRIAL_SLOT: i32 = 3;

const K_HELPER_STYLE: u32 = 0x1857_A152; // "blip_style_objective"
const K_HIDDEN_MODIFIER: u32 = 0xB946_AEF0; // joaat("blip_modifier_hidden")

const K_MAX_EXPORT_POINTS: usize = 1024;

// Native handler RVAs for build 1.0.2.1 (from Alexr03/x3GPS, MIT).
const N_HAS: usize = 0x03C0_D490;
const N_PENDING: usize = 0x03C0_EE30;
const N_LENGTH: usize = 0x03C0_C4B0;
const N_COUNT: usize = 0x03C0_C0F0;
const N_POINT: usize = 0x03C0_C090;
const N_STOP: usize = 0x03C1_7590;
const N_BLIP_COORDS: usize = 0x044B_E560;
const N_SET_BLIP_COORDS: usize = 0x044C_28C0;
const N_ADD_BLIP: usize = 0x044B_BFE0;
const N_REMOVE_BLIP: usize = 0x044C_2080;
const N_BLIP_SCALE: usize = 0x044B_CE30;
const N_BLIP_MODIFIER: usize = 0x044B_C2F0;
const N_WAYPOINT_ACTIVE: usize = 0x044C_0DE0;
const N_SET_WAYPOINT: usize = 0x044C_3730; // HUD::_SET_NEW_WAYPOINT_AT_COORD
const N_CLEAR_GPS_WAYPOINT: usize = 0x044B_C820; // MAP::CLEAR_GPS_PLAYER_WAYPOINT
const N_CLEAR_ACTIVE_WAYPOINTS: usize = 0x044F_CF20; // MAP::_CLEAR_ACTIVE_WAYPOINTS

struct TickNative {
    name: &'static str,
    rva: usize,
    stolen: usize,
    hash: u64,
}

const K_TICK_NATIVES: [TickNative; 3] = [
    // PLAYER::PLAYER_PED_ID is deliberately absent: other mods (PandaMart, Leonida
    // Exchange's VISE adapter) detour it too, and two detours on it recurse or block.
    TickNative { name: "MISC::GET_GAME_TIMER", rva: 0x03E8_5810, stolen: 5, hash: 0xfd28_db75_7896_511c },
    TickNative { name: "MISC::GET_FRAME_TIME", rva: 0x03E8_5740, stolen: 5, hash: 0xfd28_db75_7896_511c },
    TickNative { name: "MOBILE::_CAN_PED_ENTER_MOBILE_PHONE_STATE", rva: 0x04C1_2590, stolen: 6, hash: 0x8f00_ff00_e3b4_d353 },
];

// The script VM's one call site for every native handler (vzeroupper; call r15).
// Mods such as PandaMart v7 detour it, so script calls then reach handlers from
// the mod's stub (outside the title image) instead of straight from the VM.
const K_DISPATCH_RVA: usize = 0x03DE_750B;
const K_DISPATCH_BYTES: [u8; 6] = [0xC5, 0xF8, 0x77, 0x41, 0xFF, 0xD7];

// Title function that runs on the main thread every frame, paused or not
// (x3Vice's pause_safe_tick); drives the waypoint-command poll while paused
// or while no script tick is accepted, without hooking more natives.
const K_FRAME_RVA: usize = 0x00B0_C990;
const K_FRAME_STOLEN: usize = 6;
const K_FRAME_HASH: u64 = 0x8f01_0f00_e3b4_ee83;
const K_PAUSED_TICK_MS: u64 = 500;

type StartRouteFn = unsafe extern "C" fn(*mut c_void, *mut u8);
type HandlerFn = unsafe extern "C" fn(*mut Frame);

#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Point {
    x: f32,
    y: f32,
    z: f32,
}

#[derive(Clone, Copy)]
struct Seen {
    request: [u8; K_REQUEST_BYTES],
    destination: [u8; K_DESTINATION_BYTES],
    manager: *mut c_void,
    waypoint: i32,
    fresh: bool,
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
    answered_for: i32,
    helper: i32,
}

impl SharedState {
    const fn new() -> Self {
        Self {
            seen: Seen::zeroed(),
            rules_for: 0,
            game_rules: 0,
            answered_for: 0,
            helper: 0,
        }
    }
}

struct SyncSrwLock(std::cell::UnsafeCell<SRWLOCK>);
unsafe impl Sync for SyncSrwLock {}

static SEEN_LOCK: SyncSrwLock = SyncSrwLock(std::cell::UnsafeCell::new(SRWLOCK_INIT));
static mut SHARED: SharedState = SharedState::new();

static GAME_BASE: AtomicUsize = AtomicUsize::new(0);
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
static SELF_BASE: AtomicUsize = AtomicUsize::new(0);
static SELF_SIZE: AtomicUsize = AtomicUsize::new(0);
static GAME_FASTEST: AtomicBool = AtomicBool::new(true);
static TRIAL_SLOT_PREEMPTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static IN_TICK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn with_shared<R>(f: impl FnOnce(&mut SharedState) -> R) -> R {
    unsafe {
        AcquireSRWLockExclusive(SEEN_LOCK.0.get());
        let res = f(&mut *ptr::addr_of_mut!(SHARED));
        ReleaseSRWLockExclusive(SEEN_LOCK.0.get());
        res
    }
}

fn temp_file(name: &str) -> PathBuf {
    std::env::temp_dir().join(name)
}

fn log_line(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(temp_file("gtavimap_route.log"))
    {
        let _ = writeln!(f, "{msg}");
    }
}

fn reset_log() {
    let _ = fs::write(temp_file("gtavimap_route.log"), "");
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum WaypointCmd {
    Set(u64, f32, f32, f32),
    Clear(u64),
}

fn parse_waypoint_cmd(text: &str) -> Option<WaypointCmd> {
    let mut parts = text.split_whitespace();
    let seq: u64 = parts.next()?.parse().ok()?;
    match parts.next()? {
        "set" => {
            let x: f32 = parts.next()?.parse().ok()?;
            let y: f32 = parts.next()?.parse().ok()?;
            // Optional height from GTAVIMap (player z); older apps send none -> 0.
            let z = parts.next().and_then(|s| s.parse::<f32>().ok()).filter(|z| z.is_finite()).unwrap_or(0.0);
            if x.is_finite() && y.is_finite() {
                Some(WaypointCmd::Set(seq, x, y, z))
            } else {
                None
            }
        }
        "clear" => Some(WaypointCmd::Clear(seq)),
        _ => None,
    }
}

fn read_waypoint_cmd() -> Option<WaypointCmd> {
    let text = fs::read_to_string(temp_file("gtavimap_waypoint_cmd.txt")).ok()?;
    parse_waypoint_cmd(&text)
}

fn parse_cfg_bool(text: &str) -> bool {
    matches!(text.trim(), "1" | "true" | "on" | "yes")
}

fn parse_cfg_enabled(text: &str) -> bool {
    text.lines().next().map(parse_cfg_bool).unwrap_or(true)
}

fn read_game_fastest_cfg() -> bool {
    fs::read_to_string(temp_file("gtavimap_route_cfg.txt"))
        .map(|s| parse_cfg_enabled(&s))
        .unwrap_or(true)
}

fn atomic_write_text(dest: &std::path::Path, content: &str) {
    let tmp = dest.with_extension("tmp");
    if fs::write(&tmp, content).is_err() {
        return;
    }
    let mut tmp_w: Vec<u16> = tmp.as_os_str().to_string_lossy().encode_utf16().collect();
    tmp_w.push(0);
    let mut dst_w: Vec<u16> = dest.as_os_str().to_string_lossy().encode_utf16().collect();
    dst_w.push(0);
    unsafe {
        if MoveFileExW(tmp_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) == 0 {
            let _ = fs::remove_file(&tmp);
        }
    }
}

fn format_route_into(
    out: &mut String,
    pid: u32,
    pin: Point,
    length_m: f32,
    game_fastest: bool,
    points: &[(f32, f32)],
) {
    out.clear();
    let need = 64 + points.len() * 18;
    if out.capacity() < need {
        out.reserve(need - out.capacity());
    }
    let _ = writeln!(
        out,
        "v1 {} {:.2} {:.2} {:.1} {}",
        pid,
        pin.x,
        pin.y,
        length_m,
        u8::from(game_fastest)
    );
    for &(x, y) in points {
        let _ = writeln!(out, "{x:.2} {y:.2}");
    }
}

fn export_route_buf(out: &mut String, pin: Point, length_m: f32, game_fastest: bool, points: &[(f32, f32)]) {
    if points.len() < 2 {
        return;
    }
    let pid = unsafe { GetCurrentProcessId() };
    format_route_into(out, pid, pin, length_m, game_fastest, points);
    atomic_write_text(&temp_file("gtavimap_route_path.txt"), out);
}

fn export_cleared() {
    let pid = unsafe { GetCurrentProcessId() };
    let text = format!("v1 {pid} none\n");
    atomic_write_text(&temp_file("gtavimap_route_path.txt"), &text);
}

/// Correct-side routing: keep/force one-way streets and plan by the game's travel-time cost.
fn apply_legal_rules(rules: u32) -> u32 {
    (rules | K_ONE_WAY) & !K_BY_DISTANCE
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn sample_step(count: usize, max_points: usize) -> usize {
    if count <= max_points || max_points == 0 {
        1
    } else {
        (count / max_points).max(1)
    }
}

fn supported_pe_header(buf: &[u8]) -> bool {
    if buf.len() < 0x100 || &buf[0..2] != b"MZ" {
        return false;
    }
    let e_lfanew = u32::from_le_bytes(buf[0x3C..0x40].try_into().unwrap()) as usize;
    if e_lfanew < 0x40 || e_lfanew + 0x54 > buf.len() || &buf[e_lfanew..e_lfanew + 4] != b"PE\0\0" {
        return false;
    }
    let machine = u16::from_le_bytes(buf[e_lfanew + 4..e_lfanew + 6].try_into().unwrap());
    let coff_ts = u32::from_le_bytes(buf[e_lfanew + 8..e_lfanew + 12].try_into().unwrap());
    let opt_magic = u16::from_le_bytes(buf[e_lfanew + 24..e_lfanew + 26].try_into().unwrap());
    let size_of_image = u32::from_le_bytes(buf[e_lfanew + 0x50..e_lfanew + 0x54].try_into().unwrap());
    machine == 0x8664
        && opt_magic == 0x020B
        && coff_ts == K_COFF_TIMESTAMP
        && size_of_image == K_IMAGE_SIZE
}

unsafe fn title_base() -> usize {
    let mut modules = [ptr::null_mut(); 1024];
    let mut bytes = 0u32;
    let proc_handle = GetCurrentProcess();
    if EnumProcessModules(
        proc_handle,
        modules.as_mut_ptr(),
        std::mem::size_of_val(&modules) as u32,
        &mut bytes,
    ) == 0
    {
        return 0;
    }
    let count = ((bytes as usize) / std::mem::size_of::<HMODULE>()).min(modules.len());
    for &m in &modules[..count] {
        let mut info: MODULEINFO = std::mem::zeroed();
        if GetModuleInformation(
            proc_handle,
            m,
            &mut info,
            std::mem::size_of::<MODULEINFO>() as u32,
        ) != 0
            && info.SizeOfImage == K_IMAGE_SIZE
            && !info.lpBaseOfDll.is_null()
            && supported_pe_header(std::slice::from_raw_parts(info.lpBaseOfDll as *const u8, 0x1000))
        {
            return info.lpBaseOfDll as usize;
        }
    }
    0
}

unsafe fn alloc_near(target: usize, size: usize) -> *mut u8 {
    let low = target.saturating_sub(0x7000_0000).max(0x1_0000);
    let high = target.saturating_add(0x7000_0000);
    let mut a = low;
    while a < high {
        let mut region: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
        if VirtualQuery(
            a as *const c_void,
            &mut region,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        ) == 0
        {
            break;
        }
        let begin = region.BaseAddress as usize;
        let start = (begin + 0xFFFF) & !0xFFFFusize;
        if region.State == MEM_FREE && start >= low && start.saturating_add(size) <= begin + region.RegionSize {
            let p = VirtualAlloc(
                start as *const c_void,
                size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_EXECUTE_READWRITE,
            );
            if !p.is_null() {
                return p as *mut u8;
            }
        }
        let next = begin.saturating_add(region.RegionSize);
        if next <= a {
            break;
        }
        a = next;
    }
    ptr::null_mut()
}

// shortcut: code bytes are written while other threads run, matching x3GPS's startup detour;
// suspend threads around VirtualProtect if a startup race is ever observed.
unsafe fn write_code(target: *mut u8, patch: &[u8]) -> bool {
    let mut old = 0u32;
    if VirtualProtect(target as *const c_void, patch.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
        return false;
    }
    ptr::copy_nonoverlapping(patch.as_ptr(), target, patch.len());
    VirtualProtect(target as *const c_void, patch.len(), old, &mut old);
    FlushInstructionCache(GetCurrentProcess(), target as *const c_void, patch.len());
    true
}

fn write_far_jump(dst: &mut [u8], to: usize) {
    dst[0..6].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
    dst[6..14].copy_from_slice(&(to as u64).to_le_bytes());
}

unsafe fn detour(target: usize, stolen: usize, expected_hash: u64, hook: usize) -> *mut c_void {
    if !(5..=16).contains(&stolen) {
        return ptr::null_mut();
    }
    let at = target as *mut u8;
    let orig_bytes = std::slice::from_raw_parts(at, stolen);
    if fnv1a_64(orig_bytes) != expected_hash {
        return ptr::null_mut();
    }
    let near = alloc_near(target, 64);
    if near.is_null() {
        return ptr::null_mut();
    }
    let near_slice = std::slice::from_raw_parts_mut(near, 64);
    write_far_jump(&mut near_slice[0..14], hook);
    let original_off = 14;
    near_slice[original_off..original_off + stolen].copy_from_slice(orig_bytes);
    write_far_jump(
        &mut near_slice[original_off + stolen..original_off + stolen + 14],
        target + stolen,
    );

    let mut patch = [0x90u8; 16];
    patch[0] = 0xE9;
    let rel = (near as isize - (target as isize + 5)) as i32;
    patch[1..5].copy_from_slice(&rel.to_le_bytes());
    if write_code(at, &patch[..stolen]) {
        near.add(original_off) as *mut c_void
    } else {
        ptr::null_mut()
    }
}

unsafe extern "C" fn start_route_hook(manager: *mut c_void, request: *mut u8) {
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
    if !destination.is_null() && *request.add(K_SLOT) == K_WAYPOINT_SLOT as u8 && *destination.add(8) == K_BLIP_KIND {
        let mut blip_bytes = [0u8; 4];
        ptr::copy_nonoverlapping(destination.add(0x10), blip_bytes.as_mut_ptr(), 4);
        let blip = i32::from_le_bytes(blip_bytes);

        with_shared(|sh| {
            let mut rules_bytes = [0u8; 4];
            if blip != sh.rules_for && blip != sh.helper {
                sh.rules_for = blip;
                ptr::copy_nonoverlapping(request.add(K_RULES), rules_bytes.as_mut_ptr(), 4);
                sh.game_rules = u32::from_le_bytes(rules_bytes);
            } else {
                ptr::copy_nonoverlapping(sh.game_rules.to_le_bytes().as_ptr(), request.add(K_RULES), 4);
            }

            if blip == sh.answered_for {
                if game_fastest && sh.helper != 0 {
                    ptr::copy_nonoverlapping(sh.helper.to_le_bytes().as_ptr(), destination.add(0x10), 4);
                }
            } else if blip != sh.helper {
                ptr::copy_nonoverlapping(request, sh.seen.request.as_mut_ptr(), K_REQUEST_BYTES);
                ptr::copy_nonoverlapping(destination, sh.seen.destination.as_mut_ptr(), K_DESTINATION_BYTES);
                sh.seen.manager = manager;
                sh.seen.waypoint = blip;
                sh.seen.fresh = true;
            }
        });
    }
    if !request.is_null() && *request.add(K_SLOT) == K_WAYPOINT_SLOT as u8 && game_fastest {
        let mut rules_bytes = [0u8; 4];
        ptr::copy_nonoverlapping(request.add(K_RULES), rules_bytes.as_mut_ptr(), 4);
        let rules = apply_legal_rules(u32::from_le_bytes(rules_bytes));
        ptr::copy_nonoverlapping(rules.to_le_bytes().as_ptr(), request.add(K_RULES), 4);
    }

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

#[repr(C)]
struct Frame {
    args: *mut u64,
    returns: *mut u64,
    count: i32,
    reserved: i32,
}

#[repr(C, align(32))]
struct AlignedCells([u64; 16]);

#[repr(C, align(16))]
struct AlignedVec4([f32; 4]);

struct Call {
    args: AlignedCells,
    returns: AlignedCells,
    count: i32,
}

impl Call {
    fn new() -> Self {
        Self {
            args: AlignedCells([0; 16]),
            returns: AlignedCells([0; 16]),
            count: 0,
        }
    }

    fn push_u64(&mut self, v: u64) {
        self.args.0[self.count as usize] = v;
        self.count += 1;
    }

    fn push_i32(&mut self, v: i32) {
        self.push_u64(v as u32 as u64);
    }

    fn push_u32(&mut self, v: u32) {
        self.push_u64(u64::from(v));
    }

    fn push_f32(&mut self, v: f32) {
        self.push_u64(u64::from(v.to_bits()));
    }

    fn push_point(&mut self, p: Point) {
        let xy = u64::from(p.x.to_bits()) | (u64::from(p.y.to_bits()) << 32);
        self.push_u64(xy);
        self.push_u64(u64::from(p.z.to_bits()));
    }

    // shortcut: no SEH __try guard around native calls (Rust lacks native SEH syntax);
    // build mismatch is blocked by K_IMAGE_SIZE + COFF timestamp + FNV-1a hashes; add a VEH shim if a 1.0.2.1 native ever faults.
    unsafe fn run(&mut self, native_rva: usize) -> bool {
        let base = GAME_BASE.load(Ordering::Acquire);
        if base == 0 {
            return false;
        }
        let mut frame = Frame {
            args: self.args.0.as_mut_ptr(),
            returns: self.returns.0.as_mut_ptr(),
            count: self.count,
            reserved: 0,
        };
        let handler: HandlerFn = std::mem::transmute(base + native_rva);
        handler(&mut frame);
        true
    }
}

unsafe fn slot_flag(native_rva: usize, slot: i32) -> bool {
    let mut c = Call::new();
    c.push_i32(slot);
    c.run(native_rva) && (c.returns.0[0] & 0xFF) != 0
}

unsafe fn route_ready(slot: i32) -> bool {
    slot_flag(N_HAS, slot) && !slot_flag(N_PENDING, slot)
}

unsafe fn slot_busy(slot: i32) -> bool {
    slot_flag(N_HAS, slot) || slot_flag(N_PENDING, slot)
}

unsafe fn route_length(slot: i32) -> f32 {
    let mut c = Call::new();
    c.push_i32(slot);
    if c.run(N_LENGTH) {
        f32::from_bits(c.returns.0[0] as u32)
    } else {
        0.0
    }
}

unsafe fn route_point_count(slot: i32) -> i32 {
    let mut c = Call::new();
    c.push_i32(slot);
    if c.run(N_COUNT) {
        c.returns.0[0] as i32
    } else {
        0
    }
}

unsafe fn route_point_at(slot: i32, idx: i32) -> Option<Point> {
    let mut index = idx;
    let mut at = AlignedVec4([0.0; 4]);
    let mut c = Call::new();
    c.push_i32(slot);
    c.push_u64(&mut index as *mut i32 as u64);
    c.push_u64(at.0.as_mut_ptr() as u64);
    if c.run(N_POINT) && (c.returns.0[0] & 0xFF) != 0 {
        Some(Point { x: at.0[0], y: at.0[1], z: at.0[2] })
    } else {
        None
    }
}

unsafe fn route_end(slot: i32) -> Option<Point> {
    let count = route_point_count(slot);
    if count < 1 {
        return None;
    }
    route_point_at(slot, count - 1)
}

unsafe fn read_route_points_into(slot: i32, out: &mut Vec<(f32, f32)>) {
    out.clear();
    let count = route_point_count(slot);
    if count < 2 {
        return;
    }
    let count_u = count as usize;
    let step = sample_step(count_u, K_MAX_EXPORT_POINTS);
    let mut i = 0usize;
    let mut last_pushed = usize::MAX;
    while i < count_u {
        if let Some(p) = route_point_at(slot, i as i32) {
            if p.x.is_finite() && p.y.is_finite() {
                out.push((p.x, p.y));
                last_pushed = i;
            }
        }
        i += step;
    }
    if last_pushed != count_u - 1 {
        if let Some(p) = route_point_at(slot, count - 1) {
            if p.x.is_finite() && p.y.is_finite() {
                out.push((p.x, p.y));
            }
        }
    }
}

unsafe fn stop_route(slot: i32) {
    let mut c = Call::new();
    c.push_i32(slot);
    c.run(N_STOP);
}

unsafe fn blip_coords(blip: i32) -> Option<Point> {
    let mut c = Call::new();
    c.push_i32(blip);
    if !c.run(N_BLIP_COORDS) {
        return None;
    }
    let x = f32::from_bits(c.returns.0[0] as u32);
    let y = f32::from_bits((c.returns.0[0] >> 32) as u32);
    let z = f32::from_bits(c.returns.0[1] as u32);
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Some(Point { x, y, z })
    } else {
        None
    }
}

unsafe fn move_blip(blip: i32, to: Point) {
    let mut c = Call::new();
    c.push_i32(blip);
    c.push_point(to);
    c.run(N_SET_BLIP_COORDS);
}

unsafe fn waypoint_active() -> bool {
    let mut c = Call::new();
    c.run(N_WAYPOINT_ACTIVE) && (c.returns.0[0] & 0xFF) != 0
}

unsafe fn set_in_game_waypoint(x: f32, y: f32, z: f32) {
    let mut c = Call::new();
    c.push_f32(x);
    c.push_f32(y);
    c.push_f32(z);
    c.push_i32(0);
    c.run(N_SET_WAYPOINT);
}

unsafe fn clear_in_game_waypoint() {
    let mut c1 = Call::new();
    c1.run(N_CLEAR_GPS_WAYPOINT);
    let mut c2 = Call::new();
    c2.run(N_CLEAR_ACTIVE_WAYPOINTS);
}

unsafe fn create_hidden_helper(at: Point) -> i32 {
    let mut add = Call::new();
    add.push_u32(K_HELPER_STYLE);
    add.push_point(at);
    let helper = if add.run(N_ADD_BLIP) { add.returns.0[0] as i32 } else { 0 };
    if helper == 0 {
        return 0;
    }
    let mut hide = Call::new();
    hide.push_i32(helper);
    hide.push_u32(K_HIDDEN_MODIFIER);
    hide.run(N_BLIP_MODIFIER);
    let mut shrink = Call::new();
    shrink.push_i32(helper);
    shrink.push_f32(0.0);
    shrink.run(N_BLIP_SCALE);
    helper
}

unsafe fn ask(from: &Seen, slot: i32, to: i32, fastest: bool) {
    let mut request = from.request;
    let mut destination = from.destination;
    destination[0x10..0x14].copy_from_slice(&to.to_le_bytes());
    request[K_SLOT] = slot as u8;
    if fastest {
        let rules = apply_legal_rules(
            u32::from_le_bytes(request[K_RULES..K_RULES + 4].try_into().unwrap()),
        );
        request[K_RULES..K_RULES + 4].copy_from_slice(&rules.to_le_bytes());
    }
    if slot != K_WAYPOINT_SLOT {
        request[K_SHOW] = 0;
        request[K_SHOW + 1] = 0;
    }
    let dest_ptr = destination.as_ptr() as usize;
    request[K_DESTINATION..K_DESTINATION + 8].copy_from_slice(&dest_ptr.to_le_bytes());

    let base = GAME_BASE.load(Ordering::Acquire);
    let lock = (base + K_NATIVE_LOCK_RVA) as *mut c_void;
    let enter: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(base + K_LOCK_ENTER_RVA);
    let inner: StartRouteFn = std::mem::transmute(base + K_START_INNER_RVA);
    let leave: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(base + K_LOCK_LEAVE_RVA);
    enter(lock);
    inner(from.manager, request.as_mut_ptr());
    leave(lock);
}

struct RouteCache {
    key: Option<(i32, u32, u32, u32, u32)>,
    points: Vec<(f32, f32)>,
}

impl RouteCache {
    fn new() -> Self {
        Self {
            key: None,
            points: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.key = None;
        self.points.clear();
    }
}

struct TickAdapter {
    planner: Planner,
    job: Option<(JobId, Seen)>,
    next_job_id: u64,
    helper: Option<(HelperId, i32)>,
    scratch_out: String,
    wp_cmd_read_ms: u64,
    last_wp_cmd_seq: u64,
    wp_cmd_seeded: bool,
    cfg_read_ms: Option<u64>,
    slot0_cache: RouteCache,
    trial_cache: RouteCache,
}

fn slot_runtime(slot: Slot) -> i32 {
    match slot {
        Slot::Waypoint => K_WAYPOINT_SLOT,
        Slot::Trial => K_TRIAL_SLOT,
    }
}

impl TickAdapter {
    fn new() -> Self {
        Self {
            planner: Planner::new(),
            job: None,
            next_job_id: 0,
            helper: None,
            scratch_out: String::new(),
            wp_cmd_read_ms: 0,
            last_wp_cmd_seq: 0,
            wp_cmd_seeded: false,
            cfg_read_ms: None,
            slot0_cache: RouteCache::new(),
            trial_cache: RouteCache::new(),
        }
    }

    unsafe fn poll_waypoint_cmd(&mut self, now: u64) {
        if self.wp_cmd_seeded && now.saturating_sub(self.wp_cmd_read_ms) < 100 {
            return;
        }
        self.wp_cmd_read_ms = now;
        let Some(cmd) = read_waypoint_cmd() else {
            self.wp_cmd_seeded = true;
            return;
        };
        let seq = match cmd {
            WaypointCmd::Set(s, ..) | WaypointCmd::Clear(s) => s,
        };
        // Ignore stale commands left in %TEMP% from an earlier session before this game started.
        if !self.wp_cmd_seeded {
            self.wp_cmd_seeded = true;
            self.last_wp_cmd_seq = seq;
            return;
        }
        if seq == self.last_wp_cmd_seq {
            return;
        }
        self.last_wp_cmd_seq = seq;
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
    }

    unsafe fn observe_route(slot: i32, cache: &mut RouteCache) -> RouteObservation {
        if !route_ready(slot) {
            cache.clear();
            return RouteObservation::default();
        }
        let count = route_point_count(slot);
        let length = route_length(slot);
        let end = route_end(slot);
        let key = (
            count,
            length.to_bits(),
            end.map_or(0, |p| p.x.to_bits()),
            end.map_or(0, |p| p.y.to_bits()),
            end.map_or(0, |p| p.z.to_bits()),
        );
        if cache.key != Some(key) {
            read_route_points_into(slot, &mut cache.points);
            cache.key = Some(key);
        }
        RouteObservation {
            ready: true,
            length,
            count,
            end,
            points: cache.points.clone(),
        }
    }

    unsafe fn execute(&mut self, actions: Vec<Action>) {
        for action in actions {
            match action {
                Action::Log(msg) => log_line(&msg),
                Action::Ask { job, slot, target, fastest } => {
                    let Some((current_job, seen)) = self.job else {
                        continue;
                    };
                    if current_job != job {
                        continue;
                    }
                    let to = match target {
                        BlipRef::Job => seen.waypoint,
                        BlipRef::Helper(id) => match self.helper {
                            Some((helper_id, blip)) if helper_id == id => blip,
                            _ => continue,
                        },
                    };
                    ask(&seen, slot_runtime(slot), to, fastest);
                    match slot {
                        Slot::Waypoint => self.slot0_cache.clear(),
                        Slot::Trial => self.trial_cache.clear(),
                    }
                }
                Action::StopRoute { slot } => {
                    stop_route(slot_runtime(slot));
                    if matches!(slot, Slot::Trial) {
                        self.trial_cache.clear();
                    }
                }
                Action::ClearPreempted => TRIAL_SLOT_PREEMPTED.store(false, Ordering::Release),
                Action::SetAnswered { job } => {
                    if let Some((current_job, seen)) = self.job {
                        if current_job == job {
                            with_shared(|sh| sh.answered_for = seen.waypoint);
                        }
                    }
                }
                Action::CreateHelper { id, at } => {
                    let helper = create_hidden_helper(at);
                    if helper != 0 {
                        with_shared(|sh| sh.helper = helper);
                        self.helper = Some((id, helper));
                    }
                }
                Action::DropHelper => {
                    let mut blip = with_shared(|sh| {
                        let b = sh.helper;
                        sh.helper = 0;
                        sh.answered_for = 0;
                        b
                    });
                    self.helper = None;
                    if blip != 0 {
                        let mut c = Call::new();
                        c.push_u64(&mut blip as *mut i32 as u64);
                        c.run(N_REMOVE_BLIP);
                    }
                }
                Action::MoveHelper { id, to } => {
                    if let Some((helper_id, blip)) = self.helper {
                        if helper_id == id {
                            move_blip(blip, to);
                        }
                    }
                }
                Action::ExportRoute { pin, length_m, game_fastest, points } => {
                    export_route_buf(&mut self.scratch_out, pin, length_m, game_fastest, &points);
                }
                Action::ClearExport => export_cleared(),
            }
        }
    }

    unsafe fn tick(&mut self) {
        let now = GetTickCount64();
        self.poll_waypoint_cmd(now);
        let cfg = if self.cfg_read_ms.map_or(true, |t| now.saturating_sub(t) >= 300) {
            self.cfg_read_ms = Some(now);
            let want = read_game_fastest_cfg();
            GAME_FASTEST.store(want, Ordering::Relaxed);
            Some(want)
        } else {
            None
        };

        let fresh_seen = with_shared(|sh| {
            if sh.seen.fresh {
                sh.seen.fresh = false;
                Some(sh.seen)
            } else {
                None
            }
        });
        let fresh_job = if let Some(seen) = fresh_seen {
            self.next_job_id += 1;
            let id = self.next_job_id;
            self.job = Some((id, seen));
            Some(FreshJob {
                id,
                log_tag: format!("{:x}", seen.waypoint),
            })
        } else {
            None
        };
        let job_pin = match self.job {
            Some((_, seen)) => blip_coords(seen.waypoint),
            None => None,
        };
        let waypoint_active_now = if self.job.is_some() {
            waypoint_active()
        } else {
            false
        };
        let slot0 = Self::observe_route(K_WAYPOINT_SLOT, &mut self.slot0_cache);
        let trial = Self::observe_route(K_TRIAL_SLOT, &mut self.trial_cache);
        let obs = Observation {
            now_ms: now,
            cfg,
            fresh_job,
            job_pin,
            waypoint_active: waypoint_active_now,
            slot0,
            trial,
            trial_busy: slot_busy(K_TRIAL_SLOT),
            trial_preempted: TRIAL_SLOT_PREEMPTED.load(Ordering::Acquire),
            helper_present: with_shared(|sh| sh.helper != 0),
        };
        let actions = self.planner.step(obs);
        self.execute(actions);
    }
}

// Single-owner tick state protected by the `TICKING` atomic gate above.
static mut GLOBAL_TICK: Option<TickAdapter> = None;

unsafe fn in_title(base: usize, at: usize) -> bool {
    base != 0 && at.wrapping_sub(base) < K_IMAGE_SIZE as usize
}

fn in_self(at: usize) -> bool {
    let base = SELF_BASE.load(Ordering::Relaxed);
    let size = SELF_SIZE.load(Ordering::Relaxed);
    base != 0 && at.wrapping_sub(base) < size
}

/// True when the script VM's one native call site no longer holds the title's own
/// instructions (another mod detours it there, as PandaMart v7 does).
unsafe fn dispatch_hooked(base: usize) -> bool {
    if base == 0 {
        return false;
    }
    let mut bytes = [0u8; K_DISPATCH_BYTES.len()];
    ptr::copy_nonoverlapping(
        (base + K_DISPATCH_RVA) as *const u8,
        bytes.as_mut_ptr(),
        bytes.len(),
    );
    bytes != K_DISPATCH_BYTES
}

/// True when a native call that did not return straight into the title came
/// through another mod's hook on the same native: a title frame sits a few
/// frames up the stack, past at most three frames of other modules.
unsafe fn through_a_hook(base: usize) -> bool {
    const FRAMES: usize = 12;
    const MAX_OTHER: usize = 3;
    let mut frames = [ptr::null_mut::<c_void>(); FRAMES];
    let got =
        RtlCaptureStackBackTrace(0, FRAMES as u32, frames.as_mut_ptr(), ptr::null_mut()) as usize;
    let mut others = 0usize;
    for &f in &frames[..got.min(FRAMES)] {
        let at = f as usize;
        if at == 0 || in_self(at) {
            continue;
        }
        if in_title(base, at) {
            return true;
        }
        others += 1;
        if others == MAX_OTHER {
            return false;
        }
    }
    false
}

/// A call of a tick native from the title's own code is a script tick. A call
/// from outside still is one when the script VM's dispatch site or a tick native
/// is detoured by another mod; a mod's own calls from its scripts or thread are not.
fn caller_starts_tick(
    from_title: bool,
    from_self: bool,
    dispatched_by_mod: bool,
    chained_hook: bool,
) -> bool {
    from_title || from_self || dispatched_by_mod || chained_hook
}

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
    if let Some(which) = source {
        if !TICK_SEEN[which].swap(true, Ordering::Relaxed) {
            log_line(&format!("ticks active via {}", K_TICK_NATIVES[which].name));
        }
    }
    let state = (*ptr::addr_of_mut!(GLOBAL_TICK)).get_or_insert_with(TickAdapter::new);
    state.tick();
    IN_TICK.with(|c| c.set(false));
    TICKING.store(false, Ordering::Release);
}

/// Waypoint commands must still reach the game on the pause map and when no
/// script tick is accepted. This runs only the command poll (no route trial
/// work), from the title function that runs every frame, paused or not.
unsafe fn paused_cmd_tick() {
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
    let state = (*ptr::addr_of_mut!(GLOBAL_TICK)).get_or_insert_with(TickAdapter::new);
    state.poll_waypoint_cmd(now);
    IN_TICK.with(|c| c.set(false));
    TICKING.store(false, Ordering::Release);
}

type FrameTickFn = unsafe extern "C" fn();

unsafe extern "C" fn frame_hook() {
    let now = GetTickCount64();
    let last_script = LAST_SCRIPT_TICK_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last_script) >= K_PAUSED_TICK_MS {
        paused_cmd_tick();
        if last_script != 0 && !FRAME_TICK_SEEN.swap(true, Ordering::Relaxed) {
            log_line("ticks active via paused frame (waypoint commands only)");
        }
    }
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

/// Range of our own module, so the stack walk can skip our frames while looking
/// for the title frame behind another mod's hook.
unsafe fn self_image_range() -> Option<(usize, usize)> {
    let mut modules = [ptr::null_mut(); 1024];
    let mut bytes = 0u32;
    let proc_handle = GetCurrentProcess();
    if EnumProcessModules(
        proc_handle,
        modules.as_mut_ptr(),
        std::mem::size_of_val(&modules) as u32,
        &mut bytes,
    ) == 0
    {
        return None;
    }
    let count = ((bytes as usize) / std::mem::size_of::<HMODULE>()).min(modules.len());
    let me = self_image_range as *const () as usize;
    for &m in &modules[..count] {
        let mut info: MODULEINFO = std::mem::zeroed();
        if GetModuleInformation(
            proc_handle,
            m,
            &mut info,
            std::mem::size_of::<MODULEINFO>() as u32,
        ) != 0
            && !info.lpBaseOfDll.is_null()
        {
            let start = info.lpBaseOfDll as usize;
            let size = info.SizeOfImage as usize;
            if me.wrapping_sub(start) < size {
                return Some((start, size));
            }
        }
    }
    None
}

#[no_mangle]
unsafe extern "C" fn gtavimap_tick_dispatch(frame: *mut Frame, caller: usize, which: usize) {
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
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".global gtavimap_tick_hook_0",
    "gtavimap_tick_hook_0:",
    "mov rdx, [rsp]",
    "xor r8d, r8d",
    "jmp {dispatch}",
    ".global gtavimap_tick_hook_1",
    "gtavimap_tick_hook_1:",
    "mov rdx, [rsp]",
    "mov r8d, 1",
    "jmp {dispatch}",
    ".global gtavimap_tick_hook_2",
    "gtavimap_tick_hook_2:",
    "mov rdx, [rsp]",
    "mov r8d, 2",
    "jmp {dispatch}",
    dispatch = sym gtavimap_tick_dispatch,
);

extern "C" {
    fn gtavimap_tick_hook_0(frame: *mut Frame);
    fn gtavimap_tick_hook_1(frame: *mut Frame);
    fn gtavimap_tick_hook_2(frame: *mut Frame);
}

unsafe extern "system" fn init_thread(_param: *mut c_void) -> u32 {
    reset_log();
    let initial_cfg = read_game_fastest_cfg();
    GAME_FASTEST.store(initial_cfg, Ordering::Relaxed);
    log_line(&format!("gtavimap_route starting (in-game route override={initial_cfg}, legal routing)"));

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
        return 0;
    }
    GAME_BASE.store(base, Ordering::Release);
    if let Some((self_base, self_size)) = self_image_range() {
        SELF_BASE.store(self_base, Ordering::Relaxed);
        SELF_SIZE.store(self_size, Ordering::Relaxed);
    }

    let mut orig = ptr::null_mut();
    for _ in 0..1200 {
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
        return 0;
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
    log_line(&format!(
        "gtavimap_route ready (base=0x{base:x}, tick hooks={hooked_ticks})"
    ));
    0
}

#[no_mangle]
pub unsafe extern "system" fn DllMain(self_mod: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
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
    fn pe_header_guard_requires_1_0_2_1_identity() {
        let mut header = vec![0u8; 0x200];
        header[0..2].copy_from_slice(b"MZ");
        header[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        header[0x80..0x84].copy_from_slice(b"PE\0\0");
        header[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes());
        header[0x88..0x8C].copy_from_slice(&K_COFF_TIMESTAMP.to_le_bytes());
        header[0x80 + 24..0x80 + 26].copy_from_slice(&0x020Bu16.to_le_bytes());
        header[0x80 + 0x50..0x80 + 0x54].copy_from_slice(&K_IMAGE_SIZE.to_le_bytes());
        assert!(supported_pe_header(&header));
        let mut wrong_ts = header.clone();
        wrong_ts[0x88] ^= 1;
        assert!(!supported_pe_header(&wrong_ts));
        let mut wrong_size = header.clone();
        wrong_size[0x80 + 0x50] ^= 1;
        assert!(!supported_pe_header(&wrong_size));
        assert!(!supported_pe_header(&header[..0xC0]));
    }

    #[test]
    fn fnv1a_matches_standard_and_start_route_prologue() {
        assert_eq!(fnv1a_64(b"foobar"), 0x8594_4171_f739_67e8);
        // push rsi (56); sub rsp, 20h (48 83 EC 20); mov rsi, rdx (48 89 D6)
        let bytes = [0x56u8, 0x48, 0x83, 0xEC, 0x20, 0x48, 0x89, 0xD6];
        assert_eq!(fnv1a_64(&bytes), K_START_ROUTE_HASH);
    }

    #[test]
    fn frame_prologue_matches_pause_safe_tick_hash() {
        // push rsi; push rdi; sub rsp, 28h (measured at 0x00B0C990 on 1.0.2.1)
        assert_eq!(fnv1a_64(&[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28]), K_FRAME_HASH);
        assert_eq!(K_FRAME_STOLEN, 6);
    }

    #[test]
    fn tick_natives_never_detour_player_ped_id() {
        // Other mods (PandaMart, VISE adapters) detour PLAYER_PED_ID too; a second
        // detour on it recursed or blocked them (x3GPS 0.3.0, issue #5).
        assert!(K_TICK_NATIVES.iter().all(|n| n.rva != 0x0450_4480));
        assert_eq!(K_TICK_NATIVES.len(), 3);
    }

    #[test]
    fn tick_caller_accepts_title_self_and_chained_mod_calls() {
        assert!(caller_starts_tick(true, false, false, false));
        assert!(caller_starts_tick(false, true, false, false));
        assert!(caller_starts_tick(false, false, true, false));
        assert!(caller_starts_tick(false, false, false, true));
        // A mod calling a tick native from its own script or thread is not a script tick.
        assert!(!caller_starts_tick(false, false, false, false));
    }

    #[test]
    fn sample_step_caps_large_routes() {
        assert_eq!(sample_step(5, 10), 1);
        assert_eq!(sample_step(1024, 1024), 1);
        assert_eq!(sample_step(5000, 1024), 4);
    }

    #[test]
    fn legal_rules_keep_one_way_and_clear_distance() {
        let base = 0x1000 | K_ONE_WAY;
        let legal = apply_legal_rules(base);
        assert_ne!(legal & K_ONE_WAY, 0);
        assert_eq!(legal & K_BY_DISTANCE, 0);
        assert_eq!(legal & 0x1000, 0x1000);
        assert_eq!(apply_legal_rules(base | K_BY_DISTANCE) & K_BY_DISTANCE, 0);
    }

    #[test]
    fn parse_waypoint_cmd_handles_set_clear_and_invalid() {
        assert_eq!(parse_waypoint_cmd("42 set -1364.5 570.2\n"), Some(WaypointCmd::Set(42, -1364.5, 570.2, 0.0)));
        assert_eq!(parse_waypoint_cmd("45 set 1.0 2.0 31.5"), Some(WaypointCmd::Set(45, 1.0, 2.0, 31.5)));
        assert_eq!(parse_waypoint_cmd("46 set 1.0 2.0 inf"), Some(WaypointCmd::Set(46, 1.0, 2.0, 0.0)));
        assert_eq!(parse_waypoint_cmd("43 clear\n"), Some(WaypointCmd::Clear(43)));
        assert_eq!(parse_waypoint_cmd("44 set NaN 1.0"), None);
        assert_eq!(parse_waypoint_cmd("bad"), None);
    }

    #[test]
    fn cfg_parsing_takes_only_the_first_line() {
        assert!(parse_cfg_enabled("1\n"));
        assert!(parse_cfg_enabled("1\nlegal\n"));
        assert!(parse_cfg_enabled("on\n0\n"));
        assert!(!parse_cfg_enabled("0\n"));
        assert!(!parse_cfg_enabled("0\nshortest\n"));
        assert!(!parse_cfg_enabled("what\n"));
        assert!(parse_cfg_enabled(""));
    }

    #[test]
    fn route_format_and_cfg_parse() {
        assert!(parse_cfg_bool("1\n"));
        assert!(parse_cfg_bool("true"));
        assert!(!parse_cfg_bool("0\n"));
        assert!(!parse_cfg_bool(""));
        let mut txt = String::new();
        format_route_into(&mut txt, 42, Point { x: 10.5, y: -20.25, z: 0.0 }, 1321.6, false, &[(1.0, 2.0), (3.0, 4.0)]);
        assert!(txt.starts_with("v1 42 10.50 -20.25 1321.6 0\n1.00 2.00\n3.00 4.00\n"));
    }

    #[test]
    fn trial_slot_is_free_slot_three() {
        assert_eq!(K_TRIAL_SLOT, 3);
    }
}
