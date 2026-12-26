//! Layout and drawing of the window switcher's cards.

use aether_types::DesignTokens;
use aether_ui::icons::CachedIcon;
use aether_ui::scene::{Align, BitmapData, Canvas, Cmd, FontRole, Rect};
use aether_ui::shadow::{BakedShadow, BAKED_MARGIN_DIP};
use std::sync::Arc;

/// Around the cards, and between them.
const PAD: f32 = 12.0;
const GAP: f32 = 4.0;
/// Inside a card.
const INSET: f32 = 8.0;
const PICTURE: (f32, f32) = (216.0, 122.0);
const TITLE_H: f32 = 24.0;
pub const CARD: (f32, f32) = (PICTURE.0 + 2.0 * INSET, PICTURE.1 + TITLE_H + 3.0 * INSET);
/// Corner of a card and of the selection around it.
pub const CARD_R: f32 = 12.0;
const ICON: f32 = 18.0;
/// Icon of a window without a picture.
pub const BIG_ICON: f32 = 48.0;

/// The grid for a number of windows on one display. Rects are relative to the panel, in DIP.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub count: usize,
    pub cols: usize,
    /// Rows on screen at once.
    pub rows: usize,
    pub size: (f32, f32),
}

impl Layout {
    /// `room`: the display's work area in DIP.
    pub fn new(count: usize, room: (f32, f32)) -> Self {
        let fit = |room: f32, one: f32| (((room * 0.92 - 2.0 * PAD + GAP) / (one + GAP)).floor() as usize).max(1);
        let want = match count {
            0..=4 => count.max(1),
            // Whichever leaves the last row fullest.
            5 | 6 | 9 => 3,
            7..=12 => 4,
            _ => 5,
        };
        let cols = want.min(fit(room.0, CARD.0));
        let rows = count.div_ceil(cols).clamp(1, fit(room.1, CARD.1));
        let span = |n: usize, one: f32| 2.0 * PAD + n as f32 * (one + GAP) - GAP;
        Self { count, cols, rows, size: (span(cols, CARD.0), span(rows, CARD.1)) }
    }

    /// Card `i` when the rows above `first` are scrolled away; `None` when it is not on screen.
    pub fn card(&self, i: usize, first: usize) -> Option<Rect> {
        let row = (i / self.cols).checked_sub(first).filter(|r| *r < self.rows && i < self.count)?;
        Some(Rect::new(PAD + (i % self.cols) as f32 * (CARD.0 + GAP), PAD + row as f32 * (CARD.1 + GAP), CARD.0, CARD.1))
    }

    /// First row to show so that `sel` is on screen, moving as little as possible.
    pub fn follow(&self, sel: usize, first: usize) -> usize {
        let row = sel / self.cols;
        first.clamp((row + 1).saturating_sub(self.rows), row)
    }

    /// `i` moved by whole columns / rows; stays put at the edges.
    pub fn step(&self, i: usize, dx: isize, dy: isize) -> usize {
        let to = i as isize + dx + dy * self.cols as isize;
        if to < 0 {
            return i;
        }
        let last = self.count.saturating_sub(1);
        match to as usize {
            to if to <= last => to,
            // Down from above a short last row lands on its last card.
            _ if dy > 0 && i / self.cols < last / self.cols => last,
            _ => i,
        }
    }

    /// Where the picture of a card goes.
    pub fn picture(card: Rect) -> Rect {
        Rect::new(card.x + INSET, card.y + INSET, PICTURE.0, PICTURE.1)
    }
}

/// One card as a frame draws it.
pub struct Card<'a> {
    pub index: usize,
    pub rect: Rect,
    pub title: &'a str,
    pub icon: Option<&'a CachedIcon>,
    /// Where the live picture lies; `None` for a minimised window.
    pub live: Option<Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Card(usize),
    Close(usize),
}

pub struct View<'a> {
    pub layout: &'a Layout,
    pub cards: &'a [Card<'a>],
    pub selected: usize,
    pub hover: Option<Hit>,
    /// The gliding selection.
    pub glide: Option<Rect>,
    /// `(live slot, generation, pixels)` of its ring.
    pub ring: Option<(u64, u64, Arc<BitmapData>)>,
}

/// Accessible metadata for each hit target in the window switcher.
pub fn describe(cards: &[Card<'_>], selected: usize, hit: &Hit) -> Option<aether_ui::uia::Info> {
    use aether_ui::uia::{Info, Role};
    let title_of = |idx: usize| {
        cards
            .iter()
            .find(|c| c.index == idx)
            .map(|c| c.title.trim())
            .filter(|t| !t.is_empty())
            .unwrap_or("Untitled window")
    };
    match *hit {
        Hit::Card(i) => Some(Info {
            name: Some(title_of(i).to_string()),
            role: Role::Item,
            selected: i == selected,
            focused: i == selected,
            ..Default::default()
        }),
        Hit::Close(i) => Some(Info {
            name: Some(format!("Close {}", title_of(i))),
            role: Role::Button,
            ..Default::default()
        }),
    }
}

/// The whole window in DIP: the panel sits [`BAKED_MARGIN_DIP`] from its edges.
pub fn build(v: &View<'_>, tokens: &DesignTokens, shadow: &BakedShadow) -> Canvas<Hit> {
    let m = BAKED_MARGIN_DIP;
    let mut c: Canvas<Hit> = Canvas::new(tokens.clone(), None);
    let pal = c.pal;
    let panel = Rect::new(m, m, v.layout.size.0, v.layout.size.1);
    // Panel corner = card corner + the space between them.
    let radius = panel.clamped_radius(CARD_R + PAD);
    c.cmds.extend(shadow.cmds(panel));
    let fill = pal.bar_bg | 0xFF;
    if aether_ui::frost::wanted(tokens) {
        c.push(Cmd::Frost { rect: panel, radius, fallback: fill, fillet: None, live: false, pane: None });
    } else {
        c.fill(panel, radius, fill);
    }
    c.stroke(panel, radius, pal.border, 1.0);
    let at = |r: Rect| Rect::new(r.x + m, r.y + m, r.w, r.h);
    if let Some(g) = v.glide.map(at) {
        c.fill_live(g, CARD_R, pal.pill_hover, true);
        if let Some((slot, gen, px)) = &v.ring {
            c.bitmap_live(g, None, *slot, *gen, px.clone());
        }
    }
    for card in v.cards {
        let r = at(card.rect);
        let pic = Layout::picture(r);
        match card.live.map(at) {
            // A hairline keeps a window apart from a panel of the same colour.
            Some(live) => c.stroke(live.inset(-0.5, -0.5), 0.0, pal.border, 1.0),
            None => {
                c.fill(pic, 8.0, pal.pill_bg);
                if let Some(i) = card.icon {
                    let big = Rect::new(pic.x + (pic.w - BIG_ICON) * 0.5, pic.y + (pic.h - BIG_ICON) * 0.5, BIG_ICON, BIG_ICON);
                    c.bitmap(big, i.id, i.width, i.height, i.bgra.clone());
                }
            }
        }
        let row = Rect::new(pic.x, pic.bottom() + INSET, pic.w, TITLE_H);
        let mut x = row.x;
        if let Some(i) = card.icon {
            c.bitmap(Rect::new(x, row.y + (row.h - ICON) * 0.5, ICON, ICON), i.id, i.width, i.height, i.bgra.clone());
            x += ICON + INSET;
        }
        let hovered = matches!(v.hover, Some(Hit::Card(i) | Hit::Close(i)) if i == card.index);
        let close = Rect::new(row.right() - TITLE_H, row.y, TITLE_H, TITLE_H);
        let end = if hovered { close.x - 4.0 } else { row.right() };
        let role = if card.index == v.selected { FontRole::BodyBold } else { FontRole::Body };
        let title = if card.title.trim().is_empty() { "Untitled window" } else { card.title.trim() };
        c.text(Rect::new(x, row.y, end - x, row.h), title, role, pal.text, Align::Left);
        c.hit(r, Hit::Card(card.index));
        if hovered {
            let hot = v.hover == Some(Hit::Close(card.index));
            if hot {
                c.fill(close, 8.0, pal.pill_hover);
            }
            c.text(close, "\u{E711}", FontRole::Icon, if hot { pal.crit } else { pal.text }, Align::Center);
            c.hit(close, Hit::Close(card.index));
        }
    }
    let total = v.layout.count.div_ceil(v.layout.cols);
    if total > v.layout.rows {
        let first = v.cards.first().map_or(0, |c| c.index / v.layout.cols);
        let track = panel.h - 2.0 * (CARD_R + PAD);
        let thumb = track * v.layout.rows as f32 / total as f32;
        c.fill(Rect::new(panel.right() - 6.0, panel.y + CARD_R + PAD + track * first as f32 / total as f32, 3.0, thumb), 1.2, pal.muted);
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_grows_with_the_windows_and_stays_on_the_display() {
        let hd = (1920.0, 1040.0);
        let shape = |n: usize| { let l = Layout::new(n, hd); (l.cols, l.rows) };
        assert_eq!([1, 2, 4, 5, 6, 7, 8, 9, 12, 13, 40].map(shape), [(1, 1), (2, 1), (4, 1), (3, 2), (3, 2), (4, 2), (4, 2), (3, 3), (4, 3), (5, 3), (5, 5)]);
        for (w, h) in [(1280.0, 680.0), (1920.0, 1040.0), (3840.0, 2100.0), (720.0, 1200.0)] {
            for n in 1..60 {
                let l = Layout::new(n, (w, h));
                assert!(l.size.0 <= w && l.size.1 <= h, "{n} on {w}x{h}: {l:?}");
                for i in 0..n {
                    let first = l.follow(i, 0);
                    let r = l.card(i, first).expect("the selection is always on screen");
                    assert!(r.right() <= l.size.0 && r.bottom() <= l.size.1);
                }
            }
        }
    }

    #[test]
    fn scrolling_moves_as_little_as_possible() {
        let l = Layout::new(40, (1920.0, 1040.0));
        assert_eq!((l.follow(0, 0), l.follow(24, 0), l.follow(25, 0), l.follow(39, 0)), (0, 0, 1, 3));
        assert_eq!((l.follow(12, 3), l.follow(20, 3)), (2, 3), "only up when the row is above");
        assert!(l.card(4, 1).is_none() && l.card(40, 0).is_none());
    }

    #[test]
    fn arrows_stop_at_the_edges() {
        let l = Layout::new(5, (1920.0, 1040.0));
        assert_eq!((l.step(0, -1, 0), l.step(0, 0, -1), l.step(4, 1, 0), l.step(3, 0, 1)), (0, 0, 4, 3));
        assert_eq!((l.step(0, 0, 1), l.step(2, 0, 1), l.step(2, 1, 0)), (3, 4, 3));
    }

    #[test]
    fn every_switcher_target_has_a_name_for_a_screen_reader() {
        let l = Layout::new(2, (1920.0, 1040.0));
        let r0 = l.card(0, 0).unwrap();
        let r1 = l.card(1, 0).unwrap();
        let cards = [
            Card { index: 0, rect: r0, title: "Notes", icon: None, live: None },
            Card { index: 1, rect: r1, title: "", icon: None, live: None },
        ];
        let tokens = DesignTokens::from_config(&aether_types::Config::default());
        let shadow = BakedShadow::new(24, 96, 1.0);
        let view = View { layout: &l, cards: &cards, selected: 0, hover: Some(Hit::Card(1)), glide: Some(r0), ring: None };
        let c = build(&view, &tokens, &shadow);
        let tree = aether_ui::uia::canvas_tree("Switch windows", &c, ((0, 0), 1.0), |h| describe(&cards, 0, h));
        assert!(tree.nodes.iter().all(|n| !n.guessed && !n.name().is_empty()), "{:?}", tree.nodes);
        assert!(tree.nodes.iter().any(|n| n.name() == "Notes" && n.info.selected && n.info.focused));
        assert!(tree.nodes.iter().any(|n| n.name() == "Untitled window" && n.info.role == aether_ui::uia::Role::Item));
        assert!(tree.nodes.iter().any(|n| n.name() == "Close Untitled window" && n.info.role == aether_ui::uia::Role::Button));
    }
}
