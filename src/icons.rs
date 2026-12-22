//! Category marker icons from LootGoblinTracker (https://github.com/Matotoru/LootGoblinTracker),
//! pre-rasterized from its inline SVGs into `assets/icons.webp`: row = icon, columns = 16/20/24 px
//! in 24 px cells.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::OnceLock;

use crate::data::FoundIconStyle;

const CELL: usize = 24;
pub const SIZES: [usize; 3] = [16, 20, 24];

/// Hidden `new_icons` setting from progress.json: false keeps the older atlas,
/// true draws the current LootGoblinTracker atlas. Set once at startup.
static NEW_ICONS: AtomicBool = AtomicBool::new(false);
static FOUND_ICON_STYLE: AtomicU8 = AtomicU8::new(FoundIconStyle::Mixed as u8);

pub fn set_new_icons(on: bool) {
    NEW_ICONS.store(on, Ordering::Relaxed);
}

pub fn set_found_icon_style(style: FoundIconStyle) {
    FOUND_ICON_STYLE.store(style as u8, Ordering::Relaxed);
}

pub fn found_icon_style() -> FoundIconStyle {
    FoundIconStyle::from_u8(FOUND_ICON_STYLE.load(Ordering::Relaxed))
}

/// Atlas row for an Open GTA 6 Map category key (row order matches `assets/icons.webp`).
pub fn icon_row(cat_key: &str) -> usize {
    match cat_key {
        "flamingo" => 1,
        "card" => 2,
        "scoop" => 3,
        "waink" => 4,
        "magazine" => 5,
        "meditation" => 6,
        "underwater" => 7,
        "kenton" | "treasure" => 8,
        "playlist" => 9,
        "hoop" => 10,
        "range" | "bret" => 11,
        "stunt" => 12,
        "race" => 13,
        "drone" => 14,
        "arcade" => 15,
        "gang" => 16,
        "bank" => 17,
        "smash" => 18,
        "store" => 19,
        "fence" => 20,
        "kittylab" => 21,
        "loot" | "doubloon" => 22,
        "watch" => 23,
        "clothing" => 24,
        "easteregg" => 25,
        "package" => 26,
        "meteorite" => 27,
        "bottle" => 28,
        "bookswap" => 29,
        "mural" => 30,
        "streetart" => 31,
        "vehicle"
        | "vehicle-request"
        | "vehicle-request-randy"
        | "vehicle-request-moses"
        | "vehicle-request-wyman" => 32,
        "bridge" => 33,
        "knife" => 34,
        "basejump" => 35,
        "fishing" => 36,
        "hunting" => 37,
        "event" => 38,
        "safe" => 39,
        "towatm" => 40,
        "payday" => 41,
        "weapon" => 42,
        "safehouse" | "hotel" => 43,
        "shop" => 44,
        "food" => 45,
        "transport" => 46,
        "civic" => 47,
        "leisure" => 48,
        "nature" | "building" => 49,
        "weapon-unique" => 50,
        // Rows 51+ appended from LootGoblinTracker's current icons.js; the
        // `other-*` splits come from per-location `type` values (see
        // `split_subcategory`). `other-shipwreck` has no upstream icon yet
        // and keeps the generic star.
        "other-side-mission" => 51,
        "other-vice-city-portal" => 52,
        "other-wyman-car" => 53,
        "other-car-meet" => 54,
        "other-car-dealership" => 55,
        "other-armor-spawn" => 56,
        "other-clothing-souvenir" | "other-clothing-sportswear" => 57,
        "other-waink-noflusher" => 58,
        "vehicle-spawn" => 59,
        "gang-compound" => 60,
        "weapon-pickup" => 61,
        _ => 0, // generic landmark star
    }
}

struct Atlas {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

fn decode_atlas(bytes: &'static [u8]) -> Atlas {
    let mut dec = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).expect("icons atlas header");
    let (w, h) = dec.dimensions();
    let mut rgba = vec![0u8; dec.output_buffer_size().expect("icons atlas size")];
    dec.read_image(&mut rgba).expect("icons atlas decode");
    assert!(dec.has_alpha(), "icons atlas must be RGBA");
    Atlas { width: w as usize, height: h as usize, rgba }
}

fn atlas_for(new_icons: bool) -> &'static Atlas {
    static OLD_ATLAS: OnceLock<Atlas> = OnceLock::new();
    static NEW_ATLAS: OnceLock<Atlas> = OnceLock::new();
    if new_icons {
        NEW_ATLAS.get_or_init(|| decode_atlas(include_bytes!("../assets/icons.webp")))
    } else {
        OLD_ATLAS.get_or_init(|| decode_atlas(include_bytes!("../assets/icons-old.webp")))
    }
}

fn atlas() -> &'static Atlas {
    atlas_for(NEW_ICONS.load(Ordering::Relaxed))
}

/// Alpha-blend icon `row` at size index `size` (into `SIZES`) centered on (cx, cy) of a 0x00RRGGBB buffer.
pub fn blit(pixels: &mut [u32], width: usize, height: usize, row: usize, size: usize, cx: i32, cy: i32) {
    let a = atlas();
    if size >= SIZES.len()
        || (row + 1).saturating_mul(CELL) > a.height
        || (size + 1).saturating_mul(CELL) > a.width
        || pixels.len() < width.saturating_mul(height)
    {
        return;
    }
    let s = SIZES[size];
    let (x0, y0) = (cx.saturating_sub(s as i32 / 2), cy.saturating_sub(s as i32 / 2));
    for iy in 0..s {
        let y = y0 + iy as i32;
        if y < 0 || y as usize >= height {
            continue;
        }
        for ix in 0..s {
            let x = x0 + ix as i32;
            if x < 0 || x as usize >= width {
                continue;
            }
            let si = ((row * CELL + iy) * a.width + size * CELL + ix) * 4;
            let alpha = a.rgba[si + 3] as u32;
            if alpha == 0 {
                continue;
            }
            let di = y as usize * width + x as usize;
            let bg = pixels[di];
            let inv = 255 - alpha;
            let mix = |fg: u8, shift: u32| (fg as u32 * alpha + ((bg >> shift) & 0xFF) * inv) / 255;
            pixels[di] = (mix(a.rgba[si], 16) << 16) | (mix(a.rgba[si + 1], 8) << 8) | mix(a.rgba[si + 2], 0);
        }
    }
}

/// Alpha-blend icon `row` at size index `size` (into `SIZES`) centered on (cx, cy) of a 0x00RRGGBB buffer,
/// with a 2 px `outline` color following the icon's alpha silhouette (used for found pins).
pub fn blit_outlined(
    pixels: &mut [u32],
    width: usize,
    height: usize,
    row: usize,
    size: usize,
    cx: i32,
    cy: i32,
    outline: u32,
) {
    let a = atlas();
    if size >= SIZES.len()
        || (row + 1).saturating_mul(CELL) > a.height
        || (size + 1).saturating_mul(CELL) > a.width
        || pixels.len() < width.saturating_mul(height)
    {
        return;
    }
    const PAD: i32 = 2;
    let s = SIZES[size] as i32;
    let (x0, y0) = (cx.saturating_sub(s / 2), cy.saturating_sub(s / 2));
    let alpha_at = |ix: i32, iy: i32| -> u8 {
        if ix < 0 || iy < 0 || ix >= s || iy >= s {
            return 0;
        }
        let si = ((row * CELL + iy as usize) * a.width + size * CELL + ix as usize) * 4;
        a.rgba[si + 3]
    };
    let near_solid = |ix: i32, iy: i32| -> bool {
        for dy in -PAD..=PAD {
            for dx in -PAD..=PAD {
                if dx * dx + dy * dy <= PAD * PAD && alpha_at(ix + dx, iy + dy) >= 128 {
                    return true;
                }
            }
        }
        false
    };
    for iy in -PAD..s + PAD {
        let y = y0 + iy;
        if y < 0 || y as usize >= height {
            continue;
        }
        for ix in -PAD..s + PAD {
            let x = x0 + ix;
            if x < 0 || x as usize >= width {
                continue;
            }
            let alpha = alpha_at(ix, iy) as u32;
            let di = y as usize * width + x as usize;
            if alpha == 0 {
                if near_solid(ix, iy) {
                    pixels[di] = outline;
                }
                continue;
            }
            let si = ((row * CELL + iy as usize) * a.width + size * CELL + ix as usize) * 4;
            let bg = if alpha < 255 && near_solid(ix, iy) { outline } else { pixels[di] };
            let inv = 255 - alpha;
            let mix = |fg: u8, shift: u32| (fg as u32 * alpha + ((bg >> shift) & 0xFF) * inv) / 255;
            pixels[di] = (mix(a.rgba[si], 16) << 16) | (mix(a.rgba[si + 1], 8) << 8) | mix(a.rgba[si + 2], 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlas_has_a_row_per_icon_and_draws_opaque_center() {
        assert_eq!(atlas().rgba.len() / 4 / atlas().width, 62 * CELL);
        // Safehouse: dark rounded square; its centre is painted, its far corner stays background.
        let mut px = vec![0x00FF_00FFu32; 32 * 32];
        blit(&mut px, 32, 32, icon_row("safehouse"), 2, 16, 16);
        assert_ne!(px[16 * 32 + 16], 0x00FF_00FF);
        assert_eq!(px[0], 0x00FF_00FF);
        // Out-of-bounds row/size/buffer/extreme center never panics.
        blit(&mut px, 32, 32, 999, 2, 16, 16);
        blit(&mut px, 32, 32, 0, 9, 16, 16);
        blit(&mut px[..10], 32, 32, 0, 2, 16, 16);
        blit(&mut px, 32, 32, 0, 2, i32::MIN, i32::MIN);
    }

    #[test]
    fn hidden_new_icons_switch_selects_the_other_atlas() {
        let old = atlas_for(false);
        let new = atlas_for(true);
        assert_eq!((old.width, old.height), (new.width, new.height));
        assert_eq!(old.height, 62 * CELL);
        assert_ne!(old.rgba, new.rgba, "old and new atlases must differ");
    }

    #[test]
    fn icon_row_maps_categories_and_aliases_to_valid_atlas_rows() {
        let cases = [
            ("flamingo", 1), ("card", 2), ("scoop", 3), ("waink", 4), ("magazine", 5),
            ("meditation", 6), ("underwater", 7), ("kenton", 8), ("treasure", 8),
            ("playlist", 9), ("hoop", 10), ("range", 11), ("bret", 11), ("stunt", 12),
            ("race", 13), ("drone", 14), ("arcade", 15), ("gang", 16), ("bank", 17),
            ("smash", 18), ("store", 19), ("fence", 20), ("kittylab", 21), ("loot", 22),
            ("doubloon", 22), ("watch", 23), ("clothing", 24), ("easteregg", 25),
            ("package", 26), ("meteorite", 27), ("bottle", 28), ("bookswap", 29),
            ("mural", 30), ("streetart", 31), ("vehicle", 32), ("vehicle-request", 32),
            ("vehicle-request-randy", 32), ("vehicle-request-moses", 32),
            ("vehicle-request-wyman", 32),
            ("bridge", 33), ("knife", 34), ("basejump", 35), ("fishing", 36),
            ("hunting", 37), ("event", 38), ("safe", 39), ("towatm", 40), ("payday", 41),
            ("weapon", 42), ("safehouse", 43), ("hotel", 43), ("shop", 44), ("food", 45),
            ("transport", 46), ("civic", 47), ("leisure", 48), ("nature", 49),
            ("building", 49), ("weapon-unique", 50), ("other-side-mission", 51),
            ("other-vice-city-portal", 52), ("other-wyman-car", 53), ("other-car-meet", 54),
            ("other-car-dealership", 55), ("other-armor-spawn", 56),
            ("other-clothing-souvenir", 57), ("other-clothing-sportswear", 57),
            ("other-waink-noflusher", 58), ("vehicle-spawn", 59), ("gang-compound", 60),
            ("weapon-pickup", 61), ("unknown-category", 0), ("", 0),
        ];
        for (key, row) in cases {
            assert_eq!(icon_row(key), row, "{key}");
            assert!((row + 1) * CELL <= atlas().height, "row {row} within atlas");
        }
        // Every size/row combination blits inside a centered 24 px cell without panicking.
        for row in 0..62 {
            for size in 0..SIZES.len() {
                let mut px = vec![0u32; 32 * 32];
                blit(&mut px, 32, 32, row, size, 16, 16);
                blit_outlined(&mut px, 32, 32, row, size, 16, 16, 0x0024_7A4B);
            }
        }
    }

    #[test]
    fn blit_outlined_wraps_icon_silhouette_with_outline_color() {
        const BG: u32 = 0x0010_1010;
        const OUTLINE: u32 = 0x0024_7A4B;
        let mut plain = vec![BG; 32 * 32];
        let mut outlined = vec![BG; 32 * 32];
        let row = icon_row("card");
        blit(&mut plain, 32, 32, row, 2, 16, 16);
        blit_outlined(&mut outlined, 32, 32, row, 2, 16, 16, OUTLINE);
        // Solid center matches the original category icon.
        assert_eq!(outlined[16 * 32 + 16], plain[16 * 32 + 16]);
        // At least one formerly-background pixel around the icon now has the exact outline color.
        assert!(plain.iter().zip(&outlined).any(|(&p, &o)| p == BG && o == OUTLINE));
        // Far corner stays untouched.
        assert_eq!(outlined[0], BG);
    }
}
