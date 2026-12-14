//! Apps page, All apps view (the default tab): every installed app A–Z (Start Menu shortcuts and
//! `shell:AppsFolder`, packaged Store / MSIX apps included) as a launcher icon grid. No guessed
//! categories.
//!
//! - 5 columns of 44 DIP icons with centred 1–2 line labels under muted letter headers; the current
//!   letter sticks to the top. Missing icons sit on a quiet squircle well.
//! - Hover lifts a tile 2 DIP, a press sinks it; arrows walk the grid in 2D across sections.
//! - Pixel `SmoothScroll` with a content-space selection pill; a subtle A–Z strip jumps to a letter.

use aether_launcher::CatalogApp;
use aether_types::LauncherAction;

use super::{action_glyph, apps, clamp_radius, hover_fill, IdleKey, LaunchHit, LauncherView, Rect, BODY_BOTTOM, M, WIDTH};
use crate::scene::{Align, Canvas, Font};
use crate::start_deck::icon_path;

/// Grid columns.
pub const GRID_COLS: usize = 5;
/// Icon size of a tile in DIPs.
pub const GRID_ICON: f32 = 44.0;
/// Tile height: icon, then up to two label lines.
pub const CELL_H: f32 = 92.0;
pub const GAP_X: f32 = 8.0;
pub const GAP_Y: f32 = 6.0;
/// Letter header height.
pub const HEADER_H: f32 = 24.0;
/// Space after the last row of a section.
const SECTION_GAP: f32 = 6.0;
/// Width of the A–Z jump strip at the right edge.
pub const STRIP_W: f32 = 22.0;
/// Height of one letter in the strip.
const STRIP_STEP: f32 = 15.0;
/// Top of the grid viewport (below the segment control).
pub const LIST_Y: f32 = 108.0;
/// Icon top inside a tile.
const ICON_Y: f32 = 10.0;
/// First label line inside a tile.
const LABEL_Y: f32 = 58.0;
const LABEL_LINE: f32 = 14.0;

/// Grid viewport in window DIPs.
pub fn list_rect() -> Rect {
    Rect::new(M, LIST_Y, WIDTH - 2.0 * M - STRIP_W - 6.0, BODY_BOTTOM - LIST_Y)
}

/// Tile width.
pub fn cell_w() -> f32 {
    (list_rect().w - GAP_X * (GRID_COLS - 1) as f32) / GRID_COLS as f32
}

/// Grid rows needed for `count` apps.
fn rows_of(count: usize) -> usize {
    count.div_ceil(GRID_COLS)
}

/// Content height of a section with `count` apps (header, rows, trailing gap).
fn section_h(count: usize) -> f32 {
    let rows = rows_of(count);
    HEADER_H + rows as f32 * CELL_H + rows.saturating_sub(1) as f32 * GAP_Y + SECTION_GAP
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

impl Section {
    fn contains(&self, idx: usize) -> bool {
        (self.first..self.first + self.count).contains(&idx)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AzLayout {
    pub sections: Vec<Section>,
    pub height: f32,
}

impl AzLayout {
    fn section_of(&self, idx: usize) -> Option<(usize, &Section)> {
        self.sections.iter().enumerate().find(|(_, s)| s.contains(idx))
    }

    /// Content-space rect of app `idx`'s tile (x in window DIPs, y from the grid top).
    pub fn cell_rect(&self, idx: usize) -> Option<Rect> {
        let (_, s) = self.section_of(idx)?;
        let rel = idx - s.first;
        let (row, col) = (rel / GRID_COLS, rel % GRID_COLS);
        let list = list_rect();
        Some(Rect::new(
            list.x + col as f32 * (cell_w() + GAP_X),
            s.y + HEADER_H + row as f32 * (CELL_H + GAP_Y),
            cell_w(),
            CELL_H,
        ))
    }

    /// Content-space top of app `idx`'s tile.
    #[cfg(test)]
    pub fn row_top(&self, idx: usize) -> Option<f32> {
        self.cell_rect(idx).map(|r| r.y)
    }

    /// Section whose header is at or above content offset `y` (the sticky one).
    pub fn section_at(&self, y: f32) -> Option<&Section> {
        self.sections.iter().take_while(|s| s.y <= y).last()
    }

    /// Arrow navigation over `total` apps: ←/→ walk A–Z, ↑/↓ move a row keeping the column,
    /// crossing letter sections (a short row lands on its last tile). Clamps at both ends.
    pub fn step_grid(&self, sel: usize, total: usize, key: IdleKey) -> usize {
        if total == 0 {
            return 0;
        }
        let sel = sel.min(total - 1);
        let Some((si, s)) = self.section_of(sel) else { return sel };
        let rel = sel - s.first;
        let (row, col) = (rel / GRID_COLS, rel % GRID_COLS);
        let last_row = (s.count - 1) / GRID_COLS;
        let target = match key {
            IdleKey::Left => sel.saturating_sub(1),
            IdleKey::Right => sel + 1,
            IdleKey::Down if rel + GRID_COLS < s.count => sel + GRID_COLS,
            // A partial last row below: its last tile.
            IdleKey::Down if row < last_row => s.first + s.count - 1,
            IdleKey::Down => match self.sections.get(si + 1) {
                Some(next) => next.first + col.min(next.count - 1),
                None => sel,
            },
            IdleKey::Up if row > 0 => sel - GRID_COLS,
            IdleKey::Up => match si.checked_sub(1).and_then(|i| self.sections.get(i)) {
                Some(prev) => {
                    let start = (prev.count - 1) / GRID_COLS * GRID_COLS;
                    prev.first + (start + col).min(prev.count - 1)
                }
                None => sel,
            },
        };
        target.min(total - 1)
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
    for (idx, app) in apps.iter().enumerate() {
        let letter = letter_of(&app.name);
        match sections.last_mut() {
            Some(s) if s.letter == letter => s.count += 1,
            _ => sections.push(Section { letter, y: 0.0, first: idx, count: 1 }),
        }
    }
    let mut y = 0.0;
    for s in &mut sections {
        s.y = y;
        y += section_h(s.count);
    }
    AzLayout { sections, height: y }
}

/// What `LaunchApp` does for `app`.
pub fn action_of(app: &CatalogApp) -> LauncherAction {
    LauncherAction::LaunchApp { path: app.target.clone(), args: None }
}

/// Rect of strip letter `i` of `n`, centred vertically in the grid.
pub fn strip_rect(i: usize, n: usize) -> Rect {
    let list = list_rect();
    let step = STRIP_STEP.min(list.h / n.max(1) as f32);
    let h = step * n as f32;
    let top = list.y + ((list.h - h) * 0.5).max(0.0);
    Rect::new(WIDTH - M - STRIP_W, top + i as f32 * step, STRIP_W, step)
}

/// Draws the grid, sticky header and jump strip; pushes `App(i)` and `Jump(section)` hits.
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
        c.fill(pill, v.tokens.corner_radius.min(0.4 * pill.w.min(pill.h)), pal.pill_hover);
    }
    for s in &layout.sections {
        let header = list.y + s.y - v.scroll;
        if header > list.bottom() {
            break;
        }
        if header + section_h(s.count) < list.y {
            continue;
        }
        draw_header(c, Rect::new(list.x, header, list.w, HEADER_H), s.letter);
        for idx in s.first..s.first + s.count {
            let Some(cell) = layout.cell_rect(idx) else { continue };
            let r = Rect::new(cell.x, list.y + cell.y - v.scroll, cell.w, cell.h);
            if r.bottom() < list.y || r.y > list.bottom() {
                continue;
            }
            draw_tile(c, v, r, idx);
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
        let active = Some(s.letter) == current || c.hovered(&r);
        if active {
            c.fill(r, clamp_radius(4.0, r), pal.pill_bg);
        }
        let ink = if active { pal.text } else { pal.muted };
        c.text(r, s.letter.to_string(), Font::Small, ink, Align::Center);
        c.hit(r, LaunchHit::Jump(i));
    }
}

fn draw_header(c: &mut Canvas<LaunchHit>, r: Rect, letter: char) {
    let ink = c.pal.muted;
    c.text(Rect::new(r.x + 8.0, r.y + 4.0, r.w - 16.0, r.h - 4.0), letter.to_string(), Font::Small, ink, Align::Left);
}

/// One app tile: hover fill, lifted / pressed icon, centred 1–2 line label.
fn draw_tile(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, r: Rect, idx: usize) {
    let pal = c.pal;
    let app = &v.az[idx];
    if idx != v.az_sel && c.hovered(&r) {
        let fill = hover_fill(&pal);
        c.fill(r, v.tokens.corner_radius.min(0.4 * r.w.min(r.h)), fill);
    }
    let (lift, scale) = v.tiles.map_or((0.0, 1.0), |fx| (fx.lift(idx), fx.press.scale(idx)));
    let action = action_of(app);
    let icon_r = Rect::new((r.x + (r.w - GRID_ICON) * 0.5).round(), r.y + ICON_Y, GRID_ICON, GRID_ICON);
    c.with_transform(icon_r, scale, (0.0, -lift), |c| {
        apps::draw_app_icon(c, icon_r, v.icons, icon_path(&action), action_glyph(&action));
    });
    let w = r.w - 8.0;
    for (i, line) in super::wrap(&app.name, Font::Small, w, 2, v.measure).into_iter().enumerate() {
        let y = r.y + LABEL_Y + i as f32 * LABEL_LINE;
        c.text(Rect::new(r.x + 4.0, y, w, LABEL_LINE), line, Font::Small, pal.text, Align::Center);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str) -> CatalogApp {
        CatalogApp { name: name.into(), target: format!(r"C:\Apps\{name}.lnk"), packaged: false, last_used: None, uses: 0 }
    }

    fn named(names: &[&str]) -> Vec<CatalogApp> {
        names.iter().copied().map(app).collect()
    }

    #[test]
    fn sections_follow_first_letters_with_hash_for_the_rest() {
        let apps = named(&["7-Zip", "Alpha", "anchor", "Code", "Zed"]);
        let l = layout(&apps);
        let letters: Vec<char> = l.sections.iter().map(|s| s.letter).collect();
        assert_eq!(letters, ['#', 'A', 'C', 'Z']);
        assert_eq!(l.sections[1].count, 2);
        let one = HEADER_H + CELL_H + SECTION_GAP;
        assert_eq!(l.row_top(0), Some(HEADER_H));
        // "Alpha" and "anchor" share one row.
        assert_eq!(l.row_top(1), l.row_top(2));
        assert_eq!(l.row_top(3), Some(2.0 * one + HEADER_H));
        assert_eq!(l.height, 4.0 * one);
        assert_eq!(l.section_at(one + 1.0).map(|s| s.letter), Some('A'));
        assert_eq!(l.row_top(99), None);
        assert_eq!(l.cell_rect(99), None);
    }

    #[test]
    fn tiles_form_five_columns_inside_the_grid() {
        let names: Vec<String> = (0..12).map(|i| format!("App {i:02}")).collect();
        let apps: Vec<CatalogApp> = names.iter().map(|n| app(n)).collect();
        let l = layout(&apps);
        let list = list_rect();
        assert_eq!(l.sections.len(), 1);
        // 12 apps: rows of 5, 5, 2.
        let rows = 3.0;
        assert_eq!(l.height, HEADER_H + rows * CELL_H + (rows - 1.0) * GAP_Y + SECTION_GAP);
        for i in 0..12 {
            let r = l.cell_rect(i).unwrap();
            assert!(r.x >= list.x - 0.01 && r.right() <= list.right() + 0.01, "{i} {r:?}");
            assert_eq!(r.y, l.row_top(i).unwrap());
            assert_eq!((r.w, r.h), (cell_w(), CELL_H));
            assert!(GRID_ICON + 8.0 <= r.w, "icon fits");
        }
        let (a, b, f) = (l.cell_rect(0).unwrap(), l.cell_rect(4).unwrap(), l.cell_rect(5).unwrap());
        assert_eq!(a.y, b.y);
        assert_eq!(f.x, a.x);
        assert_eq!(f.y, a.y + CELL_H + GAP_Y);
        assert!((b.right() - list.right()).abs() < 0.01, "last column ends at the grid edge");
        // Neighbouring tiles never overlap.
        assert!(l.cell_rect(1).unwrap().x >= a.right() + GAP_X - 0.01);
        assert!(LABEL_Y + 2.0 * LABEL_LINE <= CELL_H, "two label lines fit");
    }

    #[test]
    fn arrows_walk_the_grid_across_sections() {
        // A: 7 apps (rows 5 + 2), B: 3 apps, C: 6 apps (rows 5 + 1).
        let mut names: Vec<String> = (0..7).map(|i| format!("A{i}")).collect();
        names.extend((0..3).map(|i| format!("B{i}")));
        names.extend((0..6).map(|i| format!("C{i}")));
        let apps: Vec<CatalogApp> = names.iter().map(|n| app(n)).collect();
        let l = layout(&apps);
        let n = apps.len();
        let step = |sel, k| l.step_grid(sel, n, k);
        // Left / right walk linearly and clamp at the ends.
        assert_eq!(step(0, IdleKey::Left), 0);
        assert_eq!(step(4, IdleKey::Right), 5);
        assert_eq!(step(n - 1, IdleKey::Right), n - 1);
        // Down inside a section keeps the column.
        assert_eq!(step(1, IdleKey::Down), 6);
        // Down from a tile over the short row's gap lands on its last tile.
        assert_eq!(step(4, IdleKey::Down), 6);
        // Down from the last row crosses into the next section, column kept or clamped.
        assert_eq!(step(5, IdleKey::Down), 7);
        assert_eq!(step(6, IdleKey::Down), 8);
        assert_eq!(step(9, IdleKey::Down), 12);
        // Up mirrors it: first row of a section goes to the previous section's last row.
        assert_eq!(step(8, IdleKey::Up), 6);
        assert_eq!(step(7, IdleKey::Up), 5);
        assert_eq!(step(14, IdleKey::Up), 9);
        assert_eq!(step(10, IdleKey::Up), 7);
        assert_eq!(step(15, IdleKey::Up), 10);
        assert_eq!(step(6, IdleKey::Up), 1);
        // Edges stay put.
        assert_eq!(step(2, IdleKey::Up), 2);
        assert_eq!(step(15, IdleKey::Down), 15);
        assert_eq!(l.step_grid(0, 0, IdleKey::Down), 0);
        for sel in 0..n + 3 {
            for k in [IdleKey::Left, IdleKey::Right, IdleKey::Up, IdleKey::Down] {
                assert!(step(sel, k) < n);
            }
        }
        // Down then up returns to the same column where both rows are full.
        assert_eq!(step(step(1, IdleKey::Down), IdleKey::Up), 1);
    }

    #[test]
    fn strip_and_list_never_overlap() {
        let list = list_rect();
        for n in [1, 5, 27] {
            for i in 0..n {
                let r = strip_rect(i, n);
                assert!(r.x >= list.right(), "{r:?}");
                assert!(r.right() <= WIDTH - M + 0.01, "{r:?}");
                assert!(r.y >= list.y - 0.01 && r.bottom() <= list.bottom() + 0.01, "{n} {i} {r:?}");
                assert!(clamp_radius(4.0, r) <= 0.4 * r.w.min(r.h) + 0.01);
            }
        }
    }
}
