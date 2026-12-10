//! Read-only live game telemetry (larp.exe via ReadProcessMemory — zero edits to larp.exe,
//! so the shader/pipeline cache is never invalidated) and unencrypted ASAV save-header watcher.

use crate::coords::{game_to_uv, WORLD_LEFT, WORLD_SIZE, WORLD_TOP};
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

/// GTA VI Xbox Series build 1.0.2.1 BLAKE3 prefix & LOCAL_PLAYER RVA (matches LarpCity vehicle.rs).
const BUILD_1_0_2_1_PREFIX: &str = "b99f876b74d4a77f";
const LOCAL_PLAYER_RVA: usize = 0x0ab5_6e38;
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

#[derive(Debug, Clone, PartialEq)]
pub struct SaveInfo {
    pub mission: String,
    pub slot: String,
    pub chapter_hint: Option<u8>,
}

#[derive(Debug, Clone, Copy)]
enum TransformLoc {
    Direct(usize),
    Indirect { ptr_off: usize, mat_off: usize },
}

pub struct LiveTracker {
    proc_handle: HANDLE,
    pid: u32,
    game_base: usize,
    title_id: String,
    larp_root: Option<PathBuf>,
    transform_loc: Option<TransformLoc>,
    last_proc_scan: Instant,
    last_save_scan: Instant,
    pub player: Option<LivePlayer>,
    pub save: Option<SaveInfo>,
    pub game_running: bool,
}

impl Drop for LiveTracker {
    fn drop(&mut self) {
        self.detach();
    }
}

impl LiveTracker {
    pub fn new() -> Self {
        let default_root = std::env::var_os("LARP_DIR")
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .or_else(|| {
                let p = PathBuf::from(r"D:\Games\Larp");
                p.exists().then_some(p)
            });
        let now = Instant::now();
        Self {
            proc_handle: ptr::null_mut(),
            pid: 0,
            game_base: 0,
            title_id: "7952987A".into(),
            larp_root: default_root,
            transform_loc: None,
            // Allow immediate first poll on startup.
            last_proc_scan: now - Duration::from_secs(10),
            last_save_scan: now - Duration::from_secs(10),
            player: None,
            save: None,
            game_running: false,
        }
    }

    fn detach(&mut self) {
        if !self.proc_handle.is_null() && self.proc_handle != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.proc_handle);
            }
        }
        self.proc_handle = ptr::null_mut();
        self.pid = 0;
        self.game_base = 0;
        self.transform_loc = None;
        self.player = None;
        self.game_running = false;
    }

    /// Poll live player position (every call) and latest save header (every 3s).
    /// Returns `true` if any visible live/save state changed and the UI should repaint.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let now = Instant::now();

        // 1. Live larp.exe telemetry
        if self.proc_handle.is_null() {
            if now.duration_since(self.last_proc_scan) >= Duration::from_secs(2) {
                self.last_proc_scan = now;
                if self.try_attach() {
                    changed = true;
                }
            }
        }

        if !self.proc_handle.is_null() {
            match self.read_live_player() {
                ReadStatus::Ok(p) => {
                    let moved = match &self.player {
                        Some(prev) => {
                            (prev.x - p.x).abs() > 0.25
                                || (prev.y - p.y).abs() > 0.25
                                || (prev.fwd_x - p.fwd_x).abs() > 0.03
                                || (prev.fwd_y - p.fwd_y).abs() > 0.03
                        }
                        None => true,
                    };
                    if moved {
                        self.player = Some(p);
                        changed = true;
                    }
                }
                ReadStatus::NotInPlay => {
                    if self.player.take().is_some() {
                        changed = true;
                    }
                }
                ReadStatus::ProcessGone => {
                    self.detach();
                    changed = true;
                }
            }
        }

        // 2. Save header watcher (works whether game is running or closed)
        if now.duration_since(self.last_save_scan) >= Duration::from_secs(3) {
            self.last_save_scan = now;
            if let Some(root) = self.larp_root.clone() {
                let next_save = read_latest_save(&root, &self.title_id);
                if next_save != self.save {
                    self.save = next_save;
                    changed = true;
                }
            }
        }

        changed
    }

    fn try_attach(&mut self) -> bool {
        let Some(pid) = find_process_pid("larp.exe") else {
            return false;
        };
        let handle = unsafe {
            OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
        };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        let exe_path = query_process_path(handle);
        let root = exe_path
            .as_deref()
            .and_then(|p| p.parent())
            .and_then(|bin| bin.parent())
            .map(Path::to_path_buf)
            .or_else(|| self.larp_root.clone());

        let Some(larp_root) = root else {
            unsafe { CloseHandle(handle) };
            return false;
        };
        let log_path = larp_root.join("logs").join("play.log");
        let Ok(log_txt) = read_prefix_utf8(&log_path, 8192) else {
            unsafe { CloseHandle(handle) };
            return false;
        };
        let Some(parsed) = parse_play_log(&log_txt) else {
            unsafe { CloseHandle(handle) };
            return false;
        };

        self.proc_handle = handle;
        self.pid = pid;
        self.game_base = parsed.mapped_base;
        self.title_id = parsed.title_id;
        self.larp_root = Some(larp_root);
        self.transform_loc = None;
        self.game_running = true;
        true
    }

    fn read_mem(&self, addr: usize, buf: &mut [u8]) -> bool {
        let mut read_n: usize = 0;
        let ok = unsafe {
            ReadProcessMemory(
                self.proc_handle,
                addr as *const _,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut read_n,
            )
        };
        ok != 0 && read_n == buf.len()
    }

    fn read_u64(&self, addr: usize) -> Option<u64> {
        let mut b = [0u8; 8];
        self.read_mem(addr, &mut b).then(|| u64::from_le_bytes(b))
    }

    fn read_live_player(&mut self) -> ReadStatus {
        let Some(player_ptr) = self.read_u64(self.game_base + LOCAL_PLAYER_RVA) else {
            // Confirm whether the process actually exited or game_base wasn't mapped yet.
            return if find_process_pid("larp.exe") == Some(self.pid) {
                ReadStatus::NotInPlay
            } else {
                ReadStatus::ProcessGone
            };
        };
        if !ptr_ok(player_ptr) {
            return ReadStatus::NotInPlay;
        }
        let mut head = [0u8; 0x200];
        if !self.read_mem(player_ptr as usize, &mut head) {
            return ReadStatus::NotInPlay;
        }
        if head[0x30] != ENTITY_TYPE_PED {
            return ReadStatus::NotInPlay;
        }

        // Fast path: cached transform location
        if let Some(loc) = self.transform_loc {
            if let Some(p) = self.read_at_loc(&head, loc) {
                return ReadStatus::Ok(p);
            }
            self.transform_loc = None;
        }

        // Auto-discover direct orthonormal Mat34V inside CPed[0x40..0x200]
        if let Some((off, p)) = find_mat34v_in_slice(&head, 0x40) {
            self.transform_loc = Some(TransformLoc::Direct(off));
            return ReadStatus::Ok(p);
        }

        // Fallback: indirect transform pointer inside CPed[0x08..0x98]
        let mut sub = [0u8; 0x100];
        for ptr_off in (0x08..=0x90).step_by(8) {
            let sub_ptr = u64::from_le_bytes(head[ptr_off..ptr_off + 8].try_into().unwrap());
            if !ptr_ok(sub_ptr) {
                continue;
            }
            if self.read_mem(sub_ptr as usize, &mut sub) {
                if let Some((mat_off, p)) = find_mat34v_in_slice(&sub, 0x00) {
                    self.transform_loc = Some(TransformLoc::Indirect { ptr_off, mat_off });
                    return ReadStatus::Ok(p);
                }
            }
        }

        ReadStatus::NotInPlay
    }

    fn read_at_loc(&self, head: &[u8; 0x200], loc: TransformLoc) -> Option<LivePlayer> {
        match loc {
            TransformLoc::Direct(off) => {
                if off + 64 <= head.len() {
                    parse_mat34v(&head[off..off + 64])
                } else {
                    None
                }
            }
            TransformLoc::Indirect { ptr_off, mat_off } => {
                let sub_ptr = u64::from_le_bytes(head[ptr_off..ptr_off + 8].try_into().ok()?);
                if !ptr_ok(sub_ptr) {
                    return None;
                }
                let mut mat = [0u8; 64];
                if !self.read_mem(sub_ptr as usize + mat_off, &mut mat) {
                    return None;
                }
                parse_mat34v(&mat)
            }
        }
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

fn read_f32_le(b: &[u8], off: usize) -> f32 {
    f32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

/// Validate a 64-byte RAGE Mat34V (4 Vec4 rows: right, forward, up, position) and extract LivePlayer.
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
    let px = read_f32_le(b, 48) as f64;
    let py = read_f32_le(b, 52) as f64;
    let pz = read_f32_le(b, 56) as f64;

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
    // World bounds check (Leonida) + exclude zero origin matrices.
    if px < WORLD_LEFT || px > WORLD_LEFT + WORLD_SIZE || py > WORLD_TOP || py < WORLD_TOP - WORLD_SIZE {
        return None;
    }
    if !(-500.0..=5000.0).contains(&pz) || px.hypot(py) < 10.0 {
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

fn find_mat34v_in_slice(buf: &[u8], start: usize) -> Option<(usize, LivePlayer)> {
    let mut off = start;
    while off + 64 <= buf.len() {
        if let Some(p) = parse_mat34v(&buf[off..off + 64]) {
            return Some((off, p));
        }
        off += 16;
    }
    None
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

fn find_process_pid(target_exe: &str) -> Option<u32> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE || snap.is_null() {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case(target_exe) {
                    found = Some(entry.th32ProcessID);
                    break;
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        found
    }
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
    let mut newest: Option<(SystemTime, String, PathBuf)> = None;

    for slot_entry in fs::read_dir(&save_dir).ok()?.flatten() {
        let slot_name = slot_entry.file_name().to_string_lossy().into_owned();
        if !slot_name.starts_with("SARC") {
            continue;
        }
        let slot_prefix = slot_name.split('~').next().unwrap_or(&slot_name);
        let slot_label = if slot_prefix == "SARC0015" {
            "Autosave".to_string()
        } else if let Some(num) = slot_prefix.strip_prefix("SARC").and_then(|s| s.parse::<u32>().ok()) {
            format!("Slot {}", num + 1)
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
            if newest.as_ref().map_or(true, |(best_t, _, _)| mtime > *best_t) {
                newest = Some((mtime, slot_label.clone(), hdr));
            }
        }
    }

    let (_, slot, hdr_path) = newest?;
    let mut buf = [0u8; 0x160];
    use std::io::Read;
    let mut f = fs::File::open(hdr_path).ok()?;
    let n = f.read(&mut buf).ok()?;
    let raw_title = parse_asav_title(&buf[..n])?;
    let clean_mission = raw_title
        .trim_start_matches("(Autosave)")
        .trim()
        .to_string();
    let chapter_hint = infer_chapter(&clean_mission);
    Some(SaveInfo {
        mission: clean_mission,
        slot,
        chapter_hint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn find_mat34v_detects_orthonormal_entity_matrix_and_position() {
        let mut buf = vec![0u8; 0x100];
        // Write rotated orthonormal Mat34V at offset 0x60 (facing East: fwd=(1,0,0), right=(0,-1,0), up=(0,0,1))
        let rows: [[f32; 4]; 4] = [
            [0.0, -1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [-1937.0, -5433.0, 3.2, 1.0],
        ];
        for (r, row) in rows.iter().enumerate() {
            for (c, val) in row.iter().enumerate() {
                let off = 0x60 + r * 16 + c * 4;
                buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
            }
        }
        let (off, p) = find_mat34v_in_slice(&buf, 0x40).expect("found");
        assert_eq!(off, 0x60);
        assert!((p.x - (-1937.0)).abs() < 0.01);
        assert!((p.y - (-5433.0)).abs() < 0.01);
        assert!((p.fwd_x - 1.0).abs() < 0.01);
        assert!(p.fwd_y.abs() < 0.01);
    }
}
