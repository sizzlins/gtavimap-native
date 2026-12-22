//! Consent-card layout and click hit-testing (install, update, Wish List, bulk confirm).

use crate::runner::TargetReport;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl CardRect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BulkChoice {
    Collectibles,
    All,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptKind {
    Install,
    Update,
    Wishlist,
    Bulk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptAction {
    AcceptInstall,
    DeclineInstall,
    AcceptUpdate,
    DeclineUpdate,
    EnableWishlist,
    DisableWishlist,
    ConfirmBulk(BulkChoice),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptOutcome {
    Action(PromptAction),
    Swallow,
    DismissBulk,
    PassThrough,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardStyle {
    pub title_rgb: u32,
    pub body_rgb: u32,
    pub border_rgb: u32,
    pub min_title_h: i32,
    pub min_body_h: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptButton {
    pub rect: CardRect,
    pub label: &'static str,
    pub primary: bool,
    pub outcome: PromptOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptCard {
    pub kind: PromptKind,
    pub title: String,
    pub body: String,
    pub style: CardStyle,
    pub rect: CardRect,
    pub pad: i32,
    pub gap: i32,
    pub title_h: i32,
    pub body_h: i32,
    pub buttons: [PromptButton; 2],
}

const COL_TEXT: u32 = 0xEDF2F7;
const COL_MUTED: u32 = 0x94A3B8;
const COL_BTN_ACTIVE: u32 = 0x2F6BFF;
const COL_WISHLIST: u32 = 0xF5B82E;

const BULK_BODY: &str = "Replace your current category checkboxes? You can undo anytime from Presets.";
const WISHLIST_TITLE: &str = "Enable Randy's Wish List Radar?";
const WISHLIST_BODY: &str = "Highlights undelivered Wish List cars spawned in your area in-game and opens a mini floating list. Stays hidden until you unlock the mission and turns off once complete.";

fn spx(v: i32, scale: f32) -> i32 {
    (v as f32 * scale).round() as i32
}

struct CardSpec {
    kind: PromptKind,
    title: String,
    body: String,
    style: CardStyle,
    w: i32,
    yes: (&'static str, i32, PromptOutcome),
    no: (&'static str, i32, PromptOutcome),
}

#[allow(clippy::too_many_arguments)]
pub fn layout(
    install: Option<&TargetReport>,
    update_tag: Option<&str>,
    wishlist_prompt: bool,
    bulk_choice: Option<BulkChoice>,
    map_rect: (i32, i32, i32, i32),
    toolbar_bottom: i32,
    scale: f32,
    mut measure: impl FnMut(&str, i32, bool) -> i32,
) -> Vec<PromptCard> {
    let s = |v: i32| spx(v, scale);
    let (mx, my, mw, mh) = map_rect;
    let pad = s(10);
    let btn_h = s(26);
    let gap = s(6);
    let btn_gap = s(8);
    let max_cw = (mw - s(16)).max(s(200));
    let cx = mx + s(8);
    let min_y = my + s(48);
    let mut bottom_top = my + mh - s(8);
    let mut cards = Vec::new();

    let default_style = CardStyle {
        title_rgb: COL_TEXT,
        body_rgb: COL_MUTED,
        border_rgb: COL_BTN_ACTIVE,
        min_title_h: s(18),
        min_body_h: s(28),
    };

    let mut build_card = |spec: CardSpec, fixed_y: Option<i32>, bottom_top: &mut i32| {
        let w = spec.w.min(max_cw);
        let inner_w = (w - pad * 2).max(1);
        let title_h = measure(&spec.title, inner_w, true).max(spec.style.min_title_h);
        let body_h = measure(&spec.body, inner_w, false).max(spec.style.min_body_h);
        let h = pad + title_h + gap + body_h + gap + btn_h + pad;
        let y = match fixed_y {
            Some(y) => y,
            None => {
                let cy = (*bottom_top - h).max(min_y);
                *bottom_top = cy - s(8);
                cy
            }
        };
        let btn_y = y + h - pad - btn_h;
        let yes_rect = CardRect { x: cx + pad, y: btn_y, w: spec.yes.1, h: btn_h };
        let no_rect = CardRect {
            x: yes_rect.x + yes_rect.w + btn_gap,
            y: btn_y,
            w: spec.no.1,
            h: btn_h,
        };
        PromptCard {
            kind: spec.kind,
            title: spec.title,
            body: spec.body,
            style: spec.style,
            rect: CardRect { x: cx, y, w, h },
            pad,
            gap,
            title_h,
            body_h,
            buttons: [
                PromptButton { rect: yes_rect, label: spec.yes.0, primary: true, outcome: spec.yes.2 },
                PromptButton { rect: no_rect, label: spec.no.0, primary: false, outcome: spec.no.2 },
            ],
        }
    };

    if let Some(report) = install.filter(|r| !r.is_empty()) {
        let what = match (report.need_sync(), report.need_asi()) {
            (true, true) => "gtavimap_sync.luau & gtavimap_route.asi",
            (true, false) => "gtavimap_sync.luau",
            (false, true) => "gtavimap_route.asi",
            (false, false) => "live mod files",
        };
        let body = format!(
            "Install or update {what} in {} for live tracking, double-click waypoints, Fastest GPS, and Randy's Wish List radar.",
            report.places().join(", ")
        );
        cards.push(build_card(
            CardSpec {
                kind: PromptKind::Install,
                title: "Install Live Mods Automatically?".into(),
                body,
                style: default_style,
                w: s(370),
                yes: ("Yes, Install", s(96), PromptOutcome::Action(PromptAction::AcceptInstall)),
                no: ("No", s(56), PromptOutcome::Action(PromptAction::DeclineInstall)),
            },
            None,
            &mut bottom_top,
        ));
    }

    if let Some(tag) = update_tag {
        cards.push(build_card(
            CardSpec {
                kind: PromptKind::Update,
                title: format!("Install GTAVIMap v{tag}?"),
                body: "Downloaded and SHA-256 verified. It will replace GTAVIMap.exe when you exit.".into(),
                style: default_style,
                w: s(360),
                yes: ("Install", s(80), PromptOutcome::Action(PromptAction::AcceptUpdate)),
                no: ("Skip", s(60), PromptOutcome::Action(PromptAction::DeclineUpdate)),
            },
            None,
            &mut bottom_top,
        ));
    }

    if wishlist_prompt {
        cards.push(build_card(
            CardSpec {
                kind: PromptKind::Wishlist,
                title: WISHLIST_TITLE.into(),
                body: WISHLIST_BODY.into(),
                style: CardStyle {
                    title_rgb: COL_WISHLIST,
                    body_rgb: COL_MUTED,
                    border_rgb: COL_WISHLIST,
                    min_title_h: s(18),
                    min_body_h: s(34),
                },
                w: s(360),
                yes: ("Yes", s(76), PromptOutcome::Action(PromptAction::EnableWishlist)),
                no: ("No", s(76), PromptOutcome::Action(PromptAction::DisableWishlist)),
            },
            None,
            &mut bottom_top,
        ));
    }

    if let Some(choice) = bulk_choice {
        let title = match choice {
            BulkChoice::Collectibles => "Show Collectibles Only?",
            BulkChoice::All => "Enable All Categories?",
            BulkChoice::None => "Hide All Categories?",
        };
        cards.push(build_card(
            CardSpec {
                kind: PromptKind::Bulk,
                title: title.into(),
                body: BULK_BODY.into(),
                style: default_style,
                w: s(320),
                yes: ("Yes", s(76), PromptOutcome::Action(PromptAction::ConfirmBulk(choice))),
                no: ("No", s(76), PromptOutcome::DismissBulk),
            },
            Some(toolbar_bottom + s(8)),
            &mut bottom_top,
        ));
    }

    cards
}

fn button_outcome(card: &PromptCard, x: i32, y: i32) -> Option<PromptOutcome> {
    card.buttons
        .iter()
        .find(|b| b.rect.contains(x, y))
        .map(|b| b.outcome)
}

fn card_of(cards: &[PromptCard], kind: PromptKind) -> Option<&PromptCard> {
    cards.iter().find(|c| c.kind == kind)
}

pub fn hit_test(cards: &[PromptCard], x: i32, y: i32, right_click: bool) -> PromptOutcome {
    if let Some(card) = card_of(cards, PromptKind::Bulk) {
        if !right_click {
            if let Some(outcome) = button_outcome(card, x, y) {
                return outcome;
            }
        }
        return if card.rect.contains(x, y) {
            PromptOutcome::Swallow
        } else {
            PromptOutcome::DismissBulk
        };
    }
    if !right_click {
        for kind in [PromptKind::Wishlist, PromptKind::Update, PromptKind::Install] {
            if let Some(card) = card_of(cards, kind) {
                if let Some(outcome) = button_outcome(card, x, y) {
                    return outcome;
                }
                if card.rect.contains(x, y) {
                    return PromptOutcome::Swallow;
                }
            }
        }
    }
    PromptOutcome::PassThrough
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::InstallTarget;
    use std::path::PathBuf;

    fn report(places: &[&str], need_sync: bool, need_asi: bool) -> TargetReport {
        TargetReport {
            targets: places
                .iter()
                .map(|p| {
                    let root = PathBuf::from(p);
                    InstallTarget {
                        scripts_dir: root.join("scripts"),
                        sync_path: root.join("scripts").join("gtavimap_sync.luau"),
                        plugin_dir: root.join("plugins"),
                        asi_path: root.join("plugins").join("gtavimap_route.asi"),
                        needs_sync: need_sync,
                        needs_asi: need_asi,
                        mod_dll_present: false,
                    }
                })
                .collect(),
        }
    }

    fn center(r: CardRect) -> (i32, i32) {
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    #[test]
    fn all_cards_layout_order_copy_and_styles() {
        let rep = report(&[r"C:\Games\Vodka"], true, true);
        let cards = layout(Some(&rep), Some("0.6.13"), true, Some(BulkChoice::All), (0, 0, 1200, 800), 50, 1.0, |_, _, _| 0);
        let kinds: Vec<PromptKind> = cards.iter().map(|c| c.kind).collect();
        assert_eq!(kinds, vec![PromptKind::Install, PromptKind::Update, PromptKind::Wishlist, PromptKind::Bulk]);

        assert_eq!(cards[0].title, "Install Live Mods Automatically?");
        assert!(cards[0].body.contains(r"gtavimap_sync.luau & gtavimap_route.asi in C:\Games\Vodka"));
        assert_eq!(cards[0].rect, CardRect { x: 8, y: 688, w: 370, h: 104 });
        assert_eq!(cards[0].buttons[0].rect, CardRect { x: 18, y: 756, w: 96, h: 26 });
        assert_eq!(cards[1].rect, CardRect { x: 8, y: 576, w: 360, h: 104 });
        assert_eq!(cards[2].rect, CardRect { x: 8, y: 458, w: 360, h: 110 });
        assert_eq!(cards[2].style.border_rgb, COL_WISHLIST);
        assert_eq!(cards[3].rect, CardRect { x: 8, y: 58, w: 320, h: 104 });
        assert_eq!(cards[3].buttons[0].outcome, PromptOutcome::Action(PromptAction::ConfirmBulk(BulkChoice::All)));
    }

    #[test]
    fn install_copy_variants_bulk_titles_and_scale() {
        assert!(layout(None, None, false, None, (0, 0, 1200, 800), 50, 1.0, |_, _, _| 0).is_empty());

        let rep = report(&["A", "B"], true, false);
        let cards = layout(Some(&rep), None, false, Some(BulkChoice::Collectibles), (0, 0, 1200, 800), 50, 1.0, |_, _, _| 0);
        assert!(cards[0].body.starts_with("Install or update gtavimap_sync.luau in A, B "));
        assert_eq!(cards[1].title, "Show Collectibles Only?");

        let rep = report(&["A"], false, true);
        let cards = layout(Some(&rep), None, false, Some(BulkChoice::None), (0, 0, 1200, 800), 50, 2.0, |_, _, _| 0);
        assert!(cards[0].body.starts_with("Install or update gtavimap_route.asi in A "));
        assert_eq!(cards[0].rect.w, 740);
        assert_eq!(cards[1].title, "Hide All Categories?");
        assert_eq!(cards[1].rect.x, 16);
    }

    #[test]
    fn hit_test_buttons_swallows_card_bodies_and_respects_bulk_precedence() {
        let rep = report(&["A"], true, true);
        let cards = layout(Some(&rep), Some("0.6.13"), true, None, (0, 0, 1200, 800), 50, 1.0, |_, _, _| 0);
        for (card, yes, no) in [
            (&cards[0], PromptOutcome::Action(PromptAction::AcceptInstall), PromptOutcome::Action(PromptAction::DeclineInstall)),
            (&cards[1], PromptOutcome::Action(PromptAction::AcceptUpdate), PromptOutcome::Action(PromptAction::DeclineUpdate)),
            (&cards[2], PromptOutcome::Action(PromptAction::EnableWishlist), PromptOutcome::Action(PromptAction::DisableWishlist)),
        ] {
            let (yx, yy) = center(card.buttons[0].rect);
            let (nx, ny) = center(card.buttons[1].rect);
            assert_eq!(hit_test(&cards, yx, yy, false), yes);
            assert_eq!(hit_test(&cards, nx, ny, false), no);
            assert_eq!(hit_test(&cards, yx, yy, true), PromptOutcome::PassThrough);
            assert_eq!(hit_test(&cards, card.rect.x + 4, card.rect.y + 4, false), PromptOutcome::Swallow);
            assert_eq!(hit_test(&cards, card.rect.x + 4, card.rect.y + 4, true), PromptOutcome::PassThrough);
            assert_eq!(hit_test(&cards, card.rect.x + card.rect.w + 20, card.rect.y, false), PromptOutcome::PassThrough);
        }

        let cards = layout(Some(&rep), Some("0.6.13"), true, Some(BulkChoice::All), (0, 0, 1200, 800), 50, 1.0, |_, _, _| 0);
        let bulk = &cards[3];
        let (byx, byy) = center(bulk.buttons[0].rect);
        let (bnx, bny) = center(bulk.buttons[1].rect);
        assert_eq!(hit_test(&cards, byx, byy, false), PromptOutcome::Action(PromptAction::ConfirmBulk(BulkChoice::All)));
        assert_eq!(hit_test(&cards, bnx, bny, false), PromptOutcome::DismissBulk);
        assert_eq!(hit_test(&cards, byx, byy, true), PromptOutcome::Swallow);
        assert_eq!(hit_test(&cards, 0, 0, false), PromptOutcome::DismissBulk);
        assert_eq!(hit_test(&cards, 0, 0, true), PromptOutcome::DismissBulk);
    }
}
