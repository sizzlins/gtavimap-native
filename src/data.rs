//! Dataset fetcher/cache, i18n resolver, and atomic progress.json persistence.

use crate::coords::game_to_uv;
use crate::http::HttpClient;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const DATA_HOST: &str = "jeanropke.github.io";
const DATA_PREFIX: &str = "/GTAVIMap/";

#[derive(Debug, Clone)]
pub struct Marker {
    pub key: String,
    pub cat_idx: usize,
    pub name: String,
    pub desc: String,
    pub game_x: f64,
    pub game_y: f64,
    pub game_z: f64,
    pub u: f64,
    pub v: f64,
}

#[derive(Debug, Clone)]
pub struct Category {
    pub key: String,
    pub name: String,
    pub group: String,
    pub collectible: bool,
    /// Color as 0x00RRGGBB (for pixel buffer & GDI conversion).
    pub color_rgb: u32,
    pub marker_indices: Vec<usize>,
}

#[derive(Debug, Default)]
pub struct MapData {
    pub categories: Vec<Category>,
    pub markers: Vec<Marker>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProgress {
    pub collected: HashSet<String>,
    pub enabled_categories: Option<HashSet<String>>,
    #[serde(default)]
    pub hide_collected: bool,
    #[serde(default)]
    pub night_mode: bool,
    #[serde(default)]
    pub center_u: Option<f64>,
    #[serde(default)]
    pub center_v: Option<f64>,
    #[serde(default)]
    pub zoom: Option<f64>,
}

impl Default for UserProgress {
    fn default() -> Self {
        Self {
            collected: HashSet::new(),
            enabled_categories: None,
            hide_collected: false,
            night_mode: false,
            center_u: None,
            center_v: None,
            zoom: None,
        }
    }
}

impl UserProgress {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Atomic write (write temp file then rename) so progress is never corrupted on crash.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json).map_err(|e| e.to_string())?;
        // On Windows, fs::rename fails if destination exists; remove/replace safely.
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    }
}

// --- Raw JSON schemas from GTAVIMap ---

#[derive(Deserialize)]
struct DatasetsManifest {
    datasets: Vec<DatasetEntry>,
}

#[derive(Deserialize)]
struct DatasetEntry {
    path: String,
    #[serde(rename = "type", default)]
    kind: String,
}

#[derive(Deserialize)]
struct RawCategory {
    key: String,
    #[serde(default)]
    group: Option<String>,
    #[serde(default)]
    collectible: Option<bool>,
    #[serde(rename = "i18nKey", default)]
    i18n_key: Option<String>,
    #[serde(default)]
    markers: Vec<RawMarker>,
}

#[derive(Deserialize)]
struct RawAnchor {
    x: f64,
    y: f64,
    #[serde(default)]
    z: f64,
}

#[derive(Deserialize)]
struct RawChecklistItem {
    #[serde(default)]
    label: Option<String>,
    #[serde(rename = "labelI18nKey", default)]
    label_i18n_key: Option<String>,
}

#[derive(Deserialize)]
struct RawChecklistGroup {
    #[serde(default)]
    items: Vec<RawChecklistItem>,
}

#[derive(Deserialize)]
struct RawMarker {
    key: String,
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    #[serde(default)]
    z: Option<f64>,
    #[serde(rename = "mapAnchor", default)]
    map_anchor: Option<RawAnchor>,
    #[serde(rename = "i18nKey", default)]
    i18n_key: Option<String>,
    #[serde(default)]
    checklist: Vec<RawChecklistGroup>,
}

fn fetch_or_cache(
    client: &HttpClient,
    cache_dir: &Path,
    rel_path: &str,
    force_refresh: bool,
) -> Result<Vec<u8>, String> {
    let local_path = cache_dir.join(rel_path.replace('/', "\\"));
    if !force_refresh {
        if let Ok(bytes) = fs::read(&local_path) {
            if !bytes.is_empty() {
                return Ok(bytes);
            }
        }
    }
    let url_path = format!("{DATA_PREFIX}{}", rel_path.trim_start_matches('/'));
    let bytes = client.get_https(DATA_HOST, &url_path)?;
    if let Some(parent) = local_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&local_path, &bytes);
    Ok(bytes)
}

fn group_color(group: &str, collectible: bool, key: &str) -> u32 {
    if collectible {
        return match group {
            "stunts" => 0xFF6B35,            // vivid orange
            "collectible_cards" => 0xF72585, // hot magenta
            "exploration" => match key {
                k if k.contains("flamingo") => 0xFF5CA8,
                k if k.contains("mural") => 0xB5179E,
                k if k.contains("doubloon") => 0xFFD166,
                k if k.contains("watch") => 0x06D6A0,
                k if k.contains("relic") => 0xE9C46A,
                _ => 0x4CC9F0, // bright cyan
            },
            _ => 0xFFD166, // warm gold
        };
    }
    match group {
        "locations" => 0x72EFDD,
        "services" => 0x90BE6D,
        "activities" | "entertainment" => 0xF9C74F,
        "vehicles" => 0xA8DADC,
        _ => 0xBDB2FF,
    }
}

fn humanize_key(key: &str) -> String {
    let trimmed = key.trim_start_matches("native_");
    trimmed
        .split('_')
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut ch = w.chars();
            match ch.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), ch.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Load all GTAVIMap datasets and English labels (using disk cache unless `force_refresh` is true).
pub fn load_map_data(
    client: Arc<HttpClient>,
    cache_dir: &Path,
    force_refresh: bool,
) -> Result<MapData, String> {
    let manifest_bytes = fetch_or_cache(&client, cache_dir, "data/datasets.json", force_refresh)?;
    let manifest: DatasetsManifest =
        serde_json::from_slice(&manifest_bytes).map_err(|e| format!("datasets.json: {e}"))?;

    let en_bytes = fetch_or_cache(&client, cache_dir, "locales/en.json", force_refresh)?;
    let i18n: HashMap<String, String> =
        serde_json::from_slice(&en_bytes).unwrap_or_default();

    // Fetch all dataset JSON files in parallel (up to 6 worker threads).
    let entries: Vec<(usize, String, String)> = manifest
        .datasets
        .into_iter()
        .enumerate()
        .map(|(i, d)| (i, d.path, d.kind))
        .collect();
    let queue = Arc::new(Mutex::new(entries));
    let results: Arc<Mutex<Vec<(usize, String, Vec<RawCategory>)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let cache_dir_buf: PathBuf = cache_dir.to_path_buf();

    let worker_count = 6;
    let mut handles = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let q = Arc::clone(&queue);
        let res = Arc::clone(&results);
        let cli = Arc::clone(&client);
        let cdir = cache_dir_buf.clone();
        handles.push(std::thread::spawn(move || loop {
            let item = {
                let mut guard = q.lock().unwrap();
                guard.pop()
            };
            let Some((idx, path, kind)) = item else { break };
            if let Ok(bytes) = fetch_or_cache(&cli, &cdir, &path, force_refresh) {
                if let Ok(cats) = serde_json::from_slice::<Vec<RawCategory>>(&bytes) {
                    res.lock().unwrap().push((idx, kind, cats));
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }

    let mut fetched = results.lock().unwrap();
    fetched.sort_by_key(|(idx, _, _)| *idx);

    Ok(build_map_data(&fetched, &i18n))
}

fn build_map_data(
    fetched: &[(usize, String, Vec<RawCategory>)],
    i18n: &HashMap<String, String>,
) -> MapData {
    let mut data = MapData::default();
    let mut cat_map: HashMap<String, usize> = HashMap::new();
    let mut seen_markers: HashSet<String> = HashSet::new();

    for (_, kind, raw_cats) in fetched {
        for raw_cat in raw_cats {
            if raw_cat.markers.is_empty() {
                continue;
            }
            let collectible = raw_cat.collectible.unwrap_or(false)
                && kind != "native_locations";
            let group = raw_cat
                .group
                .clone()
                .unwrap_or_else(|| "other".to_string());
            let i18n_key = raw_cat.i18n_key.as_deref().unwrap_or(&raw_cat.key);
            let cat_name = i18n
                .get(&format!("base.{i18n_key}.name"))
                .filter(|s| !s.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| humanize_key(&raw_cat.key));
            let cat_desc = i18n
                .get(&format!("base.{i18n_key}.desc"))
                .cloned()
                .unwrap_or_default();

            let cat_idx = if let Some(&existing) = cat_map.get(&raw_cat.key) {
                if collectible {
                    data.categories[existing].collectible = true;
                }
                existing
            } else {
                let idx = data.categories.len();
                let color_rgb = group_color(&group, collectible, &raw_cat.key);
                data.categories.push(Category {
                    key: raw_cat.key.clone(),
                    name: cat_name.clone(),
                    group,
                    collectible,
                    color_rgb,
                    marker_indices: Vec::new(),
                });
                cat_map.insert(raw_cat.key.clone(), idx);
                idx
            };

            for m in &raw_cat.markers {
                if !seen_markers.insert(m.key.clone()) {
                    continue;
                }
                let (gx, gy, gz) = if let Some(ref a) = m.map_anchor {
                    (a.x, a.y, a.z)
                } else if let (Some(x), Some(y)) = (m.x, m.y) {
                    (x, y, m.z.unwrap_or(0.0))
                } else {
                    continue;
                };
                let (u, v) = game_to_uv(gx, gy);
                if !u.is_finite() || !v.is_finite() {
                    continue;
                }

                let m_i18n = m.i18n_key.as_deref().unwrap_or(&m.key);
                let num_in_cat = data.categories[cat_idx].marker_indices.len() + 1;
                let name = i18n
                    .get(&format!("base.{m_i18n}.name"))
                    .or_else(|| i18n.get(&format!("base.{m_i18n}.menu_name")))
                    .filter(|s| !s.trim().is_empty())
                    .cloned()
                    .unwrap_or_else(|| format!("{} #{}", data.categories[cat_idx].name, num_in_cat));

                let mut desc_parts: Vec<String> = Vec::new();
                if let Some(d) = i18n
                    .get(&format!("base.{m_i18n}.desc"))
                    .filter(|s| !s.trim().is_empty())
                {
                    desc_parts.push(d.clone());
                }
                for cg in &m.checklist {
                    for item in &cg.items {
                        let txt = item
                            .label_i18n_key
                            .as_deref()
                            .and_then(|k| i18n.get(k))
                            .or(item.label.as_ref());
                        if let Some(t) = txt {
                            if !t.trim().is_empty() {
                                desc_parts.push(format!("Challenge: {t}"));
                            }
                        }
                    }
                }
                if desc_parts.is_empty() && !cat_desc.is_empty() {
                    desc_parts.push(cat_desc.clone());
                }

                let marker_idx = data.markers.len();
                data.markers.push(Marker {
                    key: m.key.clone(),
                    cat_idx,
                    name,
                    desc: desc_parts.join(" | "),
                    game_x: gx,
                    game_y: gy,
                    game_z: gz,
                    u,
                    v,
                });
                data.categories[cat_idx].marker_indices.push(marker_idx);
            }
        }
    }

    // Sort categories: collectibles first, then alphabetically by display name.
    let mut order: Vec<usize> = (0..data.categories.len()).collect();
    order.sort_by(|&a, &b| {
        let ca = &data.categories[a];
        let cb = &data.categories[b];
        cb.collectible
            .cmp(&ca.collectible)
            .then_with(|| ca.name.to_lowercase().cmp(&cb.name.to_lowercase()))
    });

    let mut inv = vec![0usize; order.len()];
    for (new_idx, &old_idx) in order.iter().enumerate() {
        inv[old_idx] = new_idx;
    }
    let old_cats = std::mem::take(&mut data.categories);
    let mut old_opts: Vec<Option<Category>> = old_cats.into_iter().map(Some).collect();
    data.categories = order
        .into_iter()
        .map(|old_idx| old_opts[old_idx].take().unwrap())
        .collect();
    for m in &mut data.markers {
        m.cat_idx = inv[m.cat_idx];
    }

    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_round_trip_saves_and_loads() {
        let dir = std::env::temp_dir().join("gtavimap_test_progress");
        let path = dir.join("progress.json");
        let mut p = UserProgress::default();
        p.collected.insert("doubloon_7bdb3000".into());
        p.collected.insert("flamingo_001".into());
        p.hide_collected = true;
        p.night_mode = true;
        p.save(&path).expect("save");

        let loaded = UserProgress::load(&path);
        assert_eq!(loaded.collected.len(), 2);
        assert!(loaded.collected.contains("doubloon_7bdb3000"));
        assert!(loaded.hide_collected);
        assert!(loaded.night_mode);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_map_data_resolves_i18n_and_fallback_names() {
        let raw_json = r#"[{
            "key": "native_doubloons",
            "group": "exploration",
            "collectible": true,
            "markers": [
                {"key": "doubloon_a", "x": -116.7, "y": 6790.1, "z": -92.4},
                {"key": "doubloon_b", "x": -117.5, "y": 6781.1, "z": -88.0}
            ]
        }]"#;
        let cats: Vec<RawCategory> = serde_json::from_str(raw_json).unwrap();
        let mut i18n = HashMap::new();
        i18n.insert("base.native_doubloons.name".into(), "Doubloons".into());
        i18n.insert("base.doubloon_a.name".into(), "Sunken Gold".into());

        let data = build_map_data(&[(0, "native_points".into(), cats)], &i18n);
        assert_eq!(data.categories.len(), 1);
        assert_eq!(data.categories[0].name, "Doubloons");
        assert!(data.categories[0].collectible);
        assert_eq!(data.markers[0].name, "Sunken Gold");
        assert_eq!(data.markers[1].name, "Doubloons #2");
    }
}
