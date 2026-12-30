//! Open GTA 6 Map (CC BY 4.0) dataset fetcher/cache and atomic progress.json persistence.
//! Data credit: Open GTA 6 Map — https://github.com/fbritoferreira/gta6

use crate::coords::game_to_uv;
use crate::found::FoundLedger;
use crate::http::HttpClient;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// Cached runtime datasets older than this are re-fetched on the next launch.
/// If the network is down the stale copy is still used.
pub(crate) const CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) fn cache_is_fresh(path: &Path) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .map(|t| SystemTime::now().duration_since(t).map_or(true, |age| age < CACHE_TTL))
        .unwrap_or(false)
}

const DATA_HOST: &str = "fbritoferreira.github.io";
const DATA_PREFIX: &str = "/gta6/";
const RPF_HOST: &str = "jeanropke.github.io";
const RPF_SNAP_MAX_M: f64 = 25.0;
const RPF_SNAP_WIDE_M: f64 = 120.0;

// In-game user measurement, 2026-12-14; upstream has no native weapon coordinates.
const VERIFIED_PIN_OVERRIDES: &[(&str, f64, f64)] = &[("unique-weapon-027", -2780.0, 4051.0)];

/// Open Map kind -> native files/groups and snap radius. Wide radii are only for
/// sparse categories whose community pins were measured 15-100 m from game data.
const RPF_SNAP_SOURCES: &[(&str, &[(&str, &[&str])], f64)] = &[
    ("scoop", &[("native-scoop-containers.json", &["native_scoop_containers"])], RPF_SNAP_MAX_M),
    ("doubloon", &[("native-doubloons.json", &["native_doubloons"])], RPF_SNAP_MAX_M),
    ("flamingo", &[("native-cocaine-flamingos.json", &["native_cocaine_flamingos"])], RPF_SNAP_MAX_M),
    ("watch", &[("native-luxury-watches.json", &["native_luxury_watches"])], RPF_SNAP_MAX_M),
    ("magazine", &[("native-magazine-collections.json", &[]), ("native-style-magazines.json", &[])], RPF_SNAP_MAX_M),
    ("bookswap", &[("native-book-swaps.json", &["native_book_swaps"])], RPF_SNAP_MAX_M),
    ("mural", &[("native-1010-murals.json", &["native_1010_murals"])], RPF_SNAP_MAX_M),
    ("waink", &[("native-scanning-collections.json", &["native_waink_landmarks", "native_waink_curiosities", "native_waink_sculptures", "native_waink_peewees_billboards", "native_waink_no_flusher_tags"])], RPF_SNAP_MAX_M),
    ("streetart", &[("native-scanning-collections.json", &["native_ahol_street_art"])], RPF_SNAP_MAX_M),
    ("card", &[("native-collectible-cards.json", &[])], RPF_SNAP_MAX_M),
    ("safe", &[("native-safes-vehicles.json", &["native_keypad_safes"])], RPF_SNAP_MAX_M),
    ("stunt", &[("native-stunt-jumps.json", &["native_stunt_jumps"])], RPF_SNAP_WIDE_M),
    ("bridge", &[("native-aerial-stunts.json", &["native_under_bridges"])], RPF_SNAP_WIDE_M),
    ("knife", &[("native-aerial-stunts.json", &["native_knife_flights"])], RPF_SNAP_WIDE_M),
    ("kittylab", &[("native-catalog-locations.json", &["kitty_litter_labs"])], RPF_SNAP_WIDE_M),
    ("payday", &[("native-shop-regions.json", &["native_region_payday_loans"])], RPF_SNAP_MAX_M),
    ("hoop", &[("native-catalog-locations.json", &["native_world_basketball_hoops"]), ("native-world-activities.json", &["native_world_basketball_hoops"])], RPF_SNAP_MAX_M),
    ("towatm", &[("native-world-activities.json", &["atm_towables"])], RPF_SNAP_MAX_M),
    ("underwater", &[("native-scanning-collections.json", &["native_underwater_discoveries"])], RPF_SNAP_WIDE_M),
    ("playlist", &[("native-scanning-collections.json", &["native_unique_playlists"])], RPF_SNAP_MAX_M),
    ("meditation", &[("native-catalog-locations.json", &["native_meditations"])], RPF_SNAP_WIDE_M),
    ("meteorite", &[("native-catalog-locations.json", &["native_meteorites"])], RPF_SNAP_WIDE_M),
    ("fishing", &[("native-fishing-hotspots.json", &["native_fishing_hotspots"])], RPF_SNAP_MAX_M),
    ("basejump", &[("native-base-jumps.json", &["native_base_jumps"])], RPF_SNAP_MAX_M),
    ("gang", &[("native-operation-regions.json", &[])], RPF_SNAP_MAX_M),
];

/// Solo / duo / character spawn requirement verified from GTA VI's story ECS (`T1506`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpawnMode {
    #[default]
    Any,
    SoloOnly,
    JasonSolo,
    LuciaSolo,
    JasonOnly,
    DuoOnly,
}

impl SpawnMode {
    pub fn note(self) -> &'static str {
        match self {
            Self::Any => "",
            Self::SoloOnly => "Solo only — won't spawn with your partner",
            Self::JasonSolo => "Jason solo only — switch to Jason without Lucia",
            Self::LuciaSolo => "Lucia solo only — switch to Lucia without Jason",
            Self::JasonOnly => "Jason only — switch to Jason",
            Self::DuoOnly => "Requires partner (Duo only) — bring Jason & Lucia together",
        }
    }

    pub fn short_tag(self) -> &'static str {
        match self {
            Self::Any => "",
            Self::SoloOnly => "Solo",
            Self::JasonSolo => "Jason solo",
            Self::LuciaSolo => "Lucia solo",
            Self::JasonOnly => "Jason",
            Self::DuoOnly => "Duo",
        }
    }

    /// Clean tokens matched by sidebar search (avoids matching "partner" on Solo-only pins).
    pub fn search_text(self) -> &'static str {
        match self {
            Self::Any => "",
            Self::SoloOnly => "solo only",
            Self::JasonSolo => "jason solo only",
            Self::LuciaSolo => "lucia solo only",
            Self::JasonOnly => "jason only",
            Self::DuoOnly => "duo only requires partner",
        }
    }
}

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
    pub spawn_mode: SpawnMode,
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

/// Cleanup and native-snap totals surfaced in the status line so silent data
/// loss or unmatched mappings do not go unnoticed after a refresh.
#[derive(Debug, Default, Clone, Copy)]
pub struct LoadQa {
    pub cards_dropped: usize,
    pub cards_merged: usize,
    pub cards_moved: usize,
    pub snap_eligible: usize,
    pub snap_matched: usize,
}

#[derive(Debug, Default)]
pub struct MapData {
    pub categories: Vec<Category>,
    pub markers: Vec<Marker>,
    /// Non-fatal load problems worth showing (for example native-coordinate
    /// snapping unavailable or a mapped category matching zero pins).
    pub warning: Option<String>,
    /// Dropped card marker key -> surviving marker key (merged duplicates / re-homed RNG pins).
    pub key_aliases: HashMap<String, String>,
    pub qa: LoadQa,
}

/// Hard cap on user-dropped pins so Shift+Right-Click spam cannot bloat progress.json.
pub const MAX_CUSTOM_PINS: usize = 64;

/// Cap on saved category presets so the menu stays compact and progress.json stays small.
pub const MAX_CATEGORY_PRESETS: usize = 20;

/// A named snapshot of selected sidebar categories.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryPreset {
    pub name: String,
    #[serde(default)]
    pub categories: Vec<String>,
}

/// Insert or overwrite a named category preset (matched case-insensitively).
/// Returns `Ok(true)` if an existing preset was overwritten, `Ok(false)` if created.
pub fn upsert_category_preset(
    presets: &mut Vec<CategoryPreset>,
    name: &str,
    enabled: &HashSet<String>,
) -> Result<bool, &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Preset name cannot be empty");
    }
    let mut categories: Vec<String> = enabled.iter().cloned().collect();
    categories.sort_unstable();
    if let Some(existing) = presets
        .iter_mut()
        .find(|p| p.name.eq_ignore_ascii_case(trimmed))
    {
        existing.name = trimmed.to_string();
        existing.categories = categories;
        return Ok(true);
    }
    if presets.len() >= MAX_CATEGORY_PRESETS {
        return Err("Preset limit reached (delete one first)");
    }
    presets.push(CategoryPreset {
        name: trimmed.to_string(),
        categories,
    });
    Ok(false)
}

/// Suggest the lowest unused `"Preset N"` name.
pub fn next_default_preset_name(presets: &[CategoryPreset]) -> String {
    for n in 1..=(MAX_CATEGORY_PRESETS + 1) {
        let cand = format!("Preset {n}");
        if !presets.iter().any(|p| p.name.eq_ignore_ascii_case(&cand)) {
            return cand;
        }
    }
    format!("Preset {}", presets.len() + 1)
}

/// A user-dropped pin (Shift+Right-Click). Pins in order also form the route
/// polyline whose total length is shown on the map.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomPin {
    pub u: f64,
    pub v: f64,
    #[serde(default)]
    pub label: String,
}

pub const TEXT_SCALE_MIN: f32 = 0.75;
pub const TEXT_SCALE_MAX: f32 = 2.5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProgress {
    #[serde(flatten)]
    pub found: FoundLedger,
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
    /// Dismissed the onboarding tips (double-click waypoint, Fastest GPS, GitHub star).
    #[serde(default)]
    pub seen_tips_v2: bool,
    /// Number of times the user has launched the app (for the one-time 2nd-open star reminder).
    #[serde(default)]
    pub open_count: u32,
    /// True once the user clicked the GitHub star button in the app.
    #[serde(default)]
    pub github_starred: bool,
    /// True once the 2nd-open star reminder or follow-up thank-you has been shown.
    #[serde(default)]
    pub seen_star_reminder: bool,
    /// True if the user clicked No on the one-click VISE script installer card.
    #[serde(default)]
    pub declined_mod_install: bool,
    /// App version for which the installer card was declined; a new version prompts again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declined_mod_version: Option<String>,
    /// Onboarding reset revision; bump `ONBOARDING_REV` in a future release to re-run onboarding once.
    #[serde(default)]
    pub onboarding_rev: u32,
    /// User pins; missing in progress.json files from before v0.4.0.
    #[serde(default)]
    pub custom_pins: Vec<CustomPin>,
    #[serde(default)]
    pub auto_open: bool,
    /// Auto-open aims with the character instead of the camera.
    #[serde(default)]
    pub aim_with_player: bool,
    /// Compass mode: while following, rotate the map so the look direction points up.
    #[serde(default)]
    pub compass_rotate: bool,
    /// Hidden marker icon set: false keeps the older atlas, true uses the current
    /// LootGoblinTracker one. Edit in progress.json; no UI control.
    #[serde(default)]
    pub new_icons: bool,
    /// Hidden found-marker style in progress.json: `"mixed"` (default),
    /// `"outlined"` (all green-outlined icons), or `"checkmark"` (all classic
    /// green checkmark circles). No UI control.
    #[serde(default)]
    pub found_icon_style: FoundIconStyle,
    /// UI text scale from the font size slider; missing in older files.
    #[serde(default = "default_text_scale")]
    pub text_scale: f32,
    /// Last waypoint sent to the game (game-world x, y), shown as a pin.
    #[serde(default)]
    pub waypoint: Option<(f64, f64)>,
    /// Legacy enabled_categories keys have been expanded once; prevents re-expanding
    /// `vehicle` (which is both a legacy parent and a current category) every launch.
    #[serde(default)]
    pub categories_migrated: bool,
    /// Named category-selection presets saved by the user; missing in older files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub category_presets: Vec<CategoryPreset>,
    /// Apply the fastest in-game GPS route (wrong-way shortcuts + better side) while GTAVIMap is open.
    #[serde(default = "default_true")]
    pub fastest_game_gps: bool,
    /// One-time migration flag so v0.6.0-0.6.2 users who defaulted off get turned on once.
    #[serde(default)]
    pub fastest_gps_default_migrated: bool,
    /// Hidden progress.json `hide_star` switch (true hides the GitHub star button and star tips).
    #[serde(default, skip_serializing_if = "is_false")]
    pub hide_star: bool,
    /// True once the user answered the one-time Randy's Wish List Yes/No card.
    #[serde(default)]
    pub wishlist_radar_prompted: bool,
    /// Enable the Randy's Wish List live loaded-area radar (editable in UI or progress.json).
    #[serde(default)]
    pub wishlist_radar_enabled: bool,
    /// Last dragged position of the Randy's Wish List mini floating window.
    #[serde(default)]
    pub wishlist_win_x: Option<i32>,
    #[serde(default)]
    pub wishlist_win_y: Option<i32>,
    /// Hidden progress.json `wishlist_over_game` switch (true makes the Randy's Wish List
    /// popup topmost and unowned so it shows over borderless GTA VI, not just the map).
    #[serde(default, skip_serializing_if = "is_false")]
    pub wishlist_over_game: bool,
    /// Monotonic snooze counter pushed to the VISE mod; kept across restarts.
    #[serde(default)]
    pub wishlist_snooze_seq: u32,
    /// Optional exact runner process name(s) to watch for GTA VI forks, separated by
    /// commas (e.g. "vodka.exe, mygame.exe").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch_exe: Option<String>,
    /// Runner root folder (the folder holding `data\7952987A`) when it is not
    /// one of the default locations. Auto-filled once the map attaches to a
    /// running game; can also be set by hand for offline save sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_dir: Option<String>,
    /// Update tag the user clicked Skip on; the updater stays quiet until a newer tag appears.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_update: Option<String>,
    /// Completion % of the last synced save, used to detect a new playthrough / rollback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_save_pct: Option<f32>,
    /// Unix-ms cutoff for ignoring an untouched pre-rollback `gtavimap_sync.json` offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_done_ignore_before_ms: Option<u64>,
    /// Block all outbound network requests and keep cached tiles/data on disk.
    #[serde(default, skip_serializing_if = "is_false")]
    pub offline_mode: bool,
}

/// Canonical Randy's Wish List vehicle table: `(model_name, display_name, mm3_64_hash)`.
/// Hashes match GTA VI 1.0.2.1 `ScriptFence` `$0xd2a6db1e` (`VehicleModel`) and `vise.mm3_64`.
pub const RANDY_WISHLIST_MODELS: &[(&str, &str, u64)] = &[
    ("zorrusso", "Granforma Zorrusso", 0xe2db_600c_92ac_9f01),
    ("vitello", "Pegassi Vitello", 0xb6d4_dcd1_e5ac_cbe0),
    ("infernus2", "Pegassi '96 Infernus", 0x5416_13f9_417c_82ba),
    ("windsor2", "Buckingham Windsor Drop", 0xe35f_4c93_2b2e_9c3f),
    ("toros", "Pegassi Toros", 0xa018_97a6_cc17_886a),
    ("tempesta", "Pegassi Tempesta", 0xc5df_eb18_0225_a12a),
    ("paragon", "Ascot Paragon", 0xd97c_b42a_0c5c_c67d),
    ("jugular", "Ocelot Jugular", 0x910b_1f81_91b0_be04),
    ("jubilee", "Buckingham Jubilee", 0xdfed_afe6_af05_44ca),
    ("italirsx", "Grotti Itali RSX", 0xfc18_ef4c_ce88_602d),
    ("growler", "Pfister Growler", 0x45f4_1128_d3e3_cce2),
    ("gauntlet4", "Bravado Gauntlet Hellfire", 0x1e4c_5b33_9626_c217),
    ("furia", "Piccia Furia", 0x53a3_f4ae_497e_0c3b),
    ("dubsta", "Benefactor Dubsta", 0x2e0b_7176_d197_8a5c),
    ("banshee", "Bravado Banshee", 0x4892_be1f_9e76_de37),
    ("baller8", "Gallivanter Baller ST-D", 0x4099_2ee4_e6b8_203d),
    ("carbonizzare", "Grotti Carbonizzare", 0xab50_f481_7420_4e80),
    ("neon", "Pfister Neon", 0xe37c_f089_bdaf_e9f0),
    ("cypher", "Ubermacht Cypher", 0x321b_763d_0586_6bad),
    ("mambagt", "Declasse '64 Mamba GT", 0x7bc4_9229_355a_3150),
    ("thrax", "Truffade Thrax", 0x9861_6824_b640_027a),
    ("coquette4", "Invetero Coquette D10", 0x96f7_9e5e_3405_b7e9),
];

pub fn wishlist_model_for_hash(hash: u64) -> Option<&'static str> {
    RANDY_WISHLIST_MODELS
        .iter()
        .find(|&&(_, _, h)| h == hash)
        .map(|&(m, _, _)| m)
}

fn default_text_scale() -> f32 {
    1.0
}

fn default_true() -> bool {
    true
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Default for UserProgress {
    fn default() -> Self {
        Self {
            found: FoundLedger::default(),
            enabled_categories: None,
            hide_collected: false,
            night_mode: false,
            center_u: None,
            center_v: None,
            zoom: None,
            seen_follow_tip: false,
            seen_tips_v2: false,
            open_count: 0,
            github_starred: false,
            seen_star_reminder: false,
            declined_mod_install: false,
            declined_mod_version: None,
            onboarding_rev: 0,
            custom_pins: Vec::new(),
            auto_open: false,
            aim_with_player: false,
            compass_rotate: false,
            new_icons: false,
            found_icon_style: FoundIconStyle::Mixed,
            text_scale: 1.0,
            waypoint: None,
            categories_migrated: false,
            category_presets: Vec::new(),
            fastest_game_gps: true,
            fastest_gps_default_migrated: false,
            hide_star: false,
            wishlist_radar_prompted: false,
            wishlist_radar_enabled: false,
            wishlist_win_x: None,
            wishlist_win_y: None,
            wishlist_over_game: false,
            wishlist_snooze_seq: 0,
            watch_exe: None,
            runner_dir: None,
            skipped_update: None,
            last_save_pct: None,
            mod_done_ignore_before_ms: None,
            offline_mode: false,
        }
    }
}

impl UserProgress {
    pub fn aims_at_camera(&self) -> bool {
        !self.aim_with_player
    }

    pub fn sanitize_text_scale(v: f32) -> f32 {
        if v.is_finite() && v > 0.0 {
            v.clamp(TEXT_SCALE_MIN, TEXT_SCALE_MAX)
        } else {
            1.0
        }
    }

    pub fn set_text_scale(&mut self, scale: f32) -> f32 {
        self.text_scale = Self::sanitize_text_scale(scale);
        self.text_scale
    }

    pub fn normalize_text_scale(&mut self) {
        self.set_text_scale(self.text_scale);
    }

    pub fn bump_open_count(&mut self) {
        self.open_count = self.open_count.saturating_add(1);
    }

    pub fn enabled_categories_split(&self) -> (HashSet<String>, bool) {
        (
            self.enabled_categories.clone().unwrap_or_default(),
            self.enabled_categories.is_none(),
        )
    }

    pub fn store_enabled_categories(&mut self, enabled: &HashSet<String>, parked: &HashSet<String>) {
        self.enabled_categories = Some(enabled.union(parked).cloned().collect());
    }

    pub fn load_camera(&self, center_u: &mut f64, center_v: &mut f64, zoom: &mut f64) {
        if let (Some(u), Some(v)) = (self.center_u, self.center_v) {
            *center_u = u;
            *center_v = v;
        }
        if let Some(z) = self.zoom {
            *zoom = z;
        }
    }

    pub fn store_camera(&mut self, center_u: f64, center_v: f64, zoom: f64) {
        self.center_u = Some(center_u);
        self.center_v = Some(center_v);
        self.zoom = Some(zoom);
    }

    pub fn load(path: &Path) -> (Self, Option<String>) {
        // Keep a damaged file for manual recovery instead of silently
        // becoming empty progress that the next save overwrites for good.
        // Rename (not copy+delete) so the original is never lost or overwritten.
        let broken = |path: &Path| -> (Self, Option<String>) {
            let base = path.with_extension("json.corrupt");
            let mut backup = base.clone();
            let mut n = 1u32;
            while backup.exists() {
                let mut name = base.as_os_str().to_os_string();
                name.push(format!(".{n}"));
                backup = std::path::PathBuf::from(name);
                n += 1;
            }
            if fs::rename(path, &backup).is_ok() {
                (Self::default(), None)
            } else {
                (
                    Self::default(),
                    Some("progress.json is damaged and could not be backed up; original kept, saving paused".into()),
                )
            }
        };
        match fs::read_to_string(path) {
            Ok(s) => match serde_json::from_str::<Self>(&s) {
                Ok(mut p) => {
                    p.custom_pins.truncate(MAX_CUSTOM_PINS);
                    p.custom_pins.retain(|pin| {
                        pin.u.is_finite()
                            && pin.v.is_finite()
                            && (0.0..=1.0).contains(&pin.u)
                            && (0.0..=1.0).contains(&pin.v)
                    });
                    (p, None)
                }
                Err(_) => broken(path),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Self::default(), None),
            // Invalid UTF-8 means the file itself is corrupt; back it up.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => broken(path),
            // Transient lock / permission error: keep the healthy file untouched and pause saving.
            Err(_) => (
                Self::default(),
                Some("progress.json could not be read; original kept, saving paused".into()),
            ),
        }
    }

    /// Atomic write (unique temp file + sync_all + rename) so progress is never corrupted on crash.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let tmp = unique_tmp_path(path);
        let write_res = File::create(&tmp)
            .and_then(|mut f| {
                f.write_all(json.as_bytes())?;
                f.sync_all()
            });
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        // Rename replaces the target atomically on Windows; deleting it
        // first would leave a window with no progress file at all.
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        Ok(())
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

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn unique_tmp_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".{}.{seq}.tmp", std::process::id()));
    PathBuf::from(name)
}

pub(crate) fn is_own_tmp_file(path: &Path) -> bool {
    let tag = format!(".{}.", std::process::id());
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.ends_with(".tmp") && n.contains(&tag))
}

pub(crate) fn write_cache_atomic(path: &Path, bytes: &[u8]) -> bool {
    if let Some(parent) = path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let tmp = unique_tmp_path(path);
    if fs::write(&tmp, bytes).is_ok() {
        if fs::rename(&tmp, path).is_ok() {
            return true;
        }
    }
    let _ = fs::remove_file(&tmp);
    false
}

fn fetch_or_cache_json<T: serde::de::DeserializeOwned>(
    client: &HttpClient,
    cache_dir: &Path,
    rel_path: &str,
    force_refresh: bool,
) -> Result<T, String> {
    let local_path = cache_dir.join("open_gta6").join(rel_path.replace('/', "\\"));
    let read_disk = || -> Option<T> {
        let bytes = fs::read(&local_path).ok()?;
        if !bytes.is_empty() {
            if let Ok(parsed) = serde_json::from_slice::<T>(&bytes) {
                return Some(parsed);
            }
        }
        // Poisoned cache entry: drop it so the next fetch heals.
        let _ = fs::remove_file(&local_path);
        None
    };
    let mut stale = None;
    if !force_refresh {
        if let Some(parsed) = read_disk() {
            if cache_is_fresh(&local_path) {
                return Ok(parsed);
            }
            stale = Some(parsed);
        }
    }
    let url_path = format!("{DATA_PREFIX}{}", rel_path.trim_start_matches('/'));
    let fetched = client.get_https(DATA_HOST, &url_path).and_then(|bytes| {
        let parsed: T = serde_json::from_slice(&bytes)
            .map_err(|_| format!("invalid data from server for {rel_path}"))?;
        Ok((bytes, parsed))
    });
    match fetched {
        Ok((bytes, parsed)) => {
            write_cache_atomic(&local_path, &bytes);
            Ok(parsed)
        }
        Err(e) => {
            if force_refresh {
                if let Some(parsed) = read_disk() {
                    return Ok(parsed);
                }
            } else if let Some(parsed) = stale {
                return Ok(parsed);
            }
            Err(e)
        }
    }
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
/// Excludes fixed-card descriptions that only mention a second nearby yellow box as a landmark.
fn is_rng_container_desc(desc: &str) -> bool {
    let d = desc.to_lowercase();
    if d.contains("holds a second")
        || d.contains("opposite the yellow")
        || d.contains("next to a yellow")
        || d.contains("next to the yellow")
        || d.contains("beside a yellow")
        || d.contains("beside the yellow")
    {
        return false;
    }
    d.contains("yellow toolbox")
        || d.contains("yellow box")
        || d.contains("yellow loot box")
        || d.contains("mailbox")
}

/// Detect markers whose own description/name explicitly reports cash or sellable drugs.
fn mentions_cash_or_drugs(name: &str, desc: &str) -> bool {
    let hay = format!("{} {}", name.to_lowercase(), desc.to_lowercase());
    hay.contains('$')
        || hay.contains("acid (drugs)")
        || hay
            .split(|c: char| !c.is_alphanumeric())
            .any(|t| matches!(t, "cash" | "money" | "cocaine" | "weed" | "drugs" | "meth" | "pills"))
}

/// Tag pins with verified solo/duo/character spawn locks from GTA VI's story ECS (`T1506`).
fn detect_spawn_mode(id: &str, kind: &str, name: &str, desc: &str) -> SpawnMode {
    match id {
        "easter-egg-005"
        | "side-mission-039"
        | "easter-egg-085"
        | "vice-city-portal-014"
        | "easter-egg-038"
        | "easter-egg-123"
        | "easter-egg-223"
        | "random-event-105"
        | "random-event-340"
        | "random-event-823"
        | "random-event-1204" => return SpawnMode::SoloOnly,
        "random-event-052"
        | "random-event-053"
        | "random-event-088"
        | "random-event-708"
        | "random-event-1021"
        | "random-event-1202" => return SpawnMode::JasonSolo,
        "easter-egg-008" => return SpawnMode::JasonOnly,
        "random-event-611"
        | "random-event-849"
        | "random-event-1009"
        | "random-event-1197" => return SpawnMode::LuciaSolo,
        _ => {}
    }
    if kind != "event" && kind != "other" {
        return SpawnMode::Any;
    }
    let n = name.to_lowercase();
    if n.contains("bridge jump")
        || n.contains("jump together")
        || n.contains("people jumping in the water")
        || n.contains("pill dealers in a van")
        || n.contains("pill dealers van pursuit")
    {
        return SpawnMode::DuoOnly;
    }
    if n.contains("celine") || n.contains("woman at the gym") {
        return SpawnMode::JasonSolo;
    }
    if n.contains("couch trap")
        || n.contains("sofa trap")
        || n.contains("woman with a couch")
        || n.contains("girl with a sofa")
        || n.contains("loading a couch")
        || n.contains("lady with a couch")
        || n.contains("sofa help")
        || n.contains("package delivery")
        || n.contains("delivery van crash")
        || n.contains("delivery help")
        || n.contains("sahara delivery")
        || (n.contains("sahara truck crash") && desc.to_lowercase().contains("deliver"))
        || n.contains("iguana shooting")
        || n.contains("shooting contest (ecologists)")
        || n.contains("target practice with rednecks")
        || n.contains("earnings interview")
        || n.contains("influencer interview")
        || n.contains("livestreamer interview")
        || n.contains("revenge on kolt")
        || n.contains("sal, shooting victim")
        || n.contains("saving the wounded")
        || n.contains("scarlet sun")
    {
        return SpawnMode::SoloOnly;
    }
    SpawnMode::Any
}

/// Load Open GTA 6 Map categories and locations (using disk cache unless `force_refresh` is true).
pub fn load_map_data(
    client: Arc<HttpClient>,
    cache_dir: &Path,
    force_refresh: bool,
) -> Result<MapData, String> {
    let raw_cats: RawCategories =
        fetch_or_cache_json(&client, cache_dir, "data/categories.json", force_refresh)?;
    let raw_locs: Vec<RawLocation> =
        fetch_or_cache_json(&client, cache_dir, "data/locations.json", force_refresh)?;

    let mut data = build_map_data(raw_cats.kinds, raw_locs);
    clean_card_pins(&mut data);
    snap_to_rpf_coords(&client, cache_dir, &mut data, force_refresh);
    apply_verified_pin_overrides(&mut data);
    shrink_map_data(&mut data);
    Ok(data)
}

/// Release growth slack from the load-time Vecs (markers grow to a power of two).
fn shrink_map_data(data: &mut MapData) {
    data.markers.shrink_to_fit();
    data.categories.shrink_to_fit();
    for category in &mut data.categories {
        category.marker_indices.shrink_to_fit();
    }
    data.key_aliases.shrink_to_fit();
}

fn apply_verified_pin_overrides(data: &mut MapData) {
    for m in &mut data.markers {
        if let Some(&(_, x, y)) = VERIFIED_PIN_OVERRIDES.iter().find(|(key, _, _)| key == &m.key) {
            let (u, v) = game_to_uv(x, y);
            m.game_x = x;
            m.game_y = y;
            m.u = u;
            m.v = v;
        }
    }
}

/// Normalize a card display name for spatial duplicate detection: only a trailing
/// `(Standard)` is ignored so `Victor Maravilla` and `Victor Maravilla (Standard)` match,
/// while rarity variants like `Kalvyn (Underdog)` / `Kalvyn (Purple)` stay distinct.
fn normalized_card_base(name: &str) -> String {
    let s = name.trim().to_lowercase();
    match s.strip_suffix("(standard)") {
        Some(base) => base.trim_end().to_string(),
        None => s,
    }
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
    let loot_pins: Vec<(f64, f64, String)> = loot_cat
        .map(|lc| {
            data.categories[lc]
                .marker_indices
                .iter()
                .map(|&i| {
                    let m = &data.markers[i];
                    (m.game_x, m.game_y, m.key.clone())
                })
                .collect()
        })
        .unwrap_or_default();

    let mut drop_indices: HashSet<usize> = HashSet::new();
    let mut moved_to_loot: Vec<usize> = Vec::new();
    let mut fixed_cards: Vec<usize> = Vec::new();
    let mut aliases: HashMap<String, String> = HashMap::new();
    let mut rng_dropped = 0usize;
    let mut merged = 0usize;

    for &mi in &data.categories[card_cat].marker_indices {
        let m = &data.markers[mi];
        if m.rng_warning {
            let nearest_loot = loot_pins
                .iter()
                .filter_map(|(lx, ly, key)| {
                    let dx = m.game_x - lx;
                    let dy = m.game_y - ly;
                    let d2 = dx * dx + dy * dy;
                    (d2 <= 20.0 * 20.0).then_some((d2, key))
                })
                .min_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, key)) = nearest_loot {
                aliases.insert(m.key.clone(), key.clone());
                drop_indices.insert(mi);
                rng_dropped += 1;
            } else if loot_cat.is_none() {
                drop_indices.insert(mi);
                rng_dropped += 1;
            } else {
                moved_to_loot.push(mi);
            }
        } else {
            fixed_cards.push(mi);
        }
    }

    let moved = moved_to_loot.len();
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
            aliases.insert(
                data.markers[drop].key.clone(),
                data.markers[keep].key.clone(),
            );
            drop_indices.insert(drop);
            merged += 1;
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

    // Follow merge chains (a kept marker can itself be dropped by a richer duplicate later)
    // to the final surviving marker key.
    let mut resolved: HashMap<String, String> = HashMap::with_capacity(aliases.len());
    for (from, to) in &aliases {
        let mut target = to.clone();
        for _ in 0..=aliases.len() {
            match aliases.get(&target) {
                Some(next) if next != &target => target = next.clone(),
                _ => break,
            }
        }
        resolved.insert(from.clone(), target);
    }
    data.key_aliases = resolved;
    data.qa.cards_dropped = rng_dropped;
    data.qa.cards_merged = merged;
    data.qa.cards_moved = moved;
}

#[derive(Deserialize)]
struct RawRpfMarker {
    #[serde(default)]
    key: String,
    x: Option<f64>,
    y: Option<f64>,
}

#[derive(Deserialize)]
struct RawRpfGroup {
    #[serde(default)]
    key: String,
    markers: Vec<RawRpfMarker>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawRpfDoc {
    Many(Vec<RawRpfGroup>),
    One(RawRpfGroup),
}

type RpfGroups = Vec<(String, Vec<NativePoint>)>;

fn parse_rpf_doc(bytes: &[u8]) -> Option<RpfGroups> {
    let groups = match serde_json::from_slice::<RawRpfDoc>(bytes).ok()? {
        RawRpfDoc::Many(v) => v,
        RawRpfDoc::One(g) => vec![g],
    };
    Some(
        groups
            .into_iter()
            .map(|g| {
                let pts = g
                    .markers
                    .into_iter()
                    .filter_map(|m| {
                        let (x, y) = (m.x?, m.y?);
                        (x.is_finite() && y.is_finite()).then_some(NativePoint {
                            x,
                            y,
                            key: m.key,
                        })
                    })
                    .collect();
                (g.key, pts)
            })
            .collect(),
    )
}

fn fetch_or_cache_rpf(
    client: &HttpClient,
    cache_dir: &Path,
    filename: &str,
    force_refresh: bool,
) -> Option<RpfGroups> {
    let local_path = cache_dir.join("data").join("gtavi").join(filename);
    let read_disk = || -> Option<RpfGroups> {
        let bytes = fs::read(&local_path).ok()?;
        if !bytes.is_empty() {
            if let Some(groups) = parse_rpf_doc(&bytes) {
                return Some(groups);
            }
        }
        let _ = fs::remove_file(&local_path);
        None
    };
    let mut stale = false;
    if !force_refresh {
        if let Some(groups) = read_disk() {
            if cache_is_fresh(&local_path) {
                return Some(groups);
            }
            stale = true;
        }
    }
    // gtavimap.com stopped serving these files; the JeanRopke GitHub Pages
    // mirror serves the identical dataset under /GTAVIMap/.
    let url_path = format!("/GTAVIMap/data/gtavi/{filename}");
    if let Ok(bytes) = client.get_https(RPF_HOST, &url_path) {
        if let Some(groups) = parse_rpf_doc(&bytes) {
            write_cache_atomic(&local_path, &bytes);
            return Some(groups);
        }
    }
    // Offline or server hiccup during Refresh/expiry: fall back to a valid cached copy instead of dropping it.
    if force_refresh || stale { read_disk() } else { None }
}

#[derive(Debug, Clone, PartialEq)]
struct NativePoint {
    x: f64,
    y: f64,
    key: String,
}

fn select_rpf_points(doc: &RpfGroups, groups: &[&str]) -> Option<Vec<NativePoint>> {
    if !groups.is_empty() && !groups.iter().all(|g| doc.iter().any(|(k, _)| k == g)) {
        return None;
    }
    let mut pts = Vec::new();
    for (k, gpts) in doc {
        if groups.is_empty() || groups.contains(&k.as_str()) {
            pts.extend_from_slice(gpts);
        }
    }
    Some(pts)
}

#[cfg(test)]
fn parse_rpf_points(bytes: &[u8], groups: &[&str]) -> Option<Vec<NativePoint>> {
    let doc = parse_rpf_doc(bytes)?;
    select_rpf_points(&doc, groups)
}

fn apply_snap(markers: &mut [Marker], mi: usize, pt: &NativePoint) -> bool {
    let (u, v) = game_to_uv(pt.x, pt.y);
    if u.is_finite() && v.is_finite() {
        markers[mi].game_x = pt.x;
        markers[mi].game_y = pt.y;
        markers[mi].u = u;
        markers[mi].v = v;
        true
    } else {
        false
    }
}

/// Greedy 1-to-1 closest-pair snapping within `max_dist_m` so neighboring pins never collapse
/// onto the same RPF coordinate.
fn snap_category_1to1(
    markers: &mut [Marker],
    marker_indices: &[usize],
    rpf_pts: &[NativePoint],
    max_dist_m: f64,
) -> usize {
    if marker_indices.is_empty() || rpf_pts.is_empty() {
        return 0;
    }
    let max_d2 = max_dist_m * max_dist_m;
    let mut pairs: Vec<(f64, usize, usize)> = Vec::new();
    for &mi in marker_indices {
        let m = &markers[mi];
        for (ri, pt) in rpf_pts.iter().enumerate() {
            let dx = m.game_x - pt.x;
            let dy = m.game_y - pt.y;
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
        if apply_snap(markers, mi, &rpf_pts[ri]) {
            snapped += 1;
        }
    }
    snapped
}

/// Open GTA 6 Map card set names -> RPF marker key prefix.
const CARD_TEAMS: &[(&str, &str)] = &[
    ("Legends of Ratface", "card_ratface_"),
    ("Right Wing: America's Hero", "card_americas_hero_"),
    ("Jack of Hearts", "card_jack_of_hearts_"),
    ("Ed Comics Universe", "card_ed_comics_"),
    ("Nine1Nine", "card_nine1nine_"),
    ("Vice City Club De Fútbol", "card_futbol_"),
    ("Delights", "card_delights_"),
    ("Liberty City Penetrators", "card_penetrators_"),
    ("Los Santos Corkers", "card_corkers_"),
    ("Vice City Manatees", "card_manatees_"),
    ("Vice City Narcos", "card_narcos_"),
    ("Vice City Flamingos", "card_flamingos_"),
    ("America's Next Top Hooker", "card_top_hooker_"),
    ("Liberty City Swingers", "card_swingers_"),
    ("Liberty City Wrath", "card_wrath_"),
    ("Los Santos Pounders", "card_pounders_"),
    ("Los Santos Panic", "card_panic_"),
    ("Backyard Wrestling", "card_wrestling_"),
];

fn card_char(c: char) -> Option<char> {
    let lower = c.to_lowercase().next().unwrap_or(c);
    if lower.is_ascii_alphanumeric() {
        return Some(lower);
    }
    Some(match lower {
        'á' | 'à' | 'â' | 'ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        _ => return None,
    })
}

fn card_key(s: &str) -> String {
    s.chars()
        .filter(|&c| c != '\'' && c != '’')
        .filter_map(card_char)
        .collect()
}

fn card_tokens(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for c in s.chars().filter(|&c| c != '\'' && c != '’') {
        match card_char(c) {
            Some(ch) => cur.push(ch),
            None if !cur.is_empty() => tokens.push(std::mem::take(&mut cur)),
            None => {}
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    if tokens.first().is_some_and(|t| t == "the") {
        tokens.remove(0);
    }
    tokens
}

fn card_team_prefix(set_name: &str) -> Option<&'static str> {
    let want = card_key(set_name);
    let want = want.strip_prefix("the").unwrap_or(&want);
    CARD_TEAMS.iter().find_map(|&(name, prefix)| {
        let key = card_key(name);
        ((key.strip_prefix("the").unwrap_or(&key)) == want).then_some(prefix)
    })
}

struct CardProbe {
    team_prefix: Option<&'static str>,
    player_key: String,
    player_tokens: Vec<String>,
    color_key: Option<String>,
}

struct NativeCard {
    team_prefix: &'static str,
    player_key: String,
    player_tokens: Vec<String>,
    color_key: String,
}

fn split_player_color(s: &str) -> (&str, Option<&str>) {
    let s = s.trim();
    if let Some(stripped) = s.strip_suffix(')') {
        if let Some((player, color)) = stripped.rsplit_once(" (") {
            if !player.trim().is_empty() && !color.trim().is_empty() {
                return (player.trim(), Some(color.trim()));
            }
        }
    }
    (s, None)
}

fn make_card_probe(
    team_prefix: Option<&'static str>,
    player: &str,
    color: Option<&str>,
) -> Option<CardProbe> {
    let player_key = card_key(player);
    let player_tokens = card_tokens(player);
    if player_key.is_empty() || player_tokens.is_empty() {
        return None;
    }
    let color_key = match color {
        Some(c) => {
            let key = card_key(c);
            if key.is_empty() {
                return None;
            }
            Some(key)
        }
        None => None,
    };
    Some(CardProbe { team_prefix, player_key, player_tokens, color_key })
}

fn parse_card_probe(name: &str) -> Option<CardProbe> {
    let trimmed = name.trim();
    let stripped = trimmed
        .strip_prefix("The ")
        .or_else(|| trimmed.strip_prefix("the "))
        .unwrap_or(trimmed);
    if let Some((left, right)) = stripped.rsplit_once(" · ") {
        if let Some(set_name) = right.strip_suffix(" card") {
            let team = card_team_prefix(set_name)?;
            let (player, color) = split_player_color(left);
            return make_card_probe(Some(team), player, color);
        }
    }
    if let Some((set_name, right)) = stripped.split_once(" card: ") {
        let team = card_team_prefix(set_name)?;
        let (player, color) = split_player_color(right);
        return make_card_probe(Some(team), player, color);
    }
    if stripped
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w.eq_ignore_ascii_case("card"))
    {
        return None;
    }
    let (player, color) = split_player_color(stripped);
    make_card_probe(None, player, color)
}

fn parse_native_card(key: &str) -> Option<NativeCard> {
    let team_prefix = CARD_TEAMS
        .iter()
        .find_map(|&(_, prefix)| key.starts_with(prefix).then_some(prefix))?;
    let mut rest = &key[team_prefix.len()..];
    if let Some((head, tail)) = rest.rsplit_once('_') {
        if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
            rest = head;
        }
    }
    let mut tokens: Vec<&str> = rest.split('_').filter(|t| !t.is_empty()).collect();
    let n = tokens.len();
    if n < 2 {
        return None;
    }
    let color_len = if n >= 3
        && matches!(
            (tokens[n - 2], tokens[n - 1]),
            ("deep", "red")
                | ("navy", "blue")
                | ("dusty", "pink")
                | ("light", "blue")
                | ("bright", "orange")
        )
    {
        2
    } else {
        1
    };
    if n <= color_len {
        return None;
    }
    let color_key = tokens[n - color_len..].concat();
    tokens.truncate(n - color_len);
    if tokens.first().is_some_and(|t| *t == "the") {
        tokens.remove(0);
    }
    if tokens.is_empty() {
        return None;
    }
    let player_tokens: Vec<String> = tokens.iter().map(|t| (*t).to_string()).collect();
    let player_key = player_tokens.concat();
    Some(NativeCard { team_prefix, player_key, player_tokens, color_key })
}

fn card_player_matches(probe: &CardProbe, native: &NativeCard) -> bool {
    if probe.player_key == native.player_key || probe.player_tokens == native.player_tokens {
        return true;
    }
    let probe_in_native = probe.player_tokens.iter().all(|t| native.player_tokens.contains(t));
    let native_in_probe = native.player_tokens.iter().all(|t| probe.player_tokens.contains(t));
    probe_in_native || native_in_probe
}

fn card_identity_matches(probe: &CardProbe, native: &NativeCard) -> bool {
    if let Some(color) = &probe.color_key {
        if color != &native.color_key {
            return false;
        }
    }
    card_player_matches(probe, native)
}

/// Identity-aware 1-to-1 card snapping. Cards are matched by set + player (+ colour
/// when the community name specifies one) before distance; bare player names only
/// snap when they identify one native card globally. Unmatched cards stay at their
/// community coordinates instead of snapping to a neighbouring wrong card.
fn snap_cards_1to1(
    markers: &mut [Marker],
    marker_indices: &[usize],
    rpf_pts: &[NativePoint],
    max_dist_m: f64,
) -> usize {
    if marker_indices.is_empty() || rpf_pts.is_empty() {
        return 0;
    }
    // shortcut: identity comes from display-name set/player/color tokens, so a renamed
    // card stays unsnapped; upgrade to hashed card IDs if upstream stops matching keys.
    let natives: Vec<Option<NativeCard>> =
        rpf_pts.iter().map(|p| parse_native_card(&p.key)).collect();
    let max_d2 = max_dist_m * max_dist_m;
    let mut pairs: Vec<(u8, f64, usize, usize)> = Vec::new();
    for &mi in marker_indices {
        let m = &markers[mi];
        if m.rng_warning {
            continue;
        }
        let Some(probe) = parse_card_probe(&m.name) else {
            continue;
        };
        let tier = if probe.color_key.is_some() { 0u8 } else { 1u8 };
        if let Some(team) = probe.team_prefix {
            for (ri, native) in natives.iter().enumerate() {
                let Some(native) = native else { continue };
                if native.team_prefix != team || !card_identity_matches(&probe, native) {
                    continue;
                }
                let pt = &rpf_pts[ri];
                let dx = m.game_x - pt.x;
                let dy = m.game_y - pt.y;
                let d2 = dx * dx + dy * dy;
                if d2 <= max_d2 {
                    pairs.push((tier, d2, mi, ri));
                }
            }
        } else {
            let mut only = None;
            let mut count = 0usize;
            for (ri, native) in natives.iter().enumerate() {
                if native
                    .as_ref()
                    .is_some_and(|n| card_identity_matches(&probe, n))
                {
                    count += 1;
                    only = Some(ri);
                    if count > 1 {
                        break;
                    }
                }
            }
            let Some(ri) = only.filter(|_| count == 1) else { continue };
            let pt = &rpf_pts[ri];
            let dx = m.game_x - pt.x;
            let dy = m.game_y - pt.y;
            let d2 = dx * dx + dy * dy;
            if d2 <= max_d2 {
                pairs.push((tier, d2, mi, ri));
            }
        }
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut used_m = HashSet::new();
    let mut used_r = vec![false; rpf_pts.len()];
    let mut snapped = 0usize;
    for (_, _, mi, ri) in pairs {
        if used_r[ri] || !used_m.insert(mi) {
            continue;
        }
        used_r[ri] = true;
        if apply_snap(markers, mi, &rpf_pts[ri]) {
            snapped += 1;
        }
    }
    snapped
}

fn snap_warnings(failed: &[&str], zero_match: &[&str]) -> Option<String> {
    let mut parts = Vec::new();
    if !failed.is_empty() {
        let mut names = failed.to_vec();
        names.sort_unstable();
        names.dedup();
        parts.push(format!(
            "native coordinates unavailable for {} files, community positions shown",
            names.join(", ")
        ));
    }
    if !zero_match.is_empty() {
        parts.push(format!("native snap matched 0 pins for {}", zero_match.join(", ")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("; "))
    }
}

fn snap_to_rpf_coords(
    client: &HttpClient,
    cache_dir: &Path,
    data: &mut MapData,
    force_refresh: bool,
) {
    // Only keep parsed points for files referenced by more than one category;
    // single-use files (e.g. 1.5 MB native-vehicle-spawns.json) drop immediately.
    let mut uses: HashMap<&str, usize> = HashMap::new();
    let mut to_warm: Vec<&str> = Vec::new();
    for &(kind, files, _) in RPF_SNAP_SOURCES {
        if !data.categories.iter().any(|c| c.key == kind) {
            continue;
        }
        for &(f, _) in files {
            let count = uses.entry(f).or_insert(0);
            if *count == 0
                && (force_refresh || !cache_is_fresh(&cache_dir.join("data").join("gtavi").join(f)))
            {
                to_warm.push(f);
            }
            *count += 1;
        }
    }
    // Cold start or Refresh: fetch missing RPF files in parallel (capped at 6
    // workers) so a virgin launch doesn't block on ~19 sequential HTTPS calls.
    let mut warmed: HashMap<&str, RpfGroups> = HashMap::new();
    let mut warm_failed: HashSet<&str> = HashSet::new();
    if to_warm.len() > 1 {
        let attempted = to_warm.clone();
        let queue = std::sync::Mutex::new(to_warm);
        let done = std::sync::Mutex::new(Vec::<(&str, RpfGroups)>::new());
        let workers = 6usize;
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| loop {
                    let next = queue.lock().unwrap().pop();
                    let Some(f) = next else { break };
                    if let Some(groups) = fetch_or_cache_rpf(client, cache_dir, f, force_refresh) {
                        done.lock().unwrap().push((f, groups));
                    }
                });
            }
        });
        for (f, groups) in done.into_inner().unwrap() {
            warmed.insert(f, groups);
        }
        for f in attempted {
            if !warmed.contains_key(f) {
                warm_failed.insert(f);
            }
        }
    }
    let mut file_cache: HashMap<&str, Option<RpfGroups>> = HashMap::new();
    let mut failed: Vec<&str> = Vec::new();
    let mut zero_match: Vec<&str> = Vec::new();
    for &(kind, files, max_dist) in RPF_SNAP_SOURCES {
        let Some(cat_idx) = data.categories.iter().position(|c| c.key == kind) else {
            continue;
        };
        let failed_before = failed.len();
        let mut rpf_pts = Vec::new();
        for &(f, groups) in files {
            let shared = uses.get(f).copied().unwrap_or(0) > 1;
            let (doc_exists, selected): (bool, Option<Vec<NativePoint>>) =
                if let Some(doc) = warmed.get(f) {
                    (true, select_rpf_points(doc, groups))
                } else if warm_failed.contains(f) {
                    (false, None)
                } else {
                    let need_refresh = force_refresh && !warmed.contains_key(f);
                    let single;
                    let fetched = if shared {
                        file_cache
                            .entry(f)
                            .or_insert_with(|| fetch_or_cache_rpf(client, cache_dir, f, need_refresh))
                            .as_ref()
                    } else {
                        single = fetch_or_cache_rpf(client, cache_dir, f, need_refresh);
                        single.as_ref()
                    };
                    match fetched {
                        Some(doc) => (true, select_rpf_points(doc, groups)),
                        None => (false, None),
                    }
                };
            match selected {
                Some(pts) => rpf_pts.extend(pts),
                None if doc_exists => {
                    failed.push(f);
                    // Bad/unexpected structure for this group: drop the cached copy so it heals.
                    let _ = fs::remove_file(cache_dir.join("data").join("gtavi").join(f));
                }
                None => {
                    // Network error: report unavailable, never delete a cached file on disk.
                    failed.push(f);
                }
            }
        }
        let indices = data.categories[cat_idx].marker_indices.clone();
        let eligible = indices
            .iter()
            .filter(|&&mi| kind != "card" || !data.markers[mi].rng_warning)
            .count();
        let snapped = if kind == "card" {
            snap_cards_1to1(&mut data.markers, &indices, &rpf_pts, max_dist)
        } else {
            snap_category_1to1(&mut data.markers, &indices, &rpf_pts, max_dist)
        };
        data.qa.snap_eligible += eligible;
        data.qa.snap_matched += snapped;
        if eligible > 0 && snapped == 0 && failed.len() == failed_before {
            zero_match.push(kind);
        }
    }
    if let Some(warning) = snap_warnings(&failed, &zero_match) {
        data.warning = Some(warning);
    }
}

/// Parent kinds split into per-`type` subcategories (see `split_subcategory`).
pub const SPLIT_PARENTS: &[&str] = &["weapon", "other", "vehicle", "gang"];

fn slugify(s: &str) -> String {
    let mut out = String::new();
    for word in s.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(word);
    }
    out
}

/// Split overloaded Open GTA 6 Map kinds by their per-location `type`.
/// Returns `(category_key, display_name)` for a split subcategory, or None to
/// keep the location in its parent kind category.
/// Split keys are `{parent}-{slug}` (weapon: `weapon-unique` / `weapon-pickup`,
/// vehicle: `vehicle-request-*` / `vehicle-spawn`, gang: `gang-compound`,
/// other: `other-{type-slug}`), which `migrate_enabled_categories` relies on.
fn split_subcategory(kind: &str, item_type: &str, name: &str) -> Option<(String, String)> {
    let t = item_type.trim();
    // Legendary weapons are typed "Weapon pickup" upstream but are unique, keepable weapons.
    let legendary = name.to_lowercase().contains("legendary");
    match (kind, t) {
        ("weapon", _) if t == "Unique Weapon" || legendary => Some(("weapon-unique".into(), "Unique weapons".into())),
        ("weapon", "Weapon pickup") => Some(("weapon-pickup".into(), "Weapon pickups".into())),
        ("vehicle", "Vehicle request") => {
            let low = name.to_ascii_lowercase();
            if low.contains("randy") {
                Some(("vehicle-request-randy".into(), "Randy's Wish List".into()))
            } else if low.contains("moses") {
                Some(("vehicle-request-moses".into(), "Moses' Requests".into()))
            } else if low.contains("wyman") {
                Some(("vehicle-request-wyman".into(), "Wyman's Requests".into()))
            } else {
                Some(("vehicle-request".into(), "Vehicle requests".into()))
            }
        }
        ("vehicle", "Vehicle spawn") => Some(("vehicle-spawn".into(), "Vehicle spawns".into())),
        ("gang", "Gang compound") => Some(("gang-compound".into(), "Gang compounds".into())),
        ("other", t) if !t.is_empty() => Some((format!("other-{}", slugify(t)), t.to_string())),
        _ => None,
    }
}

/// Keep saved `enabled_categories` working across category splits:
/// legacy parent keys (`weapon`, `other`, `vehicle`, `gang`) expand once while
/// `run_legacy` is true; `vehicle-request` expands to `vehicle-request-*`
/// whenever the combined bucket is replaced by per-contact subcategories.
pub fn migrate_enabled_categories(
    enabled: &HashSet<String>,
    categories: &[Category],
    run_legacy: bool,
) -> HashSet<String> {
    let valid: HashSet<&str> = categories.iter().map(|c| c.key.as_str()).collect();
    let mut out: HashSet<String> = enabled
        .iter()
        .filter(|k| valid.contains(k.as_str()))
        .cloned()
        .collect();
    if run_legacy {
        for key in enabled {
            if SPLIT_PARENTS.contains(&key.as_str()) {
                let prefix = format!("{key}-");
                for c in categories {
                    if c.key == *key || c.key.starts_with(&prefix) {
                        out.insert(c.key.clone());
                    }
                }
            }
        }
    }
    if enabled.contains("vehicle-request") && !valid.contains("vehicle-request") {
        for c in categories {
            if c.key.starts_with("vehicle-request-") {
                out.insert(c.key.clone());
            }
        }
    }
    out
}

/// Saved category keys that are not in `categories` right now and were not
/// legacy parents that `migrate_enabled_categories` expands. Callers keep them
/// parked (and still saved in progress.json) so a partial or renamed upstream
/// dataset does not erase the user's selection; if the category comes back it
/// is enabled again.
pub fn parked_enabled_categories(enabled: &HashSet<String>, categories: &[Category]) -> HashSet<String> {
    let valid: HashSet<&str> = categories.iter().map(|c| c.key.as_str()).collect();
    let expands = |key: &str| {
        let prefix = format!("{key}-");
        categories.iter().any(|c| c.key == key || c.key.starts_with(&prefix))
    };
    enabled
        .iter()
        .filter(|k| !valid.contains(k.as_str()))
        .filter(|k| !(SPLIT_PARENTS.contains(&k.as_str()) && expands(k)))
        .filter(|k| !(k.as_str() == "vehicle-request" && expands("vehicle-request")))
        .cloned()
        .collect()
}

/// Permanent / repeatable infrastructure that stays visible even when found
/// markers are hidden (`Hide Found`): every Places category (safehouses,
/// shops incl. ATMs/gas/mod shops, transport, hospitals, ...) plus repeatable
/// service/activity subcategories outside Places.
pub fn is_permanent_category(cat: &Category) -> bool {
    cat.group == "Places"
        || matches!(
            cat.key.as_str(),
            "other-car-dealership"
                | "other-car-meet"
                | "other-armor-spawn"
                | "vehicle-spawn"
                | "fence"
        )
}

/// Hidden `progress.json` setting for how found markers render on the map.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoundIconStyle {
    /// Green-outlined category icon for every found pin.
    Outlined = 0,
    /// Classic green checkmark circle for every found pin.
    Checkmark = 1,
    /// Checkmark for one-time pickups/completions; green-outlined category
    /// icon for permanent, refreshing, photo/scan, and replayable pins.
    #[default]
    Mixed = 2,
}

impl FoundIconStyle {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Outlined,
            1 => Self::Checkmark,
            _ => Self::Mixed,
        }
    }

    pub fn uses_checkmark(self, cat: &Category) -> bool {
        match self {
            Self::Outlined => false,
            Self::Checkmark => true,
            Self::Mixed => !keeps_outlined_found_icon(cat),
        }
    }
}

/// Categories that keep the green-outlined category icon under `"mixed"` mode:
/// permanent places/services, refreshing events/loot/safes, photo/scan/art spots,
/// and replayable activities.
pub fn keeps_outlined_found_icon(cat: &Category) -> bool {
    is_permanent_category(cat)
        || matches!(
            cat.key.as_str(),
            "event"
                | "fishing"
                | "hunting"
                | "race"
                | "drone"
                | "arcade"
                | "range"
                | "meditation"
                | "mural"
                | "streetart"
                | "waink"
                | "other-waink-noflusher"
                | "loot"
                | "safe"
        )
}

fn build_map_data(kinds: Vec<RawKind>, locations: Vec<RawLocation>) -> MapData {
    let mut data = MapData::default();
    let mut cat_map: HashMap<String, usize> = HashMap::new();
    let mut seen_ids: HashSet<String> = HashSet::new();

    for k in kinds {
        let collectible = k.group == "Collectibles";
        let (pays_money, reward, unlock_note) = category_meta(&k.key, &k.group);
        let color_rgb = parse_hex_color(&k.colour, 0x4CC9F0);
        let idx = data.categories.len();
        cat_map.insert(k.key.clone(), idx);
        data.categories.push(Category {
            key: k.key,
            name: k.name,
            group: k.group,
            collectible,
            pays_money,
            reward,
            unlock_note,
            color_rgb,
            marker_indices: Vec::new(),
        });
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

        // Split overloaded kinds (weapon/other/vehicle/gang) into per-type subcategories.
        let split = split_subcategory(&loc.kind, &loc.item_type, &loc.name);
        let wanted_key = split
            .as_ref()
            .map(|(k, _)| k.as_str())
            .unwrap_or(loc.kind.as_str());
        let cat_idx = if let Some(&idx) = cat_map.get(wanted_key) {
            idx
        } else {
            let idx = data.categories.len();
            // Inherit group/colour/collectible from the parent kind category when present.
            let (group, color_rgb, collectible) = if wanted_key == "weapon-unique" {
                // Unique weapons are kept, like collectibles (yellow, as in game).
                ("Collectibles".to_string(), 0xF7C948, true)
            } else {
                cat_map
                    .get(loc.kind.as_str())
                    .map(|&pi| {
                        let p = &data.categories[pi];
                        (p.group.clone(), p.color_rgb, p.collectible)
                    })
                    .unwrap_or_else(|| ("Other".to_string(), 0xBDB2FF, false))
            };
            let (pays_money, reward, unlock_note) = category_meta(&loc.kind, &group);
            let reward = if wanted_key == "weapon-unique" {
                "No cash - unique weapon (often looted from gang operations)"
            } else {
                reward
            };
            let name = split
                .as_ref()
                .map(|(_, n)| n.clone())
                .unwrap_or_else(|| loc.kind.clone());
            data.categories.push(Category {
                key: wanted_key.to_string(),
                name,
                group,
                collectible,
                pays_money,
                reward,
                unlock_note,
                color_rgb,
                marker_indices: Vec::new(),
            });
            cat_map.insert(wanted_key.to_string(), idx);
            idx
        };

        let num_in_cat = data.categories[cat_idx].marker_indices.len() + 1;
        let raw_name = loc.name.trim();
        let name = if !raw_name.is_empty() {
            // Strip redundant "(Randy's/Moses'/Wyman's request)" suffix now that each contact has its own category.
            let stripped = if data.categories[cat_idx].key.starts_with("vehicle-request-") {
                raw_name
                    .rsplit_once(" (")
                    .filter(|(_, tail)| tail.to_ascii_lowercase().ends_with("request)"))
                    .map(|(head, _)| head.trim_end())
                    .unwrap_or(raw_name)
            } else {
                raw_name
            };
            if stripped.len() == loc.name.len() {
                loc.name
            } else {
                stripped.to_string()
            }
        } else if !loc.item_type.trim().is_empty() {
            format!("{} #{num_in_cat}", loc.item_type.trim())
        } else {
            format!("{} #{num_in_cat}", data.categories[cat_idx].name)
        };

        let area_trim_len = loc.area.trim().len();
        let region_trim_len = loc.region.trim().len();
        let mut area = if area_trim_len > 0 {
            loc.area
        } else if region_trim_len > 0 {
            loc.region
        } else {
            String::new()
        };
        if area.trim().len() != area.len() {
            area = area.trim().to_string();
        }

        let t = loc.item_type.trim();
        let d = loc.description.trim();
        let desc = if !t.is_empty() && !name.to_lowercase().contains(&t.to_lowercase()) {
            if d.is_empty() {
                t.to_string()
            } else {
                format!("{t}\n{d}")
            }
        } else if d.is_empty() {
            String::new()
        } else if d.len() == loc.description.len() {
            loc.description
        } else {
            d.to_string()
        };
        let mut screenshot = loc.screenshot.unwrap_or_default();
        let shot_trim_len = screenshot.trim().len();
        if shot_trim_len != screenshot.len() {
            screenshot = screenshot.trim().to_string();
        }
        let rng_warning = loc.kind == "card" && is_rng_container_desc(&desc);
        let pays_money = data.categories[cat_idx].pays_money || mentions_cash_or_drugs(&name, &desc);
        let spawn_mode = detect_spawn_mode(&loc.id, &loc.kind, &name, &desc);

        let marker_idx = data.markers.len();
        data.markers.push(Marker {
            key: loc.id,
            cat_idx,
            name,
            area,
            desc,
            screenshot,
            rng_warning,
            pays_money,
            spawn_mode,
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
        p.found.mark_found("hidden-package-001");
        p.found.mark_found("flamingo-001");
        p.hide_collected = true;
        p.night_mode = true;
        p.save(&path).expect("save");

        let (loaded, warning) = UserProgress::load(&path);
        assert!(warning.is_none());
        assert_eq!(loaded.found.collected().len(), 2);
        assert!(loaded.found.contains("hidden-package-001"));
        assert!(loaded.hide_collected);
        assert!(loaded.night_mode);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_progress_is_backed_up_not_overwritten() {
        let dir = std::env::temp_dir().join("gtavimap_test_corrupt");
        let path = dir.join("progress.json");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, "{not json").unwrap();
        let (loaded, warning) = UserProgress::load(&path);
        assert!(warning.is_none());
        assert!(loaded.found.collected().is_empty());
        let corrupt = path.with_extension("json.corrupt");
        assert_eq!(fs::read_to_string(&corrupt).unwrap(), "{not json");
        assert!(!path.exists());
        // A second corruption must not overwrite the first backup.
        fs::write(&path, "{second broken").unwrap();
        let (loaded2, warning2) = UserProgress::load(&path);
        assert!(warning2.is_none());
        assert!(loaded2.found.collected().is_empty());
        assert_eq!(fs::read_to_string(&corrupt).unwrap(), "{not json");
        assert_eq!(
            fs::read_to_string(path.with_extension("json.corrupt.1")).unwrap(),
            "{second broken"
        );
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_sanitizes_custom_pins() {
        let dir = std::env::temp_dir().join("gtavimap_test_custom_pins");
        let path = dir.join("progress.json");
        fs::create_dir_all(&dir).unwrap();
        let mut pins = vec![CustomPin { u: 1.5, v: 0.5, label: "bad".into() }];
        for i in 1..=70 {
            pins.push(CustomPin { u: 0.5, v: 0.5, label: format!("pin {i}") });
        }
        let json = serde_json::to_string(&pins).unwrap();
        fs::write(
            &path,
            format!(r#"{{"collected":[],"enabled_categories":null,"custom_pins":{json}}}"#),
        )
        .unwrap();
        let (loaded, warning) = UserProgress::load(&path);
        assert!(warning.is_none());
        // Truncated to the cap first, then the out-of-range pin is dropped.
        assert_eq!(loaded.custom_pins.len(), MAX_CUSTOM_PINS - 1);
        assert!(loaded.custom_pins.iter().all(|p| (0.0..=1.0).contains(&p.u)
            && (0.0..=1.0).contains(&p.v)
            && p.u.is_finite()
            && p.v.is_finite()));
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

        let data = build_map_data(kinds, locs);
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

    fn raw_loc(id: &str, kind: &str, item_type: &str) -> RawLocation {
        RawLocation {
            id: id.into(),
            kind: kind.into(),
            x: 451.5,
            y: 682.0,
            name: String::new(),
            item_type: item_type.into(),
            description: String::new(),
            area: String::new(),
            region: String::new(),
            screenshot: None,
        }
    }

    #[test]
    fn build_map_data_splits_weapon_other_and_vehicle_by_type() {
        let kinds = vec![
            RawKind { key: "weapon".into(), name: "Weapon pickups".into(), colour: "#aaaaaa".into(), group: "Crime".into() },
            RawKind { key: "other".into(), name: "Other".into(), colour: "#bbbbbb".into(), group: "Other".into() },
            RawKind { key: "vehicle".into(), name: "Standout vehicles".into(), colour: "#cccccc".into(), group: "Collectibles".into() },
        ];
        let locs = vec![
            raw_loc("unique-weapon-001", "weapon", "Unique Weapon"),
            raw_loc("weapon-spawn-001", "weapon", "Weapon pickup"),
            RawLocation { name: "Legendary Shotgun".into(), ..raw_loc("weapon-spawn-003", "weapon", "Weapon pickup") },
            raw_loc("wyman-car-001", "other", "Wyman Car"),
            raw_loc("shipwreck-001", "other", "Shipwreck"),
            raw_loc("car-meet-001", "other", "Car Meet"),
            raw_loc("vehicle-standout-1", "vehicle", "Standout vehicle"),
            raw_loc("vehicle-request-001", "vehicle", "Vehicle request"),
            RawLocation { name: "Comet (Randy's request)".into(), ..raw_loc("vehicle-request-002", "vehicle", "Vehicle request") },
            raw_loc("vehicle-spawn-001", "vehicle", "Vehicle spawn"),
            // Unsplit kind/type combo stays in its parent category.
            raw_loc("vehicle-standout-2", "vehicle", "Standout vehicle"),
        ];
        let loc_count = locs.len();
        let data = build_map_data(kinds, locs);
        let keys: HashSet<&str> = data.categories.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(
            keys,
            HashSet::from([
                "weapon-unique", "weapon-pickup", "other-wyman-car", "other-shipwreck",
                "other-car-meet", "vehicle", "vehicle-request", "vehicle-request-randy", "vehicle-spawn",
            ])
        );
        let by_key = |k: &str| data.categories.iter().find(|c| c.key == k).unwrap();
        assert_eq!(by_key("weapon-unique").name, "Unique weapons");
        assert!(by_key("weapon-unique").collectible);
        assert_eq!(by_key("weapon-unique").marker_indices.len(), 2);
        assert_eq!(by_key("weapon-pickup").marker_indices.len(), 1);
        assert_eq!(by_key("vehicle").marker_indices.len(), 2);
        assert!(by_key("vehicle-request").collectible); // inherits Collectibles group
        assert_eq!(by_key("vehicle-request-randy").name, "Randy's Wish List");
        assert!(by_key("vehicle-request-randy").collectible);
        let randy_mi = by_key("vehicle-request-randy").marker_indices[0];
        assert_eq!(data.markers[randy_mi].name, "Comet");
        assert!(!by_key("other-wyman-car").collectible);
        // No marker was lost in the split.
        assert_eq!(data.markers.len(), loc_count);
        assert_eq!(
            data.categories.iter().map(|c| c.marker_indices.len()).sum::<usize>(),
            loc_count
        );

        // Legacy progress.json values expand to every subcategory of their parent.
        let legacy: HashSet<String> = HashSet::from(["weapon".into(), "other".into(), "vehicle".into(), "gone".into()]);
        let migrated = migrate_enabled_categories(&legacy, &data.categories, true);
        assert_eq!(
            migrated,
            HashSet::from([
                "weapon-unique".to_string(), "weapon-pickup".into(),
                "other-wyman-car".into(), "other-shipwreck".into(), "other-car-meet".into(),
                "vehicle".into(), "vehicle-request".into(), "vehicle-request-randy".into(), "vehicle-spawn".into(),
            ])
        );
        // After migration the saved set holds subcategory keys only, so a later
        // manual toggle of one subcategory is not re-expanded.
        let only_pickup: HashSet<String> = HashSet::from(["weapon-pickup".into()]);
        assert_eq!(migrate_enabled_categories(&only_pickup, &data.categories, true), only_pickup);
        // Once migrated, `vehicle` means only the standout-vehicle category and must not
        // re-expand into the vehicle subcategories on every launch.
        let only_vehicle: HashSet<String> = HashSet::from(["vehicle".into()]);
        assert_eq!(
            migrate_enabled_categories(&only_vehicle, &data.categories, false),
            only_vehicle
        );
        assert_eq!(
            migrate_enabled_categories(&only_vehicle, &data.categories, true),
            HashSet::from([
                "vehicle".to_string(), "vehicle-request".into(),
                "vehicle-request-randy".into(), "vehicle-spawn".into(),
            ])
        );
    }

    #[test]
    fn permanent_guard_covers_places_and_repeatable_services_only() {
        let cat = |key: &str, group: &str| Category {
            key: key.into(),
            name: key.into(),
            group: group.into(),
            collectible: false,
            pays_money: false,
            reward: "",
            unlock_note: "",
            color_rgb: 0,
            marker_indices: Vec::new(),
        };
        assert!(is_permanent_category(&cat("safehouse", "Places"))); // safehouses/garages
        assert!(is_permanent_category(&cat("shop", "Places"))); // ATMs, gas, mod shops
        assert!(is_permanent_category(&cat("civic", "Places"))); // hospitals
        assert!(is_permanent_category(&cat("other-car-dealership", "Other")));
        assert!(is_permanent_category(&cat("vehicle-spawn", "Collectibles")));
        assert!(!is_permanent_category(&cat("card", "Collectibles")));
        assert!(!is_permanent_category(&cat("flamingo", "Collectibles")));
        assert!(!is_permanent_category(&cat("other-wyman-car", "Other")));
        assert!(!is_permanent_category(&cat("bank", "Crime"))); // robbery vaults, not service banks
    }

    #[test]
    fn found_icon_style_mixed_outlined_and_checkmark_rules() {
        let cat = |key: &str, group: &str| Category {
            key: key.into(),
            name: key.into(),
            group: group.into(),
            collectible: group == "Collectibles",
            pays_money: false,
            reward: "",
            unlock_note: "",
            color_rgb: 0,
            marker_indices: Vec::new(),
        };
        for (key, group) in [
            ("flamingo", "Collectibles"),
            ("scoop", "Collectibles"),
            ("package", "Collectibles"),
            ("doubloon", "Collectibles"),
            ("card", "Collectibles"),
            ("watch", "Collectibles"),
            ("bank", "Crime"),
            ("stunt", "Activities"),
        ] {
            let c = cat(key, group);
            assert!(FoundIconStyle::Mixed.uses_checkmark(&c), "{key} mixed");
            assert!(!FoundIconStyle::Outlined.uses_checkmark(&c), "{key} outlined");
            assert!(FoundIconStyle::Checkmark.uses_checkmark(&c), "{key} checkmark");
        }
        for (key, group) in [
            ("building", "Places"),
            ("safehouse", "Places"),
            ("fence", "Crime"),
            ("event", "Activities"),
            ("race", "Activities"),
            ("safe", "Crime"),
            ("loot", "Collectibles"),
            ("mural", "Collectibles"),
            ("streetart", "Collectibles"),
            ("waink", "Collectibles"),
        ] {
            let c = cat(key, group);
            assert!(!FoundIconStyle::Mixed.uses_checkmark(&c), "{key} mixed");
            assert!(!FoundIconStyle::Outlined.uses_checkmark(&c), "{key} outlined");
            assert!(FoundIconStyle::Checkmark.uses_checkmark(&c), "{key} checkmark");
        }
        assert_eq!(serde_json::to_string(&FoundIconStyle::Mixed).unwrap(), "\"mixed\"");
        assert_eq!(serde_json::to_string(&FoundIconStyle::Outlined).unwrap(), "\"outlined\"");
        assert_eq!(serde_json::to_string(&FoundIconStyle::Checkmark).unwrap(), "\"checkmark\"");
    }

    #[test]
    fn progress_without_custom_pins_still_loads_and_round_trips() {
        // progress.json written before v0.4.0 has no custom_pins field.
        let old = r#"{"collected":["a"],"enabled_categories":["card"],"hide_collected":true}"#;
        let p: UserProgress = serde_json::from_str(old).expect("legacy progress parses");
        assert!(p.custom_pins.is_empty());
        assert!(p.found.contains("a"));
        assert!(p.fastest_game_gps);

        let mut p2 = UserProgress::default();
        p2.custom_pins.push(CustomPin { u: 0.25, v: 0.75, label: "Pin 1".into() });
        let json = serde_json::to_string(&p2).expect("serialize");
        let back: UserProgress = serde_json::from_str(&json).expect("round trip");
        assert_eq!(back.custom_pins.len(), 1);
        assert_eq!(back.custom_pins[0].label, "Pin 1");
        assert!((back.custom_pins[0].u - 0.25).abs() < 1e-12);
    }

    #[test]
    fn snap_category_1to1_snaps_uniquely_within_radius() {
        let mk = |key: &str, gx: f64, gy: f64| {
            let (u, v) = game_to_uv(gx, gy);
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
                game_x: gx,
                game_y: gy,
                u,
                v,
            }
        };
        let mut markers = vec![
            mk("scoop-055", -6349.0, 2734.0), // 6.7m from RPF (-6342.5, 2731.9)
            mk("scoop-dup", -6348.0, 2735.0), // also near same RPF, should NOT collapse
            mk("scoop-far", -6400.0, 2734.0), // >25m away, stays untouched
        ];
        let rpf = vec![NativePoint { x: -6342.5, y: 2731.9, key: String::new() }];
        let n = snap_category_1to1(&mut markers, &[0, 1, 2], &rpf, 25.0);
        assert_eq!(n, 1);
        // Closest marker (index 1) gets the sole RPF point; the neighbor stays put.
        assert!((markers[1].game_x - (-6342.5)).abs() < 0.01);
        assert!((markers[0].game_x - (-6349.0)).abs() < 0.01);
        assert!((markers[2].game_x - (-6400.0)).abs() < 0.01);
    }

    #[test]
    fn snap_cards_matches_identity_and_prefers_explicit_variant() {
        let mk = |key: &str, name: &str, gx: f64, gy: f64, rng: bool| {
            let (u, v) = game_to_uv(gx, gy);
            Marker {
                key: key.into(),
                cat_idx: 0,
                name: name.into(),
                area: String::new(),
                desc: String::new(),
                screenshot: String::new(),
                rng_warning: rng,
                pays_money: false,
                spawn_mode: SpawnMode::Any,
                game_x: gx,
                game_y: gy,
                u,
                v,
            }
        };
        let pt = |x: f64, y: f64, key: &str| NativePoint { x, y, key: key.into() };
        let rpf = vec![
            pt(1000.0, 1000.0, "card_top_hooker_kalvyn_standard"),
            pt(2000.0, 1000.0, "card_ratface_wokester_purple"),
            pt(3000.0, 1002.9, "card_nine1nine_meghan_gold"),
            pt(3000.0, 4000.0, "card_penetrators_dangelou_miles_standard"),
        ];
        let mut markers = vec![
            mk("underdog", "America's Next Top Hooker card: Kalvyn (Underdog)", 1000.0, 1000.5, false),
            mk("standard", "America's Next Top Hooker card: Kalvyn (Standard)", 1000.0, 1012.7, false),
            mk("wokester-plain", "Legends of Ratface card: Wokester", 2000.0, 1002.8, false),
            mk("wokester-purple", "Legends of Ratface card: Wokester (Purple)", 2000.0, 1005.3, false),
            mk("dangelou", "Liberty City Penetrators card: D'Angelou Miles", 3000.0, 3000.0, false),
            mk("rng", "America's Next Top Hooker card: Kalvyn (Standard)", 1000.0, 1000.0, true),
        ];
        let n = snap_cards_1to1(&mut markers, &[0, 1, 2, 3, 4, 5], &rpf, 25.0);
        assert_eq!(n, 2);
        assert!((markers[0].game_y - 1000.5).abs() < 0.01, "underdog must not take standard");
        assert!((markers[1].game_x - 1000.0).abs() < 0.01 && (markers[1].game_y - 1000.0).abs() < 0.01);
        assert!((markers[2].game_y - 1002.8).abs() < 0.01, "plain pin must not take purple");
        assert!((markers[3].game_y - 1000.0).abs() < 0.01, "purple pin snaps despite being farther");
        assert!((markers[4].game_y - 3000.0).abs() < 0.01, "wrong card identity must not snap");
        assert!((markers[5].game_y - 1000.0).abs() < 0.01, "RNG pin stays untouched");
    }

    #[test]
    fn snap_cards_handles_teamless_names_containment_and_generic_names() {
        let mk = |key: &str, name: &str, gx: f64, gy: f64| {
            let (u, v) = game_to_uv(gx, gy);
            Marker {
                key: key.into(),
                cat_idx: 0,
                name: name.into(),
                area: String::new(),
                desc: String::new(),
                screenshot: String::new(),
                rng_warning: false,
                pays_money: false,
                spawn_mode: SpawnMode::Any,
                game_x: gx,
                game_y: gy,
                u,
                v,
            }
        };
        let pt = |x: f64, y: f64, key: &str| NativePoint { x, y, key: key.into() };
        let rpf = vec![
            pt(100.0, 100.0, "card_corkers_anthony_herndon_gold"),
            pt(200.0, 100.0, "card_swingers_garth_buxton_standard"),
            pt(300.0, 100.0, "card_manatees_tusi_taufua_silver"),
            pt(400.0, 100.0, "card_delights_crystal_standard"),
            pt(410.0, 100.0, "card_top_hooker_crystal_standard"),
            pt(500.0, 100.0, "card_americas_hero_right_vs_left_red"),
            pt(600.0, 100.0, "card_ed_comics_fornicator_orange"),
            pt(700.0, 100.0, "card_futbol_ayokunumi_kasimu_standard"),
        ];
        let mut markers = vec![
            mk("no-color", "Los Santos Corkers card: Anthony Herndon", 100.0, 101.0),
            mk("player-only-unique", "Garth Buxton", 200.0, 102.0),
            mk("player-only-color", "Tusi Taufua (Silver)", 300.0, 103.0),
            mk("player-only-ambiguous", "Crystal", 405.0, 101.0),
            mk("containment", "Right Wing: America's Hero card: Right Wing vs Left Wing", 500.0, 101.0),
            mk("leading-the", "Ed Comics Universe card: The Fornicator", 600.0, 101.0),
            mk("set-only", "Vice City Club De Fútbol card", 700.0, 101.0),
        ];
        let n = snap_cards_1to1(&mut markers, &[0, 1, 2, 3, 4, 5, 6], &rpf, 25.0);
        assert_eq!(n, 5);
        assert!((markers[0].game_x - 100.0).abs() < 0.01 && (markers[0].game_y - 100.0).abs() < 0.01);
        assert!((markers[1].game_y - 100.0).abs() < 0.01);
        assert!((markers[2].game_y - 100.0).abs() < 0.01);
        assert!((markers[3].game_y - 101.0).abs() < 0.01, "ambiguous player-only name stays put");
        assert!((markers[4].game_y - 100.0).abs() < 0.01);
        assert!((markers[5].game_y - 100.0).abs() < 0.01);
        assert!((markers[6].game_y - 101.0).abs() < 0.01, "set-only generic name stays put");
    }

    #[test]
    fn rpf_points_can_be_limited_to_the_requested_native_groups() {
        let coords = |pts: Option<Vec<NativePoint>>| {
            pts.map(|points| points.into_iter().map(|p| (p.x, p.y)).collect::<Vec<_>>())
        };
        let bytes = br#"[
            {"key":"native_under_bridges","markers":[{"x":1.0,"y":2.0}]},
            {"key":"native_knife_flights","markers":[{"x":3.0,"y":4.0}]}
        ]"#;
        assert_eq!(
            coords(parse_rpf_points(bytes, &["native_under_bridges"])),
            Some(vec![(1.0, 2.0)])
        );
        assert_eq!(
            coords(parse_rpf_points(bytes, &[])),
            Some(vec![(1.0, 2.0), (3.0, 4.0)])
        );
        // Object-shaped roots (single group) and multi-group files work too.
        let single = br#"{"key":"native_style_magazines","markers":[{"x":5.0,"y":6.0}]}"#;
        assert_eq!(
            coords(parse_rpf_points(single, &["native_style_magazines"])),
            Some(vec![(5.0, 6.0)])
        );
        let keyed = br#"{"key":"native_cards_test","markers":[{"x":1.0,"y":2.0,"key":"card_test_key"}]}"#;
        assert_eq!(parse_rpf_points(keyed, &[]).unwrap()[0].key, "card_test_key");
        // Missing requested group or malformed structure fails loudly.
        assert_eq!(parse_rpf_points(bytes, &["native_under_bridges", "native_missing"]), None);
        assert_eq!(parse_rpf_points(bytes, &["native_missing"]), None);
        assert_eq!(parse_rpf_points(br#""not an object""#, &[]), None);
        assert_eq!(parse_rpf_points(br#"42"#, &[]), None);
        assert_eq!(parse_rpf_points(br#"[{"key":"a"}]"#, &[]), None);
        assert_eq!(parse_rpf_points(br#"[{"key":"a","markers":{}}]"#, &[]), None);
        assert_eq!(parse_rpf_points(b"not json", &[]), None);
    }

    #[test]
    fn mentions_cash_or_drugs_matches_whole_words_not_substrings() {
        assert!(!mentions_cash_or_drugs("Bud: Something Falls from the Sky", ""));
        assert!(!mentions_cash_or_drugs("", "Gas spills everywhere"));
        assert!(!mentions_cash_or_drugs("Cashew vendor", ""));
        assert!(mentions_cash_or_drugs("", "Safe with $1,000 in it."));
        assert!(mentions_cash_or_drugs("", "Crystal meth stash"));
        assert!(mentions_cash_or_drugs("Cash drop", ""));
        assert!(mentions_cash_or_drugs("", "Acid (drugs) inside."));
    }

    #[test]
    fn native_snap_sources_cover_offsets_measured_across_the_dataset() {
        let source = |kind: &str| {
            RPF_SNAP_SOURCES
                .iter()
                .find(|(k, _, _)| *k == kind)
                .unwrap_or_else(|| panic!("missing native snap source for {kind}"))
        };
        let safe = source("safe");
        assert!(safe.1.iter().any(|(file, groups)| {
            *file == "native-safes-vehicles.json" && groups.contains(&"native_keypad_safes")
        }));
        assert_eq!(safe.2, 25.0);
        for kind in ["stunt", "bridge", "knife", "kittylab", "underwater", "meteorite"] {
            assert!(source(kind).2 >= 100.0, "{kind} needs its measured wide snap radius");
        }
        for kind in ["hoop", "towatm", "payday", "basejump"] {
            let _ = source(kind);
        }
        assert!(!RPF_SNAP_SOURCES.iter().any(|(k, _, _)| *k == "gang-compound"));
    }

    #[test]
    fn snap_warnings_report_failed_files_and_zero_match_kinds() {
        assert_eq!(snap_warnings(&[], &[]), None);
        assert_eq!(
            snap_warnings(&["b.json", "a.json", "b.json"], &["gang-compound"]),
            Some(
                "native coordinates unavailable for a.json, b.json files, community positions shown; native snap matched 0 pins for gang-compound".into()
            )
        );
        assert_eq!(
            snap_warnings(&[], &["kind-a"]),
            Some("native snap matched 0 pins for kind-a".into())
        );
    }

    #[test]
    fn verified_override_moves_shortstraw_to_the_measured_game_position() {
        let (u, v) = game_to_uv(-2741.0, 4088.0);
        let mut data = MapData {
            categories: Vec::new(),
            markers: vec![Marker {
                key: "unique-weapon-027".into(),
                cat_idx: 0,
                name: "Final Chapter Shortstraw".into(),
                area: String::new(),
                desc: String::new(),
                screenshot: String::new(),
                rng_warning: false,
                pays_money: false,
                spawn_mode: SpawnMode::Any,
                game_x: -2741.0,
                game_y: 4088.0,
                u,
                v,
            }],
            warning: None,
            key_aliases: HashMap::new(),
            qa: Default::default(),
        };
        apply_verified_pin_overrides(&mut data);
        let m = &data.markers[0];
        assert_eq!((m.game_x, m.game_y), (-2780.0, 4051.0));
        assert_eq!((m.u, m.v), game_to_uv(-2780.0, 4051.0));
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

        let mut data = build_map_data(kinds, locs);
        clean_card_pins(&mut data);
        assert_eq!(
            (data.qa.cards_dropped, data.qa.cards_moved, data.qa.cards_merged),
            (1, 1, 1)
        );

        let cards = data.categories.iter().find(|c| c.key == "card").unwrap();
        let loots = data.categories.iter().find(|c| c.key == "loot").unwrap();
        // Only 1 Victor Maravilla survives under cards, and it kept the screenshot!
        assert_eq!(cards.marker_indices.len(), 1);
        let survivor = &data.markers[cards.marker_indices[0]];
        assert_eq!(survivor.screenshot, "screenshots/a.webp");
        // Loot boxes: original yellow-loot-box-001 + re-homed card-rng-solo (card-rng-dup dropped).
        assert_eq!(loots.marker_indices.len(), 2);
        // Dropped duplicate keys alias the surviving marker.
        assert_eq!(
            data.key_aliases.get("card-los-santos-corkers-033").map(String::as_str),
            Some(survivor.key.as_str())
        );
        assert_eq!(
            data.key_aliases.get("card-rng-dup").map(String::as_str),
            Some("yellow-loot-box-001")
        );
        // Re-homed marker keeps its key and needs no alias.
        assert!(!data.key_aliases.contains_key("card-rng-solo"));
    }

    #[test]
    fn clean_card_pins_keeps_rarity_variants_and_aliases_standard_merge() {
        let kinds = vec![RawKind {
            key: "card".into(),
            name: "Collectible cards".into(),
            colour: "#ffd166".into(),
            group: "Collectibles".into(),
        }];
        let card = |id: &str, name: &str, x: f64, y: f64, desc: &str| RawLocation {
            id: id.into(),
            kind: "card".into(),
            x,
            y,
            name: name.into(),
            item_type: "Collectible card".into(),
            description: desc.into(),
            area: String::new(),
            region: String::new(),
            screenshot: None,
        };
        let locs = vec![
            // Distinct rarity variants ~10 m apart must stay separate.
            card("card-kalvyn-underdog", "Kalvyn (Underdog)", 400.0, 400.0, "underdog"),
            card("card-kalvyn-purple", "Kalvyn (Purple)", 400.3, 400.0, "purple"),
            // Plain vs (Standard) ~10 m apart still merges; the richer plain entry survives.
            card("card-wokester", "Wokester", 500.0, 500.0, "longer description wins"),
            card("card-wokester-standard", "Wokester (Standard)", 500.3, 500.0, "short"),
        ];
        let mut data = build_map_data(kinds, locs);
        clean_card_pins(&mut data);
        assert_eq!(
            (data.qa.cards_dropped, data.qa.cards_moved, data.qa.cards_merged),
            (0, 0, 1)
        );
        let keys: HashSet<&str> = data
            .categories
            .iter()
            .flat_map(|c| c.marker_indices.iter().map(|&i| data.markers[i].key.as_str()))
            .collect();
        assert_eq!(
            keys,
            HashSet::from(["card-kalvyn-underdog", "card-kalvyn-purple", "card-wokester"])
        );
        assert_eq!(
            data.key_aliases.get("card-wokester-standard").map(String::as_str),
            Some("card-wokester")
        );
        assert!(!data.key_aliases.contains_key("card-kalvyn-underdog"));
        assert!(!data.key_aliases.contains_key("card-kalvyn-purple"));
    }

    #[test]
    fn is_rng_container_desc_keeps_fixed_cards_near_yellow_boxes() {
        assert!(is_rng_container_desc("In a yellow box near the Nine1Nine Georgia card."));
        assert!(is_rng_container_desc("Inside a yellow toolbox."));
        assert!(is_rng_container_desc("Kick the dolphin mailbox to get the card."));
        assert!(!is_rng_container_desc(
            "On top of the big three-sided sign. A yellow box on the sign holds a second (random) card."
        ));
        assert!(!is_rng_container_desc(
            "Inside the small transformer station on the ground, opposite the yellow box."
        ));
        assert!(!is_rng_container_desc(
            "Inside a shipping container, next to a yellow loot box."
        ));
    }

    #[test]
    fn unique_tmp_path_is_distinct_and_keeps_extension_and_load_preserves_unreadable() {
        let p = Path::new(r"C:\cache\robbery_locations.tsv");
        let t1 = unique_tmp_path(p);
        let t2 = unique_tmp_path(p);
        assert_ne!(t1, t2);
        assert!(t1.to_string_lossy().contains("robbery_locations.tsv."));
        assert!(t1.to_string_lossy().ends_with(".tmp"));

        // Passing an existing directory simulates a non-NotFound / non-InvalidData read error:
        // UserProgress::load must pause saving without renaming the path to .corrupt.
        let dir = std::env::temp_dir().join(format!("gtavimap_unreadable_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let (_, warn) = UserProgress::load(&dir);
        assert!(warn.is_some());
        assert!(dir.exists(), "unreadable path must not be renamed away");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn category_presets_upsert_overwrite_default_name_and_roundtrip() {
        let mut presets = Vec::new();
        assert_eq!(next_default_preset_name(&presets), "Preset 1");
        let set_a = HashSet::from(["card".into(), "watch".into()]);
        assert_eq!(upsert_category_preset(&mut presets, "  Cards  ", &set_a), Ok(false));
        assert_eq!(presets[0].name, "Cards");
        assert_eq!(presets[0].categories, vec!["card".to_string(), "watch".to_string()]);

        // Case-insensitive overwrite keeps single slot.
        let set_b = HashSet::from(["flamingo".into()]);
        assert_eq!(upsert_category_preset(&mut presets, "cards", &set_b), Ok(true));
        assert_eq!(presets.len(), 1);
        assert_eq!(presets[0].categories, vec!["flamingo".to_string()]);
        assert!(upsert_category_preset(&mut presets, "   ", &set_b).is_err());

        assert_eq!(upsert_category_preset(&mut presets, "Preset 1", &set_a), Ok(false));
        assert_eq!(next_default_preset_name(&presets), "Preset 2");

        // Old progress.json without category_presets still deserializes cleanly.
        let old: UserProgress =
            serde_json::from_str(r#"{"collected":[],"enabled_categories":null}"#).unwrap();
        assert!(old.category_presets.is_empty());

        // Round-trip preserves presets.
        let mut p = UserProgress::default();
        p.category_presets = presets.clone();
        let json = serde_json::to_string(&p).unwrap();
        let back: UserProgress = serde_json::from_str(&json).unwrap();
        assert_eq!(back.category_presets, presets);
    }

    #[test]
    fn progress_round_trips_every_field_and_defaults_are_off() {
        let d = UserProgress::default();
        assert!(d.found.collected().is_empty());
        assert!(d.enabled_categories.is_none());
        assert!(!d.hide_collected && !d.night_mode && !d.seen_follow_tip);
        assert!(!d.auto_open && !d.aim_with_player && !d.compass_rotate);
        assert_eq!((d.center_u, d.center_v, d.zoom), (None, None, None));
        assert_eq!((d.text_scale, d.waypoint), (1.0, None));
        assert!(!d.categories_migrated);
        assert!(d.fastest_game_gps);
        assert!(!d.hide_star);
        assert!(!d.wishlist_radar_prompted && !d.wishlist_radar_enabled);
        assert_eq!(d.wishlist_win_x, None);
        assert_eq!(d.wishlist_win_y, None);
        assert!(!d.wishlist_over_game);
        assert_eq!(d.wishlist_snooze_seq, 0);
        assert!(d.watch_exe.is_none());
        assert!(d.runner_dir.is_none());
        assert!(d.skipped_update.is_none());
        let default_json = serde_json::to_string(&d).unwrap();
        assert!(!default_json.contains("hide_star"));
        assert!(!default_json.contains("watch_exe"));
        assert!(!default_json.contains("runner_dir"));
        assert!(!default_json.contains("skipped_update"));
        assert!(!default_json.contains("wishlist_over_game"));
        assert_eq!(wishlist_model_for_hash(0xe2db_600c_92ac_9f01), Some("zorrusso"));
        assert_eq!(wishlist_model_for_hash(0x2e0b_7176_d197_8a5c), Some("dubsta"));
        assert_eq!(wishlist_model_for_hash(0), None);
        assert!(d.custom_pins.is_empty() && d.category_presets.is_empty());

        let dir = std::env::temp_dir().join(format!("gtavimap_progress_all_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("progress.json");
        let mut p = UserProgress::default();
        p.found.mark_found("card-1");
        p.found.mark_found("watch-2");
        p.enabled_categories = Some(HashSet::from(["card".into(), "watch".into()]));
        p.hide_collected = true;
        p.night_mode = true;
        p.center_u = Some(0.25);
        p.center_v = Some(0.75);
        p.zoom = Some(12.5);
        p.seen_follow_tip = true;
        p.custom_pins = vec![CustomPin { u: 0.1, v: 0.9, label: "Pin 1".into() }];
        p.auto_open = true;
        p.aim_with_player = true;
        p.compass_rotate = true;
        p.text_scale = 1.75;
        p.waypoint = Some((1234.5, -678.9));
        p.categories_migrated = true;
        p.wishlist_radar_prompted = true;
        p.wishlist_radar_enabled = true;
        p.wishlist_win_x = Some(-12);
        p.wishlist_win_y = Some(34);
        p.wishlist_over_game = true;
        p.wishlist_snooze_seq = 7;
        p.watch_exe = Some("custom-runner.exe".into());
        p.runner_dir = Some(r"D:\MyGames\Vodka".into());
        p.skipped_update = Some("0.6.13".into());
        p.category_presets = vec![CategoryPreset {
            name: "Night".into(),
            categories: vec!["card".into(), "watch".into()],
        }];
        p.save(&path).unwrap();
        let (q, warn) = UserProgress::load(&path);
        assert!(warn.is_none());
        assert_eq!(q.found.collected(), p.found.collected());
        assert_eq!(q.enabled_categories, p.enabled_categories);
        assert!(q.hide_collected && q.night_mode && q.seen_follow_tip);
        assert_eq!((q.center_u, q.center_v, q.zoom), (Some(0.25), Some(0.75), Some(12.5)));
        assert_eq!(q.custom_pins, p.custom_pins);
        assert!(q.auto_open && q.aim_with_player && q.compass_rotate);
        assert_eq!(q.text_scale, 1.75);
        assert_eq!(q.waypoint, p.waypoint);
        assert!(q.categories_migrated);
        assert!(q.wishlist_radar_prompted && q.wishlist_radar_enabled);
        assert_eq!(q.skipped_update.as_deref(), Some("0.6.13"));
        assert_eq!(q.runner_dir.as_deref(), Some(r"D:\MyGames\Vodka"));
        assert_eq!((q.wishlist_win_x, q.wishlist_win_y), (Some(-12), Some(34)));
        assert!(q.wishlist_over_game);
        assert_eq!(q.wishlist_snooze_seq, 7);
        assert_eq!(q.watch_exe.as_deref(), Some("custom-runner.exe"));
        assert_eq!(q.category_presets, p.category_presets);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn found_ledger_flattens_into_progress_json_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("gtavimap_progress_flat_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("progress.json");
        let mut p = UserProgress::default();
        p.found.mark_found("app");
        p.found.apply_save_snapshot(&HashSet::from(["saved".to_string()]));
        p.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(json.get("found").is_none());
        assert_eq!(json["collected"].as_array().unwrap().len(), 2);
        assert_eq!(json["save_synced"].as_array().unwrap().len(), 1);
        assert!(!text.contains("save_owned"));
        let (loaded, warn) = UserProgress::load(&path);
        assert!(warn.is_none());
        assert!(loaded.found.contains("app") && !loaded.found.is_save_owned("app"));
        assert!(loaded.found.contains("saved") && loaded.found.is_save_owned("saved"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn user_progress_runtime_conversions() {
        let mut p = UserProgress::default();
        assert!(p.aims_at_camera());
        p.aim_with_player = true;
        assert!(!p.aims_at_camera());
        p.aim_with_player = false;
        assert!(p.aims_at_camera());
        p.bump_open_count();
        assert_eq!(p.open_count, 1);
        p.bump_open_count();
        assert_eq!(p.open_count, 2);
        let enabled = HashSet::from(["card".to_string()]);
        let parked = HashSet::from(["old".to_string()]);
        p.store_enabled_categories(&enabled, &parked);
        assert_eq!(p.enabled_categories, Some(HashSet::from(["card".to_string(), "old".to_string()])));
        let (split, unset) = p.enabled_categories_split();
        assert!(!unset && split.len() == 2);
        assert!(UserProgress::default().enabled_categories_split().1);
        p.store_camera(0.25, 0.75, 12.5);
        let (mut u, mut v, mut z) = (0.0, 0.0, 0.0);
        p.load_camera(&mut u, &mut v, &mut z);
        assert_eq!((u, v, z), (0.25, 0.75, 12.5));
        assert_eq!(p.set_text_scale(9.0), TEXT_SCALE_MAX);
        assert_eq!(p.set_text_scale(0.0), 1.0);
        p.text_scale = 0.1;
        p.normalize_text_scale();
        assert_eq!(p.text_scale, TEXT_SCALE_MIN);
    }

    #[test]
    fn wishlist_table_matches_embedded_sync_mod() {
        let src = include_str!("../mod/gtavimap_sync.luau");
        let parsed: Vec<(String, String)> = src
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                let model = line.strip_prefix("{ model = \"")?.split('"').next()?;
                let name = line.split("name = \"").nth(1)?.split('"').next()?;
                Some((model.to_string(), name.to_string()))
            })
            .collect();
        let expected: Vec<(String, String)> = RANDY_WISHLIST_MODELS
            .iter()
            .map(|&(model, name, _)| (model.to_string(), name.to_string()))
            .collect();
        assert_eq!(parsed.len(), RANDY_WISHLIST_MODELS.len());
        assert_eq!(parsed, expected);
    }

    #[test]
    fn parse_hex_color_category_meta_and_slug_formatting() {
        assert_eq!(parse_hex_color("ff8000", 0), 0xFF8000);
        assert_eq!(parse_hex_color(" #00FF7f ", 0), 0x00FF7F);
        assert_eq!(parse_hex_color("12345", 0xABCDEF), 0xABCDEF);
        assert_eq!(parse_hex_color("#GGGGGG", 0xABCDEF), 0xABCDEF);
        assert_eq!(parse_hex_color("", 0x123456), 0x123456);

        let (cash, reward, note) = category_meta("flamingo", "Collectibles");
        assert!(cash && reward.contains("Cash") && note.is_empty());
        let (cash, _, note) = category_meta("watch", "Collectibles");
        assert!(!cash && note.contains("safes"));
        assert_eq!(category_meta("unknown", "Crime"), (true, "$ Cash / loot \u{2014} crime activity", ""));
        assert_eq!(
            category_meta("unknown", "Activities"),
            (false, "No cash \u{2014} activity / 100% progress", "")
        );
        assert_eq!(category_meta("unknown", "Places"), (false, "", ""));

        assert_eq!(slugify("Hello, World!"), "hello-world");
        assert_eq!(slugify("  Multiple---Spaces  "), "multiple-spaces");
        assert_eq!(slugify(""), "");
        assert_eq!(slugify("A & B 2"), "a-b-2");
    }

    #[test]
    fn split_subcategory_handles_weapons_vehicles_gangs_other_and_unknowns() {
        assert_eq!(
            split_subcategory("weapon", "Unique Weapon", "Any"),
            Some(("weapon-unique".into(), "Unique weapons".into()))
        );
        assert_eq!(
            split_subcategory("weapon", "Weapon pickup", "Legendary Pistol"),
            Some(("weapon-unique".into(), "Unique weapons".into()))
        );
        assert_eq!(
            split_subcategory("weapon", "Weapon pickup", "Regular Pistol"),
            Some(("weapon-pickup".into(), "Weapon pickups".into()))
        );
        assert_eq!(split_subcategory("weapon", "Other", "X"), None);
        assert_eq!(
            split_subcategory("vehicle", "Vehicle request", "Banshee (Randy's request)"),
            Some(("vehicle-request-randy".into(), "Randy's Wish List".into()))
        );
        assert_eq!(
            split_subcategory("vehicle", "Vehicle request", "Cheetah (Moses' request)"),
            Some(("vehicle-request-moses".into(), "Moses' Requests".into()))
        );
        assert_eq!(
            split_subcategory("vehicle", "Vehicle request", "Bobcat (Wyman's request)"),
            Some(("vehicle-request-wyman".into(), "Wyman's Requests".into()))
        );
        assert_eq!(
            split_subcategory("vehicle", "Vehicle request", "X"),
            Some(("vehicle-request".into(), "Vehicle requests".into()))
        );
        assert_eq!(
            split_subcategory("vehicle", "Vehicle spawn", "X"),
            Some(("vehicle-spawn".into(), "Vehicle spawns".into()))
        );
        assert_eq!(split_subcategory("vehicle", "", "X"), None);
        assert_eq!(
            split_subcategory("gang", "Gang compound", "X"),
            Some(("gang-compound".into(), "Gang compounds".into()))
        );
        assert_eq!(
            split_subcategory("other", "Wyman Car", "X"),
            Some(("other-wyman-car".into(), "Wyman Car".into()))
        );
        assert_eq!(split_subcategory("other", "   ", "X"), None);
        assert_eq!(split_subcategory("card", "Anything", "X"), None);
    }

    #[test]
    fn migrate_enabled_categories_expands_legacy_parents_once_and_filters_unknowns() {
        let cat = |key: &str| Category {
            key: key.into(),
            name: key.into(),
            group: "Other".into(),
            collectible: false,
            pays_money: false,
            reward: "",
            unlock_note: "",
            color_rgb: 0,
            marker_indices: vec![],
        };
        let cats = vec![
            cat("vehicle"),
            cat("vehicle-request-randy"),
            cat("vehicle-request-moses"),
            cat("vehicle-request-wyman"),
            cat("vehicle-spawn"),
            cat("weapon-unique"),
            cat("weapon-pickup"),
            cat("gang-compound"),
            cat("other-wyman-car"),
            cat("card"),
        ];
        let enabled: HashSet<String> = ["vehicle", "weapon", "gang", "other", "card", "bogus"]
            .into_iter()
            .map(String::from)
            .collect();
        let expanded = migrate_enabled_categories(&enabled, &cats, true);
        assert_eq!(
            expanded,
            [
                "vehicle", "vehicle-request-randy", "vehicle-request-moses",
                "vehicle-request-wyman", "vehicle-spawn", "weapon-unique",
                "weapon-pickup", "gang-compound", "other-wyman-car", "card",
            ]
                .into_iter()
                .map(String::from)
                .collect()
        );
        let filtered = migrate_enabled_categories(&enabled, &cats, false);
        assert_eq!(
            filtered,
            ["vehicle", "card"].into_iter().map(String::from).collect()
        );
        // Saved pre-split `vehicle-request` expands to all contact buckets even when run_legacy=false.
        let old_req = HashSet::from(["vehicle-request".to_string(), "card".to_string()]);
        assert_eq!(
            migrate_enabled_categories(&old_req, &cats, false),
            ["vehicle-request-randy", "vehicle-request-moses", "vehicle-request-wyman", "card"]
                .into_iter()
                .map(String::from)
                .collect()
        );
        assert!(migrate_enabled_categories(&HashSet::new(), &cats, true).is_empty());

        // Unknown keys are parked (not deleted) so a partial or renamed upstream
        // dataset does not erase the user's selection; legacy parents that were
        // actually expanded are not parked.
        let parked = parked_enabled_categories(&enabled, &cats);
        assert_eq!(
            parked,
            HashSet::from(["bogus".to_string()]),
            "weapon/gang/other expanded into valid kinds; only bogus is parked"
        );
        // A legacy parent with no matching kinds yet is parked instead of lost.
        let no_other: Vec<Category> = cats.iter().filter(|c| c.key != "other-wyman-car").cloned().collect();
        assert_eq!(
            parked_enabled_categories(&HashSet::from(["other".to_string()]), &no_other),
            HashSet::from(["other".to_string()])
        );
        let restored = HashSet::from(["card".to_string(), "bogus".to_string()]);
        let migrated = migrate_enabled_categories(&restored, &cats, false);
        assert_eq!(migrated, HashSet::from(["card".to_string()]), "bogus still hidden");
        assert_eq!(parked_enabled_categories(&restored, &cats), HashSet::from(["bogus".to_string()]));
    }

    #[test]
    fn presets_enforce_limit_dedupe_and_case_insensitive_default_names() {
        let mut presets = Vec::new();
        let cards = HashSet::from(["card".into()]);
        for i in 1..=MAX_CATEGORY_PRESETS {
            assert_eq!(
                upsert_category_preset(&mut presets, &format!("Preset {i}"), &cards),
                Ok(false)
            );
        }
        assert!(upsert_category_preset(&mut presets, "One More", &cards).is_err());
        // Existing names can still be overwritten at the limit.
        assert_eq!(upsert_category_preset(&mut presets, "PRESET 3", &cards), Ok(true));
        assert_eq!(presets.len(), MAX_CATEGORY_PRESETS);

        let mut custom = vec![
            CategoryPreset { name: "preset 1".into(), categories: vec![] },
            CategoryPreset { name: "Preset 3".into(), categories: vec![] },
        ];
        assert_eq!(next_default_preset_name(&custom), "Preset 2");
        custom.push(CategoryPreset { name: "PRESET 2".into(), categories: vec![] });
        assert_eq!(next_default_preset_name(&custom), "Preset 4");
    }

    #[test]
    fn write_cache_atomic_replaces_file_and_leaves_no_temp_files() {
        let dir = std::env::temp_dir().join(format!("gtavimap_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let nested = dir.join("a").join("b");
        let path = nested.join("data.json");
        write_cache_atomic(&path, b"first");
        assert_eq!(fs::read(&path).unwrap(), b"first");
        write_cache_atomic(&path, b"second-version");
        assert_eq!(fs::read(&path).unwrap(), b"second-version");
        let entries: Vec<_> = fs::read_dir(&nested).unwrap().flatten().collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].file_name().to_string_lossy(), "data.json");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_freshness_expires_after_ttl() {
        let dir = std::env::temp_dir().join(format!("gtavimap_cache_ttl_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("entry.json");
        assert!(!cache_is_fresh(&path));
        write_cache_atomic(&path, b"{}");
        assert!(cache_is_fresh(&path));
        let old = SystemTime::now() - CACHE_TTL - Duration::from_secs(60);
        fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(old).unwrap();
        assert!(!cache_is_fresh(&path));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetch_or_cache_reads_valid_cached_json_and_rpf_without_network() {
        let dir = std::env::temp_dir().join(format!("gtavimap_cache_read_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let json_path = dir.join("open_gta6").join("data").join("categories.json");
        write_cache_atomic(
            &json_path,
            br##"{"kinds":[{"key":"custom","name":"Custom","colour":"#112233","group":"Other"}]}"##,
        );
        let client = HttpClient::new().unwrap();
        let cats: RawCategories =
            fetch_or_cache_json(&client, &dir, "data/categories.json", false).unwrap();
        assert_eq!(cats.kinds.len(), 1);
        assert_eq!(cats.kinds[0].key, "custom");

        let rpf_path = dir.join("data").join("gtavi").join("native-test.json");
        write_cache_atomic(
            &rpf_path,
            br#"[{"key":"g1","markers":[{"x":1.0,"y":2.0},{"y":3.0},{"x":4.0}]}]"#,
        );
        let groups = fetch_or_cache_rpf(&client, &dir, "native-test.json", false).unwrap();
        assert_eq!(groups, vec![("g1".to_string(), vec![NativePoint { x: 1.0, y: 2.0, key: String::new() }])]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_map_data_reads_cache_end_to_end_without_snap_sources() {
        let dir = std::env::temp_dir().join(format!("gtavimap_load_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let data_dir = dir.join("open_gta6").join("data");
        write_cache_atomic(
            &data_dir.join("categories.json"),
            br##"{"kinds":[{"key":"customtest","name":"Custom Test","colour":"#112233","group":"Other"}]}"##,
        );
        write_cache_atomic(
            &data_dir.join("locations.json"),
            br#"[{"id":"custom-1","kind":"customtest","x":500.0,"y":500.0,"name":"Cache Pin","description":"hello"}]"#,
        );
        let client = Arc::new(HttpClient::new().unwrap());
        let map = load_map_data(client, &dir, false).unwrap();
        assert_eq!(map.categories.len(), 1);
        assert_eq!(map.categories[0].key, "customtest");
        assert_eq!(map.categories[0].color_rgb, 0x112233);
        assert_eq!(map.markers.len(), 1);
        assert_eq!(map.markers[0].key, "custom-1");
        assert_eq!(map.markers[0].name, "Cache Pin");
        assert_eq!(map.markers[0].desc, "hello");
        assert!(map.warning.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn card_probe_and_native_identity_helpers_cover_variants_and_edges() {
        let probe = parse_card_probe("Los Santos Corkers card: Victor Maravilla (Standard)").unwrap();
        assert_eq!(probe.team_prefix, Some("card_corkers_"));
        assert_eq!(probe.player_key, "victormaravilla");
        assert_eq!(probe.color_key.as_deref(), Some("standard"));
        let native = parse_native_card("card_corkers_victor_maravilla_standard").unwrap();
        assert_eq!((native.team_prefix, native.player_key.as_str(), native.color_key.as_str()),
            ("card_corkers_", "victormaravilla", "standard"));
        assert!(card_identity_matches(&probe, &native));
        let wrong_color = parse_native_card("card_corkers_victor_maravilla_gold").unwrap();
        assert!(!card_identity_matches(&probe, &wrong_color));
        let plain = parse_card_probe("Victor Maravilla").unwrap();
        assert!(plain.team_prefix.is_none() && plain.color_key.is_none());
        assert!(card_identity_matches(&plain, &native));
        // Team prefix and XX set delimiter both parse.
        assert_eq!(
            parse_card_probe("Legends of Ratface card: Wokester (Purple)").unwrap().color_key.as_deref(),
            Some("purple")
        );
        assert_eq!(
            parse_card_probe("The Los Santos Corkers card: Victor Maravilla").unwrap().team_prefix,
            Some("card_corkers_")
        );
        // Leading "The" in native player keys is stripped; two-word colours are combined.
        let leading = parse_native_card("card_ed_comics_the_fornicator_bright_orange").unwrap();
        assert_eq!(leading.color_key, "brightorange");
        assert_eq!(leading.player_key, "fornicator");
        // Malformed names are rejected.
        assert!(parse_card_probe("Plain thing").is_some());
        assert!(parse_card_probe("Some card seller").is_none());
        assert!(parse_card_probe("Los Santos Corkers card: ").is_none());
        assert!(parse_native_card("unknown_team_player_standard").is_none());
        assert!(parse_native_card("card_corkers_only").is_none());
        assert_eq!(split_player_color("Wokester (Purple)"), ("Wokester", Some("Purple")));
        assert_eq!(split_player_color("Wokester"), ("Wokester", None));
        assert_eq!(split_player_color("Wokester ()"), ("Wokester ()", None));
    }

    #[test]
    fn clean_card_pins_drops_rng_when_loot_category_is_absent_and_snap_skips_bad_points() {
        let kinds = vec![RawKind {
            key: "card".into(),
            name: "Collectible cards".into(),
            colour: "#ffd166".into(),
            group: "Collectibles".into(),
        }];
        let locs = vec![RawLocation {
            id: "card-rng-no-loot".into(),
            kind: "card".into(),
            x: 500.0,
            y: 500.0,
            name: "Backyard Wrestling card: Katie K".into(),
            item_type: "Collectible card".into(),
            description: "Inside a yellow box behind the house.".into(),
            area: "".into(),
            region: "".into(),
            screenshot: None,
        }];
        let mut data = build_map_data(kinds, locs);
        assert_eq!(data.markers.len(), 1);
        assert!(data.markers[0].rng_warning);
        clean_card_pins(&mut data);
        assert!(data.markers.is_empty());
        assert_eq!(data.qa.cards_dropped, 1);
        assert!(data.categories[0].marker_indices.is_empty());

        let m = Marker {
            key: "m".into(),
            cat_idx: 0,
            name: "M".into(),
            area: String::new(),
            desc: String::new(),
            screenshot: String::new(),
            rng_warning: false,
            pays_money: false,
            spawn_mode: SpawnMode::Any,
            game_x: 10.0,
            game_y: 20.0,
            u: 0.5,
            v: 0.5,
        };
        assert!(!apply_snap(&mut [m.clone()][..], 0, &NativePoint { x: f64::NAN, y: 0.0, key: String::new() }));
        // Normally unreachable because snap_category_1to1 filters finite distances.
        let mut markers = vec![m.clone(), m.clone()];
        let pts = vec![NativePoint { x: 10.0, y: 20.0, key: String::new() }];
        assert_eq!(snap_category_1to1(&mut markers, &[0, 1], &pts, 25.0), 1);
        assert!(!apply_snap(&mut [m][..], 0, &NativePoint { x: f64::NAN, y: 0.0, key: String::new() }));
    }

    #[test]
    fn detect_spawn_mode_tags_verified_solo_duo_and_character_pins() {
        assert_eq!(detect_spawn_mode("random-event-161", "event", "Couch Trap", ""), SpawnMode::SoloOnly);
        assert_eq!(detect_spawn_mode("side-mission-044", "other", "Manhunt (woman with a couch)", ""), SpawnMode::SoloOnly);
        assert_eq!(detect_spawn_mode("random-event-1057", "event", "Iguana Shooting Contest", ""), SpawnMode::SoloOnly);
        assert_eq!(detect_spawn_mode("random-event-547", "event", "Sahara Truck Crash", "Help the driver deliver the goods."), SpawnMode::SoloOnly);
        // Burning-car Sahara Truck Crash has no delivery and is unrestricted.
        assert_eq!(detect_spawn_mode("random-event-237", "event", "Sahara Truck Crash", "A Sahara work truck hits a car."), SpawnMode::Any);
        assert_eq!(detect_spawn_mode("random-event-102", "event", "Bridge Jumpers", ""), SpawnMode::DuoOnly);
        assert_eq!(detect_spawn_mode("random-event-985", "event", "Pill Dealers in a Van", ""), SpawnMode::DuoOnly);
        assert_eq!(detect_spawn_mode("random-event-1188", "event", "Celine's Workout", ""), SpawnMode::JasonSolo);
        assert_eq!(detect_spawn_mode("random-event-1009", "event", "Creepy Tourist at the Y Hotel", ""), SpawnMode::LuciaSolo);
        assert_eq!(detect_spawn_mode("easter-egg-005", "easteregg", "Easter Egg: Satan", ""), SpawnMode::SoloOnly);
        assert_eq!(detect_spawn_mode("vice-city-portal-014", "other", "Reactor 2", ""), SpawnMode::SoloOnly);
        assert_eq!(detect_spawn_mode("easter-egg-008", "easteregg", "Easter Egg: Sex Doll Warehouse", ""), SpawnMode::JasonOnly);
        assert_eq!(detect_spawn_mode("flamingo-001", "flamingo", "Cocaine Flamingo", ""), SpawnMode::Any);
    }
}
