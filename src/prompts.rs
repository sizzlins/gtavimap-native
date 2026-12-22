pub trait TextMeasurer {
    fn wrapped_height(&self, text: &str, max_w: i32, bold: bool) -> i32;
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallFacts {
    pub places: Vec<String>,
    pub need_sync: bool,
    pub need_asi: bool,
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
    ConfirmBulk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptOutcome {
    Action(PromptAction),
    Swallow,
    DismissBulk,
    PassThrough,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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
    pub btn_h: i32,
    pub btn_y: i32,
    pub buttons: Vec<PromptButton>,
}

pub struct PromptInputs<'a> {
    pub install: Option<&'a InstallFacts>,
    pub update_tag: Option<&'a str>,
    pub wishlist_prompt: bool,
    pub bulk_choice: Option<BulkChoice>,
    pub map_x: i32,
    pub map_y: i32,
    pub map_w: i32,
    pub map_h: i32,
    pub toolbar_bottom: i32,
    pub scale: f32,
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

struct Draft {
    kind: PromptKind,
    title: String,
    body: String,
    style: CardStyle,
    x: i32,
    y: i32,
    w: i32,
    pad: i32,
    gap: i32,
    btn_h: i32,
    title_h: i32,
    body_h: i32,
}

impl Draft {
    fn height(&self) -> i32 {
        self.pad + self.title_h + self.gap + self.body_h + self.gap + self.btn_h + self.pad
    }

    fn finish(
        self,
        yes_w: i32,
        no_w: i32,
        btn_gap: i32,
        yes_label: &'static str,
        no_label: &'static str,
        yes_outcome: PromptOutcome,
        no_outcome: PromptOutcome,
    ) -> PromptCard {
        let h = self.height();
        let btn_y = self.y + h - self.pad - self.btn_h;
        let yes = PromptButton {
            rect: CardRect {
                x: self.x + self.pad,
                y: btn_y,
                w: yes_w,
                h: self.btn_h,
            },
            label: yes_label,
            primary: true,
            outcome: yes_outcome,
        };
        let no = PromptButton {
            rect: CardRect {
                x: yes.rect.x + yes.rect.w + btn_gap,
                y: btn_y,
                w: no_w,
                h: self.btn_h,
            },
            label: no_label,
            primary: false,
            outcome: no_outcome,
        };
        PromptCard {
            kind: self.kind,
            title: self.title,
            body: self.body,
            style: self.style,
            rect: CardRect {
                x: self.x,
                y: self.y,
                w: self.w,
                h,
            },
            pad: self.pad,
            gap: self.gap,
            title_h: self.title_h,
            body_h: self.body_h,
            btn_h: self.btn_h,
            btn_y,
            buttons: vec![yes, no],
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draft(
    kind: PromptKind,
    title: String,
    body: String,
    style: CardStyle,
    x: i32,
    y: i32,
    w: i32,
    pad: i32,
    gap: i32,
    btn_h: i32,
    measurer: &dyn TextMeasurer,
) -> Draft {
    let inner_w = (w - pad * 2).max(1);
    let title_h = measurer.wrapped_height(&title, inner_w, true).max(style.min_title_h);
    let body_h = measurer.wrapped_height(&body, inner_w, false).max(style.min_body_h);
    Draft {
        kind,
        title,
        body,
        style,
        x,
        y,
        w,
        pad,
        gap,
        btn_h,
        title_h,
        body_h,
    }
}

pub fn layout(inputs: &PromptInputs, measurer: &dyn TextMeasurer) -> Vec<PromptCard> {
    let s = |v: i32| spx(v, inputs.scale);
    let mx = inputs.map_x;
    let my = inputs.map_y;
    let mw = inputs.map_w;
    let mh = inputs.map_h;
    let pad = s(10);
    let btn_h = s(26);
    let gap = s(6);
    let btn_gap = s(8);
    let max_cw = (mw - s(16)).max(s(200));
    let cx = mx + s(8);
    let min_y = my + s(48);
    let mut bottom_top = my + mh - s(8);
    let mut cards = Vec::new();

    if let Some(install) = inputs.install {
        let cw = s(370).min(max_cw);
        let what = match (install.need_sync, install.need_asi) {
            (true, true) => "gtavimap_sync.luau & gtavimap_route.asi",
            (true, false) => "gtavimap_sync.luau",
            (false, true) => "gtavimap_route.asi",
            (false, false) => "live mod files",
        };
        let body = format!(
            "Install or update {what} in {} for live tracking, double-click waypoints, Fastest GPS, and Randy's Wish List radar.",
            install.places.join(", ")
        );
        let style = CardStyle {
            title_rgb: COL_TEXT,
            body_rgb: COL_MUTED,
            border_rgb: COL_BTN_ACTIVE,
            min_title_h: s(18),
            min_body_h: s(28),
        };
        let d = draft(
            PromptKind::Install,
            "Install Live Mods Automatically?".into(),
            body,
            style,
            cx,
            0,
            cw,
            pad,
            gap,
            btn_h,
            measurer,
        );
        let cy = (bottom_top - d.height()).max(min_y);
        bottom_top = cy - s(8);
        let mut d = d;
        d.y = cy;
        cards.push(d.finish(
            s(96),
            s(56),
            btn_gap,
            "Yes, Install",
            "No",
            PromptOutcome::Action(PromptAction::AcceptInstall),
            PromptOutcome::Action(PromptAction::DeclineInstall),
        ));
    }

    if let Some(tag) = inputs.update_tag {
        let cw = s(360).min(max_cw);
        let style = CardStyle {
            title_rgb: COL_TEXT,
            body_rgb: COL_MUTED,
            border_rgb: COL_BTN_ACTIVE,
            min_title_h: s(18),
            min_body_h: s(28),
        };
        let d = draft(
            PromptKind::Update,
            format!("Install GTAVIMap v{tag}?"),
            "Downloaded and SHA-256 verified. It will replace GTAVIMap.exe when you exit.".into(),
            style,
            cx,
            0,
            cw,
            pad,
            gap,
            btn_h,
            measurer,
        );
        let cy = (bottom_top - d.height()).max(min_y);
        bottom_top = cy - s(8);
        let mut d = d;
        d.y = cy;
        cards.push(d.finish(
            s(80),
            s(60),
            btn_gap,
            "Install",
            "Skip",
            PromptOutcome::Action(PromptAction::AcceptUpdate),
            PromptOutcome::Action(PromptAction::DeclineUpdate),
        ));
    }

    if inputs.wishlist_prompt {
        let cw = s(360).min(max_cw);
        let style = CardStyle {
            title_rgb: COL_WISHLIST,
            body_rgb: COL_MUTED,
            border_rgb: COL_WISHLIST,
            min_title_h: s(18),
            min_body_h: s(34),
        };
        let d = draft(
            PromptKind::Wishlist,
            WISHLIST_TITLE.into(),
            WISHLIST_BODY.into(),
            style,
            cx,
            0,
            cw,
            pad,
            gap,
            btn_h,
            measurer,
        );
        let cy = (bottom_top - d.height()).max(min_y);
        bottom_top = cy - s(8);
        let _ = bottom_top;
        let mut d = d;
        d.y = cy;
        cards.push(d.finish(
            s(76),
            s(76),
            btn_gap,
            "Yes",
            "No",
            PromptOutcome::Action(PromptAction::EnableWishlist),
            PromptOutcome::Action(PromptAction::DisableWishlist),
        ));
    }

    if let Some(choice) = inputs.bulk_choice {
        let cw = s(320).min(max_cw);
        let title = match choice {
            BulkChoice::Collectibles => "Show Collectibles Only?",
            BulkChoice::All => "Enable All Categories?",
            BulkChoice::None => "Hide All Categories?",
        };
        let style = CardStyle {
            title_rgb: COL_TEXT,
            body_rgb: COL_MUTED,
            border_rgb: COL_BTN_ACTIVE,
            min_title_h: s(18),
            min_body_h: s(28),
        };
        let cy = inputs.toolbar_bottom + s(8);
        let d = draft(
            PromptKind::Bulk,
            title.into(),
            BULK_BODY.into(),
            style,
            cx,
            cy,
            cw,
            pad,
            gap,
            btn_h,
            measurer,
        );
        cards.push(d.finish(
            s(76),
            s(76),
            btn_gap,
            "Yes",
            "No",
            PromptOutcome::Action(PromptAction::ConfirmBulk),
            PromptOutcome::DismissBulk,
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
        if card.rect.contains(x, y) {
            return PromptOutcome::Swallow;
        }
        return PromptOutcome::DismissBulk;
    }
    if let Some(card) = card_of(cards, PromptKind::Wishlist) {
        if !right_click {
            if let Some(outcome) = button_outcome(card, x, y) {
                return outcome;
            }
            if card.rect.contains(x, y) {
                return PromptOutcome::Swallow;
            }
        }
    }
    for kind in [PromptKind::Update, PromptKind::Install] {
        if let Some(card) = card_of(cards, kind) {
            if !right_click {
                if let Some(outcome) = button_outcome(card, x, y) {
                    return outcome;
                }
            }
        }
    }
    PromptOutcome::PassThrough
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StubMeasurer;

    impl TextMeasurer for StubMeasurer {
        fn wrapped_height(&self, _text: &str, _max_w: i32, _bold: bool) -> i32 {
            0
        }
    }

    fn install_facts(places: &[&str], need_sync: bool, need_asi: bool) -> InstallFacts {
        InstallFacts {
            places: places.iter().map(|s| s.to_string()).collect(),
            need_sync,
            need_asi,
        }
    }

    fn all_inputs<'a>(install: &'a InstallFacts) -> PromptInputs<'a> {
        PromptInputs {
            install: Some(install),
            update_tag: Some("0.6.13"),
            wishlist_prompt: true,
            bulk_choice: Some(BulkChoice::All),
            map_x: 0,
            map_y: 0,
            map_w: 1200,
            map_h: 800,
            toolbar_bottom: 50,
            scale: 1.0,
        }
    }

    fn center(r: CardRect) -> (i32, i32) {
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    #[test]
    fn all_cards_layout_order_copy_and_styles() {
        let facts = install_facts(&[r"C:\Games\Vodka"], true, true);
        let cards = layout(&all_inputs(&facts), &StubMeasurer);
        let kinds: Vec<PromptKind> = cards.iter().map(|c| c.kind).collect();
        assert_eq!(kinds, vec![PromptKind::Install, PromptKind::Update, PromptKind::Wishlist, PromptKind::Bulk]);

        let install = &cards[0];
        assert_eq!(install.title, "Install Live Mods Automatically?");
        assert_eq!(
            install.body,
            r"Install or update gtavimap_sync.luau & gtavimap_route.asi in C:\Games\Vodka for live tracking, double-click waypoints, Fastest GPS, and Randy's Wish List radar."
        );
        assert_eq!((install.rect.x, install.rect.w, install.rect.h), (8, 370, 104));
        assert_eq!(install.rect.y, 688);
        assert_eq!(install.style.title_rgb, 0xEDF2F7);
        assert_eq!(install.style.border_rgb, 0x2F6BFF);
        assert_eq!(install.buttons[0].label, "Yes, Install");
        assert_eq!(install.buttons[0].rect, CardRect { x: 18, y: 756, w: 96, h: 26 });
        assert_eq!(install.buttons[0].outcome, PromptOutcome::Action(PromptAction::AcceptInstall));
        assert_eq!(install.buttons[1].label, "No");
        assert_eq!(install.buttons[1].rect, CardRect { x: 122, y: 756, w: 56, h: 26 });
        assert_eq!(install.buttons[1].outcome, PromptOutcome::Action(PromptAction::DeclineInstall));

        let update = &cards[1];
        assert_eq!(update.title, "Install GTAVIMap v0.6.13?");
        assert_eq!(update.body, "Downloaded and SHA-256 verified. It will replace GTAVIMap.exe when you exit.");
        assert_eq!((update.rect.x, update.rect.y, update.rect.w, update.rect.h), (8, 576, 360, 104));
        assert_eq!(update.buttons[0].label, "Install");
        assert_eq!(update.buttons[0].rect.w, 80);
        assert_eq!(update.buttons[1].label, "Skip");
        assert_eq!(update.buttons[1].rect.w, 60);
        assert_eq!(update.buttons[0].outcome, PromptOutcome::Action(PromptAction::AcceptUpdate));
        assert_eq!(update.buttons[1].outcome, PromptOutcome::Action(PromptAction::DeclineUpdate));

        let wishlist = &cards[2];
        assert_eq!(wishlist.title, "Enable Randy's Wish List Radar?");
        assert_eq!(wishlist.rect, CardRect { x: 8, y: 458, w: 360, h: 110 });
        assert_eq!(wishlist.style.title_rgb, 0xF5B82E);
        assert_eq!(wishlist.style.border_rgb, 0xF5B82E);
        assert_eq!(wishlist.buttons[0].label, "Yes");
        assert_eq!(wishlist.buttons[0].rect.w, 76);
        assert_eq!(wishlist.buttons[1].rect.w, 76);
        assert_eq!(wishlist.buttons[0].outcome, PromptOutcome::Action(PromptAction::EnableWishlist));
        assert_eq!(wishlist.buttons[1].outcome, PromptOutcome::Action(PromptAction::DisableWishlist));

        let bulk = &cards[3];
        assert_eq!(bulk.title, "Enable All Categories?");
        assert_eq!(bulk.body, BULK_BODY);
        assert_eq!(bulk.rect, CardRect { x: 8, y: 58, w: 320, h: 104 });
        assert_eq!(bulk.buttons[0].outcome, PromptOutcome::Action(PromptAction::ConfirmBulk));
        assert_eq!(bulk.buttons[1].outcome, PromptOutcome::DismissBulk);
    }

    #[test]
    fn install_copy_variants_bulk_titles_and_absent_cards() {
        let none = PromptInputs {
            install: None,
            update_tag: None,
            wishlist_prompt: false,
            bulk_choice: None,
            map_x: 0,
            map_y: 0,
            map_w: 1200,
            map_h: 800,
            toolbar_bottom: 50,
            scale: 1.0,
        };
        assert!(layout(&none, &StubMeasurer).is_empty());

        let facts = install_facts(&["A", "B"], true, false);
        let inputs = PromptInputs {
            install: Some(&facts),
            bulk_choice: Some(BulkChoice::Collectibles),
            ..none
        };
        let cards = layout(&inputs, &StubMeasurer);
        assert_eq!(cards.len(), 2);
        assert!(cards[0].body.starts_with("Install or update gtavimap_sync.luau in A, B "));
        assert_eq!(cards[1].title, "Show Collectibles Only?");

        let facts = install_facts(&["A"], false, true);
        let inputs = PromptInputs {
            install: Some(&facts),
            bulk_choice: Some(BulkChoice::None),
            ..none
        };
        let cards = layout(&inputs, &StubMeasurer);
        assert!(cards[0].body.starts_with("Install or update gtavimap_route.asi in A "));
        assert_eq!(cards[1].title, "Hide All Categories?");

        let facts = install_facts(&["A"], false, false);
        let inputs = PromptInputs {
            install: Some(&facts),
            bulk_choice: None,
            ..none
        };
        let cards = layout(&inputs, &StubMeasurer);
        assert!(cards[0].body.starts_with("Install or update live mod files in A "));
    }
    #[test]
    fn scale_scales_geometry_and_clamps_width() {
        let facts = install_facts(&["A"], true, true);
        let mut inputs = all_inputs(&facts);
        let base = layout(&inputs, &StubMeasurer);
        inputs.scale = 2.0;
        let big = layout(&inputs, &StubMeasurer);
        assert_eq!(big[0].rect.w, 740);
        assert_eq!(big[0].rect.h, 10 * 2 + 18 * 2 + 6 * 2 + 28 * 2 + 6 * 2 + 26 * 2 + 10 * 2);
        assert!(big[0].buttons[0].rect.w == 192 && big[0].buttons[0].rect.h == 52);
        assert!(big[2].rect.w == 720 && big[2].rect.h == (10 + 18 + 6 + 34 + 6 + 26 + 10) * 2);
        assert!(big[0].rect.y < base[0].rect.y);
        assert!(big[3].rect.x == 16 && big[3].buttons[0].rect.w == 152);
        let narrow = PromptInputs { map_w: 200, ..inputs };
        let narrows = layout(&narrow, &StubMeasurer);
        assert_eq!(narrows[0].rect.w, 400);
    }

    #[test]
    fn hit_test_buttons_bodies_outside_and_right_click() {
        let facts = install_facts(&["A"], true, true);
        let mut inputs = PromptInputs {
            install: Some(&facts),
            update_tag: Some("0.6.13"),
            wishlist_prompt: true,
            bulk_choice: None,
            map_x: 0,
            map_y: 0,
            map_w: 1200,
            map_h: 800,
            toolbar_bottom: 50,
            scale: 1.0,
        };
        let cards = layout(&inputs, &StubMeasurer);
        let [install, update, wishlist] = [&cards[0], &cards[1], &cards[2]];

        for (card, yes, no) in [
            (install, PromptOutcome::Action(PromptAction::AcceptInstall), PromptOutcome::Action(PromptAction::DeclineInstall)),
            (update, PromptOutcome::Action(PromptAction::AcceptUpdate), PromptOutcome::Action(PromptAction::DeclineUpdate)),
        ] {
            let (yx, yy) = center(card.buttons[0].rect);
            let (nx, ny) = center(card.buttons[1].rect);
            assert_eq!(hit_test(&cards, yx, yy, false), yes);
            assert_eq!(hit_test(&cards, nx, ny, false), no);
            assert_eq!(hit_test(&cards, yx, yy, true), PromptOutcome::PassThrough);
            let (bx, by) = (card.rect.x + 4, card.rect.y + 4);
            assert_eq!(hit_test(&cards, bx, by, false), PromptOutcome::PassThrough);
            assert_eq!(hit_test(&cards, bx, by, true), PromptOutcome::PassThrough);
            let (ox, oy) = (card.rect.x + card.rect.w + 20, card.rect.y + card.rect.h + 20);
            assert_eq!(hit_test(&cards, ox, oy, false), PromptOutcome::PassThrough);
            assert_eq!(hit_test(&cards, ox, oy, true), PromptOutcome::PassThrough);
        }

        let (yx, yy) = center(wishlist.buttons[0].rect);
        let (nx, ny) = center(wishlist.buttons[1].rect);
        assert_eq!(hit_test(&cards, yx, yy, false), PromptOutcome::Action(PromptAction::EnableWishlist));
        assert_eq!(hit_test(&cards, nx, ny, false), PromptOutcome::Action(PromptAction::DisableWishlist));
        assert_eq!(hit_test(&cards, yx, yy, true), PromptOutcome::PassThrough);
        let (bx, by) = (wishlist.rect.x + 4, wishlist.rect.y + 4);
        assert_eq!(hit_test(&cards, bx, by, false), PromptOutcome::Swallow);
        assert_eq!(hit_test(&cards, bx, by, true), PromptOutcome::PassThrough);
        let (ox, oy) = (wishlist.rect.x + wishlist.rect.w + 20, wishlist.rect.y);
        assert_eq!(hit_test(&cards, ox, oy, false), PromptOutcome::PassThrough);
        assert_eq!(hit_test(&cards, ox, oy, true), PromptOutcome::PassThrough);
        assert_eq!(hit_test(&[], 10, 10, false), PromptOutcome::PassThrough);

        // Bulk confirm has top precedence and consumes every click.
        inputs.bulk_choice = Some(BulkChoice::All);
        let cards = layout(&inputs, &StubMeasurer);
        let bulk = &cards[3];
        let (wx, wy) = center(cards[2].buttons[0].rect);
        assert_eq!(hit_test(&cards, wx, wy, false), PromptOutcome::DismissBulk);
        assert_eq!(hit_test(&cards, 0, 0, false), PromptOutcome::DismissBulk);
        let (byx, byy) = center(bulk.buttons[0].rect);
        let (bnx, bny) = center(bulk.buttons[1].rect);
        assert_eq!(hit_test(&cards, byx, byy, false), PromptOutcome::Action(PromptAction::ConfirmBulk));
        assert_eq!(hit_test(&cards, bnx, bny, false), PromptOutcome::DismissBulk);
        assert_eq!(hit_test(&cards, byx, byy, true), PromptOutcome::Swallow);
        let (bbx, bby) = (bulk.rect.x + 4, bulk.rect.y + 4);
        assert_eq!(hit_test(&cards, bbx, bby, false), PromptOutcome::Swallow);
        assert_eq!(hit_test(&cards, bbx, bby, true), PromptOutcome::Swallow);
        assert_eq!(hit_test(&cards, bulk.rect.x + bulk.rect.w + 5, bby, false), PromptOutcome::DismissBulk);
        assert_eq!(hit_test(&cards, bulk.rect.x + bulk.rect.w + 5, bby, true), PromptOutcome::DismissBulk);
    }
}
