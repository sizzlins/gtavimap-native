#![windows_subsystem = "windows"]

mod coords;
mod data;
mod http;
mod live;
mod render;
mod save;
mod tiles;

use coords::{hit_test, Camera};
use data::{load_map_data, MapData, UserProgress};
use http::HttpClient;
use live::{ram_category_matches, LiveTracker};
use render::{rgb_to_colorref, PixelCanvas};
use save::{load_crypto_params, read_save_collectibles, CryptoParams, SaveBridge};
use std::collections::HashSet;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use tiles::{ScreenshotCache, TileManager};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE, VK_RETURN, VK_TAB,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WM_TILE_READY: u32 = WM_APP + 1;
const WM_DATA_READY: u32 = WM_APP + 2;
const WM_SAVE_SYNC: u32 = WM_APP + 3;
const IDT_LIVE_POLL: usize = 1;

const IDC_SEARCH_EDIT: isize = 101;
const SIDEBAR_WIDTH: i32 = 336;
const STATUS_HEIGHT: i32 = 26;
const LIST_TOP: i32 = 176;
const ROW_HEIGHT: i32 = 26;

// Dark UI palette (0x00RRGGBB)
const COL_BG: u32 = 0x131720;
const COL_PANEL: u32 = 0x1A202C;
const COL_BTN: u32 = 0x263042;
const COL_BTN_ACTIVE: u32 = 0x2F6BFF;
const COL_BORDER: u32 = 0x2E384B;
const COL_TEXT: u32 = 0xEDF2F7;
const COL_MUTED: u32 = 0x94A3B8;
const COL_GREEN: u32 = 0x22C55E;
const COL_AMBER: u32 = 0xFBBF24;
const COL_ROW_HOVER: u32 = 0x232C3D;

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[derive(Clone, Copy)]
struct BtnRect {
    id: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    label: &'static str,
}

const BTN_COLLECTIBLES: u32 = 1;
const BTN_ALL: u32 = 2;
const BTN_NONE: u32 = 3;
const BTN_HIDE_FOUND: u32 = 4;
const BTN_DAY_NIGHT: u32 = 5;
const BTN_REFRESH: u32 = 6;
const BTN_TOGGLE_SIDEBAR: u32 = 7;
const BTN_FOLLOW: u32 = 8;

enum ListRow {
    Category(usize),
    Marker(usize),
}

struct AppState {
    hwnd: HWND,
    search_hwnd: HWND,
    font_regular: HFONT,
    font_bold: HFONT,
    font_small: HFONT,
    edit_bg_brush: HBRUSH,

    client: Arc<HttpClient>,
    tiles: TileManager,
    screenshots: ScreenshotCache,
    data: MapData,
    pending_data: Arc<Mutex<Option<Result<MapData, String>>>>,
    loading_msg: String,

    exe_dir: PathBuf,
    progress_path: PathBuf,
    collected: HashSet<String>,
    enabled_cats: HashSet<String>,
    hide_collected: bool,
    night_mode: bool,
    sidebar_open: bool,

    cam: Camera,
    canvas: PixelCanvas,
    win_w: i32,
    win_h: i32,

    search_text: String,
    list_scroll: i32,
    list_rows: Vec<ListRow>,

    dragging: bool,
    drag_moved: bool,
    drag_start_x: i32,
    drag_start_y: i32,
    drag_last_x: i32,
    drag_last_y: i32,

    mouse_x: i32,
    mouse_y: i32,
    hovered_marker: Option<usize>,
    selected_marker: Option<usize>,
    hovered_row: Option<usize>,

    live: LiveTracker,
    follow_player: bool,
    auto_followed_session: bool,
    show_follow_tip: bool,
    seen_follow_tip: bool,

    save_bridge: Arc<Mutex<Option<Arc<SaveBridge>>>>,
    save_crypto: Arc<Mutex<Option<CryptoParams>>>,
    pending_save_sync: Arc<Mutex<Option<HashSet<String>>>>,
    last_synced_save: Option<(PathBuf, SystemTime)>,
    save_sync_in_flight: bool,
}

impl AppState {
    fn sidebar_w(&self) -> i32 {
        if self.sidebar_open {
            SIDEBAR_WIDTH.min((self.win_w - 200).max(0))
        } else {
            0
        }
    }

    fn map_rect(&self) -> (i32, i32, i32, i32) {
        let sx = self.sidebar_w();
        let mw = (self.win_w - sx).max(1);
        let mh = (self.win_h - STATUS_HEIGHT).max(1);
        (sx, 0, mw, mh)
    }

    fn sidebar_buttons(&self) -> [BtnRect; 6] {
        let pad = 10;
        let gap = 6;
        let bw = (self.sidebar_w() - pad * 2 - gap * 2) / 3;
        [
            BtnRect { id: BTN_COLLECTIBLES, x: pad, y: 62, w: bw, h: 24, label: "Collectibles" },
            BtnRect { id: BTN_ALL, x: pad + bw + gap, y: 62, w: bw, h: 24, label: "All" },
            BtnRect { id: BTN_NONE, x: pad + (bw + gap) * 2, y: 62, w: bw, h: 24, label: "None" },
            BtnRect { id: BTN_HIDE_FOUND, x: pad, y: 92, w: bw, h: 24, label: if self.hide_collected { "Show Found" } else { "Hide Found" } },
            BtnRect { id: BTN_DAY_NIGHT, x: pad + bw + gap, y: 92, w: bw, h: 24, label: if self.night_mode { "Day Map" } else { "Night Map" } },
            BtnRect { id: BTN_REFRESH, x: pad + (bw + gap) * 2, y: 92, w: bw, h: 24, label: "Refresh" },
        ]
    }

    fn toggle_btn_rect(&self) -> BtnRect {
        let (mx, _, _, _) = self.map_rect();
        BtnRect {
            id: BTN_TOGGLE_SIDEBAR,
            x: mx + 8,
            y: 8,
            w: 28,
            h: 28,
            label: if self.sidebar_open { "<" } else { ">" },
        }
    }

    fn follow_btn_rect(&self) -> BtnRect {
        let (mx, _, _, _) = self.map_rect();
        BtnRect {
            id: BTN_FOLLOW,
            x: mx + 42,
            y: 8,
            w: 84,
            h: 28,
            label: if self.follow_player { "Following" } else { "Follow (G)" },
        }
    }

    fn toggle_follow_player(&mut self) {
        self.follow_player = !self.follow_player;
        if self.follow_player {
            if let Some(ref p) = self.live.player {
                self.cam.center_u = p.u;
                self.cam.center_v = p.v;
                if self.cam.zoom < 13.5 {
                    self.cam.zoom = 13.5;
                }
                self.cam.clamp();
            }
        }
        self.invalidate();
    }

    fn save_progress(&self) {
        let p = UserProgress {
            collected: self.collected.clone(),
            enabled_categories: Some(self.enabled_cats.clone()),
            hide_collected: self.hide_collected,
            night_mode: self.night_mode,
            center_u: Some(self.cam.center_u),
            center_v: Some(self.cam.center_v),
            zoom: Some(self.cam.zoom),
            seen_follow_tip: self.seen_follow_tip,
        };
        let _ = p.save(&self.progress_path);
    }

    fn dismiss_follow_tip(&mut self) {
        if self.show_follow_tip {
            self.show_follow_tip = false;
            self.seen_follow_tip = true;
            self.save_progress();
            self.invalidate();
        }
    }

    fn enable_collectibles_only(&mut self) {
        self.enabled_cats.clear();
        for c in &self.data.categories {
            if c.collectible {
                self.enabled_cats.insert(c.key.clone());
            }
        }
        // Fallback if upstream ever clears collectible flags: enable first 5 categories.
        if self.enabled_cats.is_empty() {
            for c in self.data.categories.iter().take(5) {
                self.enabled_cats.insert(c.key.clone());
            }
        }
    }

    fn rebuild_list_rows(&mut self) {
        self.list_rows.clear();
        let q = self.search_text.trim().to_lowercase();
        if q.is_empty() {
            for i in 0..self.data.categories.len() {
                self.list_rows.push(ListRow::Category(i));
            }
        } else {
            for (i, c) in self.data.categories.iter().enumerate() {
                let money_hit = c.pays_money && (q == "money" || q == "cash" || q == "$");
                if money_hit
                    || c.name.to_lowercase().contains(&q)
                    || c.group.to_lowercase().contains(&q)
                    || c.reward.to_lowercase().contains(&q)
                    || c.unlock_note.to_lowercase().contains(&q)
                {
                    self.list_rows.push(ListRow::Category(i));
                }
            }
            let mut matched_markers = 0usize;
            for (i, m) in self.data.markers.iter().enumerate() {
                let money_hit = m.pays_money && (q == "money" || q == "cash" || q == "$");
                if money_hit
                    || m.name.to_lowercase().contains(&q)
                    || m.area.to_lowercase().contains(&q)
                    || m.desc.to_lowercase().contains(&q)
                {
                    self.list_rows.push(ListRow::Marker(i));
                    matched_markers += 1;
                    if matched_markers >= 120 {
                        break;
                    }
                }
            }
        }
        let max_scroll = self.max_list_scroll();
        self.list_scroll = self.list_scroll.clamp(0, max_scroll);
    }

    fn max_list_scroll(&self) -> i32 {
        let visible_h = (self.win_h - STATUS_HEIGHT - LIST_TOP).max(1);
        let content_h = self.list_rows.len() as i32 * ROW_HEIGHT;
        (content_h - visible_h).max(0)
    }

    fn start_data_load(&mut self, force_refresh: bool) {
        self.loading_msg = if force_refresh {
            "Refreshing GTAVIMap datasets...".into()
        } else {
            "Loading GTAVIMap datasets...".into()
        };
        let client = Arc::clone(&self.client);
        let cache_dir = self.exe_dir.join("cache").join("data");
        let slot = Arc::clone(&self.pending_data);
        let hwnd_val = self.hwnd as isize;
        std::thread::spawn(move || {
            let res = load_map_data(client, &cache_dir, force_refresh);
            *slot.lock().unwrap() = Some(res);
            unsafe {
                PostMessageW(hwnd_val as HWND, WM_DATA_READY, 0, 0);
            }
        });
    }

    fn apply_loaded_data(&mut self) {
        let taken = self.pending_data.lock().unwrap().take();
        let Some(res) = taken else { return };
        match res {
            Ok(map_data) => {
                let total_markers = map_data.markers.len();
                let total_cats = map_data.categories.len();
                let valid_keys: HashSet<&str> =
                    map_data.categories.iter().map(|c| c.key.as_str()).collect();
                self.enabled_cats.retain(|k| valid_keys.contains(k.as_str()));
                self.data = map_data;
                if self.enabled_cats.is_empty() {
                    self.enable_collectibles_only();
                }
                self.loading_msg = format!(
                    "Loaded {total_markers} markers ({total_cats} categories) · Data: Open GTA 6 Map (CC BY 4.0)"
                );
                self.rebuild_list_rows();
                self.start_save_bridge_init();
                self.invalidate();
            }
            Err(e) => {
                self.loading_msg = format!("Data load failed: {e}");
                self.invalidate();
            }
        }
    }

    fn start_save_bridge_init(&mut self) {
        let client = Arc::clone(&self.client);
        let cache_dir = self.exe_dir.join("cache");
        let markers = self.data.markers.clone();
        let categories = self.data.categories.clone();
        let bridge_slot = Arc::clone(&self.save_bridge);
        let crypto_slot = Arc::clone(&self.save_crypto);
        let save_path = self.live.save.as_ref().map(|s| (s.path.clone(), s.modified));
        let pending_slot = Arc::clone(&self.pending_save_sync);
        let hwnd_val = self.hwnd as isize;
        self.save_sync_in_flight = save_path.is_some();
        if let Some(ref sp) = save_path {
            self.last_synced_save = Some(sp.clone());
        }
        std::thread::spawn(move || {
            let bridge = Arc::new(SaveBridge::build(&client, &cache_dir, &markers, &categories));
            *bridge_slot.lock().unwrap() = Some(Arc::clone(&bridge));
            if let Ok(params) = load_crypto_params(&client, &cache_dir) {
                *crypto_slot.lock().unwrap() = Some(params.clone());
                if let Some((path, _)) = save_path {
                    if let Ok(raw) = std::fs::read(&path) {
                        if let Ok(dec) = read_save_collectibles(&params, &raw) {
                            let matched = bridge.match_save(&dec);
                            *pending_slot.lock().unwrap() = Some(matched);
                            unsafe {
                                PostMessageW(hwnd_val as HWND, WM_SAVE_SYNC, 0, 0);
                            }
                            return;
                        }
                    }
                }
            }
            // Clear in-flight even if no save/crypto available
            *pending_slot.lock().unwrap() = Some(HashSet::new());
            unsafe {
                PostMessageW(hwnd_val as HWND, WM_SAVE_SYNC, 0, 0);
            }
        });
    }

    fn maybe_start_save_sync(&mut self) {
        if self.save_sync_in_flight {
            return;
        }
        let Some(ref s) = self.live.save else {
            return;
        };
        let stamp = (s.path.clone(), s.modified);
        if self.last_synced_save.as_ref() == Some(&stamp) {
            return;
        }
        let bridge = self.save_bridge.lock().unwrap().clone();
        let params = self.save_crypto.lock().unwrap().clone();
        let (Some(bridge), Some(params)) = (bridge, params) else {
            return;
        };
        self.last_synced_save = Some(stamp.clone());
        self.save_sync_in_flight = true;
        let pending_slot = Arc::clone(&self.pending_save_sync);
        let hwnd_val = self.hwnd as isize;
        std::thread::spawn(move || {
            let matched = std::fs::read(&stamp.0)
                .ok()
                .and_then(|raw| read_save_collectibles(&params, &raw).ok())
                .map(|dec| bridge.match_save(&dec))
                .unwrap_or_default();
            *pending_slot.lock().unwrap() = Some(matched);
            unsafe {
                PostMessageW(hwnd_val as HWND, WM_SAVE_SYNC, 0, 0);
            }
        });
    }

    fn apply_save_sync(&mut self) {
        self.save_sync_in_flight = false;
        let Some(matched) = self.pending_save_sync.lock().unwrap().take() else {
            return;
        };
        let mut added = 0usize;
        for key in matched {
            if self.collected.insert(key) {
                added += 1;
            }
        }
        if added > 0 {
            self.loading_msg = format!("Auto-synced +{added} found item(s) from save");
            self.save_progress();
            self.invalidate();
        }
        // Re-check live RAM hashes in case they arrived before SaveBridge finished loading.
        if !self.live.live_found_counts.is_empty() {
            self.live.live_found_dirty = true;
            self.sync_live_collectibles();
        }
    }

    fn sync_live_collectibles(&mut self) {
        if !self.live.live_found_dirty && self.live.pending_pickups.is_empty() {
            return;
        }
        let bridge = self.save_bridge.lock().unwrap().clone();
        let mut added = 0usize;
        let mut last_name: Option<String> = None;
        let mut exact_added_hashes: HashSet<u32> = HashSet::new();

        if self.live.live_found_dirty {
            if let Some(ref b) = bridge {
                self.live.live_found_dirty = false;
                for &h in self.live.live_found_counts.keys() {
                    let mut hit_new = false;
                    for key in b.match_hashes(std::iter::once(&h)) {
                        if self.collected.insert(key) {
                            added += 1;
                            hit_new = true;
                        }
                    }
                    if hit_new {
                        exact_added_hashes.insert(h);
                    }
                }
            }
        }

        // Category-filtered live proximity fallback for real-time pickups whose JOAAT hash isn't
        // in SaveBridge (e.g. Readable Magazines, Luxury Watches, Basketball Hoops, RNG yellow-box cards).
        if !self.data.markers.is_empty() && !self.live.pending_pickups.is_empty() {
            let pickups = std::mem::take(&mut self.live.pending_pickups);
            for p in pickups {
                if exact_added_hashes.contains(&p.hash) {
                    continue;
                }
                let mut best: Option<(usize, f64)> = None;
                for (i, m) in self.data.markers.iter().enumerate() {
                    if self.collected.contains(&m.key) {
                        continue;
                    }
                    let cat = &self.data.categories[m.cat_idx];
                    if !ram_category_matches(p.meta_38, p.meta_30, &cat.key, cat.collectible) {
                        continue;
                    }
                    let dx = m.game_x - p.x;
                    let dy = m.game_y - p.y;
                    let d2 = dx * dx + dy * dy;
                    if d2 <= 30.0 * 30.0 && best.map_or(true, |(_, bd2)| d2 < bd2) {
                        best = Some((i, d2));
                    }
                }
                if let Some((mi, _)) = best {
                    let m = &self.data.markers[mi];
                    if self.collected.insert(m.key.clone()) {
                        added += 1;
                        last_name = Some(m.name.clone());
                    }
                }
            }
        }

        if added > 0 {
            self.loading_msg = match (added, last_name) {
                (1, Some(name)) => format!("Live pickup synced: {name}"),
                _ => format!("Live synced +{added} found item(s) from game RAM"),
            };
            self.save_progress();
            self.invalidate();
        }
    }

    fn update_hover(&mut self, x: i32, y: i32) {
        self.mouse_x = x;
        self.mouse_y = y;
        let (mx, my, mw, mh) = self.map_rect();
        if x < mx {
            let prev_marker = self.hovered_marker;
            let prev_row = self.hovered_row;
            self.hovered_marker = None;
            if y >= LIST_TOP && y < self.win_h - STATUS_HEIGHT {
                let idx = ((y - LIST_TOP + self.list_scroll) / ROW_HEIGHT) as usize;
                self.hovered_row = if idx < self.list_rows.len() {
                    Some(idx)
                } else {
                    None
                };
            } else {
                self.hovered_row = None;
            }
            if prev_marker != self.hovered_marker || prev_row != self.hovered_row {
                self.invalidate();
            }
            return;
        }
        let prev_row = self.hovered_row;
        self.hovered_row = None;
        let vx = (x - mx) as f64;
        let vy = (y - my) as f64;
        let vp_w = mw as f64;
        let vp_h = mh as f64;
        let mut near_shots: Vec<(f64, usize)> = Vec::new();
        let prefetch_r2 = 140.0 * 140.0;
        let allow_prefetch = self.cam.zoom >= 12.0;
        let pts: Vec<(usize, f64, f64)> = self
            .data
            .markers
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                let cat = &self.data.categories[m.cat_idx];
                if !self.enabled_cats.contains(&cat.key) {
                    return None;
                }
                if self.hide_collected && self.collected.contains(&m.key) {
                    return None;
                }
                let (sx, sy) = self.cam.uv_to_viewport(m.u, m.v, vp_w, vp_h);
                if sx < -12.0 || sy < -12.0 || sx > vp_w + 12.0 || sy > vp_h + 12.0 {
                    return None;
                }
                if allow_prefetch && !m.screenshot.is_empty() {
                    let dx = sx - vx;
                    let dy = sy - vy;
                    let d2 = dx * dx + dy * dy;
                    if d2 <= prefetch_r2 {
                        near_shots.push((d2, i));
                    }
                }
                Some((i, sx, sy))
            })
            .collect();
        let next = hit_test(pts.into_iter(), vx, vy, 11.0);
        if !near_shots.is_empty() {
            near_shots.sort_by(|a, b| a.0.total_cmp(&b.0));
            for &(_, mi) in near_shots.iter().take(4) {
                if Some(mi) != next {
                    self.screenshots.prefetch(&self.data.markers[mi].screenshot);
                }
            }
        }
        if next != self.hovered_marker || prev_row != self.hovered_row {
            self.hovered_marker = next;
            if let Some(mi) = next {
                // Start fetching hovered pin's screenshot immediately (don't wait for WM_PAINT).
                let shot = &self.data.markers[mi].screenshot;
                if !shot.is_empty() {
                    let _ = self.screenshots.get_or_request(shot);
                }
            }
            self.invalidate();
        }
    }

    fn jump_to_marker(&mut self, marker_idx: usize) {
        if let Some(m) = self.data.markers.get(marker_idx) {
            self.follow_player = false;
            let cat_key = self.data.categories[m.cat_idx].key.clone();
            self.enabled_cats.insert(cat_key);
            self.cam.center_u = m.u;
            self.cam.center_v = m.v;
            if self.cam.zoom < 14.0 {
                self.cam.zoom = 14.0;
            }
            self.cam.clamp();
            self.selected_marker = Some(marker_idx);
            self.save_progress();
            self.invalidate();
        }
    }

    fn layout_controls(&self) {
        if !self.search_hwnd.is_null() {
            unsafe {
                if self.sidebar_open {
                    ShowWindow(self.search_hwnd, SW_SHOW);
                    MoveWindow(self.search_hwnd, 10, 30, self.sidebar_w() - 20, 24, 1);
                } else {
                    ShowWindow(self.search_hwnd, SW_HIDE);
                }
            }
        }
    }

    fn invalidate(&self) {
        unsafe {
            InvalidateRect(self.hwnd, ptr::null(), 0);
        }
    }

    fn collectible_counts(&self) -> (usize, usize) {
        let mut found = 0usize;
        let mut total = 0usize;
        for c in &self.data.categories {
            if c.collectible {
                total += c.marker_indices.len();
                for &mi in &c.marker_indices {
                    if self.collected.contains(&self.data.markers[mi].key) {
                        found += 1;
                    }
                }
            }
        }
        (found, total)
    }

    fn handle_click(&mut self, x: i32, y: i32, right_click: bool) {
        if self.show_follow_tip {
            self.dismiss_follow_tip();
        }
        // Sidebar toggle & Follow floating buttons on map
        let tb = self.toggle_btn_rect();
        if !right_click && hit_rect(tb, x, y) {
            self.sidebar_open = !self.sidebar_open;
            self.layout_controls();
            self.invalidate();
            return;
        }
        let fb = self.follow_btn_rect();
        if !right_click && hit_rect(fb, x, y) {
            self.toggle_follow_player();
            return;
        }

        let sw = self.sidebar_w();
        if x < sw {
            if !right_click {
                for b in self.sidebar_buttons() {
                    if hit_rect(b, x, y) {
                        match b.id {
                            BTN_COLLECTIBLES => self.enable_collectibles_only(),
                            BTN_ALL => {
                                self.enabled_cats =
                                    self.data.categories.iter().map(|c| c.key.clone()).collect();
                            }
                            BTN_NONE => self.enabled_cats.clear(),
                            BTN_HIDE_FOUND => self.hide_collected = !self.hide_collected,
                            BTN_DAY_NIGHT => self.night_mode = !self.night_mode,
                            BTN_REFRESH => self.start_data_load(true),
                            _ => {}
                        }
                        self.save_progress();
                        self.invalidate();
                        return;
                    }
                }
            }
            if y >= LIST_TOP && y < self.win_h - STATUS_HEIGHT {
                let idx = ((y - LIST_TOP + self.list_scroll) / ROW_HEIGHT) as usize;
                if let Some(row) = self.list_rows.get(idx) {
                    match *row {
                        ListRow::Category(ci) => {
                            let key = self.data.categories[ci].key.clone();
                            if right_click {
                                // Right-click solos category; right-clicking soloed category resets to collectibles.
                                if self.enabled_cats.len() == 1 && self.enabled_cats.contains(&key) {
                                    self.enable_collectibles_only();
                                } else {
                                    self.enabled_cats.clear();
                                    self.enabled_cats.insert(key);
                                }
                            } else if !self.enabled_cats.remove(&key) {
                                self.enabled_cats.insert(key);
                            }
                            self.save_progress();
                            self.invalidate();
                        }
                        ListRow::Marker(mi) => {
                            self.jump_to_marker(mi);
                        }
                    }
                }
            }
            return;
        }

        // Map click -> toggle collected status of hovered marker
        if !right_click {
            self.update_hover(x, y);
            if let Some(mi) = self.hovered_marker {
                let key = self.data.markers[mi].key.clone();
                if !self.collected.remove(&key) {
                    self.collected.insert(key);
                }
                self.selected_marker = Some(mi);
                self.save_progress();
                self.invalidate();
            } else {
                self.selected_marker = None;
                self.invalidate();
            }
        }
    }

    fn paint(&mut self, hdc: HDC) {
        let w = self.win_w.max(1);
        let h = self.win_h.max(1);
        unsafe {
            let mem_dc = CreateCompatibleDC(hdc);
            let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
            let old_bmp = SelectObject(mem_dc, mem_bmp);

            // 1. Render map viewport on CPU and blit via StretchDIBits
            let (mx, my, mw, mh) = self.map_rect();
            self.canvas.resize(mw as usize, mh as usize);
            self.canvas.draw_tiles(&self.cam, &self.tiles, self.night_mode);
            self.canvas.draw_markers(
                &self.cam,
                &self.data,
                &self.enabled_cats,
                &self.collected,
                self.hide_collected,
                self.hovered_marker,
                self.selected_marker,
            );
            if let Some(ref p) = self.live.player {
                self.canvas.draw_player(&self.cam, p);
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: mw,
                    biHeight: -mh, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD {
                    rgbBlue: 0,
                    rgbGreen: 0,
                    rgbRed: 0,
                    rgbReserved: 0,
                }],
            };
            StretchDIBits(
                mem_dc,
                mx,
                my,
                mw,
                mh,
                0,
                0,
                mw,
                mh,
                self.canvas.pixels.as_ptr().cast(),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );

            SetBkMode(mem_dc, TRANSPARENT as i32);

            // 2. Sidebar toggle & Follow pills on top-left of map
            let tb = self.toggle_btn_rect();
            draw_button(mem_dc, tb, false, self.font_bold);
            let fb = self.follow_btn_rect();
            draw_button(mem_dc, fb, self.follow_player, self.font_small);
            if self.show_follow_tip {
                let tx = fb.x;
                let ty = fb.y + fb.h + 6;
                let tw = 276.min((mw - 50).max(180));
                let th = 58;
                fill_rect_rgb(mem_dc, tx, ty, tx + tw, ty + th, 0x111622);
                frame_rect_rgb(mem_dc, tx, ty, tx + tw, ty + th, COL_BTN_ACTIVE);
                SelectObject(mem_dc, self.font_bold);
                SetTextColor(mem_dc, rgb_to_colorref(COL_TEXT));
                draw_text_line(mem_dc, "Follow (G) — Live Player Tracking", tx + 10, ty + 6, tx + tw - 10, ty + 22, DT_LEFT);
                SelectObject(mem_dc, self.font_small);
                SetTextColor(mem_dc, rgb_to_colorref(COL_MUTED));
                draw_text_wrapped(
                    mem_dc,
                    "Launch GTA via VODKA or LarpCity to auto-track your live position & arrow. Click to dismiss.",
                    tx + 10,
                    ty + 24,
                    tx + tw - 10,
                    ty + th - 4,
                );
            }

            // 3. Hover tooltip card over map
            if let Some(mi) = self.hovered_marker {
                self.draw_tooltip(mem_dc, mi, mx, my, mw, mh);
            }

            // 4. Sidebar panel
            if self.sidebar_open {
                self.draw_sidebar(mem_dc);
            }

            // 5. Bottom status bar
            self.draw_status_bar(mem_dc);

            BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
            DeleteObject(mem_bmp);
            DeleteDC(mem_dc);
        }
    }

    unsafe fn draw_sidebar(&self, hdc: HDC) {
        let sw = self.sidebar_w();
        let sh = (self.win_h - STATUS_HEIGHT).max(1);
        fill_rect_rgb(hdc, 0, 0, sw, sh, COL_PANEL);
        fill_rect_rgb(hdc, sw - 1, 0, sw, sh, COL_BORDER);

        // Title
        SelectObject(hdc, self.font_bold);
        SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
        draw_text_line(hdc, "GTA VI Collectible Tracker", 10, 6, sw - 10, 26, DT_LEFT);

        // Action buttons
        for b in self.sidebar_buttons() {
            let active = (b.id == BTN_HIDE_FOUND && self.hide_collected)
                || (b.id == BTN_DAY_NIGHT && self.night_mode);
            draw_button(hdc, b, active, self.font_small);
        }

        // Collectible progress bar
        let (found, total) = self.collectible_counts();
        let pct = if total > 0 { (found * 100) / total } else { 0 };
        fill_rect_rgb(hdc, 10, 124, sw - 10, 144, COL_BG);
        if total > 0 {
            let fill_w = (((sw - 20) as f64) * (found as f64 / total as f64)).round() as i32;
            if fill_w > 0 {
                fill_rect_rgb(hdc, 10, 124, 10 + fill_w, 144, 0x1D6F42);
            }
        }
        SelectObject(hdc, self.font_small);
        SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
        let prog_txt = format!("Collectibles: {found} / {total} ({pct}%)");
        draw_text_line(hdc, &prog_txt, 14, 124, sw - 14, 144, DT_CENTER);

        // Live telemetry + current save strip
        fill_rect_rgb(hdc, 10, 148, sw - 10, 170, COL_BG);
        frame_rect_rgb(hdc, 10, 148, sw - 10, 170, COL_BORDER);
        let (dot_col, live_txt) = if let Some(ref p) = self.live.player {
            let save_part = self.live.save.as_ref().map(|s| {
                let pct = if s.completion_pct > 0.0 {
                    format!(" · {:.1}%", s.completion_pct)
                } else {
                    String::new()
                };
                if let Some(ch) = s.chapter_hint {
                    format!("{pct} · Ch.{ch} {}", s.mission)
                } else {
                    format!("{pct} · {}", s.mission)
                }
            }).unwrap_or_default();
            (COL_GREEN, format!("LIVE ({:.0}, {:.0}){save_part}", p.x, p.y))
        } else if self.live.game_running {
            let save_part = self.live.save.as_ref().map(|s| format!(" · {}", s.mission)).unwrap_or_default();
            (COL_AMBER, format!("Game running (menu){save_part}"))
        } else if let Some(ref s) = self.live.save {
            let ch = s.chapter_hint.map(|c| format!("Ch.{c} ")).unwrap_or_default();
            let pct = if s.completion_pct > 0.0 {
                format!(" ({:.1}%)", s.completion_pct)
            } else {
                format!(" ({})", s.slot)
            };
            (COL_MUTED, format!("Save: {ch}{}{pct}", s.mission))
        } else {
            (COL_MUTED, "Live: waiting for vodka.exe / larp.exe".into())
        };
        fill_rect_rgb(hdc, 16, 155, 24, 163, dot_col);
        SelectObject(hdc, self.font_small);
        SetTextColor(hdc, rgb_to_colorref(if self.live.player.is_some() { COL_TEXT } else { COL_MUTED }));
        draw_text_line(hdc, &live_txt, 30, 148, sw - 14, 170, DT_LEFT | DT_END_ELLIPSIS);

        // Clip region for scrollable category/search list
        let rgn = CreateRectRgn(0, LIST_TOP, sw - 1, sh);
        SelectClipRgn(hdc, rgn);

        let first_row = (self.list_scroll / ROW_HEIGHT).max(0) as usize;
        let visible_rows = ((sh - LIST_TOP) / ROW_HEIGHT + 2).max(1) as usize;
        let last_row = (first_row + visible_rows).min(self.list_rows.len());

        for idx in first_row..last_row {
            let ry = LIST_TOP + idx as i32 * ROW_HEIGHT - self.list_scroll;
            if self.hovered_row == Some(idx) {
                fill_rect_rgb(hdc, 2, ry, sw - 3, ry + ROW_HEIGHT, COL_ROW_HOVER);
            }
            match self.list_rows[idx] {
                ListRow::Category(ci) => {
                    let c = &self.data.categories[ci];
                    let enabled = self.enabled_cats.contains(&c.key);
                    let mut c_found = 0usize;
                    for &mi in &c.marker_indices {
                        if self.collected.contains(&self.data.markers[mi].key) {
                            c_found += 1;
                        }
                    }
                    let c_total = c.marker_indices.len();

                    // Checkbox
                    let bx = 10;
                    let by = ry + 6;
                    fill_rect_rgb(hdc, bx, by, bx + 14, by + 14, if enabled { COL_BTN_ACTIVE } else { COL_BG });
                    frame_rect_rgb(hdc, bx, by, bx + 14, by + 14, COL_BORDER);
                    if enabled {
                        SelectObject(hdc, self.font_small);
                        SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
                        draw_text_line(hdc, "✓", bx, by - 1, bx + 14, by + 14, DT_CENTER);
                    }

                    // Color swatch dot
                    fill_rect_rgb(hdc, 30, ry + 8, 40, ry + 18, c.color_rgb);

                    // Category name + optional $ / lock tag before count
                    let is_ch_locked = c.unlock_note.starts_with("Locked");
                    let badge_space = if c.pays_money && is_ch_locked {
                        30
                    } else if c.pays_money || is_ch_locked {
                        16
                    } else {
                        0
                    };
                    let name_right = sw - 66 - badge_space;
                    SelectObject(hdc, if c.collectible { self.font_bold } else { self.font_regular });
                    SetTextColor(hdc, rgb_to_colorref(if enabled { COL_TEXT } else { COL_MUTED }));
                    draw_text_line(hdc, &c.name, 46, ry, name_right, ry + ROW_HEIGHT, DT_LEFT | DT_END_ELLIPSIS);

                    let mut bx_tag = name_right + 2;
                    SelectObject(hdc, self.font_small);
                    if c.pays_money {
                        SetTextColor(hdc, rgb_to_colorref(COL_GREEN));
                        draw_text_line(hdc, "$", bx_tag, ry, bx_tag + 12, ry + ROW_HEIGHT, DT_CENTER);
                        bx_tag += 14;
                    }
                    if is_ch_locked {
                        SetTextColor(hdc, rgb_to_colorref(COL_AMBER));
                        draw_text_line(hdc, "!", bx_tag, ry, bx_tag + 12, ry + ROW_HEIGHT, DT_CENTER);
                    }

                    // Count right-aligned
                    let cnt_col = if c_total > 0 && c_found == c_total { COL_GREEN } else { COL_MUTED };
                    SetTextColor(hdc, rgb_to_colorref(cnt_col));
                    let cnt = format!("{c_found}/{c_total}");
                    draw_text_line(hdc, &cnt, sw - 64, ry, sw - 10, ry + ROW_HEIGHT, DT_RIGHT);
                }
                ListRow::Marker(mi) => {
                    let m = &self.data.markers[mi];
                    let cat = &self.data.categories[m.cat_idx];
                    let found = self.collected.contains(&m.key);
                    fill_rect_rgb(hdc, 14, ry + 9, 22, ry + 17, if found { COL_GREEN } else { cat.color_rgb });
                    SelectObject(hdc, self.font_small);
                    SetTextColor(hdc, rgb_to_colorref(if found { COL_GREEN } else { COL_TEXT }));
                    let label = format!("{} ({})", m.name, cat.name);
                    draw_text_line(hdc, &label, 28, ry, sw - 10, ry + ROW_HEIGHT, DT_LEFT | DT_END_ELLIPSIS);
                }
            }
        }

        SelectClipRgn(hdc, ptr::null_mut());
        DeleteObject(rgn);
    }

    unsafe fn draw_tooltip(&self, hdc: HDC, mi: usize, mx: i32, my: i32, mw: i32, mh: i32) {
        let m = &self.data.markers[mi];
        let cat = &self.data.categories[m.cat_idx];
        let found = self.collected.contains(&m.key);

        let pad = 10;
        let card_w = 370.min((mw - 16).max(240));
        let inner_w = (card_w - pad * 2).max(120);
        let status_w = 62;
        let title_w = (inner_w - status_w - 6).max(100);

        let dist_part = self.live.player.as_ref().map(|p| {
            let d = (m.game_x - p.x).hypot(m.game_y - p.y);
            if d >= 1000.0 {
                format!(" · {:.1} km away", d / 1000.0)
            } else {
                format!(" · {:.0} m away", d)
            }
        }).unwrap_or_default();
        let sub = if m.area.is_empty() {
            format!("{}  ({:.0}, {:.0}){dist_part}", cat.name, m.game_x, m.game_y)
        } else {
            format!("{} · {}  ({:.0}, {:.0}){dist_part}", cat.name, m.area, m.game_x, m.game_y)
        };
        let reward_txt: &str = if !cat.reward.is_empty() {
            cat.reward
        } else if m.pays_money {
            "$ Cash / drugs mentioned in description"
        } else {
            ""
        };
        let mut note_parts: Vec<&str> = Vec::new();
        if m.rng_warning {
            note_parts.push("RNG loot container — card drop not guaranteed");
        }
        if !cat.unlock_note.is_empty() {
            note_parts.push(cat.unlock_note);
        }
        let unlock_txt = if note_parts.is_empty() {
            String::new()
        } else {
            format!("Note: {}", note_parts.join(" · "))
        };

        let shot_img = if !m.screenshot.is_empty() {
            self.screenshots.get_or_request(&m.screenshot)
        } else {
            None
        };
        let shot_loading = !m.screenshot.is_empty()
            && shot_img.is_none()
            && !self.screenshots.is_failed(&m.screenshot);
        let shot_h = if let Some(ref img) = shot_img {
            ((inner_w as f64) * (img.height as f64 / img.width.max(1) as f64))
                .round()
                .clamp(80.0, 196.0) as i32
        } else if shot_loading {
            18
        } else {
            0
        };

        SelectObject(hdc, self.font_bold);
        let title_h = measure_wrapped_height(hdc, &m.name, title_w).max(18);
        SelectObject(hdc, self.font_small);
        let sub_h = measure_wrapped_height(hdc, &sub, inner_w).max(16);
        let reward_h = if reward_txt.is_empty() {
            0
        } else {
            measure_wrapped_height(hdc, reward_txt, inner_w).max(16)
        };
        let unlock_h = if unlock_txt.is_empty() {
            0
        } else {
            measure_wrapped_height(hdc, &unlock_txt, inner_w).max(16)
        };
        let desc_h = if m.desc.is_empty() {
            0
        } else {
            measure_wrapped_height(hdc, &m.desc, inner_w).max(16)
        };

        let mut card_h = 8 + title_h + 4 + sub_h + 6;
        if reward_h > 0 {
            card_h += reward_h + 4;
        }
        if unlock_h > 0 {
            card_h += unlock_h + 4;
        }
        if desc_h > 0 {
            card_h += desc_h + 6;
        }
        if shot_h > 0 {
            card_h += shot_h + 6;
        }
        card_h += 18 + 8; // click hint + bottom padding

        let mut tx = self.mouse_x + 16;
        let mut ty = self.mouse_y + 16;
        if tx + card_w > mx + mw - 8 {
            tx = (self.mouse_x - card_w - 14).max(mx + 8);
        }
        if ty + card_h > my + mh - 8 {
            ty = (self.mouse_y - card_h - 14).max(my + 8);
        }

        fill_rect_rgb(hdc, tx, ty, tx + card_w, ty + card_h, 0x111622);
        frame_rect_rgb(hdc, tx, ty, tx + card_w, ty + card_h, if found { COL_GREEN } else { cat.color_rgb });

        let mut y = ty + 8;
        SelectObject(hdc, self.font_bold);
        SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
        draw_text_wrapped(hdc, &m.name, tx + pad, y, tx + pad + title_w, y + title_h);

        SelectObject(hdc, self.font_small);
        SetTextColor(hdc, rgb_to_colorref(if found { COL_GREEN } else { COL_AMBER }));
        draw_text_line(
            hdc,
            if found { "[FOUND]" } else { "[TODO]" },
            tx + card_w - pad - status_w,
            y,
            tx + card_w - pad,
            y + 18,
            DT_RIGHT,
        );
        y += title_h + 4;

        SetTextColor(hdc, rgb_to_colorref(cat.color_rgb));
        draw_text_wrapped(hdc, &sub, tx + pad, y, tx + card_w - pad, y + sub_h);
        y += sub_h + 6;

        if reward_h > 0 {
            SetTextColor(hdc, rgb_to_colorref(if m.pays_money { COL_GREEN } else { COL_MUTED }));
            draw_text_wrapped(hdc, reward_txt, tx + pad, y, tx + card_w - pad, y + reward_h);
            y += reward_h + 4;
        }

        if unlock_h > 0 {
            SetTextColor(hdc, rgb_to_colorref(COL_AMBER));
            draw_text_wrapped(hdc, &unlock_txt, tx + pad, y, tx + card_w - pad, y + unlock_h);
            y += unlock_h + 4;
        }

        if desc_h > 0 {
            SetTextColor(hdc, rgb_to_colorref(0xCBD5E1));
            draw_text_wrapped(hdc, &m.desc, tx + pad, y, tx + card_w - pad, y + desc_h);
            y += desc_h + 6;
        }

        if let Some(ref img) = shot_img {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: img.width as i32,
                    biHeight: -(img.height as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }],
            };
            let prev_mode = SetStretchBltMode(hdc, HALFTONE as i32);
            StretchDIBits(
                hdc,
                tx + pad,
                y,
                inner_w,
                shot_h,
                0,
                0,
                img.width as i32,
                img.height as i32,
                img.pixels.as_ptr().cast(),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            SetStretchBltMode(hdc, prev_mode);
            frame_rect_rgb(hdc, tx + pad, y, tx + pad + inner_w, y + shot_h, COL_BORDER);
            y += shot_h + 6;
        } else if shot_loading {
            SetTextColor(hdc, rgb_to_colorref(COL_MUTED));
            draw_text_line(hdc, "Loading screenshot...", tx + pad, y, tx + card_w - pad, y + 18, DT_LEFT);
            y += 18 + 6;
        }

        SetTextColor(hdc, rgb_to_colorref(COL_MUTED));
        draw_text_line(
            hdc,
            if found { "Left-click to mark unfound" } else { "Left-click to mark found" },
            tx + pad,
            y,
            tx + card_w - pad,
            y + 18,
            DT_LEFT,
        );
    }

    unsafe fn draw_status_bar(&self, hdc: HDC) {
        let y0 = self.win_h - STATUS_HEIGHT;
        fill_rect_rgb(hdc, 0, y0, self.win_w, self.win_h, 0x0E121A);
        fill_rect_rgb(hdc, 0, y0, self.win_w, y0 + 1, COL_BORDER);

        SelectObject(hdc, self.font_small);
        SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
        let left_msg = if let Some(ri) = self.hovered_row {
            match self.list_rows.get(ri) {
                Some(ListRow::Category(ci)) => {
                    let c = &self.data.categories[*ci];
                    let mut parts = vec![c.name.clone()];
                    if !c.reward.is_empty() {
                        parts.push(c.reward.to_string());
                    }
                    if !c.unlock_note.is_empty() {
                        parts.push(c.unlock_note.to_string());
                    }
                    parts.join("  |  ")
                }
                Some(ListRow::Marker(mi)) => {
                    let m = &self.data.markers[*mi];
                    let c = &self.data.categories[m.cat_idx];
                    format!("{} — {} ({:.0}, {:.0})", m.name, c.name, m.game_x, m.game_y)
                }
                None => self.loading_msg.clone(),
            }
        } else if let Some(mi) = self.selected_marker {
            let m = &self.data.markers[mi];
            let c = &self.data.categories[m.cat_idx];
            let st = if self.collected.contains(&m.key) { "FOUND" } else { "NOT FOUND" };
            format!("[{st}] {} — {} ({:.0}, {:.0})", m.name, c.name, m.game_x, m.game_y)
        } else {
            self.loading_msg.clone()
        };
        draw_text_line(hdc, &left_msg, 10, y0, self.win_w / 2 + 120, self.win_h, DT_LEFT | DT_END_ELLIPSIS);

        SetTextColor(hdc, rgb_to_colorref(COL_MUTED));
        let right_msg = format!(
            "Zoom {:.1} | $ = Cash | ! = Ch.3 Lock | Click: Toggle | RClick cat: Solo | Tab: Panel",
            self.cam.zoom
        );
        draw_text_line(hdc, &right_msg, self.win_w / 2 + 126, y0, self.win_w - 10, self.win_h, DT_RIGHT | DT_END_ELLIPSIS);
    }
}

fn hit_rect(r: BtnRect, x: i32, y: i32) -> bool {
    x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h
}

unsafe fn fill_rect_rgb(hdc: HDC, l: i32, t: i32, r: i32, b: i32, rgb: u32) {
    let brush = CreateSolidBrush(rgb_to_colorref(rgb));
    let rc = RECT { left: l, top: t, right: r, bottom: b };
    FillRect(hdc, &rc, brush);
    DeleteObject(brush);
}

unsafe fn frame_rect_rgb(hdc: HDC, l: i32, t: i32, r: i32, b: i32, rgb: u32) {
    let brush = CreateSolidBrush(rgb_to_colorref(rgb));
    let rc = RECT { left: l, top: t, right: r, bottom: b };
    FrameRect(hdc, &rc, brush);
    DeleteObject(brush);
}

unsafe fn draw_button(hdc: HDC, b: BtnRect, active: bool, font: HFONT) {
    fill_rect_rgb(hdc, b.x, b.y, b.x + b.w, b.y + b.h, if active { COL_BTN_ACTIVE } else { COL_BTN });
    frame_rect_rgb(hdc, b.x, b.y, b.x + b.w, b.y + b.h, COL_BORDER);
    SelectObject(hdc, font);
    SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
    draw_text_line(hdc, b.label, b.x, b.y, b.x + b.w, b.y + b.h, DT_CENTER);
}

unsafe fn draw_text_line(hdc: HDC, s: &str, l: i32, t: i32, r: i32, b: i32, flags: u32) {
    let mut rc = RECT { left: l, top: t, right: r, bottom: b };
    let w = to_wide(s);
    DrawTextW(hdc, w.as_ptr(), -1, &mut rc, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
}

unsafe fn measure_wrapped_height(hdc: HDC, s: &str, max_w: i32) -> i32 {
    let mut rc = RECT { left: 0, top: 0, right: max_w.max(1), bottom: 0 };
    let w = to_wide(s);
    DrawTextW(hdc, w.as_ptr(), -1, &mut rc, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT);
    rc.bottom - rc.top
}

unsafe fn draw_text_wrapped(hdc: HDC, s: &str, l: i32, t: i32, r: i32, b: i32) {
    let mut rc = RECT { left: l, top: t, right: r, bottom: b };
    let w = to_wide(s);
    DrawTextW(hdc, w.as_ptr(), -1, &mut rc, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX);
}

unsafe fn make_font(height: i32, bold: bool) -> HFONT {
    let face = to_wide("Segoe UI");
    CreateFontW(
        -height,
        0,
        0,
        0,
        if bold { FW_SEMIBOLD as i32 } else { FW_NORMAL as i32 },
        0,
        0,
        0,
        DEFAULT_CHARSET as u32,
        OUT_DEFAULT_PRECIS as u32,
        CLIP_DEFAULT_PRECIS as u32,
        CLEARTYPE_QUALITY as u32,
        FF_DONTCARE as u32,
        face.as_ptr(),
    )
}

fn loword_i16(v: isize) -> i32 {
    (v as u16 as i16) as i32
}

fn hiword_i16(v: isize) -> i32 {
    (((v >> 16) as u16) as i16) as i32
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState;
    if state_ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *state_ptr;

    match msg {
        WM_SIZE => {
            state.win_w = (lparam & 0xFFFF) as i32;
            state.win_h = ((lparam >> 16) & 0xFFFF) as i32;
            state.layout_controls();
            state.invalidate();
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps = std::mem::zeroed::<PAINTSTRUCT>();
            let hdc = BeginPaint(hwnd, &mut ps);
            state.paint(hdc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_TILE_READY => {
            state.invalidate();
            0
        }
        WM_DATA_READY => {
            state.apply_loaded_data();
            0
        }
        WM_SAVE_SYNC => {
            state.apply_save_sync();
            0
        }
        WM_TIMER => {
            if wparam == IDT_LIVE_POLL {
                let mut dirty = state.live.poll();
                state.sync_live_collectibles();
                state.maybe_start_save_sync();
                if let Some((pu, pv)) = state.live.player.as_ref().map(|p| (p.u, p.v)) {
                    if state.show_follow_tip {
                        state.dismiss_follow_tip();
                    }
                    // Auto-enable Follow once per live gameplay session (startup or game launch).
                    if !state.auto_followed_session {
                        state.auto_followed_session = true;
                        state.follow_player = true;
                        if state.cam.zoom < 13.5 {
                            state.cam.zoom = 13.5;
                        }
                        dirty = true;
                    }
                    if state.follow_player
                        && ((state.cam.center_u - pu).abs() > 1e-6
                            || (state.cam.center_v - pv).abs() > 1e-6)
                    {
                        state.cam.center_u = pu;
                        state.cam.center_v = pv;
                        state.cam.clamp();
                        dirty = true;
                    }
                } else {
                    state.auto_followed_session = false;
                }
                if dirty {
                    state.invalidate();
                }
            }
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = wparam as HDC;
            SetTextColor(hdc, rgb_to_colorref(COL_TEXT));
            SetBkColor(hdc, rgb_to_colorref(COL_BG));
            state.edit_bg_brush as LRESULT
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as isize;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            if id == IDC_SEARCH_EDIT && code == EN_CHANGE {
                let mut buf = [0u16; 256];
                let len = GetWindowTextW(state.search_hwnd, buf.as_mut_ptr(), buf.len() as i32);
                state.search_text = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
                state.list_scroll = 0;
                state.rebuild_list_rows();
                state.invalidate();
            }
            0
        }
        WM_LBUTTONDOWN => {
            let x = loword_i16(lparam);
            let y = hiword_i16(lparam);
            SetFocus(hwnd);
            let tb = state.toggle_btn_rect();
            let fb = state.follow_btn_rect();
            if x >= state.sidebar_w() && !hit_rect(tb, x, y) && !hit_rect(fb, x, y) && y < state.win_h - STATUS_HEIGHT {
                state.dragging = true;
                state.drag_moved = false;
                state.drag_start_x = x;
                state.drag_start_y = y;
                state.drag_last_x = x;
                state.drag_last_y = y;
                SetCapture(hwnd);
            } else {
                state.handle_click(x, y, false);
            }
            0
        }
        WM_LBUTTONUP => {
            let x = loword_i16(lparam);
            let y = hiword_i16(lparam);
            if state.dragging {
                state.dragging = false;
                ReleaseCapture();
                if !state.drag_moved {
                    state.handle_click(x, y, false);
                } else {
                    state.save_progress();
                }
            }
            0
        }
        WM_RBUTTONUP => {
            let x = loword_i16(lparam);
            let y = hiword_i16(lparam);
            state.handle_click(x, y, true);
            0
        }
        WM_MOUSEMOVE => {
            let x = loword_i16(lparam);
            let y = hiword_i16(lparam);
            if state.dragging {
                let dx = x - state.drag_last_x;
                let dy = y - state.drag_last_y;
                if (x - state.drag_start_x).abs() > 4 || (y - state.drag_start_y).abs() > 4 {
                    state.drag_moved = true;
                    state.follow_player = false;
                }
                let wp = state.cam.world_pixels();
                state.cam.center_u -= dx as f64 / wp;
                state.cam.center_v -= dy as f64 / wp;
                state.cam.clamp();
                state.drag_last_x = x;
                state.drag_last_y = y;
                state.invalidate();
            } else {
                let prev_row = state.hovered_row;
                state.update_hover(x, y);
                if state.hovered_row != prev_row {
                    state.invalidate();
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam >> 16) as u16 as i16) as i32;
            let mut pt = POINT {
                x: loword_i16(lparam),
                y: hiword_i16(lparam),
            };
            ScreenToClient(hwnd, &mut pt);
            if pt.x < state.sidebar_w() {
                let step = -delta / 120 * ROW_HEIGHT * 3;
                state.list_scroll = (state.list_scroll + step).clamp(0, state.max_list_scroll());
                state.invalidate();
            } else {
                let (mx, my, mw, mh) = state.map_rect();
                let zoom_step = if delta > 0 { 0.6 } else { -0.6 };
                state.cam.zoom_at(
                    zoom_step,
                    (pt.x - mx) as f64,
                    (pt.y - my) as f64,
                    mw as f64,
                    mh as f64,
                );
                state.update_hover(pt.x, pt.y);
                state.invalidate();
            }
            0
        }
        WM_KEYDOWN => {
            let vk = wparam as u16;
            match vk {
                x if x == VK_TAB => {
                    state.sidebar_open = !state.sidebar_open;
                    state.layout_controls();
                    state.invalidate();
                }
                x if x == VK_ESCAPE => {
                    state.dismiss_follow_tip();
                    state.selected_marker = None;
                    state.invalidate();
                }
                x if x == VK_RETURN => {
                    // Jump to first matched marker if searching
                    if let Some(ListRow::Marker(mi)) = state.list_rows.iter().find(|r| matches!(r, ListRow::Marker(_))) {
                        let mi = *mi;
                        state.jump_to_marker(mi);
                    }
                }
                0x44 => {
                    // D -> Day/Night toggle
                    state.night_mode = !state.night_mode;
                    state.save_progress();
                    state.invalidate();
                }
                0x48 => {
                    // H -> Hide/Show Found toggle
                    state.hide_collected = !state.hide_collected;
                    state.save_progress();
                    state.invalidate();
                }
                0x52 => {
                    // R -> Reset camera
                    state.cam = Camera::default();
                    state.save_progress();
                    state.invalidate();
                }
                0x46 => {
                    // F -> Focus search box
                    if !state.sidebar_open {
                        state.sidebar_open = true;
                        state.layout_controls();
                    }
                    SetFocus(state.search_hwnd);
                    state.invalidate();
                }
                0x47 => {
                    // G -> Toggle Follow Live Player
                    state.dismiss_follow_tip();
                    state.toggle_follow_player();
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            KillTimer(hwnd, IDT_LIVE_POLL);
            if state.show_follow_tip {
                state.seen_follow_tip = true;
            }
            state.save_progress();
            state.tiles.shutdown();
            state.screenshots.shutdown();
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn main() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let progress_path = exe_dir.join("progress.json");
    let progress = UserProgress::load(&progress_path);

    let client = Arc::new(HttpClient::new().expect("WinHTTP init failed"));

    let class_name = to_wide("GTAVIMapNativeClass");
    let title = to_wide("GTA VI Collectible Tracker (0 MB VRAM)");
    let hinst = unsafe { GetModuleHandleW(ptr::null()) };

    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class_name.as_ptr(),
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1280,
            800,
            ptr::null_mut(),
            ptr::null_mut(),
            hinst,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        return;
    }

    let font_regular = unsafe { make_font(15, false) };
    let font_bold = unsafe { make_font(15, true) };
    let font_small = unsafe { make_font(13, false) };
    let edit_bg_brush = unsafe { CreateSolidBrush(rgb_to_colorref(COL_BG)) };

    let edit_cls = to_wide("EDIT");
    let empty_w = to_wide("");
    let search_hwnd = unsafe {
        let h = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            edit_cls.as_ptr(),
            empty_w.as_ptr(),
            WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
            10,
            30,
            SIDEBAR_WIDTH - 20,
            24,
            hwnd,
            IDC_SEARCH_EDIT as HMENU,
            hinst,
            ptr::null(),
        );
        SendMessageW(h, WM_SETFONT, font_regular as WPARAM, 1);
        // Set placeholder banner text (EM_SETCUEBANNER = 0x1501)
        let cue = to_wide("Search categories or collectibles... (F)");
        SendMessageW(h, 0x1501, 1, cue.as_ptr() as LPARAM);
        h
    };

    let mut cam = Camera::default();
    if let (Some(u), Some(v)) = (progress.center_u, progress.center_v) {
        cam.center_u = u;
        cam.center_v = v;
    }
    if let Some(z) = progress.zoom {
        cam.zoom = z;
    }
    cam.clamp();

    let tiles = TileManager::new(
        Arc::clone(&client),
        exe_dir.join("cache").join("tiles"),
        hwnd as isize,
        WM_TILE_READY,
    );
    let screenshots = ScreenshotCache::new(
        Arc::clone(&client),
        exe_dir.join("cache").join("screenshots"),
        hwnd as isize,
        WM_TILE_READY,
    );

    let mut rc = RECT { left: 0, top: 0, right: 1280, bottom: 800 };
    unsafe { GetClientRect(hwnd, &mut rc) };

    let mut state = Box::new(AppState {
        hwnd,
        search_hwnd,
        font_regular,
        font_bold,
        font_small,
        edit_bg_brush,
        client,
        tiles,
        screenshots,
        data: MapData::default(),
        pending_data: Arc::new(Mutex::new(None)),
        loading_msg: "Starting...".into(),
        exe_dir,
        progress_path,
        collected: progress.collected,
        enabled_cats: progress.enabled_categories.unwrap_or_default(),
        hide_collected: progress.hide_collected,
        night_mode: progress.night_mode,
        sidebar_open: true,
        cam,
        canvas: PixelCanvas::new(),
        win_w: rc.right - rc.left,
        win_h: rc.bottom - rc.top,
        search_text: String::new(),
        list_scroll: 0,
        list_rows: Vec::new(),
        dragging: false,
        drag_moved: false,
        drag_start_x: 0,
        drag_start_y: 0,
        drag_last_x: 0,
        drag_last_y: 0,
        mouse_x: 0,
        mouse_y: 0,
        hovered_marker: None,
        selected_marker: None,
        hovered_row: None,
        live: LiveTracker::new(),
        follow_player: false,
        auto_followed_session: false,
        show_follow_tip: false,
        seen_follow_tip: progress.seen_follow_tip,
        save_bridge: Arc::new(Mutex::new(None)),
        save_crypto: Arc::new(Mutex::new(None)),
        pending_save_sync: Arc::new(Mutex::new(None)),
        last_synced_save: None,
        save_sync_in_flight: false,
    });

    state.live.poll();
    if let Some(ref p) = state.live.player {
        state.auto_followed_session = true;
        state.follow_player = true;
        state.cam.center_u = p.u;
        state.cam.center_v = p.v;
        if state.cam.zoom < 13.5 {
            state.cam.zoom = 13.5;
        }
        state.cam.clamp();
    } else if !state.seen_follow_tip {
        state.show_follow_tip = true;
    }
    state.start_data_load(false);
    let state_ptr = Box::into_raw(state);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        SetTimer(hwnd, IDT_LIVE_POLL, 200, None);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let mut msg = std::mem::zeroed::<MSG>();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Clean up boxed state and GDI handles.
        let s = Box::from_raw(state_ptr);
        DeleteObject(s.font_regular);
        DeleteObject(s.font_bold);
        DeleteObject(s.font_small);
        DeleteObject(s.edit_bg_brush);
    }
}
