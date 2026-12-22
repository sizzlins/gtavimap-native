//! `%TEMP%` file IPC between `gtavimap_route.asi` and GTAVIMap Native.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MoveFileExW};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, Sleep};

use crate::Point;

fn temp_file(name: &str) -> PathBuf {
    std::env::temp_dir().join(name)
}

pub(crate) fn log_line(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(temp_file("gtavimap_route.log"))
    {
        let _ = writeln!(f, "{msg}");
    }
}

pub(crate) fn reset_log() {
    let _ = fs::write(temp_file("gtavimap_route.log"), "");
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum WaypointCmd {
    Set(u64, f32, f32, f32),
    Clear(u64),
}

pub(crate) fn parse_waypoint_cmd(text: &str) -> Option<WaypointCmd> {
    let mut parts = text.split_whitespace();
    let seq: u64 = parts.next()?.parse().ok()?;
    match parts.next()? {
        "set" => {
            let x: f32 = parts.next()?.parse().ok()?;
            let y: f32 = parts.next()?.parse().ok()?;
            // Optional height from GTAVIMap (player z); older apps send none -> 0.
            let z = parts
                .next()
                .and_then(|s| s.parse::<f32>().ok())
                .filter(|z| z.is_finite())
                .unwrap_or(0.0);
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

pub(crate) fn read_waypoint_cmd() -> Option<WaypointCmd> {
    let text = fs::read_to_string(temp_file("gtavimap_waypoint_cmd.txt")).ok()?;
    parse_waypoint_cmd(&text)
}

pub(crate) fn parse_cfg_enabled(text: &str) -> bool {
    text.lines()
        .next()
        .map(|l| matches!(l.trim(), "1" | "true" | "on" | "yes"))
        .unwrap_or(true)
}

pub(crate) fn read_game_fastest_cfg() -> bool {
    fs::read_to_string(temp_file("gtavimap_route_cfg.txt"))
        .map(|s| parse_cfg_enabled(&s))
        .unwrap_or(true)
}

fn atomic_write_text(dest: &Path, content: &str) {
    use std::os::windows::ffi::OsStrExt;
    let tmp = dest.with_extension("tmp");
    if fs::write(&tmp, content).is_err() {
        return;
    }
    let tmp_w: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = dest.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        for attempt in 0..3 {
            if MoveFileExW(tmp_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) != 0 {
                return;
            }
            if attempt < 2 {
                Sleep(2);
            }
        }
        let _ = fs::write(dest, content);
        let _ = fs::remove_file(&tmp);
    }
}

pub(crate) fn format_route(
    pid: u32,
    pin: Point,
    length_m: f32,
    game_fastest: bool,
    points: &[(f32, f32)],
) -> String {
    let mut out = String::with_capacity(64 + points.len() * 18);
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
    out
}

pub(crate) fn export_route(pin: Point, length_m: f32, game_fastest: bool, points: &[(f32, f32)]) {
    if points.len() < 2 {
        return;
    }
    let pid = unsafe { GetCurrentProcessId() };
    let text = format_route(pid, pin, length_m, game_fastest, points);
    atomic_write_text(&temp_file("gtavimap_route_path.txt"), &text);
}

pub(crate) fn export_cleared() {
    let pid = unsafe { GetCurrentProcessId() };
    let text = format!("v1 {pid} none\n");
    atomic_write_text(&temp_file("gtavimap_route_path.txt"), &text);
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(parse_cfg_enabled("true"));
        assert!(parse_cfg_enabled("on\n0\n"));
        assert!(!parse_cfg_enabled("0\n"));
        assert!(!parse_cfg_enabled("0\nshortest\n"));
        assert!(!parse_cfg_enabled("what\n"));
        assert!(parse_cfg_enabled(""));
    }

    #[test]
    fn format_route_emits_v1_header_and_points() {
        let txt = format_route(42, Point { x: 10.5, y: -20.25, z: 0.0 }, 1321.6, false, &[(1.0, 2.0), (3.0, 4.0)]);
        assert_eq!(txt, "v1 42 10.50 -20.25 1321.6 0\n1.00 2.00\n3.00 4.00\n");
    }
}
