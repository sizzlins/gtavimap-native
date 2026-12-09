//! Exact game-world <-> normalized map UV <-> Web Mercator tile math.
//! All GTA VI tiles live inside Web Mercator zoom-8 tile (127, 127).

pub const BASE_ZOOM: u32 = 8;
pub const MIN_ZOOM: f64 = 8.0;
pub const MAX_ZOOM: f64 = 17.0;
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

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    /// Center of the map viewport in normalized [0, 1] coordinates of tile (127, 127).
    pub center_u: f64,
    pub center_v: f64,
    /// Continuous zoom level in [8.0, 17.0].
    pub zoom: f64,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            center_u: DEFAULT_CENTER_U,
            center_v: DEFAULT_CENTER_V,
            zoom: DEFAULT_ZOOM,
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
        self.zoom = self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        self.center_u = self.center_u.clamp(0.0, 1.0);
        self.center_v = self.center_v.clamp(0.0, 1.0);
    }

    /// Convert normalized (u, v) to map-viewport local pixel coordinates (0..width, 0..height).
    #[inline]
    pub fn uv_to_viewport(&self, u: f64, v: f64, vp_w: f64, vp_h: f64) -> (f64, f64) {
        let wp = self.world_pixels();
        let sx = (u - self.center_u) * wp + vp_w * 0.5;
        let sy = (v - self.center_v) * wp + vp_h * 0.5;
        (sx, sy)
    }

    /// Convert map-viewport local pixel coordinates back to normalized (u, v).
    #[inline]
    pub fn viewport_to_uv(&self, sx: f64, sy: f64, vp_w: f64, vp_h: f64) -> (f64, f64) {
        let wp = self.world_pixels();
        let u = self.center_u + (sx - vp_w * 0.5) / wp;
        let v = self.center_v + (sy - vp_h * 0.5) / wp;
        (u, v)
    }

    /// Zoom around a viewport-local cursor point so the world spot under the cursor stays fixed.
    pub fn zoom_at(&mut self, delta_zoom: f64, cursor_x: f64, cursor_y: f64, vp_w: f64, vp_h: f64) {
        let (u_before, v_before) = self.viewport_to_uv(cursor_x, cursor_y, vp_w, vp_h);
        self.zoom = (self.zoom + delta_zoom).clamp(MIN_ZOOM, MAX_ZOOM);
        let wp = self.world_pixels();
        self.center_u = u_before - (cursor_x - vp_w * 0.5) / wp;
        self.center_v = v_before - (cursor_y - vp_h * 0.5) / wp;
        self.clamp();
    }
}

/// Convert GTA VI game-world (x, y) to normalized (u, v) in [0, 1].
#[inline]
pub fn game_to_uv(x: f64, y: f64) -> (f64, f64) {
    let u = (x - WORLD_LEFT) / WORLD_SIZE;
    let v = (WORLD_TOP - y) / WORLD_SIZE;
    (u, v)
}

/// Return the valid Web Mercator tile coordinate range [min, max] (inclusive) at integer zoom z.
#[cfg(test)]
pub fn tile_bounds(z: u32) -> (i32, i32) {
    let shift = z.saturating_sub(BASE_ZOOM);
    let tiles_per_side = 1_i32 << shift;
    let min_x = ORIGIN_X << shift;
    (min_x, min_x + tiles_per_side - 1)
}

/// Convert local tile offset (0..2^(z-8)) to Web Mercator tile (tx, ty).
#[inline]
pub fn local_to_tile(z: u32, lx: i32, ly: i32) -> (i32, i32) {
    let shift = z.saturating_sub(BASE_ZOOM);
    ((ORIGIN_X << shift) + lx, (ORIGIN_Y << shift) + ly)
}

/// Find the closest point within `radius_px` to `(mx, my)` from an iterator of `(id, sx, sy)`.
pub fn hit_test<I>(points: I, mx: f64, my: f64, radius_px: f64) -> Option<usize>
where
    I: IntoIterator<Item = (usize, f64, f64)>,
{
    let max_d2 = radius_px * radius_px;
    let mut best: Option<(usize, f64)> = None;
    for (id, sx, sy) in points {
        let dx = sx - mx;
        let dy = sy - my;
        let d2 = dx * dx + dy * dy;
        if d2 <= max_d2 && best.map_or(true, |(_, bd2)| d2 < bd2) {
            best = Some((id, d2));
        }
    }
    best.map(|(id, _)| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_to_uv_maps_known_markers_inside_map() {
        let (u, v) = game_to_uv(-5027.0546875, 7038.17626953125);
        assert!((u - 0.441_28).abs() < 0.001, "u={u}");
        assert!((v - 0.255_28).abs() < 0.001, "v={v}");
        let (u2, v2) = game_to_uv(-2573.551, -3050.731);
        assert!((0.0..=1.0).contains(&u2) && (0.0..=1.0).contains(&v2));
    }

    #[test]
    fn tile_bounds_match_cdn_grid() {
        assert_eq!(tile_bounds(8), (127, 127));
        assert_eq!(tile_bounds(9), (254, 255));
        assert_eq!(tile_bounds(10), (508, 511));
        assert_eq!(local_to_tile(10, 2, 2), (510, 510));
    }

    #[test]
    fn zoom_at_preserves_cursor_world_position() {
        let mut cam = Camera::default();
        let (vp_w, vp_h) = (1000.0, 800.0);
        let (cx, cy) = (320.0, 610.0);
        let (u0, v0) = cam.viewport_to_uv(cx, cy, vp_w, vp_h);
        cam.zoom_at(1.5, cx, cy, vp_w, vp_h);
        let (u1, v1) = cam.viewport_to_uv(cx, cy, vp_w, vp_h);
        assert!((u0 - u1).abs() < 1e-9);
        assert!((v0 - v1).abs() < 1e-9);
    }

    #[test]
    fn hit_test_picks_nearest_within_radius() {
        let pts = [(0, 100.0, 100.0), (1, 104.0, 103.0), (2, 130.0, 100.0)];
        assert_eq!(hit_test(pts, 105.0, 104.0, 10.0), Some(1));
        assert_eq!(hit_test(pts, 200.0, 200.0, 10.0), None);
    }
}
