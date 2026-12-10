//! Open GTA 6 Map (CC BY 4.0) dataset fetcher/cache and atomic progress.json persistence.
//! Data credit: Open GTA 6 Map — https://github.com/fbritoferreira/gta6

use crate::coords::game_to_uv;
use crate::http::HttpClient;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;

const DATA_HOST: &str = "fbritoferreira.github.io";
const DATA_PREFIX: &str = "/gta6/";
const RPF_HOST: &str = "gtavimap.com";
const RPF_SNAP_MAX_M: f64 = 25.0;

const RPF_SNAP_SOURCES: &[(&str, &[&str])] = &[
    ("scoop", &["native-scoop-containers.json"]),
    ("doubloon", &["native-doubloons.json"]),
    ("flamingo", &["native-cocaine-flamingos.json"]),
    ("watch", &["native-luxury-watches.json"]),
    ("magazine", &["native-magazine-collections.json", "native-style-magazines.json"]),
    ("bookswap", &["native-book-swaps.json"]),
    ("mural", &["native-1010-murals.json"]),
    ("waink", &["native-scanning-collections.json"]),
    ("streetart", &["native-scanning-collections.json"]),
    ("card", &["native-collectible-cards.json"]),
];

#[derive(Debug, Clone)]
pub struct Marker {
    pub key: String,
    pub cat_idx: usize,
    pub name: String,
    pub area: String,
    pub desc: String,
    pub screenshot: String,
    pub rng_warning: bool,
    pub pays_money: bool,
    pub game_x: f64,
    pub game_y: f64,
    pub u: f64,
    pub v: f64,
}

#[derive(Debug, Clone)]
pub struct Category {
    pub key: String,
    pub name: String,
    pub group: String,
    pub collectible: bool,
    pub pays_money: bool,
    pub reward: &'static str,
    pub unlock_note: &'static str,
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
    #[serde(default)]
    pub seen_follow_tip: bool,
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
            seen_follow_tip: false,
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
        if path.exists() {
            let _ = fs::remove_file(path);
        }
        fs::rename(&tmp, path).map_err(|e| e.to_string())
    }
}

// --- Open GTA 6 Map JSON schemas ---

#[derive(Deserialize)]
struct RawCategories {
    #[serde(default)]
    kinds: Vec<RawKind>,
}

#[derive(Deserialize)]
struct RawKind {
    key: String,
    name: String,
    #[serde(default)]
    colour: String,
    #[serde(default)]
    group: String,
}

#[derive(Deserialize)]
struct RawLocation {
    id: String,
    kind: String,
    x: f64,
    y: f64,
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    item_type: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    area: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    screenshot: Option<String>,
}

fn fetch_or_cache(
    client: &HttpClient,
    cache_dir: &Path,
    rel_path: &str,
    force_refresh: bool,
) -> Result<Vec<u8>, String> {
    let local_path = cache_dir.join("open_gta6").join(rel_path.replace('/', "\\"));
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

fn parse_hex_color(hex: &str, fallback: u32) -> u32 {
    let s = hex.trim().trim_start_matches('#');
    if s.len() == 6 {
        u32::from_str_radix(s, 16).unwrap_or(fallback)
    } else {
        fallback
    }
}

/// Convert Open GTA 6 Map units `(x, y)` to GTA VI world coordinates `(gx, gy)`.
/// Per assets.json: `x = (gx + 16384) / 32`, `y = (16384 - gy) / 32`.
#[inline]
pub fn open_map_to_game(x: f64, y: f64) -> (f64, f64) {
    (x * 32.0 - 16384.0, 16384.0 - y * 32.0)
}

/// Category-level payout and chapter/tool lock hints.
fn category_meta(kind: &str, group: &str) -> (bool, &'static str, &'static str) {
    match kind {
        "flamingo" => (
            true,
            "$ Cash — destroy white-beaked flamingo for sellable cocaine (50x unlocks cheat)",
            "",
        ),
        "card" => (
            true,
            "$ Cash — sell cards/sets (milestone rewards + trophy)",
            "",
        ),
        "scoop" => (
            true,
            "$ Cash / drugs / weapons / loot",
            "Locked in Ch.1 — needs Cut-Off Tool (Ch.3: Meet the Heders)",
        ),
        "kittylab" => (
            true,
            "$ Cash (~$2,000-$2,500 per lab destroyed)",
            "Locked in Ch.1 — unlocks in Ch.3 (Tyrone side-quest)",
        ),
        "loot" => (
            true,
            "$ Cash / cards / random loot (yellow box or kickable mailbox)",
            "",
        ),
        "package" => (
            true,
            "$ Cash / drugs (weed, coke, cash stash)",
            "",
        ),
        "doubloon" | "kenton" | "treasure" | "underwater" => (
            true,
            "$ Cash — sell relics/treasures to Capt. Kenton",
            "Needs scuba/metal detector (unlocks via Kenton dive shop after Ch.1 Key Lento mission)",
        ),
        "meteorite" => (
            true,
            "$ Cash — sell fragments to Kenton, pawn shops, or Lifeinvader",
            "",
        ),
        "gang" | "bank" | "smash" | "store" | "safe" | "towatm" | "payday" => (
            true,
            "$ Cash / loot — crime / robbery / safe payout",
            "Availability can depend on story progress or tools",
        ),
        "watch" => (
            false,
            "No cash — wearable watch style + time cheats (10 / 20 found)",
            "Some watches sit inside safes or unlock with hideouts/story",
        ),
        "waink" => (
            false,
            "No cash — WAiNK scan progress & outfit unlocks",
            "Requires WAiNK phone app scan",
        ),
        "magazine" => (
            false,
            "No cash — readable or WAiNK scan (unlocks styles/tattoos)",
            "",
        ),
        "playlist" => (false, "No cash — unlocks music playlists", ""),
        "clothing" => (false, "No cash — wearable gear/clothing pickup", ""),
        "bookswap" | "bottle" => (false, "No cash — exploration / 100% progress", ""),
        "mural" | "streetart" => (false, "No cash — photo/street-art progress & unlocks", ""),
        "vehicle" => (
            false,
            "No cash — unique/standout vehicle",
            "Locked luxury cars may require Slim Jim (Ch.2) or Key Cloner (Ch.3)",
        ),
        "meditation" => (
            false,
            "No cash — focus / 100% progress",
            "Some spots unlock by chapter (Mount Kalaga unlocks last)",
        ),
        "weapon" => (false, "No cash — free weapon pickup", ""),
        _ => match group {
            "Crime" => (true, "$ Cash / loot — crime activity", ""),
            "Activities" => (false, "No cash — activity / 100% progress", ""),
            _ => (false, "", ""),
        },
    }
}

/// Detect community card pins inside RNG yellow boxes/mailboxes (card drop not guaranteed).
fn is_rng_container_desc(desc: &str) -> bool {
    let d = desc.to_lowercase();
    d.contains("yellow toolbox")
        || d.contains("yellow box")
        || d.contains("yellow loot box")
        || d.contains("mailbox")
}

/// Detect markers whose own description/name explicitly reports cash or sellable drugs.
fn mentions_cash_or_drugs(name: &str, desc: &str) -> bool {
    let hay = format!("{} {}", name.to_lowercase(), desc.to_lowercase());
    hay.contains('$')
        || hay.contains("cash")
        || hay.contains("money")
        || hay.contains("cocaine")
        || hay.contains("weed")
        || hay.contains("drugs")
        || hay.contains("meth")
        || hay.contains("pills")
        || hay.contains("acid (drugs)")
}

/// Load Open GTA 6 Map categories and locations (using disk cache unless `force_refresh` is true).
pub fn load_map_data(
    client: Arc<HttpClient>,
    cache_dir: &Path,
    force_refresh: bool,
) -> Result<MapData, String> {
    let cat_bytes = fetch_or_cache(&client, cache_dir, "data/categories.json", force_refresh)?;
    let raw_cats: RawCategories =
        serde_json::from_slice(&cat_bytes).map_err(|e| format!("categories.json: {e}"))?;

    let loc_bytes = fetch_or_cache(&client, cache_dir, "data/locations.json", force_refresh)?;
    let raw_locs: Vec<RawLocation> =
        serde_json::from_slice(&loc_bytes).map_err(|e| format!("locations.json: {e}"))?;

    let mut data = build_map_data(&raw_cats.kinds, &raw_locs);
    clean_card_pins(&mut data);
    snap_to_rpf_coords(&client, cache_dir, &mut data);
    Ok(data)
}

/// Normalize a card display name for spatial duplicate detection (strips trailing `(Standard)` /
/// rarity parenthetical so `Victor Maravilla` and `Victor Maravilla (Standard)` match).
fn normalized_card_base(name: &str) -> String {
    let s = name.trim().to_ascii_lowercase();
    if let Some(open) = s.rfind('(') {
        if s.ends_with(')') {
            return s[..open].trim().to_string();
        }
    }
    s
}

/// 1. Re-home RNG yellow-box / toolbox / mailbox pins out of `Collectible cards` (drop if
///    `Yellow loot boxes` already has a pin within 20 m, otherwise move into `Yellow loot boxes`).
/// 2. Merge same-card spatial duplicates within 30 m (e.g. legacy crowdsourced pin + RPF import
///    side by side at the same spot), keeping the richer description/screenshot.
fn clean_card_pins(data: &mut MapData) {
    let Some(card_cat) = data.categories.iter().position(|c| c.key == "card") else {
        return;
    };
    let loot_cat = data.categories.iter().position(|c| c.key == "loot");
    let loot_coords: Vec<(f64, f64)> = loot_cat
        .map(|lc| {
            data.categories[lc]
                .marker_indices
                .iter()
                .map(|&i| (data.markers[i].game_x, data.markers[i].game_y))
                .collect()
        })
        .unwrap_or_default();

    let mut drop_indices: HashSet<usize> = HashSet::new();
    let mut moved_to_loot: Vec<usize> = Vec::new();
    let mut fixed_cards: Vec<usize> = Vec::new();

    for &mi in &data.categories[card_cat].marker_indices {
        let m = &data.markers[mi];
        if m.rng_warning {
            let near_existing_loot = loot_coords.iter().any(|&(lx, ly)| {
                let dx = m.game_x - lx;
                let dy = m.game_y - ly;
                dx * dx + dy * dy <= 20.0 * 20.0
            });
            if near_existing_loot || loot_cat.is_none() {
                drop_indices.insert(mi);
            } else {
                moved_to_loot.push(mi);
            }
        } else {
            fixed_cards.push(mi);
        }
    }

    if let Some(lc) = loot_cat {
        for mi in moved_to_loot {
            data.markers[mi].cat_idx = lc;
            data.markers[mi].pays_money = true;
            data.categories[lc].marker_indices.push(mi);
        }
    }

    // Merge same-card spatial duplicates within 30 m (keep the richer entry, copy missing fields).
    let mut kept_cards: Vec<usize> = Vec::new();
    for mi in fixed_cards {
        let base_a = normalized_card_base(&data.markers[mi].name);
        let (ax, ay) = (data.markers[mi].game_x, data.markers[mi].game_y);
        let dup_pos = kept_cards.iter().position(|&ki| {
            let b = &data.markers[ki];
            let dx = ax - b.game_x;
            let dy = ay - b.game_y;
            dx * dx + dy * dy <= 30.0 * 30.0 && normalized_card_base(&b.name) == base_a
        });
        if let Some(pos) = dup_pos {
            let ki = kept_cards[pos];
            let score = |idx: usize| -> usize {
                let m = &data.markers[idx];
                usize::from(!m.screenshot.is_empty()) * 1000 + m.desc.len() + m.name.len()
            };
            let (keep, drop) = if score(mi) > score(ki) {
                kept_cards[pos] = mi;
                (mi, ki)
            } else {
                (ki, mi)
            };
            if data.markers[keep].screenshot.is_empty() && !data.markers[drop].screenshot.is_empty()
            {
                data.markers[keep].screenshot = data.markers[drop].screenshot.clone();
            }
            if data.markers[drop].desc.len() > data.markers[keep].desc.len() {
                data.markers[keep].desc = data.markers[drop].desc.clone();
            }
            drop_indices.insert(drop);
        } else {
            kept_cards.push(mi);
        }
    }

    data.categories[card_cat].marker_indices = kept_cards;

    if !drop_indices.is_empty() {
        let mut remap = vec![usize::MAX; data.markers.len()];
        let mut new_markers = Vec::with_capacity(data.markers.len() - drop_indices.len());
        for (old_i, m) in std::mem::take(&mut data.markers).into_iter().enumerate() {
            if !drop_indices.contains(&old_i) {
                remap[old_i] = new_markers.len();
                new_markers.push(m);
            }
        }
        data.markers = new_markers;
        for cat in &mut data.categories {
            cat.marker_indices.retain_mut(|idx| {
                let mapped = remap[*idx];
                if mapped != usize::MAX {
                    *idx = mapped;
                    true
                } else {
                    false
                }
            });
        }
    }
}

fn fetch_or_cache_rpf(client: &HttpClient, cache_dir: &Path, filename: &str) -> Option<Vec<u8>> {
    let local_path = cache_dir.join("data").join("gtavi").join(filename);
    if let Ok(bytes) = fs::read(&local_path) {
        if !bytes.is_empty() {
            return Some(bytes);
        }
    }
    let url_path = format!("/data/gtavi/{filename}");
    let bytes = client.get_https(RPF_HOST, &url_path).ok()?;
    if let Some(parent) = local_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&local_path, &bytes);
    Some(bytes)
}

fn parse_rpf_points(bytes: &[u8]) -> Vec<(f64, f64)> {
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return Vec::new();
    };
    let mut pts = Vec::new();
    let mut push_group = |obj: &serde_json::Value| {
        if let Some(arr) = obj.get("markers").and_then(|m| m.as_array()) {
            for m in arr {
                if let (Some(x), Some(y)) = (
                    m.get("x").and_then(|v| v.as_f64()),
                    m.get("y").and_then(|v| v.as_f64()),
                ) {
                    if x.is_finite() && y.is_finite() {
                        pts.push((x, y));
                    }
                }
            }
        }
    };
    if let Some(arr) = val.as_array() {
        for item in arr {
            push_group(item);
        }
    } else {
        push_group(&val);
    }
    pts
}

/// Greedy 1-to-1 closest-pair snapping within `max_dist_m` so neighboring pins never collapse
/// onto the same RPF coordinate.
fn snap_category_1to1(
    markers: &mut [Marker],
    marker_indices: &[usize],
    rpf_pts: &[(f64, f64)],
    max_dist_m: f64,
    skip_rng: bool,
) -> usize {
    if marker_indices.is_empty() || rpf_pts.is_empty() {
        return 0;
    }
    let max_d2 = max_dist_m * max_dist_m;
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for &mi in marker_indices {
        let m = &markers[mi];
        if skip_rng && m.rng_warning {
            continue;
        }
        for (ri, &(rx, ry)) in rpf_pts.iter().enumerate() {
            let dx = m.game_x - rx;
            let dy = m.game_y - ry;
            let d2 = dx * dx + dy * dy;
            if d2 <= max_d2 {
                pairs.push((d2, mi, ri));
            }
        }
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut used_m = HashSet::new();
    let mut used_r = vec![false; rpf_pts.len()];
    let mut snapped = 0usize;
    for (_, mi, ri) in pairs {
        if used_r[ri] || !used_m.insert(mi) {
            continue;
        }
        used_r[ri] = true;
        let (rx, ry) = rpf_pts[ri];
        let (u, v) = game_to_uv(rx, ry);
        if u.is_finite() && v.is_finite() {
            markers[mi].game_x = rx;
            markers[mi].game_y = ry;
            markers[mi].u = u;
            markers[mi].v = v;
            snapped += 1;
        }
    }
    snapped
}

fn snap_to_rpf_coords(client: &HttpClient, cache_dir: &Path, data: &mut MapData) {
    let mut file_cache: HashMap<&str, Vec<(f64, f64)>> = HashMap::new();
    for &(kind, files) in RPF_SNAP_SOURCES {
        let Some(cat_idx) = data.categories.iter().position(|c| c.key == kind) else {
            continue;
        };
        let mut rpf_pts = Vec::new();
        for &f in files {
            let pts = file_cache.entry(f).or_insert_with(|| {
                fetch_or_cache_rpf(client, cache_dir, f)
                    .map(|b| parse_rpf_points(&b))
                    .unwrap_or_default()
            });
            rpf_pts.extend_from_slice(pts);
        }
        let indices = data.categories[cat_idx].marker_indices.clone();
        snap_category_1to1(&mut data.markers, &indices, &rpf_pts, RPF_SNAP_MAX_M, kind == "card");
    }
}

fn build_map_data(kinds: &[RawKind], locations: &[RawLocation]) -> MapData {
    let mut data = MapData::default();
    let mut cat_map: HashMap<String, usize> = HashMap::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for k in kinds {
        let collectible = k.group == "Collectibles";
        let (pays_money, reward, unlock_note) = category_meta(&k.key, &k.group);
        let color_rgb = parse_hex_color(&k.colour, 0x4CC9F0);
        let idx = data.categories.len();
        data.categories.push(Category {
            key: k.key.clone(),
            name: k.name.clone(),
            group: k.group.clone(),
            collectible,
            pays_money,
            reward,
            unlock_note,
            color_rgb,
            marker_indices: Vec::new(),
        });
        cat_map.insert(k.key.clone(), idx);
    }

    for loc in locations {
        if !seen_ids.insert(loc.id.clone()) {
            continue;
        }
        let (gx, gy) = open_map_to_game(loc.x, loc.y);
        let (u, v) = game_to_uv(gx, gy);
        if !u.is_finite() || !v.is_finite() {
            continue;
        }

        let cat_idx = if let Some(&idx) = cat_map.get(&loc.kind) {
            idx
        } else {
            let idx = data.categories.len();
            let (pays_money, reward, unlock_note) = category_meta(&loc.kind, "Other");
            data.categories.push(Category {
                key: loc.kind.clone(),
                name: loc.kind.clone(),
                group: "Other".into(),
                collectible: false,
                pays_money,
                reward,
                unlock_note,
                color_rgb: 0xBDB2FF,
                marker_indices: Vec::new(),
            });
            cat_map.insert(loc.kind.clone(), idx);
            idx
        };

        let num_in_cat = data.categories[cat_idx].marker_indices.len() + 1;
        let name = if !loc.name.trim().is_empty() {
            loc.name.trim().to_string()
        } else if !loc.item_type.trim().is_empty() {
            format!("{} #{num_in_cat}", loc.item_type.trim())
        } else {
            format!("{} #{num_in_cat}", data.categories[cat_idx].name)
        };

        let area = if !loc.area.trim().is_empty() {
            loc.area.trim().to_string()
        } else if !loc.region.trim().is_empty() {
            loc.region.trim().to_string()
        } else {
            String::new()
        };

        let mut desc_parts: Vec<String> = Vec::new();
        let t = loc.item_type.trim();
        if !t.is_empty() && !name.to_lowercase().contains(&t.to_lowercase()) {
            desc_parts.push(t.to_string());
        }
        let d = loc.description.trim();
        if !d.is_empty() {
            desc_parts.push(d.to_string());
        }
        let desc = desc_parts.join("\n");
        let screenshot = loc
            .screenshot
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        let rng_warning = loc.kind == "card" && is_rng_container_desc(&desc);
        let pays_money = data.categories[cat_idx].pays_money || mentions_cash_or_drugs(&name, &desc);

        let marker_idx = data.markers.len();
        data.markers.push(Marker {
            key: loc.id.clone(),
            cat_idx,
            name,
            area,
            desc,
            screenshot,
            rng_warning,
            pays_money,
            game_x: gx,
            game_y: gy,
            u,
            v,
        });
        data.categories[cat_idx].marker_indices.push(marker_idx);
    }

    // Drop empty categories, then sort: Collectibles -> Crime -> Activities -> Places -> Other, alphabetically.
    let group_rank = |g: &str| -> u8 {
        match g {
            "Collectibles" => 0,
            "Crime" => 1,
            "Activities" => 2,
            "Places" => 3,
            _ => 4,
        }
    };
    let mut order: Vec<usize> = (0..data.categories.len())
        .filter(|&i| !data.categories[i].marker_indices.is_empty())
        .collect();
    order.sort_by(|&a, &b| {
        let ca = &data.categories[a];
        let cb = &data.categories[b];
        group_rank(&ca.group)
            .cmp(&group_rank(&cb.group))
            .then_with(|| ca.name.to_lowercase().cmp(&cb.name.to_lowercase()))
    });

    let mut inv = vec![0usize; data.categories.len()];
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
        p.collected.insert("hidden-package-001".into());
        p.collected.insert("flamingo-001".into());
        p.hide_collected = true;
        p.night_mode = true;
        p.save(&path).expect("save");

        let loaded = UserProgress::load(&path);
        assert_eq!(loaded.collected.len(), 2);
        assert!(loaded.collected.contains("hidden-package-001"));
        assert!(loaded.hide_collected);
        assert!(loaded.night_mode);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_map_coords_convert_to_exact_game_world() {
        let (gx, gy) = open_map_to_game(451.5, 682.0);
        assert!((gx - (-1936.0)).abs() < 0.01);
        assert!((gy - (-5440.0)).abs() < 0.01);
    }

    #[test]
    fn build_map_data_parses_open_gta6_categories_rewards_and_cash_mentions() {
        let kinds = vec![
            RawKind {
                key: "card".into(),
                name: "Collectible cards".into(),
                colour: "#ffd166".into(),
                group: "Collectibles".into(),
            },
            RawKind {
                key: "scoop".into(),
                name: "SCOOP containers".into(),
                colour: "#fb8500".into(),
                group: "Collectibles".into(),
            },
            RawKind {
                key: "event".into(),
                name: "Random events".into(),
                colour: "#ff006e".into(),
                group: "Activities".into(),
            },
        ];
        let locs = vec![
            RawLocation {
                id: "scoop-054".into(),
                kind: "scoop".into(),
                x: 451.4,
                y: 684.5,
                name: "SCOOP Container (acid)".into(),
                item_type: "SCOOP container".into(),
                description: "Acid (drugs) inside.".into(),
                area: "Key Lento".into(),
                region: "keys".into(),
                screenshot: Some("screenshots/gta6-scoop-container-054.webp".into()),
            },
            RawLocation {
                id: "event-024".into(),
                kind: "event".into(),
                x: 451.5,
                y: 682.0,
                name: "VR Gamer (house)".into(),
                item_type: "Random event".into(),
                description: "Safe beside the bed with $1,100 in it.".into(),
                area: "Key Lento".into(),
                region: "keys".into(),
                screenshot: None,
            },
            RawLocation {
                id: "card-010".into(),
                kind: "card".into(),
                x: 436.78,
                y: 686.87,
                name: "America's Next Top Hooker card: Chastity".into(),
                item_type: "Collectible card".into(),
                description: "In a yellow toolbox on some crates beside the jet ski.".into(),
                area: "Key Lento".into(),
                region: "keys".into(),
                screenshot: Some("screenshots/gta6-card-americas-next-top-hooker-010.webp".into()),
            },
        ];

        let data = build_map_data(&kinds, &locs);
        assert_eq!(data.categories.len(), 3);
        assert_eq!(data.categories[0].key, "card");
        assert_eq!(data.categories[1].key, "scoop");
        assert_eq!(data.categories[1].color_rgb, 0x00FB_8500);
        assert!(data.categories[1].pays_money);
        assert!(data.categories[1].unlock_note.contains("Cut-Off Tool"));
        assert_eq!(data.markers[0].screenshot, "screenshots/gta6-scoop-container-054.webp");
        // Event category itself is not cash, but this specific event mentions $1,100 -> marker gets $ pin!
        assert!(!data.categories[2].pays_money);
        assert!(data.markers[1].pays_money);
        assert_eq!(data.markers[1].area, "Key Lento");
        // Card inside yellow toolbox is flagged as RNG loot container.
        assert!(data.markers[2].rng_warning);
        assert!(!data.markers[0].rng_warning);
    }

    #[test]
    fn snap_category_1to1_snaps_uniquely_and_skips_far_or_rng() {
        let mk = |key: &str, gx: f64, gy: f64, rng: bool| {
            let (u, v) = game_to_uv(gx, gy);
            Marker {
                key: key.into(),
                cat_idx: 0,
                name: key.into(),
                area: String::new(),
                desc: String::new(),
                screenshot: String::new(),
                rng_warning: rng,
                pays_money: false,
                game_x: gx,
                game_y: gy,
                u,
                v,
            }
        };
        let mut markers = vec![
            mk("scoop-055", -6349.0, 2734.0, false), // 6.7m from RPF (-6342.5, 2731.9)
            mk("scoop-dup", -6348.0, 2735.0, false), // also near same RPF, should NOT collapse
            mk("scoop-far", -6400.0, 2734.0, false), // >25m away, stays untouched
            mk("card-rng", -6342.0, 2732.0, true),   // RNG yellow box, skipped when skip_rng=true
        ];
        let rpf = vec![(-6342.5, 2731.9)];
        let n = snap_category_1to1(&mut markers, &[0, 1, 2, 3], &rpf, 25.0, true);
        assert_eq!(n, 1);
        // Closest non-RNG marker (index 1: 6.3m vs index 0: 6.8m) gets the sole RPF point.
        assert!((markers[1].game_x - (-6342.5)).abs() < 0.01);
        assert!((markers[0].game_x - (-6349.0)).abs() < 0.01);
        assert!((markers[2].game_x - (-6400.0)).abs() < 0.01);
        assert!((markers[3].game_x - (-6342.0)).abs() < 0.01);
    }

    #[test]
    fn clean_card_pins_rehomes_rng_boxes_and_merges_spatial_dupes() {
        let kinds = vec![
            RawKind {
                key: "card".into(),
                name: "Collectible cards".into(),
                colour: "#ffd166".into(),
                group: "Collectibles".into(),
            },
            RawKind {
                key: "loot".into(),
                name: "Yellow loot boxes".into(),
                colour: "#f4d35e".into(),
                group: "Collectibles".into(),
            },
        ];
        let locs = vec![
            // Two spatial duplicates of Victor Maravilla ~12 m apart (one richer)
            RawLocation {
                id: "collectible-card-092".into(),
                kind: "card".into(),
                x: 345.6,
                y: 404.8,
                name: "Los Santos Corkers card: Victor Maravilla".into(),
                item_type: "Collectible card".into(),
                description: "Short".into(),
                area: "".into(),
                region: "".into(),
                screenshot: Some("screenshots/a.webp".into()),
            },
            RawLocation {
                id: "card-los-santos-corkers-033".into(),
                kind: "card".into(),
                x: 345.3,
                y: 404.6,
                name: "Los Santos Corkers card: Victor Maravilla (Standard)".into(),
                item_type: "Collectible card".into(),
                description: "Starlet Motel: on the fridge in the shared kitchen.".into(),
                area: "".into(),
                region: "".into(),
                screenshot: None,
            },
            // RNG yellow toolbox card with no nearby loot box -> moves to loot category
            RawLocation {
                id: "card-rng-solo".into(),
                kind: "card".into(),
                x: 400.0,
                y: 400.0,
                name: "Backyard Wrestling card: Katie K".into(),
                item_type: "Collectible card".into(),
                description: "Inside a yellow box behind the house.".into(),
                area: "".into(),
                region: "".into(),
                screenshot: None,
            },
            // RNG yellow toolbox card right on top of an existing loot box -> dropped
            RawLocation {
                id: "card-rng-dup".into(),
                kind: "card".into(),
                x: 410.0,
                y: 410.0,
                name: "Delights card: Daisy".into(),
                item_type: "Collectible card".into(),
                description: "In a yellow toolbox.".into(),
                area: "".into(),
                region: "".into(),
                screenshot: None,
            },
            RawLocation {
                id: "yellow-loot-box-001".into(),
                kind: "loot".into(),
                x: 410.1,
                y: 410.0,
                name: "Yellow Loot Box".into(),
                item_type: "Yellow loot box".into(),
                description: "".into(),
                area: "".into(),
                region: "".into(),
                screenshot: None,
            },
        ];

        let mut data = build_map_data(&kinds, &locs);
        clean_card_pins(&mut data);

        let cards = data.categories.iter().find(|c| c.key == "card").unwrap();
        let loots = data.categories.iter().find(|c| c.key == "loot").unwrap();
        // Only 1 Victor Maravilla survives under cards, and it kept the screenshot!
        assert_eq!(cards.marker_indices.len(), 1);
        let survivor = &data.markers[cards.marker_indices[0]];
        assert_eq!(survivor.screenshot, "screenshots/a.webp");
        // Loot boxes: original yellow-loot-box-001 + re-homed card-rng-solo (card-rng-dup dropped).
        assert_eq!(loots.marker_indices.len(), 2);
    }
}
