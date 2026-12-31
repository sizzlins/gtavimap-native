//! Build 1.0.2.1 PE identity guard and x64 near-jump detour machinery.

use std::ffi::c_void;
use std::ptr;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::{
    FlushInstructionCache, RtlCaptureStackBackTrace,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READWRITE,
    VirtualAlloc, VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::ProcessStatus::{
    EnumProcessModules, GetModuleBaseNameW, GetModuleInformation, MODULEINFO,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::natives::Frame;

// Build 1.0.2.1 image & hook constants (from Alexr03/x3GPS, MIT).
pub(crate) const K_IMAGE_SIZE: u32 = 0x0B06_D000;
pub(crate) const K_COFF_TIMESTAMP: u32 = 0x6AF7_83D4;

pub(crate) const K_START_ROUTE_RVA: usize = 0x02A7_80B0;
pub(crate) const K_START_ROUTE_STOLEN: usize = 8;
pub(crate) const K_START_ROUTE_HASH: u64 = 0x08a8_aa05_6261_37bb;

pub(crate) struct TickNative {
    pub name: &'static str,
    pub rva: usize,
    pub stolen: usize,
    pub hash: u64,
}

pub(crate) const K_TICK_NATIVES: [TickNative; 3] = [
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
pub(crate) const K_FRAME_RVA: usize = 0x00B0_C990;
pub(crate) const K_FRAME_STOLEN: usize = 6;
pub(crate) const K_FRAME_HASH: u64 = 0x8f01_0f00_e3b4_ee83;

static SELF_BASE: AtomicUsize = AtomicUsize::new(0);
static SELF_SIZE: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn in_title(base: usize, at: usize) -> bool {
    base != 0 && at.wrapping_sub(base) < K_IMAGE_SIZE as usize
}

pub(crate) fn in_self(at: usize) -> bool {
    let base = SELF_BASE.load(Ordering::Relaxed);
    let size = SELF_SIZE.load(Ordering::Relaxed);
    base != 0 && at.wrapping_sub(base) < size
}

pub(crate) fn is_x3gps_module_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("x3gps") && (lower.ends_with(".dll") || lower.ends_with(".asi"))
}

pub(crate) fn is_gpstools_module_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("gpstools") && (lower.ends_with(".dll") || lower.ends_with(".asi"))
}

unsafe fn any_module_matches(pred: fn(&str) -> bool) -> bool {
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
        return false;
    }
    let count = ((bytes as usize) / std::mem::size_of::<HMODULE>()).min(modules.len());
    let mut name_buf = [0u16; 128];
    for &m in &modules[..count] {
        let len = GetModuleBaseNameW(proc_handle, m, name_buf.as_mut_ptr(), name_buf.len() as u32)
            as usize;
        if len > 0 && len <= name_buf.len() {
            let name = String::from_utf16_lossy(&name_buf[..len]);
            if pred(&name) {
                return true;
            }
        }
    }
    false
}

/// True if any loaded module or sibling file in our DLL's folder matches `pred`
/// (checking siblings avoids a load-order race when our plugin initializes first).
unsafe fn module_or_sibling_present(self_mod: HMODULE, pred: fn(&str) -> bool) -> bool {
    if any_module_matches(pred) {
        return true;
    }
    if self_mod.is_null() {
        return false;
    }
    use windows_sys::Win32::System::LibraryLoader::GetModuleFileNameW;
    let mut buf = [0u16; 512];
    let len = GetModuleFileNameW(self_mod, buf.as_mut_ptr(), buf.len() as u32) as usize;
    if len == 0 || len >= buf.len() {
        return false;
    }
    let path = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    let Some(dir) = path.parent() else {
        return false;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            if pred(name) {
                return true;
            }
        }
    }
    false
}

/// True if another GPS mod (`x3GPS.dll` / `x3GPS.asi`) is loaded or sits beside our DLL.
pub(crate) unsafe fn x3gps_present(self_mod: HMODULE) -> bool {
    module_or_sibling_present(self_mod, is_x3gps_module_name)
}

/// True if `Broekmans/GPS-Tools` (`GpsTools.asi` / `.dll`) is loaded or sits beside our DLL.
pub(crate) unsafe fn gpstools_present(self_mod: HMODULE) -> bool {
    module_or_sibling_present(self_mod, is_gpstools_module_name)
}

/// Record our own module range so the stack walk can skip our frames while
/// looking for the title frame behind another mod's hook.
pub(crate) unsafe fn record_self_image_range() {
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
        return;
    }
    let count = ((bytes as usize) / std::mem::size_of::<HMODULE>()).min(modules.len());
    let me = record_self_image_range as *const () as usize;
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
                SELF_BASE.store(start, Ordering::Relaxed);
                SELF_SIZE.store(size, Ordering::Relaxed);
                return;
            }
        }
    }
}

/// True when the script VM's one native call site no longer holds the title's own
/// instructions (another mod detours it there, as PandaMart v7 does).
pub(crate) unsafe fn dispatch_hooked(base: usize) -> bool {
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
pub(crate) unsafe fn through_a_hook(base: usize) -> bool {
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
pub(crate) fn caller_starts_tick(
    from_title: bool,
    from_self: bool,
    dispatched_by_mod: bool,
    chained_hook: bool,
) -> bool {
    from_title || from_self || dispatched_by_mod || chained_hook
}

pub(crate) fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub(crate) fn supported_pe_header(buf: &[u8]) -> bool {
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
        && supported_module_size(size_of_image)
}

pub(crate) fn supported_module_size(size: u32) -> bool {
    // Darner Native appends .pcdata/.pctext sections (larger LDR SizeOfImage)
    // while restoring the in-memory PE header SizeOfImage back to K_IMAGE_SIZE.
    // Tequila Native appends them too and keeps the larger size in the header.
    size >= K_IMAGE_SIZE
}

pub(crate) unsafe fn title_base() -> usize {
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
            && supported_module_size(info.SizeOfImage)
            && !info.lpBaseOfDll.is_null()
            && supported_pe_header(std::slice::from_raw_parts(info.lpBaseOfDll as *const u8, 0x1000))
        {
            return info.lpBaseOfDll as usize;
        }
    }
    0
}

pub(crate) unsafe fn alloc_near(target: usize, size: usize) -> *mut u8 {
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

pub(crate) fn write_far_jump(dst: &mut [u8], to: usize) {
    dst[0..6].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
    dst[6..14].copy_from_slice(&(to as u64).to_le_bytes());
}

pub(crate) unsafe fn detour(target: usize, stolen: usize, expected_hash: u64, hook: usize) -> *mut c_void {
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
    dispatch = sym crate::gtavimap_tick_dispatch,
);

extern "C" {
    pub(crate) fn gtavimap_tick_hook_0(frame: *mut Frame);
    pub(crate) fn gtavimap_tick_hook_1(frame: *mut Frame);
    pub(crate) fn gtavimap_tick_hook_2(frame: *mut Frame);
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
        wrong_size[0x80 + 0x50..0x80 + 0x54].copy_from_slice(&(K_IMAGE_SIZE - 0x1000).to_le_bytes());
        assert!(!supported_pe_header(&wrong_size));
        let mut tequila_native = header.clone();
        tequila_native[0x80 + 0x50..0x80 + 0x54].copy_from_slice(&0x0B07_3000u32.to_le_bytes());
        assert!(supported_pe_header(&tequila_native));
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
    fn module_size_accepts_exact_and_darner_native_extended_image() {
        assert!(supported_module_size(K_IMAGE_SIZE));
        assert!(supported_module_size(K_IMAGE_SIZE + 0x20_000));
        assert!(!supported_module_size(K_IMAGE_SIZE - 0x1000));
        assert!(!supported_module_size(0));
    }

    #[test]
    fn x3gps_module_name_matcher_handles_case_and_extensions() {
        assert!(is_x3gps_module_name("x3GPS.dll"));
        assert!(is_x3gps_module_name("X3GPS.ASI"));
        assert!(is_x3gps_module_name("x3gps_v032.dll"));
        assert!(!is_x3gps_module_name("gtavimap_route.asi"));
        assert!(!is_x3gps_module_name("x3gps.ini"));
    }

    #[test]
    fn gpstools_module_name_matcher_handles_case_and_extensions() {
        assert!(is_gpstools_module_name("GpsTools.asi"));
        assert!(is_gpstools_module_name("gpstools.dll"));
        assert!(is_gpstools_module_name("GPSTOOLS_171.ASI"));
        assert!(!is_gpstools_module_name("GpsTools.ini"));
        assert!(!is_gpstools_module_name("gtavimap_route.asi"));
    }
}
