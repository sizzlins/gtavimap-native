//! Read-only GTA VI `ASAV` save decryptor & `JSAV` collectible auto-sync.
//!
//! Container decryption & LZ4 block decoding adapted from Noamb15's
//! `gta6-ps5-to-victory` (`src/asav.rs` & `src/params.rs`, MIT License).
//! Crypto parameters are never embedded in this repo: they are fetched once
//! from the pinned commit of `alfizari/GTA-6-Save-decrypt`, SHA-256 verified,
//! and cached under `cache/save_tool.py`.

use crate::data::{cache_is_fresh, write_cache_atomic, Category, Marker};
use crate::http::HttpClient;
use aes::Aes256;
use ctr::cipher::{KeyIvInit, StreamCipher};
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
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
    ("mags", "data/gtavi/native-magazine-collections.json"),
    ("murals", "data/gtavi/native-1010-murals.json"),
];

const CARD_MAP_HOST: &str = "raw.githubusercontent.com";
const CARD_MAP_PATH: &str = "/Matotoru/LootGoblinTracker/main/vendor/gta6-weapons-data/card_map.json";
const CARD_MAP_REL: &str = "lootgoblin/card_map.json";
const WEAPONS_PATH: &str = "/Matotoru/LootGoblinTracker/main/vendor/gta6-weapons-data/unique_weapons.json";
const WEAPONS_REL: &str = "lootgoblin/unique_weapons.json";
const COLLECTION_DETAILS_PATH: &str = "/Matotoru/LootGoblinTracker/main/server/collection_details.json";
const COLLECTION_DETAILS_REL: &str = "lootgoblin/collection_details.json";
const STANDOUT_DETAILS_PATH: &str = "/Matotoru/LootGoblinTracker/main/server/standout_details.json";
const STANDOUT_DETAILS_REL: &str = "lootgoblin/standout_details.json";
const STANDOUT_KEYS_PATH: &str = "/Matotoru/LootGoblinTracker/main/server/standout_keys.json";
const STANDOUT_KEYS_REL: &str = "lootgoblin/standout_keys.json";

// Save keys and stat ids named by NotHGM/gta6-hash-database (MIT).
const SEC_STATS: &str = "$0x0635cbd9";
const STATS_BASES: &str = "$0x50983a95"; // UniqueBaseIds
const STATS_ITEMS: &str = "$0x592f1d24"; // UniqueItemIds
const STATS_SCOPES: &str = "$0xe93457ea"; // UniqueScopes
const STATS_COL_BASE: &str = "$0x92f37a48"; // baseIds
const STATS_COL_ITEM: &str = "$0x4d20ff5b"; // itemIds
const STATS_COL_SCOPE: &str = "$0x46be9d78"; // scopes
const STATS_COL_VALUE: &str = "$0x450ce2f0"; // DataValues
const STAT_ROBBED: u32 = 0x3CC7_FBB1;
const STAT_COMPLETION_STATE: u32 = 0x9164_BFEF;
const STAT_HIGHEST_MEDAL: u32 = 0x88B7_A27F;
const STAT_FENCED: u32 = 0x3A94_37FC;
const ITEM_VEHICLE: u32 = 0xDD24_5B9C;
const SCOPE_STORY: u32 = 0x5B5E_EFFE; // story000
const SCOPE_RANDY: u32 = 0xC71D_BE0E; // randy
const SCOPE_CLONIN: u32 = 0xDCF9_647D; // Clonin' Keys, Makin' Gs (unlocks Randy's Wish List)
const SCOPE_WISHLIST: u32 = 0x17A0_E182; // ao_show_l_exp (Randy's Wish List)
const SCOPE_DELIVERY_DAY: u32 = 0x6980_4B7D; // com_show_trailer (Delivery Day)
const SEC_SCRIPT_FENCE: &str = "$0xdd2f5bec";
const FENCE_SOLD_VEHICLES: &str = "$0x46223446";
const FENCE_VEHICLE_MODEL: &str = "$0xd2a6db1e";

const HASH_DB_HOST: &str = "raw.githubusercontent.com";
const HASH_DB_ROBBERIES: (&str, &str) = ("hashdb/robbery_locations.tsv", "/NotHGM/gta6-hash-database/main/data/save/robbery_locations.tsv");
const HASH_DB_GANGS: (&str, &str) = ("hashdb/gang_operations.tsv", "/NotHGM/gta6-hash-database/main/data/save/gang_operations.tsv");
/// jeanropke files whose marker/checklist keys end in the `completionstate` stat id.
const STUNT_FILES: &[&str] = &["data/gtavi/native-stunt-jumps.json", "data/gtavi/native-aerial-stunts.json"];

/// CodeSaveBlock section containing UniqueCollectibles (0xbc515b02) and InfiniteCollectibles (0xa474d047).
const SEC_COLLECTIBLES: &str = "$0xe4fcc5fa";
/// Discovery FlagState section (`StateFlags & 0x80`): robbery / gang locations seen.
const SEC_DISCOVERY: &str = "940e954d";
/// Enterprises section (`Status & 0x800`): gang operations cleared.
const SEC_ENTERPRISES: &str = "dee848ca";
/// DiscoverableMemoryData section (type 3 = vehicles, `Flags & 1`): vehicles discovered.
const SEC_DISCOVERABLE: &str = "dbf71c51";
const TBL_UNIQUE: &str = "$0xbc515b02";
const TBL_INFINITE: &str = "$0xa474d047";
const COL_KEYS: &str = "$0x2c99b768";
const COL_STATE_FLAGS: &str = "$0xcab27d5f";

#[derive(Clone)]
pub struct CryptoParams {
    pub key: [u8; 32],
    pub counter: [u8; 16],
    /// SHA-256 state after the fixed 64-byte inner/outer prefix blocks for the integrity trailer.
    pub inner_state: [u32; 8],
    pub outer_state: [u32; 8],
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WishlistSaveState {
    pub unlocked: bool,
    pub completed: bool,
    pub delivered_models: HashSet<String>,
}

#[derive(Debug, Default, Clone)]
pub struct DecodedSaveCollectibles {
    /// JOAAT hashes (unsigned u32) with non-zero stateFlags in UniqueCollectibles.
    pub unique_found: HashSet<u32>,
    /// JOAAT hashes (unsigned u32) with non-zero stateFlags in InfiniteCollectibles.
    pub infinite_found: HashSet<u32>,
    /// Robbery location ids with a non-zero `robbed.<loc>/story000` stat.
    pub robbed: HashSet<u32>,
    /// Stunt jump / knife flight / under-bridge ids with a non-zero `completionstate.<id>/story000` stat.
    pub stunts_done: HashSet<u32>,
    /// Completion percentage from ASAV header offset 0x158.
    pub completion_pct: f32,
    /// Discovery location hashes (FlagState `Name`, `StateFlags & 0x80`): robbery / gang locations seen.
    pub discovery_found: HashSet<u32>,
    /// Cleared gang-operation hashes (Enterprises `Id`, `Status & 0x800`).
    pub gang_cleared: HashSet<u32>,
    /// Discovered vehicle hashes (DiscoverableType 3, `Flags & 1`).
    pub discovered_vehicles: HashSet<u32>,
    /// Randy's Wish List progress decoded from mission stats and ScriptFence sold vehicles.
    pub wishlist: WishlistSaveState,
}

/// Counts surfaced in the UI even where a hash has no 1:1 map pin.
#[derive(Debug, Default, Clone, Copy)]
pub struct SaveSummary {
    pub completion_pct: f32,
    pub discovery_count: usize,
    pub gang_cleared_count: usize,
    pub discovered_vehicles_count: usize,
    pub matched_pins: usize,
}

impl DecodedSaveCollectibles {
    pub fn summary(&self, matched_pins: usize) -> SaveSummary {
        SaveSummary {
            completion_pct: self.completion_pct,
            discovery_count: self.discovery_found.len(),
            gang_cleared_count: self.gang_cleared.len(),
            discovered_vehicles_count: self.discovered_vehicles.len(),
            matched_pins,
        }
    }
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
    #[serde(default)]
    checklist: Option<Value>,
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
            write_cache_atomic(&cache_path, &d);
            d
        }
    };
    parse_params(&String::from_utf8_lossy(&bytes))
}

fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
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
    let hex_state = |name: &str| -> Result<[u32; 8], String> {
        let needle = format!("{name} = (");
        let at = text.find(&needle).ok_or_else(|| format!("missing {name}"))?;
        let start = at + needle.len();
        let len = text[start..].find(')').ok_or_else(|| format!("unterminated {name}"))?;
        let vals: Vec<u32> = text[start..start + len]
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                let h = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).ok_or(())?;
                u32::from_str_radix(h, 16).map_err(|_| ())
            })
            .collect::<Result<Vec<u32>, ()>>()
            .map_err(|_| format!("bad value in {name}"))?;
        vals.try_into().map_err(|_| format!("bad length for {name}"))
    };
    Ok(CryptoParams {
        key: hex_bytes("SAVE_KEY", 32)?.try_into().unwrap(),
        counter: hex_bytes("INITIAL_COUNTER", 16)?.try_into().unwrap(),
        inner_state: hex_state("INNER_STATE")?,
        outer_state: hex_state("OUTER_STATE")?,
    })
}

fn u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn f32_le(b: &[u8], off: usize) -> f32 {
    f32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn pkcs7_unpad(data: &[u8]) -> Option<&[u8]> {
    if data.is_empty() || data.len() % 16 != 0 {
        return None;
    }
    let n = *data.last().unwrap() as usize;
    if n == 0 || n > 16 || data[data.len() - n..].iter().any(|&b| b as usize != n) {
        return None;
    }
    Some(&data[..data.len() - n])
}

/// Jenkins one-at-a-time over signed bytes with a seed, as used by the ASAV header checksum.
fn joaat_signed(data: &[u8], seed: u32) -> u32 {
    let mut h = seed;
    for &b in data {
        let c = (b as i8) as i32 as u32;
        h = h.wrapping_add(c);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

fn header_checksum(raw: &[u8]) -> u32 {
    let mut hdr = [0u8; HDR_LEN];
    hdr.copy_from_slice(&raw[..HDR_LEN]);
    hdr[0x160..0x164].fill(0);
    joaat_signed(&hdr, 0x4BF6_72ED)
}

/// Raw SHA-256 block compression via sha2's `compress` feature (enabled in Cargo.toml).
fn sha256_compress(state: &mut [u32; 8], block: &[u8]) {
    let block = sha2::digest::generic_array::GenericArray::clone_from_slice(block);
    sha2::compress256(state, &[block]);
}

/// SHA-256 continued from a state that has already absorbed one 64-byte block.
fn sha256_resume(initial_state: [u32; 8], message: &[u8]) -> [u8; 32] {
    let mut state = initial_state;
    let total = 64u64.wrapping_add(message.len() as u64);
    let mut chunks = message.chunks_exact(64);
    for chunk in &mut chunks {
        sha256_compress(&mut state, chunk);
    }
    let rem = chunks.remainder();
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let tail_len = if rem.len() + 1 + 8 <= 64 { 64 } else { 128 };
    tail[tail_len - 8..tail_len].copy_from_slice(&total.wrapping_mul(8).to_be_bytes());
    for chunk in tail[..tail_len].chunks_exact(64) {
        sha256_compress(&mut state, chunk);
    }
    let mut out = [0u8; 32];
    for (i, w) in state.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&w.to_be_bytes());
    }
    out
}

/// Two-pass integrity trailer over `covered` (serialized header + padded ciphertext).
fn save_tag(params: &CryptoParams, covered: &[u8]) -> [u8; 32] {
    let inner = sha256_resume(params.inner_state, covered);
    sha256_resume(params.outer_state, &inner)
}

const MAX_LZ4_OUTPUT: usize = 256 * 1024 * 1024;
const MAX_LZ4_INITIAL_CAP: usize = 16 * 1024 * 1024;

fn lz4_decompress(s: &[u8]) -> Result<Vec<u8>, String> {
    let mut o: Vec<u8> = Vec::with_capacity(s.len().saturating_mul(4).min(MAX_LZ4_INITIAL_CAP));
    let (mut i, n) = (0usize, s.len());
    while i < n {
        let t = s[i];
        i += 1;
        let mut l = (t >> 4) as usize;
        if l == 15 {
            loop {
                let b = *s.get(i).ok_or("lz4 literal len eof")?;
                i += 1;
                l = l.saturating_add(b as usize);
                if l > MAX_LZ4_OUTPUT - o.len() {
                    return Err("lz4 output too large".into());
                }
                if b != 255 {
                    break;
                }
            }
        }
        let end = i.saturating_add(l);
        if end > n {
            return Err("lz4 literal overrun".into());
        }
        if l > MAX_LZ4_OUTPUT - o.len() {
            return Err("lz4 output too large".into());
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
                m = m.saturating_add(b as usize);
                if m > MAX_LZ4_OUTPUT - o.len() {
                    return Err("lz4 output too large".into());
                }
                if b != 255 {
                    break;
                }
            }
        }
        let start = o.len() - off;
        if m > MAX_LZ4_OUTPUT - o.len() {
            return Err("lz4 output too large".into());
        }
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

#[cfg(test)]
mod lz4_tests {
    use super::lz4_decompress;

    #[test]
    fn lz4_literals_only_block() {
        // Token 0x40: literal length 4, input ends after the literals.
        assert_eq!(lz4_decompress(&[0x40, b't', b'e', b's', b't']).unwrap(), b"test");
    }

    #[test]
    fn lz4_rejects_bad_offset() {
        // 1 literal 'A', then offset 5 with only 1 byte of output so far.
        assert!(lz4_decompress(&[0x1F, b'A', 5, 0]).is_err());
    }

    #[test]
    fn lz4_overlapping_match_repeats_literal() {
        // 1 literal 'A', offset 1, match length 4 -> overlapping copy repeats 'A'.
        assert_eq!(lz4_decompress(&[0x10, b'A', 0x01, 0x00]).unwrap(), b"AAAAA");
    }

    #[test]
    fn lz4_rejects_truncated_offset() {
        // Token + literal 'A' + only one offset byte.
        assert!(lz4_decompress(&[0x10, b'A', 0x01]).is_err());
    }

    #[test]
    fn lz4_rejects_output_over_cap() {
        // 1 literal 'A', offset 1, match length extended past the output cap.
        let mut input = vec![0x1F, b'A', 1, 0];
        input.extend(std::iter::repeat(255u8).take(1_100_000));
        input.push(0);
        let err = lz4_decompress(&input).unwrap_err();
        assert!(err.contains("too large"), "{err}");
    }
}

/// Decrypt an ASAV story save file and extract every found collectible hash from section `e4fcc5fa`.
pub fn read_save_collectibles(
    params: &CryptoParams,
    raw: &[u8],
) -> Result<DecodedSaveCollectibles, String> {
    let (mut out, completion_pct) = decode_jsav_into(params, raw, |body| {
        let mut out = DecodedSaveCollectibles::default();
        let mut de = serde_json::Deserializer::from_slice(body);
        SaveRootSeed { out: &mut out }
            .deserialize(&mut de)
            .map_err(|e| e.to_string())?;
        de.end().map_err(|e| e.to_string())?;
        Ok(out)
    })?;
    out.completion_pct = completion_pct;
    if out.wishlist.delivered_models.len() >= crate::data::RANDY_WISHLIST_MODELS.len() {
        out.wishlist.completed = true;
    }
    Ok(out)
}

fn decode_jsav_into<T>(
    params: &CryptoParams,
    raw: &[u8],
    parse: impl FnOnce(&[u8]) -> Result<T, String>,
) -> Result<(T, f32), String> {
    if raw.len() < HDR_LEN || &raw[..4] != b"ASAV" {
        return Err("not an ASAV file".into());
    }
    let hdr_size = u32_le(raw, 0x14) as usize;
    if hdr_size != HDR_LEN {
        return Err(format!("unexpected header size 0x{hdr_size:X}"));
    }
    if header_checksum(raw) != u32_le(raw, 0x160) {
        return Err("ASAV header checksum mismatch".into());
    }
    let flags = u32_le(raw, 0x10);
    let stored = u32_le(raw, 0x168) as usize;
    let completion_pct = f32_le(raw, 0x158);
    let trailer = if flags & (FLAG_ENCRYPTED | FLAG_INTEGRITY) != 0 {
        TAG_LEN
    } else {
        0
    };
    let end = stored;
    if end > raw.len() || end < HDR_LEN + trailer {
        return Err("ASAV stored length out of range".into());
    }
    if flags & FLAG_INTEGRITY != 0 {
        let tag_from = end - TAG_LEN;
        if save_tag(params, &raw[..tag_from])[..] != raw[tag_from..end] {
            return Err("ASAV integrity trailer mismatch".into());
        }
    }
    let ct = &raw[HDR_LEN..end - trailer];
    let jsav = if flags & FLAG_ENCRYPTED != 0 {
        if ct.is_empty() || ct.len() % 16 != 0 {
            return Err("encrypted payload length is not a positive multiple of 16".into());
        }
        let mut decrypted = ct.to_vec();
        let mut cipher = ctr::Ctr128BE::<Aes256>::new_from_slices(&params.key, &params.counter)
            .map_err(|e| e.to_string())?;
        cipher.apply_keystream(&mut decrypted);
        let unpadded_len = pkcs7_unpad(&decrypted).ok_or("invalid PKCS#7 padding")?.len();
        decrypted.truncate(unpadded_len);
        let jsav = lz4_decompress(&decrypted)?;
        drop(decrypted);
        jsav
    } else {
        lz4_decompress(ct)?
    };
    let bs = jsav
        .windows(BODY_MAGIC.len())
        .position(|w| w == BODY_MAGIC)
        .ok_or("JSON body not found in JSAV")?;
    let mut body = &jsav[bs..];
    while let Some((&0, rest)) = body.split_last() {
        body = rest;
    }

    let value = parse(body)?;
    let completion_pct = if completion_pct.is_finite() { completion_pct } else { 0.0 };
    Ok((value, completion_pct))
}

/// Extract collectibles plus discovery / gang-operation / discovered-vehicle
/// sections from a decoded JSAV document. Pure function over JSON so it is
/// unit-testable without a real save file.
// --- Low-memory streaming save parser ---
// A real JSAV save is ~2 MB of JSON and builds ~250k serde_json::Value nodes (~30 MB)
// if parsed wholesale. Walk it once, keeping only the needed sections: the huge
// stats table is decoded directly into compact columns, small sections stay as Value.

fn key_eq(key: &str, want: &str) -> bool {
    norm_key(key).eq_ignore_ascii_case(norm_key(want))
}

struct SaveRootSeed<'a> {
    out: &'a mut DecodedSaveCollectibles,
}

impl<'de, 'a> DeserializeSeed<'de> for SaveRootSeed<'a> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(RootVisitor { out: self.out })
    }
}

struct RootVisitor<'a> {
    out: &'a mut DecodedSaveCollectibles,
}

impl<'de, 'a> Visitor<'de> for RootVisitor<'a> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a save JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let out = self.out;
        while let Some(key) = map.next_key::<String>()? {
            if key_eq(&key, "CodeSaveBlocks") || key_eq(&key, "ScriptSaveBlocks") {
                map.next_value_seed(BlocksSeed { out: &mut *out })?;
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> { Ok(()) }
    fn visit_none<E>(self) -> Result<(), E> { Ok(()) }
}

struct BlocksSeed<'a> {
    out: &'a mut DecodedSaveCollectibles,
}

impl<'de, 'a> DeserializeSeed<'de> for BlocksSeed<'a> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(BlocksVisitor { out: self.out })
    }
}

struct BlocksVisitor<'a> {
    out: &'a mut DecodedSaveCollectibles,
}

impl<'de, 'a> Visitor<'de> for BlocksVisitor<'a> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a save block list")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let out = self.out;
        while seq.next_element_seed(WrapperSeed { out: &mut *out })?.is_some() {}
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> { Ok(()) }
    fn visit_none<E>(self) -> Result<(), E> { Ok(()) }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> { Ok(()) }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> { Ok(()) }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> { Ok(()) }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> { Ok(()) }
    fn visit_str<E>(self, _: &str) -> Result<(), E> { Ok(()) }
}

struct WrapperSeed<'a> {
    out: &'a mut DecodedSaveCollectibles,
}

impl<'de, 'a> DeserializeSeed<'de> for WrapperSeed<'a> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(WrapperVisitor { out: self.out })
    }
}

struct WrapperVisitor<'a> {
    out: &'a mut DecodedSaveCollectibles,
}

impl<'de, 'a> Visitor<'de> for WrapperVisitor<'a> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a save section wrapper")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let out = self.out;
        let mut block_name: Option<String> = None;
        let mut block_data: Option<Value> = None;
        while let Some(key) = map.next_key::<String>()? {
            if key_eq(&key, SEC_STATS) {
                map.next_value_seed(StatsSeed { out: &mut *out })?;
            } else if key_eq(&key, SEC_COLLECTIBLES) {
                let sec: Value = map.next_value()?;
                extract_collectibles_section(&sec, out);
            } else if key_eq(&key, SEC_DISCOVERY) {
                let payload: Value = map.next_value()?;
                extract_discovery_payload(&payload, &mut out.discovery_found);
            } else if key_eq(&key, SEC_ENTERPRISES) {
                let payload: Value = map.next_value()?;
                extract_gang_cleared_payload(&payload, &mut out.gang_cleared);
            } else if key_eq(&key, SEC_DISCOVERABLE) {
                let payload: Value = map.next_value()?;
                extract_discovered_vehicles_payload(&payload, &mut out.discovered_vehicles);
            } else if key_eq(&key, SEC_SCRIPT_FENCE) {
                let fence: Value = map.next_value()?;
                extract_script_fence_payload(&fence, &mut out.wishlist);
            } else if key_eq(&key, "7a47cb05") || key_eq(&key, "24d043f2") {
                map.next_value_seed(WrapperSeed { out: &mut *out })?;
            } else if key.eq_ignore_ascii_case("Name") {
                block_name = map.next_value::<Value>()?.as_str().map(str::to_string);
            } else if key.eq_ignore_ascii_case("Data") {
                block_data = Some(map.next_value::<Value>()?);
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        if let (Some(name), Some(payload)) = (block_name.as_deref(), block_data.as_ref()) {
            if key_eq(name, SEC_DISCOVERY) {
                extract_discovery_payload(payload, &mut out.discovery_found);
            } else if key_eq(name, SEC_ENTERPRISES) {
                extract_gang_cleared_payload(payload, &mut out.gang_cleared);
            } else if key_eq(name, SEC_DISCOVERABLE) {
                extract_discovered_vehicles_payload(payload, &mut out.discovered_vehicles);
            }
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(IgnoredAny) = seq.next_element()? {}
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> { Ok(()) }
    fn visit_none<E>(self) -> Result<(), E> { Ok(()) }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> { Ok(()) }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> { Ok(()) }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> { Ok(()) }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> { Ok(()) }
    fn visit_str<E>(self, _: &str) -> Result<(), E> { Ok(()) }
}

#[derive(Default)]
struct StatsTable {
    base: Vec<u64>,
    item: Vec<u64>,
    scope: Vec<u64>,
    value: Vec<bool>,
}

#[derive(Default)]
struct StatsAccum {
    bases: Vec<u32>,
    items: Vec<u32>,
    scopes: Vec<u32>,
    tables: Vec<StatsTable>,
}

impl StatsAccum {
    fn apply(self, out: &mut DecodedSaveCollectibles) {
        let lookup = |ids: &[u32], idx: u64| -> Option<u32> {
            usize::try_from(idx).ok().and_then(|i| ids.get(i).copied())
        };
        for table in &self.tables {
            let n = table
                .base
                .len()
                .min(table.item.len())
                .min(table.scope.len())
                .min(table.value.len());
            for r in 0..n {
                if !table.value[r] {
                    continue;
                }
                let (Some(base), Some(item), Some(scope)) = (
                    lookup(&self.bases, table.base[r]),
                    lookup(&self.items, table.item[r]),
                    lookup(&self.scopes, table.scope[r]),
                ) else {
                    continue;
                };
                apply_stat_row(base, item, scope, out);
            }
        }
    }
}

struct StatsSeed<'a> {
    out: &'a mut DecodedSaveCollectibles,
}

impl<'de, 'a> DeserializeSeed<'de> for StatsSeed<'a> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(StatsVisitor { out: self.out })
    }
}

struct StatsVisitor<'a> {
    out: &'a mut DecodedSaveCollectibles,
}

impl<'de, 'a> Visitor<'de> for StatsVisitor<'a> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("the stats save section")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut acc = StatsAccum::default();
        while let Some(key) = map.next_key::<String>()? {
            if key_eq(&key, STATS_BASES) {
                acc.bases = map.next_value_seed(HashVecSeed)?;
            } else if key_eq(&key, STATS_ITEMS) {
                acc.items = map.next_value_seed(HashVecSeed)?;
            } else if key_eq(&key, STATS_SCOPES) {
                acc.scopes = map.next_value_seed(HashVecSeed)?;
            } else {
                acc.tables.push(map.next_value_seed(StatsTableSeed)?);
            }
        }
        acc.apply(self.out);
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(IgnoredAny) = seq.next_element()? {}
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> { Ok(()) }
    fn visit_none<E>(self) -> Result<(), E> { Ok(()) }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> { Ok(()) }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> { Ok(()) }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> { Ok(()) }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> { Ok(()) }
    fn visit_str<E>(self, _: &str) -> Result<(), E> { Ok(()) }
}

struct StatsTableSeed;

impl<'de> DeserializeSeed<'de> for StatsTableSeed {
    type Value = StatsTable;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<StatsTable, D::Error> {
        deserializer.deserialize_any(StatsTableVisitor)
    }
}

struct StatsTableVisitor;

impl<'de> Visitor<'de> for StatsTableVisitor {
    type Value = StatsTable;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a stats table")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<StatsTable, A::Error> {
        let mut table = StatsTable::default();
        while let Some(key) = map.next_key::<String>()? {
            if key_eq(&key, STATS_COL_BASE) {
                table.base = map.next_value_seed(IndexVecSeed)?;
            } else if key_eq(&key, STATS_COL_ITEM) {
                table.item = map.next_value_seed(IndexVecSeed)?;
            } else if key_eq(&key, STATS_COL_SCOPE) {
                table.scope = map.next_value_seed(IndexVecSeed)?;
            } else if key_eq(&key, STATS_COL_VALUE) {
                table.value = map.next_value_seed(NonzeroVecSeed)?;
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(table)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<StatsTable, A::Error> {
        while let Some(IgnoredAny) = seq.next_element()? {}
        Ok(StatsTable::default())
    }
    fn visit_unit<E>(self) -> Result<StatsTable, E> { Ok(StatsTable::default()) }
    fn visit_none<E>(self) -> Result<StatsTable, E> { Ok(StatsTable::default()) }
    fn visit_bool<E>(self, _: bool) -> Result<StatsTable, E> { Ok(StatsTable::default()) }
    fn visit_i64<E>(self, _: i64) -> Result<StatsTable, E> { Ok(StatsTable::default()) }
    fn visit_u64<E>(self, _: u64) -> Result<StatsTable, E> { Ok(StatsTable::default()) }
    fn visit_f64<E>(self, _: f64) -> Result<StatsTable, E> { Ok(StatsTable::default()) }
    fn visit_str<E>(self, _: &str) -> Result<StatsTable, E> { Ok(StatsTable::default()) }
}

struct HashVecSeed;

impl<'de> DeserializeSeed<'de> for HashVecSeed {
    type Value = Vec<u32>;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Vec<u32>, D::Error> {
        deserializer.deserialize_any(HashVecVisitor)
    }
}

struct HashVecVisitor;

impl<'de> Visitor<'de> for HashVecVisitor {
    type Value = Vec<u32>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a hash array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u32>, A::Error> {
        let mut out = Vec::new();
        while let Some(v) = seq.next_element_seed(HashValSeed)? {
            out.push(v);
        }
        Ok(out)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Vec<u32>, A::Error> {
        let mut out = Vec::new();
        while let Some(key) = map.next_key::<String>()? {
            if key_eq(&key, "data") {
                out = map.next_value_seed(HashVecSeed)?;
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(out)
    }

    fn visit_unit<E>(self) -> Result<Vec<u32>, E> { Ok(Vec::new()) }
    fn visit_none<E>(self) -> Result<Vec<u32>, E> { Ok(Vec::new()) }
    fn visit_bool<E>(self, _: bool) -> Result<Vec<u32>, E> { Ok(Vec::new()) }
    fn visit_i64<E>(self, _: i64) -> Result<Vec<u32>, E> { Ok(Vec::new()) }
    fn visit_u64<E>(self, _: u64) -> Result<Vec<u32>, E> { Ok(Vec::new()) }
    fn visit_f64<E>(self, _: f64) -> Result<Vec<u32>, E> { Ok(Vec::new()) }
    fn visit_str<E>(self, _: &str) -> Result<Vec<u32>, E> { Ok(Vec::new()) }
}

struct HashValSeed;

impl<'de> DeserializeSeed<'de> for HashValSeed {
    type Value = u32;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<u32, D::Error> {
        deserializer.deserialize_any(HashValVisitor)
    }
}

struct HashValVisitor;

impl<'de> Visitor<'de> for HashValVisitor {
    type Value = u32;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a hash value")
    }

    fn visit_u64<E>(self, v: u64) -> Result<u32, E> { Ok(v as u32) }
    fn visit_i64<E>(self, v: i64) -> Result<u32, E> { Ok(v as u32) }
    fn visit_f64<E>(self, v: f64) -> Result<u32, E> { Ok(v as u32) }
    fn visit_str<E>(self, v: &str) -> Result<u32, E> { Ok(parse_hex_u32(v).unwrap_or(0)) }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<u32, A::Error> {
        let mut out = 0;
        while let Some(key) = map.next_key::<String>()? {
            if key_eq(&key, "data") {
                out = map.next_value_seed(HashValSeed)?;
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(out)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<u32, A::Error> {
        while let Some(IgnoredAny) = seq.next_element()? {}
        Ok(0)
    }
    fn visit_unit<E>(self) -> Result<u32, E> { Ok(0) }
    fn visit_none<E>(self) -> Result<u32, E> { Ok(0) }
    fn visit_bool<E>(self, _: bool) -> Result<u32, E> { Ok(0) }
}

struct IndexVecSeed;

impl<'de> DeserializeSeed<'de> for IndexVecSeed {
    type Value = Vec<u64>;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Vec<u64>, D::Error> {
        deserializer.deserialize_any(IndexVecVisitor)
    }
}

struct IndexVecVisitor;

impl<'de> Visitor<'de> for IndexVecVisitor {
    type Value = Vec<u64>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an index array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u64>, A::Error> {
        let mut out = Vec::new();
        while let Some(v) = seq.next_element_seed(IndexElemSeed)? {
            out.push(v);
        }
        Ok(out)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Vec<u64>, A::Error> {
        let mut out = Vec::new();
        while let Some(key) = map.next_key::<String>()? {
            if key_eq(&key, "data") {
                out = map.next_value_seed(IndexVecSeed)?;
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(out)
    }

    fn visit_unit<E>(self) -> Result<Vec<u64>, E> { Ok(Vec::new()) }
    fn visit_none<E>(self) -> Result<Vec<u64>, E> { Ok(Vec::new()) }
    fn visit_bool<E>(self, _: bool) -> Result<Vec<u64>, E> { Ok(Vec::new()) }
    fn visit_i64<E>(self, _: i64) -> Result<Vec<u64>, E> { Ok(Vec::new()) }
    fn visit_u64<E>(self, _: u64) -> Result<Vec<u64>, E> { Ok(Vec::new()) }
    fn visit_f64<E>(self, _: f64) -> Result<Vec<u64>, E> { Ok(Vec::new()) }
    fn visit_str<E>(self, _: &str) -> Result<Vec<u64>, E> { Ok(Vec::new()) }
}

struct IndexElemSeed;

impl<'de> DeserializeSeed<'de> for IndexElemSeed {
    type Value = u64;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<u64, D::Error> {
        deserializer.deserialize_any(IndexElemVisitor)
    }
}

struct IndexElemVisitor;

impl<'de> Visitor<'de> for IndexElemVisitor {
    type Value = u64;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an index")
    }

    fn visit_u64<E>(self, v: u64) -> Result<u64, E> { Ok(v) }
    fn visit_i64<E>(self, v: i64) -> Result<u64, E> { Ok(u64::try_from(v).unwrap_or(u64::MAX)) }
    fn visit_f64<E>(self, v: f64) -> Result<u64, E> {
        Ok(if v.is_finite() && v >= 0.0 { v as u64 } else { u64::MAX })
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<u64, A::Error> {
        let mut out = u64::MAX;
        while let Some(key) = map.next_key::<String>()? {
            if key_eq(&key, "data") {
                out = map.next_value_seed(IndexElemSeed)?;
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(out)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<u64, A::Error> {
        while let Some(IgnoredAny) = seq.next_element()? {}
        Ok(u64::MAX)
    }
    fn visit_unit<E>(self) -> Result<u64, E> { Ok(u64::MAX) }
    fn visit_none<E>(self) -> Result<u64, E> { Ok(u64::MAX) }
    fn visit_bool<E>(self, _: bool) -> Result<u64, E> { Ok(u64::MAX) }
    fn visit_str<E>(self, _: &str) -> Result<u64, E> { Ok(u64::MAX) }
}

struct NonzeroVecSeed;

impl<'de> DeserializeSeed<'de> for NonzeroVecSeed {
    type Value = Vec<bool>;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<Vec<bool>, D::Error> {
        deserializer.deserialize_any(NonzeroVecVisitor)
    }
}

struct NonzeroVecVisitor;

impl<'de> Visitor<'de> for NonzeroVecVisitor {
    type Value = Vec<bool>;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a value array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<bool>, A::Error> {
        let mut out = Vec::new();
        while let Some(v) = seq.next_element_seed(NonzeroElemSeed)? {
            out.push(v);
        }
        Ok(out)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Vec<bool>, A::Error> {
        let mut out = Vec::new();
        while let Some(key) = map.next_key::<String>()? {
            if key_eq(&key, "data") {
                out = map.next_value_seed(NonzeroVecSeed)?;
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(out)
    }

    fn visit_unit<E>(self) -> Result<Vec<bool>, E> { Ok(Vec::new()) }
    fn visit_none<E>(self) -> Result<Vec<bool>, E> { Ok(Vec::new()) }
    fn visit_bool<E>(self, _: bool) -> Result<Vec<bool>, E> { Ok(Vec::new()) }
    fn visit_i64<E>(self, _: i64) -> Result<Vec<bool>, E> { Ok(Vec::new()) }
    fn visit_u64<E>(self, _: u64) -> Result<Vec<bool>, E> { Ok(Vec::new()) }
    fn visit_f64<E>(self, _: f64) -> Result<Vec<bool>, E> { Ok(Vec::new()) }
    fn visit_str<E>(self, _: &str) -> Result<Vec<bool>, E> { Ok(Vec::new()) }
}

struct NonzeroElemSeed;

impl<'de> DeserializeSeed<'de> for NonzeroElemSeed {
    type Value = bool;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<bool, D::Error> {
        deserializer.deserialize_any(NonzeroElemVisitor)
    }
}

struct NonzeroElemVisitor;

impl<'de> Visitor<'de> for NonzeroElemVisitor {
    type Value = bool;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a stat value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<bool, E> { Ok(v) }
    fn visit_u64<E>(self, v: u64) -> Result<bool, E> { Ok(v != 0) }
    fn visit_i64<E>(self, v: i64) -> Result<bool, E> { Ok(v != 0) }
    fn visit_f64<E>(self, v: f64) -> Result<bool, E> { Ok(v != 0.0) }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<bool, A::Error> {
        let mut out = false;
        while let Some(key) = map.next_key::<String>()? {
            if key_eq(&key, "data") {
                out = map.next_value_seed(NonzeroElemSeed)?;
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(out)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<bool, A::Error> {
        while let Some(IgnoredAny) = seq.next_element()? {}
        Ok(false)
    }
    fn visit_unit<E>(self) -> Result<bool, E> { Ok(false) }
    fn visit_none<E>(self) -> Result<bool, E> { Ok(false) }
    fn visit_str<E>(self, _: &str) -> Result<bool, E> { Ok(false) }
}
#[cfg(test)]
fn extract_save_sections(doc: &Value, completion_pct: f32) -> DecodedSaveCollectibles {
    let mut out = DecodedSaveCollectibles {
        completion_pct,
        ..Default::default()
    };
    let bytes = serde_json::to_vec(doc).unwrap();
    let mut de = serde_json::Deserializer::from_slice(&bytes);
    SaveRootSeed { out: &mut out }
        .deserialize(&mut de)
        .expect("streaming SaveRootSeed must parse test save");
    if out.wishlist.delivered_models.len() >= crate::data::RANDY_WISHLIST_MODELS.len() {
        out.wishlist.completed = true;
    }
    out
}

#[cfg(test)]
#[allow(dead_code)]
fn extract_save_sections_value(doc: &Value, completion_pct: f32) -> DecodedSaveCollectibles {
    let mut out = DecodedSaveCollectibles {
        completion_pct,
        ..Default::default()
    };
    if let Some(script_blocks) = doc.get("ScriptSaveBlocks").and_then(Value::as_array) {
        extract_script_fence_wishlist(script_blocks, &mut out.wishlist);
    }
    if out.wishlist.delivered_models.len() >= crate::data::RANDY_WISHLIST_MODELS.len() {
        out.wishlist.completed = true;
    }
    let Some(blocks) = doc.get("CodeSaveBlocks").and_then(Value::as_array) else {
        return out;
    };

    // Unique / Infinite collectibles (section e4fcc5fa), first matching block wins.
    for blk in blocks {
        if let Some(stats) = find_object_key_ci(blk, SEC_STATS) {
            read_stats(stats, &mut out);
        }
    }

    for blk in blocks {
        let Some(sec) = find_object_key_ci(blk, SEC_COLLECTIBLES) else {
            continue;
        };
        extract_collectibles_section(sec, &mut out);
        break;
    }

    extract_discovery(blocks, &mut out.discovery_found);
    extract_gang_cleared(blocks, &mut out.gang_cleared);
    extract_discovered_vehicles(blocks, &mut out.discovered_vehicles);
    out
}

#[cfg(test)]
fn extract_script_fence_wishlist(blocks: &[Value], out: &mut WishlistSaveState) {
    for blk in blocks {
        if let Some(fence) = find_object_key_ci(blk, SEC_SCRIPT_FENCE) {
            extract_script_fence_payload(fence, out);
        }
    }
}

fn extract_script_fence_payload(fence: &Value, out: &mut WishlistSaveState) {
    let Some(sold) = find_object_key_ci(fence, FENCE_SOLD_VEHICLES).and_then(as_jsav_array) else {
        return;
    };
    for entry in sold {
        let Some(mv) = get_field(entry, &[FENCE_VEHICLE_MODEL, "vehiclemodel"]) else {
            continue;
        };
        let hash_opt = mv
            .as_u64()
            .or_else(|| mv.as_i64().map(|n| n as u64))
            .or_else(|| {
                mv.as_str()
                    .and_then(|s| u64::from_str_radix(norm_key(s), 16).ok())
            });
        if let Some(h) = hash_opt {
            if let Some(model) = crate::data::wishlist_model_for_hash(h) {
                out.delivered_models.insert(model.to_string());
                out.unlocked = true;
            }
        }
    }
}

/// Normalize a JSAV key for case-insensitive comparison without allocating:
/// strip whitespace plus a leading `$` / `0x` / `0X`.
fn norm_key(s: &str) -> &str {
    let s = s.trim();
    let s = s.strip_prefix('$').unwrap_or(s);
    s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s)
}

/// Stats are stored column-wise per value type: `baseIds`/`itemIds`/`scopes` index into the
/// `UniqueBaseIds`/`UniqueItemIds`/`UniqueScopes` hash lists, `DataValues` holds the values.
#[cfg(test)]
fn read_stats(stats: &Value, out: &mut DecodedSaveCollectibles) {
    let list = |k: &str| stats.get(k).and_then(as_jsav_array).map(Vec::as_slice).unwrap_or(&[]);
    let (bases, items, scopes) = (list(STATS_BASES), list(STATS_ITEMS), list(STATS_SCOPES));
    let Some(obj) = stats.as_object() else { return };
    for table in obj.values() {
        let col = |k: &str| table.get(k).and_then(as_jsav_array);
        let (Some(b), Some(i), Some(sc), Some(v)) = (col(STATS_COL_BASE), col(STATS_COL_ITEM), col(STATS_COL_SCOPE), col(STATS_COL_VALUE)) else {
            continue;
        };
        for r in 0..b.len().min(i.len()).min(sc.len()).min(v.len()) {
            let at = |ids: &[Value], idx: &Value| idx.as_u64().and_then(|n| ids.get(n as usize)).and_then(parse_hash_val);
            let (Some(base), Some(item), Some(scope)) = (at(bases, &b[r]), at(items, &i[r]), at(scopes, &sc[r])) else {
                continue;
            };
            let nonzero = v[r].as_f64().is_some_and(|x| x != 0.0) || v[r].as_bool() == Some(true);
            if !nonzero {
                continue;
            }
            apply_stat_row(base, item, scope, out);
        }
    }
}

fn apply_stat_row(base: u32, item: u32, scope: u32, out: &mut DecodedSaveCollectibles) {
    match base {
        STAT_ROBBED if scope == SCOPE_STORY => {
            out.robbed.insert(item);
        }
        STAT_COMPLETION_STATE if scope == SCOPE_STORY => {
            out.stunts_done.insert(item);
        }
        STAT_HIGHEST_MEDAL if item == 0 && scope == SCOPE_CLONIN => {
            out.wishlist.unlocked = true;
        }
        STAT_HIGHEST_MEDAL if item == 0 && (scope == SCOPE_WISHLIST || scope == SCOPE_DELIVERY_DAY) => {
            out.wishlist.completed = true;
        }
        STAT_FENCED if item == ITEM_VEHICLE && scope == SCOPE_RANDY => {
            out.wishlist.unlocked = true;
        }
        _ => {}
    }
}

fn find_object_key_norm<'a>(v: &'a Value, want: &str) -> Option<&'a Value> {
    match v {
        Value::Object(obj) => {
            for (k, val) in obj {
                if norm_key(k).eq_ignore_ascii_case(want) {
                    return Some(val);
                }
            }
            for val in obj.values() {
                if let Some(hit) = find_object_key_norm(val, want) {
                    return Some(hit);
                }
            }
            None
        }
        Value::Array(arr) => {
            for item in arr {
                if let Some(hit) = find_object_key_norm(item, want) {
                    return Some(hit);
                }
            }
            None
        }
        _ => None,
    }
}

fn find_object_key_ci<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    find_object_key_norm(v, norm_key(key))
}

/// Direct (non-recursive) field lookup by normalized key names.
fn get_field<'a>(v: &'a Value, names: &[&str]) -> Option<&'a Value> {
    let Value::Object(obj) = v else { return None };
    for name in names {
        let want = norm_key(name);
        if let Some((_, val)) = obj.iter().find(|(k, _)| norm_key(k).eq_ignore_ascii_case(want)) {
            return Some(val);
        }
    }
    None
}

fn num_u32(v: &Value) -> Option<u32> {
    v.as_u64()
        .or_else(|| v.as_i64().map(|n| n as u64))
        .or_else(|| v.as_f64().map(|f| f as u64))
        .map(|n| n as u32)
}

/// Collect every object in a subtree matching `pred` (records nested in typed arrays included).
fn collect_records<'a>(v: &'a Value, pred: &dyn Fn(&Value) -> bool, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(obj) => {
            if pred(v) {
                out.push(v);
            }
            for val in obj.values() {
                collect_records(val, pred, out);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_records(item, pred, out);
            }
        }
        _ => {}
    }
}

/// Payload(s) for a CodeSaveBlocks section: either the block whose `Name`
/// equals the section id (payload = its `Data`), or a direct `$0x<id>` key
/// nested anywhere in the block (real JSAV wraps sections two levels deep).
#[cfg(test)]
fn section_payloads<'a>(blocks: &'a [Value], section: &str) -> Vec<&'a Value> {
    let want = norm_key(section);
    let mut out = Vec::new();
    for blk in blocks {
        if let Some(name) = get_field(blk, &["name"]) {
            if let Some(id) = parse_hash_val(name) {
                if format!("{id:08x}").eq_ignore_ascii_case(want) {
                    out.push(get_field(blk, &["data"]).unwrap_or(blk));
                    continue;
                }
            }
        }
        if let Some(v) = find_object_key_norm(blk, want) {
            out.push(v);
        }
    }
    out
}

#[cfg(test)]
fn extract_discovery(blocks: &[Value], out_found: &mut HashSet<u32>) {
    for payload in section_payloads(blocks, SEC_DISCOVERY) {
        extract_discovery_payload(payload, out_found);
    }
}

fn extract_discovery_payload(payload: &Value, out_found: &mut HashSet<u32>) {
    let mut recs = Vec::new();
    // Real JSAV field keys are hashed: acec22be = location hash, 56df0684 = state flags.
    collect_records(
        payload,
        &|o: &Value| {
            get_field(o, &["56df0684", "stateflags"]).is_some()
                && get_field(o, &["acec22be", "name"]).is_some()
        },
        &mut recs,
    );
    for rec in recs {
        let sf = get_field(rec, &["56df0684", "stateflags"]).and_then(num_u32).unwrap_or(0);
        if sf & 0x80 != 0 {
            if let Some(h) = get_field(rec, &["acec22be", "name"]).and_then(parse_hash_val) {
                if h != 0 {
                    out_found.insert(h);
                }
            }
        }
    }
}

#[cfg(test)]
fn extract_gang_cleared(blocks: &[Value], out_cleared: &mut HashSet<u32>) {
    for payload in section_payloads(blocks, SEC_ENTERPRISES) {
        extract_gang_cleared_payload(payload, out_cleared);
    }
}

fn extract_gang_cleared_payload(payload: &Value, out_cleared: &mut HashSet<u32>) {
    let mut recs = Vec::new();
    // Real JSAV field keys are hashed: 943db143 = enterprise status bitfield
    // (base 0xBE plus flags; 0x800 = cleared), 03ba57ab = enterprise/gang id.
    // No clean JOAAT title formula exists for these ids, so cleared gang
    // operations surface as a summary count rather than per-pin matches.
    collect_records(
        payload,
        &|o: &Value| {
            get_field(o, &["943db143", "status"]).is_some()
                && (get_field(o, &["03ba57ab", "id"]).is_some()
                    || get_field(o, &["name"]).is_some()
                    || get_field(o, &["e30a73b2"]).is_some())
        },
        &mut recs,
    );
    for rec in recs {
        let st = get_field(rec, &["943db143", "status"]).and_then(num_u32).unwrap_or(0);
        if st & 0x800 != 0 {
            let idv = get_field(rec, &["03ba57ab", "id"])
                .or_else(|| get_field(rec, &["name"]))
                .or_else(|| get_field(rec, &["e30a73b2"]));
            if let Some(h) = idv.and_then(parse_hash_val) {
                if h != 0 {
                    out_cleared.insert(h);
                }
            }
        }
    }
}

#[cfg(test)]
fn extract_discovered_vehicles(blocks: &[Value], out_found: &mut HashSet<u32>) {
    for payload in section_payloads(blocks, SEC_DISCOVERABLE) {
        extract_discovered_vehicles_payload(payload, out_found);
    }
}

fn extract_discovered_vehicles_payload(payload: &Value, out_found: &mut HashSet<u32>) {
    let mut recs = Vec::new();
    // Real JSAV field keys are hashed: 53786a88 = type, 872289a1 = name hashes, 4b621302 = flags.
    collect_records(
        payload,
        &|o: &Value| {
            get_field(o, &["53786a88", "discoverabletype"]).and_then(num_u32) == Some(3)
        },
        &mut recs,
    );
    for rec in recs {
        let Some(hashes) = get_field(rec, &["872289a1", "namehashes"]).and_then(as_jsav_array) else {
            continue;
        };
        let Some(flags) = get_field(rec, &["4b621302", "flags"]).and_then(as_jsav_array) else {
            continue;
        };
        for (hv, fv) in hashes.iter().zip(flags.iter()) {
            if num_u32(fv).map_or(false, |f| f & 1 != 0) {
                if let Some(h) = parse_hash_val(hv) {
                    if h != 0 {
                        out_found.insert(h);
                    }
                }
            }
        }
    }
}

fn parse_hex_u32(s: &str) -> Option<u32> {
    let hex = norm_key(s);
    if hex.is_empty() || hex.len() > 8 {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

fn parse_hash_val(v: &Value) -> Option<u32> {
    // Typed-value wrapper: {"$data": "0x..."} (also plain arrays are handled by as_jsav_array).
    if let Value::Object(obj) = v {
        if let Some(inner) = obj.get("$data") {
            if inner != v {
                return parse_hash_val(inner);
            }
        }
    }
    if let Some(n) = v.as_i64() {
        return Some(n as u32);
    }
    if let Some(n) = v.as_u64() {
        return Some(n as u32);
    }
    if let Some(s) = v.as_str() {
        return parse_hex_u32(s);
    }
    None
}

fn as_jsav_array(v: &Value) -> Option<&Vec<Value>> {
    v.as_array().or_else(|| v.get("$data").and_then(Value::as_array))
}

fn extract_collectibles_section(sec: &Value, out: &mut DecodedSaveCollectibles) {
    if let Some(tbl) = find_object_key_ci(sec, TBL_UNIQUE) {
        extract_found_hashes(tbl, &mut out.unique_found);
    }
    if let Some(tbl) = find_object_key_ci(sec, TBL_INFINITE) {
        extract_found_hashes(tbl, &mut out.infinite_found);
    }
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

fn fetch_bridge_json(
    client: &HttpClient,
    cache_dir: &Path,
    rel: &str,
    force_refresh: bool,
) -> Option<Vec<u8>> {
    fetch_cached(
        client,
        cache_dir,
        rel,
        BRIDGE_HOST,
        &format!("/GTAVIMap/{rel}"),
        force_refresh,
        valid_bridge_json,
    )
}

/// Read a cache file, dropping it when its bytes don't pass `valid`.
fn read_valid_cache(path: &Path, valid: fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    let b = fs::read(path).ok()?;
    if !b.is_empty() && valid(&b) {
        return Some(b);
    }
    let _ = fs::remove_file(path);
    None
}

/// Fetch `host` + `url_path` once into `cache/bridge/<rel>` (or reuse a legacy `cache/data/<rel>` copy).
fn fetch_cached(
    client: &HttpClient,
    cache_dir: &Path,
    rel: &str,
    host: &str,
    url_path: &str,
    force_refresh: bool,
    valid: fn(&[u8]) -> bool,
) -> Option<Vec<u8>> {
    // Reuse existing cached entry if present, otherwise fetch once into cache/bridge/.
    // `force_refresh` (the Refresh button) skips both caches so upstream fixes land.
    // Poisoned entries (truncated, HTML error pages, wrong JSON shape) are dropped and
    // refetched: trusting them would silently break card/weapon sync on every later launch.
    let legacy = cache_dir.join("data").join(rel.replace('/', "\\"));
    let local = cache_dir.join("bridge").join(rel.replace('/', "\\"));
    let read_cached = || -> Option<Vec<u8>> {
        // Check cache/bridge first so Refresh writes are never shadowed by stale cache/data files.
        for cached in [&local, &legacy] {
            if let Some(b) = read_valid_cache(cached, valid) {
                return Some(b);
            }
        }
        None
    };
    let mut stale = false;
    if !force_refresh {
        for cached in [&local, &legacy] {
            if let Some(b) = read_valid_cache(cached, valid) {
                if cache_is_fresh(cached) {
                    return Some(b);
                }
                stale = true;
                break;
            }
        }
    }
    if let Ok(bytes) = client.get_https(host, url_path) {
        if valid(&bytes) {
            write_cache_atomic(&local, &bytes);
            return Some(bytes);
        }
    }
    if force_refresh || stale { read_cached() } else { None }
}

fn valid_bridge_json(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Vec<BridgeCat>>(bytes).is_ok()
}

/// `{"cards": {...}}` shape expected by `parse_card_map`.
fn valid_card_map(bytes: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Shape {
        #[allow(dead_code)]
        cards: HashMap<String, serde::de::IgnoredAny>,
    }
    serde_json::from_slice::<Shape>(bytes).is_ok()
}

/// Top-level JSON array shape expected by `parse_weapon_kits`.
fn valid_weapons(bytes: &[u8]) -> bool {
    serde_json::from_slice::<Vec<serde::de::IgnoredAny>>(bytes).is_ok()
}

/// Top-level object carrying the collectible buckets expected by `parse_collection_details`.
fn valid_collection_details(bytes: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Shape {
        #[allow(dead_code)]
        street: HashMap<String, serde::de::IgnoredAny>,
        #[allow(dead_code)]
        scans: HashMap<String, serde::de::IgnoredAny>,
    }
    serde_json::from_slice::<Shape>(bytes).is_ok()
}

fn valid_nonempty_object(bytes: &[u8]) -> bool {
    serde_json::from_slice::<HashMap<String, serde::de::IgnoredAny>>(bytes)
        .is_ok_and(|m| !m.is_empty())
}

fn valid_tsv_robberies(bytes: &[u8]) -> bool {
    tsv_cols(bytes, "id", "label").is_some()
}

fn valid_tsv_gangs(bytes: &[u8]) -> bool {
    tsv_cols(bytes, "owner_hash", "map_name").is_some()
}

fn nearest_marker_key(
    markers: &[Marker],
    categories: &[Category],
    want_kind: &str,
    gx: f64,
    gy: f64,
    max_dist: f64,
) -> Option<String> {
    let cat = categories.iter().find(|c| c.key == want_kind)?;
    let mut best: Option<(f64, &str)> = None;
    for &idx in &cat.marker_indices {
        let m = &markers[idx];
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
        force_refresh: bool,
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

        // 1b. LootGoblinTracker card map: every card's native hash with its world position.
        if let Some(bytes) = fetch_cached(client, cache_dir, CARD_MAP_REL, CARD_MAP_HOST, CARD_MAP_PATH, force_refresh, valid_card_map) {
            for (h, gx, gy) in parse_card_map(&bytes) {
                if let Some(mk) = nearest_marker_key(markers, categories, "card", gx, gy, 45.0) {
                    add(h, mk);
                }
            }
        }

        // 1b'. LootGoblinTracker unique weapons: owned weapon-kit hash (from the VISE mod) -> pin id.
        let valid_ids: HashSet<&str> = markers.iter().map(|m| m.key.as_str()).collect();
        if let Some(bytes) = fetch_cached(client, cache_dir, WEAPONS_REL, CARD_MAP_HOST, WEAPONS_PATH, force_refresh, valid_weapons) {
            for (h, id) in parse_weapon_kits(&bytes) {
                if valid_ids.contains(id.as_str()) {
                    add(h, id);
                }
            }
        }

        // 1b''. LootGoblinTracker collection_details: verified collectible hash -> pin coords
        // across street art, WAiNK, underwater, 1010 murals, doubloons, watches, meteorites,
        // Kenton treasures, style/tattoo/readable magazines, clothing pickups, and Wyman cars.
        if let Some(bytes) = fetch_cached(
            client,
            cache_dir,
            COLLECTION_DETAILS_REL,
            CARD_MAP_HOST,
            COLLECTION_DETAILS_PATH,
            force_refresh,
            valid_collection_details,
        ) {
            for (h, cat_key, gx, gy, radius) in parse_collection_details(&bytes) {
                if let Some(mk) = nearest_marker_key(markers, categories, cat_key, gx, gy, radius) {
                    add(h, mk);
                }
            }
        }

        // 1b'''. LootGoblinTracker standout vehicles: preset/alias hash -> Open Map standout-vehicle pin id.
        if let Some(details) = fetch_cached(
            client,
            cache_dir,
            STANDOUT_DETAILS_REL,
            CARD_MAP_HOST,
            STANDOUT_DETAILS_PATH,
            force_refresh,
            valid_nonempty_object,
        ) {
            let keys = fetch_cached(
                client,
                cache_dir,
                STANDOUT_KEYS_REL,
                CARD_MAP_HOST,
                STANDOUT_KEYS_PATH,
                force_refresh,
                valid_nonempty_object,
            );
            for (h, id) in parse_standout_vehicles(&details, keys.as_deref()) {
                if valid_ids.contains(id.as_str()) {
                    add(h, id);
                }
            }
        }

        // 1c. Robberies and gang operations: save ids -> names (hash database) -> pins with that name.
        if let Some(tsv) = fetch_cached(client, cache_dir, HASH_DB_ROBBERIES.0, HASH_DB_HOST, HASH_DB_ROBBERIES.1, force_refresh, valid_tsv_robberies) {
            for (id, label) in tsv_pairs(&tsv, "id", "label") {
                for mk in markers_named(markers, categories, &["store", "smash", "bank", "payday"], &label, false) {
                    add(id, mk);
                }
            }
        }
        if let Some(tsv) = fetch_cached(client, cache_dir, HASH_DB_GANGS.0, HASH_DB_HOST, HASH_DB_GANGS.1, force_refresh, valid_tsv_gangs) {
            for (id, name) in tsv_pairs(&tsv, "owner_hash", "map_name") {
                for mk in markers_named(markers, categories, &["gang"], &name, true) {
                    add(id, mk);
                }
            }
        }

        // 1d. Stunt jumps, knife flights, under-the-bridge: `completionstate` id -> jeanropke coords -> nearest pin.
        for rel in STUNT_FILES {
            let Some(cats) = fetch_bridge_json(client, cache_dir, rel, force_refresh).and_then(|b| serde_json::from_slice::<Vec<BridgeCat>>(&b).ok()) else {
                continue;
            };
            for c in cats {
                let (kind, radius) = match c.key.as_str() {
                    "native_stunt_jumps" => ("stunt", 120.0),
                    "native_knife_flights" => ("knife", 120.0),
                    "native_under_bridges" => ("bridge", 120.0),
                    _ => continue,
                };
                for bm in &c.markers {
                    let (Some(gx), Some(gy)) = (bm.x, bm.y) else { continue };
                    let Some(mk) = nearest_marker_key(markers, categories, kind, gx, gy, radius) else { continue };
                    for h in stunt_stat_ids(bm) {
                        add(h, mk.clone());
                    }
                }
            }
        }

        // 2. Coordinate-verified native hash bridge (exact game-file coords -> nearest Open GTA 6 Map pin)
        for &(tag, rel) in BRIDGE_FILES {
            let Some(bytes) = fetch_bridge_json(client, cache_dir, rel, force_refresh) else {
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
                            if let (Some(want_kind), Some(h)) = (
                                scan_category_kind(&c.key),
                                extract_prefixed_hex(bm.screenshot.as_ref(), "native_scan_"),
                            ) {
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
                                if let Some(h) = style_magazine_hash(&bm.key) {
                                    add(h, mk);
                                }
                            }
                        }
                        "mags" => {
                            if let Some(h) = extract_prefixed_hex(bm.screenshot.as_ref(), "native_tattoo_magazine_")
                                .or_else(|| extract_prefixed_hex(bm.screenshot.as_ref(), "native_readable_"))
                            {
                                if let Some(mk) = nearest_marker_key(markers, categories, "magazine", gx, gy, 45.0) {
                                    add(h, mk);
                                }
                            }
                        }
                        "murals" => {
                            if let Some(h) = extract_prefixed_hex(bm.screenshot.as_ref(), "native_mural_1010_") {
                                if let Some(mk) = nearest_marker_key(markers, categories, "mural", gx, gy, 45.0) {
                                    add(h, mk);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        // 3. Hideout luxury watches: keyword -> `watch<id>` JOAAT. A watch qualifies when its own
        //    title/area/description names the hideout, or when a marker named for the hideout
        //    (gang operation, safe, unique weapon, ...) sits within 50 m of the watch pin.
        let hideout_anchors = hideout_anchors(markers);
        for m in markers {
            if categories[m.cat_idx].key != "watch" {
                continue;
            }
            for h in hideout_watch_hashes_prepared(m, &hideout_anchors) {
                add(h, m.key.clone());
            }
        }

        // A card exists once, but the map can list it at several community-reported spots:
        // a hash that marks one pin of a card marks every pin of that card.
        let mut by_card: HashMap<String, Vec<String>> = HashMap::new();
        let mut card_key_to_id: HashMap<&str, String> = HashMap::new();
        for m in markers.iter().filter(|m| categories[m.cat_idx].key == "card") {
            let cid = card_identity(&m.name);
            by_card.entry(cid.clone()).or_default().push(m.key.clone());
            card_key_to_id.insert(m.key.as_str(), cid);
        }
        for keys in bridge.hash_to_keys.values_mut() {
            let names: Vec<String> = keys
                .iter()
                .filter_map(|k| card_key_to_id.get(k.as_str()).cloned())
                .collect();
            for n in names {
                for k in by_card.get(&n).into_iter().flatten() {
                    if !keys.contains(k) {
                        keys.push(k.clone());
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
        // Robberies, stunts, cleared gang operations and standout vehicle presets map to pins
        // through the hash database, jeanropke stat ids and LootGoblinTracker; discovery locations
        // stay as summary counts.
        self.match_hashes(
            save.unique_found
                .iter()
                .chain(&save.infinite_found)
                .chain(&save.robbed)
                .chain(&save.stunts_done)
                .chain(&save.gang_cleared)
                .chain(&save.discovered_vehicles),
        )
    }
}

#[cfg(test)]
impl SaveBridge {
    pub(crate) fn test_with_mapping(pairs: &[(u32, &str)]) -> Self {
        let mut hash_to_keys: HashMap<u32, Vec<String>> = HashMap::new();
        for &(h, key) in pairs {
            hash_to_keys.entry(h).or_default().push(key.to_string());
        }
        Self { hash_to_keys }
    }
}

/// Hideout name keyword -> luxury-watch id suffix. The ASAV collectible hash for the
/// watch hidden at that hideout is `joaat("watch" + suffix)`.
const HIDEOUT_WATCH_BY_KEYWORD: &[(&str, &str)] = &[
    ("kingpin bowling", "crowex013"),
    ("palmer fishing warehouse", "crowex009"),
    ("leonida carrier warehouse", "crowex011"),
    ("saber shipping facility", "blancgiroux011"),
    ("casa guardia", "crowex005"),
    ("kamar devon", "novak006"),
    ("southside trap house", "blancgiroux010"),
    ("watson bay safehouse", "blancgiroux012"),
];

const HIDEOUT_WATCH_ANCHOR_MAX_M: f64 = 50.0;

/// Lowercased marker names with positions, computed once per bridge build so
/// the per-watch anchor scan does not re-lowercase every name per keyword.
fn hideout_anchors(markers: &[Marker]) -> Vec<(String, f64, f64)> {
    markers
        .iter()
        .map(|o| (o.name.to_lowercase(), o.game_x, o.game_y))
        .collect()
}

/// JOAAT hashes of hideout watches for one Open GTA 6 Map watch marker.
/// Matches on the watch's own text, or on a nearby (<50 m) marker named for the hideout.
/// Generic repeated watch titles (e.g. many "B&G Ark Royal Ashore" pins) never match
/// by model name alone, so this cannot false-positive on title lookalikes.
fn hideout_watch_hashes_prepared(marker: &Marker, anchors: &[(String, f64, f64)]) -> Vec<u32> {
    let hay = format!("{} {} {}", marker.name, marker.area, marker.desc).to_lowercase();
    let mut out = Vec::new();
    for &(keyword, suffix) in HIDEOUT_WATCH_BY_KEYWORD {
        let title_hit = hay.contains(keyword);
        let anchor_hit = !title_hit
            && anchors.iter().any(|(name, x, y)| {
                name.contains(keyword)
                    && (x - marker.game_x).hypot(y - marker.game_y) <= HIDEOUT_WATCH_ANCHOR_MAX_M
            });
        if title_hit || anchor_hit {
            out.push(joaat(&format!("watch{suffix}")));
        }
    }
    out
}

fn scan_category_kind(cat_key: &str) -> Option<&'static str> {
    match cat_key {
        "native_ahol_street_art" => Some("streetart"),
        "native_underwater_discoveries" => Some("underwater"),
        "native_unique_playlists" => Some("playlist"),
        k if k.starts_with("native_waink_") => Some("waink"),
        _ => None,
    }
}

/// Verified against NotHGM/gta6-hash-database `collectibles.tsv`:
/// Jason 01..07 = male hairstyles (08..13 are facial hair, matched via `native_scan_`);
/// Lucia 01..07 = female hairstyles; Lucia 08..15 = makeup 001..008.
fn style_magazine_hash(key: &str) -> Option<u32> {
    if let Some(num) = key.strip_prefix("style_magazine_jason_").and_then(|s| s.parse::<u32>().ok()) {
        return (1..=7)
            .contains(&num)
            .then(|| joaat(&format!("uniquelookhairstylemale{num:03}")));
    }
    if let Some(num) = key.strip_prefix("style_magazine_lucia_").and_then(|s| s.parse::<u32>().ok()) {
        if (1..=7).contains(&num) {
            return Some(joaat(&format!("uniquelookhairstylefemale{num:03}")));
        }
        if (8..=15).contains(&num) {
            return Some(joaat(&format!("uniquelookmakeup{:03}", num - 7)));
        }
    }
    None
}

fn extract_prefixed_hex(shot: Option<&Value>, prefix: &str) -> Option<u32> {
    let shot_str = shot.and_then(|v| {
        v.as_str()
            .or_else(|| v.as_array().and_then(|a| a.iter().find_map(Value::as_str)))
    })?;
    let pos = shot_str.find(prefix)?;
    let hex = &shot_str[pos + prefix.len()..];
    // Byte slicing at 8 can split a multi-byte character from remote data.
    let head = hex.get(..8)?;
    u32::from_str_radix(head, 16).ok()
}

/// Trailing 8-hex ids of a stunt marker key and its checklist item keys
/// (`native_under_bridges_48821fc4`, `stunt_challenge_32417154`).
fn stunt_stat_ids(bm: &BridgeMarker) -> Vec<u32> {
    let mut keys = vec![bm.key.as_str()];
    if let Some(list) = bm.checklist.as_ref().and_then(Value::as_array) {
        for ch in list {
            for it in ch.get("items").and_then(Value::as_array).into_iter().flatten() {
                keys.extend(it.get("key").and_then(Value::as_str));
            }
        }
    }
    keys.iter()
        .filter_map(|k| k.rsplit('_').next())
        .filter(|t| t.len() == 8)
        .filter_map(|t| u32::from_str_radix(t, 16).ok())
        .collect()
}

/// Column indexes of `id_col` and `text_col` in a hash-database TSV header.
fn tsv_cols(tsv: &[u8], id_col: &str, text_col: &str) -> Option<(usize, usize)> {
    let text = String::from_utf8_lossy(tsv);
    let header: Vec<&str> = text.lines().next()?.split('\t').collect();
    let ic = header.iter().position(|h| *h == id_col)?;
    let tc = header.iter().position(|h| *h == text_col)?;
    Some((ic, tc))
}

/// (hex id column, text column) rows of a hash-database TSV.
fn tsv_pairs(tsv: &[u8], id_col: &str, text_col: &str) -> Vec<(u32, String)> {
    let Some((ic, tc)) = tsv_cols(tsv, id_col, text_col) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(tsv);
    let mut lines = text.lines();
    lines.next();
    lines
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            Some((u32::from_str_radix(f.get(ic)?, 16).ok()?, f.get(tc)?.to_string()))
        })
        .collect()
}

/// "Delights card: Vicki (Standard)" and "Delights card: Vicki" are the same card.
fn card_identity(name: &str) -> String {
    name_key(name.trim_end_matches(" (Standard)"))
}

fn name_key(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Pins of `kinds` whose name equals `name` (ignoring case/punctuation), or with `allow_prefix`
/// ends in `: <name>` ("Criminals: Walker Farm").
fn markers_named(markers: &[Marker], categories: &[Category], kinds: &[&str], name: &str, allow_prefix: bool) -> Vec<String> {
    let want = name_key(name);
    if want.is_empty() {
        return Vec::new();
    }
    categories
        .iter()
        .filter(|c| kinds.contains(&c.key.as_str()))
        .flat_map(|c| c.marker_indices.iter().map(|&i| &markers[i]))
        .filter(|m| {
            name_key(&m.name) == want
                || (allow_prefix && m.name.rsplit_once(": ").is_some_and(|(_, tail)| name_key(tail) == want))
        })
        .map(|m| m.key.clone())
        .collect()
}

/// `[{"id": "unique-weapon-001", "kitHash": "639ca278", ...}]` -> (kit hash, pin id).
fn parse_weapon_kits(bytes: &[u8]) -> Vec<(u32, String)> {
    #[derive(Deserialize)]
    struct RawWeapon {
        id: Option<String>,
        #[serde(rename = "kitHash")]
        kit_hash: Option<String>,
    }
    let Ok(items) = serde_json::from_slice::<Vec<RawWeapon>>(bytes) else { return Vec::new() };
    items
        .into_iter()
        .filter_map(|w| Some((parse_hex_u32(&w.kit_hash?)?, w.id?)))
        .collect()
}

/// `{"cards": {"<hex>": {"wx": f, "wy": f, ...}}}` -> (hash, x, y); entries without coords are skipped.
fn parse_card_map(bytes: &[u8]) -> Vec<(u32, f64, f64)> {
    #[derive(Deserialize)]
    struct RawCardPos {
        wx: Option<f64>,
        wy: Option<f64>,
    }
    #[derive(Deserialize)]
    struct RawCardMap {
        cards: HashMap<String, RawCardPos>,
    }
    let Ok(v) = serde_json::from_slice::<RawCardMap>(bytes) else { return Vec::new() };
    v.cards
        .into_iter()
        .filter_map(|(k, c)| Some((u32::from_str_radix(&k, 16).ok()?, c.wx?, c.wy?)))
        .collect()
}

fn collection_detail_target(bucket: &str, kind: &str) -> Option<(&'static str, f64)> {
    match bucket {
        "street" => Some(("streetart", 35.0)),
        "coins" => Some(("doubloon", 60.0)),
        "books" => Some(("bookswap", 60.0)),
        "flamingos" => Some(("flamingo", 60.0)),
        "watches" => Some(("watch", 60.0)),
        "rocks" => Some(("meteorite", 120.0)),
        "kenton" => Some(("treasure", 120.0)),
        "wyman" => Some(("other-wyman-car", 120.0)),
        "magazines" => Some(("magazine", 35.0)),
        "style" => Some(if kind == "clothing-pickups" { ("clothing", 60.0) } else { ("magazine", 60.0) }),
        "scans" => Some(match kind {
            "underwater-discovery" => ("underwater", 120.0),
            "new-discoveries" => ("mural", 120.0),
            _ => ("waink", 120.0),
        }),
        _ => None,
    }
}

/// Parse LootGoblinTracker `server/collection_details.json`:
/// `{"<bucket>": {"items": {"<hex>": {"kind": "...", "pins": [[id, x, y, ...], ...]}}}}`
/// -> `(hash, open_map_cat_key, gx, gy, snap_radius_m)`.
fn parse_collection_details(bytes: &[u8]) -> Vec<(u32, &'static str, f64, f64, f64)> {
    #[derive(Deserialize)]
    struct RawItem {
        #[serde(default)]
        kind: String,
        #[serde(default)]
        pins: Vec<Vec<Value>>,
    }
    #[derive(Deserialize)]
    struct RawBucket {
        #[serde(default)]
        items: HashMap<String, RawItem>,
    }
    let Ok(root) = serde_json::from_slice::<HashMap<String, RawBucket>>(bytes) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (bucket, bval) in root {
        for (hex, item) in bval.items {
            let Ok(h) = u32::from_str_radix(hex.trim_start_matches("0x"), 16) else { continue };
            let Some((cat_key, radius)) = collection_detail_target(&bucket, &item.kind) else {
                continue;
            };
            for arr in item.pins {
                let (Some(gx), Some(gy)) = (
                    arr.get(1).and_then(Value::as_f64),
                    arr.get(2).and_then(Value::as_f64),
                ) else {
                    continue;
                };
                if gx.is_finite() && gy.is_finite() {
                    out.push((h, cat_key, gx, gy, radius));
                }
            }
        }
    }
    out
}

/// Parse LootGoblinTracker `standout_details.json` (+ optional `standout_keys.json` preset alias map)
/// -> `(preset_or_alias_hash, open_map_pin_id)` (e.g. `"standout-vehicle-232"`).
fn parse_standout_vehicles(details_bytes: &[u8], keys_bytes: Option<&[u8]>) -> Vec<(u32, String)> {
    #[derive(Deserialize)]
    struct RawStandout {
        #[serde(default)]
        areas: HashMap<String, serde::de::IgnoredAny>,
    }
    let Ok(details) = serde_json::from_slice::<HashMap<String, RawStandout>>(details_bytes) else {
        return Vec::new();
    };
    let mut by_canon: HashMap<u32, Vec<String>> = HashMap::new();
    let mut out = Vec::new();
    for (hex, entry) in details {
        let Ok(h) = u32::from_str_radix(hex.trim_start_matches("0x"), 16) else { continue };
        for pin_id in entry.areas.into_keys() {
            by_canon.entry(h).or_default().push(pin_id.clone());
            out.push((h, pin_id));
        }
    }
    if let Some(kb) = keys_bytes {
        if let Ok(aliases) = serde_json::from_slice::<HashMap<String, String>>(kb) {
            for (alias_hex, target_hex) in aliases {
                let (Ok(ah), Ok(th)) = (
                    u32::from_str_radix(alias_hex.trim_start_matches("0x"), 16),
                    u32::from_str_radix(target_hex.trim_start_matches("0x"), 16),
                ) else {
                    continue;
                };
                if let Some(pin_ids) = by_canon.get(&th) {
                    for pid in pin_ids {
                        out.push((ah, pid.clone()));
                    }
                }
            }
        }
    }
    out
}

/// Derive candidate `collectiblecards<team><player><color>` JOAAT hashes from a native card key
/// like `card_jack_of_hearts_lexi_campbell_gold` (category `native_cards_jack_of_hearts`).
fn card_key_candidate_hashes(cat_key: &str, marker_key: &str) -> Vec<u32> {
    let team = match cat_key {
        "native_cards_jack_of_hearts" => "joh",
        "native_cards_nine1nine" => "n1n",
        "native_cards_ed_comics" => "eduni",
        "native_cards_top_hooker" => "hooker",
        "native_cards_backyard_wrestling" => "bywrestling",
        "native_cards_club_futbol" => "clubfutbol",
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
    fn read_stats_collects_story_robberies_and_stunts_only() {
        // Columns index into the hash lists; row 0 robbed (story), 1 stunt (story),
        // 2 robbed with value 0, 3 robbed in another scope.
        let stats = serde_json::json!({
            "$0x50983a95": ["0x3cc7fbb1", "0x9164bfef"],
            "$0x592f1d24": ["0x0179139d", "0x00f581fb", "0x02ac6134"],
            "$0xe93457ea": ["0x5b5eeffe", "0x11111111"],
            "$0xaaaaaaaa": {
                "$0x92f37a48": {"$data": [0, 1, 0, 0]},
                "$0x4d20ff5b": {"$data": [0, 1, 2, 2]},
                "$0x46be9d78": {"$data": [0, 0, 0, 1]},
                "$0x450ce2f0": {"$data": [1, 3, 0, 1]},
            },
        });
        let mut out = DecodedSaveCollectibles::default();
        read_stats(&stats, &mut out);
        assert_eq!(out.robbed, HashSet::from([0x0179_139D]));
        assert_eq!(out.stunts_done, HashSet::from([0x00F5_81FB]));
    }

    #[test]
    fn card_identity_treats_standard_as_plain_but_keeps_other_variants() {
        assert_eq!(card_identity("Delights card: Vicki (Standard)"), card_identity("Delights card: Vicki"));
        assert_ne!(card_identity("Delights card: Vicki (Gold)"), card_identity("Delights card: Vicki"));
    }

    #[test]
    fn parse_weapon_kits_reads_kit_hash_and_pin_id() {
        let file = br#"[{"id":"unique-weapon-001","kitHash":"639ca278"},{"id":"weapon-spawn-001"}]"#;
        assert_eq!(parse_weapon_kits(file), vec![(0x639C_A278, "unique-weapon-001".to_string())]);
    }

    #[test]
    fn parse_card_map_reads_hash_and_world_coords() {
        let j = br#"{"cards":{"20440a6a":{"setName":"Delights","label":"Vicki","wx":-1841,"wy":-2043},"61928faa":{"wx":null,"wy":null}}}"#;
        assert_eq!(parse_card_map(j), vec![(0x2044_0A6A, -1841.0, -2043.0)]);
    }

    #[test]
    fn extract_save_sections_decodes_discovery_gang_and_vehicles() {
        // Name/Data block shape (0x-prefixed ids, $data typed arrays).
        let doc: Value = serde_json::json!({
            "CodeSaveBlocks": [
                {
                    "Name": "0x940e954d",
                    "Data": {"FlagState": [
                        {"Name": "0x03aa7058", "StateFlags": 0x80680},
                        {"Name": "0x11111111", "StateFlags": 0x7f},
                    ]},
                },
                {
                    "Name": "0xdee848ca",
                    "Data": {"Data": [
                        {"Id": "0x865ff13b", "Status": 0x8be},
                        {"Id": "0x22222222", "Status": 0x7ff},
                    ]},
                },
                {
                    "Name": "0xdbf71c51",
                    "Data": {"Discoverables": [
                        {"DiscoverableType": 3,
                         "NameHashes": {"$data": [0xc1e908d2u32, 0x1044926fu32]},
                         "Flags": {"$data": [3, 0]}},
                        {"DiscoverableType": 2,
                         "NameHashes": [0x33333333u32],
                         "Flags": [1]},
                    ]},
                },
            ]
        });
        let dec = extract_save_sections(&doc, 12.5);
        assert_eq!(dec.completion_pct, 12.5);
        assert_eq!(dec.discovery_found, HashSet::from([0x03aa_7058]));
        assert_eq!(dec.gang_cleared, HashSet::from([0x865f_f13b]));
        assert_eq!(dec.discovered_vehicles, HashSet::from([0xc1e9_08d2]));
        let s = dec.summary(7);
        assert_eq!(
            (s.discovery_count, s.gang_cleared_count, s.discovered_vehicles_count, s.matched_pins),
            (1, 1, 1, 7)
        );

        // Direct `$0x<section>` key shape decodes the same way.
        let doc2: Value = serde_json::json!({
            "CodeSaveBlocks": [
                {"$0x940e954d": {"FlagState": [{"Name": 0x03aa7059u32, "StateFlags": 0x80}]}},
            ]
        });
        let dec2 = extract_save_sections(&doc2, 0.0);
        assert_eq!(dec2.discovery_found, HashSet::from([0x03aa_7059]));

        // Real JSAV shape: blocks wrap sections in `$0x7a47cb05`, fields are hashed keys,
        // typed arrays use $content/$data wrappers. Verified against a real autosave.
        let doc3: Value = serde_json::json!({
            "CodeSaveBlocks": [
                {"$0x7a47cb05": {"$0x940e954d": {"$0xe7c7e525": [
                    {"$0x56df0684": 0x80680, "$0xacec22be": {"$data": "0xffe1c6ce"}},
                    {"$0x56df0684": 0x3e, "$0xacec22be": {"$data": "0x11111111"}},
                ]}}},
                {"$0x7a47cb05": {"$0xdee848ca": {"$0xb411fa7e": [
                    {"$0x03ba57ab": 0x22222222u32, "$0x943db143": 0x8be},
                    {"$0x03ba57ab": 0x33333333u32, "$0x943db143": 0xbe},
                ]}}},
                {"$0x7a47cb05": {"$0xdbf71c51": {"$0x1b02caf4": [
                    {"$0x53786a88": 3,
                     "$0x872289a1": {"$content": "int_array", "$data": [0x44444444u32, 0x55555555u32]},
                     "$0x4b621302": {"$content": "int_array", "$data": [1, 0]}},
                ]}}},
            ]
        });
        let dec3 = extract_save_sections(&doc3, 49.5);
        assert_eq!(dec3.discovery_found, HashSet::from([0xffe1_c6ce]));
        assert_eq!(dec3.gang_cleared, HashSet::from([0x2222_2222]));
        assert_eq!(dec3.discovered_vehicles, HashSet::from([0x4444_4444]));
    }

    #[test]
    fn hideout_watch_matches_title_and_nearby_anchor_without_false_positives() {
        let mk = |key: &str, name: &str, gx: f64, gy: f64| Marker {
            key: key.into(),
            cat_idx: 0,
            name: name.into(),
            area: String::new(),
            desc: String::new(),
            screenshot: String::new(),
            rng_warning: false,
            pays_money: false,
            game_x: gx,
            game_y: gy,
            u: 0.0,
            v: 0.0,
        };
        let markers = vec![
            // 0: title names the hideout
            mk("w-title", "Luxury Watch (Kingpin Bowling)", 0.0, 0.0),
            // 1: generic title, gang operation named for the hideout 20 m away
            mk("w-near", "Crowex Octane 'Orca'", 1000.0, 0.0),
            mk("gang-kingpin", "Kingpin Bowling", 1020.0, 0.0),
            // 2: generic title near a Saber-titled safe (7 m)
            mk("w-saber", "Luxury Watch: B&G Ark Royal Ashore", 2000.0, 0.0),
            mk("safe-saber", "Safe - Saber Shipping Facility", 2007.0, 0.0),
            // 3: same model name as the saber watch but 500 m from any anchor -> no match
            mk("w-far", "Luxury Watch: B&G Ark Royal Ashore", 3000.0, 0.0),
            // 4: 60 m from the Kingpin anchor -> outside the 50 m guard
            mk("w-60m", "Luxury Watch", 960.0, 0.0),
        ];
        let anchors = hideout_anchors(&markers);
        assert_eq!(hideout_watch_hashes_prepared(&markers[0], &anchors), vec![joaat("watchcrowex013")]);
        assert_eq!(hideout_watch_hashes_prepared(&markers[1], &anchors), vec![joaat("watchcrowex013")]);
        assert_eq!(hideout_watch_hashes_prepared(&markers[3], &anchors), vec![joaat("watchblancgiroux011")]);
        assert!(hideout_watch_hashes_prepared(&markers[5], &anchors).is_empty());
        assert!(hideout_watch_hashes_prepared(&markers[6], &anchors).is_empty());
    }

    fn temp_file(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("gtavimap_save_{}_{}", std::process::id(), name));
        let _ = fs::create_dir_all(&dir);
        dir.join("cache.bin")
    }

    #[test]
    fn validators_and_cache_reject_wrong_shapes() {
        let robbery_tsv = b"id\tlabel\n12345678\tStore One\n";
        let gang_tsv = b"owner_hash\tmap_name\n87654321\tFarm\n";
        assert!(valid_tsv_robberies(robbery_tsv));
        assert!(!valid_tsv_gangs(robbery_tsv));
        assert!(valid_tsv_gangs(gang_tsv));
        assert_eq!(
            tsv_pairs(robbery_tsv, "id", "label"),
            vec![(0x1234_5678, "Store One".to_string())]
        );

        let p = temp_file("tsv");
        fs::write(&p, robbery_tsv).unwrap();
        assert_eq!(read_valid_cache(&p, valid_tsv_robberies).as_deref(), Some(&robbery_tsv[..]));
        assert!(p.exists());

        // Invalid cached entry is deleted by read_valid_cache.
        fs::write(&p, b"<html>rate limited</html>").unwrap();
        assert!(read_valid_cache(&p, valid_tsv_robberies).is_none());
        assert!(!p.exists());
        let _ = fs::remove_dir_all(p.parent().unwrap());

        // Card map / weapon list validators require their expected shapes.
        let bads: [&[u8]; 2] = [b"{}", br#"{"message":"rate limit"}"#];
        for bad in bads {
            assert!(!valid_card_map(bad));
            assert!(!valid_weapons(bad));
            assert!(parse_card_map(bad).is_empty());
            assert!(parse_weapon_kits(bad).is_empty());
        }
        assert!(valid_card_map(br#"{"cards":{}}"#));
        assert!(valid_weapons(br#"[]"#));
        assert!(valid_bridge_json(br#"[]"#));
        assert!(!valid_bridge_json(br#"{}"#));
    }

    #[test]
    fn parse_params_reads_key_counter_and_state_tuples() {
        let key = "00".repeat(32);
        let counter = "11".repeat(16);
        let script = format!(
            "SAVE_KEY = bytes.fromhex(\"{key}\")\n\
             INITIAL_COUNTER = bytes.fromhex(\"{counter}\")\n\
             INNER_STATE = (0x1, 0x2, 0x3, 0x4,\n               0x5, 0x6, 0x7, 0x8)\n\
             OUTER_STATE = (0x9, 0xa, 0xb, 0xc, 0xd, 0xe, 0xf, 0x10)\n"
        );
        let p = parse_params(&script).unwrap();
        assert_eq!(p.key, [0u8; 32]);
        assert_eq!(p.counter, [0x11u8; 16]);
        assert_eq!(p.inner_state, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(p.outer_state, [9, 10, 11, 12, 13, 14, 15, 16]);
        assert!(parse_params(&script.replace(", 0x10", "")).is_err());
        assert!(parse_params(&script.replace("0x9", "0xZZ")).is_err());
        assert!(parse_params(&script.replace("OUTER_STATE", "SOMETHING")).is_err());
    }

    #[test]
    fn header_checksum_matches_reference_signed_joaat() {
        let mut hdr = [0u8; HDR_LEN];
        hdr[..6].copy_from_slice(&[0x80, 0xff, 0x7f, 0x01, 0xfe, 0x41]);
        for i in 6..HDR_LEN {
            hdr[i] = ((i * 37 + 11) & 0xff) as u8;
        }
        hdr[0x160..0x164].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
        assert_eq!(header_checksum(&hdr), 0xBAA8_67BA);
    }

    #[test]
    fn sha256_resume_continues_standard_sha256() {
        const IV: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
            0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
        ];
        let mut block = [0u8; 64];
        for (i, b) in block.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(7).wrapping_add(3);
        }
        let msg = b"continued message";
        let mut state = IV;
        sha256_compress(&mut state, &block);
        let got = sha256_resume(state, msg);
        let mut full = Vec::from(block);
        full.extend_from_slice(msg);
        assert_eq!(&got[..], &Sha256::digest(&full)[..]);
    }

    fn test_crypto_params() -> CryptoParams {
        CryptoParams {
            key: [0x11; 32],
            counter: [0x22; 16],
            inner_state: [1, 2, 3, 4, 5, 6, 7, 8],
            outer_state: [9, 10, 11, 12, 13, 14, 15, 16],
        }
    }

    fn lz4_literal_block(src: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let n = src.len();
        if n < 15 {
            out.push((n as u8) << 4);
        } else {
            out.push(0xF0);
            let mut rem = n - 15;
            while rem >= 255 {
                out.push(255);
                rem -= 255;
            }
            out.push(rem as u8);
        }
        out.extend_from_slice(src);
        out
    }

    /// Encrypted+integrity synthetic ASAV; `pad=false` leaves invalid PKCS#7 padding.
    fn build_test_save(params: &CryptoParams, jsav: &[u8], pad: bool) -> Vec<u8> {
        let comp = lz4_literal_block(jsav);
        let n = 16 - comp.len() % 16;
        let mut plain = comp;
        plain.extend(std::iter::repeat(n as u8).take(n));
        if !pad {
            *plain.last_mut().unwrap() = 0;
        }
        let mut ct = plain;
        let mut cipher = ctr::Ctr128BE::<Aes256>::new_from_slices(&params.key, &params.counter).unwrap();
        cipher.apply_keystream(&mut ct);

        let flags = FLAG_ENCRYPTED | FLAG_INTEGRITY;
        let mut hdr = [0u8; HDR_LEN];
        hdr[..4].copy_from_slice(b"ASAV");
        hdr[0x10..0x14].copy_from_slice(&flags.to_le_bytes());
        hdr[0x14..0x18].copy_from_slice(&(HDR_LEN as u32).to_le_bytes());
        hdr[0x28] = b'T';
        hdr[0x158..0x15c].copy_from_slice(&42.0f32.to_le_bytes());
        let stored = (HDR_LEN + ct.len() + TAG_LEN) as u32;
        hdr[0x168..0x16c].copy_from_slice(&stored.to_le_bytes());
        let csum = header_checksum(&hdr);
        hdr[0x160..0x164].copy_from_slice(&csum.to_le_bytes());

        let mut out = hdr.to_vec();
        out.extend_from_slice(&ct);
        let tag = save_tag(params, &out);
        out.extend_from_slice(&tag);
        out
    }

    fn test_jsav() -> Vec<u8> {
        let mut jsav = BODY_MAGIC.to_vec();
        jsav.extend_from_slice(b"]}");
        jsav.resize(jsav.len() + 32, 0); // JSAV NUL alignment padding
        jsav
    }

    #[test]
    fn synthetic_save_roundtrips_and_rejects_corruption() {
        let params = test_crypto_params();
        let jsav = test_jsav();
        let raw = build_test_save(&params, &jsav, true);
        let dec = read_save_collectibles(&params, &raw).unwrap();
        assert_eq!(dec.completion_pct, 42.0);

        // Flipped integrity trailer byte.
        let mut bad = raw.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(read_save_collectibles(&params, &bad).is_err());

        // Flipped header byte -> header checksum mismatch.
        let mut bad = raw.clone();
        bad[0x28] ^= 1;
        assert!(read_save_collectibles(&params, &bad).is_err());

        // stored length past EOF (header checksum recomputed so that check is what trips).
        let mut bad = raw.clone();
        bad[0x168..0x16c].copy_from_slice(&(raw.len() as u32 + 16).to_le_bytes());
        let csum = header_checksum(&bad).to_le_bytes();
        bad[0x160..0x164].copy_from_slice(&csum);
        assert!(read_save_collectibles(&params, &bad).is_err());

        // Invalid PKCS#7 padding with valid checksum + tag.
        let bad_pad = build_test_save(&params, &jsav, false);
        assert!(read_save_collectibles(&params, &bad_pad).is_err());
        assert!(pkcs7_unpad(&[0u8; 16]).is_none());
        assert_eq!(pkcs7_unpad(&[16u8; 16]).unwrap(), &[] as &[u8]);
        assert_eq!(pkcs7_unpad(&[1u8; 16]).unwrap(), &[1u8; 15] as &[u8]);
    }

    #[test]
    fn scan_routing_and_style_magazine_hashes_match_known_save_ids() {
        assert_eq!(scan_category_kind("native_ahol_street_art"), Some("streetart"));
        assert_eq!(scan_category_kind("native_underwater_discoveries"), Some("underwater"));
        assert_eq!(scan_category_kind("native_unique_playlists"), Some("playlist"));
        assert_eq!(scan_category_kind("native_waink_landmarks"), Some("waink"));
        assert_eq!(scan_category_kind("native_unknown"), None);

        // Verified against NotHGM/gta6-hash-database collectibles.tsv & native_scan_ shots.
        assert_eq!(style_magazine_hash("style_magazine_jason_01"), Some(0x1227_a854));
        assert_eq!(style_magazine_hash("style_magazine_jason_08"), None);
        assert_eq!(style_magazine_hash("style_magazine_lucia_06"), Some(0xa7da_339a));
        assert_eq!(style_magazine_hash("style_magazine_lucia_07"), Some(0x79ac_573f));
        assert_eq!(style_magazine_hash("style_magazine_lucia_09"), Some(0x40f2_f6a3));
        assert_eq!(style_magazine_hash("style_magazine_lucia_15"), Some(0x9785_a3c7));

        let shot = Value::String("media/gtavi/native_readable_f117fc1a_19229014d500ef7b.webp".into());
        assert_eq!(extract_prefixed_hex(Some(&shot), "native_readable_"), Some(0xf117_fc1a));
        let tattoo = Value::String("media/gtavi/native_tattoo_magazine_8a720ed6.webp".into());
        assert_eq!(extract_prefixed_hex(Some(&tattoo), "native_tattoo_magazine_"), Some(0x8a72_0ed6));
        let mural = Value::String("media/gtavi/native_mural_1010_9c16f4d0.webp".into());
        assert_eq!(extract_prefixed_hex(Some(&mural), "native_mural_1010_"), Some(0x9c16_f4d0));
    }

    #[test]
    fn parse_collection_details_and_standout_vehicles_map_all_buckets() {
        let cd = br#"{
            "street": {"items": {"5ac72fe6": {"pins": [["p1", -585.0, 647.0, "Crosstown"]]}}},
            "scans": {"items": {
                "e1551980": {"kind": "underwater-discovery", "pins": [["u1", -488.0, -5301.0, ""]]},
                "9c16f4d0": {"kind": "new-discoveries", "pins": [["m1", -519.7, -107.3, ""]]},
                "2bf5a46b": {"kind": "noflusher-tag", "pins": [["w1", 1949.0, 474.0, ""]]}
            }},
            "style": {"items": {
                "b251a511": {"kind": "clothing-pickups", "pins": [["c1", -2832.5, -3345.4, ""]]},
                "5e1fabd5": {"kind": "style-magazine", "pins": [["s1", -1228.0, -1442.0, ""]]}
            }},
            "rocks": {"items": {"128f14bb": {"kind": "meteorite", "pins": [["r1", -8284.9, 5557.0]]}}},
            "kenton": {"items": {"e2e7de31": {"kind": "kenton-treasure", "pins": [["k1", -7623.1, -866.7]]}}},
            "magazines": {"items": {"f117fc1a": {"kind": "magazine", "pins": [["a", 1.0, 2.0], ["b", 3.0, 4.0]]}}},
            "wyman": {"items": {"5e4079bb": {"kind": "wyman-car", "pins": [["w", -1422.0, -552.0]]}}},
            "animals": {"items": {"5822a301": {"pins": [["a1", 1.0, 2.0]]}}}
        }"#;
        let rows = parse_collection_details(cd);
        assert_eq!(rows.len(), 11);
        assert!(rows.iter().any(|r| r.0 == 0x5ac7_2fe6 && r.1 == "streetart"));
        assert!(rows.iter().any(|r| r.0 == 0xe155_1980 && r.1 == "underwater"));
        assert!(rows.iter().any(|r| r.0 == 0x9c16_f4d0 && r.1 == "mural"));
        assert!(rows.iter().any(|r| r.0 == 0x2bf5_a46b && r.1 == "waink"));
        assert!(rows.iter().any(|r| r.0 == 0xb251_a511 && r.1 == "clothing"));
        assert!(rows.iter().any(|r| r.0 == 0x5e1f_abd5 && r.1 == "magazine"));
        assert!(rows.iter().any(|r| r.0 == 0x128f_14bb && r.1 == "meteorite"));
        assert!(rows.iter().any(|r| r.0 == 0xe2e7_de31 && r.1 == "treasure"));
        assert_eq!(rows.iter().filter(|r| r.0 == 0xf117_fc1a && r.1 == "magazine").count(), 2);
        assert!(rows.iter().any(|r| r.0 == 0x5e40_79bb && r.1 == "other-wyman-car"));
        assert!(!rows.iter().any(|r| r.0 == 0x5822_a301));

        let sd = br#"{"01cbdef4": {"areas": {"standout-vehicle-232": "Crosstown"}}}"#;
        let sk = br#"{"006160b4": "01cbdef4"}"#;
        let veh = parse_standout_vehicles(sd, Some(sk));
        assert!(veh.contains(&(0x01cb_def4, "standout-vehicle-232".into())));
        assert!(veh.contains(&(0x0061_60b4, "standout-vehicle-232".into())));
    }

    #[test]
    fn fetch_cached_prefers_bridge_over_stale_legacy_and_lz4_caps_huge_lengths() {
        let dir = std::env::temp_dir().join(format!("gtavimap_cache_prio_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let legacy = dir.join("data").join("test.json");
        let local = dir.join("bridge").join("test.json");
        write_cache_atomic(&legacy, br#"{"cards":{"stale":1}}"#);
        write_cache_atomic(&local, br#"{"cards":{"fresh":2}}"#);
        let client = HttpClient::new().unwrap();
        let got = fetch_cached(&client, &dir, "test.json", "invalid.invalid", "/", false, valid_card_map).unwrap();
        assert_eq!(got, br#"{"cards":{"fresh":2}}"#);

        // Expired cache tries the network, then falls back to the stale copy offline.
        let old = std::time::SystemTime::now()
            - crate::data::CACHE_TTL
            - std::time::Duration::from_secs(60);
        for path in [&legacy, &local] {
            fs::OpenOptions::new().write(true).open(path).unwrap().set_modified(old).unwrap();
        }
        let got = fetch_cached(&client, &dir, "test.json", "invalid.invalid", "/", false, valid_card_map).unwrap();
        assert_eq!(got, br#"{"cards":{"fresh":2}}"#);
        let _ = fs::remove_dir_all(&dir);

        // Craft an LZ4 literal length run exceeding MAX_LZ4_OUTPUT; must reject cleanly.
        let mut huge = vec![0xF0u8];
        huge.resize(1_050_000, 0xFF);
        huge.push(0);
        assert!(lz4_decompress(&huge).is_err());
    }

    #[test]
    fn parse_hex_u32_and_sha256_resume_edge_lengths() {
        assert_eq!(parse_hex_u32("$0xE4FCC5FA"), Some(0xE4FC_C5FA));
        assert_eq!(parse_hex_u32("0X639ca278"), Some(0x639C_A278));
        assert_eq!(parse_hex_u32("0x0x1234"), None);
        assert_eq!(parse_hex_u32(""), None);

        // Verify streaming sha256_resume across 1-block and 2-block padding boundaries.
        let mut init = [
            0x6a09e667u32, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
            0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
        ];
        let prefix = [0x36u8; 64];
        sha256_compress(&mut init, &prefix);
        for len in [0usize, 1, 55, 56, 63, 64, 119, 120, 128] {
            let msg: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(31)).collect();
            let mut full = prefix.to_vec();
            full.extend_from_slice(&msg);
            let expected: [u8; 32] = Sha256::digest(&full).into();
            assert_eq!(sha256_resume(init, &msg), expected, "len={len}");
        }
    }

    #[test]
    fn joaat_is_case_insensitive_and_color_normalization_is_stable() {
        assert_eq!(joaat("CollectibleCardsNarcosHefferSilver"), 0x45C6_14ED);
        assert_eq!(joaat("A"), joaat("a"));
        assert_eq!(joaat(""), 0);
        assert_eq!(normalize_card_color(" Standard "), "");
        assert_eq!(normalize_card_color(""), "");
        assert_eq!(normalize_card_color("GOLD"), "gold");
        assert_eq!(normalize_card_color("Deep Red"), "deepred");
        assert_eq!(normalize_card_color("maroon"), "deepred");
        assert_eq!(normalize_card_color("rainbow"), "");
    }

    #[test]
    fn sha256_hex_matches_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn pkcs7_unpad_rejects_empty_unaligned_and_inconsistent_blocks() {
        assert!(pkcs7_unpad(&[]).is_none());
        assert!(pkcs7_unpad(&[1u8; 15]).is_none());
        assert!(pkcs7_unpad(&[0u8; 16]).is_none());
        let mut bad_len = [1u8; 16];
        bad_len[15] = 17;
        assert!(pkcs7_unpad(&bad_len).is_none());
        let mut bad_bytes = [1u8; 16];
        bad_bytes[14] = 3;
        bad_bytes[15] = 2;
        assert!(pkcs7_unpad(&bad_bytes).is_none());
        assert_eq!(pkcs7_unpad(&[9u8; 16]).unwrap(), &[9u8; 7]);
    }

    #[test]
    fn parse_params_rejects_missing_or_malformed_fields() {
        let key = "00".repeat(32);
        let counter = "11".repeat(16);
        let good = format!(
            "SAVE_KEY = bytes.fromhex(\"{key}\")\n\
             INITIAL_COUNTER = bytes.fromhex(\"{counter}\")\n\
             INNER_STATE = (0x1, 0x2, 0x3, 0x4, 0x5, 0x6, 0x7, 0x8)\n\
             OUTER_STATE = (0x9, 0xa, 0xb, 0xc, 0xd, 0xe, 0xf, 0x10)\n"
        );
        assert!(parse_params("").is_err());
        assert!(parse_params(&good.replace("SAVE_KEY", "OTHER_KEY")).is_err());
        assert!(parse_params(&good.replace(&key, &"0".repeat(62))).is_err());
        assert!(parse_params(&good.replace(&key, &format!("0g{}", "0".repeat(62)))).is_err());
        assert!(parse_params(&good.replace("0x8)", "0x8")).is_err());
        assert!(parse_params(&good.replace("OUTER_STATE", "OUTER_OTHER")).is_err());
    }

    #[test]
    fn downstream_bridge_parsers_skip_invalid_rows() {
        assert!(parse_weapon_kits(br#"[{"id":"missing-hash"}]"#).is_empty());
        assert!(parse_weapon_kits(br#"[{"id":"unique-weapon-002","kitHash":"zzzz"}]"#).is_empty());
        assert!(parse_weapon_kits(br#"{"not":"an array"}"#).is_empty());
        assert_eq!(
            parse_weapon_kits(br#"[{"id":"weapon-pickup-001","kitHash":"0000000A"},{"id":"unique-weapon-002","kitHash":"0000000B"}]"#),
            vec![
                (10, "weapon-pickup-001".to_string()),
                (11, "unique-weapon-002".to_string()),
            ]
        );
        assert_eq!(
            parse_card_map(br#"{"cards":{"0000000a":{"wx":1.0,"wy":2.0},"0000000b":{"wx":null,"wy":2.0},"nothex":{"wx":1.0,"wy":2.0}}}"#),
            vec![(10, 1.0, 2.0)]
        );
        assert!(parse_card_map(br#"{"cards":[]}"#).is_empty());
    }

    #[test]
    fn save_collectible_decryption_rejects_short_and_bad_magic_buffers() {
        let params = test_crypto_params();
        assert!(read_save_collectibles(&params, &[]).is_err());
        assert!(read_save_collectibles(&params, b"ASAV").is_err());
        let mut header = vec![0u8; HDR_LEN];
        header[..4].copy_from_slice(b"NOPE");
        assert!(read_save_collectibles(&params, &header).is_err());
    }

    #[test]
    fn save_summary_counts_sets_and_matched_pins() {
        let mut dec = DecodedSaveCollectibles::default();
        dec.completion_pct = 49.5;
        dec.discovery_found.extend([1, 2, 3]);
        dec.gang_cleared.extend([10, 20]);
        dec.discovered_vehicles.insert(99);
        let s = dec.summary(123);
        assert_eq!(s.completion_pct, 49.5);
        assert_eq!(s.discovery_count, 3);
        assert_eq!(s.gang_cleared_count, 2);
        assert_eq!(s.discovered_vehicles_count, 1);
        assert_eq!(s.matched_pins, 123);
    }

    #[test]
    fn extract_save_sections_decodes_randy_wishlist_stats_and_script_fence_sold() {
        let locked: Value = serde_json::json!({
            "CodeSaveBlocks": [],
            "ScriptSaveBlocks": []
        });
        let w0 = extract_save_sections(&locked, 10.0).wishlist;
        assert!(!w0.unlocked && !w0.completed && w0.delivered_models.is_empty());

        let partial: Value = serde_json::json!({
            "CodeSaveBlocks": [{
                "$0x0635cbd9": {
                    "$0x50983a95": [0x88b7a27fu64, 0x3a9437fcu64],
                    "$0x592f1d24": [0u64, 0xdd245b9cu64],
                    "$0xe93457ea": [0xdcf9647du64, 0x17a0e182u64, 0xc71dbe0eu64],
                    "$0x456ae73c": {
                        "$0x92f37a48": [0, 0],
                        "$0x4d20ff5b": [0, 0],
                        "$0x46be9d78": [0, 1],
                        "$0x450ce2f0": [1, 0]
                    }
                }
            }],
            "ScriptSaveBlocks": [{
                "$0x24d043f2": {
                    "$0xdd2f5bec": {
                        "$0x45a134ec": {
                            "$0x46223446": [
                                { "$0xd2a6db1e": 0xe2db_600c_92ac_9f01u64 },
                                { "$0xd2a6db1e": 0x2e0b_7176_d197_8a5cu64 },
                                { "$0xd2a6db1e": 0x1234_5678u64 }
                            ]
                        }
                    }
                }
            }]
        });
        let w1 = extract_save_sections(&partial, 55.0).wishlist;
        assert!(w1.unlocked && !w1.completed);
        assert!(w1.delivered_models.contains("zorrusso"));
        assert!(w1.delivered_models.contains("dubsta"));
        assert_eq!(w1.delivered_models.len(), 2);

        let completed: Value = serde_json::json!({
            "CodeSaveBlocks": [{
                "$0x0635cbd9": {
                    "$0x50983a95": [0x88b7a27fu64],
                    "$0x592f1d24": [0u64],
                    "$0xe93457ea": [0x17a0e182u64],
                    "$0x456ae73c": {
                        "$0x92f37a48": [0],
                        "$0x4d20ff5b": [0],
                        "$0x46be9d78": [0],
                        "$0x450ce2f0": [1]
                    }
                }
            }],
            "ScriptSaveBlocks": []
        });
        let w2 = extract_save_sections(&completed, 80.0).wishlist;
        assert!(w2.completed);
    }

    #[test]
    fn randy_wishlist_edge_cases() {
        // ScriptFence sold vehicles decode even without CodeSaveBlocks.
        let no_code: Value = serde_json::json!({
            "ScriptSaveBlocks": [{
                "$0xdd2f5bec": {
                    "$0x46223446": {
                        "$data": [
                            { "$0xd2a6db1e": "0xfc18ef4cce88602d" },
                            { "$0xd2a6db1e": 999u64 },
                            { "$0xd2a6db1e": 0xffff_ffff_ffff_ffffu64 }
                        ]
                    }
                }
            }]
        });
        let w = extract_save_sections(&no_code, 20.0).wishlist;
        assert!(w.unlocked);
        assert_eq!(w.delivered_models, HashSet::from(["italirsx".to_string()]));
        assert!(!w.completed);

        // Missing blocks, empty list, and malformed entries stay empty.
        for doc in [
            serde_json::json!({}),
            serde_json::json!({"ScriptSaveBlocks": [{"$0xdd2f5bec": {"$0x46223446": []}}]}),
            serde_json::json!({"ScriptSaveBlocks": [{"$0xdd2f5bec": {}}]}),
            serde_json::json!({"ScriptSaveBlocks": "bad"}),
        ] {
            let w = extract_save_sections(&doc, 0.0).wishlist;
            assert!(!w.unlocked && !w.completed && w.delivered_models.is_empty());
        }

        // HighestMedal rows with non-zero item ids do not unlock/complete;
        // Delivery Day finale (com_show_trailer) completes as well as ao_show_l_exp.
        let wrong_item: Value = serde_json::json!({
            "CodeSaveBlocks": [{
                "$0x0635cbd9": {
                    "$0x50983a95": [0x88b7a27fu64, 0x88b7a27fu64],
                    "$0x592f1d24": [5u64, 0u64],
                    "$0xe93457ea": [0xdcf9647du64, 0x17a0e182u64],
                    "$0x456ae73c": {
                        "$0x92f37a48": [0, 0],
                        "$0x4d20ff5b": [0, 0],
                        "$0x46be9d78": [0, 1],
                        "$0x450ce2f0": [1, 1]
                    }
                }
            }]
        });
        let w = extract_save_sections(&wrong_item, 30.0).wishlist;
        assert!(!w.unlocked, "item id 5 must not unlock Clonin' Keys");
        assert!(!w.completed, "item id 5 must not complete Wish List");

        let delivery_day: Value = serde_json::json!({
            "CodeSaveBlocks": [{
                "$0x0635cbd9": {
                    "$0x50983a95": [0x88b7a27fu64],
                    "$0x592f1d24": [0u64],
                    "$0xe93457ea": [0x69804b7du64],
                    "$0x456ae73c": {
                        "$0x92f37a48": [0],
                        "$0x4d20ff5b": [0],
                        "$0x46be9d78": [0],
                        "$0x450ce2f0": [1]
                    }
                }
            }]
        });
        assert!(extract_save_sections(&delivery_day, 90.0).wishlist.completed);
    }

    #[test]
    #[ignore = "needs a real save; set GTAVIMAP_PROBE_CACHE and GTAVIMAP_PROBE_SAVE_DIR"]
    fn probe_real_local_autosave() {
        let client = std::sync::Arc::new(HttpClient::new().expect("http"));
        let cache = std::path::PathBuf::from(
            std::env::var_os("GTAVIMAP_PROBE_CACHE")
                .expect("set GTAVIMAP_PROBE_CACHE to the app's cache folder"),
        );
        let params = load_crypto_params(&client, &cache).expect("params");
        let save_root = std::path::PathBuf::from(
            std::env::var_os("GTAVIMAP_PROBE_SAVE_DIR").expect(
                "set GTAVIMAP_PROBE_SAVE_DIR to the runner's ...\\saves\\0009000000000001\\00000000-0000-0000-0000-00007952987a folder",
            ),
        );
        let mut newest: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
        for slot in fs::read_dir(&save_root).unwrap().flatten() {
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
        let bridge = SaveBridge::build(&client, &cache, &map_data.markers, &map_data.categories, false);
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

    #[test]
    fn streaming_save_parser_matches_value_extractor() {
        let doc: Value = serde_json::json!({
            "CodeSaveBlocks": [
                {"$0x7a47cb05": {"$0x940e954d": {"$0xe7c7e525": [
                    {"$0x56df0684": 0x80680, "$0xacec22be": {"$data": "0xffe1c6ce"}},
                    {"$0x56df0684": 0x3e, "$0xacec22be": {"$data": "0x11111111"}}
                ]}}},
                {"$0x7a47cb05": {"$0xdee848ca": {"$0xb411fa7e": [
                    {"$0x03ba57ab": 0x22222222u32, "$0x943db143": 0x8be}
                ]}}},
                {"$0x7a47cb05": {"$0xdbf71c51": {"$0x1b02caf4": [
                    {"$0x53786a88": 3,
                     "$0x872289a1": {"$content": "int_array", "$data": [0x44444444u32, 0x55555555u32]},
                     "$0x4b621302": {"$content": "int_array", "$data": [1, 0]}}
                ]}}},
                {"$0x7a47cb05": {"$0xe4fcc5fa": {
                    "$0xbc515b02": {
                        "$0x2c99b768": {"$data": [0x12345678u32]},
                        "$0xcab27d5f": {"$data": [1]}
                    }
                }}},
                {"$0x7a47cb05": {"$0x0635cbd9": {
                    "$0x50983a95": [0x88b7a27fu32, 0x3cc7fbb1u32],
                    "$0x592f1d24": [0u32, 0x11111111u32],
                    "$0xe93457ea": [0xdcf9647du32, 0x5b5eeffeu32],
                    "$0xdeadbeef": [1, 2, 3],
                    "$0x00000001": {
                        "$0x92f37a48": {"$content": "int_array", "$data": [0u32, 1u32]},
                        "$0x4d20ff5b": {"$content": "int_array", "$data": [0u32, 1u32]},
                        "$0x46be9d78": {"$content": "int_array", "$data": [0u32, 1u32]},
                        "$0x450ce2f0": {"$content": "int_array", "$data": [1, 1]}
                    }
                }}}
            ],
            "ScriptSaveBlocks": [
                {"$0x24d043f2": {"$0xdd2f5bec": {"$0x45a134ec": {
                    "$0x46223446": [
                        {"$0xd2a6db1e": 0xe2db_600c_92ac_9f01u64},
                        {"$0xd2a6db1e": "0x2e0b7176d1978a5c"}
                    ]
                }}}}
            ]
        });
        let body = serde_json::to_vec(&doc).unwrap();
        assert!(body.starts_with(BODY_MAGIC));
        let mut jsav = body;
        jsav.resize(jsav.len() + 32, 0);
        let params = test_crypto_params();
        let raw = build_test_save(&params, &jsav, true);
        let streamed = read_save_collectibles(&params, &raw).unwrap();
        let expected = extract_save_sections(&doc, streamed.completion_pct);
        assert_eq!(streamed.completion_pct, 42.0);
        assert_eq!(streamed.unique_found, expected.unique_found);
        assert_eq!(streamed.infinite_found, expected.infinite_found);
        assert_eq!(streamed.robbed, expected.robbed);
        assert_eq!(streamed.stunts_done, expected.stunts_done);
        assert_eq!(streamed.gang_cleared, expected.gang_cleared);
        assert_eq!(streamed.discovered_vehicles, expected.discovered_vehicles);
        assert_eq!(streamed.discovery_found, expected.discovery_found);
        assert_eq!(streamed.wishlist, expected.wishlist);
        assert_eq!(streamed.wishlist.delivered_models, HashSet::from(["zorrusso".to_string(), "dubsta".to_string()]));
    }
}
