//! Pure CPU pixel buffer renderer for map tiles + markers, plus GDI helpers.
//! Zero OpenGL/DX12/Vulkan/WebView2 -> 0 MB Dedicated GPU VRAM.

use crate::coords::{local_to_tile, Camera, BASE_ZOOM, TILE_SIZE};
use crate::data::MapData;
use crate::live::LivePlayer;
use crate::tiles::{DecodedTile, TileKey, TileManager};
use std::collections::HashSet;

pub const DAY_BG: u32 = 0x0054_9CB4;
pub const NIGHT_BG: u32 = 0x0027_2962;

pub struct PixelCanvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
}

impl PixelCanvas {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            pixels: Vec::new(),
        }
    }

    pub fn resize(&mut self, w: usize, h: usize) {
        if self.width != w || self.height != h {
            self.width = w;
            self.height = h;
            self.pixels.resize(w.saturating_mul(h), DAY_BG);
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

        for ly in ly_min..=ly_max {
            for lx in lx_min..=lx_max {
                let (tx, ty) = local_to_tile(tz, lx, ly);
                let key = TileKey {
                    night,
                    z: tz,
                    x: tx,
                    y: ty,
                };

                let dst_x0 = ((lx as f64 / tiles_per_side as f64 - cam.center_u) * wp
                    + w as f64 * 0.5)
                    .floor() as i32;
                let dst_y0 = ((ly as f64 / tiles_per_side as f64 - cam.center_v) * wp
                    + h as f64 * 0.5)
                    .floor() as i32;
                let dst_x1 = (((lx + 1) as f64 / tiles_per_side as f64 - cam.center_u) * wp
                    + w as f64 * 0.5)
                    .ceil() as i32;
                let dst_y1 = (((ly + 1) as f64 / tiles_per_side as f64 - cam.center_v) * wp
                    + h as f64 * 0.5)
                    .ceil() as i32;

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
        let mut sx_lut: Vec<usize> = Vec::with_capacity(span_w);
        let inv_dw = src_w / dw as f64;
        for dx in cx0..cx1 {
            let sx = (src_x + (dx - dst_x0) as f64 * inv_dw) as i32;
            sx_lut.push(sx.clamp(0, max_sx) as usize);
        }

        let inv_dh = src_h / dh as f64;
        let cw = self.width;
        for dy in cy0..cy1 {
            let sy = (src_y + (dy - dst_y0) as f64 * inv_dh) as i32;
            let sy_idx = sy.clamp(0, max_sy) as usize;
            let src_row = &tile.pixels[sy_idx * tw..(sy_idx + 1) * tw];
            let dst_row = &mut self.pixels[dy as usize * cw + cx0 as usize..dy as usize * cw + cx1 as usize];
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
        let w = self.width as f64;
        let h = self.height as f64;
        let pin_r = if cam.zoom < 11.5 { 4 } else if cam.zoom < 13.0 { 5 } else { 6 };

        // Pass 1: regular markers (collected first, then uncollected on top).
        for pass_uncollected in [false, true] {
            for (idx, m) in data.markers.iter().enumerate() {
                if Some(idx) == hovered || Some(idx) == selected {
                    continue;
                }
                let cat = &data.categories[m.cat_idx];
                if !enabled_cats.contains(&cat.key) {
                    continue;
                }
                let is_found = collected.contains(&m.key);
                if is_found && hide_collected {
                    continue;
                }
                if is_found == pass_uncollected {
                    continue;
                }

                let (sx, sy) = cam.uv_to_viewport(m.u, m.v, w, h);
                if sx < -14.0 || sy < -14.0 || sx > w + 14.0 || sy > h + 14.0 {
                    continue;
                }
                if is_found {
                    self.draw_found_marker(sx.round() as i32, sy.round() as i32, pin_r);
                } else {
                    let r = if m.pays_money { pin_r.max(5) } else { pin_r };
                    self.draw_pin(sx.round() as i32, sy.round() as i32, r, cat.color_rgb, false, m.pays_money);
                }
            }
        }

        // Pass 2: selected and hovered markers always on top with highlight ring.
        for special in [selected, hovered].into_iter().flatten() {
            if let Some(m) = data.markers.get(special) {
                let cat = &data.categories[m.cat_idx];
                let is_found = collected.contains(&m.key);
                let (sx, sy) = cam.uv_to_viewport(m.u, m.v, w, h);
                if sx >= -16.0 && sy >= -16.0 && sx <= w + 16.0 && sy <= h + 16.0 {
                    let cx = sx.round() as i32;
                    let cy = sy.round() as i32;
                    self.draw_circle_outline(cx, cy, 10, 0x00FF_FFFF);
                    if is_found {
                        self.draw_found_marker(cx, cy, 8);
                    } else {
                        self.draw_pin(cx, cy, 8, cat.color_rgb, true, m.pays_money);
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

    fn draw_pin(&mut self, cx: i32, cy: i32, r: i32, color: u32, bright_ring: bool, pays_money: bool) {
        let outer = r + 2;
        let outer2 = outer * outer;
        let r2 = r * r;
        let border = if bright_ring { 0x00FF_FFFF } else { 0x0010_141C };
        for dy in -outer..=outer {
            for dx in -outer..=outer {
                let d2 = dx * dx + dy * dy;
                if d2 <= r2 {
                    self.set_px(cx + dx, cy + dy, color);
                } else if d2 <= outer2 {
                    self.set_px(cx + dx, cy + dy, border);
                }
            }
        }
        if pays_money {
            // High-contrast 5x7 '$' glyph centered in the pin.
            let luma = (((color >> 16) & 0xFF) * 299
                + ((color >> 8) & 0xFF) * 587
                + (color & 0xFF) * 114)
                / 1000;
            let fg = if luma > 145 { 0x000E_131C } else { 0x00FF_FFFF };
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
        } else {
            // Subtle specular center dot so overlapping pins remain crisp.
            self.set_px(cx - 1, cy - 1, 0x00FF_FFFF);
            self.set_px(cx, cy - 1, 0x00FF_FFFF);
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
    fn cash_pin_draws_contrasting_dollar_glyph() {
        let mut c = PixelCanvas::new();
        c.resize(32, 32);
        // Light gold cash pin -> dark '$' center pixel
        c.draw_pin(16, 16, 6, 0x00FF_D166, false, true);
        assert_eq!(c.pixels[16 * 32 + 16], 0x000E_131C);
        // Dark magenta cash pin -> white '$' center pixel
        c.draw_pin(16, 16, 6, 0x00F7_2585, false, true);
        assert_eq!(c.pixels[16 * 32 + 16], 0x00FF_FFFF);
        // Non-cash pin keeps pin fill at exact center
        c.draw_pin(16, 16, 6, 0x0006_D6A0, false, false);
        assert_eq!(c.pixels[16 * 32 + 16], 0x0006_D6A0);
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
}
