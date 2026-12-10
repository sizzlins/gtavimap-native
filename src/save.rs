//! Read-only GTA VI `ASAV` save decryptor & `JSAV` collectible auto-sync.
//!
//! Container decryption & LZ4 block decoding adapted from Noamb15's
//! `gta6-ps5-to-victory` (`src/asav.rs` & `src/params.rs`, MIT License).
//! Crypto parameters are never embedded in this repo: they are fetched once
//! from the pinned commit of `alfizari/GTA-6-Save-decrypt`, SHA-256 verified,
//! and cached under `cache/save_tool.py`.

use crate::data::{Category, Marker};
use crate::http::HttpClient;
use aes::Aes256;
use ctr::cipher::{KeyIvInit, StreamCipher};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

const HDR_LEN: usize = 0x170;
const TAG_LEN: usize = 32;
const FLAG_ENCRYPTED: u32 = 0x80;
const FLAG_INTEGRITY: u32 = 0x100;
const BODY_MAGIC: &[u8] = b"{\"CodeSaveBlocks\":[";

const PARAM_HOST: &str = "raw.githubusercontent.com";
const PARAM_PATH: &str =
    "/alfizari/GTA-6-Save-decrypt/ea3b8f4b83cd50c49c253016258994c5e912d7a9/gta6_save_tool.py";
const PARAM_SHA256: &str = "c3d68ab1112b276d2bb91ceab80ad757e29e5216860b111b9e23ed3574605be4";

const BRIDGE_HOST: &str = "jeanropke.github.io";
const BRIDGE_FILES: &[(&str, &str)] = &[
    ("cards", "data/gtavi/native-collectible-cards.json"),
    ("flamingos", "data/gtavi/native-cocaine-flamingos.json"),
    ("doubloons", "data/gtavi/native-doubloons.json"),
    ("bookswaps", "data/gtavi/native-book-swaps.json"),
    ("scans", "data/gtavi/native-scanning-collections.json"),
    ("style_mags", "data/gtavi/native-style-magazines.json"),
];

/// CodeSaveBlock section containing UniqueCollectibles (0xbc515b02) and InfiniteCollectibles (0xa474d047).
const SEC_COLLECTIBLES: &str = "$0xe4fcc5fa";
const TBL_UNIQUE: &str = "$0xbc515b02";
const TBL_INFINITE: &str = "$0xa474d047";
const COL_KEYS: &str = "$0x2c99b768";
const COL_STATE_FLAGS: &str = "$0xcab27d5f";

#[derive(Clone)]
pub struct CryptoParams {
    pub key: [u8; 32],
    pub counter: [u8; 16],
}

#[derive(Debug, Default, Clone)]
pub struct DecodedSaveCollectibles {
    /// JOAAT hashes (unsigned u32) with non-zero stateFlags in UniqueCollectibles.
    pub unique_found: HashSet<u32>,
    /// JOAAT hashes (unsigned u32) with non-zero stateFlags in InfiniteCollectibles.
    pub infinite_found: HashSet<u32>,
    /// Completion percentage from ASAV header offset 0x158.
    #[allow(dead_code)]
    pub completion_pct: f32,
}

/// Maps Rockstar JOAAT collectible hashes to Open GTA 6 Map marker keys.
#[derive(Default)]
pub struct SaveBridge {
    hash_to_keys: HashMap<u32, Vec<String>>,
}

#[derive(Deserialize)]
struct BridgeCat {
    #[serde(default)]
    key: String,
    #[serde(default)]
    markers: Vec<BridgeMarker>,
}

#[derive(Deserialize)]
struct BridgeMarker {
    key: String,
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    #[serde(default)]
    screenshot: Option<Value>,
}

/// Standard GTA/RAGE case-insensitive Jenkins one-at-a-time hash.
pub fn joaat(s: &str) -> u32 {
    let mut h: u32 = 0;
    for b in s.bytes() {
        h = h.wrapping_add(b.to_ascii_lowercase() as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// Load (downloading & SHA-256-verifying once into `cache_dir`) the ASAV key/counter.
pub fn load_crypto_params(client: &HttpClient, cache_dir: &Path) -> Result<CryptoParams, String> {
    let cache_path = cache_dir.join("save_tool.py");
    let mut data = fs::read(&cache_path).ok();
    if let Some(ref d) = data {
        if sha256_hex(d) != PARAM_SHA256 {
            data = None;
        }
    }
    let bytes = match data {
        Some(d) => d,
        None => {
            let d = client.get_https(PARAM_HOST, PARAM_PATH)?;
            if sha256_hex(&d) != PARAM_SHA256 {
                return Err("save_tool.py SHA-256 mismatch".into());
            }
            if let Some(p) = cache_path.parent() {
                let _ = fs::create_dir_all(p);
            }
            let _ = fs::write(&cache_path, &d);
            d
        }
    };
    parse_params(&String::from_utf8_lossy(&bytes))
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn parse_params(text: &str) -> Result<CryptoParams, String> {
    let hex_bytes = |name: &str, n: usize| -> Result<Vec<u8>, String> {
        let needle = format!("{name} = bytes.fromhex(\"");
        let at = text.find(&needle).ok_or_else(|| format!("missing {name}"))?;
        let start = at + needle.len();
        let end = text[start..].find('"').ok_or_else(|| format!("unterminated {name}"))? + start;
        let h = &text[start..end];
        let v: Option<Vec<u8>> = (0..h.len())
            .step_by(2)
            .map(|i| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()))
            .collect();
        v.filter(|v| v.len() == n).ok_or_else(|| format!("bad length for {name}"))
    };
    Ok(CryptoParams {
        key: hex_bytes("SAVE_KEY", 32)?.try_into().unwrap(),
        counter: hex_bytes("INITIAL_COUNTER", 16)?.try_into().unwrap(),
    })
}

fn u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn f32_le(b: &[u8], off: usize) -> f32 {
    f32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn pkcs7_unpad(data: &[u8]) -> &[u8] {
    if data.is_empty() || data.len() % 16 != 0 {
        return data;
    }
    let n = *data.last().unwrap() as usize;
    if n == 0 || n > 16 || data[data.len() - n..].iter().any(|&b| b as usize != n) {
        return data;
    }
    &data[..data.len() - n]
}

fn lz4_decompress(s: &[u8]) -> Result<Vec<u8>, String> {
    let mut o: Vec<u8> = Vec::with_capacity(s.len().saturating_mul(4));
    let (mut i, n) = (0usize, s.len());
    while i < n {
        let t = s[i];
        i += 1;
        let mut l = (t >> 4) as usize;
        if l == 15 {
            loop {
                let b = *s.get(i).ok_or("lz4 literal len eof")?;
                i += 1;
                l += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        let end = i.saturating_add(l);
        if end > n {
            return Err("lz4 literal overrun".into());
        }
        o.extend_from_slice(&s[i..end]);
        i = end;
        if i >= n {
            break;
        }
        let off_lo = *s.get(i).ok_or("lz4 offset eof")? as usize;
        let off_hi = *s.get(i + 1).ok_or("lz4 offset eof")? as usize;
        let off = off_lo | (off_hi << 8);
        i += 2;
        if off == 0 || off > o.len() {
            return Err("lz4 invalid back-reference".into());
        }
        let mut m = (t & 0x0F) as usize + 4;
        if (t & 0x0F) == 15 {
            loop {
                let b = *s.get(i).ok_or("lz4 match len eof")?;
                i += 1;
                m += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        let start = o.len() - off;
        if off >= m {
            o.extend_from_within(start..start + m);
        } else {
            for k in 0..m {
                let b = o[start + k];
                o.push(b);
            }
        }
    }
    Ok(o)
}

/// Decrypt an ASAV story save file and extract every found collectible hash from section `e4fcc5fa`.
pub fn read_save_collectibles(
    params: &CryptoParams,
    raw: &[u8],
) -> Result<DecodedSaveCollectibles, String> {
    if raw.len() < HDR_LEN || &raw[..4] != b"ASAV" {
        return Err("not an ASAV file".into());
    }
    let hdr_size = u32_le(raw, 0x14) as usize;
    if hdr_size != HDR_LEN {
        return Err(format!("unexpected header size 0x{hdr_size:X}"));
    }
    let flags = u32_le(raw, 0x10);
    let stored = u32_le(raw, 0x168) as usize;
    let completion_pct = f32_le(raw, 0x158);
    let trailer = if flags & (FLAG_ENCRYPTED | FLAG_INTEGRITY) != 0 {
        TAG_LEN
    } else {
        0
    };
    let end = stored.min(raw.len());
    if end < HDR_LEN + trailer {
        return Err("ASAV payload truncated".into());
    }
    let ct = &raw[HDR_LEN..end - trailer];
    let comp = if flags & FLAG_ENCRYPTED != 0 {
        let mut plain = ct.to_vec();
        let mut cipher = ctr::Ctr128BE::<Aes256>::new_from_slices(&params.key, &params.counter)
            .map_err(|e| e.to_string())?;
        cipher.apply_keystream(&mut plain);
        pkcs7_unpad(&plain).to_vec()
    } else {
        ct.to_vec()
    };

    let jsav = lz4_decompress(&comp)?;
    let bs = jsav
        .windows(BODY_MAGIC.len())
        .position(|w| w == BODY_MAGIC)
        .ok_or("JSON body not found in JSAV")?;
    let mut body = &jsav[bs..];
    while let Some((&0, rest)) = body.split_last() {
        body = rest;
    }

    let doc: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let mut out = DecodedSaveCollectibles {
        completion_pct: if completion_pct.is_finite() { completion_pct } else { 0.0 },
        ..Default::default()
    };

    let Some(blocks) = doc.get("CodeSaveBlocks").and_then(Value::as_array) else {
        return Ok(out);
    };

    for blk in blocks {
        let Some(sec) = find_object_key_ci(blk, SEC_COLLECTIBLES) else {
            continue;
        };
        if let Some(tbl) = find_object_key_ci(sec, TBL_UNIQUE) {
            extract_found_hashes(tbl, &mut out.unique_found);
        }
        if let Some(tbl) = find_object_key_ci(sec, TBL_INFINITE) {
            extract_found_hashes(tbl, &mut out.infinite_found);
        }
        break;
    }

    Ok(out)
}

fn find_object_key_ci<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(obj) => {
            for (k, val) in obj {
                if k.eq_ignore_ascii_case(key) {
                    return Some(val);
                }
            }
            for val in obj.values() {
                if let Some(hit) = find_object_key_ci(val, key) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(hit) = find_object_key_ci(item, key) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

fn parse_hash_val(v: &Value) -> Option<u32> {
    if let Some(n) = v.as_i64() {
        return Some(n as u32);
    }
    if let Some(n) = v.as_u64() {
        return Some(n as u32);
    }
    if let Some(s) = v.as_str() {
        let hex = s.trim_start_matches("$0x").trim_start_matches("0x");
        if let Ok(h) = u32::from_str_radix(hex, 16) {
            return Some(h);
        }
    }
    None
}

fn as_jsav_array(v: &Value) -> Option<&Vec<Value>> {
    v.as_array().or_else(|| v.get("$data").and_then(Value::as_array))
}

fn extract_found_hashes(tbl: &Value, out: &mut HashSet<u32>) {
    let Some(keys) = find_object_key_ci(tbl, COL_KEYS).and_then(as_jsav_array) else { return };
    let Some(flags) = find_object_key_ci(tbl, COL_STATE_FLAGS).and_then(as_jsav_array) else { return };
    for (k, f) in keys.iter().zip(flags.iter()) {
        let flag = f.as_i64().unwrap_or(0);
        if flag != 0 {
            if let Some(h) = parse_hash_val(k) {
                if h != 0 {
                    out.insert(h);
                }
            }
        }
    }
}

fn fetch_bridge_json(client: &HttpClient, cache_dir: &Path, rel: &str) -> Option<Vec<u8>> {
    // Reuse existing cached JeanRopke JSON if present, otherwise fetch once into cache/data/bridge/.
    let legacy = cache_dir.join("data").join(rel.replace('/', "\\"));
    if let Ok(b) = fs::read(&legacy) {
        if !b.is_empty() {
            return Some(b);
        }
    }
    let local = cache_dir.join("bridge").join(rel.replace('/', "\\"));
    if let Ok(b) = fs::read(&local) {
        if !b.is_empty() {
            return Some(b);
        }
    }
    let url_path = format!("/GTAVIMap/{rel}");
    let bytes = client.get_https(BRIDGE_HOST, &url_path).ok()?;
    if let Some(p) = local.parent() {
        let _ = fs::create_dir_all(p);
    }
    let _ = fs::write(&local, &bytes);
    Some(bytes)
}

fn nearest_marker_key(
    markers: &[Marker],
    categories: &[Category],
    want_kind: &str,
    gx: f64,
    gy: f64,
    max_dist: f64,
) -> Option<String> {
    let mut best: Option<(f64, &str)> = None;
    for m in markers {
        if categories[m.cat_idx].key != want_kind {
            continue;
        }
        let d = (m.game_x - gx).hypot(m.game_y - gy);
        if d <= max_dist && best.map_or(true, |(bd, _)| d < bd) {
            best = Some((d, m.key.as_str()));
        }
    }
    best.map(|(_, k)| k.to_string())
}

impl SaveBridge {
    /// Build hash -> Open GTA 6 Map marker key mapping combining:
    /// 1. Direct JOAAT card name hashing on Open GTA 6 Map cards, and
    /// 2. Coordinate-verified hash bridge from native game-file spawns (cards, flamingos, book swaps).
    pub fn build(
        client: &HttpClient,
        cache_dir: &Path,
        markers: &[Marker],
        categories: &[Category],
    ) -> Self {
        let mut bridge = Self::default();
        let mut add = |h: u32, key: String| {
            let entry = bridge.hash_to_keys.entry(h).or_default();
            if !entry.contains(&key) {
                entry.push(key);
            }
        };

        // 1. Direct JOAAT card hashing on Open GTA 6 Map cards
        let team_prefixes: &[(&str, &str)] = &[
            ("america's next top hooker", "hooker"),
            ("americas next top hooker", "hooker"),
            ("backyard wrestling", "bywrestling"),
            ("vice city club de", "clubfutbol"),
            ("club de futbol", "clubfutbol"),
            ("los santos corkers", "corkers"),
            ("delights", "delights"),
            ("ed comics", "eduni"),
            ("vice city flamingos", "flamingos"),
            ("jack of hearts", "joh"),
            ("vice city manatees", "manatees"),
            ("nine1nine", "n1n"),
            ("vice city narcos", "narcos"),
            ("los santos panic", "panic"),
            ("liberty city penetrators", "penetrators"),
            ("los santos pounders", "pounders"),
            ("legends of ratface", "ratface"),
            ("liberty city swingers", "swingers"),
            ("liberty city wrath", "wrath"),
        ];
        for m in markers {
            if categories[m.cat_idx].key != "card" || m.rng_warning {
                continue;
            }
            let lower = m.name.to_lowercase();
            let Some(team) = team_prefixes
                .iter()
                .find(|(pat, _)| lower.contains(pat))
                .map(|(_, code)| *code)
            else {
                continue;
            };
            let after_colon = m.name.split(':').nth(1).unwrap_or(&m.name).trim();
            let (base_name, color_raw) = if let Some(p) = after_colon.rfind('(') {
                (after_colon[..p].trim(), after_colon[p + 1..].trim_end_matches(')').trim())
            } else {
                (after_colon, "")
            };
            let color_norm = normalize_card_color(color_raw);
            let alpha_full: String = base_name
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            let last_word: String = base_name
                .split_whitespace()
                .last()
                .unwrap_or("")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            let first_word: String = base_name
                .split_whitespace()
                .next()
                .unwrap_or("")
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            for subj in [&alpha_full, &last_word, &first_word] {
                if subj.is_empty() {
                    continue;
                }
                for col in ["", color_norm] {
                    add(joaat(&format!("collectiblecards{team}{subj}{col}")), m.key.clone());
                }
            }
        }

        // 2. Coordinate-verified native hash bridge (exact game-file coords -> nearest Open GTA 6 Map pin)
        for &(tag, rel) in BRIDGE_FILES {
            let Some(bytes) = fetch_bridge_json(client, cache_dir, rel) else {
                continue;
            };
            let Ok(cats) = serde_json::from_slice::<Vec<BridgeCat>>(&bytes) else {
                continue;
            };
            for c in cats {
                for bm in c.markers {
                    let (Some(gx), Some(gy)) = (bm.x, bm.y) else {
                        continue;
                    };
                    match tag {
                        "cards" => {
                            if let Some(mk) = nearest_marker_key(markers, categories, "card", gx, gy, 45.0) {
                                // 1) Exact JOAAT hash from `native_card_<8hex>.webp`
                                if let Some(h) = extract_prefixed_hex(bm.screenshot.as_ref(), "native_card_") {
                                    add(h, mk.clone());
                                }
                                // 2) Derived JOAAT hashes from `card_<team>_<player>_<color>` key
                                for h in card_key_candidate_hashes(&c.key, &bm.key) {
                                    add(h, mk.clone());
                                }
                            }
                        }
                        "flamingos" => {
                            if let Some(num) = bm
                                .key
                                .strip_prefix("flamingo_")
                                .and_then(|s| s.parse::<u32>().ok())
                            {
                                if let Some(mk) = nearest_marker_key(markers, categories, "flamingo", gx, gy, 45.0) {
                                    for suf in ["a", "b", ""] {
                                        add(joaat(&format!("pinkflamingoslocation{num:03}{suf}")), mk.clone());
                                    }
                                }
                            }
                        }
                        "doubloons" => {
                            if let Some(hex) = bm.key.strip_prefix("doubloon_") {
                                if hex.len() == 8 {
                                    if let Ok(h) = u32::from_str_radix(hex, 16) {
                                        if let Some(mk) = nearest_marker_key(markers, categories, "doubloon", gx, gy, 45.0) {
                                            add(h, mk);
                                        }
                                    }
                                }
                            }
                        }
                        "bookswaps" => {
                            if let Some(num) = bm
                                .key
                                .strip_prefix("book_swap_")
                                .and_then(|s| s.parse::<u32>().ok())
                            {
                                if let Some(mk) = nearest_marker_key(markers, categories, "bookswap", gx, gy, 45.0) {
                                    add(joaat(&format!("collectiblelibrarybook{num:03}")), mk);
                                }
                            }
                        }
                        "scans" => {
                            if let Some(h) = extract_prefixed_hex(bm.screenshot.as_ref(), "native_scan_") {
                                let want_kind = if c.key == "native_ahol_street_art" {
                                    "streetart"
                                } else {
                                    "waink"
                                };
                                if let Some(mk) = nearest_marker_key(markers, categories, want_kind, gx, gy, 45.0) {
                                    add(h, mk);
                                }
                            }
                        }
                        "style_mags" => {
                            if let Some(mk) = nearest_marker_key(markers, categories, "magazine", gx, gy, 45.0) {
                                if let Some(h) = extract_prefixed_hex(bm.screenshot.as_ref(), "native_scan_") {
                                    add(h, mk.clone());
                                }
                                if let Some(num) = bm
                                    .key
                                    .strip_prefix("style_magazine_jason_")
                                    .and_then(|s| s.parse::<u32>().ok())
                                {
                                    add(joaat(&format!("uniquelookhairstylemale{num:03}")), mk);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        bridge
    }

    pub fn match_hashes<'a>(&self, hashes: impl IntoIterator<Item = &'a u32>) -> HashSet<String> {
        let mut out = HashSet::new();
        for &h in hashes {
            if let Some(keys) = self.hash_to_keys.get(&h) {
                for k in keys {
                    out.insert(k.clone());
                }
            }
        }
        out
    }

    pub fn match_save(&self, save: &DecodedSaveCollectibles) -> HashSet<String> {
        self.match_hashes(save.unique_found.iter().chain(save.infinite_found.iter()))
    }
}

fn extract_prefixed_hex(shot: Option<&Value>, prefix: &str) -> Option<u32> {
    let shot_str = shot.and_then(|v| {
        v.as_str()
            .or_else(|| v.as_array().and_then(|a| a.iter().find_map(Value::as_str)))
    })?;
    let pos = shot_str.find(prefix)?;
    let hex = &shot_str[pos + prefix.len()..];
    if hex.len() >= 8 {
        u32::from_str_radix(&hex[..8], 16).ok()
    } else {
        None
    }
}

/// Derive candidate `collectiblecards<team><player><color>` JOAAT hashes from a native card key
/// like `card_jack_of_hearts_lexi_campbell_gold` (category `native_cards_jack_of_hearts`).
fn card_key_candidate_hashes(cat_key: &str, marker_key: &str) -> Vec<u32> {
    let team = match cat_key {
        "native_cards_jack_of_hearts" => "joh",
        "native_cards_nine1nine" => "n1n",
        other => other.strip_prefix("native_cards_").unwrap_or(other),
    };
    let rest = marker_key
        .strip_prefix("card_")
        .unwrap_or(marker_key)
        .to_ascii_lowercase();
    // Strip team prefix if present (e.g. `jack_of_hearts_`, `pounders_`, `ed_comics_`)
    let without_team = rest
        .strip_prefix(&format!("{team}_"))
        .or_else(|| {
            cat_key
                .strip_prefix("native_cards_")
                .and_then(|t| rest.strip_prefix(&format!("{t}_")))
        })
        .or_else(|| rest.strip_prefix("ed_comics_"))
        .or_else(|| rest.strip_prefix("top_hooker_"))
        .or_else(|| rest.strip_prefix("americas_hero_"))
        .unwrap_or(&rest);

    let (body, col) = if let Some(b) = without_team.strip_suffix("_deep_red") {
        (b, "deepred")
    } else if let Some((b, last)) = without_team.rsplit_once('_') {
        let c = normalize_card_color(last);
        if !c.is_empty() || last == "standard" {
            (b, c)
        } else {
            (without_team, "")
        }
    } else {
        (without_team, "")
    };

    let joined: String = body.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let last = body.rsplit('_').next().unwrap_or("");
    let first = body.split('_').next().unwrap_or("");
    let mut out = Vec::new();
    for subj in [joined.as_str(), last, first] {
        if subj.is_empty() {
            continue;
        }
        out.push(joaat(&format!("collectiblecards{team}{subj}{col}")));
    }
    out
}

fn normalize_card_color(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "standard" | "" => "",
        "bronze" => "bronze",
        "silver" => "silver",
        "gold" => "gold",
        "blue" => "blue",
        "pink" => "pink",
        "purple" => "purple",
        "red" => "red",
        "deep red" | "maroon" => "deepred",
        "green" => "green",
        "white" => "white",
        "black" => "black",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joaat_matches_known_gta6_collectible_hashes() {
        assert_eq!(joaat("collectiblecardsnarcosheffersilver"), 0x45c6_14ed);
        assert_eq!(joaat("collectiblecardsn1ngeorgiapurple"), 0x8a0d_4170);
        assert_eq!(joaat("collectiblecardsratfacewokesterblue"), 0x5c5f_f1a6);
        assert_eq!(joaat("collectiblecardspoundersmeasedeepred"), 0x305e_a4a2);
        assert_eq!(joaat("pinkflamingoslocation101a"), 0x3276_d786);
        assert_eq!(joaat("collectiblelibrarybook002"), 0x9cf8_524f);
    }

    #[test]
    #[ignore]
    fn probe_real_local_autosave() {
        let client = std::sync::Arc::new(HttpClient::new().expect("http"));
        let cache = Path::new(r"C:\Users\LOQ\Downloads\gta map\cache");
        let params = load_crypto_params(&client, cache).expect("params");
        let save_root = Path::new(r"D:\Games\Larp\data\7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a");
        let mut newest: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
        for slot in fs::read_dir(save_root).unwrap().flatten() {
            if !slot.file_name().to_string_lossy().starts_with("SARC0015") { continue; }
            for ver in fs::read_dir(slot.path()).unwrap().flatten() {
                let p = ver.path().join("0");
                if let Ok(m) = fs::metadata(&p).and_then(|m| m.modified()) {
                    if newest.as_ref().map_or(true, |(t, _)| m > *t) {
                        newest = Some((m, p));
                    }
                }
            }
        }
        let path = newest.expect("no SARC0015").1;
        let raw = fs::read(&path).unwrap();
        let dec = read_save_collectibles(&params, &raw).expect("decrypt");
        let map_data = crate::data::load_map_data(
            std::sync::Arc::clone(&client),
            &cache.join("data"),
            false,
        ).unwrap();
        let bridge = SaveBridge::build(&client, cache, &map_data.markers, &map_data.categories);
        let matched = bridge.match_save(&dec);
        println!(
            "Save {}: completion={:.2}% unique={} infinite={} => matched {} Open GTA 6 Map pins:",
            path.display(),
            dec.completion_pct,
            dec.unique_found.len(),
            dec.infinite_found.len(),
            matched.len()
        );
        for k in &matched {
            if let Some(m) = map_data.markers.iter().find(|m| m.key == *k) {
                println!("  -> {} [{}] {} ({:.0}, {:.0})", m.key, map_data.categories[m.cat_idx].key, m.name, m.game_x, m.game_y);
            }
        }
    }
}
