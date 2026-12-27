//! Multi-token, field-weighted sidebar search with deterministic tie-breaking
//! (Robertson et al. BM25F field weighting; Algolia/Meilisearch ordered rules),
//! guarded 1-typo fallback, and match-reason snippets.

use std::cmp::Ordering;
use std::collections::HashSet;

use crate::data::MapData;

pub const MAX_MARKER_RESULTS: usize = 120;
const MIN_TYPO_TOKEN_LEN: usize = 5;
const TYPO_FALLBACK_THRESHOLD: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchSource {
    Name,
    Category,
    Area,
    Desc,
    Money,
    SpawnMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkerHit {
    pub idx: usize,
    pub source: MatchSource,
    /// Short explanation when matched outside `name`/`category` (area or desc snippet).
    pub hint: String,
    pub typo: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SearchResults {
    pub categories: Vec<usize>,
    pub markers: Vec<MarkerHit>,
    pub total_markers: usize,
    pub hidden_found_markers: usize,
    pub used_typo_fallback: bool,
}

pub fn cmp_ascii_ci(a: &str, b: &str) -> Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

fn is_money_token(tok: &str) -> bool {
    matches!(tok, "money" | "cash" | "$")
}

/// Match quality of `tok` (already lowercased) inside `hay`:
/// - `0`: exact full-field match
/// - `1`: prefix at byte 0
/// - `2`: word-boundary prefix (preceded by non-alphanumeric)
/// - `3`: substring inside a word
fn field_match_tier(hay: &str, tok: &str) -> Option<u8> {
    if tok.is_empty() || hay.is_empty() {
        return None;
    }
    if tok.is_ascii() {
        let h = hay.as_bytes();
        let n = tok.as_bytes();
        if h.len() < n.len() {
            return None;
        }
        if h.len() == n.len() && h.eq_ignore_ascii_case(n) {
            return Some(0);
        }
        if h[..n.len()].eq_ignore_ascii_case(n) {
            return Some(1);
        }
        let mut best: Option<u8> = None;
        for i in 1..=h.len() - n.len() {
            if h[i..i + n.len()].eq_ignore_ascii_case(n) {
                if !h[i - 1].is_ascii_alphanumeric() {
                    return Some(2);
                }
                best = Some(3);
            }
        }
        return best;
    }
    let low = hay.to_lowercase();
    if low == tok {
        return Some(0);
    }
    if low.starts_with(tok) {
        return Some(1);
    }
    let mut best: Option<u8> = None;
    for (idx, _) in low.match_indices(tok) {
        let boundary = low[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        if boundary {
            return Some(2);
        }
        best = Some(3);
    }
    best
}

fn is_typo_eligible(tok: &str) -> bool {
    tok.len() >= MIN_TYPO_TOKEN_LEN && tok.bytes().all(|b| b.is_ascii_alphabetic())
}

/// True when ASCII `a` and `b` are within Damerau-Levenshtein distance 1
/// (substitution, single insertion/deletion, or adjacent transposition),
/// with the first character required to match (`prefix_length = 1`).
fn dl1_same_first_ascii_ci(a: &[u8], b: &[u8]) -> bool {
    let (la, lb) = (a.len(), b.len());
    if la == 0 || lb == 0 || la.abs_diff(lb) > 1 {
        return false;
    }
    if !a[0].eq_ignore_ascii_case(&b[0]) {
        return false;
    }
    let mut i = 1;
    let common = la.min(lb);
    while i < common && a[i].eq_ignore_ascii_case(&b[i]) {
        i += 1;
    }
    if i == common {
        return true; // exact or 1 trailing char difference
    }
    if la == lb {
        // Substitution at `i`, or adjacent transposition of `(i, i + 1)`.
        if a[i + 1..].eq_ignore_ascii_case(&b[i + 1..]) {
            return true;
        }
        i + 1 < la
            && a[i].eq_ignore_ascii_case(&b[i + 1])
            && a[i + 1].eq_ignore_ascii_case(&b[i])
            && a[i + 2..].eq_ignore_ascii_case(&b[i + 2..])
    } else if la < lb {
        a[i..].eq_ignore_ascii_case(&b[i + 1..])
    } else {
        a[i + 1..].eq_ignore_ascii_case(&b[i..])
    }
}

/// True if any alphanumeric word in `hay` (or its token-length prefix, so
/// `"flamigno"` matches `"flamingos"`) is within 1 Damerau-Levenshtein edit of `tok`.
fn field_typo_match(hay: &str, tok: &str) -> bool {
    if !is_typo_eligible(tok) || hay.is_empty() {
        return false;
    }
    let nb = tok.as_bytes();
    for word in hay.split(|c: char| !c.is_ascii_alphanumeric()) {
        let wb = word.as_bytes();
        if wb.len() + 1 < nb.len() || !wb.first().is_some_and(|b| b.eq_ignore_ascii_case(&nb[0])) {
            continue;
        }
        if dl1_same_first_ascii_ci(wb, nb) {
            return true;
        }
        if wb.len() > nb.len() {
            if dl1_same_first_ascii_ci(&wb[..nb.len()], nb)
                || (wb.len() > nb.len() + 1 && dl1_same_first_ascii_ci(&wb[..nb.len() + 1], nb))
            {
                return true;
            }
        }
    }
    false
}

/// Extract a short single-line excerpt of `desc` centered around the first
/// matched query token so users can see why a description-only hit appeared.
pub fn desc_snippet(desc: &str, tokens: &[&str], max_chars: usize) -> String {
    if desc.is_empty() || max_chars < 8 {
        return String::new();
    }
    let clean: String = desc
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if clean.is_empty() {
        return String::new();
    }
    let low = clean.to_lowercase();
    let hit_byte = tokens
        .iter()
        .filter_map(|t| low.find(t))
        .min()
        .unwrap_or(0);
    let chars: Vec<(usize, char)> = clean.char_indices().collect();
    let hit_char = chars
        .iter()
        .position(|&(bi, _)| bi >= hit_byte)
        .unwrap_or(0);
    if chars.len() <= max_chars {
        return clean;
    }
    let half = max_chars / 3;
    let mut start = hit_char.saturating_sub(half);
    let mut end = (start + max_chars).min(chars.len());
    if end == chars.len() {
        start = end.saturating_sub(max_chars);
    }
    // Snap start forward to a word boundary when truncating the beginning.
    if start > 0 {
        if let Some(sp) = (start..hit_char.min(start + 10)).find(|&i| chars[i].1 == ' ') {
            start = (sp + 1).min(hit_char);
        }
    }
    // Snap end backward to a word boundary when truncating the tail.
    if end < chars.len() {
        if let Some(sp) = (hit_char.saturating_add(1)..end).rev().find(|&i| chars[i].1 == ' ') {
            if sp > start + 8 {
                end = sp;
            }
        }
    }
    let start_b = chars[start].0;
    let end_b = if end < chars.len() { chars[end].0 } else { clean.len() };
    let mut out = String::with_capacity(max_chars + 4);
    if start > 0 {
        out.push('…');
    }
    out.push_str(clean[start_b..end_b].trim());
    if end < chars.len() {
        out.push('…');
    }
    out
}

fn score_category(
    cat: &crate::data::Category,
    tokens: &[&str],
    allow_typo: bool,
) -> Option<(bool, u8, u16)> {
    let mut used_typo = false;
    let mut max_tier = 0u8;
    let mut sum_tier = 0u16;
    for &tok in tokens {
        let exact = field_match_tier(&cat.name, tok)
            .or_else(|| {
                if field_match_tier(&cat.group, tok).is_some() || (cat.pays_money && is_money_token(tok)) {
                    Some(4)
                } else if field_match_tier(cat.reward, tok).is_some()
                    || field_match_tier(cat.unlock_note, tok).is_some()
                {
                    Some(5)
                } else {
                    None
                }
            });
        let tier = if let Some(t) = exact {
            t
        } else if allow_typo && (field_typo_match(&cat.name, tok) || field_typo_match(&cat.group, tok)) {
            used_typo = true;
            3
        } else {
            return None;
        };
        max_tier = max_tier.max(tier);
        sum_tier += u16::from(tier);
    }
    Some((used_typo, max_tier, sum_tier))
}

fn score_marker<'a>(
    data: &MapData,
    mi: usize,
    tokens: &[&'a str],
    allow_typo: bool,
) -> Option<(bool, u8, u16, MatchSource, Option<&'a str>)> {
    let m = &data.markers[mi];
    let cat = &data.categories[m.cat_idx];
    let mut used_typo = false;
    let mut max_tier = 0u8;
    let mut sum_tier = 0u16;
    let mut worst_source = MatchSource::Name;
    let mut desc_tok: Option<&'a str> = None;

    for &tok in tokens {
        let exact = if let Some(t) = field_match_tier(&m.name, tok) {
            Some((t, MatchSource::Name))
        } else if field_match_tier(&cat.name, tok).is_some() {
            Some((4, MatchSource::Category))
        } else if field_match_tier(&m.area, tok).is_some() {
            Some((4, MatchSource::Area))
        } else if tokens.len() > 1 && field_match_tier(&cat.group, tok).is_some() {
            Some((5, MatchSource::Category))
        } else if m.pays_money && is_money_token(tok) {
            Some((5, MatchSource::Money))
        } else if field_match_tier(m.spawn_mode.search_text(), tok).is_some() {
            Some((5, MatchSource::SpawnMode))
        } else if field_match_tier(&m.desc, tok).is_some() {
            if desc_tok.is_none() {
                desc_tok = Some(tok);
            }
            Some((6, MatchSource::Desc))
        } else {
            None
        };

        let (tier, src) = if let Some(hit) = exact {
            hit
        } else if allow_typo {
            if field_typo_match(&m.name, tok) {
                used_typo = true;
                (3, MatchSource::Name)
            } else if field_typo_match(&cat.name, tok) {
                used_typo = true;
                (4, MatchSource::Category)
            } else if field_typo_match(&m.area, tok) {
                used_typo = true;
                (4, MatchSource::Area)
            } else {
                return None;
            }
        } else {
            return None;
        };

        if tier >= max_tier {
            if tier > max_tier || matches!(worst_source, MatchSource::Name) {
                worst_source = src;
            }
            max_tier = tier;
        }
        sum_tier += u16::from(tier);
    }
    Some((used_typo, max_tier, sum_tier, worst_source, desc_tok))
}

/// Execute sidebar search across categories and markers.
pub fn run_search(
    data: &MapData,
    query: &str,
    found: &HashSet<String>,
    hide_found: bool,
    ref_xy: (f64, f64),
) -> SearchResults {
    let lowered = query.trim().to_lowercase();
    let tokens: Vec<&str> = lowered.split_whitespace().collect();
    if tokens.is_empty() {
        return SearchResults::default();
    }
    let has_typo_tok = tokens.iter().any(|t| is_typo_eligible(t));

    // 1. Categories: exact multi-token pass, optional typo fallback when empty.
    let mut cat_scored: Vec<(usize, bool, u8, u16)> = data
        .categories
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let (typo, mt, st) = score_category(c, &tokens, false)?;
            Some((i, typo, mt, st))
        })
        .collect();
    let mut used_typo_fallback = false;
    if cat_scored.is_empty() && has_typo_tok {
        cat_scored = data
            .categories
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let (typo, mt, st) = score_category(c, &tokens, true)?;
                Some((i, typo, mt, st))
            })
            .collect();
        if !cat_scored.is_empty() {
            used_typo_fallback = true;
        }
    }
    cat_scored.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| cmp_ascii_ci(&data.categories[a.0].name, &data.categories[b.0].name))
    });
    let categories: Vec<usize> = cat_scored.into_iter().map(|x| x.0).collect();

    // 2. Markers: exact multi-token pass, then guarded typo fallback when < 5 hits.
    struct ScoredMarker<'a> {
        idx: usize,
        typo: bool,
        max_tier: u8,
        sum_tier: u16,
        is_found: bool,
        d2: f64,
        source: MatchSource,
        desc_tok: Option<&'a str>,
    }
    let mut hidden_found_markers = 0usize;
    let mut scored: Vec<ScoredMarker<'_>> = Vec::new();
    let mut seen_exact: HashSet<usize> = HashSet::new();

    for i in 0..data.markers.len() {
        let Some((typo, max_tier, sum_tier, source, desc_tok)) =
            score_marker(data, i, &tokens, false)
        else {
            continue;
        };
        seen_exact.insert(i);
        let is_found = found.contains(&data.markers[i].key);
        let perm = crate::data::is_permanent_category(&data.categories[data.markers[i].cat_idx]);
        if hide_found && is_found && !perm {
            hidden_found_markers += 1;
            continue;
        }
        let dx = data.markers[i].game_x - ref_xy.0;
        let dy = data.markers[i].game_y - ref_xy.1;
        scored.push(ScoredMarker {
            idx: i,
            typo,
            max_tier,
            sum_tier,
            is_found,
            d2: dx * dx + dy * dy,
            source,
            desc_tok,
        });
    }

    if scored.len() + hidden_found_markers < TYPO_FALLBACK_THRESHOLD && has_typo_tok {
        let before = scored.len();
        for i in 0..data.markers.len() {
            if seen_exact.contains(&i) {
                continue;
            }
            let Some((typo, max_tier, sum_tier, source, desc_tok)) =
                score_marker(data, i, &tokens, true)
            else {
                continue;
            };
            let is_found = found.contains(&data.markers[i].key);
            let perm =
                crate::data::is_permanent_category(&data.categories[data.markers[i].cat_idx]);
            if hide_found && is_found && !perm {
                hidden_found_markers += 1;
                continue;
            }
            let dx = data.markers[i].game_x - ref_xy.0;
            let dy = data.markers[i].game_y - ref_xy.1;
            scored.push(ScoredMarker {
                idx: i,
                typo,
                max_tier,
                sum_tier,
                is_found,
                d2: dx * dx + dy * dy,
                source,
                desc_tok,
            });
        }
        if scored.len() > before {
            used_typo_fallback = true;
        }
    }

    scored.sort_by(|a, b| {
        a.typo
            .cmp(&b.typo)
            .then_with(|| a.max_tier.cmp(&b.max_tier))
            .then_with(|| a.sum_tier.cmp(&b.sum_tier))
            .then_with(|| a.is_found.cmp(&b.is_found))
            .then_with(|| a.d2.total_cmp(&b.d2))
            .then_with(|| cmp_ascii_ci(&data.markers[a.idx].name, &data.markers[b.idx].name))
    });

    let total_markers = scored.len();
    let markers: Vec<MarkerHit> = scored
        .into_iter()
        .take(MAX_MARKER_RESULTS)
        .map(|s| {
            let m = &data.markers[s.idx];
            let hint = match s.source {
                MatchSource::Area if !m.area.is_empty() => m.area.clone(),
                MatchSource::SpawnMode => m.spawn_mode.short_tag().to_string(),
                MatchSource::Desc => {
                    if let Some(tok) = s.desc_tok {
                        desc_snippet(&m.desc, &[tok], 42)
                    } else {
                        desc_snippet(&m.desc, &tokens, 42)
                    }
                }
                _ => m.spawn_mode.short_tag().to_string(),
            };
            MarkerHit {
                idx: s.idx,
                source: s.source,
                hint,
                typo: s.typo,
            }
        })
        .collect();

    SearchResults {
        categories,
        markers,
        total_markers,
        hidden_found_markers,
        used_typo_fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::{Category, Marker};

    fn cat(key: &str, name: &str, group: &str, pays_money: bool) -> Category {
        Category {
            key: key.into(),
            name: name.into(),
            group: group.into(),
            collectible: group == "Collectibles",
            pays_money,
            reward: "",
            unlock_note: "",
            color_rgb: 0,
            marker_indices: Vec::new(),
        }
    }

    fn mk(key: &str, name: &str, cat_idx: usize, area: &str, desc: &str, x: f64, y: f64) -> Marker {
        Marker {
            key: key.into(),
            name: name.into(),
            cat_idx,
            u: 0.5,
            v: 0.5,
            game_x: x,
            game_y: y,
            area: area.into(),
            desc: desc.into(),
            screenshot: String::new(),
            pays_money: false,
            rng_warning: false,
            spawn_mode: crate::data::SpawnMode::Any,
        }
    }

    #[test]
    fn search_matches_solo_and_duo_spawn_modes_without_cross_matching() {
        let mut solo = mk("s1", "Couch Trap", 0, "", "", 0.0, 0.0);
        solo.spawn_mode = crate::data::SpawnMode::SoloOnly;
        let mut duo = mk("d1", "Bridge Jumpers", 0, "", "", 10.0, 0.0);
        duo.spawn_mode = crate::data::SpawnMode::DuoOnly;
        let data = MapData {
            categories: vec![cat("event", "Random events", "Activities", false)],
            markers: vec![solo, duo],
            ..Default::default()
        };
        let empty = HashSet::new();
        let res_solo = run_search(&data, "solo", &empty, false, (0.0, 0.0));
        assert_eq!(res_solo.markers.len(), 1);
        assert_eq!(res_solo.markers[0].idx, 0);
        assert_eq!(res_solo.markers[0].hint, "Solo");
        // "partner" must only match DuoOnly, never SoloOnly.
        let res_partner = run_search(&data, "partner", &empty, false, (0.0, 0.0));
        assert_eq!(res_partner.markers.len(), 1);
        assert_eq!(res_partner.markers[0].idx, 1);
        assert_eq!(res_partner.markers[0].hint, "Duo");
    }

    #[test]
    fn title_matches_always_outrank_description_matches_and_tiebreak_by_unfound_then_distance() {
        let data = MapData {
            categories: vec![
                cat("magazine", "Magazines, books and comics", "Collectibles", false),
                cat("package", "Hidden packages", "Collectibles", true),
                cat("flamingo", "Cocaine flamingos", "Collectibles", true),
            ],
            markers: vec![
                // Desc-only match starting with "1" (previously ranked #1 alphabetically!)
                mk("mag1", "11:59 2", 0, "Vice City", "A black safe box and cocaine are also here.", 10.0, 0.0),
                // Word-boundary match in title
                mk("bag", "Bag of Cocaine", 1, "Vice Beach", "", 20.0, 0.0),
                // Prefix match in title (farther, unfound)
                mk("c_far", "Cocaine ($600, bedroom)", 1, "Downtown", "", 500.0, 0.0),
                // Prefix match in title (closer, unfound)
                mk("c_near", "Cocaine (abandoned boat)", 1, "Keys", "", 50.0, 0.0),
                // Exact match in title (found -> demoted behind unfound exact, ahead of prefix)
                mk("c_exact", "cocaine", 1, "Port", "", 100.0, 0.0),
                // Prefix match in title (found -> behind unfound prefix)
                mk("c_found", "Cocaine Stash", 1, "Port", "", 5.0, 0.0),
            ],
            ..MapData::default()
        };
        let found = HashSet::from(["c_found".to_string()]);
        let res = run_search(&data, "cocaine", &found, false, (0.0, 0.0));
        assert_eq!(res.categories, vec![2]);
        let keys: Vec<&str> = res.markers.iter().map(|h| data.markers[h.idx].key.as_str()).collect();
        assert_eq!(keys, vec!["c_exact", "c_near", "c_far", "c_found", "bag", "mag1"]);
        // Desc-only match carries a snippet explaining why it appeared.
        assert_eq!(res.markers.last().unwrap().source, MatchSource::Desc);
        assert!(res.markers.last().unwrap().hint.contains("cocaine"));
        assert!(!res.used_typo_fallback);
    }

    #[test]
    fn multi_token_cross_field_hide_found_and_guarded_typo_fallback() {
        let data = MapData {
            categories: vec![
                cat("flamingo", "Cocaine flamingos", "Collectibles", true),
                cat("card", "Collectible cards", "Collectibles", true),
            ],
            markers: vec![
                mk("m1", "Cocaine (abandoned boat)", 0, "Vice Beach", "Near the pier", 10.0, 0.0),
                mk("m2", "Lexi Campbell Gold", 1, "Little Haiti", "Behind the shop", 20.0, 0.0),
                mk("m3", "11:59 2", 1, "Vice City", "A black safe box and cocaine are also here.", 5.0, 0.0),
            ],
            ..MapData::default()
        };
        // Cross-field multi-token query: name + area.
        let r = run_search(&data, "gold haiti", &HashSet::new(), false, (0.0, 0.0));
        assert_eq!(r.markers.len(), 1);
        assert_eq!(data.markers[r.markers[0].idx].key, "m2");
        assert_eq!(r.markers[0].source, MatchSource::Area);
        assert_eq!(r.markers[0].hint, "Little Haiti");

        // Hide Found filters out found collectibles and reports hidden_found_markers,
        // while keeping permanent categories (e.g. Places/shops) visible just like the map.
        let found = HashSet::from(["m1".to_string()]);
        let r_hide = run_search(&data, "cocaine boat", &found, true, (0.0, 0.0));
        assert!(r_hide.markers.is_empty());
        assert_eq!(r_hide.hidden_found_markers, 1);

        let mut perm_data = MapData {
            categories: vec![cat("shop", "Shops", "Places", false)],
            markers: vec![mk("s1", "Vice Shop", 0, "Vice City", "", 10.0, 0.0)],
            ..MapData::default()
        };
        let r_perm = run_search(&perm_data, "vice shop", &HashSet::from(["s1".to_string()]), true, (0.0, 0.0));
        assert_eq!(r_perm.markers.len(), 1);
        assert_eq!(r_perm.hidden_found_markers, 0);
        perm_data.categories.clear();

        // Guarded 1-typo fallback works for >=5-char alpha tokens with matching first char...
        let r_typo = run_search(&data, "flamigno", &HashSet::new(), false, (0.0, 0.0));
        assert_eq!(r_typo.categories, vec![0]);
        assert!(r_typo.used_typo_fallback);
        assert!(r_typo.markers.iter().any(|h| data.markers[h.idx].key == "m1" && h.typo));

        // ...and does NOT trigger on short (<5), numeric, or wrong-first-letter tokens.
        assert!(run_search(&data, "gld", &HashSet::new(), false, (0.0, 0.0)).markers.is_empty());
        assert!(run_search(&data, "11:58", &HashSet::new(), false, (0.0, 0.0)).markers.is_empty());
        assert!(run_search(&data, "xlamingo", &HashSet::new(), false, (0.0, 0.0)).categories.is_empty());
    }

    #[test]
    fn dl1_and_desc_snippet_handle_all_edit_kinds_and_utf8_boundaries() {
        assert!(dl1_same_first_ascii_ci(b"cocaine", b"cocane"));   // deletion
        assert!(dl1_same_first_ascii_ci(b"cocaine", b"cocainee")); // insertion
        assert!(dl1_same_first_ascii_ci(b"cocaine", b"cocaini"));  // substitution
        assert!(dl1_same_first_ascii_ci(b"flamingo", b"flamigno")); // transposition
        assert!(!dl1_same_first_ascii_ci(b"cocaine", b"cokane"));  // distance 2
        assert!(!dl1_same_first_ascii_ci(b"cocaine", b"xocaine")); // first-char mismatch

        let s = desc_snippet(
            "Walk past the café entrance and look behind the crate for the cocaine brick tucked under the stairs.",
            &["cocaine"],
            36,
        );
        assert!(s.contains("cocaine"), "{s}");
        assert!(s.starts_with('…') && s.ends_with('…'), "{s}");
    }

    #[test]
    fn real_corpus_cocaine_ranking_and_latency() {
        let dir = std::path::Path::new("cache/data/open_gta6/data");
        let (Ok(cats_raw), Ok(locs_raw)) = (
            std::fs::read_to_string(dir.join("categories.json")),
            std::fs::read_to_string(dir.join("locations.json")),
        ) else {
            return;
        };
        let cv: serde_json::Value = serde_json::from_str(&cats_raw).expect("valid categories.json");
        let lv: serde_json::Value = serde_json::from_str(&locs_raw).expect("valid locations.json");
        let mut categories = Vec::new();
        let mut cat_by_key = std::collections::HashMap::new();
        for c in cv["kinds"].as_array().unwrap() {
            let key = c["key"].as_str().unwrap_or("").to_string();
            let name = c["name"].as_str().unwrap_or("").to_string();
            let group = c["group"].as_str().unwrap_or("").to_string();
            cat_by_key.insert(key.clone(), categories.len());
            categories.push(cat(&key, &name, &group, false));
        }
        let mut markers = Vec::new();
        for loc in lv.as_array().unwrap() {
            let kind = loc["kind"].as_str().unwrap_or("");
            let ci = *cat_by_key.entry(kind.to_string()).or_insert_with(|| {
                let idx = categories.len();
                categories.push(cat(kind, kind, "Other", false));
                idx
            });
            markers.push(mk(
                loc["id"].as_str().unwrap_or(""),
                loc["name"].as_str().unwrap_or(""),
                ci,
                loc["area"].as_str().unwrap_or(""),
                loc["description"].as_str().unwrap_or(""),
                loc["x"].as_f64().unwrap_or(0.0),
                loc["y"].as_f64().unwrap_or(0.0),
            ));
        }
        let data = MapData { categories, markers, ..MapData::default() };
        let t0 = std::time::Instant::now();
        let r = run_search(&data, "cocaine", &HashSet::new(), false, (-1238.0, -2600.0));
        let dt = t0.elapsed();
        assert_eq!(data.categories[r.categories[0]].name, "Cocaine flamingos");
        assert_eq!(r.markers[0].source, MatchSource::Name);
        assert!(data.markers[r.markers[0].idx].name.to_ascii_lowercase().contains("cocaine"));
        assert!(!r.markers.iter().take(50).any(|h| data.markers[h.idx].name == "11:59 2"));
        let rt = run_search(&data, "cocane", &HashSet::new(), false, (-1238.0, -2600.0));
        assert!(rt.used_typo_fallback);
        assert!(rt.categories.iter().any(|&ci| data.categories[ci].name == "Cocaine flamingos"));
        assert!(!rt.markers.is_empty());
        let rm = run_search(&data, "cocaine boat", &HashSet::new(), false, (-1238.0, -2600.0));
        assert!(!rm.markers.is_empty());
        assert!(!rm.used_typo_fallback);
        assert!(dt.as_millis() < 150, "debug search took {dt:?}");
    }
}
