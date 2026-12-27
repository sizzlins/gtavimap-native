//! Pure CPU pixel buffer renderer for map tiles + markers, plus GDI helpers.
//! Zero OpenGL/DX12/Vulkan/WebView2 -> 0 MB Dedicated GPU VRAM.

use crate::coords::{game_to_uv, local_to_tile, Camera, BASE_ZOOM, MAX_TILE_ZOOM, TILE_SIZE};
use crate::coords::PlayerTrail;
use crate::data::{is_permanent_category, CustomPin, MapData, SpawnMode};
use crate::icons::{self, icon_row};
use crate::live::LivePlayer;
use crate::tiles::{DecodedTile, TileKey, TileManager};
use std::collections::HashSet;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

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

const FOUND_OUTLINE_COLOR: u32 = 0x0024_7A4B;

struct PlannedTile {
    lx: i32,
    ly: i32,
    blit: Option<(Arc<DecodedTile>, f64, f64, f64, f64)>,
}

pub struct PixelCanvas {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u32>,
    sx_lut: Vec<usize>,
    sx_w_lut: Vec<u32>,
    row_tmp: Vec<u32>,
    tile_plan: Vec<PlannedTile>,
    unfound_buf: Vec<(i32, i32, usize, bool, SpawnMode)>,
    /// North-up oversized tile buffer used only while compass rotation is on.
    rot_canvas: Option<Box<PixelCanvas>>,
}

impl PixelCanvas {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            pixels: Vec::new(),
            sx_lut: Vec::new(),
            sx_w_lut: Vec::new(),
            row_tmp: Vec::new(),
            tile_plan: Vec::new(),
            unfound_buf: Vec::new(),
            rot_canvas: None,
        }
    }

    pub fn resize(&mut self, w: usize, h: usize) {
        if self.width != w || self.height != h {
            self.width = w;
            self.height = h;
            self.pixels.resize(w.saturating_mul(h), DAY_BG);
            // Release excess pixel buffer promptly when un-maximizing or shrinking.
            if self.pixels.capacity() > self.pixels.len().saturating_add(self.pixels.len() / 4) {
                self.pixels.shrink_to_fit();
            }
        }
    }

    /// Release pixel and scratch buffers when minimized or idle in the background.
    pub fn release_scratch(&mut self) {
        self.width = 0;
        self.height = 0;
        self.pixels = Vec::new();
        self.sx_lut = Vec::new();
        self.sx_w_lut = Vec::new();
        self.row_tmp = Vec::new();
        self.tile_plan = Vec::new();
        self.unfound_buf = Vec::new();
        self.rot_canvas = None;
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
        if !cam.rotation.is_finite() || cam.rotation.abs() < 1e-9 {
            // Release the oversized scratch buffer as soon as rotation is turned off.
            self.rot_canvas = None;
            self.draw_tiles_north_up(cam, tiles, night, None);
            return;
        }
        let bg = if night { NIGHT_BG } else { DAY_BG };
        // The resampler writes every destination pixel, including the background.
        // The rotated viewport's corners sit on a circle of radius hypot(w, h) / 2.
        // Render that bounding square north-up, then bilinearly resample it.
        let side = ((w as f64).hypot(h as f64)).ceil() as usize + 2;
        let north = Camera { rotation: 0.0, ..*cam };
        let clip = RotatedViewClip::new(w as f64, h as f64, cam.rotation);
        let mut scratch = self
            .rot_canvas
            .take()
            .unwrap_or_else(|| Box::new(PixelCanvas::new()));
        scratch.resize(side, side);
        scratch.draw_tiles_north_up(&north, tiles, night, Some(clip));
        resample_rotated(
            &mut self.pixels,
            w,
            h,
            &scratch.pixels,
            side,
            cam.rotation,
            bg,
        );
        self.rot_canvas = Some(scratch);
    }

    fn draw_tiles_north_up(
        &mut self,
        cam: &Camera,
        tiles: &TileManager,
        night: bool,
        rotated_clip: Option<RotatedViewClip>,
    ) {
        let w = self.width;
        let h = self.height;
        let bg = if night { NIGHT_BG } else { DAY_BG };

        let tz = (cam.zoom.round() as u32).clamp(BASE_ZOOM, MAX_TILE_ZOOM);
        let tiles_per_side = 1_i32 << (tz - BASE_ZOOM);
        let wp = cam.world_pixels();
        let tile_screen_px = wp / (tiles_per_side as f64);
        if tile_screen_px <= 1.0 {
            self.fill(bg);
            return;
        }

        let (u0, v0) = cam.viewport_to_uv(0.0, 0.0, w as f64, h as f64);
        let (u1, v1) = cam.viewport_to_uv(w as f64, h as f64, w as f64, h as f64);

        // Adjacent tile rects share their floored edges. Inside the map, every
        // sampled pixel is covered by a tile or a missing-tile fill below.
        // At the world edges keep the full clear for the uncovered margins.
        let mut cleared = !(u0 > 0.0 && v0 > 0.0 && u1 < 1.0 && v1 < 1.0);
        if cleared {
            self.fill(bg);
        }

        let lx_min = ((u0 * tiles_per_side as f64).floor() as i32).max(0);
        let ly_min = ((v0 * tiles_per_side as f64).floor() as i32).max(0);
        let lx_max = ((u1 * tiles_per_side as f64).floor() as i32).min(tiles_per_side - 1);
        let ly_max = ((v1 * tiles_per_side as f64).floor() as i32).min(tiles_per_side - 1);

        // Keep the whole visible set resident (that is what stopped the
        // flicker), but let the cache shrink back down with the view
        // instead of holding the largest working set ever needed. Rotated views
        // skip tiles outside the rotated viewport, so only count those.
        let visible = visible_tile_count(
            lx_min,
            lx_max,
            ly_min,
            ly_max,
            rotated_clip,
            tiles_per_side,
            tile_screen_px,
            wp,
            cam.center_u,
            cam.center_v,
        );
        // Resolve every visible tile and fallback under one cache lock, then drop
        // the lock before CPU blitting so tile worker threads are never blocked.
        let mut plan = std::mem::take(&mut self.tile_plan);
        plan.clear();
        tiles.with_batch(visible, |batch| {
            let mut need_base = false;
            for ly in ly_min..=ly_max {
                for lx in lx_min..=lx_max {
                    if let Some(clip) = rotated_clip {
                        // Skip tiles in the north-up square's corners that the rotated view never samples.
                        if !clip.tile_hits(
                            lx,
                            ly,
                            tiles_per_side,
                            tile_screen_px,
                            wp,
                            cam.center_u,
                            cam.center_v,
                        ) {
                            continue;
                        }
                    }
                    let (tx, ty) = local_to_tile(tz, lx, ly);
                    let key = TileKey {
                        night,
                        z: tz,
                        x: tx,
                        y: ty,
                    };
                    let blit = if let Some(tile) = batch.get_or_request(key) {
                        Some((tile, 0.0, 0.0, TILE_SIZE, TILE_SIZE))
                    } else {
                        // Walk up ancestor tiles so zooming stays smooth while new tiles download.
                        let mut pz = tz;
                        let mut plx = lx;
                        let mut ply = ly;
                        let mut parent = None;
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
                            if let Some(ptile) = batch.get_cached(pkey) {
                                let scale = 1_i32 << (tz - pz);
                                let sub_x = (lx - (plx << (tz - pz))) as f64;
                                let sub_y = (ly - (ply << (tz - pz))) as f64;
                                let step = TILE_SIZE / scale as f64;
                                parent = Some((ptile, sub_x * step, sub_y * step, step, step));
                                break;
                            }
                        }
                        if parent.is_none() && tz > BASE_ZOOM {
                            need_base = true;
                        }
                        parent
                    };
                    plan.push(PlannedTile { lx, ly, blit });
                }
            }
            // Queue the zoom-8 overview tile last so it lands at the front of the LIFO fetch queue.
            if need_base {
                let (btx, bty) = local_to_tile(BASE_ZOOM, 0, 0);
                let _ = batch.get_or_request(TileKey {
                    night,
                    z: BASE_ZOOM,
                    x: btx,
                    y: bty,
                });
            }
        });

        for entry in &plan {
            let (dst_x0, dst_y0, dst_x1, dst_y1) = tile_dst_rect(
                entry.lx,
                entry.ly,
                tiles_per_side,
                wp,
                cam.center_u,
                cam.center_v,
                w as f64,
                h as f64,
            );
            if let Some((tile, sx, sy, sw, sh)) = &entry.blit {
                self.blit_tile_subrect(tile, *sx, *sy, *sw, *sh, dst_x0, dst_y0, dst_x1, dst_y1);
            } else {
                // If even the first tile is missing, one contiguous fill
                // is cheaper on a cold cache. Nothing has been drawn yet.
                if !cleared && entry.lx == lx_min && entry.ly == ly_min {
                    self.fill(bg);
                    cleared = true;
                }
                if !cleared {
                    let x0 = dst_x0.clamp(0, w as i32) as usize;
                    let x1 = dst_x1.clamp(0, w as i32) as usize;
                    for y in dst_y0.max(0)..dst_y1.min(h as i32) {
                        let row = y as usize * w;
                        self.pixels[row + x0..row + x1].fill(bg);
                    }
                }
            }
        }
        // Drop Arc<DecodedTile> refs right away so LRU eviction frees memory promptly.
        plan.clear();
        self.tile_plan = plan;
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
        if dw as f64 > src_w || dh as f64 > src_h {
            self.blit_tile_magnified(
                tile, src_x, src_y, src_w, src_h, dst_x0, dst_y0, dst_x1, dst_y1, cx0, cy0, cx1, cy1,
            );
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

    /// Bilinearly magnify a tile region shown larger than its source pixels
    /// (overzoomed past the last native tile level). Vertical blending runs once
    /// per source column into a scratch row, so the inner loop does one blend per
    /// output pixel instead of three.
    #[allow(clippy::too_many_arguments)]
    fn blit_tile_magnified(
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
        cx0: i32,
        cy0: i32,
        cx1: i32,
        cy1: i32,
    ) {
        let dw = (dst_x1 - dst_x0).max(1);
        let dh = (dst_y1 - dst_y0).max(1);
        let tw = tile.width as usize;
        let th = tile.height as usize;
        let max_sx = tw - 1;
        let max_sy = th - 1;
        let inv_dw = src_w / dw as f64;
        let inv_dh = src_h / dh as f64;

        let span_w = (cx1 - cx0) as usize;
        self.sx_lut.clear();
        self.sx_w_lut.clear();
        if self.sx_lut.capacity() < span_w {
            self.sx_lut.reserve(span_w - self.sx_lut.capacity());
        }
        if self.sx_w_lut.capacity() < span_w {
            self.sx_w_lut.reserve(span_w - self.sx_w_lut.capacity());
        }
        for dx in cx0..cx1 {
            // Map destination pixel centres onto source pixel centres so native
            // 1:1 scale lands exactly on source pixels.
            let s = src_x + (dx - dst_x0) as f64 * inv_dw + 0.5 * inv_dw - 0.5;
            if s <= 0.0 {
                self.sx_lut.push(0);
                self.sx_w_lut.push(0);
            } else if s >= max_sx as f64 {
                self.sx_lut.push(max_sx);
                self.sx_w_lut.push(0);
            } else {
                let i = s.floor() as usize;
                self.sx_lut.push(i);
                self.sx_w_lut.push(((s - i as f64) * 256.0).round() as u32);
            }
        }

        self.row_tmp.resize(tw, 0);
        let cw = self.width;
        let sx_lut = &self.sx_lut;
        let sw_lut = &self.sx_w_lut;
        let sx_min = sx_lut[0];
        let sx_max = (sx_lut[span_w - 1] + 1).min(max_sx);
        let row_tmp = &mut self.row_tmp;
        let pixels = &mut self.pixels;
        let mut last_row: Option<(usize, u32)> = None;
        for dy in cy0..cy1 {
            let s = src_y + (dy - dst_y0) as f64 * inv_dh + 0.5 * inv_dh - 0.5;
            let (y0, ty) = if s <= 0.0 {
                (0usize, 0u32)
            } else if s >= max_sy as f64 {
                (max_sy, 0u32)
            } else {
                let i = s.floor() as usize;
                (i, (((s - i as f64) * 256.0).round() as u32).min(256))
            };
            if last_row != Some((y0, ty)) {
                let row0 = &tile.pixels[y0 * tw + sx_min..=y0 * tw + sx_max];
                if ty == 0 {
                    row_tmp[sx_min..=sx_max].copy_from_slice(row0);
                } else {
                    let y1 = if y0 < max_sy { y0 + 1 } else { y0 };
                    let row1 = &tile.pixels[y1 * tw + sx_min..=y1 * tw + sx_max];
                    for (out, (&a, &b)) in
                        row_tmp[sx_min..=sx_max].iter_mut().zip(row0.iter().zip(row1.iter()))
                    {
                        *out = blend_rgb(a, b, ty);
                    }
                }
                last_row = Some((y0, ty));
            }
            let dst_row =
                &mut pixels[dy as usize * cw + cx0 as usize..dy as usize * cw + cx1 as usize];
            for ((dst_px, &x0), &tx) in
                dst_row.iter_mut().zip(sx_lut.iter()).zip(sw_lut.iter())
            {
                let x1 = if x0 < max_sx { x0 + 1 } else { x0 };
                *dst_px = blend_rgb(row_tmp[x0], row_tmp[x1], tx);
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
        let (mut u_min, mut v_min) = (f64::INFINITY, f64::INFINITY);
        let (mut u_max, mut v_max) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for (x, y) in [(-15.0, -15.0), (w + 15.0, -15.0), (-15.0, h + 15.0), (w + 15.0, h + 15.0)] {
            let (u, v) = cam.viewport_to_uv(x, y, w, h);
            u_min = u_min.min(u);
            v_min = v_min.min(v);
            u_max = u_max.max(u);
            v_max = v_max.max(v);
        }
        let mut unfound = std::mem::take(&mut self.unfound_buf);
        unfound.clear();
        let found_style = icons::found_icon_style();
        for cat in &data.categories {
            if !enabled_cats.contains(&cat.key) {
                continue;
            }
            let permanent = is_permanent_category(cat);
            let use_checkmark = found_style.uses_checkmark(cat);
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
                        if use_checkmark {
                            self.draw_found_marker(cx, cy, pin_r);
                        } else {
                            icons::blit_outlined(
                                &mut self.pixels,
                                self.width,
                                self.height,
                                row,
                                icon_size,
                                cx,
                                cy,
                                FOUND_OUTLINE_COLOR,
                            );
                        }
                    }
                } else {
                    unfound.push((cx, cy, row, m.pays_money, m.spawn_mode));
                }
            }
        }
        for &(cx, cy, row, pays_money, spawn_mode) in &unfound {
            self.draw_pin(cx, cy, icon_size, row, pays_money, spawn_mode);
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
                    if is_found && found_style.uses_checkmark(cat) {
                        self.draw_circle_outline(cx, cy, 10, 0x00FF_FFFF);
                        self.draw_found_marker(cx, cy, 8);
                    } else {
                        self.draw_circle_outline(cx, cy, 14, 0x00FF_FFFF);
                        if is_found {
                            icons::blit_outlined(
                                &mut self.pixels,
                                self.width,
                                self.height,
                                icon_row(&cat.key),
                                2,
                                cx,
                                cy,
                                FOUND_OUTLINE_COLOR,
                            );
                        } else {
                            self.draw_pin(cx, cy, 2, icon_row(&cat.key), m.pays_money, m.spawn_mode);
                        }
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

    fn draw_pin(&mut self, cx: i32, cy: i32, size: usize, row: usize, pays_money: bool, spawn_mode: SpawnMode) {
        icons::blit(&mut self.pixels, self.width, self.height, row, size, cx, cy);
        let half = icons::SIZES[size] as i32 / 2;
        if pays_money {
            // Green '$' badge on the icon's bottom-right corner.
            const DOLLAR: [u8; 7] = [
                0b00100, // ..#..
                0b01111, // .####
                0b10100, // #.#..
                0b01110, // .###.
                0b00101, // ..#.#
                0b11110, // ####.
                0b00100, // ..#..
            ];
            self.draw_corner_badge(cx + half - 2, cy + half - 2, 0x0021_9653, &DOLLAR);
        }
        if spawn_mode != SpawnMode::Any {
            // Top-right corner badge so it never collides with bottom-right '$'.
            const GLYPH_S: [u8; 7] = [0b01110, 0b10001, 0b10000, 0b01110, 0b00001, 0b10001, 0b01110];
            const GLYPH_J: [u8; 7] = [0b00111, 0b00010, 0b00010, 0b00010, 0b10010, 0b10010, 0b01100];
            const GLYPH_L: [u8; 7] = [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111];
            const GLYPH_D: [u8; 7] = [0b11100, 0b10010, 0b10001, 0b10001, 0b10001, 0b10010, 0b11100];
            let (bg, glyph) = match spawn_mode {
                SpawnMode::SoloOnly => (0x00D9_7706, &GLYPH_S),
                SpawnMode::JasonSolo | SpawnMode::JasonOnly => (0x00D9_7706, &GLYPH_J),
                SpawnMode::LuciaSolo => (0x00C0_26D3, &GLYPH_L),
                SpawnMode::DuoOnly => (0x0002_84C7, &GLYPH_D),
                SpawnMode::Any => unreachable!(),
            };
            self.draw_corner_badge(cx + half - 2, cy - half + 2, bg, glyph);
        }
    }

    fn draw_corner_badge(&mut self, cx: i32, cy: i32, bg: u32, glyph: &[u8; 7]) {
        for dy in -5i32..=5 {
            for dx in -5i32..=5 {
                let d2 = dx * dx + dy * dy;
                if d2 <= 16 {
                    self.set_px(cx + dx, cy + dy, bg);
                } else if d2 <= 25 {
                    self.set_px(cx + dx, cy + dy, 0x0008_0A0F);
                }
            }
        }
        for (row, &bits) in glyph.iter().enumerate() {
            let dy = row as i32 - 3;
            for col in 0..5 {
                if (bits & (1 << (4 - col))) != 0 {
                    self.set_px(cx + col - 2, cy + dy, 0x00FF_FFFF);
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
                    self.blend_px(cx + dx, cy + dy, FOUND_OUTLINE_COLOR, 175);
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
        self.draw_line_px_width(a, b, 0, 1, color);
    }

    fn draw_line_px_width(
        &mut self,
        a: (f64, f64),
        b: (f64, f64),
        min_d: i32,
        max_d: i32,
        color: u32,
    ) {
        // Clip to the canvas first (Liang-Barsky): route and trail segments
        // can span tens of thousands of off-screen pixels at high zoom, and
        // stepping through all of them every repaint is wasted work.
        let pad = max_d.abs().max(min_d.abs()) as f64 + 1.0;
        let (minx, miny) = (-pad, -pad);
        let (maxx, maxy) = (self.width as f64 + pad, self.height as f64 + pad);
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
            for oy in min_d..=max_d {
                for ox in min_d..=max_d {
                    self.set_px(x + ox, y + oy, color);
                }
            }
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

    /// Draw the live fastest road route (dark casing + bright teal core matching the waypoint pin).
    /// When `player_uv` is on the route (within ~45 m), starts cleanly from the projected player
    /// point with zero heap allocations per frame.
    pub fn draw_gps_route(&mut self, cam: &Camera, points_uv: &[(f64, f64)], player_uv: Option<(f64, f64)>) {
        if points_uv.len() < 2 || self.width == 0 || self.height == 0 {
            return;
        }
        let trim = route_start_from_player(points_uv, player_uv);
        let w = self.width as f64;
        let h = self.height as f64;
        for &(min_d, max_d, color) in &[(-2, 2, 0x0008_121A), (-1, 1, 0x002E_E6C8)] {
            let (mut prev, tail): (Option<(f64, f64)>, &[(f64, f64)]) = match trim {
                Some((seg_idx, proj)) => (
                    Some(cam.uv_to_viewport(proj.0, proj.1, w, h)),
                    &points_uv[seg_idx + 1..],
                ),
                None => (None, points_uv),
            };
            for &(u, v) in tail {
                let cur = cam.uv_to_viewport(u, v, w, h);
                if let Some(p) = prev {
                    self.draw_line_px_width(p, cur, min_d, max_d, color);
                }
                prev = Some(cur);
            }
        }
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

    /// Draw highlighted gold markers for live spawned Randy's Wish List cars in the loaded area.
    pub fn draw_wishlist_cars(&mut self, cam: &Camera, cars_xy: &[(f64, f64)]) {
        if cars_xy.is_empty() {
            return;
        }
        let w = self.width as f64;
        let h = self.height as f64;
        for &(gx, gy) in cars_xy {
            let (u, v) = game_to_uv(gx, gy);
            let (sx, sy) = cam.uv_to_viewport(u, v, w, h);
            if sx < -16.0 || sy < -16.0 || sx > w + 16.0 || sy > h + 16.0 {
                continue;
            }
            let cx = sx.round() as i32;
            let cy = sy.round() as i32;
            for dy in -11i32..=11 {
                for dx in -11i32..=11 {
                    let r2 = dx * dx + dy * dy;
                    if r2 <= 49 {
                        self.set_px(cx + dx, cy + dy, 0x00F5_B82E);
                    } else if r2 <= 81 {
                        self.set_px(cx + dx, cy + dy, 0x000F_172A);
                    } else if r2 <= 121 {
                        self.set_px(cx + dx, cy + dy, 0x00F5_B82E);
                    }
                }
            }
            icons::blit(&mut self.pixels, self.width, self.height, icons::icon_row("vehicle-request-randy"), 0, cx, cy);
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

        // Directional nose triangle (game heading rotated into screen axes)
        let (dir_x, dir_y) = cam.map_delta_to_screen(p.fwd_x, -p.fwd_y);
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

    /// Draw the destination pin for a waypoint sent to the game: anti-aliased
    /// GTA VI teardrop (mint-cyan fill, dark outline, dark center hole) whose
    /// bottom tip lands on the exact coordinate.
    pub fn draw_waypoint(&mut self, cam: &Camera, gx: f64, gy: f64, pin_r: i32) {
        let w = self.width as f64;
        let h = self.height as f64;
        let (u, v) = game_to_uv(gx, gy);
        let (sx, sy) = cam.uv_to_viewport(u, v, w, h);
        let r1 = pin_r.max(4) as f64;
        let r2 = (r1 * 0.10).max(0.75);
        let drop_h = r1 * 1.55;
        let border = (r1 * 0.22).max(1.8);
        let pad = r1 + drop_h + border + 4.0;
        if sx < -pad || sy < -pad || sx > w + pad || sy > h + pad {
            return;
        }
        let head_x = sx;
        let head_y = sy - (drop_h + r2 + border);
        let hole_r = (r1 * 0.36).max(2.0);
        let b = (r1 - r2) / drop_h;
        let a = (1.0 - b * b).max(0.0).sqrt();
        let min_x = (head_x - r1 - border - 1.0).floor() as i32;
        let max_x = (head_x + r1 + border + 1.0).ceil() as i32;
        let min_y = (head_y - r1 - border - 1.0).floor() as i32;
        let max_y = (sy + 1.0).ceil() as i32;

        const FILL: (f64, f64, f64) = (0x24 as f64, 0xF0 as f64, 0xC8 as f64);
        const INK: (f64, f64, f64) = (0x0B as f64, 0x14 as f64, 0x16 as f64);

        for y in min_y..=max_y {
            let dy = y as f64 + 0.5 - head_y;
            for x in min_x..=max_x {
                let dx = (x as f64 + 0.5 - head_x).abs();
                // Exact uneven-capsule SDF: circular head (r1) tapered smoothly to tip (r2).
                let k = -dx * b + dy * a;
                let d = if k < 0.0 {
                    dx.hypot(dy) - r1
                } else if k > a * drop_h {
                    dx.hypot(dy - drop_h) - r2
                } else {
                    dx * a + dy * b - r1
                };
                let outer_a = (border + 0.5 - d).clamp(0.0, 1.0);
                if outer_a <= 0.0 {
                    continue;
                }
                let fill_t = (0.5 - d).clamp(0.0, 1.0);
                let hole_t = (hole_r + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
                let t = fill_t * (1.0 - hole_t);
                let r = (INK.0 + (FILL.0 - INK.0) * t).round() as u32;
                let g = (INK.1 + (FILL.1 - INK.1) * t).round() as u32;
                let bl = (INK.2 + (FILL.2 - INK.2) * t).round() as u32;
                let col = (r << 16) | (g << 8) | bl;
                let alpha = (outer_a * 255.0).round() as u32;
                if alpha >= 255 {
                    self.set_px(x, y, col);
                } else if alpha > 0 {
                    self.blend_px(x, y, col, alpha);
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

/// Region of the north-up scratch buffer the rotated viewport can sample.
#[derive(Clone, Copy)]
struct RotatedViewClip {
    half_w: f64,
    half_h: f64,
    sin: f64,
    cos: f64,
}

impl RotatedViewClip {
    fn new(view_w: f64, view_h: f64, rotation: f64) -> Self {
        let (sin, cos) = rotation.sin_cos();
        // 2 px margin so bilinear taps at the viewport edge still land on a tile.
        Self {
            half_w: view_w * 0.5 + 2.0,
            half_h: view_h * 0.5 + 2.0,
            sin,
            cos,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn tile_hits(
        &self,
        lx: i32,
        ly: i32,
        tiles_per_side: i32,
        tile_px: f64,
        wp: f64,
        center_u: f64,
        center_v: f64,
    ) -> bool {
        let cx = ((lx as f64 + 0.5) / tiles_per_side as f64 - center_u) * wp;
        let cy = ((ly as f64 + 0.5) / tiles_per_side as f64 - center_v) * wp;
        let (s, c) = (self.sin.abs(), self.cos.abs());
        let half = tile_px * 0.5;
        // Tile AABB vs the viewport's north-up AABB, then vs the viewport's own axes.
        if cx.abs() > self.half_w * c + self.half_h * s + half
            || cy.abs() > self.half_w * s + self.half_h * c + half
        {
            return false;
        }
        let r = half * (c + s);
        (cx * self.cos - cy * self.sin).abs() <= self.half_w + r
            && (cx * self.sin + cy * self.cos).abs() <= self.half_h + r
    }
}

#[inline(always)]
fn blend_rgb(a: u32, b: u32, t: u32) -> u32 {
    let inv = 256 - t;
    // R and B share 16-bit lanes (no carry at t <= 256); G stays separate.
    let rb = (((a & 0x00FF_00FF) * inv + (b & 0x00FF_00FF) * t) >> 8) & 0x00FF_00FF;
    let g = ((((a >> 8) & 0xFF) * inv + ((b >> 8) & 0xFF) * t) >> 8) & 0xFF;
    rb | (g << 8)
}

/// Cap compass resample workers at half the machine's cores (max 4) so
/// background map rotation never saturates all CPU cores alongside GTA VI.
fn resample_thread_count(cores: usize) -> usize {
    (cores / 2).clamp(1, 4)
}

fn resample_threads() -> usize {
    static CORES: OnceLock<usize> = OnceLock::new();
    resample_thread_count(*CORES.get_or_init(|| {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
    }))
}

/// Fixed-point 16.16 bilinear rows of the rotated resample (split across threads).
/// Q16 stepping avoids per-pixel float floor/snap; packed RGB blending keeps the
/// inner loop integer-only (~4x faster than the old float sampler single-threaded).
#[allow(clippy::too_many_arguments)]
fn resample_rows(
    dst: &mut [u32],
    w: usize,
    rows: usize,
    src: &[u32],
    side: usize,
    mut sx_row: i64,
    mut sy_row: i64,
    sin_sc: i64,
    cos_sc: i64,
    bg: u32,
) {
    let max_i = (side - 1) as i64;
    for y in 0..rows {
        let row = &mut dst[y * w..(y + 1) * w];
        let (mut sx, mut sy) = (sx_row, sy_row);
        for out in row {
            let x0 = sx >> 16;
            let y0 = sy >> 16;
            if x0 < 0 || y0 < 0 || x0 > max_i || y0 > max_i {
                *out = bg;
            } else {
                let x0u = x0 as usize;
                let y0u = y0 as usize;
                let x1u = if x0u < side - 1 { x0u + 1 } else { x0u };
                let y1u = if y0u < side - 1 { y0u + 1 } else { y0u };
                let tx = ((sx >> 8) & 0xFF) as u32;
                let ty = ((sy >> 8) & 0xFF) as u32;
                let r0 = y0u * side;
                let r1 = y1u * side;
                let top = blend_rgb(src[r0 + x0u], src[r0 + x1u], tx);
                let bot = blend_rgb(src[r1 + x0u], src[r1 + x1u], tx);
                *out = blend_rgb(top, bot, ty);
            }
            sx += cos_sc;
            sy -= sin_sc;
        }
        sx_row += sin_sc;
        sy_row += cos_sc;
    }
}

struct ResampleJob {
    dst: *mut u32,
    src: *const u32,
    w: usize,
    h: usize,
    rows_per: usize,
    side: usize,
    sx0: i64,
    sy0: i64,
    sin_sc: i64,
    cos_sc: i64,
    bg: u32,
}

struct ResampleShared {
    job: usize,
    generation: u64,
    workers_done: usize,
    worker_panic: Option<Box<dyn std::any::Any + Send>>,
}

/// Fixed-size worker pool for the rotated resample: threads are hired once and woken
/// per paint, so a high-refresh follow loop never pays thread creation per frame.
struct ResamplePool {
    shared: Arc<(Mutex<ResampleShared>, Condvar, Condvar)>,
    run_lock: Mutex<()>,
    threads: usize,
}

impl ResamplePool {
    fn global() -> &'static ResamplePool {
        static POOL: OnceLock<ResamplePool> = OnceLock::new();
        POOL.get_or_init(|| {
            let threads = resample_threads();
            let shared = Arc::new((
                Mutex::new(ResampleShared {
                    job: 0,
                    generation: 0,
                    workers_done: 0,
                    worker_panic: None,
                }),
                Condvar::new(),
                Condvar::new(),
            ));
            for id in 1..threads {
                let sh = Arc::clone(&shared);
                std::thread::spawn(move || resample_worker(sh, id));
            }
            ResamplePool { shared, run_lock: Mutex::new(()), threads }
        })
    }

    fn run(&self, job: &ResampleJob) {
        // Concurrent callers (unit tests) share the pool one job at a time.
        let _serial = self.run_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (lock, cv_job, cv_done) = &*self.shared;
        {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            st.job = job as *const ResampleJob as usize;
            st.workers_done = 0;
            st.worker_panic = None;
            st.generation = st.generation.wrapping_add(1);
            cv_job.notify_all();
        }
        let main_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            resample_chunk(job, 0);
        }));
        let worker_panic = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            while st.workers_done < self.threads - 1 {
                st = cv_done.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            st.job = 0;
            st.worker_panic.take()
        };
        if let Err(payload) = main_res {
            std::panic::resume_unwind(payload);
        }
        if let Some(payload) = worker_panic {
            std::panic::resume_unwind(payload);
        }
    }
}

fn resample_worker(shared: Arc<(Mutex<ResampleShared>, Condvar, Condvar)>, id: usize) {
    let (lock, cv_job, cv_done) = &*shared;
    let mut seen = 0u64;
    loop {
        let job_addr = {
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            while st.generation == seen {
                st = cv_job.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            seen = st.generation;
            st.job
        };
        // SAFETY: the caller blocks until every worker reports done, so the job
        // outlives this call, and its fields are immutable while the job runs.
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            resample_chunk(unsafe { &*(job_addr as *const ResampleJob) }, id);
        }));
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(payload) = res {
            if st.worker_panic.is_none() {
                st.worker_panic = Some(payload);
            }
        }
        st.workers_done += 1;
        cv_done.notify_all();
    }
}

fn resample_chunk(job: &ResampleJob, id: usize) {
    let y = id * job.rows_per;
    if y >= job.h {
        return;
    }
    let rows = (job.h - y).min(job.rows_per);
    // SAFETY: each id owns a disjoint set of rows of dst, and src is read-only.
    let dst = unsafe { std::slice::from_raw_parts_mut(job.dst.add(y * job.w), rows * job.w) };
    let src = unsafe { std::slice::from_raw_parts(job.src, job.side * job.side) };
    resample_rows(
        dst,
        job.w,
        rows,
        src,
        job.side,
        job.sx0 + job.sin_sc * y as i64,
        job.sy0 + job.cos_sc * y as i64,
        job.sin_sc,
        job.cos_sc,
        job.bg,
    );
}

/// Bilinearly sample a north-up square buffer into a viewport rotated clockwise by `rotation`.
/// Scratch coordinates are pixel-index space (pixel centres at index + 0.5).
fn resample_rotated(
    dst: &mut [u32],
    w: usize,
    h: usize,
    src: &[u32],
    side: usize,
    rotation: f64,
    bg: u32,
) {
    if w == 0 || h == 0 || side == 0 || src.len() < side.saturating_mul(side) || dst.len() < w * h {
        return;
    }
    let (sin, cos) = rotation.sin_cos();
    let dx0 = 0.5 - w as f64 * 0.5;
    let dy0 = 0.5 - h as f64 * 0.5;
    let wx0 = dx0 * cos + dy0 * sin;
    let wy0 = -dx0 * sin + dy0 * cos;
    let base = side as f64 * 0.5 - 0.5;
    let scale = 65536.0;
    let sin_sc = (sin * scale).round() as i64;
    let cos_sc = (cos * scale).round() as i64;
    let sx0 = ((base + wx0) * scale).round() as i64;
    let sy0 = ((base + wy0) * scale).round() as i64;
    let pool = ResamplePool::global();
    if pool.threads <= 1 || w.saturating_mul(h) < 400_000 {
        resample_rows(dst, w, h, src, side, sx0, sy0, sin_sc, cos_sc, bg);
        return;
    }
    let job = ResampleJob {
        dst: dst.as_mut_ptr(),
        src: src.as_ptr(),
        w,
        h,
        rows_per: h.div_ceil(pool.threads),
        side,
        sx0,
        sy0,
        sin_sc,
        cos_sc,
        bg,
    };
    pool.run(&job);
}

/// Tiles in the viewport span that will actually be drawn: rotated views skip
/// tiles outside the rotated viewport, so the tile cache budget must not count them.
#[allow(clippy::too_many_arguments)]
fn visible_tile_count(
    lx_min: i32,
    lx_max: i32,
    ly_min: i32,
    ly_max: i32,
    clip: Option<RotatedViewClip>,
    tiles_per_side: i32,
    tile_px: f64,
    wp: f64,
    center_u: f64,
    center_v: f64,
) -> usize {
    let span = |lo: i32, hi: i32| (hi - lo + 1).max(0) as usize;
    match clip {
        Some(clip) => {
            let mut n = 0usize;
            for ly in ly_min..=ly_max {
                for lx in lx_min..=lx_max {
                    if clip.tile_hits(lx, ly, tiles_per_side, tile_px, wp, center_u, center_v) {
                        n += 1;
                    }
                }
            }
            n
        }
        None => span(lx_min, lx_max) * span(ly_min, ly_max),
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

/// Project `player_uv` onto the closest route segment; if within 45 m,
/// returns `(seg_idx, projected_point)` so `draw_gps_route` can start there with zero allocations.
fn route_start_from_player(
    points_uv: &[(f64, f64)],
    player_uv: Option<(f64, f64)>,
) -> Option<(usize, (f64, f64))> {
    const MAX_SNAP_UV: f64 = 45.0 / crate::coords::WORLD_SIZE;
    const MAX_SNAP_UV2: f64 = MAX_SNAP_UV * MAX_SNAP_UV;
    let (pu, pv) = player_uv?;
    let mut best: Option<(usize, f64, (f64, f64))> = None;
    for (i, seg) in points_uv.windows(2).enumerate() {
        let (ax, ay) = seg[0];
        let (bx, by) = seg[1];
        let (dx, dy) = (bx - ax, by - ay);
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 1e-18 {
            (((pu - ax) * dx + (pv - ay) * dy) / len2).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let proj = (ax + dx * t, ay + dy * t);
        let d2 = (pu - proj.0).powi(2) + (pv - proj.1).powi(2);
        if d2 <= MAX_SNAP_UV2 && best.map_or(true, |(_, bd2, _)| d2 < bd2) {
            best = Some((i, d2, proj));
        }
    }
    best.map(|(idx, _, proj)| (idx, proj))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_dst_rects_partition_without_overlap_or_gaps() {
        // At fractional zooms (11.6, 12.8, 14.6 were reported flickering) adjacent
        // tile rects must share edges exactly: right edge of lx == left edge of
        // lx+1, and likewise vertically, for every tile row/column.
        for zoom in [8.5, 11.0, 11.6, 12.8, 14.6, 16.5, 17.0, 18.0, 20.0] {
            let cam = Camera { center_u: 0.529_68, center_v: 0.703_80, zoom, rotation: 0.0 };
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
    fn overzoomed_tile_blit_uses_bilinear_sampling() {
        let tile = DecodedTile {
            width: 2,
            height: 2,
            pixels: vec![0, 0, 0x00FF_FFFF, 0x00FF_FFFF],
        };
        let mut c = PixelCanvas::new();
        c.resize(4, 4);
        c.blit_tile_subrect(&tile, 0.0, 0.0, 2.0, 2.0, 0, 0, 4, 4);
        // A 2x2 tile stretched to 4x4: dst (1,1) samples 25% toward the next
        // source pixel on both axes, so black/white mixes to 63 per channel
        // instead of snapping to a hard 2x2 block.
        assert_eq!(c.pixels[0], 0);
        assert_eq!(c.pixels[1 * 4 + 1], 0x003F_3F3F);
        assert_eq!(c.pixels[3 * 4 + 3], 0x00FF_FFFF);
    }

    #[test]
    fn cash_pin_draws_dollar_badge_on_icon_corner() {
        let mut c = PixelCanvas::new();
        c.resize(40, 40);
        // 24px icon at (16,16): badge centred at (26,26), '$' centre pixel is white.
        c.draw_pin(16, 16, 2, icon_row("bank"), true, SpawnMode::Any);
        assert_eq!(c.pixels[26 * 40 + 26], 0x00FF_FFFF);
        c.pixels.fill(0);
        c.draw_pin(16, 16, 2, icon_row("bank"), false, SpawnMode::Any);
        assert_eq!(c.pixels[26 * 40 + 26], 0);
        // Solo-only pin draws top-right 'S' badge at (26,6) without touching bottom-right (26,26).
        c.pixels.fill(0);
        c.draw_pin(16, 16, 2, icon_row("event"), false, SpawnMode::SoloOnly);
        assert_eq!(c.pixels[6 * 40 + 26], 0x00FF_FFFF);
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
                spawn_mode: SpawnMode::Any,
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
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0, rotation: 0.0 };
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
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0, rotation: 0.0 };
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
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0, rotation: 0.0 };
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
        c.fill(DAY_BG);
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0, rotation: 0.0 };
        let (gx, gy) = crate::coords::uv_to_game(0.5, 0.5);
        c.draw_waypoint(&cam, gx, gy, 9);
        // Bottom tip lands on (32, 32), head center sits ~17 px above it (~y=15).
        assert_eq!(c.pixels[15 * 64 + 32], 0x000B_1416); // dark center hole
        assert_eq!(c.pixels[15 * 64 + 38], 0x0024_F0C8); // mint-cyan body right of hole
        assert_eq!(c.pixels[30 * 64 + 32], 0x000B_1416); // dark outline at bottom tip
        assert_eq!(c.pixels[34 * 64 + 32], DAY_BG); // nothing drawn below the tip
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
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0, rotation: 0.0 };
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
    fn rotated_tile_clip_keeps_worst_case_within_cache_budget() {
        let (w, h) = (3840.0_f64, 2160.0_f64);
        for zoom_tenths in 80..=170 {
            let zoom = zoom_tenths as f64 / 10.0;
            let tz = (zoom.round() as u32).clamp(BASE_ZOOM, 17);
            let tiles_per_side = 1_i32 << (tz - BASE_ZOOM);
            let wp = TILE_SIZE * 2.0_f64.powf(zoom - BASE_ZOOM as f64);
            let tile_px = wp / tiles_per_side as f64;
            let (cu, cv) = (0.5, 0.5);
            for deg in (0..=90).step_by(3) {
                let clip = RotatedViewClip::new(w, h, (deg as f64).to_radians());
                let (s, c) = (clip.sin.abs(), clip.cos.abs());
                let ax = clip.half_w * c + clip.half_h * s;
                let ay = clip.half_w * s + clip.half_h * c;
                let lx0 = (((cu * wp - ax) / tile_px).floor() as i32).max(0);
                let lx1 = (((cu * wp + ax) / tile_px).floor() as i32).min(tiles_per_side - 1);
                let ly0 = (((cv * wp - ay) / tile_px).floor() as i32).max(0);
                let ly1 = (((cv * wp + ay) / tile_px).floor() as i32).min(tiles_per_side - 1);
                let mut visible = 0usize;
                for ly in ly0..=ly1 {
                    for lx in lx0..=lx1 {
                        if clip.tile_hits(lx, ly, tiles_per_side, tile_px, wp, cu, cv) {
                            visible += 1;
                        }
                    }
                }
                assert!(
                    visible <= crate::tiles::MAX_MEM_TILES,
                    "rotated 4K view needs {visible} tiles (zoom {zoom}, {deg} deg) > {}",
                    crate::tiles::MAX_MEM_TILES
                );
            }
        }
    }

    #[test]
    fn rotated_visible_tile_count_drops_clipped_corners() {
        let clip = RotatedViewClip::new(1584.0, 1054.0, 0.7);
        let (wp, tiles_per_side) = (256.0 * 2.0_f64.powf(13.5 - 8.0), 64);
        let tile_px = wp / tiles_per_side as f64;
        let (cu, cv) = (0.5, 0.5);
        let all = visible_tile_count(0, tiles_per_side - 1, 0, tiles_per_side - 1, None, tiles_per_side, tile_px, wp, cu, cv);
        let clipped = visible_tile_count(0, tiles_per_side - 1, 0, tiles_per_side - 1, Some(clip), tiles_per_side, tile_px, wp, cu, cv);
        assert_eq!(all, 64 * 64);
        assert!(clipped > 0 && clipped * 2 < all, "clipped={clipped} all={all}");
    }

    #[test]
    fn blend_rgb_interpolates_channels_independently() {
        let a = 0x0010_8040;
        let b = 0x00F0_20C0;
        assert_eq!(blend_rgb(a, b, 0), a);
        assert_eq!(blend_rgb(a, b, 256), b);
        let mid = blend_rgb(a, b, 128);
        assert_eq!((mid >> 16) & 0xFF, 0x80);
        assert_eq!((mid >> 8) & 0xFF, 0x50);
        assert_eq!(mid & 0xFF, 0x80);
    }

    #[test]
    fn rotated_resample_turns_source_pixels_and_keeps_center() {
        let src: Vec<u32> = (0..16)
            .map(|i| {
                let x = i % 4;
                let y = i / 4;
                (0x00FF_0000 & ((x as u32) << 16))
                    | (0x0000_FF00 & ((y as u32) << 8))
                    | 0x0000_0077
            })
            .collect();
        let mut dst = vec![0u32; 16];
        resample_rotated(&mut dst, 4, 4, &src, 4, 0.0, DAY_BG);
        assert_eq!(dst, src);
        resample_rotated(&mut dst, 4, 4, &src, 4, std::f64::consts::PI, DAY_BG);
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(dst[y * 4 + x], src[(3 - y) * 4 + (3 - x)]);
            }
        }
        resample_rotated(&mut dst, 4, 4, &src, 4, std::f64::consts::FRAC_PI_2, DAY_BG);
        assert_eq!(dst[0], src[3 * 4]); // top-left comes from bottom-left (clockwise quarter turn)
        assert_eq!(dst[3], src[0]); // top-right comes from top-left
        assert_eq!(dst[12], src[15]); // bottom-left comes from bottom-right
        assert_eq!(dst[15], src[3]); // bottom-right comes from top-right
    }

    #[test]
    fn draw_player_rotates_heading_east_to_screen_up() {
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        let cam = Camera {
            center_u: 0.5,
            center_v: 0.5,
            zoom: 12.0,
            rotation: crate::coords::heading_rotation(1.0, 0.0),
        };
        let p = LivePlayer {
            x: -1937.0,
            y: -5433.0,
            z: 3.0,
            fwd_x: 1.0,
            fwd_y: 0.0,
            u: 0.5,
            v: 0.5,
        };
        c.draw_player(&cam, &p);
        assert_eq!(c.pixels[20 * 64 + 32], 0x00FF_FFFF, "nose triangle should point up");
        assert_eq!(c.pixels[32 * 64 + 32], 0x000E_A5E9, "cyan core stays at player");
    }

    #[test]
    fn rotated_resample_aligns_with_camera_projection() {
        let (w, h) = (96usize, 64usize);
        let cam = Camera {
            center_u: 0.47,
            center_v: 0.52,
            zoom: 11.3,
            rotation: 1.1,
        };
        let side = ((w as f64).hypot(h as f64)).ceil() as usize + 2;
        let wp = cam.world_pixels();
        let (mdx, mdy) = cam.screen_delta_to_map(-12.0, 8.0);
        let (u, v) = (cam.center_u + mdx / wp, cam.center_v + mdy / wp);
        let wx = side as f64 * 0.5 - 0.5 + (u - cam.center_u) * wp;
        let wy = side as f64 * 0.5 - 0.5 + (v - cam.center_v) * wp;
        let (ix, iy) = (wx.round() as i32, wy.round() as i32);
        let mut src = vec![0u32; side * side];
        for y in iy - 2..=iy + 2 {
            for x in ix - 2..=ix + 2 {
                if x >= 0 && y >= 0 && (x as usize) < side && (y as usize) < side {
                    src[y as usize * side + x as usize] = 0x00FF_FFFF;
                }
            }
        }
        let mut dst = vec![0u32; w * h];
        resample_rotated(&mut dst, w, h, &src, side, cam.rotation, 0);
        let (mut sw, mut sx_sum, mut sy_sum) = (0.0, 0.0, 0.0);
        for (i, &p) in dst.iter().enumerate() {
            let weight = ((p & 0xFF) + ((p >> 8) & 0xFF) + ((p >> 16) & 0xFF)) as f64 / 765.0;
            if weight > 0.25 {
                sw += weight;
                sx_sum += weight * (i % w) as f64;
                sy_sum += weight * (i / w) as f64;
            }
        }
        assert!(sw > 1.0, "rotated blob should be visible");
        let (sx, sy) = cam.uv_to_viewport(u, v, w as f64, h as f64);
        let (cx, cy) = (sx_sum / sw + 0.5, sy_sum / sw + 0.5);
        assert!((cx - sx).abs() <= 1.0 && (cy - sy).abs() <= 1.0, "blob {cx},{cy} vs projection {sx},{sy}");
    }

    #[test]
    fn draw_markers_paints_unfound_pin_above_found_marker() {
        use crate::data::{Category, Marker};
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 13.0, rotation: 0.0 };
        let mk = |key: &str| Marker {
            key: key.into(),
            cat_idx: 0,
            name: key.into(),
            area: String::new(),
            desc: String::new(),
            screenshot: String::new(),
            rng_warning: false,
            pays_money: false,
            spawn_mode: SpawnMode::Any,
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
        unfound_only.draw_pin(32, 32, 2, icon_row("card"), false, SpawnMode::Any);
        assert_eq!(both.pixels[32 * 64 + 32], unfound_only.pixels[32 * 64 + 32]);
    }

    #[test]
    fn parallel_resample_matches_single_thread_rows_bit_for_bit() {
        let (w, h) = (1000usize, 400usize); // 400k pixels crosses the worker threshold
        assert!(w * h >= 400_000);
        let side = ((w as f64).hypot(h as f64)).ceil() as usize + 2;
        let src: Vec<u32> = (0..side * side)
            .map(|i| ((i as u64 * 2654435761u64) as u32) & 0x00FF_FFFF)
            .collect();
        let rotation = 0.73f64;
        let bg = 0x0012_3456;
        let mut got = vec![0u32; w * h];
        resample_rotated(&mut got, w, h, &src, side, rotation, bg);

        let (sin, cos) = rotation.sin_cos();
        let dx0 = 0.5 - w as f64 * 0.5;
        let dy0 = 0.5 - h as f64 * 0.5;
        let wx0 = dx0 * cos + dy0 * sin;
        let wy0 = -dx0 * sin + dy0 * cos;
        let base = side as f64 * 0.5 - 0.5;
        let scale = 65536.0;
        let mut want = vec![0u32; w * h];
        resample_rows(
            &mut want,
            w,
            h,
            &src,
            side,
            ((base + wx0) * scale).round() as i64,
            ((base + wy0) * scale).round() as i64,
            (sin * scale).round() as i64,
            (cos * scale).round() as i64,
            bg,
        );
        assert_eq!(got, want);
    }

    #[test]
    fn rotated_clip_keeps_center_and_rejects_corner_tiles() {
        let clip = RotatedViewClip::new(100.0, 100.0, std::f64::consts::FRAC_PI_4);
        // Center tile at (0,0) relative to camera center.
        assert!(clip.tile_hits(50, 50, 100, 10.0, 1000.0, 0.5, 0.5));
        // Corner of the north-up bounding square is far outside the rotated view.
        assert!(!clip.tile_hits(0, 0, 100, 10.0, 1000.0, 0.5, 0.5));
        assert!(!clip.tile_hits(99, 0, 100, 10.0, 1000.0, 0.5, 0.5));
    }

    #[test]
    fn rotated_markers_draw_at_projected_positions_and_near_edges() {
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0, rotation: 0.9 };
        let (w, h) = (64usize, 64usize);
        let mk = |key: &str, u: f64, v: f64| {
            use crate::data::{Category, Marker};
            (
                Category {
                    key: "card".into(),
                    name: "Cards".into(),
                    group: "Collectibles".into(),
                    collectible: true,
                    pays_money: false,
                    reward: "",
                    unlock_note: "",
                    color_rgb: 0xFF0000,
                    marker_indices: vec![0, 1],
                },
                vec![
                    Marker {
                        key: key.into(),
                        cat_idx: 0,
                        name: key.into(),
                        area: String::new(),
                        desc: String::new(),
                        screenshot: String::new(),
                        rng_warning: false,
                        pays_money: false,
                        spawn_mode: SpawnMode::Any,
                        game_x: 0.0,
                        game_y: 0.0,
                        u,
                        v,
                    },
                    Marker {
                        key: "edge".into(),
                        cat_idx: 0,
                        name: "edge".into(),
                        area: String::new(),
                        desc: String::new(),
                        screenshot: String::new(),
                        rng_warning: false,
                        pays_money: false,
                        spawn_mode: SpawnMode::Any,
                        game_x: 0.0,
                        game_y: 0.0,
                        u: cam.viewport_to_uv(1.0, 1.0, w as f64, h as f64).0,
                        v: cam.viewport_to_uv(1.0, 1.0, w as f64, h as f64).1,
                    },
                ],
            )
        };
        let (u, v) = cam.viewport_to_uv(48.0, 28.0, w as f64, h as f64);
        let (cat, markers) = mk("center", u, v);
        let data = MapData {
            categories: vec![cat],
            markers,
            warning: None,
            qa: Default::default(),
            key_aliases: std::collections::HashMap::new(),
        };
        let enabled = HashSet::from(["card".into()]);
        let collected = HashSet::from(["center".into(), "edge".into()]);
        let mut c = PixelCanvas::new();
        c.resize(w, h);
        c.draw_markers(&cam, &data, &enabled, &collected, false, None, None);
        assert_ne!(c.pixels[28 * w + 48], DAY_BG, "found marker at rotated projection");
        assert_ne!(c.pixels[1 * w + 1], DAY_BG, "near-edge marker still painted after rotation");
    }

    #[test]
    fn hide_found_and_selected_hovered_marker_rules() {
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0, rotation: 0.0 };
        let data = one_marker_data("card", "Collectibles");
        let enabled = HashSet::from(["card".into()]);
        let collected = HashSet::from(["m1".into()]);

        // Found collectible hidden by Hide Found.
        let mut hidden = PixelCanvas::new();
        hidden.resize(64, 64);
        hidden.draw_markers(&cam, &data, &enabled, &collected, true, None, None);
        assert_eq!(hidden.pixels[32 * 64 + 32], DAY_BG);

        // Hovered found collectible is still hidden under Hide Found.
        let mut hovered = PixelCanvas::new();
        hovered.resize(64, 64);
        hovered.draw_markers(&cam, &data, &enabled, &collected, true, Some(0), None);
        assert_eq!(hovered.pixels[32 * 64 + 32], DAY_BG);

        // Selected found collectible in default "mixed" mode renders the checkmark circle + radius-10 ring.
        let mut selected = PixelCanvas::new();
        selected.resize(64, 64);
        selected.draw_markers(&cam, &data, &enabled, &collected, true, None, Some(0));
        assert_ne!(selected.pixels[32 * 64 + 32], DAY_BG);
        assert_eq!(selected.pixels[32 * 64 + 42], 0x00FF_FFFF);

        // Selected found permanent place in default "mixed" mode keeps the outlined icon + radius-14 ring.
        let place_data = one_marker_data("safehouse", "Places");
        let place_enabled = HashSet::from(["safehouse".into()]);
        let mut place_sel = PixelCanvas::new();
        place_sel.resize(64, 64);
        place_sel.draw_markers(&cam, &place_data, &place_enabled, &collected, true, None, Some(0));
        assert!(place_sel.pixels.contains(&FOUND_OUTLINE_COLOR));
        if place_sel.pixels[32 * 64 + 46] != 0x00FF_FFFF {
            assert_eq!(place_sel.pixels[(32 - 10) * 64 + (32 + 10)], 0x00FF_FFFF);
        }

        // Classic found marker renders the green circle with a white checkmark.
        let mut classic = PixelCanvas::new();
        classic.resize(32, 32);
        classic.draw_found_marker(16, 16, 6);
        assert_eq!(classic.pixels[17 * 32 + 14], 0x00E8_FFF0);

        // Hovered unfound collectible has a white radius-14 ring + pin.
        let empty = HashSet::new();
        let mut hovered_unfound = PixelCanvas::new();
        hovered_unfound.resize(64, 64);
        hovered_unfound.draw_markers(&cam, &data, &enabled, &empty, false, Some(0), None);
        if hovered_unfound.pixels[32 * 64 + 46] != 0x00FF_FFFF {
            // The pin may paint over the rightmost ring pixel at small radii; try the diagonal.
            assert_eq!(hovered_unfound.pixels[(32 - 10) * 64 + (32 + 10)], 0x00FF_FFFF);
        }
    }

    #[test]
    fn custom_pins_draw_route_and_clip_offscreen_pins() {
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 12.0, rotation: 0.0 };
        let dx = 20.0 / cam.world_pixels();
        let mut c = PixelCanvas::new();
        c.resize(128, 64);
        c.draw_custom_pins(
            &cam,
            &[
                CustomPin { u: 0.5 - dx, v: 0.5, label: "A".into() },
                CustomPin { u: 0.5 + dx, v: 0.5, label: "B".into() },
            ],
        );
        assert_eq!(c.pixels[32 * 128 + 64], 0x00E8_79F9, "route line between pins");
        assert_eq!(c.pixels[32 * 128 + 44], 0x00FF_FFFF, "pin A center");
        assert_eq!(c.pixels[32 * 128 + 84], 0x00FF_FFFF, "pin B center");

        let mut off = PixelCanvas::new();
        off.resize(64, 64);
        off.draw_custom_pins(
            &cam,
            &[CustomPin { u: 5.0, v: 5.0, label: "off".into() }],
        );
        assert!(off.pixels.iter().all(|&p| p == DAY_BG));
    }

    #[test]
    fn rgb_to_colorref_swaps_red_and_blue_channels() {
        assert_eq!(rgb_to_colorref(0x0011_2233), 0x0033_2211);
        assert_eq!(rgb_to_colorref(0x00FF_8040), 0x0040_80FF);
    }

    #[test]
    fn player_arrow_rotates_with_camera_for_other_headings() {
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        let cam = Camera {
            center_u: 0.5,
            center_v: 0.5,
            zoom: 12.0,
            rotation: crate::coords::heading_rotation(0.0, 1.0),
        };
        let north = LivePlayer {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            fwd_x: 0.0,
            fwd_y: 1.0,
            u: 0.5,
            v: 0.5,
        };
        c.draw_player(&cam, &north);
        assert_eq!(c.pixels[20 * 64 + 32], 0x00FF_FFFF, "north with red rotation ticks up");
        let cam_west = Camera {
            rotation: crate::coords::heading_rotation(-1.0, 0.0),
            ..cam
        };
        let west = LivePlayer { fwd_x: -1.0, fwd_y: 0.0, ..north };
        let mut c2 = PixelCanvas::new();
        c2.resize(64, 64);
        c2.draw_player(&cam_west, &west);
        assert_eq!(c2.pixels[20 * 64 + 32], 0x00FF_FFFF, "west with red rotation ticks up");
    }

    #[test]
    fn draw_tiles_paints_cached_tile_north_up_and_rotates_with_camera() {
        let key = TileKey {
            night: false,
            z: 8,
            x: crate::coords::ORIGIN_X,
            y: crate::coords::ORIGIN_Y,
        };
        let mut pixels = vec![0u32; 256 * 256];
        for y in 0..256 {
            for x in 0..256 {
                pixels[y * 256 + x] = if x < 128 { 0x00FF_0000 } else { 0x0000_00FF };
            }
        }
        let tiles = TileManager::test_new_with_tiles(vec![(
            key,
            std::sync::Arc::new(DecodedTile { width: 256, height: 256, pixels }),
        )]);
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 8.0, rotation: 0.0 };
        c.draw_tiles(&cam, &tiles, false);
        assert_eq!(c.pixels[32 * 64 + 16], 0x00FF_0000);
        assert_eq!(c.pixels[32 * 64 + 48], 0x0000_00FF);
        assert!(c.rot_canvas.is_none());

        let rotated = Camera { rotation: std::f64::consts::FRAC_PI_2, ..cam };
        c.draw_tiles(&rotated, &tiles, false);
        assert_eq!(c.pixels[16 * 64 + 32], 0x00FF_0000, "left/west half rotates to top");
        assert_eq!(c.pixels[48 * 64 + 32], 0x0000_00FF, "right/east half rotates to bottom");
        assert!(c.rot_canvas.is_some());

        c.draw_tiles(&cam, &tiles, false);
        assert!(c.rot_canvas.is_none(), "north-up releases the scratch canvas");

        // Night tiles have their own cache key; a day-only cache falls back to background.
        c.draw_tiles(&cam, &tiles, true);
        assert!(c.pixels.iter().all(|&p| p == NIGHT_BG));
    }

    #[test]
    fn missing_tiles_clear_old_pixels_without_erasing_cached_neighbours() {
        let (x, y) = local_to_tile(9, 0, 0);
        let key = TileKey { night: false, z: 9, x, y };
        let red = 0x00FF_0000;
        let tile = Arc::new(DecodedTile { width: 256, height: 256, pixels: vec![red; 256 * 256] });
        let tiles = TileManager::test_new_with_tiles(vec![(key, tile)]);
        let mut c = PixelCanvas::new();
        c.resize(96, 64);
        let mut cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 9.0, rotation: 0.0 };
        c.fill(NIGHT_BG);
        c.draw_tiles(&cam, &tiles, false);
        for (i, &px) in c.pixels.iter().enumerate() {
            let cached = i % 96 < 48 && i / 96 < 32;
            assert_eq!(px, if cached { red } else { DAY_BG });
        }

        // Reuse the compass scratch buffer across a day/night switch, then
        // pan onto the world boundary where tiles only cover part of the view.
        cam.rotation = std::f64::consts::FRAC_PI_2;
        c.draw_tiles(&cam, &tiles, false);
        assert_eq!(c.pixels[16 * 96 + 72], red);
        c.draw_tiles(&cam, &tiles, true);
        assert!(c.pixels.iter().all(|&p| p == NIGHT_BG));
        cam.center_u = 0.0;
        cam.center_v = 0.0;
        c.draw_tiles(&cam, &tiles, false);
        assert_eq!(c.pixels[48 * 96 + 24], red);
        assert_eq!(c.pixels[16 * 96 + 72], DAY_BG);
    }

    #[test]
    fn draw_tiles_falls_back_to_parent_tile_while_children_download() {
        const A: u32 = 0x00AA_1100;
        const B: u32 = 0x0011_BB00;
        const C: u32 = 0x0000_22CC;
        const D: u32 = 0x00DD_CC00;
        let parent = TileKey {
            night: false,
            z: 8,
            x: crate::coords::ORIGIN_X,
            y: crate::coords::ORIGIN_Y,
        };
        let mut pixels = vec![0u32; 256 * 256];
        for y in 0..256 {
            for x in 0..256 {
                pixels[y * 256 + x] = match (x < 128, y < 128) {
                    (true, true) => A,
                    (false, true) => B,
                    (true, false) => C,
                    (false, false) => D,
                };
            }
        }
        let tiles = TileManager::test_new_with_tiles(vec![(
            parent,
            std::sync::Arc::new(DecodedTile { width: 256, height: 256, pixels }),
        )]);
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 9.0, rotation: 0.0 };
        c.draw_tiles(&cam, &tiles, false);
        assert_eq!(c.pixels[16 * 64 + 16], A, "top-left child samples parent top-left");
        assert_eq!(c.pixels[16 * 64 + 48], B, "top-right child samples parent top-right");
        assert_eq!(c.pixels[48 * 64 + 16], C, "bottom-left child samples parent bottom-left");
        assert_eq!(c.pixels[48 * 64 + 48], D, "bottom-right child samples parent bottom-right");
    }

    #[test]
    fn gps_trim_radius_uses_world_metres() {
        let (x, y) = crate::coords::uv_to_game(0.5, 0.5);
        let route = [game_to_uv(x - 72.0, y), game_to_uv(x + 72.0, y)];
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 13.0, rotation: 0.0 };
        let mut canvas = PixelCanvas::new();
        canvas.resize(64, 64);

        // At this zoom the route spans x=8..56. Only trim its left half when
        // the player is within 45 metres, not when driving on a parallel road.
        for (offset, trim) in [(44.0, true), (45.0, true), (46.0, false), (60.0, false)] {
            canvas.fill(DAY_BG);
            canvas.draw_gps_route(&cam, &route, Some(game_to_uv(x, y + offset)));
            assert_eq!(canvas.pixels[32 * 64 + 16] == DAY_BG, trim, "{offset} m");
            assert_eq!(canvas.pixels[32 * 64 + 48], 0x002E_E6C8);
        }
    }

    #[test]
    fn draw_gps_route_paints_core_and_dark_casing_and_trims_behind_player() {
        let mut c = PixelCanvas::new();
        c.resize(64, 64);
        c.fill(DAY_BG);
        let cam = Camera { center_u: 0.5, center_v: 0.5, zoom: 8.0, rotation: 0.0 };
        c.draw_gps_route(&cam, &[(0.45, 0.5), (0.55, 0.5)], None);
        // Center pixel gets the teal core; 2 px off-axis gets the dark casing.
        assert_eq!(c.pixels[32 * 64 + 32], 0x002E_E6C8);
        assert_eq!(c.pixels[30 * 64 + 32], 0x0008_121A);
        // Player partway along route trims the already-driven start with zero allocation.
        let (seg_idx, proj) = route_start_from_player(
            &[(0.500, 0.500), (0.502, 0.500), (0.504, 0.500)],
            Some((0.501, 0.500)),
        )
        .unwrap();
        assert_eq!(seg_idx, 0);
        assert!((proj.0 - 0.501).abs() < 1e-9);
    }

    #[test]
    fn resample_thread_count_leaves_headroom_for_game() {
        assert_eq!(resample_thread_count(1), 1);
        assert_eq!(resample_thread_count(2), 1);
        assert_eq!(resample_thread_count(4), 2);
        assert_eq!(resample_thread_count(6), 3);
        assert_eq!(resample_thread_count(8), 4);
        assert_eq!(resample_thread_count(20), 4);
    }

    #[test]
    fn magnified_subrect_matches_full_bilinear_sampling() {
        let mut pixels = vec![0u32; 16 * 16];
        for y in 0..16u32 {
            for x in 0..16u32 {
                pixels[(y * 16 + x) as usize] = ((x * 16) << 16) | ((y * 16) << 8) | ((x + y) * 8);
            }
        }
        let tile = DecodedTile { width: 16, height: 16, pixels };
        let reference = |src_x: f64, src_y: f64, src_w: f64, src_h: f64, dw: usize, dh: usize| {
            let mut out = vec![0u32; dw * dh];
            let inv_dw = src_w / dw as f64;
            let inv_dh = src_h / dh as f64;
            let sample_coord = |s: f64| {
                if s <= 0.0 {
                    (0usize, 0u32)
                } else if s >= 15.0 {
                    (15usize, 0u32)
                } else {
                    let i = s.floor() as usize;
                    (i, (((s - i as f64) * 256.0).round() as u32).min(256))
                }
            };
            for dy in 0..dh {
                let (y0, ty) = sample_coord(src_y + dy as f64 * inv_dh + 0.5 * inv_dh - 0.5);
                let y1 = (y0 + 1).min(15);
                for dx in 0..dw {
                    let (x0, tx) = sample_coord(src_x + dx as f64 * inv_dw + 0.5 * inv_dw - 0.5);
                    let x1 = (x0 + 1).min(15);
                    let top = blend_rgb(tile.pixels[y0 * 16 + x0], tile.pixels[y0 * 16 + x1], tx);
                    let bot = blend_rgb(tile.pixels[y1 * 16 + x0], tile.pixels[y1 * 16 + x1], tx);
                    out[dy * dw + dx] = blend_rgb(top, bot, ty);
                }
            }
            out
        };
        let mut c = PixelCanvas::new();
        c.resize(32, 32);
        // Inner subrect (only blends active columns) and corner subrect (hits clamped ty == 0 + row reuse).
        for (sx, sy, sw, sh) in [(4.0, 4.0, 4.0, 4.0), (0.0, 0.0, 4.0, 4.0), (12.0, 12.0, 4.0, 4.0)] {
            c.blit_tile_subrect(&tile, sx, sy, sw, sh, 0, 0, 32, 32);
            assert_eq!(c.pixels, reference(sx, sy, sw, sh, 32, 32), "subrect ({sx},{sy})");
        }
    }
}
