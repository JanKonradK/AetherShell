//! Interactive composer over `Config::bar_layout`.

use aether_types::{BarDisplayMode, BarLayoutConfig, BarModuleId, BarZone, ThemePalette};
use aether_ui::scene::{Align, FontRole, Rect};
use aether_ui::widgets::{
    is_valid_custom_glyph, Badge, Button, ButtonStyle, IconPicker, TabItem, TabStripMode, Tabs, Toggle, Tone,
    GLYPH_DOWN, GLYPH_REMOVE, GLYPH_UP,
};

use super::{Act, Disclosure, Field, Item, Ui, GROUP_GAP, ROW_PAD};

/// Copy of the one-row v5.1 notice.
pub const NOTICE_TEXT: &str = "Clock and date moved to the center";
pub const NOTICE_CLEAN: &str = "Use clean layout";
pub const NOTICE_UNDO: &str = "Undo";
/// Ids drawn by dedicated controls, not by the trailing "Bar" rows.
const CUSTOM_ROWS: [&str; 8] = ["clock_date", "twelve_hour_clock", "show_seconds", "bar.layout", "bar.reset", "bar.quick_action", "bar.layout_preset", "bar.clear_usage"];
/// Segoe Fluent "More" (`…`).
const GLYPH_MORE: &str = "\u{E712}";

pub const ZONES: [BarZone; 3] = [BarZone::Left, BarZone::Center, BarZone::Right];

/// Step between stored `order` values, leaving room for hand edits.
const ORDER_STEP: u16 = 10;

fn zone_label(z: BarZone) -> &'static str {
    match z {
        BarZone::Left => "Left",
        BarZone::Center => "Center",
        BarZone::Right => "Right",
    }
}

fn mode_label(m: BarDisplayMode) -> &'static str {
    match m {
        BarDisplayMode::IconAndText => "Icon + text",
        BarDisplayMode::IconOnly => "Icon only",
        BarDisplayMode::TextOnly => "Text only",
    }
}

/// Display name and fallback glyph.
pub(crate) fn module_info(id: &BarModuleId) -> (&str, &'static str) {
    match id {
        BarModuleId::Clock => ("Clock", "\u{E823}"),
        BarModuleId::Cpu => ("CPU", "\u{EEA1}"),
        BarModuleId::Ram => ("Memory", "\u{EEA0}"),
        BarModuleId::Gpu => ("GPU", "\u{E7F4}"),
        BarModuleId::Network => ("Network", "\u{E968}"),
        BarModuleId::Audio => ("Audio", "\u{E767}"),
        BarModuleId::Keyboard => ("Keyboard", "\u{E765}"),
        BarModuleId::AiUsage => ("AI usage", "\u{E99A}"),
        BarModuleId::Gaming => ("Gaming", "\u{E7FC}"),
        BarModuleId::Focus => ("Focus", "\u{E945}"),
        BarModuleId::Files => ("Files", "\u{E8B7}"),
        BarModuleId::Captures => ("Captures", "\u{E722}"),
        BarModuleId::Notifications => ("Notifications", "\u{EA8F}"),
        BarModuleId::Lens => ("Lens", "\u{E721}"),
        BarModuleId::Launcher => ("Launcher", "\u{E8A9}"),
        BarModuleId::Settings => ("Settings", "\u{E713}"),
        BarModuleId::Custom(name) => (name, "\u{E734}"),
        BarModuleId::AppTitle => ("App title", "\u{E737}"),
        BarModuleId::StatusCluster => ("Status", "\u{E9E9}"),
        BarModuleId::TrayPeek => ("Tray", "\u{E76C}"),
        BarModuleId::Island => ("Activity", "\u{E7C4}"),
        BarModuleId::QuickAction => ("Quick action", "\u{E722}"),
        BarModuleId::Spotlight => ("Spotlight", "\u{E721}"),
        BarModuleId::WindowPicker => ("Switch windows", "\u{E7C4}"),
        BarModuleId::QuickNote => ("Quick note", "\u{E70B}"),
        BarModuleId::ShowDesktop => ("Show desktop", "\u{E7F4}"),
        BarModuleId::Unknown(name) => (name, "\u{E9CE}"),
    }
}

/// Indices into `layout.modules` of one zone in visual order (omitting retired/unknown ids so
/// old configs round-trip without showing dead rows in the Bar Composer or bar preview).
pub fn zone_modules(layout: &BarLayoutConfig, zone: BarZone) -> Vec<usize> {
    let mut v: Vec<usize> = (0..layout.modules.len())
        .filter(|i| layout.modules[*i].zone == zone && !matches!(layout.modules[*i].id, BarModuleId::Unknown(_)))
        .collect();
    v.sort_by_key(|i| (layout.modules[*i].order, *i));
    v
}

fn renumber(layout: &mut BarLayoutConfig, order: &[usize]) {
    for (slot, i) in order.iter().enumerate() {
        let n = u16::try_from(slot + 1).unwrap_or(u16::MAX);
        layout.modules[*i].order = n.saturating_mul(ORDER_STEP);
    }
}

/// Moves a module one slot up or down within its zone.
pub fn reorder(layout: &mut BarLayoutConfig, index: usize, down: bool) -> bool {
    let Some(zone) = layout.modules.get(index).map(|m| m.zone) else { return false };
    let mut order = zone_modules(layout, zone);
    let Some(pos) = order.iter().position(|i| *i == index) else { return false };
    let target = if down { pos + 1 } else { pos.wrapping_sub(1) };
    if target >= order.len() {
        return false;
    }
    order.swap(pos, target);
    renumber(layout, &order);
    true
}

/// Moves a module to the end of the next zone (Left, Center, Right, then Left again).
pub fn cycle_zone(layout: &mut BarLayoutConfig, index: usize) -> bool {
    let Some(zone) = layout.modules.get(index).map(|m| m.zone) else { return false };
    let next = match zone {
        BarZone::Left => BarZone::Center,
        BarZone::Center => BarZone::Right,
        BarZone::Right => BarZone::Left,
    };
    let mut order = zone_modules(layout, next);
    order.push(index);
    layout.modules[index].zone = next;
    renumber(layout, &order);
    true
}

pub fn toggle_visible(layout: &mut BarLayoutConfig, index: usize) -> bool {
    let Some(m) = layout.modules.get_mut(index) else { return false };
    m.visible = !m.visible;
    true
}

pub fn cycle_mode(layout: &mut BarLayoutConfig, index: usize) -> bool {
    let Some(m) = layout.modules.get_mut(index) else { return false };
    m.display_mode = match m.display_mode {
        BarDisplayMode::IconAndText => BarDisplayMode::IconOnly,
        BarDisplayMode::IconOnly => BarDisplayMode::TextOnly,
        BarDisplayMode::TextOnly => BarDisplayMode::IconAndText,
    };
    true
}

/// Sets a custom glyph, or clears it with `None`. Anything but one grapheme is rejected.
pub fn set_icon(layout: &mut BarLayoutConfig, index: usize, glyph: Option<&str>) -> bool {
    let glyph = glyph.map(str::trim);
    if glyph.is_some_and(|g| !is_valid_custom_glyph(g)) {
        return false;
    }
    let Some(m) = layout.modules.get_mut(index) else { return false };
    m.icon = glyph.map(str::to_string);
    true
}

/// Sets the label override; blank restores the live label.
pub fn set_label(layout: &mut BarLayoutConfig, index: usize, label: &str) -> bool {
    let Some(m) = layout.modules.get_mut(index) else { return false };
    let label = label.trim();
    m.label = (!label.is_empty()).then(|| label.to_string());
    true
}

pub fn reset(layout: &mut BarLayoutConfig) {
    *layout = BarLayoutConfig::default();
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    migration_notice(ui);
    ui.card("", &[Item::Spec("bar.layout_preset"), Item::Spec("bar.quick_action")]);
    ui.card("Clock", &[Item::Spec("clock_date"), Item::Spec("twelve_hour_clock"), Item::Spec("show_seconds")]);
    let s = ui.s();
    let h = ui.control_h();
    ui.y += GROUP_GAP * s;
    let strip = ui.take(h, 4.0 * s);
    let items = ["All", "Left", "Center", "Right"].map(|label| TabItem { label, icon: None });
    let selected = ui.st.zone.and_then(|z| ZONES.iter().position(|x| *x == z)).map_or(0, |i| i + 1);
    Tabs { items: &items, selected, mode: TabStripMode::Horizontal }.draw(
        &mut ui.c,
        Rect { w: strip.w - h - 10.0 * s, ..strip },
        |i| Act::Zone(i.checked_sub(1).map(|z| ZONES[z])),
    );
    // Destructive actions never rest on screen: Reset lives in this menu and asks first.
    let more = Rect::new(strip.right() - h, strip.y, h, h);
    Button::new("", ButtonStyle::Ghost).icon(GLYPH_MORE).draw(&mut ui.c, more, Some(Act::BarMore));
    if ui.st.confirm_reset_bar {
        confirm_reset(ui);
    }

    for zone in ZONES {
        if ui.st.zone.is_some_and(|z| z != zone) {
            continue;
        }
        let order = zone_modules(&ui.cfg.bar_layout, zone);
        ui.group(&format!("{} zone", zone_label(zone)));
        if order.is_empty() {
            ui.note("Empty. Use a module's zone button to move it here.");
        }
        for (pos, i) in order.iter().enumerate() {
            module_row(ui, *i, pos > 0, pos + 1 < order.len());
            if ui.st.module == Some(*i) {
                editor(ui, *i);
            }
        }
    }
    ui.group("Bar");
    ui.section_rows("bar", &CUSTOM_ROWS);
    ui.card("", &[Item::More(Disclosure::Usage, "Usage history", &[Item::Spec("bar.clear_usage")])]);
}

/// Right-aligned buttons inside `r` (in reading order); returns the x left of them.
fn buttons(ui: &mut Ui<'_>, r: Rect, list: &[(&str, ButtonStyle, Act)]) -> f32 {
    let s = ui.s();
    let h = ui.control_h().min(r.h - 4.0);
    let mut x = r.right() - ROW_PAD * s;
    for (label, style, act) in list.iter().rev() {
        let w = (ui.measure)(label, FontRole::Body) + 28.0 * s;
        let b = Rect::new(x - w, r.y + (r.h - h) * 0.5, w, h);
        Button::new(label, *style).draw(&mut ui.c, b, Some(*act));
        x = b.x - 8.0 * s;
    }
    x
}

/// Second step of "Reset bar layout" (opened from the "…" menu).
fn confirm_reset(ui: &mut Ui<'_>) {
    let s = ui.s();
    let row = ui.row_h(false);
    let r = ui.take(row, 4.0 * s);
    let (pal, radius) = (ui.c.pal, ui.c.tokens.corner_radius);
    ui.c.fill(r, radius, pal.pill_bg);
    let x = buttons(
        ui,
        r,
        &[("Cancel", ButtonStyle::Secondary, Act::ResetBarCancel), ("Reset", ButtonStyle::Danger, Act::ResetBar)],
    );
    let t = Rect::new(r.x + ROW_PAD * s, r.y, (x - r.x - ROW_PAD * s).max(0.0), r.h);
    ui.c.text(t, "Reset the bar to the Minimal layout?", FontRole::Body, pal.text, Align::Left);
}

/// One row, once after the v5.1 upgrade moved the clock: "Use clean layout", "Undo", dismiss.
fn migration_notice(ui: &mut Ui<'_>) {
    if ui.st.bar_notice.is_none() {
        return;
    }
    let s = ui.s();
    let row = ui.row_h(false);
    let r = ui.take(row, 8.0 * s);
    let (pal, radius) = (ui.c.pal, ui.c.tokens.corner_radius);
    ui.c.fill(r, radius, pal.pill_bg);
    let h = ui.control_h().min(r.h - 4.0);
    let close = Rect::new(r.right() - 8.0 * s - h, r.y + (r.h - h) * 0.5, h, h);
    Button::new("", ButtonStyle::Ghost).icon(GLYPH_REMOVE).draw(&mut ui.c, close, Some(Act::NoticeDismiss));
    let inner = Rect { w: close.x - r.x + ROW_PAD * s - 4.0 * s, ..r };
    let x = buttons(
        ui,
        inner,
        &[
            (NOTICE_CLEAN, ButtonStyle::Secondary, Act::NoticeMinimal),
            (NOTICE_UNDO, ButtonStyle::Secondary, Act::NoticeUndo),
        ],
    );
    let t = Rect::new(r.x + ROW_PAD * s, r.y, (x - r.x - ROW_PAD * s).max(0.0), r.h);
    ui.c.text(t, NOTICE_TEXT, FontRole::Body, pal.text, Align::Left);
}

fn module_row(ui: &mut Ui<'_>, i: usize, can_up: bool, can_down: bool) {
    let cfg = ui.cfg;
    let m = &cfg.bar_layout.modules[i];
    let s = ui.s();
    let h = ui.control_h();
    let row = ui.take(h + 10.0 * s, 4.0 * s);
    let open = ui.st.module == Some(i);
    let pal = ui.c.pal;
    ui.c.pill(row, f32::from(u8::from(open)), pal.accent);

    let y = row.y + (row.h - h) * 0.5;
    let mut x = row.right() - 6.0 * s;
    let mut slot = |w: f32| {
        x -= w * s;
        let r = Rect::new(x, y, w * s, h);
        x -= 4.0 * s;
        r
    };
    let (edit, vis) = (slot(30.0), slot(40.0));
    let (down, up, mode, zone) = (slot(24.0), slot(24.0), slot(96.0), slot(62.0));
    let ghost = |g| Button::new("", ButtonStyle::Ghost).icon(g);
    ghost("\u{E70F}").active(open).draw(&mut ui.c, edit, Some(Act::Module(i)));
    let (tw, th) = Toggle::size(&ui.c.tokens);
    let toggle = Rect::new(vis.x + (vis.w - tw) * 0.5, vis.y + (vis.h - th) * 0.5, tw, th);
    ui.toggle(m.visible, toggle, Act::Visible(i));
    ghost(GLYPH_DOWN).draw(&mut ui.c, down, can_down.then_some(Act::Move(i, true)));
    ghost(GLYPH_UP).draw(&mut ui.c, up, can_up.then_some(Act::Move(i, false)));
    Button::new(mode_label(m.display_mode), ButtonStyle::Secondary).draw(&mut ui.c, mode, Some(Act::Mode(i)));
    Button::new(zone_label(m.zone), ButtonStyle::Secondary).draw(&mut ui.c, zone, Some(Act::CycleZone(i)));

    let dim = ThemePalette::with_alpha(pal.muted, 0x90);
    let (name, fallback) = module_info(&m.id);
    let icon = Rect::new(row.x + 8.0 * s, row.y, ui.c.tokens.body_size * 1.8, row.h);
    let glyph = m.icon.as_deref().unwrap_or(fallback);
    // The renderer picks the icon font for private-use glyphs; emoji and letters need a text role.
    ui.c.text(icon, glyph, FontRole::Body, if m.visible { pal.accent } else { dim }, Align::Center);
    let text = match &m.label {
        Some(l) => format!("{name} \u{2192} {l}"),
        None => name.to_string(),
    };
    let r = Rect::new(icon.right() + 4.0 * s, row.y, (zone.x - icon.right() - 10.0 * s).max(0.0), row.h);
    ui.c.text(r, text, FontRole::Body, if m.visible { pal.text } else { dim }, Align::Left);
}

fn editor(ui: &mut Ui<'_>, i: usize) {
    let cfg = ui.cfg;
    let m = &cfg.bar_layout.modules[i];
    let s = ui.s();
    let (h, pad, gap) = (ui.control_h(), 12.0 * s, 8.0 * s);
    let label_w = 110.0 * s;
    let picker = IconPicker { selected: m.icon.as_deref(), query: "", scroll: 0.0 };
    let grid_w = (340.0 * s).min(ui.w - 2.0 * pad - label_w);
    let grid_h = IconPicker::content_height(&ui.c.tokens, grid_w, picker.matches().len());
    let panel = ui.take(2.0 * pad + 2.0 * (h + gap) + grid_h, 8.0 * s);
    let (pal, radius, surface) = (ui.c.pal, ui.c.tokens.corner_radius, ui.c.tokens.surface_hi);
    ui.c.fill(panel, radius, surface);
    ui.c.stroke(panel, radius, pal.border, 1.0);

    let x = panel.x + pad + label_w;
    let side = 120.0 * s;
    let field_w = (panel.right() - pad - side - gap - x).max(60.0);
    let clear = |y| Rect::new(x + field_w + gap, y, side, h);
    let y_label = panel.y + pad;
    let y_glyph = y_label + h + gap;
    let y_grid = y_glyph + h + gap;
    for (y, text) in [(y_label, "Custom label"), (y_glyph, "Custom glyph"), (y_grid, "Icon")] {
        ui.c.text(Rect::new(panel.x + pad, y, label_w, h), text, FontRole::Body, pal.muted, Align::Left);
    }

    let (name, _) = module_info(&m.id);
    ui.input(Field::Label, Rect::new(x, y_label, field_w, h), m.label.as_deref().unwrap_or(""), name);
    Button::new("Clear label", ButtonStyle::Secondary).draw(
        &mut ui.c,
        clear(y_label),
        m.label.is_some().then_some(Act::ClearLabel(i)),
    );

    let glyph_w = (field_w - side - gap).max(60.0);
    let field = Rect::new(x, y_glyph, glyph_w, h);
    ui.input(Field::Glyph, field, m.icon.as_deref().unwrap_or(""), "One character");
    let typed = ui.st.edit.text().trim();
    if ui.st.focus == Some(Field::Glyph) && !typed.is_empty() {
        let (text, tone) = match is_valid_custom_glyph(typed) {
            true => ("Enter to apply", Tone::Ok),
            false => ("One character only", Tone::Crit),
        };
        let (bw, bh) = Badge::size(&ui.c.tokens, (ui.measure)(text, Badge::ROLE));
        let r = Rect::new(field.right() + gap, y_glyph + (h - bh) * 0.5, bw.min(side), bh);
        Badge::new(text, tone).draw(&mut ui.c, r);
    }
    Button::new("Default icon", ButtonStyle::Secondary).draw(
        &mut ui.c,
        clear(y_glyph),
        m.icon.is_some().then_some(Act::ClearIcon(i)),
    );
    picker.draw(&mut ui.c, Rect::new(x, y_grid, grid_w, grid_h), |preset| Act::Preset(i, preset));
}

/// The pre-v5.1 backup text with its `[bar_layout] version` forced to `6`, so loading it keeps the
/// layout exactly as it was before the migration (the notice's Undo). Line-based: `toml` edits
/// happen in `aether-config`, and the backup is only ever read, never written back.
pub fn pin_bar_version(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let (mut in_bar, mut pinned) = (false, false);
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            if in_bar && !pinned {
                out.push_str("version = 6\n");
                pinned = true;
            }
            in_bar = t.trim_start_matches('[').trim_end_matches(']').trim() == "bar_layout";
        } else if in_bar && t.split('=').next().is_some_and(|k| k.trim() == "version") {
            out.push_str("version = 6\n");
            pinned = true;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if in_bar && !pinned {
        out.push_str("version = 6\n");
    } else if !pinned {
        out.push_str("\n[bar_layout]\nversion = 6\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_backup_keeps_its_bar_layout_version_at_6() {
        let src = "config_version = 5\n[bar_layout]\nversion = 5\n[[bar_layout.modules]]\nid = \"clock\"\n";
        let out = pin_bar_version(src);
        assert_eq!(out.matches("version = 6").count(), 1);
        assert!(out.contains("config_version = 5") && out.contains("id = \"clock\"") && !out.contains("\nversion = 5"));
        let modules_only = pin_bar_version("[[bar_layout.modules]]\nid = \"clock\"\n");
        assert!(modules_only.ends_with("\n[bar_layout]\nversion = 6\n"), "{modules_only}");
        let bare = pin_bar_version("[bar_layout]\n[[bar_layout.modules]]\nid = \"clock\"\n");
        assert!(bare.starts_with("[bar_layout]\nversion = 6\n"), "{bare}");
        assert!(pin_bar_version("opacity = 0.9\n").ends_with("[bar_layout]\nversion = 6\n"));
    }

    fn layout() -> BarLayoutConfig {
        BarLayoutConfig::v4_default()
    }

    fn at(l: &BarLayoutConfig, id: BarModuleId) -> usize {
        l.modules.iter().position(|m| m.id == id).unwrap()
    }

    fn ids(l: &BarLayoutConfig, z: BarZone) -> Vec<BarModuleId> {
        zone_modules(l, z).into_iter().map(|i| l.modules[i].id.clone()).collect()
    }

    #[test]
    fn reorder_swaps_neighbours_and_stops_at_the_ends() {
        let mut l = layout();
        let cpu = at(&l, BarModuleId::Cpu);
        let right = ids(&l, BarZone::Right);
        assert!(reorder(&mut l, cpu, true));
        assert_eq!(ids(&l, BarZone::Left)[..3], [BarModuleId::Launcher, BarModuleId::Ram, BarModuleId::Cpu]);
        assert!(reorder(&mut l, cpu, false) && reorder(&mut l, cpu, false));
        assert_eq!(ids(&l, BarZone::Left)[0], BarModuleId::Cpu);
        assert!(!reorder(&mut l, cpu, false));
        let last = at(&l, BarModuleId::Keyboard);
        assert!(!reorder(&mut l, last, true));
        assert!(!reorder(&mut l, 999, true));
        assert_eq!(ids(&l, BarZone::Right), right, "other zones are untouched");
    }

    #[test]
    fn reorder_works_with_duplicate_orders() {
        let mut l = layout();
        l.modules.iter_mut().for_each(|m| m.order = 0);
        let before = ids(&l, BarZone::Left);
        let i = at(&l, before[0].clone());
        assert!(reorder(&mut l, i, true));
        let after = ids(&l, BarZone::Left);
        assert_eq!((&after[0], &after[1]), (&before[1], &before[0]));
        assert_eq!(after[2..], before[2..]);
    }

    #[test]
    fn zone_cycles_left_center_right_and_appends() {
        let mut l = layout();
        let cpu = at(&l, BarModuleId::Cpu);
        for zone in [BarZone::Center, BarZone::Right, BarZone::Left] {
            assert!(cycle_zone(&mut l, cpu));
            assert_eq!(l.modules[cpu].zone, zone);
            assert_eq!(ids(&l, zone).last(), Some(&BarModuleId::Cpu));
        }
        assert_eq!(l.modules.len(), layout().modules.len());
        assert!(!cycle_zone(&mut l, 999));
    }

    #[test]
    fn visibility_and_display_mode_cycle() {
        let mut l = layout();
        let cpu = at(&l, BarModuleId::Cpu);
        assert!(toggle_visible(&mut l, cpu) && !l.modules[cpu].visible);
        assert!(toggle_visible(&mut l, cpu) && l.modules[cpu].visible);
        for m in [BarDisplayMode::IconOnly, BarDisplayMode::TextOnly, BarDisplayMode::IconAndText] {
            assert!(cycle_mode(&mut l, cpu));
            assert_eq!(l.modules[cpu].display_mode, m);
        }
        assert!(!toggle_visible(&mut l, 999) && !cycle_mode(&mut l, 999));
    }

    #[test]
    fn custom_glyphs_are_single_graphemes() {
        let mut l = layout();
        for good in ["\u{E713}", "A", "\u{1F3AE}", "\u{1F44D}\u{1F3FD}", "\u{1F1F5}\u{1F1F1}", " X "] {
            assert!(set_icon(&mut l, 0, Some(good)), "{good:?}");
            assert_eq!(l.modules[0].icon.as_deref(), Some(good.trim()));
        }
        for bad in ["", " ", "AB", "\u{1F3AE}\u{1F3AE}", "\u{200D}"] {
            assert!(!set_icon(&mut l, 0, Some(bad)), "{bad:?}");
            assert_eq!(l.modules[0].icon.as_deref(), Some("X"), "rejected glyphs change nothing");
        }
        assert!(set_icon(&mut l, 0, None) && l.modules[0].icon.is_none());
        assert!(!set_icon(&mut l, 999, None));
    }

    #[test]
    fn labels_trim_and_reset_restores_defaults() {
        let mut l = layout();
        assert!(set_label(&mut l, 1, "  Proc ") && l.modules[1].label.as_deref() == Some("Proc"));
        assert!(set_label(&mut l, 1, "  ") && l.modules[1].label.is_none());
        set_label(&mut l, 2, "x");
        cycle_zone(&mut l, 3);
        toggle_visible(&mut l, 4);
        l.modules.remove(0);
        reset(&mut l);
        assert_eq!(l, BarLayoutConfig::default(), "reset restores the v5 default");
    }

    #[test]
    fn unknown_and_retired_modules_are_hidden_from_composer_zones() {
        let l = BarLayoutConfig::v4_default();
        assert!(l.modules.iter().any(|m| matches!(m.id, BarModuleId::Unknown(_))));
        for z in ZONES {
            assert!(ids(&l, z).iter().all(|id| !matches!(id, BarModuleId::Unknown(_))));
        }
    }
}
