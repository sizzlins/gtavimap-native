//! Pure CPU pixel buffer renderer for map tiles + markers, plus GDI helpers.
//! Zero OpenGL/DX12/Vulkan/WebView2 -> 0 MB Dedicated GPU VRAM.

use crate::coords::{game_to_uv, local_to_tile, Camera, BASE_ZOOM, TILE_SIZE};
use crate::coords::PlayerTrail;
use crate::data::{is_permanent_category, CustomPin, MapData};
use crate::icons::{self, icon_row};
use crate::live::LivePlayer;
use crate::tiles::{DecodedTile, TileKey, TileManager};
use std::collections::HashSet;

pub const DAY_BG: u32 = 0x0054_9CB4;
pub const NIGHT_BG: u32 = 0x0027_2962;

/// Screen rect `(x0, y0, x1, y1)` for one tile. Both edges use `floor`, so
/// horizontally adjacent tiles share the exact same boundary pixel column
/// (right edge of one == left edge of the next): no 1 px overlap strip is
/// drawn twice with a different sampling phase, which showed up as a
/// shimmering seam at fractional zooms.
fn tile_dst_rect(
    lx: i32,
    ly: i32,
    tiles_per_side: i32,
    wp: f64,
    center_u: f64,
    center_v: f64,
    w: f64,
    h: f64,
) -> (i32, i32, i32, i32) {
    let x0 = ((lx as f64 / tiles_per_side as f64 - center_u) * wp + w * 0.5).floor() as i32;
    let y0 = ((ly as f64 / tiles_per_side as f64 - center_v) * wp + h * 0.5).floor() as i32;
    let x1 = (((lx + 1) as f64 / tiles_per_side as f64 - center_u) * wp + w * 0.5).floor() as i32;
    let y1 = (((ly + 1) as f64 / tiles_per_side as f64 - center_v) * wp + h * 0.5).floor() as i32;
    (x0, y0, x1, y1)
}

pub struct PixelCanvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
    sx_lut: Vec<usize>,
    unfound_buf: Vec<(i32, i32, usize, bool)>,
}

impl PixelCanvas {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            pixels: Vec::new(),
            sx_lut: Vec::new(),
            unfound_buf: Vec::new(),
        }
    }

    pub fn resize(&mut self, w: usize, h: usize) {
        if self.width != w || self.height != h {
            self.width = w;
            self.height = h;
            self.pixels.resize(w.saturating_mul(h), DAY_BG);
            // A maximized 4K canvas is about 32 MB; give that back when the
            // window shrinks instead of keeping the largest allocation.
            if self.pixels.capacity() > self.pixels.len().saturating_mul(2) {
                self.pixels.shrink_to_fit();
            }
        }
    }

    pub fn fill(&mut self, color: u32) {
        self.pixels.fill(color);
    }

    /// Render visible map tiles (with automatic parent-tile fallback while loading).
    pub fn draw_tiles(&mut self, cam: &Camera, tiles: &TileManager, night: bool) {
        let w = self.width;
        let h = self.height;
        if w == 0 || h == 0 {
            return;
        }
        self.fill(if night { NIGHT_BG } else { DAY_BG });

        let tz = (cam.zoom.round() as u32).clamp(BASE_ZOOM, 17);
        let tiles_per_side = 1_i32 << (tz - BASE_ZOOM);
        let wp = cam.world_pixels();
        let tile_screen_px = wp / (tiles_per_side as f64);
        if tile_screen_px <= 1.0 {
            return;
        }

        let (u0, v0) = cam.viewport_to_uv(0.0, 0.0, w as f64, h as f64);
        let (u1, v1) = cam.viewport_to_uv(w as f64, h as f64, w as f64, h as f64);

        let lx_min = ((u0 * tiles_per_side as f64).floor() as i32).max(0);
        let ly_min = ((v0 * tiles_per_side as f64).floor() as i32).max(0);
        let lx_max = ((u1 * tiles_per_side as f64).floor() as i32).min(tiles_per_side - 1);
        let ly_max = ((v1 * tiles_per_side as f64).floor() as i32).min(tiles_per_side - 1);

        // Keep the whole visible set resident (that is what stopped the
        // flicker), but let the cache shrink back down with the view
        // instead of holding the largest working set ever needed.
        let visible = ((lx_max - lx_min + 1).max(0) as usize)
            * ((ly_max - ly_min + 1).max(0) as usize);
        tiles.set_view_budget(visible);

        for ly in ly_min..=ly_max {
            for lx in lx_min..=lx_max {
                let (tx, ty) = local_to_tile(tz, lx, ly);
                let key = TileKey {
                    night,
                    z: tz,
                    x: tx,
                    y: ty,
                };

                let (dst_x0, dst_y0, dst_x1, dst_y1) = tile_dst_rect(
                    lx,
                    ly,
                    tiles_per_side,
                    wp,
                    cam.center_u,
                    cam.center_v,
                    w as f64,
                    h as f64,
                );

                if let Some(tile) = tiles.get_or_request(key) {
                    self.blit_tile_subrect(
                        &tile,
                        0.0,
                        0.0,
                        TILE_SIZE,
                        TILE_SIZE,
                        dst_x0,
                        dst_y0,
                        dst_x1,
                        dst_y1,
                    );
                } else {
                    // Walk up ancestor tiles so zooming stays smooth while new tiles download.
                    let mut pz = tz;
                    let mut plx = lx;
                    let mut ply = ly;
                    let mut found_parent = false;
                    while pz > BASE_ZOOM {
                        pz -= 1;
                        plx >>= 1;
                        ply >>= 1;
                        let (ptx, pty) = local_to_tile(pz, plx, ply);
                        let pkey = TileKey {
                            night,
                            z: pz,
                            x: ptx,
                            y: pty,
                        };
                        if let Some(ptile) = tiles.get_cached(pkey) {
                            let scale = 1_i32 << (tz - pz);
                            let sub_x = (lx - (plx << (tz - pz))) as f64;
                            let sub_y = (ly - (ply << (tz - pz))) as f64;
                            let step = TILE_SIZE / scale as f64;
                            self.blit_tile_subrect(
                                &ptile,
                                sub_x * step,
                                sub_y * step,
                                step,
                                step,
                                dst_x0,
                                dst_y0,
                                dst_x1,
                                dst_y1,
                            );
                            found_parent = true;
                            break;
                        }
                    }
                    // Also warm the single base zoom-8 overview tile on first launch.
                    if !found_parent && tz > BASE_ZOOM {
                        let (btx, bty) = local_to_tile(BASE_ZOOM, 0, 0);
                        let _ = tiles.get_or_request(TileKey {
                            night,
                            z: BASE_ZOOM,
                            x: btx,
                            y: bty,
                        });
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_tile_subrect(
        &mut self,
        tile: &DecodedTile,
        src_x: f64,
        src_y: f64,
        src_w: f64,
        src_h: f64,
        dst_x0: i32,
        dst_y0: i32,
        dst_x1: i32,
        dst_y1: i32,
    ) {
        let dw = (dst_x1 - dst_x0).max(1);
        let dh = (dst_y1 - dst_y0).max(1);
        let cx0 = dst_x0.max(0);
        let cy0 = dst_y0.max(0);
        let cx1 = dst_x1.min(self.width as i32);
        let cy1 = dst_y1.min(self.height as i32);
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }

        let tw = tile.width as usize;
        let th = tile.height as usize;
        if tw == 0 || th == 0 {
            return;
        }
        let max_sx = (tw - 1) as i32;
        let max_sy = (th - 1) as i32;

        // Precompute source X indices for the visible span (fast inner scanline loop).
        let span_w = (cx1 - cx0) as usize;
        self.sx_lut.clear();
        if self.sx_lut.capacity() < span_w {
            self.sx_lut.reserve(span_w - self.sx_lut.capacity());
        }
        let inv_dw = src_w / dw as f64;
        for dx in cx0..cx1 {
            let sx = (src_x + (dx - dst_x0) as f64 * inv_dw) as i32;
            self.sx_lut.push(sx.clamp(0, max_sx) as usize);
        }

        let inv_dh = src_h / dh as f64;
        let cw = self.width;
        let sx_lut = &self.sx_lut;
        let pixels = &mut self.pixels;
        for dy in cy0..cy1 {
            let sy = (src_y + (dy - dst_y0) as f64 * inv_dh) as i32;
            let sy_idx = sy.clamp(0, max_sy) as usize;
            let src_row = &tile.pixels[sy_idx * tw..(sy_idx + 1) * tw];
            let dst_row = &mut pixels[dy as usize * cw + cx0 as usize..dy as usize * cw + cx1 as usize];
            for (dst_px, &sx_idx) in dst_row.iter_mut().zip(sx_lut.iter()) {
                *dst_px = src_row[sx_idx];
            }
        }
    }

    /// Draw all visible markers onto the CPU pixel buffer.
    pub fn draw_markers(
        &mut self,
        cam: &Camera,
        data: &MapData,
        enabled_cats: &HashSet<String>,
        collected: &HashSet<String>,
        hide_collected: bool,
        hovered: Option<usize>,
        selected: Option<usize>,
    ) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        let w = self.width as f64;
        let h = self.height as f64;
        let pin_r = if cam.zoom < 11.5 { 4 } else if cam.zoom < 13.0 { 5 } else { 6 };
        let icon_size = (pin_r - 4) as usize;

        // Pass 1: iterate only enabled categories and cull to the viewport
        // before hashing collected keys; draw found pins now and buffer
        // unfound pins so they always paint on top of found ones.
        let (u_min, v_min) = cam.viewport_to_uv(-15.0, -15.0, w, h);
        let (u_max, v_max) = cam.viewport_to_uv(w + 15.0, h + 15.0, w, h);
        let mut unfound = std::mem::take(&mut self.unfound_buf);
        unfound.clear();
        for cat in &data.categories {
            if !enabled_cats.contains(&cat.key) {
                continue;
            }
            let permanent = is_permanent_category(cat);
            let row = icon_row(&cat.key);
            for &idx in &cat.marker_indices {
                if Some(idx) == hovered || Some(idx) == selected {
                    continue;
                }
                let Some(m) = data.markers.get(idx) else {
                    continue;
                };
                if m.u < u_min || m.u > u_max || m.v < v_min || m.v > v_max {
                    continue;
                }
                let (sx, sy) = cam.uv_to_viewport(m.u, m.v, w, h);
                if sx < -14.0 || sy < -14.0 || sx > w + 14.0 || sy > h + 14.0 {
                    continue;
                }
                let cx = sx.round() as i32;
                let cy = sy.round() as i32;
                if collected.contains(&m.key) {
                    // Permanent infrastructure stays visible under Hide Found.
                    if !hide_collected || permanent {
                        self.draw_found_marker(cx, cy, pin_r);
                    }
                } else {
                    unfound.push((cx, cy, row, m.pays_money));
                }
            }
        }
        for &(cx, cy, row, pays_money) in &unfound {
            self.draw_pin(cx, cy, icon_size, row, pays_money);
        }
        self.unfound_buf = unfound;

        // Pass 2: selected and hovered markers always on top with highlight ring.
        for special in [selected, hovered].into_iter().flatten() {
            if let Some(m) = data.markers.get(special) {
                let cat = &data.categories[m.cat_idx];
                let is_found = collected.contains(&m.key);
                if !enabled_cats.contains(&cat.key) {
                    continue;
                }
                if is_found && hide_collected && !is_permanent_category(cat) && Some(special) != selected {
                    continue;
                }
                let (sx, sy) = cam.uv_to_viewport(m.u, m.v, w, h);
                if sx >= -16.0 && sy >= -16.0 && sx <= w + 16.0 && sy <= h + 16.0 {
                    let cx = sx.round() as i32;
                    let cy = sy.round() as i32;
                    if is_found {
                        self.draw_circle_outline(cx, cy, 10, 0x00FF_FFFF);
                        self.draw_found_marker(cx, cy, 8);
                    } else {
                        self.draw_circle_outline(cx, cy, 14, 0x00FF_FFFF);
                        self.draw_pin(cx, cy, 2, icon_row(&cat.key), m.pays_money);
                    }
                }
            }
        }
    }

    #[inline]
    fn set_px(&mut self, x: i32, y: i32, color: u32) {
        if x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
            self.pixels[y as usize * self.width + x as usize] = color;
        }
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, color: u32, alpha: u32) {
        if x < 0 || y < 0 || (x as usize) >= self.width || (y as usize) >= self.height {
            return;
        }
        let idx = y as usize * self.width + x as usize;
        let bg = self.pixels[idx];
        let inv = 255 - alpha;
        let r = (((color >> 16) & 0xFF) * alpha + ((bg >> 16) & 0xFF) * inv) >> 8;
        let g = (((color >> 8) & 0xFF) * alpha + ((bg >> 8) & 0xFF) * inv) >> 8;
        let b = ((color & 0xFF) * alpha + (bg & 0xFF) * inv) >> 8;
        self.pixels[idx] = (r << 16) | (g << 8) | b;
    }

    fn draw_pin(&mut self, cx: i32, cy: i32, size: usize, row: usize, pays_money: bool) {
        icons::blit(&mut self.pixels, self.width, self.height, row, size, cx, cy);
        if pays_money {
            // Green '$' badge on the icon's bottom-right corner.
            let half = icons::SIZES[size] as i32 / 2;
            let (cx, cy) = (cx + half - 2, cy + half - 2);
            for dy in -5i32..=5 {
                for dx in -5i32..=5 {
                    let d2 = dx * dx + dy * dy;
                    if d2 <= 16 {
                        self.set_px(cx + dx, cy + dy, 0x0021_9653);
                    } else if d2 <= 25 {
                        self.set_px(cx + dx, cy + dy, 0x0008_0A0F);
                    }
                }
            }
            let fg = 0x00FF_FFFF;
            const DOLLAR: [u8; 7] = [
                0b00100, // ..#..
                0b01111, // .####
                0b10100, // #.#..
                0b01110, // .###.
                0b00101, // ..#.#
                0b11110, // ####.
                0b00100, // ..#..
            ];
            for (row, &bits) in DOLLAR.iter().enumerate() {
                let dy = row as i32 - 3;
                for col in 0..5 {
                    if (bits & (1 << (4 - col))) != 0 {
                        self.set_px(cx + col - 2, cy + dy, fg);
                    }
                }
            }
        }
    }

    fn draw_found_marker(&mut self, cx: i32, cy: i32, r: i32) {
        let outer = r + 1;
        let outer2 = outer * outer;
        let r2 = r * r;
        for dy in -outer..=outer {
            for dx in -outer..=outer {
                let d2 = dx * dx + dy * dy;
                if d2 <= r2 {
                    self.blend_px(cx + dx, cy + dy, 0x0024_7A4B, 175);
                } else if d2 <= outer2 {
                    self.blend_px(cx + dx, cy + dy, 0x000E_141B, 200);
                }
            }
        }
        // Tiny crisp white checkmark inside.
        for &(dx, dy) in &[(-3, 0), (-2, 1), (-1, 2), (0, 1), (1, 0), (2, -1), (3, -2)] {
            self.set_px(cx + dx, cy + dy, 0x00E8_FFF0);
            self.set_px(cx + dx, cy + dy + 1, 0x00E8_FFF0);
        }
    }

    fn draw_circle_outline(&mut self, cx: i32, cy: i32, r: i32, color: u32) {
        let outer2 = (r + 1) * (r + 1);
        let inner2 = (r - 1) * (r - 1);
        for dy in -(r + 1)..=(r + 1) {
            for dx in -(r + 1)..=(r + 1) {
                let d2 = dx * dx + dy * dy;
                if d2 <= outer2 && d2 >= inner2 {
                    self.set_px(cx + dx, cy + dy, color);
                }
            }
        }
    }

    fn draw_line_px(&mut self, a: (f64, f64), b: (f64, f64), color: u32) {
        // Clip to the canvas first (Liang-Barsky): route and trail segments
        // can span tens of thousands of off-screen pixels at high zoom, and
        // stepping through all of them every repaint is wasted work.
        let (minx, miny) = (-1.0f64, -1.0f64);
        let (maxx, maxy) = (self.width as f64, self.height as f64);
        let dx = b.0 - a.0;
        let dy = b.1 - a.1;
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        for (p, q) in [(-dx, a.0 - minx), (dx, maxx - a.0), (-dy, a.1 - miny), (dy, maxy - a.1)] {
            if p == 0.0 {
                if q < 0.0 {
                    return;
                }
            } else {
                let r = q / p;
                if p < 0.0 {
                    if r > t1 {
                        return;
                    }
                    if r > t0 {
                        t0 = r;
                    }
                } else {
                    if r < t0 {
                        return;
                    }
                    if r < t1 {
                        t1 = r;
                    }
                }
            }
        }
        let (ax, ay) = (a.0 + dx * t0, a.1 + dy * t0);
        let (bx, by) = (a.0 + dx * t1, a.1 + dy * t1);
        let a = (ax, ay);
        let b = (bx, by);
        let dist = (b.0 - a.0).hypot(b.1 - a.1);
        let steps = (dist.ceil() as usize).max(1);
        for i in 0..=steps {
            let t = i as f64 / steps as f64;
            let x = (a.0 + (b.0 - a.0) * t).round() as i32;
            let y = (a.1 + (b.1 - a.1) * t).round() as i32;
            // 2x2 block so the trail reads at low zoom.
            self.set_px(x, y, color);
            self.set_px(x + 1, y, color);
            self.set_px(x, y + 1, color);
            self.set_px(x + 1, y + 1, color);
        }
    }

    fn draw_polyline_uv_iter(
        &mut self,
        cam: &Camera,
        pts: impl IntoIterator<Item = (f64, f64)>,
        color: u32,
    ) {
        let w = self.width as f64;
        let h = self.height as f64;
        let mut prev: Option<(f64, f64)> = None;
        for (u, v) in pts {
            let cur = cam.uv_to_viewport(u, v, w, h);
            if let Some(p) = prev {
                self.draw_line_px(p, cur, color);
            }
            prev = Some(cur);
        }
    }

    /// Draw a polyline through normalized (u, v) points on the CPU pixel buffer.
    #[allow(dead_code)]
    pub fn draw_polyline_uv(&mut self, cam: &Camera, pts: &[(f64, f64)], color: u32) {
        self.draw_polyline_uv_iter(cam, pts.iter().copied(), color);
    }

    /// Draw the 250-point player breadcrumb trail (cyan line).
    pub fn draw_trail(&mut self, cam: &Camera, trail: &PlayerTrail) {
        if trail.len() < 2 {
            return;
        }
        self.draw_polyline_uv_iter(cam, trail.points().iter().copied(), 0x0038_BDF8);
    }

    /// Draw user pins (magenta diamonds) joined in order by the route line.
    pub fn draw_custom_pins(&mut self, cam: &Camera, pins: &[CustomPin]) {
        if pins.is_empty() {
            return;
        }
        let w = self.width as f64;
        let h = self.height as f64;
        if pins.len() > 1 {
            self.draw_polyline_uv_iter(cam, pins.iter().map(|p| (p.u, p.v)), 0x00E8_79F9);
        }
        for p in pins {
            let (sx, sy) = cam.uv_to_viewport(p.u, p.v, w, h);
            if sx < -14.0 || sy < -14.0 || sx > w + 14.0 || sy > h + 14.0 {
                continue;
            }
            let cx = sx.round() as i32;
            let cy = sy.round() as i32;
            for dy in -8i32..=8 {
                for dx in -8i32..=8 {
                    let d = dx.abs() + dy.abs();
                    if d <= 6 {
                        self.set_px(cx + dx, cy + dy, 0x00E8_79F9);
                    } else if d <= 8 {
                        self.set_px(cx + dx, cy + dy, 0x0010_141C);
                    }
                }
            }
            self.set_px(cx, cy, 0x00FF_FFFF);
        }
    }

    /// Draw live player position dot + directional facing arrow on top of map markers.
    pub fn draw_player(&mut self, cam: &Camera, p: &LivePlayer) {
        let w = self.width as f64;
        let h = self.height as f64;
        let (sx, sy) = cam.uv_to_viewport(p.u, p.v, w, h);
        if sx < -24.0 || sy < -24.0 || sx > w + 24.0 || sy > h + 24.0 {
            return;
        }
        let cx = sx.round() as i32;
        let cy = sy.round() as i32;

        // Soft translucent radar halo
        for dy in -15..=15 {
            for dx in -15..=15 {
                let d2 = dx * dx + dy * dy;
                if d2 <= 15 * 15 && d2 > 8 * 8 {
                    self.blend_px(cx + dx, cy + dy, 0x0038_BDF8, 70);
                }
            }
        }

        // Directional nose triangle (screen Y goes down, game Y goes north)
        let dir_x = p.fwd_x;
        let dir_y = -p.fwd_y;
        let perp_x = -dir_y;
        let perp_y = dir_x;
        let tip = (sx + dir_x * 16.0, sy + dir_y * 16.0);
        let left = (sx + dir_x * 5.0 + perp_x * 6.5, sy + dir_y * 5.0 + perp_y * 6.5);
        let right = (sx + dir_x * 5.0 - perp_x * 6.5, sy + dir_y * 5.0 - perp_y * 6.5);
        self.fill_triangle(tip, left, right, 0x00FF_FFFF);

        // Core player dot: dark outline -> white ring -> bright cyan-blue center
        for dy in -8..=8 {
            for dx in -8..=8 {
                let d2 = dx * dx + dy * dy;
                if d2 <= 25 {
                    self.set_px(cx + dx, cy + dy, 0x000E_A5E9);
                } else if d2 <= 49 {
                    self.set_px(cx + dx, cy + dy, 0x00FF_FFFF);
                } else if d2 <= 64 {
                    self.set_px(cx + dx, cy + dy, 0x000B_101A);
                }
            }
        }
    }

    /// Draw the destination pin for a waypoint sent to the game: teal head
    /// with a white center and a stem pointing at the exact spot.
    pub fn draw_waypoint(&mut self, cam: &Camera, gx: f64, gy: f64, pin_r: i32) {
        let w = self.width as f64;
        let h = self.height as f64;
        let (u, v) = game_to_uv(gx, gy);
        let (sx, sy) = cam.uv_to_viewport(u, v, w, h);
        if sx < -32.0 || sy < -32.0 || sx > w + 32.0 || sy > h + 32.0 {
            return;
        }
        let cx = sx.round() as i32;
        let cy = sy.round() as i32;
        let r = pin_r.max(4);
        let stem_tip_y = cy + (r as f64 * 1.8).round() as i32;
        self.fill_triangle(
            (cx as f64 - r as f64 * 0.45, cy as f64 + r as f64 * 0.5),
            (cx as f64 + r as f64 * 0.45, cy as f64 + r as f64 * 0.5),
            (cx as f64, stem_tip_y as f64),
            0x002E_E6C8,
        );
        let outer = r + 2;
        let outer2 = outer * outer;
        let r2 = r * r;
        let inner = (r / 3).max(1);
        let inner2 = inner * inner;
        for dy in -outer..=outer {
            for dx in -outer..=outer {
                let d2 = dx * dx + dy * dy;
                if d2 <= inner2 {
                    self.set_px(cx + dx, cy + dy, 0x00FF_FFFF);
                } else if d2 <= r2 {
                    self.set_px(cx + dx, cy + dy, 0x002E_E6C8);
                } else if d2 <= outer2 {
                    self.set_px(cx + dx, cy + dy, 0x000B_101A);
                }
            }
        }
    }

    fn fill_triangle(&mut self, a: (f64, f64), b: (f64, f64), c: (f64, f64), color: u32) {
        let min_x = a.0.min(b.0).min(c.0).floor() as i32;
        let max_x = a.0.max(b.0).max(c.0).ceil() as i32;
        let min_y = a.1.min(b.1).min(c.1).floor() as i32;
        let max_y = a.1.max(b.1).max(c.1).ceil() as i32;
        let edge = |p0: (f64, f64), p1: (f64, f64), px: f64, py: f64| -> f64 {
            (px - p0.0) * (p1.1 - p0.1) - (py - p0.1) * (p1.0 - p0.0)
        };
        let area = edge(a, b, c.0, c.1);
        if area.abs() < 1e-4 {
            return;
        }
        let sign = area.signum();
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let px = x as f64 + 0.5;
                let py = y as f64 + 0.5;
                if edge(a, b, px, py) * sign >= 0.0
                    && edge(b, c, px, py) * sign >= 0.0
                    && edge(c, a, px, py) * sign >= 0.0
                {
                    self.set_px(x, y, color);
                }
            }
        }
    }
}

/// Convert 0x00RRGGBB to Win32 COLORREF (0x00BBGGRR).
#[inline]
pub const fn rgb_to_colorref(rgb: u32) -> u32 {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    (b << 16) | (g << 8) | r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_dst_rects_partition_without_overlap_or_gaps() {
        // At fractional zooms (11.6, 12.8, 14.6 were reported flickering) adjacent
        // tile rects must share edges exactly: right edge of lx == left edge of
        // lx+1, and likewise vertically, for every tile row/column.
        for zoom in [8.5, 11.0, 11.6, 12.8, 14.6, 16.5, 17.0] {
            let cam = Camera { center_u: 0.529_68, center_v: 0.703_80, zoom };
            let tz = (zoom.round() as u32).clamp(BASE_ZOOM, 17);
            let ts = 1_i32 << (tz - BASE_ZOOM);
            let wp = cam.world_pixels();
            for &(w, h) in &[(3840.0, 2160.0), (1280.0, 800.0), (801.0, 601.0)] {
                for lx in 0..ts - 1 {
                    let a = tile_dst_rect(lx, 0, ts, wp, cam.center_u, cam.center_v, w, h);
                    let b = tile_dst_rect(lx + 1, 0, ts, wp, cam.center_u, cam.center_v, w, h);
                    assert_eq!(a.2, b.0, "x seam at zoom {zoom} lx {lx} size {w}x{h}");
                    assert!(a.2 > a.0, "positive width at zoom {zoom} lx {lx}");
                }
                for ly in 0..ts - 1 {
                    let a = tile_dst_rect(0, ly, ts, wp, cam.center_u, cam.center_v, w, h);
                    let b = tile_dst_rect(0, ly + 1, ts, wp, cam.center_u, cam.center_v, w, h);
                    assert_eq!(a.3, b.1, "y seam at zoom {zoom} ly {ly} size {w}x{h}");
                    assert!(a.3 > a.1, "positive height at zoom {zoom} ly {ly}");
                }
            }
        }
    }

    #[test]
    fn cash_pin_draws_dollar_badge_on_icon_corner() {
        let mut c = PixelCanvas::new();
        c.resize(40, 40);
        // 24px icon at (16,16): badge centred at (26,26), '$' centre pixel is white.
        c.draw_pin(16, 16, 2, icon_row("bank"), true);
        assert_eq!(c.pixels[26 * 40 + 26], 0x00FF_FFFF);
        c.pixels.fill(0);
        c.draw_pin(16, 16, 2, icon_row("bank"), false);
        assert_eq!(c.pixels[26 * 40 + 26], 0);
    }

    fn one_marker_data(key: &str, group: &str) -> MapData {
        use crate::data::{Category, Marker};
        MapData {
            categories: vec![Category {
                key: key.into(),
                name: key.into(),
                group: group.into(),
                collectible: group == "Collectibles",
                pays_money: false,
                reward: "",
                unlock_note: "",
                color_rgb: 0xFF0000,
                marker_indices: vec![0],
            }],
            markers: vec![Marker {
                key: "m1".into(),
                cat_idx: 0,
                name: "M1".into(),
                area: String::new(),
                desc: String::new(),
                screenshot: String::new(),
                rng_warning: false,
                pays_money: false,
                game_x: 0.0,
                game_y: 0.0,
                u: 0.5,
                v: 0.5,
            }],
            warning: None,
            key_aliases: std::collections::HashMap::new(),
            qa: Default::default(),
        }
    }

    #[test]
    fn hide_found_keeps_permanent_markers_visible_but_hides_collectibles() {
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0 };
        let collected: HashSet<String> = HashSet::from(["m1".into()]);
        let enabled = |k: &str| HashSet::from([k.to_string()]);

        // Collectible found marker is hidden.
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        let data = one_marker_data("card", "Collectibles");
        c.draw_markers(&cam, &data, &enabled("card"), &collected, true, None, None);
        assert_eq!(c.pixels[32 * 64 + 32], DAY_BG);

        // Permanent (Places) found marker stays visible as a found pin.
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        let data = one_marker_data("safehouse", "Places");
        c.draw_markers(&cam, &data, &enabled("safehouse"), &collected, true, None, None);
        assert_ne!(c.pixels[32 * 64 + 32], DAY_BG);
    }

    #[test]
    fn trail_and_custom_pins_draw_on_canvas() {
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0 };
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        let mut trail = PlayerTrail::default();
        assert!(trail.record(0.5, 0.5));
        assert!(trail.record(0.51, 0.5));
        c.draw_trail(&cam, &trail);
        assert_eq!(c.pixels[32 * 64 + 32], 0x0038_BDF8);

        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        c.draw_custom_pins(&cam, &[CustomPin { u: 0.5, v: 0.5, label: "Pin 1".into() }]);
        assert_eq!(c.pixels[32 * 64 + 32], 0x00FF_FFFF); // white diamond center
        assert_eq!(c.pixels[32 * 64 + 35], 0x00E8_79F9); // magenta diamond body
    }

    #[test]
    fn draw_player_renders_cyan_core_at_player_position() {
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0 };
        let p = LivePlayer {
            x: -1937.0,
            y: -5433.0,
            z: 3.0,
            fwd_x: 0.0,
            fwd_y: 1.0,
            u: 0.5,
            v: 0.5,
        };
        c.draw_player(&cam, &p);
        assert_eq!(c.pixels[32 * 64 + 32], 0x000E_A5E9);
    }

    #[test]
    fn draw_waypoint_renders_teal_pin_at_game_coords() {
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0 };
        let (gx, gy) = crate::coords::uv_to_game(0.5, 0.5);
        c.draw_waypoint(&cam, gx, gy, 9);
        assert_eq!(c.pixels[32 * 64 + 32], 0x00FF_FFFF); // white center
        assert_eq!(c.pixels[38 * 64 + 32], 0x002E_E6C8); // teal head below center
    }

    #[test]
    fn clipped_line_stops_at_its_real_endpoint() {
        let mut c = PixelCanvas::new();
        c.resize(100, 50);
        c.draw_line_px((-100.0, 25.0), (20.0, 25.0), 0x00FF_0000);
        assert_eq!(c.pixels[25 * 100 + 10], 0x00FF_0000);
        assert_eq!(c.pixels[25 * 100 + 50], DAY_BG);
        assert_eq!(c.pixels[25 * 100 + 99], DAY_BG);
    }

    #[test]
    fn canvas_shrink_releases_oversized_buffer() {
        let mut c = PixelCanvas::new();
        c.resize(2000, 2000);
        assert!(c.pixels.capacity() >= 2000 * 2000);
        c.resize(64, 64);
        assert_eq!(c.pixels.len(), 64 * 64);
        assert!(
            c.pixels.capacity() < 2000 * 2000,
            "capacity {} should shrink back down",
            c.pixels.capacity()
        );
    }

    #[test]
    fn draw_markers_handles_zero_canvas_and_culls_disabled_or_offscreen() {
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0 };
        let empty = HashSet::new();
        let data = one_marker_data("card", "Collectibles");

        // Zero-sized canvas must not panic or draw.
        let mut zero = PixelCanvas::new();
        zero.draw_markers(&cam, &data, &HashSet::from(["card".into()]), &empty, false, None, None);
        assert!(zero.pixels.is_empty());

        // Disabled category is skipped.
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        c.draw_markers(&cam, &data, &empty, &empty, false, None, None);
        assert_eq!(c.pixels[32 * 64 + 32], DAY_BG);

        // Off-screen marker is culled.
        let mut offscreen = one_marker_data("card", "Collectibles");
        offscreen.markers[0].u = 0.0;
        offscreen.markers[0].v = 0.0;
        c.draw_markers(&cam, &offscreen, &HashSet::from(["card".into()]), &empty, false, None, None);
        assert_eq!(c.pixels[32 * 64 + 32], DAY_BG);
    }

    #[test]
    fn draw_markers_paints_unfound_pin_above_found_marker() {
        use crate::data::{Category, Marker};
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 13.0 };
        let mk = |key: &str| Marker {
            key: key.into(),
            cat_idx: 0,
            name: key.into(),
            area: String::new(),
            desc: String::new(),
            screenshot: String::new(),
            rng_warning: false,
            pays_money: false,
            game_x: 0.0,
            game_y: 0.0,
            u: 0.5,
            v: 0.5,
        };
        let data = MapData {
            categories: vec![Category {
                key: "card".into(),
                name: "Cards".into(),
                group: "Collectibles".into(),
                collectible: true,
                pays_money: false,
                reward: "",
                unlock_note: "",
                color_rgb: 0xFF0000,
                marker_indices: vec![0, 1],
            }],
            // Unfound marker listed first, found marker listed second; unfound must still win.
            markers: vec![mk("unfound"), mk("found")],
            warning: None,
            qa: Default::default(),
            key_aliases: std::collections::HashMap::new(),
        };
        let enabled = HashSet::from(["card".into()]);
        let collected = HashSet::from(["found".into()]);

        let mut both = PixelCanvas::new();
        both.resize(64, 64);
        both.draw_markers(&cam, &data, &enabled, &collected, false, None, None);

        let mut unfound_only = PixelCanvas::new();
        unfound_only.resize(64, 64);
        unfound_only.draw_pin(32, 32, 2, icon_row("card"), false);
        assert_eq!(both.pixels[32 * 64 + 32], unfound_only.pixels[32 * 64 + 32]);
    }
}
