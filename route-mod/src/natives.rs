//! Build 1.0.2.1 native call ABI and GTA VI route/blip/waypoint wrappers.

use std::ffi::c_void;
use std::sync::atomic::Ordering;

use crate::{GAME_BASE, Point, Seen};

// Route manager & lock RVAs (from Alexr03/x3GPS, MIT).
const K_NATIVE_LOCK_RVA: usize = 0x0AAD_44E0;
const K_LOCK_ENTER_RVA: usize = 0x0000_4B40;
const K_LOCK_LEAVE_RVA: usize = 0x04D9_DAB0;
const K_START_INNER_RVA: usize = 0x02A7_80E0;

pub(crate) const K_REQUEST_BYTES: usize = 0x58;
pub(crate) const K_SLOT: usize = 0x00;
pub(crate) const K_SHOW: usize = 0x01;
pub(crate) const K_RULES: usize = 0x18;
pub(crate) const K_DESTINATION: usize = 0x48;
pub(crate) const K_ONE_WAY: u32 = 1 << 1;
pub(crate) const K_BY_DISTANCE: u32 = 1 << 2;

pub(crate) const K_DESTINATION_BYTES: usize = 0x18;
pub(crate) const K_BLIP_KIND: u8 = 4;

pub(crate) const K_WAYPOINT_SLOT: i32 = 0;
// Slot 1 is mission/script GPS and slot 2 is used by RydeMe; slot 3 is free
// (verified live on 1.0.2.1; slot 4+ is out-of-bounds).
pub(crate) const K_TRIAL_SLOT: i32 = 3;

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

pub(crate) type StartRouteFn = unsafe extern "C" fn(*mut c_void, *mut u8);
pub(crate) type HandlerFn = unsafe extern "C" fn(*mut Frame);

#[repr(C)]
pub(crate) struct Frame {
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

/// Fastest routing: allow wrong-way shortcuts, using travel-time cost by default
/// or shortest distance when `by_distance` is true (short trips < 1 km).
pub(crate) fn apply_fastest_rules(rules: u32, by_distance: bool) -> u32 {
    let base = rules & !K_ONE_WAY;
    if by_distance {
        base | K_BY_DISTANCE
    } else {
        base & !K_BY_DISTANCE
    }
}

pub(crate) fn sample_step(count: usize, max_points: usize) -> usize {
    if count <= max_points || max_points == 0 {
        1
    } else {
        count.div_ceil(max_points)
    }
}

unsafe fn slot_flag(native_rva: usize, slot: i32) -> bool {
    let mut c = Call::new();
    c.push_i32(slot);
    c.run(native_rva) && (c.returns.0[0] & 0xFF) != 0
}

pub(crate) unsafe fn route_ready(slot: i32) -> bool {
    slot_flag(N_HAS, slot) && !slot_flag(N_PENDING, slot)
}

pub(crate) unsafe fn slot_busy(slot: i32) -> bool {
    slot_flag(N_HAS, slot) || slot_flag(N_PENDING, slot)
}

pub(crate) unsafe fn route_length(slot: i32) -> f32 {
    let mut c = Call::new();
    c.push_i32(slot);
    if c.run(N_LENGTH) {
        f32::from_bits(c.returns.0[0] as u32)
    } else {
        0.0
    }
}

pub(crate) unsafe fn route_point_count(slot: i32) -> i32 {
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

pub(crate) unsafe fn route_end(slot: i32) -> Option<Point> {
    let count = route_point_count(slot);
    if count < 1 {
        return None;
    }
    route_point_at(slot, count - 1)
}

pub(crate) unsafe fn read_route_points_into(slot: i32, out: &mut Vec<(f32, f32)>) {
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

pub(crate) unsafe fn stop_route(slot: i32) {
    let mut c = Call::new();
    c.push_i32(slot);
    c.run(N_STOP);
}

pub(crate) unsafe fn blip_coords(blip: i32) -> Option<Point> {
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

pub(crate) unsafe fn move_blip(blip: i32, to: Point) {
    let mut c = Call::new();
    c.push_i32(blip);
    c.push_point(to);
    c.run(N_SET_BLIP_COORDS);
}

pub(crate) unsafe fn remove_blip(mut blip: i32) {
    if blip != 0 {
        let mut c = Call::new();
        c.push_u64(&mut blip as *mut i32 as u64);
        c.run(N_REMOVE_BLIP);
    }
}

pub(crate) unsafe fn waypoint_active() -> bool {
    let mut c = Call::new();
    c.run(N_WAYPOINT_ACTIVE) && (c.returns.0[0] & 0xFF) != 0
}

pub(crate) unsafe fn set_in_game_waypoint(x: f32, y: f32, z: f32) {
    let mut c = Call::new();
    c.push_f32(x);
    c.push_f32(y);
    c.push_f32(z);
    c.push_i32(0);
    c.run(N_SET_WAYPOINT);
}

pub(crate) unsafe fn clear_in_game_waypoint() {
    let mut c1 = Call::new();
    c1.run(N_CLEAR_GPS_WAYPOINT);
    let mut c2 = Call::new();
    c2.run(N_CLEAR_ACTIVE_WAYPOINTS);
}

pub(crate) unsafe fn create_hidden_helper(at: Point) -> i32 {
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

pub(crate) unsafe fn ask(from: &Seen, slot: i32, to: i32, fastest: bool, by_distance: bool) {
    let mut request = from.request;
    let mut destination = from.destination;
    destination[0x10..0x14].copy_from_slice(&to.to_le_bytes());
    request[K_SLOT] = slot as u8;
    if fastest {
        let rules = apply_fastest_rules(
            u32::from_le_bytes(request[K_RULES..K_RULES + 4].try_into().unwrap()),
            by_distance,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_step_caps_large_routes() {
        assert_eq!(sample_step(5, 10), 1);
        assert_eq!(sample_step(1024, 1024), 1);
        assert_eq!(sample_step(2047, 1024), 2);
        assert_eq!(sample_step(5000, 1024), 5);
    }

    #[test]
    fn fastest_rules_clear_one_way_and_toggle_distance() {
        let base = 0x1000 | K_ONE_WAY;
        let by_time = apply_fastest_rules(base | K_BY_DISTANCE, false);
        assert_eq!(by_time & K_ONE_WAY, 0);
        assert_eq!(by_time & K_BY_DISTANCE, 0);
        assert_eq!(by_time & 0x1000, 0x1000);

        let by_dist = apply_fastest_rules(base, true);
        assert_eq!(by_dist & K_ONE_WAY, 0);
        assert_ne!(by_dist & K_BY_DISTANCE, 0);
        assert_eq!(by_dist & 0x1000, 0x1000);
    }
}
