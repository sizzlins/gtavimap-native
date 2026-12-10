//! Asynchronous JPEG tile fetcher with disk cache and bounded in-memory LRU cache.

use crate::http::HttpClient;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

const TILE_HOST: &str = "map-tiles.b-cdn.net";
const SCREENSHOT_HOST: &str = "fbritoferreira.github.io";
/// Keep at most 64 decoded 256x256 BGRA tiles (~16 MB max) in RAM so memory stays tiny.
const MAX_MEM_TILES: usize = 64;
const MAX_MEM_SHOTS: usize = 32;
const WORKER_THREADS: usize = 4;
const SHOT_WORKERS: usize = 4;
/// Tooltip previews render <= 360px wide; downscaling on decode keeps 32 shots under ~8 MB RAM.
const MAX_SHOT_PREVIEW_W: u32 = 360;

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
    in_flight: HashSet<TileKey>,
    failed: HashSet<TileKey>,
    queue: VecDeque<TileKey>,
    shutdown: bool,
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
    ) -> Self {
        let state = Arc::new((
            Mutex::new(SharedState {
                cache: HashMap::new(),
                lru_clock: 0,
                in_flight: HashSet::new(),
                failed: HashSet::new(),
                queue: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));

        for _ in 0..WORKER_THREADS {
            let st = Arc::clone(&state);
            let cli = Arc::clone(&client);
            let dir = cache_dir.clone();
            std::thread::spawn(move || worker_loop(st, cli, dir, hwnd, wm_tile_ready));
        }

        Self { state }
    }

    /// Return a cached decoded tile if available, or enqueue an async fetch if not yet cached/failed.
    pub fn get_or_request(&self, key: TileKey) -> Option<Arc<DecodedTile>> {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        if let Some((stamp, tile)) = st.cache.get(&key).cloned() {
            let _ = stamp;
            st.lru_clock += 1;
            let clock = st.lru_clock;
            if let Some(entry) = st.cache.get_mut(&key) {
                entry.0 = clock;
            }
            return Some(tile);
        }
        if !st.in_flight.contains(&key) && !st.failed.contains(&key) {
            st.in_flight.insert(key);
            // Push to front so most recently visible tiles load first.
            st.queue.push_front(key);
            if st.queue.len() > 64 {
                if let Some(dropped) = st.queue.pop_back() {
                    st.in_flight.remove(&dropped);
                }
            }
            cvar.notify_one();
        }
        None
    }

    /// Peek cache without enqueueing a network request (used for parent fallback tiles).
    pub fn get_cached(&self, key: TileKey) -> Option<Arc<DecodedTile>> {
        let (lock, _) = &*self.state;
        let st = lock.lock().unwrap();
        st.cache.get(&key).map(|(_, t)| Arc::clone(t))
    }

    pub fn shutdown(&self) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.shutdown = true;
        cvar.notify_all();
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

        let style = if key.night { "night" } else { "day" };
        let disk_path = cache_dir
            .join(style)
            .join(key.z.to_string())
            .join(format!("{}_{}.jpg", key.x, key.y));

        let bytes_res = if let Ok(b) = fs::read(&disk_path) {
            if !b.is_empty() {
                Ok(b)
            } else {
                Err("empty cached tile".into())
            }
        } else {
            let url_path = format!("/assets/gtavi/{style}/{}/{}_{}.jpg", key.z, key.x, key.y);
            let res = client.get_https(TILE_HOST, &url_path);
            if let Ok(ref b) = res {
                if let Some(parent) = disk_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::write(&disk_path, b);
            }
            res
        };

        let decoded = bytes_res.ok().and_then(|b| decode_jpeg_bgra(&b));

        {
            let mut st = lock.lock().unwrap();
            st.in_flight.remove(&key);
            if let Some(tile) = decoded {
                st.lru_clock += 1;
                let clock = st.lru_clock;
                st.cache.insert(key, (clock, Arc::new(tile)));
                if st.cache.len() > MAX_MEM_TILES {
                    if let Some((&oldest_key, _)) = st.cache.iter().min_by_key(|(_, (c, _))| *c) {
                        st.cache.remove(&oldest_key);
                    }
                }
                drop(st);
                if hwnd != 0 {
                    unsafe {
                        PostMessageW(hwnd as HWND, wm_tile_ready, 0, 0);
                    }
                }
            } else {
                st.failed.insert(key);
            }
        }
    }
}

fn decode_jpeg_bgra(bytes: &[u8]) -> Option<DecodedTile> {
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(bytes, opts);
    let raw = decoder.decode().ok()?;
    let info = decoder.info()?;
    let w = info.width as usize;
    let h = info.height as usize;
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
    in_flight: HashSet<String>,
    failed: HashSet<String>,
    queue: VecDeque<String>,
    shutdown: bool,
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
    ) -> Self {
        let state = Arc::new((
            Mutex::new(ShotState {
                cache: HashMap::new(),
                lru_clock: 0,
                in_flight: HashSet::new(),
                failed: HashSet::new(),
                queue: VecDeque::new(),
                shutdown: false,
            }),
            Condvar::new(),
        ));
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
        let mut st = lock.lock().unwrap();
        if let Some((_, img)) = st.cache.get(rel_path).cloned() {
            st.lru_clock += 1;
            let clk = st.lru_clock;
            if let Some(entry) = st.cache.get_mut(rel_path) {
                entry.0 = clk;
            }
            return Some(img);
        }
        if st.failed.contains(rel_path) {
            return None;
        }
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
        if st.cache.contains_key(rel_path)
            || st.in_flight.contains(rel_path)
            || st.failed.contains(rel_path)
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
        lock.lock().unwrap().failed.contains(rel_path)
    }

    pub fn shutdown(&self) {
        let (lock, cvar) = &*self.state;
        let mut st = lock.lock().unwrap();
        st.shutdown = true;
        cvar.notify_all();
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

        // Sanitize relative path into cache_dir so path traversal cannot escape cache.
        let safe_name = rel
            .rsplit('/')
            .next()
            .unwrap_or(&rel)
            .replace(['\\', ':', '*', '?', '"', '<', '>', '|'], "_");
        let disk_path = cache_dir.join(&safe_name);

        let bytes_res = if let Ok(b) = fs::read(&disk_path) {
            if !b.is_empty() {
                Ok(b)
            } else {
                Err("empty cached screenshot".into())
            }
        } else {
            let url_path = format!("/gta6/{}", rel.trim_start_matches('/'));
            let res = client.get_https(SCREENSHOT_HOST, &url_path);
            if let Ok(ref b) = res {
                let _ = fs::create_dir_all(&cache_dir);
                let _ = fs::write(&disk_path, b);
            }
            res
        };

        let decoded = bytes_res.ok().and_then(|b| decode_webp_bgra(&b));

        {
            let mut st = lock.lock().unwrap();
            st.in_flight.remove(&rel);
            if let Some(img) = decoded {
                st.lru_clock += 1;
                let clk = st.lru_clock;
                st.cache.insert(rel, (clk, Arc::new(img)));
                if st.cache.len() > MAX_MEM_SHOTS {
                    if let Some(oldest) = st
                        .cache
                        .iter()
                        .min_by_key(|(_, (c, _))| *c)
                        .map(|(k, _)| k.clone())
                    {
                        st.cache.remove(&oldest);
                    }
                }
                drop(st);
                if hwnd != 0 {
                    unsafe {
                        PostMessageW(hwnd as HWND, wm_ready, 0, 0);
                    }
                }
            } else {
                st.failed.insert(rel);
            }
        }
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
