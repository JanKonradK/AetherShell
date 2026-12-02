//! Apps page, All apps view: every installed app A–Z (Start Menu shortcuts and `shell:AppsFolder`,
//! packaged Store / MSIX apps included). No guessed categories.
//!
//! - 44 DIP rows with 24 DIP icons under muted letter headers; the current letter sticks to the top.
//! - Pixel `SmoothScroll` with a content-space selection pill; a subtle A–Z strip jumps to a letter.

use aether_launcher::CatalogApp;
use aether_types::LauncherAction;

use super::{action_glyph, hover_fill, icon_slot, row_radius, LaunchHit, LauncherView, Rect, BODY_BOTTOM, ROW_H, ROW_ICON, ROW_TEXT_X, WIDTH};
use crate::scene::{Align, Canvas, Font};
use crate::start_deck::{icon_path, ROW_INSET};

/// Letter header height.
pub const HEADER_H: f32 = 28.0;
/// Width of the A–Z jump strip at the right edge.
pub const STRIP_W: f32 = 20.0;
/// Height of one letter in the strip.
const STRIP_STEP: f32 = 15.0;
/// Top of the list viewport (below the segment control).
pub const LIST_Y: f32 = 108.0;

/// List viewport in window DIPs.
pub fn list_rect() -> Rect {
    Rect::new(ROW_INSET, LIST_Y, WIDTH - 2.0 * ROW_INSET - STRIP_W - 4.0, BODY_BOTTOM - LIST_Y)
}

/// One letter section, in content space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Section {
    pub letter: char,
    /// Header top.
    pub y: f32,
    pub first: usize,
    pub count: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AzLayout {
    pub sections: Vec<Section>,
    pub height: f32,
}

impl AzLayout {
    /// Content-space top of app `idx`'s row.
    pub fn row_top(&self, idx: usize) -> Option<f32> {
        let s = self.sections.iter().find(|s| (s.first..s.first + s.count).contains(&idx))?;
        Some(s.y + HEADER_H + (idx - s.first) as f32 * ROW_H)
    }

    /// Section whose header is at or above content offset `y` (the sticky one).
    pub fn section_at(&self, y: f32) -> Option<&Section> {
        self.sections.iter().take_while(|s| s.y <= y).last()
    }
}

/// `A`–`Z` for names starting with a letter, `#` for everything else.
pub fn letter_of(name: &str) -> char {
    match name.trim().chars().next().map(|c| c.to_ascii_uppercase()) {
        Some(c) if c.is_ascii_alphabetic() => c,
        _ => '#',
    }
}

/// Sections of `apps` (already A–Z; `#` names sort first, as in Start).
pub fn layout(apps: &[CatalogApp]) -> AzLayout {
    let mut sections: Vec<Section> = Vec::new();
    let mut y = 0.0;
    for (idx, app) in apps.iter().enumerate() {
        let letter = letter_of(&app.name);
        match sections.last_mut() {
            Some(s) if s.letter == letter => {
                s.count += 1;
                y += ROW_H;
            }
            _ => {
                sections.push(Section { letter, y, first: idx, count: 1 });
                y += HEADER_H + ROW_H;
            }
        }
    }
    AzLayout { sections, height: y }
}

/// What `LaunchApp` does for `app`.
pub fn action_of(app: &CatalogApp) -> LauncherAction {
    LauncherAction::LaunchApp { path: app.target.clone(), args: None }
}

/// Rect of strip letter `i` of `n`, centred vertically in the list.
pub fn strip_rect(i: usize, n: usize) -> Rect {
    let list = list_rect();
    let step = STRIP_STEP.min(list.h / n.max(1) as f32);
    let h = step * n as f32;
    let top = list.y + ((list.h - h) * 0.5).max(0.0);
    Rect::new(WIDTH - ROW_INSET - STRIP_W, top + i as f32 * step, STRIP_W, step)
}

/// Draws the list, sticky header and jump strip; pushes `App(i)` and `Jump(section)` hits.
pub(super) fn draw(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) {
    let pal = c.pal;
    let list = list_rect();
    let layout = v.az_layout;
    if v.az.is_empty() {
        let r = Rect::new(list.x, list.y + 120.0, list.w, 20.0);
        c.text(r, "Looking for apps…", Font::Small, pal.muted, Align::Center);
        return;
    }
    c.begin_clip(list);
    if let Some(pill) = v.pill {
        c.fill(pill, row_radius(v.tokens).min(0.4 * pill.h), pal.pill_hover);
    }
    for s in &layout.sections {
        let header = list.y + s.y - v.scroll;
        if header > list.bottom() {
            break;
        }
        if header + HEADER_H + s.count as f32 * ROW_H < list.y {
            continue;
        }
        draw_header(c, Rect::new(list.x, header, list.w, HEADER_H), s.letter);
        for i in 0..s.count {
            let idx = s.first + i;
            let top = header + HEADER_H + i as f32 * ROW_H;
            if top + ROW_H < list.y || top > list.bottom() {
                continue;
            }
            let r = Rect::new(list.x, top, list.w, ROW_H);
            draw_row(c, v, r, &v.az[idx], idx == v.az_sel);
            c.hit(r, LaunchHit::App(idx));
        }
    }
    // Sticky letter: the section scrolled past keeps its header at the top, on the window fill.
    if let Some(s) = layout.section_at(v.scroll).filter(|s| s.y < v.scroll) {
        let next = layout.sections.iter().find(|n| n.y > s.y).map_or(f32::MAX, |n| list.y + n.y - v.scroll);
        let top = list.y.min(next - HEADER_H);
        let r = Rect::new(list.x, top, list.w, HEADER_H);
        let bg = super::root_fill(&c.pal, v.tokens);
        c.fill(r, 0.0, bg);
        draw_header(c, r, s.letter);
    }
    c.end_clip();

    let n = layout.sections.len();
    let current = layout.section_at(v.scroll + 1.0).map(|s| s.letter);
    for (i, s) in layout.sections.iter().enumerate() {
        let r = strip_rect(i, n);
        let ink = if Some(s.letter) == current || c.hovered(&r) { pal.text } else { pal.muted };
        c.text(r, s.letter.to_string(), Font::Small, ink, Align::Center);
        c.hit(r, LaunchHit::Jump(i));
    }
}

fn draw_header(c: &mut Canvas<LaunchHit>, r: Rect, letter: char) {
    let ink = c.pal.muted;
    c.text(Rect::new(r.x + 12.0, r.y + 8.0, r.w - 24.0, r.h - 8.0), letter.to_string(), Font::Small, ink, Align::Left);
}

fn draw_row(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, r: Rect, app: &CatalogApp, selected: bool) {
    let pal = c.pal;
    if !selected && c.hovered(&r) {
        let fill = hover_fill(&pal);
        c.fill(r, row_radius(v.tokens).min(0.4 * r.h), fill);
    }
    let action = action_of(app);
    let icon_r = Rect::new(r.x + 12.0, r.y + (r.h - ROW_ICON) * 0.5, ROW_ICON, ROW_ICON);
    icon_slot(c, icon_r, v.icons, icon_path(&action), action_glyph(&action));
    let x = r.x + ROW_TEXT_X;
    c.text(Rect::new(x, r.y, r.right() - 12.0 - x, r.h), &*app.name, Font::Ui, pal.text, Align::Left);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> CatalogApp {
        CatalogApp { name: name.into(), target: format!(r"C:\Apps\{name}.lnk"), packaged: false, last_used: None }
    }

    #[test]
    fn sections_follow_first_letters_with_hash_for_the_rest() {
        let apps: Vec<CatalogApp> = ["7-Zip", "Alpha", "anchor", "Code", "Zed"].into_iter().map(app).collect();
        let l = layout(&apps);
        let letters: Vec<char> = l.sections.iter().map(|s| s.letter).collect();
        assert_eq!(letters, ['#', 'A', 'C', 'Z']);
        assert_eq!(l.sections[1].count, 2);
        assert_eq!(l.row_top(0), Some(HEADER_H));
        assert_eq!(l.row_top(2), Some(2.0 * HEADER_H + 2.0 * ROW_H));
        assert_eq!(l.height, 4.0 * HEADER_H + 5.0 * ROW_H);
        assert_eq!(l.section_at(HEADER_H + ROW_H + 1.0).map(|s| s.letter), Some('A'));
        assert_eq!(l.row_top(99), None);
    }

    #[test]
    fn strip_and_list_never_overlap() {
        let list = list_rect();
        for n in [1, 5, 27] {
            for i in 0..n {
                let r = strip_rect(i, n);
                assert!(r.x >= list.right(), "{r:?}");
                assert!(r.y >= list.y - 0.01 && r.bottom() <= list.bottom() + 0.01, "{n} {i} {r:?}");
            }
        }
    }
}
