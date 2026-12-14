//! Apps page, Pinned view (`LauncherMode::Apps`): a 6 × 3 squircle grid of up to 18 pins from
//! `[app_menu] pinned`, then a 2 × 2 Recent grid from launch history.
//!
//! - Pins reorder by Shift+drag (live reflow preview) or `Ctrl+Shift+←/→`; the order is written back
//!   to `[app_menu] pinned` ([`reordered_refs`]).
//! - Arrow keys walk pins then recents as one index space ([`step_grid`]).

use std::path::Path;

use aether_launcher::{AppsCatalog, CatalogApp};
use aether_ui::motion::{preset, Motion, PressFeedback};
use aether_types::{AppRef, Config, LauncherAction};

use super::{action_glyph, hover_fill, icon_slot, IconMap, IdleKey, LaunchHit, LauncherView, Rect, M, WIDTH};
use crate::scene::{Align, Canvas, Font};
use crate::start_deck::{self, icon_path};

/// Pins shown in the grid.
pub const MAX_PINS: usize = 18;
pub const COLS: usize = 6;
pub const RECENT_COLS: usize = 2;
pub const MAX_RECENTS: usize = 4;
/// Pin and recent icon sizes in DIPs.
pub const PIN_ICON: f32 = 40.0;
pub const RECENT_ICON: f32 = 32.0;

const GRID_Y: f32 = 112.0;
const GAP_X: f32 = 8.0;
const GAP_Y: f32 = 4.0;
const CELL_H: f32 = 80.0;
const RECENT_LABEL_Y: f32 = 372.0;
const RECENT_Y: f32 = 392.0;
const RECENT_H: f32 = 54.0;
/// Pointer travel (DIPs) before a press on a pin becomes a drag.
pub const DRAG_SLOP: f32 = 4.0;
/// Hover lift of a pin tile (DIP, translate only).
pub const HOVER_LIFT: f32 = 2.0;

/// Hover lift and press feedback of the pin tiles, keyed by pin index. Fills and icons lift and
/// press; titles only lift (text never scales).
#[derive(Debug, Clone, Default)]
pub struct TileFx {
    hovered: Option<usize>,
    lift: Motion<usize>,
    pub press: PressFeedback<usize>,
}

impl TileFx {
    /// Pointer moved onto pin `idx` (`None` = off every pin); `true` when the target changed.
    pub fn hover(&mut self, idx: Option<usize>) -> bool {
        if idx == self.hovered {
            return false;
        }
        if let Some(old) = self.hovered {
            self.lift.to(old, 0.0, preset::HOVER);
        }
        if let Some(new) = idx {
            self.lift.to_from(new, 0.0, 1.0, preset::HOVER);
        }
        self.hovered = idx;
        true
    }

    pub fn set_animate(&mut self, on: bool) {
        self.lift.enabled = on;
        self.press.set_animate(on);
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let lift = self.lift.step(dt);
        self.press.step(dt) | lift
    }

    pub fn is_moving(&self) -> bool {
        !self.lift.is_idle() || self.press.is_moving()
    }

    /// Upward lift of pin `idx` in DIPs (`0..=HOVER_LIFT`).
    pub fn lift(&self, idx: usize) -> f32 {
        HOVER_LIFT * self.lift.get(idx).clamp(0.0, 1.0)
    }
}

/// One pin of the grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinTile {
    pub title: String,
    pub action: LauncherAction,
    /// Local path or `shell:AppsFolder\…` item for the icon.
    pub icon: Option<String>,
}

/// One recently or frequently launched app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentTile {
    pub title: String,
    pub action: LauncherAction,
    pub icon: Option<String>,
    /// "5 min ago", "Yesterday", ...
    pub when: String,
    /// True when backed by tracked usage counts (`uses > 0`).
    pub frequent: bool,
}

/// Case-insensitive file name and stem of `path` (`None` for 0–1 char generic leaves).
fn leaf_names(path: &str) -> Option<(String, String)> {
    let p = Path::new(path.trim());
    let name = p.file_name()?.to_string_lossy().to_ascii_lowercase();
    let stem = p.file_stem().map_or_else(|| name.clone(), |s| s.to_string_lossy().to_ascii_lowercase());
    (stem.chars().count() >= 2).then_some((name, stem))
}

/// Installed app a pin key stands for: the exact target, else the same exe / shortcut name
/// (`obs64.exe`, `localsend_app.exe`, `FPilot`), else the same display name (`Terminal` is also
/// `Windows Terminal`).
pub fn catalog_match<'a>(catalog: &'a AppsCatalog, key: &str, title: &str) -> Option<&'a CatalogApp> {
    if let Some(app) = catalog.find(key) {
        return Some(app);
    }
    if let Some((name, stem)) = leaf_names(key) {
        let hit = catalog.apps.iter().find(|a| {
            leaf_names(&a.target).is_some_and(|(n, s)| n == name || s == stem || s == name || n == stem)
        });
        if hit.is_some() {
            return hit;
        }
    }
    let title = title.trim();
    if title.chars().count() < 2 {
        return None;
    }
    let alias = (title.eq_ignore_ascii_case("Terminal")).then_some("Windows Terminal");
    catalog
        .apps
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(title))
        .or_else(|| alias.and_then(|t| catalog.apps.iter().find(|a| a.name.eq_ignore_ascii_case(t))))
}

/// Pins in display order. An exact catalog entry names the pin; any matching entry lends its real
/// shell icon to pins whose action has none of its own (Terminal, OBS Studio, LocalSend, ...).
pub fn pins(cfg: &Config, catalog: Option<&AppsCatalog>) -> Vec<PinTile> {
    let mut out: Vec<PinTile> = Vec::new();
    for key in start_deck::pin_keys(cfg).into_iter().take(MAX_PINS) {
        let (mut title, action) = start_deck::resolve_pin(&key, cfg);
        if out.iter().any(|p| p.action == action) {
            continue;
        }
        let matched = catalog.and_then(|c| catalog_match(c, &key, &title));
        if let Some(app) = catalog.and_then(|c| c.find(&key)) {
            title = app.name.clone();
        }
        let icon = icon_path(&action)
            .map(str::to_string)
            .or_else(|| matched.and_then(|app| icon_path(&super::all_apps::action_of(app)).map(str::to_string)));
        out.push(PinTile { title, action, icon });
    }
    out
}

/// Icon of an app tile: the shell bitmap when loaded, else its glyph on a quiet squircle well, so a
/// missing or still-loading icon never looks bare.
pub(super) fn draw_app_icon(c: &mut Canvas<LaunchHit>, r: Rect, icons: &IconMap, path: Option<&str>, glyph: &str) {
    if path.is_some_and(|p| icons.contains_key(p)) {
        icon_slot(c, r, icons, path, glyph);
        return;
    }
    let well = c.pal.pill_bg;
    c.fill(r, (r.w * 0.28).min(0.4 * r.w.min(r.h)), well);
    icon_slot(c, r, icons, None, glyph);
}

/// Most used / recently launched apps that are not pinned (hidden when `show_recent` is off).
pub fn recents(cfg: &Config, catalog: Option<&AppsCatalog>, now: u64) -> Vec<RecentTile> {
    let Some(catalog) = catalog.filter(|_| cfg.app_menu.show_recent) else { return Vec::new() };
    let limit = MAX_RECENTS.min(usize::from(cfg.app_menu.recent_limit));
    catalog
        .most_used_apps(catalog.apps.len(), now)
        .into_iter()
        .map(|app| (app, LauncherAction::LaunchApp { path: app.target.clone(), args: None }))
        .filter(|(_, action)| !start_deck::is_pinned(cfg, action))
        .take(limit)
        .map(|(app, action)| RecentTile {
            title: app.name.clone(),
            icon: icon_path(&action).map(str::to_string),
            action,
            when: app
                .last_used
                .map(|t| relative_time(now, t))
                .unwrap_or_else(|| if app.uses == 1 { "1 launch".into() } else if app.uses > 1 { format!("{} launches", app.uses) } else { String::new() }),
            frequent: app.uses > 0,
        })
        .collect()
}

/// "Just now", "12 min ago", "3 h ago", "Yesterday", "4 days ago", "3 weeks ago", "Long ago".
pub fn relative_time(now: u64, then: u64) -> String {
    let d = now.saturating_sub(then);
    match d {
        0..60 => "Just now".into(),
        60..3600 => format!("{} min ago", d / 60),
        3600..86_400 => format!("{} h ago", d / 3600),
        86_400..172_800 => "Yesterday".into(),
        172_800..1_209_600 => format!("{} days ago", d / 86_400),
        1_209_600..5_184_000 => format!("{} weeks ago", d / 604_800),
        _ => "Long ago".into(),
    }
}

fn cell_w() -> f32 {
    (WIDTH - 2.0 * M - GAP_X * (COLS - 1) as f32) / COLS as f32
}

/// Rect of pin slot `i` (row-major).
pub fn pin_rect(i: usize) -> Rect {
    let (row, col) = (i / COLS, i % COLS);
    Rect::new(M + col as f32 * (cell_w() + GAP_X), GRID_Y + row as f32 * (CELL_H + GAP_Y), cell_w(), CELL_H)
}

/// Rect of recent slot `i`.
pub fn recent_rect(i: usize) -> Rect {
    let w = (WIDTH - 2.0 * M - GAP_X) / RECENT_COLS as f32;
    let (row, col) = (i / RECENT_COLS, i % RECENT_COLS);
    Rect::new(M + col as f32 * (w + GAP_X), RECENT_Y + row as f32 * RECENT_H, w, RECENT_H)
}

/// Rect of combined index `sel` (pins first, then recents).
pub fn grid_rect(sel: usize, pins: usize) -> Rect {
    if sel < pins {
        pin_rect(sel)
    } else {
        recent_rect(sel - pins)
    }
}

/// Pin slot nearest to `(x, y)` among `n` pins (for drag reordering).
pub fn slot_at((x, y): (f32, f32), n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let col = ((x - M) / (cell_w() + GAP_X)).floor().clamp(0.0, (COLS - 1) as f32) as usize;
    let rows = n.div_ceil(COLS);
    let row = ((y - GRID_Y) / (CELL_H + GAP_Y)).floor().clamp(0.0, (rows - 1) as f32) as usize;
    (row * COLS + col).min(n - 1)
}

/// `v` with the element at `from` moved to `to`.
pub fn moved<T: Clone>(v: &[T], from: usize, to: usize) -> Vec<T> {
    let mut out = v.to_vec();
    if from < out.len() && to < out.len() && from != to {
        let x = out.remove(from);
        out.insert(to, x);
    }
    out
}

/// `[app_menu] pinned` after moving visible pin `from` to `to`. Entries past the grid (or
/// duplicates) keep their place at the end, so nothing the user pinned is ever dropped.
pub fn reordered_refs(cfg: &Config, from: usize, to: usize) -> Vec<AppRef> {
    let keys: Vec<String> = start_deck::pin_keys(cfg).into_iter().take(MAX_PINS).collect();
    let mut out: Vec<AppRef> = moved(&keys, from, to).iter().map(|k| start_deck::key_ref(k)).collect();
    for r in &cfg.app_menu.pinned {
        let key = start_deck::ref_key(r);
        if !keys.iter().any(|k| k.eq_ignore_ascii_case(&key)) {
            out.push(r.clone());
        }
    }
    out
}

/// Arrow navigation: ←/→ inside the current grid, ↑/↓ by row, crossing between pins and recents.
pub fn step_grid(sel: usize, pins: usize, recents: usize, key: IdleKey) -> usize {
    let total = pins + recents;
    if total == 0 {
        return 0;
    }
    let sel = sel.min(total - 1);
    let in_pins = sel < pins;
    let (cols, base, len) = if in_pins { (COLS, 0, pins) } else { (RECENT_COLS, pins, recents) };
    let i = sel - base;
    match key {
        IdleKey::Left => base + i.saturating_sub(1),
        IdleKey::Right => base + (i + 1).min(len - 1),
        IdleKey::Up if i >= cols => base + i - cols,
        IdleKey::Up if !in_pins && pins > 0 => {
            // Into the last pin row, same column where possible.
            let last_row = (pins - 1) / COLS * COLS;
            (last_row + i.min(COLS - 1)).min(pins - 1)
        }
        IdleKey::Up => sel,
        IdleKey::Down if i + cols < len => base + i + cols,
        IdleKey::Down if in_pins && recents > 0 && i / cols == (len - 1) / cols => pins + (i % COLS).min(recents - 1),
        IdleKey::Down if in_pins && i / cols < (len - 1) / cols => len - 1,
        IdleKey::Down => sel,
    }
}

/// Draws the Pinned view: grid, then Recent. Pushes `Pin(i)` / `Recent(i)` hits.
pub(super) fn draw(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) {
    let pal = c.pal;
    let pins = v.pins;
    if pins.is_empty() {
        let r = Rect::new(M, GRID_Y + 96.0, WIDTH - 2.0 * M, 20.0);
        c.text(r, "Pin apps from All apps, or right-click any app", Font::Small, pal.muted, Align::Center);
    }
    // Live reflow while dragging: the dragged pin sits where it would land.
    let order: Vec<usize> = match v.drag {
        Some((from, over)) => moved(&(0..pins.len()).collect::<Vec<_>>(), from, over),
        None => (0..pins.len()).collect(),
    };
    let selected = (v.grid_sel < pins.len() + v.recents.len()).then_some(v.grid_sel);
    if let Some(pill) = v.pill.filter(|_| v.drag.is_none() && selected.is_some()) {
        let r = if selected.is_some_and(|s| s < pins.len()) { v.tokens.corner_radius } else { v.tokens.pill_radius };
        c.fill(pill, r.min(0.4 * pill.w.min(pill.h)), pal.pill_hover);
    }
    for (slot, &idx) in order.iter().enumerate() {
        let r = pin_rect(slot);
        let tile = &pins[idx];
        let dragged = v.drag.is_some_and(|(from, _)| from == idx);
        if dragged {
            c.fill(r, v.tokens.corner_radius.min(0.4 * r.w.min(r.h)), pal.pill_hover);
        } else if selected != Some(idx) && c.hovered(&r) && v.drag.is_none() {
            let fill = hover_fill(&pal);
            c.fill(r, v.tokens.corner_radius.min(0.4 * r.w.min(r.h)), fill);
        }
        let (lift, scale) = match v.tiles.filter(|_| !dragged && v.drag.is_none()) {
            Some(fx) => (fx.lift(idx), fx.press.scale(idx)),
            None => (0.0, 1.0),
        };
        let icon_r = Rect::new((r.x + (r.w - PIN_ICON) * 0.5).round(), r.y + 8.0, PIN_ICON, PIN_ICON);
        // Hover lifts the icon 2 DIP; a press sinks it. Text stays grounded (never lifted or scaled).
        c.with_transform(icon_r, scale, (0.0, -lift), |c| {
            draw_app_icon(c, icon_r, v.icons, tile.icon.as_deref(), action_glyph(&tile.action));
        });
        c.text(Rect::new(r.x + 4.0, r.y + 52.0, r.w - 8.0, 20.0), &*tile.title, Font::Small, pal.text, Align::Center);
        c.hit(r, LaunchHit::Pin(idx));
    }

    if v.recents.is_empty() {
        return;
    }
    let heading = if v.recents.iter().any(|r| r.frequent) { "Most used" } else { "Recent" };
    c.text(Rect::new(M + 4.0, RECENT_LABEL_Y, 200.0, 16.0), heading, Font::Small, pal.muted, Align::Left);
    for (i, tile) in v.recents.iter().enumerate() {
        let r = recent_rect(i);
        if selected != Some(pins.len() + i) && c.hovered(&r) {
            let fill = hover_fill(&pal);
            c.fill(r, v.tokens.pill_radius.min(0.4 * r.h), fill);
        }
        let icon_r = Rect::new(r.x + 12.0, r.y + (r.h - RECENT_ICON) * 0.5, RECENT_ICON, RECENT_ICON);
        icon_slot(c, icon_r, v.icons, tile.icon.as_deref(), action_glyph(&tile.action));
        let x = icon_r.right() + 12.0;
        let w = r.right() - 12.0 - x;
        c.text(Rect::new(x, r.y + 8.0, w, 20.0), &*tile.title, Font::Ui, pal.text, Align::Left);
        c.text(Rect::new(x, r.y + 28.0, w, 18.0), &*tile.when, Font::Small, pal.muted, Align::Left);
        c.hit(r, LaunchHit::Recent(i));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::FOOTER_Y;

    fn cfg_with(keys: &[&str]) -> Config {
        let mut cfg = Config::default();
        cfg.app_menu.pinned = keys.iter().map(|k| start_deck::key_ref(k)).collect();
        cfg
    }

    #[test]
    fn grid_is_six_by_three_inside_the_body() {
        for i in 0..MAX_PINS {
            let r = pin_rect(i);
            assert!(r.x >= M - 0.01 && r.right() <= WIDTH - M + 0.01, "{r:?}");
            assert!(r.bottom() < RECENT_LABEL_Y, "{r:?}");
        }
        assert_eq!(pin_rect(5).y, pin_rect(0).y);
        assert!(pin_rect(6).y > pin_rect(0).y);
        for i in 0..MAX_RECENTS {
            let r = recent_rect(i);
            assert!(r.y >= RECENT_LABEL_Y + 16.0 && r.bottom() <= FOOTER_Y - 8.0, "{r:?}");
            assert_eq!(r.h, 54.0);
        }
    }

    #[test]
    fn pins_take_catalog_names_and_cap_at_eighteen() {
        let keys: Vec<String> = (0..25).map(|i| format!(r"C:\Pins\Tool {i}.lnk")).collect();
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        assert_eq!(pins(&cfg_with(&refs), None).len(), MAX_PINS);
        let calc = r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        let catalog = AppsCatalog {
            apps: vec![aether_launcher::CatalogApp { name: "Calculator".into(), target: calc.into(), packaged: true, last_used: Some(5), uses: 0 }],
            generation: 1,
        };
        let p = pins(&cfg_with(&[calc]), Some(&catalog));
        assert_eq!(p[0].title, "Calculator");
        assert_eq!(p[0].icon.as_deref(), Some(calc));
        // Pinned apps are not repeated under Recent.
        assert!(recents(&cfg_with(&[calc]), Some(&catalog), 100).is_empty());
        let r = recents(&cfg_with(&[]), Some(&catalog), 65);
        assert_eq!((r[0].title.as_str(), r[0].when.as_str()), ("Calculator", "1 min ago"));
    }

    #[test]
    fn alias_and_exe_pins_borrow_real_catalog_icons() {
        let terminal = r"shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App";
        let obs = r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\OBS Studio\OBS Studio (64bit).lnk";
        let localsend = r"C:\Program Files\LocalSend\localsend_app.exe";
        let fpilot = r"C:\Users\Public\Desktop\FPilot.lnk";
        let app = |name: &str, target: &str| aether_launcher::CatalogApp {
            name: name.into(),
            target: target.into(),
            packaged: target.starts_with("shell:"),
            last_used: None,
            uses: 0,
        };
        let catalog = AppsCatalog {
            apps: vec![
                app("FPilot", fpilot),
                app("LocalSend", localsend),
                app("OBS Studio", obs),
                app("Windows Terminal", terminal),
                app("X", r"C:\x.lnk"),
            ],
            generation: 1,
        };
        let p = pins(&cfg_with(&["wt.exe", "obs64.exe", "localsend_app.exe", "FPilot", "nothing.exe"]), Some(&catalog));
        let icons: Vec<Option<&str>> = p.iter().map(|t| t.icon.as_deref()).collect();
        assert_eq!(icons, [Some(terminal), Some(obs), Some(localsend), Some(fpilot), None]);
        // Built-in names stay; only exact targets rename a pin.
        assert_eq!(p[0].title, "Terminal");
        assert_eq!(p[1].title, "OBS Studio");
        // Matching rules: exact target, exe/shortcut leaf, then display name.
        assert_eq!(catalog_match(&catalog, &localsend.to_uppercase(), "").map(|a| a.name.as_str()), Some("LocalSend"));
        assert_eq!(catalog_match(&catalog, r"D:\Portable\LOCALSEND_APP.EXE", "").map(|a| a.name.as_str()), Some("LocalSend"));
        assert_eq!(catalog_match(&catalog, "fpilot.exe", "").map(|a| a.name.as_str()), Some("FPilot"));
        assert_eq!(catalog_match(&catalog, "wt.exe", "terminal").map(|a| a.name.as_str()), Some("Windows Terminal"));
        assert!(catalog_match(&catalog, "x", "").is_none(), "one-letter leaves never match");
        assert!(catalog_match(&catalog, "nothing.exe", "Nothing").is_none());
    }

    #[test]
    fn reorder_moves_one_pin_and_keeps_the_rest() {
        assert_eq!(moved(&[1, 2, 3, 4], 0, 2), [2, 3, 1, 4]);
        assert_eq!(moved(&[1, 2, 3], 2, 0), [3, 1, 2]);
        assert_eq!(moved(&[1, 2], 5, 0), [1, 2]);
        let cfg = cfg_with(&["a.exe", "b.exe", "c.exe"]);
        let keys: Vec<String> = reordered_refs(&cfg, 2, 0).iter().map(start_deck::ref_key).collect();
        assert_eq!(keys, ["c.exe", "a.exe", "b.exe"]);
    }

    #[test]
    fn arrows_walk_pins_then_recents() {
        let (p, r) = (8, 3);
        assert_eq!(step_grid(0, p, r, IdleKey::Right), 1);
        assert_eq!(step_grid(0, p, r, IdleKey::Left), 0);
        assert_eq!(step_grid(1, p, r, IdleKey::Down), 7);
        assert_eq!(step_grid(7, p, r, IdleKey::Down), p + 1);
        assert_eq!(step_grid(p, p, r, IdleKey::Up), 6);
        assert_eq!(step_grid(p, p, r, IdleKey::Down), p + 2);
        assert_eq!(step_grid(p + 2, p, r, IdleKey::Right), p + 2);
        assert_eq!(step_grid(0, 0, 0, IdleKey::Down), 0);
        for sel in 0..p + r + 2 {
            for k in [IdleKey::Left, IdleKey::Right, IdleKey::Up, IdleKey::Down] {
                assert!(step_grid(sel, p, r, k) < p + r);
            }
        }
    }

    #[test]
    fn drag_slots_follow_the_pointer() {
        let r = pin_rect(7);
        assert_eq!(slot_at((r.x + 5.0, r.y + 5.0), 12), 7);
        assert_eq!(slot_at((r.x + 5.0, r.y + 5.0), 5), 1);
        assert_eq!(slot_at((-50.0, -50.0), 12), 0);
        assert_eq!(slot_at((0.0, 0.0), 0), 0);
    }

    #[test]
    fn tile_fx_lifts_two_dip_and_settles() {
        let mut fx = TileFx::default();
        assert!(fx.hover(Some(3)) && !fx.hover(Some(3)), "repeats never restart motion");
        fx.press.press(3);
        let mut n = 0;
        while fx.step(1.0 / 60.0) {
            n += 1;
            assert!(n < 120);
        }
        assert!((fx.lift(3) - HOVER_LIFT).abs() < 1e-3 && fx.lift(4) == 0.0);
        assert!(fx.press.scale(3) < 1.0 && fx.press.scale(3) >= aether_ui::motion::PRESS_MIN_SCALE);
        fx.press.release_all();
        fx.hover(None);
        while fx.step(1.0 / 60.0) {}
        assert_eq!(fx.lift(3), 0.0);
        assert!(!fx.is_moving() && fx.press.is_empty());
    }

    #[test]
    fn relative_times_read_naturally() {
        assert_eq!(relative_time(100, 90), "Just now");
        assert_eq!(relative_time(10_000, 10_000 - 7200), "2 h ago");
        assert_eq!(relative_time(200_000, 200_000 - 90_000), "Yesterday");
        assert_eq!(relative_time(1_000_000, 1_000_000 - 3 * 86_400), "3 days ago");
        assert_eq!(relative_time(5, 10), "Just now");
    }
}
