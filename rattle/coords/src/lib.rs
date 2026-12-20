//! Rattle port of `src/coords.rs`: exact game-world <-> normalized map UV <->
//! Web Mercator tile math for GTAVIMap.
//!
//! This is the Rust dialect (`.rs`), the same subset convention as Open Rattle's
//! `stack/` crates: rustc builds and tests it today, and the Rattle compiler
//! accepts it as a dialect file. Contracts and proofs come after the port.

use std::collections::VecDeque;

pub const BASE_ZOOM: u32 = 8;
pub const MIN_ZOOM: f64 = 8.0;
/// Last tile level published by the tile CDN; camera zoom above this
/// magnifies those tiles instead of requesting higher-zoom ones.
pub const MAX_TILE_ZOOM: u32 = 17;
pub const MAX_ZOOM: f64 = 20.0;
pub const TILE_SIZE: f64 = 256.0;
pub const ORIGIN_X: i32 = 127;
pub const ORIGIN_Y: i32 = 127;

// Game-world bounds mapped to normalized [0, 1] inside zoom-8 tile (127, 127).
pub const WORLD_LEFT: f64 = -15872.0;
pub const WORLD_TOP: f64 = 13312.0;
pub const WORLD_SIZE: f64 = 24576.0;

// Default camera center (Vice City area, matching GTAVIMap's initial center).
pub const DEFAULT_CENTER_U: f64 = 0.529_68;
pub const DEFAULT_CENTER_V: f64 = 0.703_80;
pub const DEFAULT_ZOOM: f64 = 11.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// Center of the map viewport in normalized [0, 1] coordinates of tile (127, 127).
    pub center_u: f64,
    pub center_v: f64,
    /// Continuous zoom level in [8.0, 20.0]; above 17 the map overzooms native tiles.
    pub zoom: f64,
    /// Clockwise screen rotation in radians (0 = north-up).
    pub rotation: f64,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            center_u: DEFAULT_CENTER_U,
            center_v: DEFAULT_CENTER_V,
            zoom: DEFAULT_ZOOM,
            rotation: 0.0,
        }
    }
}

impl Camera {
    /// Total map width/height in pixels at the current zoom level.
    #[inline]
    pub fn world_pixels(&self) -> f64 {
        TILE_SIZE * 2.0_f64.powf(self.zoom - BASE_ZOOM as f64)
    }

    pub fn clamp(&mut self) {
        if self.zoom.is_nan() {
            self.zoom = DEFAULT_ZOOM;
        }
        self.zoom = self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        if self.center_u.is_nan() {
            self.center_u = DEFAULT_CENTER_U;
        }
        self.center_u = self.center_u.clamp(0.0, 1.0);
        if self.center_v.is_nan() {
            self.center_v = DEFAULT_CENTER_V;
        }
        self.center_v = self.center_v.clamp(0.0, 1.0);
        if !self.rotation.is_finite() {
            self.rotation = 0.0;
        }
    }

    /// Rotate an east/south map delta (e.g. pixels) into screen axes.
    #[inline]
    pub fn map_delta_to_screen(&self, dx: f64, dy: f64) -> (f64, f64) {
        let (sin, cos) = self.rotation.sin_cos();
        (dx * cos - dy * sin, dx * sin + dy * cos)
    }

    /// Inverse of [`Self::map_delta_to_screen`].
    #[inline]
    pub fn screen_delta_to_map(&self, sx: f64, sy: f64) -> (f64, f64) {
        let (sin, cos) = self.rotation.sin_cos();
        (sx * cos + sy * sin, -sx * sin + sy * cos)
    }

    /// Convert normalized (u, v) to map-viewport local pixel coordinates (0..width, 0..height).
    #[inline]
    pub fn uv_to_viewport(&self, u: f64, v: f64, vp_w: f64, vp_h: f64) -> (f64, f64) {
        let wp = self.world_pixels();
        let (sx, sy) =
            self.map_delta_to_screen((u - self.center_u) * wp, (v - self.center_v) * wp);
        (sx + vp_w * 0.5, sy + vp_h * 0.5)
    }

    /// Convert map-viewport local pixel coordinates back to normalized (u, v).
    #[inline]
    pub fn viewport_to_uv(&self, sx: f64, sy: f64, vp_w: f64, vp_h: f64) -> (f64, f64) {
        let wp = self.world_pixels();
        let (dx, dy) = self.screen_delta_to_map(sx - vp_w * 0.5, sy - vp_h * 0.5);
        (self.center_u + dx / wp, self.center_v + dy / wp)
    }

    /// Drag the map by a screen-pixel delta, respecting the current rotation.
    pub fn pan_by_pixels(&mut self, dx: f64, dy: f64) {
        let wp = self.world_pixels();
        let (mx, my) = self.screen_delta_to_map(dx, dy);
        self.center_u -= mx / wp;
        self.center_v -= my / wp;
        self.clamp();
    }

    /// Zoom around a viewport-local cursor point so the world spot under the cursor stays fixed.
    pub fn zoom_at(&mut self, delta_zoom: f64, cursor_x: f64, cursor_y: f64, vp_w: f64, vp_h: f64) {
        let (u_before, v_before) = self.viewport_to_uv(cursor_x, cursor_y, vp_w, vp_h);
        self.zoom = (self.zoom + delta_zoom).clamp(MIN_ZOOM, MAX_ZOOM);
        let wp = self.world_pixels();
        let (dx, dy) =
            self.screen_delta_to_map(cursor_x - vp_w * 0.5, cursor_y - vp_h * 0.5);
        self.center_u = u_before - dx / wp;
        self.center_v = v_before - dy / wp;
        self.clamp();
    }
}

/// Camera rotation that puts a game-facing vector (`fwd_x` east, `fwd_y` north) up on screen.
#[inline]
pub fn heading_rotation(fwd_x: f64, fwd_y: f64) -> f64 {
    if !fwd_x.is_finite() || !fwd_y.is_finite() || fwd_x.hypot(fwd_y) < 1e-9 {
        return 0.0;
    }
    -fwd_x.atan2(fwd_y)
}

/// Convert GTA VI game-world (x, y) to normalized (u, v) in [0, 1].
#[inline]
pub fn game_to_uv(x: f64, y: f64) -> (f64, f64) {
    let u = (x - WORLD_LEFT) / WORLD_SIZE;
    let v = (WORLD_TOP - y) / WORLD_SIZE;
    (u, v)
}

/// Convert normalized (u, v) back to GTA VI game-world (x, y) metres.
#[inline]
pub fn uv_to_game(u: f64, v: f64) -> (f64, f64) {
    (WORLD_LEFT + u * WORLD_SIZE, WORLD_TOP - v * WORLD_SIZE)
}

/// Straight-line distance in metres between two game-world points.
#[inline]
pub fn distance_m(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// Human distance: switch to kilometres once metres would round to 1000 m.
pub fn format_distance(m: f64) -> String {
    if m >= 999.5 {
        format!("{:.1} km", m / 1000.0)
    } else {
        format!("{:.0} m", m)
    }
}

/// Total length in metres of a polyline through normalized (u, v) points.
pub fn route_distance_m(points: &[(f64, f64)]) -> f64 {
    points
        .windows(2)
        .map(|w| (w[1].0 - w[0].0).hypot(w[1].1 - w[0].1) * WORLD_SIZE)
        .sum()
}

/// Find the closest point to `(x, y)` among `(id, x, y)` game-world points.
pub fn nearest_point(points: &[(usize, f64, f64)], x: f64, y: f64) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for &(id, px, py) in points {
        let d = (px - x).hypot(py - y);
        if !d.is_finite() {
            continue;
        }
        if best.is_none_or(|(_, bd)| d < bd) {
            best = Some((id, d));
        }
    }
    best.map(|(id, _)| id)
}

/// Nearest point inside the player's aim cone (`max_angle_deg` half-angle around
/// the forward vector, at most `max_range` away). The forward vector need not be
/// unit length; zero or non-finite vectors match nothing. A point on the player
/// is inside the cone. Picking the nearest means stacked points trade places as
/// the player moves, instead of one hiding the others.
pub fn aimed_point(
    points: &[(usize, f64, f64)],
    x: f64,
    y: f64,
    fwd_x: f64,
    fwd_y: f64,
    max_range: f64,
    max_angle_deg: f64,
) -> Option<usize> {
    if !(max_range >= 0.0) || !(max_angle_deg >= 0.0 && max_angle_deg.is_finite()) {
        return None;
    }
    let len = fwd_x.hypot(fwd_y);
    if !len.is_finite() || len < 1e-9 {
        return None;
    }
    let (fwd_x, fwd_y) = (fwd_x / len, fwd_y / len);
    let min_cos = max_angle_deg.to_radians().cos();
    let mut best: Option<(usize, f64)> = None;
    for &(id, px, py) in points {
        let (dx, dy) = (px - x, py - y);
        let d = dx.hypot(dy);
        if !d.is_finite() || d > max_range {
            continue;
        }
        let cos = if d < 1e-9 { 1.0 } else { (dx * fwd_x + dy * fwd_y) / d };
        if !cos.is_finite() || cos < min_cos {
            continue;
        }
        if best.is_none_or(|(_, bd)| d < bd) {
            best = Some((id, d));
        }
    }
    best.map(|(id, _)| id)
}

/// Player breadcrumb trail: the last 250 positions, recorded only after moving
/// at least `TRAIL_MIN_MOVE_M` metres; a jump of over `TRAIL_RESET_M` metres
/// (teleport / session change) starts a fresh trail.
pub const TRAIL_MAX: usize = 250;
pub const TRAIL_MIN_MOVE_M: f64 = 5.0;
pub const TRAIL_RESET_M: f64 = 1000.0;

#[derive(Default)]
pub struct PlayerTrail {
    points: VecDeque<(f64, f64)>,
}

impl PlayerTrail {
    /// Record a position; returns true when a point was actually added.
    pub fn record(&mut self, u: f64, v: f64) -> bool {
        if !u.is_finite() || !v.is_finite() {
            return false;
        }
        if let Some(&(lu, lv)) = self.points.back() {
            let moved_m = (u - lu).hypot(v - lv) * WORLD_SIZE;
            if moved_m < TRAIL_MIN_MOVE_M {
                return false;
            }
            if moved_m > TRAIL_RESET_M {
                self.points.clear();
            }
        }
        self.points.push_back((u, v));
        while self.points.len() > TRAIL_MAX {
            self.points.pop_front();
        }
        true
    }

    pub fn clear(&mut self) {
        self.points.clear();
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn points(&self) -> &VecDeque<(f64, f64)> {
        &self.points
    }
}

/// Return the valid Web Mercator tile coordinate range [min, max] (inclusive) at
/// integer zoom `z`, clamped to the published zoom range [8, 17].
pub fn tile_bounds(z: u32) -> (i32, i32) {
    let shift = z.clamp(BASE_ZOOM, MAX_TILE_ZOOM) - BASE_ZOOM;
    let tiles_per_side = 1_i32 << shift;
    let min_x = ORIGIN_X << shift;
    (min_x, min_x + tiles_per_side - 1)
}

/// Convert local tile offset (0..2^(z-8)) to Web Mercator tile (tx, ty) at
/// integer zoom `z`, clamped to the published zoom range [8, 17].
#[inline]
pub fn local_to_tile(z: u32, lx: i32, ly: i32) -> (i32, i32) {
    let shift = z.clamp(BASE_ZOOM, MAX_TILE_ZOOM) - BASE_ZOOM;
    ((ORIGIN_X << shift) + lx, (ORIGIN_Y << shift) + ly)
}

/// Find the closest point within `radius_px` to `(mx, my)` from `(id, sx, sy)` points.
/// A negative or NaN radius matches nothing.
pub fn hit_test(points: &[(usize, f64, f64)], mx: f64, my: f64, radius_px: f64) -> Option<usize> {
    if !(radius_px >= 0.0) {
        return None;
    }
    let max_d2 = radius_px * radius_px;
    let mut best: Option<(usize, f64)> = None;
    for &(id, sx, sy) in points {
        let dx = sx - mx;
        let dy = sy - my;
        let d2 = dx * dx + dy * dy;
        if d2 <= max_d2 && best.is_none_or(|(_, bd2)| d2 < bd2) {
            best = Some((id, d2));
        }
    }
    best.map(|(id, _)| id)
}

#[cfg(test)]
mod tests;
