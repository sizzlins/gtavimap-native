//! Asynchronous JPEG tile fetcher with disk cache and bounded in-memory LRU cache.

use crate::data::write_cache_atomic;
use crate::http::HttpClient;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

const TILE_HOST: &str = "map-tiles.b-cdn.net";
const SCREENSHOT_HOST: &str = "fbritoferreira.github.io";
/// Hard ceiling for decoded 256x256 BGRA tiles in RAM (320 tiles ~80 MB).
/// A maximized 4K view at a fractional zoom (tiles ~181 px on screen) needs
/// roughly 300 visible tiles; a smaller cap thrashes: visible tiles evict
/// each other and flip between sharp tiles and stretched parent fallbacks
/// on every repaint. The live budget is sized from the current view (see
/// `tile_budget_for_visible`), so this ceiling is only reached when a
/// maximized view really holds that many tiles.
pub(crate) const MAX_MEM_TILES: usize = 320;
/// Floor for the live tile budget, so a mostly off-world or tiny view still
/// keeps a small working set warm. At full zoom-out the whole map is one
/// tile; sixteen tiles (about 4 MB) still covers the parent chain a zoom
/// back in would walk through.
const MIN_MEM_TILES: usize = 16;
/// Pending tile requests; must exceed the largest visible tile count too,
/// or queued tiles get dropped and re-requested on every repaint.
const TILE_QUEUE_MAX: usize = 512;
const MAX_TILE_DIM: usize = 512;
const MAX_SHOT_DIM: usize = 4096;
const SHOT_DISK_BUDGET_BYTES: u64 = 64 * 1024 * 1024;
const MAX_MEM_SHOTS: usize = 32;
/// Decoded screenshots share a 4 MB byte budget; sizes vary with each
/// image, so a count-only cap could hold far more than intended. Evicted
/// shots re-decode from the disk WebP cache on the next hover.
const MAX_SHOT_BYTES: usize = 4 * 1024 * 1024;
const WORKER_THREADS: usize = 4;
// Two screenshot workers cap transient decoded-image buffers (up to 4x RGBA each)
// while hover/prefetch still loads quickly from the disk cache.
const SHOT_WORKERS: usize = 2;
/// Tooltip previews render <= 360px wide; downscaling on decode plus the
/// byte budget above keeps screenshot RAM bounded.
const MAX_SHOT_PREVIEW_W: u32 = 360;
/// Failed fetches retry after this long instead of staying blank until restart.
const RETRY_COOLDOWN: Duration = Duration::from_secs(60);
/// Disk budget for the tile cache; pruned oldest-first at startup.
const TILE_DISK_BUDGET_BYTES: u64 = 256 * 1024 * 1024;
/// Highest zoom pre-cached by the polite offline tile downloader (z=8..=14 is
/// 5,461 tiles / ~45 MB per style; zooming past 14 upscales z=14 from disk).
pub const PRECACHE_MAX_ZOOM: u32 = 14;
const PRECACHE_WORKERS: usize = 2;
const PRECACHE_REQUEST_DELAY: Duration = Duration::from_millis(25);

/// Tile budget for a view showing `visible` tiles: the visible set, plus
/// room for the parent tiles used as fallbacks while children load
/// (about a quarter of the child count) and a small pan margin (at least
/// eight tiles, so a one-tile view still has somewhere to pan into).
fn tile_budget_for_visible(visible: usize) -> usize {
    (visible + (visible / 4).max(8)).clamp(MIN_MEM_TILES, MAX_MEM_TILES)
}

/// Evict least recently used tiles until the cache fits `budget`.
fn trim_tiles(cache: &mut HashMap<TileKey, (u64, Arc<DecodedTile>)>, budget: usize) {
    while cache.len() > budget {
        let Some((&oldest_key, _)) = cache.iter().min_by_key(|(_, (c, _))| *c) else {
            break;
        };
        cache.remove(&oldest_key);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub night: bool,
    pub z: u32,
    pub x: i32,
    pub y: i32,
}

pub struct DecodedTile {
    pub width: u32,
    pub height: u32,
    /// Top-down 32-bit 0x00RRGGBB pixels (matches Win32 BI_RGB BGRA memory layout on little-endian).
    pub pixels: Vec<u32>,
}

struct SharedState {
    cache: HashMap<TileKey, (u64, Arc<DecodedTile>)>,
    lru_clock: u64,
    /// Live cap from the current view, at most `MAX_MEM_TILES`.
    tile_budget: usize,
    in_flight: HashSet<TileKey>,
    /// Recently failed tile keys plus the cached ancestor they fell back to offline,
    /// so evicting that ancestor (panning or `trim_idle`) reloads it immediately.
    failed: HashMap<TileKey, (Instant, Option<TileKey>)>,
    queue: VecDeque<TileKey>,
    shutdown: bool,
}

/// Batched access to the tile cache under a single lock acquisition for one frame.
pub struct TileBatch<'a> {
    st: &'a mut SharedState,
    enqueued: usize,
}

impl TileBatch<'_> {
    fn enqueue(&mut self, key: TileKey) {
        if self.st.in_flight.contains(&key) {
            // Bump re-requested queued tile to front so panning back loads it first.
            if let Some(pos) = self.st.queue.iter().position(|k| *k == key) {
                if pos > 0 {
                    if let Some(k) = self.st.queue.remove(pos) {
                        self.st.queue.push_front(k);
                    }
                }
            }
            return;
        }
        self.st.failed.remove(&key);
        self.st.in_flight.insert(key);
        // Push to front so most recently visible tiles load first.
        self.st.queue.push_front(key);
        if self.st.queue.len() > TILE_QUEUE_MAX {
            if let Some(dropped) = self.st.queue.pop_back() {
                self.st.in_flight.remove(&dropped);
            }
        }
        self.enqueued += 1;
    }

    pub fn get_or_request(&mut self, key: TileKey) -> Option<Arc<DecodedTile>> {
        if let Some(entry) = self.st.cache.get_mut(&key) {
            self.st.lru_clock += 1;
            entry.0 = self.st.lru_clock;
            return Some(Arc::clone(&entry.1));
        }
        if let Some(&(t, fallback)) = self.st.failed.get(&key) {
            if t.elapsed() < RETRY_COOLDOWN {
                if let Some(parent) = fallback {
                    let parent_failed = self
                        .st
                        .failed
                        .get(&parent)
                        .is_some_and(|(pt, _)| pt.elapsed() < RETRY_COOLDOWN);
                    if !self.st.cache.contains_key(&parent) && !parent_failed {
                        self.enqueue(parent);
                    }
                }
                return None;
            }
        }
        self.enqueue(key);
        None
    }

    pub fn get_cached(&mut self, key: TileKey) -> Option<Arc<DecodedTile>> {
        let entry = self.st.cache.get_mut(&key)?;
        self.st.lru_clock += 1;
        entry.0 = self.st.lru_clock;
        Some(Arc::clone(&entry.1))
    }
}

pub struct TileManager {
    state: Arc<(Mutex<SharedState>, Condvar)>,
}

impl TileManager {
    pub fn new(
        client: Arc<HttpClient>,
        cache_dir: PathBuf,
        hwnd: isize,
        wm_tile_ready: u32,
        prune_disk: bool,
    ) -> Self {
        let state = Arc::new((
            Mutex::new(SharedState {
                cache: HashMap::new(),
                lru_clock: 0,
                tile_budget: MAX_MEM_TILES,
                in_flight: HashSet::new(),
                failed: HashMap::new(),
                queue: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));

        if prune_disk {
            let prune_dir = cache_dir.clone();
            std::thread::spawn(move || prune_cache_dir(&prune_dir, TILE_DISK_BUDGET_BYTES));
        }

        for _ in 0..WORKER_THREADS {
            let st = Arc::clone(&state);
            let cli = Arc::clone(&client);
            let dir = cache_dir.clone();
            std::thread::spawn(move || worker_loop(st, cli, dir, hwnd, wm_tile_ready));
        }

        Self { state }
    }

    /// Update the view budget and resolve all tiles for a frame under one lock.
    pub fn with_batch<R>(&self, visible_tiles: usize, f: impl FnOnce(&mut TileBatch<'_>) -> R) -> R {
        let budget = tile_budget_for_visible(visible_tiles);
        let (lock, cvar) = &*self.state;
        let enqueued;
        let out = {
            let mut st = lock.lock().unwrap();
            st.tile_budget = budget;
            trim_tiles(&mut st.cache, budget);
            let mut batch = TileBatch {
                st: &mut st,
                enqueued: 0,
            };
            let out = f(&mut batch);
            enqueued = batch.enqueued;
            out
        };
        if enqueued == 1 {
            cvar.notify_one();
        } else if enqueued > 1 {
            cvar.notify_all();
        }
        out
    }

    /// Release most cached tiles while the map is idle in the background.
    /// The next foreground paint restores the view budget and reloads from disk.
    pub fn trim_idle(&self) {
        let (lock, _) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.tile_budget = MIN_MEM_TILES;
        trim_tiles(&mut st.cache, MIN_MEM_TILES);
        st.failed.retain(|_, (t, _)| t.elapsed() < RETRY_COOLDOWN);
    }

    pub fn clear_failed(&self) {
        let (lock, _) = &*self.state;
        lock.lock().unwrap().failed.clear();
    }

    pub fn shutdown(&self) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.shutdown = true;
        cvar.notify_all();
    }
}

#[cfg(test)]
impl TileManager {
    pub(crate) fn test_new_with_tiles(tiles: Vec<(TileKey, Arc<DecodedTile>)>) -> Self {
        let mut cache = HashMap::new();
        for (i, (key, tile)) in tiles.into_iter().enumerate() {
            cache.insert(key, ((i + 1) as u64, tile));
        }
        let lru_clock = cache.len() as u64;
        Self {
            state: Arc::new((
                Mutex::new(SharedState {
                    cache,
                    lru_clock,
                    tile_budget: MAX_MEM_TILES,
                    in_flight: HashSet::new(),
                    failed: HashMap::new(),
                    queue: VecDeque::new(),
                    shutdown: false,
                }),
                Condvar::new(),
            )),
        }
    }
}

// shortcut: pruning runs at startup only, so one very long session can still
// exceed the budget; upgrade to periodic pruning if disk use is ever reported.
fn collect_cache_files(
    dir: &Path,
    files: &mut Vec<(std::time::SystemTime, u64, PathBuf)>,
    total: &mut u64,
) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for f in entries.flatten() {
        let path = f.path();
        if path.is_dir() {
            collect_cache_files(&path, files, total);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) == Some("tmp") {
            if !crate::data::is_own_tmp_file(&path) {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        let Ok(meta) = f.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let Ok(mtime) = meta.modified() else { continue };
        *total += meta.len();
        files.push((mtime, meta.len(), path));
    }
}

fn prune_cache_dir(cache_dir: &Path, budget_bytes: u64) {
    let mut files = Vec::new();
    let mut total = 0u64;
    collect_cache_files(cache_dir, &mut files, &mut total);
    if total <= budget_bytes {
        return;
    }
    files.sort_by_key(|(t, _, _)| *t);
    for (_, size, path) in files {
        if total <= budget_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}

fn tile_disk_path(cache_dir: &Path, key: TileKey) -> PathBuf {
    let style = if key.night { "night" } else { "day" };
    cache_dir
        .join(style)
        .join(key.z.to_string())
        .join(format!("{}_{}.jpg", key.x, key.y))
}

fn tile_url_path(key: TileKey) -> String {
    let style = if key.night { "night" } else { "day" };
    format!("/assets/gtavi/{style}/{}/{}_{}.jpg", key.z, key.x, key.y)
}

fn read_disk_tile(cache_dir: &Path, key: TileKey) -> Option<DecodedTile> {
    let disk_path = tile_disk_path(cache_dir, key);
    let b = fs::read(&disk_path).ok()?;
    if !b.is_empty() {
        if let Some(t) = decode_jpeg_bgra(&b, MAX_TILE_DIM) {
            return Some(t);
        }
    }
    let _ = fs::remove_file(&disk_path);
    None
}

fn is_cached_jpeg(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else { return false };
    let mut header = [0u8; 2];
    f.read_exact(&mut header).is_ok() && header == [0xFF, 0xD8]
}

fn record_failed(
    failed: &mut HashMap<TileKey, (Instant, Option<TileKey>)>,
    key: TileKey,
    fallback: Option<TileKey>,
) {
    if failed.len() > 8192 {
        failed.retain(|_, (t, _)| t.elapsed() < RETRY_COOLDOWN);
        if failed.len() > 8192 {
            failed.clear();
        }
    }
    failed.insert(key, (Instant::now(), fallback));
}

/// Enumerate every map tile key for `night` across zoom `BASE_ZOOM..=max_zoom`.
pub fn precache_tile_keys(night: bool, max_zoom: u32) -> Vec<TileKey> {
    let max_z = max_zoom.clamp(crate::coords::BASE_ZOOM, crate::coords::MAX_TILE_ZOOM);
    let mut keys = Vec::new();
    for z in crate::coords::BASE_ZOOM..=max_z {
        let side = 1_i32 << (z - crate::coords::BASE_ZOOM);
        for ly in 0..side {
            for lx in 0..side {
                let (x, y) = crate::coords::local_to_tile(z, lx, ly);
                keys.push(TileKey { night, z, x, y });
            }
        }
    }
    keys
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrecacheStatus {
    pub night: bool,
    pub done: usize,
    pub total: usize,
    pub downloaded: usize,
    pub failed: usize,
    pub running: bool,
    pub cancelled: bool,
}

pub struct TilePrecache {
    cancel: Arc<AtomicBool>,
    status: Arc<Mutex<PrecacheStatus>>,
}

impl TilePrecache {
    pub fn start(
        client: Arc<HttpClient>,
        cache_dir: PathBuf,
        night: bool,
        hwnd: isize,
        wm_progress: u32,
    ) -> Self {
        let keys = precache_tile_keys(night, PRECACHE_MAX_ZOOM);
        Self::start_with_keys(client, cache_dir, night, keys, hwnd, wm_progress)
    }

    fn start_with_keys(
        client: Arc<HttpClient>,
        cache_dir: PathBuf,
        night: bool,
        keys: Vec<TileKey>,
        hwnd: isize,
        wm_progress: u32,
    ) -> Self {
        let total = keys.len();
        let cancel = Arc::new(AtomicBool::new(false));
        let status = Arc::new(Mutex::new(PrecacheStatus {
            night,
            done: 0,
            total,
            downloaded: 0,
            failed: 0,
            running: total > 0,
            cancelled: false,
        }));
        if total == 0 {
            if hwnd != 0 {
                unsafe { PostMessageW(hwnd as HWND, wm_progress, 0, 0) };
            }
            return Self { cancel, status };
        }
        let keys = Arc::new(keys);
        let next_idx = Arc::new(AtomicUsize::new(0));
        let workers = PRECACHE_WORKERS.min(total);
        let remaining = Arc::new(AtomicUsize::new(workers));
        for _ in 0..workers {
            let cli = Arc::clone(&client);
            let dir = cache_dir.clone();
            let ks = Arc::clone(&keys);
            let idx_ctr = Arc::clone(&next_idx);
            let rem = Arc::clone(&remaining);
            let stop = Arc::clone(&cancel);
            let st_arc = Arc::clone(&status);
            std::thread::spawn(move || {
                loop {
                    if stop.load(Ordering::Relaxed) || cli.is_offline() {
                        st_arc.lock().unwrap_or_else(|e| e.into_inner()).cancelled = true;
                        break;
                    }
                    let idx = idx_ctr.fetch_add(1, Ordering::Relaxed);
                    let Some(&key) = ks.get(idx) else { break };
                    let disk_path = tile_disk_path(&dir, key);
                    let mut fetched = false;
                    let mut ok = true;
                    if !is_cached_jpeg(&disk_path) {
                        fetched = true;
                        ok = cli
                            .get_https(TILE_HOST, &tile_url_path(key))
                            .ok()
                            .filter(|b| decode_jpeg_bgra(b, MAX_TILE_DIM).is_some())
                            .is_some_and(|b| write_cache_atomic(&disk_path, &b));
                    }
                    let notify = {
                        let mut st = st_arc.lock().unwrap_or_else(|e| e.into_inner());
                        st.done += 1;
                        if fetched {
                            if ok {
                                st.downloaded += 1;
                            } else {
                                st.failed += 1;
                            }
                        }
                        st.done.is_multiple_of(32)
                            || (fetched && st.downloaded.is_multiple_of(8))
                            || st.done == st.total
                    };
                    if notify && hwnd != 0 {
                        unsafe { PostMessageW(hwnd as HWND, wm_progress, 0, 0) };
                    }
                    if fetched && !stop.load(Ordering::Relaxed) && !cli.is_offline() {
                        std::thread::sleep(PRECACHE_REQUEST_DELAY);
                    }
                }
                if rem.fetch_sub(1, Ordering::AcqRel) == 1 {
                    st_arc.lock().unwrap_or_else(|e| e.into_inner()).running = false;
                    if hwnd != 0 {
                        unsafe { PostMessageW(hwnd as HWND, wm_progress, 0, 0) };
                    }
                }
            });
        }
        Self { cancel, status }
    }

    pub fn status(&self) -> PrecacheStatus {
        *self.status.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn worker_loop(
    state: Arc<(Mutex<SharedState>, Condvar)>,
    client: Arc<HttpClient>,
    cache_dir: PathBuf,
    hwnd: isize,
    wm_tile_ready: u32,
) {
    let (lock, cvar) = &*state;
    loop {
        let key = {
            let mut st = lock.lock().unwrap();
            while st.queue.is_empty() && !st.shutdown {
                st = cvar.wait(st).unwrap();
            }
            if st.shutdown {
                return;
            }
            match st.queue.pop_front() {
                Some(k) => k,
                None => continue,
            }
        };

        let mut resolved_key = key;
        let mut fallback_parent: Option<TileKey> = None;
        // Decode first, persist second: bad bytes (an HTML error page or a
        // truncated download) must never poison the disk cache. A bad disk
        // entry is deleted and refetched once instead of failing forever.
        let decoded = (|| -> Option<DecodedTile> {
            if let Some(t) = read_disk_tile(&cache_dir, key) {
                return Some(t);
            }
            if client.is_offline() {
                // Walk cached ancestors on disk so zooming past pre-cached levels
                // (e.g. z=15..20 with z=8..14 on disk) loads the sharpest tile available.
                let mut p = key;
                while p.z > crate::coords::BASE_ZOOM {
                    p.z -= 1;
                    p.x >>= 1;
                    p.y >>= 1;
                    if lock.lock().unwrap().cache.contains_key(&p) {
                        fallback_parent = Some(p);
                        return None;
                    }
                    if let Some(t) = read_disk_tile(&cache_dir, p) {
                        resolved_key = p;
                        fallback_parent = Some(p);
                        return Some(t);
                    }
                }
                return None;
            }
            let disk_path = tile_disk_path(&cache_dir, key);
            let b = client.get_https(TILE_HOST, &tile_url_path(key)).ok()?;
            let t = decode_jpeg_bgra(&b, MAX_TILE_DIM)?;
            write_cache_atomic(&disk_path, &b);
            Some(t)
        })();

        {
            let mut st = lock.lock().unwrap();
            st.in_flight.remove(&key);
            if st.shutdown {
                return;
            }
            if let Some(tile) = decoded {
                st.lru_clock += 1;
                let clock = st.lru_clock;
                st.cache.insert(resolved_key, (clock, Arc::new(tile)));
                if resolved_key != key {
                    record_failed(&mut st.failed, key, fallback_parent);
                }
                let budget = st.tile_budget;
                trim_tiles(&mut st.cache, budget);
                drop(st);
                if hwnd != 0 {
                    unsafe {
                        PostMessageW(hwnd as HWND, wm_tile_ready, 0, 0);
                    }
                }
            } else {
                record_failed(&mut st.failed, key, fallback_parent);
            }
        }
    }
}

fn decode_jpeg_bgra(bytes: &[u8], max_dim: usize) -> Option<DecodedTile> {
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(bytes, opts);
    // info() is empty until headers are parsed; parse them before checking size.
    decoder.decode_headers().ok()?;
    let info = decoder.info()?;
    let w = info.width as usize;
    let h = info.height as usize;
    if w == 0 || h == 0 || w > max_dim || h > max_dim {
        return None;
    }
    let raw = decoder.decode().ok()?;
    if raw.len() < w * h * 4 {
        return None;
    }
    let mut pixels = Vec::with_capacity(w * h);
    for chunk in raw.chunks_exact(4).take(w * h) {
        let px = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], 0]);
        pixels.push(px);
    }
    Some(DecodedTile {
        width: w as u32,
        height: h as u32,
        pixels,
    })
}

// --- Async WebP marker screenshot cache (pure CPU, 0 MB VRAM) ---

struct ShotState {
    cache: HashMap<String, (u64, Arc<DecodedTile>)>,
    lru_clock: u64,
    /// Sum of decoded pixel bytes currently cached, for the byte budget.
    cache_bytes: usize,
    in_flight: HashSet<String>,
    failed: HashMap<String, Instant>,
    queue: VecDeque<String>,
    shutdown: bool,
}

fn shot_bytes(img: &DecodedTile) -> usize {
    img.pixels.len() * size_of::<u32>()
}

/// Evict least recently used screenshots until both the count and byte
/// budgets fit. The newest entry is always kept, even if it alone is over.
fn trim_shots(st: &mut ShotState) {
    while st.cache.len() > 1 && (st.cache_bytes > MAX_SHOT_BYTES || st.cache.len() > MAX_MEM_SHOTS) {
        let Some((oldest_key, _, oldest_bytes)) = st
            .cache
            .iter()
            .min_by_key(|(_, (c, _))| *c)
            .map(|(k, (_, img))| (k.clone(), (), shot_bytes(img)))
        else {
            break;
        };
        if st.cache.remove(&oldest_key).is_some() {
            st.cache_bytes = st.cache_bytes.saturating_sub(oldest_bytes);
        } else {
            break;
        }
    }
}

fn cache_shot(st: &mut ShotState, rel: String, img: Arc<DecodedTile>) {
    if let Some((_, old)) = st.cache.remove(&rel) {
        st.cache_bytes = st.cache_bytes.saturating_sub(shot_bytes(&old));
    }
    st.lru_clock += 1;
    let clk = st.lru_clock;
    st.cache_bytes += shot_bytes(&img);
    st.cache.insert(rel, (clk, img));
    trim_shots(st);
}

pub struct ScreenshotCache {
    state: Arc<(Mutex<ShotState>, Condvar)>,
}

impl ScreenshotCache {
    pub fn new(
        client: Arc<HttpClient>,
        cache_dir: PathBuf,
        hwnd: isize,
        wm_ready: u32,
        prune_disk: bool,
    ) -> Self {
        let state = Arc::new((
            Mutex::new(ShotState {
                cache: HashMap::new(),
                lru_clock: 0,
                cache_bytes: 0,
                in_flight: HashSet::new(),
                failed: HashMap::new(),
                queue: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
        if prune_disk {
            let prune_dir = cache_dir.clone();
            std::thread::spawn(move || prune_cache_dir(&prune_dir, SHOT_DISK_BUDGET_BYTES));
        }
        for _ in 0..SHOT_WORKERS {
            let st = Arc::clone(&state);
            let cl = Arc::clone(&client);
            let cd = cache_dir.clone();
            std::thread::spawn(move || shot_worker(st, cl, cd, hwnd, wm_ready));
        }
        Self { state }
    }

    /// Returns cached decoded screenshot if ready, or enqueues high-priority front-of-queue fetch.
    pub fn get_or_request(&self, rel_path: &str) -> Option<Arc<DecodedTile>> {
        if rel_path.is_empty() {
            return None;
        }
        let (lock, cvar) = &*self.state;
        let st = &mut *lock.lock().unwrap();
        if let Some(entry) = st.cache.get_mut(rel_path) {
            st.lru_clock += 1;
            entry.0 = st.lru_clock;
            return Some(Arc::clone(&entry.1));
        }
        if st
            .failed
            .get(rel_path)
            .is_some_and(|t| t.elapsed() < RETRY_COOLDOWN)
        {
            return None;
        }
        st.failed.remove(rel_path);
        if st.in_flight.contains(rel_path) {
            // If already queued as a low-priority prefetch, bump it to the front.
            if let Some(pos) = st.queue.iter().position(|k| k == rel_path) {
                if pos > 0 {
                    if let Some(k) = st.queue.remove(pos) {
                        st.queue.push_front(k);
                    }
                }
            }
            return None;
        }
        let key = rel_path.to_string();
        st.in_flight.insert(key.clone());
        st.queue.push_front(key);
        if st.queue.len() > 16 {
            if let Some(dropped) = st.queue.pop_back() {
                st.in_flight.remove(&dropped);
            }
        }
        cvar.notify_one();
        None
    }

    /// Low-priority background prefetch for pins near the cursor (pushed to back of queue).
    pub fn prefetch(&self, rel_path: &str) {
        if rel_path.is_empty() {
            return;
        }
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        let failed_recently = st
            .failed
            .get(rel_path)
            .is_some_and(|t| t.elapsed() < RETRY_COOLDOWN);
        if st.cache.contains_key(rel_path)
            || st.in_flight.contains(rel_path)
            || failed_recently
            || st.queue.len() >= 12
        {
            return;
        }
        let key = rel_path.to_string();
        st.in_flight.insert(key.clone());
        st.queue.push_back(key);
        cvar.notify_one();
    }

    pub fn is_failed(&self, rel_path: &str) -> bool {
        let (lock, _) = &*self.state;
        lock.lock()
            .unwrap()
            .failed
            .get(rel_path)
            .is_some_and(|t| t.elapsed() < RETRY_COOLDOWN)
    }

    /// Drop decoded previews while the map is idle in the background; disk cache keeps them.
    pub fn release_cached(&self) {
        let (lock, _) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.cache.clear();
        st.cache_bytes = 0;
        st.failed.retain(|_, t| t.elapsed() < RETRY_COOLDOWN);
    }

    pub fn clear_failed(&self) {
        let (lock, _) = &*self.state;
        lock.lock().unwrap().failed.clear();
    }

    pub fn shutdown(&self) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.shutdown = true;
        cvar.notify_all();
    }
}

#[cfg(test)]
impl ScreenshotCache {
    pub(crate) fn test_new_with_shots(shots: Vec<(String, Arc<DecodedTile>)>) -> Self {
        let mut st = ShotState {
            cache: HashMap::new(),
            lru_clock: 0,
            cache_bytes: 0,
            in_flight: HashSet::new(),
            failed: HashMap::new(),
            queue: VecDeque::new(),
            shutdown: false,
        };
        for (rel, img) in shots {
            cache_shot(&mut st, rel, img);
        }
        Self {
            state: Arc::new((Mutex::new(st), Condvar::new())),
        }
    }
}

fn shot_worker(
    state: Arc<(Mutex<ShotState>, Condvar)>,
    client: Arc<HttpClient>,
    cache_dir: PathBuf,
    hwnd: isize,
    wm_ready: u32,
) {
    let (lock, cvar) = &*state;
    loop {
        let rel = {
            let mut st = lock.lock().unwrap();
            while st.queue.is_empty() && !st.shutdown {
                st = cvar.wait(st).unwrap();
            }
            if st.shutdown {
                return;
            }
            match st.queue.pop_front() {
                Some(k) => k,
                None => continue,
            }
        };

        // Hash the relative path so "..", trailing "/", DOS device names (CON/NUL),
        // and basename collisions can never escape cache_dir or race on disk.
        let disk_path = screenshot_disk_path(&cache_dir, &rel);

        // Same heal-on-decode-failure pattern as the tile worker.
        let decoded = (|| -> Option<DecodedTile> {
            if let Ok(b) = fs::read(&disk_path) {
                if !b.is_empty() {
                    if let Some(t) = decode_screenshot(&b) {
                        return Some(t);
                    }
                }
                let _ = fs::remove_file(&disk_path);
            }
            let url_path = format!("/gta6/{}", rel.trim_start_matches('/'));
            let b = client.get_https(SCREENSHOT_HOST, &url_path).ok()?;
            let t = decode_screenshot(&b)?;
            write_cache_atomic(&disk_path, &b);
            Some(t)
        })();

        {
            let mut st = lock.lock().unwrap();
            st.in_flight.remove(&rel);
            if st.shutdown {
                return;
            }
            if let Some(img) = decoded {
                cache_shot(&mut st, rel, Arc::new(img));
                drop(st);
                if hwnd != 0 {
                    unsafe {
                        PostMessageW(hwnd as HWND, wm_ready, 0, 0);
                    }
                }
            } else {
                if st.failed.len() > 8192 {
                    st.failed.retain(|_, t| t.elapsed() < RETRY_COOLDOWN);
                    if st.failed.len() > 8192 {
                        st.failed.clear();
                    }
                }
                st.failed.insert(rel, Instant::now());
            }
        }
    }
}

fn screenshot_disk_path(cache_dir: &Path, rel: &str) -> PathBuf {
    let digest = Sha256::digest(rel.as_bytes());
    cache_dir.join(format!("{digest:x}.img"))
}

/// Screenshots arrive as WebP or JPEG depending on the dataset entry. Sniff
/// the magic bytes instead of assuming WebP, and downscale JPEGs to the same
/// preview width the WebP path uses.
fn decode_screenshot(bytes: &[u8]) -> Option<DecodedTile> {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        decode_jpeg_bgra(bytes, MAX_SHOT_DIM).map(downscale_shot)
    } else {
        decode_webp_bgra(bytes)
    }
}

fn downscale_shot(tile: DecodedTile) -> DecodedTile {
    if tile.width <= MAX_SHOT_PREVIEW_W {
        return tile;
    }
    let dw = MAX_SHOT_PREVIEW_W as usize;
    let dh = (((tile.height as u64 * dw as u64) / tile.width as u64).max(1)) as usize;
    let tw = tile.width as usize;
    let mut pixels = Vec::with_capacity(dw * dh);
    for dy in 0..dh {
        let sy = ((dy as u64 * tile.height as u64) / dh as u64) as usize;
        for dx in 0..dw {
            let sx = ((dx as u64 * tw as u64) / dw as u64) as usize;
            pixels.push(tile.pixels[sy * tw + sx]);
        }
    }
    DecodedTile {
        width: dw as u32,
        height: dh as u32,
        pixels,
    }
}

fn decode_webp_bgra(bytes: &[u8]) -> Option<DecodedTile> {
    let mut dec = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).ok()?;
    let (w, h) = dec.dimensions();
    if w == 0 || h == 0 || w > 4096 || h > 4096 {
        return None;
    }
    let bpp = if dec.has_alpha() { 4usize } else { 3usize };
    let mut raw = vec![0u8; dec.output_buffer_size()?];
    dec.read_image(&mut raw).ok()?;
    let count = (w as usize) * (h as usize);
    if raw.len() < count * bpp {
        return None;
    }
    if w <= MAX_SHOT_PREVIEW_W {
        let mut pixels = Vec::with_capacity(count);
        for chunk in raw.chunks_exact(bpp).take(count) {
            let r = chunk[0] as u32;
            let g = chunk[1] as u32;
            let b = chunk[2] as u32;
            pixels.push((r << 16) | (g << 8) | b);
        }
        return Some(DecodedTile {
            width: w,
            height: h,
            pixels,
        });
    }
    // Downscale wide screenshots to MAX_SHOT_PREVIEW_W using nearest-neighbor sampling so RAM stays tiny.
    let dw = MAX_SHOT_PREVIEW_W;
    let dh = ((h as u64 * dw as u64) / w as u64).max(1) as u32;
    let mut pixels = Vec::with_capacity((dw as usize) * (dh as usize));
    for dy in 0..dh {
        let sy = ((dy as u64 * h as u64) / dh as u64) as usize;
        let row_off = sy * (w as usize);
        for dx in 0..dw {
            let sx = ((dx as u64 * w as u64) / dw as u64) as usize;
            let idx = (row_off + sx) * bpp;
            let r = raw[idx] as u32;
            let g = raw[idx + 1] as u32;
            let b = raw[idx + 2] as u32;
            pixels.push((r << 16) | (g << 8) | b);
        }
    }
    Some(DecodedTile {
        width: dw,
        height: dh,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coords::{Camera, BASE_ZOOM as CZOOM};

    /// Tiles draw_tiles would touch for a viewport: same span math as render.rs.
    fn visible_tiles(w: f64, h: f64, cam: &Camera) -> usize {
        let tz = (cam.zoom.round() as u32).clamp(CZOOM, 17);
        let ts = (1_i32 << (tz - CZOOM)) as f64;
        let (u0, v0) = cam.viewport_to_uv(0.0, 0.0, w, h);
        let (u1, v1) = cam.viewport_to_uv(w, h, w, h);
        let lx0 = ((u0 * ts).floor() as i32).max(0);
        let lx1 = ((u1 * ts).floor() as i32).min(ts as i32 - 1);
        let ly0 = ((v0 * ts).floor() as i32).max(0);
        let ly1 = ((v1 * ts).floor() as i32).min(ts as i32 - 1);
        if lx1 < lx0 || ly1 < ly0 {
            0
        } else {
            ((lx1 - lx0 + 1) * (ly1 - ly0 + 1)) as usize
        }
    }

    #[test]
    fn cache_and_queue_caps_cover_worst_case_visible_tiles() {
        // Regression: at 64 tiles / 64 queued, a maximized 4K view needed
        // 180-300 tiles, so tiles evicted and re-requested every repaint and
        // the map flickered between sharp tiles and parent fallbacks.
        let mut worst = 0usize;
        for zoom_tenths in 80..=170 {
            let zoom = zoom_tenths as f64 / 10.0;
            let cam = Camera { center_u: 0.529_68, center_v: 0.703_80, zoom, rotation: 0.0 };
            for &(w, h) in &[(3840.0, 2160.0), (3504.0, 2134.0), (2560.0, 1440.0)] {
                worst = worst.max(visible_tiles(w, h, &cam));
            }
        }
        assert!(
            worst <= MAX_MEM_TILES,
            "worst-case visible tiles {worst} exceeds cache cap {MAX_MEM_TILES}"
        );
        assert!(
            worst <= TILE_QUEUE_MAX,
            "worst-case visible tiles {worst} exceeds queue cap {TILE_QUEUE_MAX}"
        );
    }

    #[test]
    fn tile_budget_covers_visible_set_and_shrinks_for_small_views() {
        for visible in 0..=MAX_MEM_TILES {
            let budget = tile_budget_for_visible(visible);
            assert!(budget >= visible, "budget {budget} below visible {visible}");
            assert!(budget <= MAX_MEM_TILES);
        }
        // A small window showing roughly 30 tiles budgets far under the
        // ceiling instead of retaining the full 320-tile working set.
        assert!(tile_budget_for_visible(30) <= 48);
        // Full zoom-out shows one tile and sits on the floor.
        assert_eq!(tile_budget_for_visible(1), MIN_MEM_TILES);
        assert_eq!(tile_budget_for_visible(300), MAX_MEM_TILES);
    }

    #[test]
    fn trim_tiles_evicts_least_recently_used_first() {
        let key = |i: i32| TileKey { night: false, z: 8, x: i, y: 0 };
        let tile = || Arc::new(DecodedTile { width: 1, height: 1, pixels: vec![0] });
        let mut cache: HashMap<TileKey, (u64, Arc<DecodedTile>)> =
            (0..10).map(|i| (key(i), (i as u64, tile()))).collect();
        trim_tiles(&mut cache, 4);
        assert_eq!(cache.len(), 4);
        for i in 6..10 {
            assert!(cache.contains_key(&key(i)), "newest {i} kept");
        }
        assert!(!cache.contains_key(&key(0)));
    }

    #[test]
    fn jpeg_tiles_and_screenshots_decode() {
        let jpg = include_bytes!("../assets/waypoint-sync.jpg");
        // Oversized JPEG must be rejected under the tile cap (512 px),
        // while still decoding under the screenshot cap (4096 px).
        assert!(decode_jpeg_bgra(jpg, MAX_TILE_DIM).is_none());
        let tile = decode_jpeg_bgra(jpg, MAX_SHOT_DIM).expect("JPEG decodes");
        assert!(tile.width as usize > MAX_TILE_DIM && tile.height as usize > MAX_TILE_DIM);
        assert_eq!(tile.pixels.len(), (tile.width as usize) * (tile.height as usize));
        let shot = decode_screenshot(jpg).expect("JPEG screenshot decodes");
        assert!(shot.width <= MAX_SHOT_PREVIEW_W);
    }

    #[test]
    fn prune_screenshot_cache_evicts_oldest_and_drops_tmp() {
        let dir = std::env::temp_dir().join(format!("gtavimap_shot_prune_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("stale.tmp"), vec![0u8; 64]).unwrap();
        fs::write(dir.join("old.img"), vec![1u8; 100]).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(dir.join("new.img"), vec![2u8; 100]).unwrap();

        prune_cache_dir(&dir, 120);
        assert!(!dir.join("stale.tmp").exists());
        assert!(!dir.join("old.img").exists());
        assert!(dir.join("new.img").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn shot_cache_trims_by_bytes_and_keeps_newest() {
        let mut st = ShotState {
            cache: HashMap::new(),
            lru_clock: 0,
            cache_bytes: 0,
            in_flight: HashSet::new(),
            failed: HashMap::new(),
            queue: VecDeque::new(),
            shutdown: false,
        };
        // Each fake shot decodes to about 1.2 MB, so only a few fit the budget.
        for i in 0..10 {
            let img = Arc::new(DecodedTile { width: 300, height: 1000, pixels: vec![0; 300_000] });
            cache_shot(&mut st, format!("shot{i}.webp"), img);
        }
        assert!(st.cache_bytes <= MAX_SHOT_BYTES, "bytes {}", st.cache_bytes);
        assert!(st.cache.len() < 10);
        assert!(st.cache.contains_key("shot9.webp"));
        assert!(!st.cache.contains_key("shot0.webp"));
        let summed: usize = st.cache.values().map(|(_, img)| shot_bytes(img)).sum();
        assert_eq!(summed, st.cache_bytes);
    }

    #[test]
    fn screenshot_disk_path_blocks_traversal_device_names_and_collisions() {
        let dir = Path::new(r"C:\cache\screenshots");
        for bad in ["foo/..", ".", "images/foo/", "images/CON.webp", "images/NUL"] {
            let p = screenshot_disk_path(dir, bad);
            assert_eq!(p.parent(), Some(dir), "escaped cache_dir for {bad}");
            assert!(p.extension().and_then(|e| e.to_str()) == Some("img"));
        }
        assert_ne!(
            screenshot_disk_path(dir, "a/001.webp"),
            screenshot_disk_path(dir, "b/001.webp")
        );
    }

    #[test]
    fn tile_budget_exact_clamps_and_trim_noops() {
        assert_eq!(tile_budget_for_visible(0), MIN_MEM_TILES);
        assert_eq!(tile_budget_for_visible(1), MIN_MEM_TILES);
        assert_eq!(tile_budget_for_visible(30), 38);
        assert_eq!(tile_budget_for_visible(320), MAX_MEM_TILES);
        assert_eq!(tile_budget_for_visible(10_000), MAX_MEM_TILES);
        let key = |i: i32| TileKey { night: true, z: 8, x: i, y: 0 };
        let tile = || Arc::new(DecodedTile { width: 1, height: 1, pixels: vec![0] });
        let mut cache: HashMap<TileKey, (u64, Arc<DecodedTile>)> =
            (0..3).map(|i| (key(i), (i as u64, tile()))).collect();
        trim_tiles(&mut cache, 10);
        assert_eq!(cache.len(), 3, "over-budget trim must not evict when under budget");
        trim_tiles(&mut cache, 0);
        assert!(cache.is_empty());
    }

    #[test]
    fn prune_tile_cache_removes_temp_files_and_keeps_small_cache() {
        let dir = std::env::temp_dir().join(format!("gtavimap_tile_prune_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let day = dir.join("day").join("8");
        let night = dir.join("night").join("9");
        fs::create_dir_all(&day).unwrap();
        fs::create_dir_all(&night).unwrap();
        fs::write(day.join("15.jpg"), vec![1u8; 32]).unwrap();
        fs::write(day.join("leftover.tmp"), vec![2u8; 16]).unwrap();
        let own_tmp = day.join(format!("15.jpg.{}.0.tmp", std::process::id()));
        fs::write(&own_tmp, vec![4u8; 16]).unwrap();
        fs::write(night.join("15.jpg"), vec![3u8; 32]).unwrap();
        prune_cache_dir(&dir, TILE_DISK_BUDGET_BYTES);
        assert!(day.join("15.jpg").exists());
        assert!(night.join("15.jpg").exists());
        assert!(!day.join("leftover.tmp").exists());
        assert!(own_tmp.exists(), "in-flight .tmp from current pid must not be deleted");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_image_bytes_are_rejected_without_panicking() {
        for bad in [&b""[..], b"not an image", b"\xFF\xD8truncated", b"RIFF\0\0\0\0WEBP"] {
            assert!(decode_jpeg_bgra(bad, MAX_SHOT_DIM).is_none());
            assert!(decode_screenshot(bad).is_none());
            assert!(decode_webp_bgra(bad).is_none());
        }
        let webp = include_bytes!("../assets/icons.webp");
        let decoded = decode_webp_bgra(webp).expect("bundled icons.webp decodes");
        assert_eq!(decoded.pixels.len(), decoded.width as usize * decoded.height as usize);
    }

    #[test]
    fn downscale_shot_resizes_wide_images_and_leaves_small_ones_untouched() {
        let src: Vec<u32> = (0..720 * 3).map(|i| (i as u32) * 13).collect();
        let small = downscale_shot(DecodedTile { width: 720, height: 3, pixels: src.clone() });
        assert_eq!((small.width, small.height), (MAX_SHOT_PREVIEW_W, 1));
        assert_eq!(small.pixels.len(), 360);
        assert_eq!(small.pixels[0], src[0]);
        assert_eq!(small.pixels[1], src[2]);
        assert_eq!(small.pixels[359], src[718]);

        let mut pixels = vec![7u32; 100 * 50];
        pixels[0] = 42;
        let unchanged = downscale_shot(DecodedTile { width: 100, height: 50, pixels: pixels.clone() });
        assert_eq!((unchanged.width, unchanged.height), (100, 50));
        assert_eq!(unchanged.pixels, pixels);
    }

    #[test]
    fn tile_manager_get_cached_bumps_lru_and_view_budget_evicts_oldest() {
        let dir = std::env::temp_dir().join(format!("gtavimap_tile_mgr_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let client = Arc::new(HttpClient::new().unwrap());
        let mgr = TileManager::new(client, dir.join("tiles"), 0, 0, true);
        let key = |i: i32| TileKey { night: false, z: 8, x: i, y: 0 };
        {
            let (lock, _) = &*mgr.state;
            let mut st = lock.lock().unwrap();
            for i in 0..40 {
                let img = Arc::new(DecodedTile { width: 1, height: 1, pixels: vec![i as u32] });
                st.cache.insert(key(i), ((i + 1) as u64, img));
            }
            st.lru_clock = 40;
        }
        mgr.with_batch(40, |b| {
            assert!(b.get_cached(key(99)).is_none());
            let hit = b.get_cached(key(0)).expect("cached tile returned");
            assert_eq!(hit.pixels, vec![0]);
        });
        // get_cached marked key(0) as most recently used (clock 41).
        mgr.with_batch(1, |b| {
            assert!(b.get_cached(key(0)).is_some());
            assert!(b.get_cached(key(39)).is_some());
            assert!(b.get_cached(key(25)).is_some());
            assert!(b.get_cached(key(24)).is_none());
            assert!(b.get_cached(key(1)).is_none());
        });
        {
            let (lock, _) = &*mgr.state;
            let st = lock.lock().unwrap();
            assert_eq!(st.cache.len(), MIN_MEM_TILES);
            assert_eq!(st.tile_budget, MIN_MEM_TILES);
        }
        // Raising the budget never fabricates entries for evicted keys.
        mgr.with_batch(10_000, |_| {});
        {
            let (lock, _) = &*mgr.state;
            let st = lock.lock().unwrap();
            assert_eq!(st.tile_budget, MAX_MEM_TILES);
            assert_eq!(st.cache.len(), MIN_MEM_TILES);
        }
        mgr.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tile_manager_get_or_request_hits_cache_requeues_and_honors_retry_cooldown() {
        let key = |x: i32| TileKey { night: false, z: 8, x, y: 0 };
        let (k_cached, k1, k2, k3) = (key(1), key(2), key(3), key(4));
        let tile = Arc::new(DecodedTile { width: 1, height: 1, pixels: vec![7] });
        let mgr = TileManager::test_new_with_tiles(vec![(k_cached, tile)]);
        mgr.with_batch(16, |b| {
            assert_eq!(b.get_or_request(k_cached).unwrap().pixels, vec![7]);
            assert!(b.get_or_request(k1).is_none());
            assert!(b.get_or_request(k2).is_none());
        });
        {
            let (lock, _) = &*mgr.state;
            let st = lock.lock().unwrap();
            assert_eq!(st.queue.iter().copied().collect::<Vec<_>>(), vec![k2, k1]);
            assert!(st.in_flight.contains(&k1) && st.in_flight.contains(&k2));
            assert_eq!(st.queue.len(), 2, "re-request must not duplicate queue entries");
        }
        // Re-requesting a queued tile bumps it to the front.
        assert!(mgr.with_batch(16, |b| b.get_or_request(k1)).is_none());
        {
            let (lock, _) = &*mgr.state;
            let st = lock.lock().unwrap();
            assert_eq!(st.queue.iter().copied().collect::<Vec<_>>(), vec![k1, k2]);
        }
        // Recent failure returns None without queueing.
        {
            let (lock, _) = &*mgr.state;
            let mut st = lock.lock().unwrap();
            st.failed.insert(k3, (Instant::now(), None));
        }
        assert!(mgr.with_batch(16, |b| b.get_or_request(k3)).is_none());
        {
            let (lock, _) = &*mgr.state;
            let st = lock.lock().unwrap();
            assert!(!st.queue.contains(&k3) && !st.in_flight.contains(&k3));
        }
        // Once the cooldown expires, the failure is cleared and the tile requeued.
        {
            let (lock, _) = &*mgr.state;
            let mut st = lock.lock().unwrap();
            st.failed.insert(
                k3,
                (
                    Instant::now().checked_sub(Duration::from_secs(3600)).expect("old instant"),
                    None,
                ),
            );
        }
        assert!(mgr.with_batch(16, |b| b.get_or_request(k3)).is_none());
        {
            let (lock, _) = &*mgr.state;
            let st = lock.lock().unwrap();
            assert_eq!(st.queue.front().copied(), Some(k3));
            assert!(st.in_flight.contains(&k3) && !st.failed.contains_key(&k3));
        }

        // Queue cap drops the oldest request and releases it from in_flight.
        let mgr = TileManager::test_new_with_tiles(Vec::new());
        mgr.with_batch(16, |b| {
            for x in 0..=(TILE_QUEUE_MAX as i32) {
                assert!(b.get_or_request(key(x)).is_none());
            }
        });
        let (lock, _) = &*mgr.state;
        let st = lock.lock().unwrap();
        assert_eq!(st.queue.len(), TILE_QUEUE_MAX);
        assert_eq!(st.in_flight.len(), TILE_QUEUE_MAX);
        assert_eq!(st.queue.front().copied(), Some(key(TILE_QUEUE_MAX as i32)));
        assert!(!st.queue.contains(&key(0)) && !st.in_flight.contains(&key(0)));
    }

    #[test]
    fn idle_trim_releases_tile_and_screenshot_cache_memory() {
        let tile = || Arc::new(DecodedTile { width: 1, height: 1, pixels: vec![0] });
        let tiles: Vec<(TileKey, Arc<DecodedTile>)> = (0..40)
            .map(|i| (TileKey { night: false, z: 12, x: i, y: 0 }, tile()))
            .collect();
        let mgr = TileManager::test_new_with_tiles(tiles);
        mgr.trim_idle();
        assert!(mgr.state.0.lock().unwrap().cache.len() <= MIN_MEM_TILES);

        let sc = ScreenshotCache::test_new_with_shots(vec![
            ("a.webp".into(), Arc::new(DecodedTile { width: 2, height: 1, pixels: vec![1, 2] })),
            ("b.webp".into(), Arc::new(DecodedTile { width: 2, height: 1, pixels: vec![3, 4] })),
        ]);
        assert_eq!(sc.state.0.lock().unwrap().cache.len(), 2);
        sc.release_cached();
        let st = sc.state.0.lock().unwrap();
        assert!(st.cache.is_empty());
        assert_eq!(st.cache_bytes, 0);
    }

    #[test]
    fn screenshot_cache_get_or_request_prefetch_and_failure_cooldown() {
        let cached = Arc::new(DecodedTile { width: 1, height: 1, pixels: vec![5] });
        let sc = ScreenshotCache::test_new_with_shots(vec![("cached.webp".into(), cached)]);
        let queue = |sc: &ScreenshotCache| -> Vec<String> {
            let (lock, _) = &*sc.state;
            lock.lock().unwrap().queue.iter().cloned().collect()
        };

        assert!(sc.get_or_request("").is_none());
        assert!(queue(&sc).is_empty());
        assert_eq!(sc.get_or_request("cached.webp").unwrap().pixels, vec![5]);
        assert!(queue(&sc).is_empty());

        assert!(sc.get_or_request("a.webp").is_none());
        assert!(sc.get_or_request("b.webp").is_none());
        assert_eq!(queue(&sc), vec!["b.webp", "a.webp"]);
        // Re-requesting an already queued shot bumps it to the front, no dupes.
        assert!(sc.get_or_request("a.webp").is_none());
        assert_eq!(queue(&sc), vec!["a.webp", "b.webp"]);

        // Low-priority prefetch appends once and skips cached/empty/duplicate paths.
        sc.prefetch("c.webp");
        sc.prefetch("d.webp");
        sc.prefetch("a.webp");
        sc.prefetch("cached.webp");
        sc.prefetch("");
        assert_eq!(queue(&sc), vec!["a.webp", "b.webp", "c.webp", "d.webp"]);

        // Recent failure blocks both normal requests and prefetch, and reports is_failed.
        {
            let (lock, _) = &*sc.state;
            lock.lock().unwrap().failed.insert("bad.webp".into(), Instant::now());
        }
        assert!(sc.is_failed("bad.webp"));
        assert!(!sc.is_failed("a.webp"));
        assert!(sc.get_or_request("bad.webp").is_none());
        sc.prefetch("bad.webp");
        assert_eq!(queue(&sc).len(), 4);
        // Expired cooldown: request retries and clears the failed entry.
        {
            let (lock, _) = &*sc.state;
            lock.lock().unwrap().failed.insert(
                "bad.webp".into(),
                Instant::now().checked_sub(Duration::from_secs(3600)).expect("old instant"),
            );
        }
        assert!(!sc.is_failed("bad.webp"));
        assert!(sc.get_or_request("bad.webp").is_none());
        assert_eq!(queue(&sc).first().map(String::as_str), Some("bad.webp"));
        {
            let (lock, _) = &*sc.state;
            let st = lock.lock().unwrap();
            assert!(!st.failed.contains_key("bad.webp") && st.in_flight.contains("bad.webp"));
        }

        // prefetch caps its low-priority queue at 12 entries.
        let sc = ScreenshotCache::test_new_with_shots(Vec::new());
        for i in 0..15 {
            sc.prefetch(&format!("p{i}.webp"));
        }
        assert_eq!(queue(&sc), (0..12).map(|i| format!("p{i}.webp")).collect::<Vec<_>>());
        {
            let (lock, _) = &*sc.state;
            let st = lock.lock().unwrap();
            assert_eq!(st.in_flight.len(), 12);
            assert!(!st.in_flight.contains("p12.webp"));
        }

        // Normal requests cap the queue at 16 and drop the oldest key from in_flight.
        let sc = ScreenshotCache::test_new_with_shots(Vec::new());
        for i in 0..17 {
            assert!(sc.get_or_request(&format!("g{i}.webp")).is_none());
        }
        let q = queue(&sc);
        assert_eq!(q.len(), 16);
        assert_eq!(q.first().map(String::as_str), Some("g16.webp"));
        assert_eq!(q.last().map(String::as_str), Some("g1.webp"));
        let (lock, _) = &*sc.state;
        let st = lock.lock().unwrap();
        assert_eq!(st.in_flight.len(), 16);
        assert!(!st.in_flight.contains("g0.webp"));
    }

    #[test]
    fn tile_manager_with_batch_resolves_cached_and_enqueues_missing_once() {
        let k_hit = TileKey { night: false, z: 10, x: 1, y: 1 };
        let k_miss = TileKey { night: false, z: 10, x: 2, y: 2 };
        let tile = Arc::new(DecodedTile { width: 1, height: 1, pixels: vec![0x112233] });
        let mgr = TileManager::test_new_with_tiles(vec![(k_hit, tile)]);

        let (hit, miss, peek) = mgr.with_batch(4, |b| {
            (
                b.get_or_request(k_hit).is_some(),
                b.get_or_request(k_miss).is_none(),
                b.get_cached(k_hit).is_some(),
            )
        });
        assert!(hit && miss && peek);
        let (lock, _) = &*mgr.state;
        let st = lock.lock().unwrap();
        assert_eq!(st.tile_budget, tile_budget_for_visible(4));
        assert!(st.in_flight.contains(&k_miss));
        assert_eq!(st.queue.front(), Some(&k_miss));
    }

    #[test]
    fn precache_tile_keys_covers_full_grid_for_zoom_range() {
        let z8 = precache_tile_keys(false, 8);
        assert_eq!(z8, vec![TileKey { night: false, z: 8, x: 127, y: 127 }]);

        let z9 = precache_tile_keys(true, 9);
        assert_eq!(z9.len(), 1 + 4);
        assert!(z9.iter().all(|k| k.night));
        assert_eq!(z9[1], TileKey { night: true, z: 9, x: 254, y: 254 });
        assert_eq!(z9[4], TileKey { night: true, z: 9, x: 255, y: 255 });

        let z14 = precache_tile_keys(false, PRECACHE_MAX_ZOOM);
        assert_eq!(z14.len(), 1 + 4 + 16 + 64 + 256 + 1024 + 4096);
    }

    #[test]
    fn precache_skips_valid_disk_tiles_and_stops_when_offline() {
        let dir = std::env::temp_dir().join(format!("gtavimap_precache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let keys = precache_tile_keys(false, 9);
        for &k in &keys {
            let p = tile_disk_path(&dir, k);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            // Minimal JPEG SOI header is enough for the fast disk-presence check.
            fs::write(&p, [0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
        }
        // Online client with all tiles already on disk finishes with 0 downloads and 0 failures.
        let client = Arc::new(HttpClient::new().unwrap());
        let pc = TilePrecache::start_with_keys(
            Arc::clone(&client),
            dir.clone(),
            false,
            keys.clone(),
            0,
            0,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while pc.status().running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let st = pc.status();
        assert!(!st.running && !st.cancelled);
        assert_eq!((st.done, st.total, st.downloaded, st.failed), (5, 5, 0, 0));

        // Offline client cancels cleanly without making any network call.
        let offline = Arc::new(HttpClient::with_offline(true).unwrap());
        let pc_off = TilePrecache::start_with_keys(offline, dir.clone(), false, keys, 0, 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        while pc_off.status().running && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let st_off = pc_off.status();
        assert!(!st_off.running && st_off.cancelled);
        assert_eq!(st_off.downloaded, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_tile_worker_loads_cached_ancestor_from_disk() {
        let dir = std::env::temp_dir().join(format!("gtavimap_offline_anc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let tiles_dir = dir.join("tiles");
        // Write a real valid 1x1 JPEG at z=14, request its missing z=16 child offline.
        let z14 = TileKey { night: false, z: 14, x: 8128, y: 8128 };
        let z16 = TileKey { night: false, z: 16, x: 8128 << 2, y: 8128 << 2 };
        let p = tile_disk_path(&tiles_dir, z14);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        // Minimal valid 2x2 RGB JPEG.
        const JPEG_2X2: &[u8] = &[
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x01, 0x00, 0x60,
            0x00, 0x60, 0x00, 0x00, 0xFF, 0xDB, 0x00, 0x43, 0x00, 0x03, 0x02, 0x02, 0x03, 0x02, 0x02, 0x03,
            0x03, 0x03, 0x03, 0x04, 0x03, 0x03, 0x04, 0x05, 0x08, 0x05, 0x05, 0x04, 0x04, 0x05, 0x0A, 0x07,
            0x07, 0x06, 0x08, 0x0C, 0x0A, 0x0C, 0x0C, 0x0B, 0x0A, 0x0B, 0x0B, 0x0D, 0x0E, 0x12, 0x10, 0x0D,
            0x0E, 0x11, 0x0E, 0x0B, 0x0B, 0x10, 0x16, 0x10, 0x11, 0x13, 0x14, 0x15, 0x15, 0x15, 0x0C, 0x0F,
            0x17, 0x18, 0x16, 0x14, 0x18, 0x12, 0x14, 0x15, 0x14, 0xFF, 0xDB, 0x00, 0x43, 0x01, 0x03, 0x04,
            0x04, 0x05, 0x04, 0x05, 0x09, 0x05, 0x05, 0x09, 0x14, 0x0D, 0x0B, 0x0D, 0x14, 0x14, 0x14, 0x14,
            0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14,
            0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14,
            0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0xFF, 0xC0,
            0x00, 0x11, 0x08, 0x00, 0x02, 0x00, 0x02, 0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11,
            0x01, 0xFF, 0xC4, 0x00, 0x1F, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09,
            0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05,
            0x05, 0x04, 0x04, 0x00, 0x00, 0x01, 0x7D, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
            0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23,
            0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17,
            0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A,
            0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A,
            0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A,
            0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99,
            0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7,
            0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5,
            0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1,
            0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFF, 0xC4, 0x00, 0x1F, 0x01, 0x00, 0x03,
            0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01,
            0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0xFF, 0xC4, 0x00, 0xB5, 0x11, 0x00,
            0x02, 0x01, 0x02, 0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77, 0x00,
            0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13,
            0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0, 0x15,
            0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26, 0x27,
            0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
            0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
            0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88,
            0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6,
            0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4,
            0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE2,
            0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9,
            0xFA, 0xFF, 0xDA, 0x00, 0x0C, 0x03, 0x01, 0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3F, 0x00, 0xFC,
            0xAA, 0xA2, 0x8A, 0x28, 0x03, 0xFF, 0xD9,
        ];
        assert!(decode_jpeg_bgra(JPEG_2X2, MAX_TILE_DIM).is_some(), "fixture JPEG must decode");
        fs::write(&p, JPEG_2X2).unwrap();

        let client = Arc::new(HttpClient::with_offline(true).unwrap());
        let mgr = TileManager::new(client, tiles_dir, 0, 0, false);
        mgr.with_batch(4, |b| {
            assert!(b.get_or_request(z16).is_none());
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut loaded = false;
        while Instant::now() < deadline {
            loaded = mgr.with_batch(4, |b| b.get_cached(z14).is_some());
            if loaded {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(loaded, "offline worker should decode cached z=14 ancestor into RAM");
        {
            let (lock, _) = &*mgr.state;
            let st = lock.lock().unwrap();
            assert_eq!(
                st.failed.get(&z16).map(|&(_, parent)| parent),
                Some(Some(z14)),
                "missing z=16 child should record z=14 fallback parent"
            );
        }
        // Even if z=14 is evicted from RAM (e.g. after Alt+Tab trim_idle or panning) while
        // z=16 is still inside its 60s failure cooldown, requesting z=16 reloads z=14 immediately.
        {
            let (lock, _) = &*mgr.state;
            lock.lock().unwrap().cache.clear();
        }
        mgr.with_batch(4, |b| {
            assert!(b.get_or_request(z16).is_none());
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut reloaded = false;
        while Instant::now() < deadline {
            reloaded = mgr.with_batch(4, |b| b.get_cached(z14).is_some());
            if reloaded {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(reloaded, "evicted z=14 ancestor should reload from disk despite z=16 cooldown");

        // write_cache_atomic reports false when the target path cannot be created.
        let blocker = dir.join("not_a_dir");
        fs::write(&blocker, b"x").unwrap();
        assert!(!write_cache_atomic(&blocker.join("tile.jpg"), JPEG_2X2));

        mgr.clear_failed();
        {
            let (lock, _) = &*mgr.state;
            assert!(lock.lock().unwrap().failed.is_empty());
        }
        mgr.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }
}
