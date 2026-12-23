//! Connected displays, surface membership and monitor-local corner bindings.
use super::*;
use crate::appbar::{self, MonitorInfo};
use super::corner_editor;
use aether_types::{BarEdge, CornerAction, DisplayCorners, DockPosition, HotCornersConfig, MonitorTarget};

const CORNERS: [&str; 4] = ["hot_corners.top_left", "hot_corners.top_right", "hot_corners.bottom_left", "hot_corners.bottom_right"];

pub fn active(st: &SettingsState) -> bool {
    !st.searching() && SECTIONS.get(st.section).is_some_and(|s| s.id == "displays")
}

fn selected(st: &SettingsState) -> Option<usize> {
    let ids = appbar::all_indices(&st.screens);
    ids.iter()
        .copied()
        .find(|&i| st.selected_display.as_ref().is_some_and(|key| st.screens[i].matches(key)))
        .or_else(|| ids.first().copied())
}

pub fn corner(st: &SettingsState, spec: usize) -> Option<(&MonitorInfo, usize)> {
    if !active(st) {
        return None;
    }
    let id = SPECS.get(spec)?.id;
    let slot = CORNERS.iter().position(|&s| s == id)?;
    Some((&st.screens[selected(st)?], slot))
}

pub fn value(st: &SettingsState, cfg: &Config, spec: usize) -> Option<SettingValue> {
    if let Some((m, slot)) = corner(st, spec) {
        let (actions, choices) = schema::corner_choices();
        let k = actions.iter().position(|&a| a == effective(cfg, m)[slot])?;
        return Some(SettingValue::Choice(choices[k].0.into()));
    }
    schema::get(cfg, SPECS.get(spec)?.id)
}

/// The selected display, as the corner editor opens it.
pub fn selected_monitor(st: &SettingsState) -> Option<&MonitorInfo> {
    selected(st).map(|i| &st.screens[i])
}

const OFF: [CornerAction; 4] = [CornerAction::None; 4];

fn shared(hc: &HotCornersConfig) -> [CornerAction; 4] {
    [hc.top_left, hc.top_right, hc.bottom_left, hc.bottom_right]
}

/// What the display's corners do right now: `hot_corners.enabled` is the runtime gate, so dormant
/// shared or per-display bindings show as off.
pub fn effective(cfg: &Config, m: &MonitorInfo) -> [CornerAction; 4] {
    if cfg.hot_corners.enabled { m.actions(&cfg.hot_corners) } else { OFF }
}

fn custom(cfg: &Config, m: &MonitorInfo) -> bool {
    cfg.hot_corners.enabled && cfg.hot_corners.overrides.iter().any(|o| m.matches(&o.display))
}

/// "Use shared" would change this display.
pub fn can_use_shared(cfg: &Config, m: &MonitorInfo) -> bool {
    custom(cfg, m) && shared(&cfg.hot_corners) != OFF && shared(&cfg.hot_corners) != m.actions(&cfg.hot_corners)
}

/// Stores `actions` for `m`: equal to the shared set means no override.
fn store(hc: &mut HotCornersConfig, m: &MonitorInfo, actions: [CornerAction; 4]) {
    hc.overrides.retain(|o| !m.matches(&o.display));
    if actions != shared(hc) {
        hc.overrides.push(DisplayCorners { display: m.id().into(), actions });
    }
    // Nothing left to run anywhere (connected or not): the runtime gate closes again.
    if shared(hc) == OFF && hc.overrides.iter().all(|o| o.actions == OFF) {
        hc.overrides.clear();
        hc.enabled = false;
    }
}

/// Start a local set without waking bindings that were disabled. Preserve the old
/// choices for explicit, per-screen recovery, including disconnected monitors.
fn start_local(hc: &mut HotCornersConfig) {
    if hc.enabled {
        return;
    }
    let previous = shared(hc);
    if previous != OFF && previous != shared(&HotCornersConfig::default()) {
        hc.saved_shared = Some(previous);
    }
    for old in std::mem::take(&mut hc.overrides) {
        hc.saved_overrides.retain(|o| !o.display.eq_ignore_ascii_case(&old.display));
        hc.saved_overrides.push(old);
    }
    [hc.top_left, hc.top_right, hc.bottom_left, hc.bottom_right] = OFF;
    hc.enabled = true;
}

fn saved(hc: &HotCornersConfig, m: &MonitorInfo) -> Option<[CornerAction; 4]> {
    hc.saved_overrides.iter().find(|o| m.matches(&o.display)).map(|o| o.actions)
        .or(hc.saved_shared).filter(|a| *a != OFF)
}

fn restore(cfg: &mut Config, m: &MonitorInfo) -> bool {
    if effective(cfg, m) != OFF || saved(&cfg.hot_corners, m).is_none() {
        return false;
    }
    let hc = &mut cfg.hot_corners;
    start_local(hc);
    let Some(actions) = saved(hc, m) else { return false };
    hc.saved_overrides.retain(|o| !m.matches(&o.display));
    store(hc, m, actions);
    true
}

/// Sets one corner on the chosen screen.
pub fn assign(cfg: &mut Config, m: &MonitorInfo, slot: usize, next: CornerAction) -> bool {
    let hc = &mut cfg.hot_corners;
    if slot >= 4 {
        return false;
    }
    if !hc.enabled {
        if next == CornerAction::None {
            return false;
        }
        start_local(hc);
    }
    let mut actions = m.actions(hc);
    if actions[slot] == next {
        return false;
    }
    actions[slot] = next;
    store(hc, m, actions);
    true
}

/// Turns every corner of `m` off; other displays keep theirs.
pub fn turn_off(cfg: &mut Config, m: &MonitorInfo) -> bool {
    if effective(cfg, m) == OFF {
        return false;
    }
    store(&mut cfg.hot_corners, m, OFF);
    true
}

/// Drops the display's own actions so it follows the shared ones again.
pub fn use_shared(cfg: &mut Config, m: &MonitorInfo) -> bool {
    if !can_use_shared(cfg, m) {
        return false;
    }
    let hc = &mut cfg.hot_corners;
    hc.overrides.retain(|o| !m.matches(&o.display));
    true
}

/// Per-display corners kept for displays that are not connected.
pub fn missing(cfg: &Config, screens: &[MonitorInfo]) -> usize {
    let hc = &cfg.hot_corners;
    hc.overrides.iter().chain(&hc.saved_overrides)
        .filter(|o| !screens.iter().any(|m| m.matches(&o.display)))
        .map(|o| o.display.to_ascii_lowercase()).collect::<std::collections::BTreeSet<_>>().len()
}

pub fn forget_missing(cfg: &mut Config, screens: &[MonitorInfo]) -> bool {
    if missing(cfg, screens) == 0 {
        return false;
    }
    let hc = &mut cfg.hot_corners;
    hc.overrides.retain(|o| screens.iter().any(|m| m.matches(&o.display)));
    hc.saved_overrides.retain(|o| screens.iter().any(|m| m.matches(&o.display)));
    if shared(hc) == OFF && hc.overrides.iter().all(|o| o.actions == OFF) {
        hc.overrides.clear();
        hc.enabled = false;
    }
    true
}

/// What the full-screen editor shows for `m`.
pub fn editor_view(cfg: &Config, m: &MonitorInfo, index: usize) -> corner_editor::View {
    let n = label(m, index);
    let name = if m.friendly.is_empty() { format!("Display {n}") } else { format!("{}  ·  Display {n}", m.friendly) };
    corner_editor::View { name, actions: effective(cfg, m), shared: can_use_shared(cfg, m), dock_off: !dock_on(cfg, m) }
}

pub(super) fn dock_on(cfg: &Config, m: &MonitorInfo) -> bool {
    let d = &cfg.dock;
    if d.lock_position && !d.lock_display.is_empty() {
        return d.enabled && m.matches(&d.lock_display);
    }
    d.enabled && if d.displays.is_empty() { d.auto_hide || d.multi_monitor || m.primary } else { m.listed(&d.displays) }
}

/// Explicit in-editor recovery. Pin to the chosen display, retaining any other
/// docks already running, including a previous automatic placement.
pub fn enable_dock(cfg: &mut Config, m: &MonitorInfo, screens: &[MonitorInfo]) -> bool {
    if dock_on(cfg, m) || !screens.iter().any(|d| d.matches(m.id())) {
        return false;
    }
    if cfg.dock.lock_position {
        // An explicit choice moves the lock: a locked Dock has exactly one display.
        cfg.dock.lock_display = m.id().to_owned();
        cfg.dock.enabled = true;
        return true;
    }
    if !cfg.dock.enabled || cfg.dock.displays.is_empty() {
        cfg.dock.displays = screens.iter().filter(|d| dock_on(cfg, d)).map(|d| d.id().to_owned()).collect();
    }
    cfg.dock.displays.push(m.id().to_owned());
    cfg.dock.enabled = true;
    true
}

pub fn checked(st: &SettingsState, cfg: &Config, act: Act) -> Option<bool> {
    match act {
        Act::BarOn(i) => Some(appbar::bar_indices(&st.screens, &cfg.monitor).contains(&i)),
        Act::DockOn(i) => Some(dock_on(cfg, st.screens.get(i)?)),
        _ => None,
    }
}

fn toggle(ids: &mut Vec<String>, m: &MonitorInfo) {
    if m.listed(ids) {
        ids.retain(|d| !m.matches(d));
    } else {
        ids.push(m.id().to_owned());
    }
}

pub fn edit(st: &SettingsState, cfg: &mut Config, act: Act) -> bool {
    let screens = &st.screens;
    match act {
        Act::BarOn(i) => {
            let Some(m) = screens.get(i) else { return false };
            if !matches!(cfg.monitor, MonitorTarget::Selected(_)) {
                let current = appbar::bar_indices(screens, &cfg.monitor);
                cfg.monitor = MonitorTarget::Selected(current.iter().map(|&j| screens[j].id().to_owned()).collect());
                cfg.desktop.restore_monitor = None;
            }
            if let MonitorTarget::Selected(ids) = &mut cfg.monitor {
                toggle(ids, m);
            }
        }
        Act::DockOn(i) => {
            let Some(m) = screens.get(i) else { return false };
            if !dock_on(cfg, m) {
                return enable_dock(cfg, m, screens);
            }
            if cfg.dock.lock_position {
                cfg.dock.enabled = false;
                return true;
            }
            if cfg.dock.displays.is_empty() {
                cfg.dock.displays = screens.iter().filter(|d| dock_on(cfg, d)).map(|d| d.id().to_owned()).collect();
            }
            toggle(&mut cfg.dock.displays, m);
            cfg.dock.enabled = !cfg.dock.displays.is_empty();
        }
        Act::UseShared | Act::CornersOff => {
            let Some(i) = selected(st) else { return false };
            return if act == Act::UseShared { use_shared(cfg, &screens[i]) } else { turn_off(cfg, &screens[i]) };
        }
        Act::RestoreCorners => return selected_monitor(st).is_some_and(|m| restore(cfg, m)),
        Act::ForgetCorners => return forget_missing(cfg, screens),
        Act::Pick(spec, k) => {
            let Some((m, slot)) = corner(st, spec) else {
                // A stale picker from a disconnected screen must never overwrite shared actions.
                if active(st) && SPECS.get(spec).is_some_and(|s| CORNERS.contains(&s.id)) {
                    return false;
                }
                return super::edit(act, cfg);
            };
            let Some(&next) = schema::corner_choices().0.get(k) else { return false };
            return assign(cfg, m, slot, next);
        }
        _ => return super::edit(act, cfg),
    }
    true
}

pub(super) fn label(m: &MonitorInfo, i: usize) -> String {
    m.name.rsplit_once("DISPLAY").and_then(|(_, n)| n.parse::<u32>().ok()).map_or_else(|| (i + 1).to_string(), |n| n.to_string())
}

fn display_icon(ui: &mut Ui<'_>, r: Rect, n: &str, bar: bool, dock: bool, selected: bool) {
    let (p, s) = (ui.c.pal, ui.s());
    let ink = if selected { p.accent } else { p.muted };
    ui.c.fill(r, 4.0 * s, p.bar_bg);
    ui.c.stroke(r, 4.0 * s, ink, s);
    let rim = r.inset(3.0 * s, 3.0 * s);
    let t = 2.0 * s;
    if bar {
        let y = if ui.cfg.edge == BarEdge::Top { rim.y } else { rim.bottom() - t };
        ui.c.fill(Rect::new(rim.x, y, rim.w, t), s, ink);
    }
    if dock {
        let strip = match ui.cfg.dock.position {
            DockPosition::Bottom => {
                let lift = if bar && ui.cfg.edge == BarEdge::Bottom { 4.0 * s } else { 0.0 };
                Rect::new(rim.x + rim.w * 0.25, rim.bottom() - t - lift, rim.w * 0.5, t)
            }
            DockPosition::Left => Rect::new(rim.x, rim.y + rim.h * 0.25, t, rim.h * 0.5),
            DockPosition::Right => Rect::new(rim.right() - t, rim.y + rim.h * 0.25, t, rim.h * 0.5),
        };
        ui.c.fill(strip, s, ink);
    }
    ui.c.text(r, n, FontRole::Small, p.text, Align::Center);
}

fn switch(ui: &mut Ui<'_>, r: Rect, on: bool, act: Act) {
    let (w, h) = Toggle::size(&ui.c.tokens);
    let thumb = Rect::new(r.x + (r.w - w) / 2.0, r.y + (r.h - h) / 2.0, w, h);
    ui.toggle(on, thumb, act);
    // Keep the full cell tappable with just one tab stop.
    if ui.c.hits.last().is_some_and(|hit| hit.1 == act) {
        ui.c.hits.pop();
    }
    ui.c.hit(r.inset(4.0 * ui.s(), 4.0 * ui.s()), act);
}

pub(super) fn draw(ui: &mut Ui<'_>, header: Rect) {
    let (s, p, st, cfg) = (ui.s(), ui.c.pal, ui.st, ui.cfg);
    let body = ui.c.tokens.body_size;
    let small = ui.c.tokens.small_size;
    let pad = ROW_PAD * s;
    let layout = schema::index_of("display.layout").unwrap();
    let w = (ui.measure)("Placement", FontRole::Body) + 52.0 * s;
    Button::new("Placement", ButtonStyle::Secondary).icon(GLYPH_DOWN).draw(
        &mut ui.c,
        Rect::new(header.right() - w, header.y, w, header.h),
        Some(Act::Button(layout)),
    );
    let order = appbar::all_indices(&st.screens);
    if let Some(active) = selected(st) {
        let bars = appbar::bar_indices(&st.screens, &cfg.monitor);
        let col = (80.0 * s).max((ui.measure)("Top bar", FontRole::Small) + 16.0 * s);
        let title = ui.take(small * 1.8, 8.0 * s);
        let x = title.right() - 1.5 * col - pad - Toggle::size(&ui.c.tokens).0 / 2.0;
        let hint = if x - title.x - pad < (ui.measure)("Select a display to edit its corners", FontRole::Small) {
            "Select a display"
        } else {
            "Select a display to edit its corners"
        };
        ui.c.text(Rect::new(title.x + pad, title.y, (x - title.x - pad).max(0.0), title.h), hint, FontRole::Small, p.muted, Align::Left);
        for (i, label) in ["Top bar", "App Dock"].iter().enumerate() {
            ui.c.text(Rect::new(x + i as f32 * col, title.y, col, title.h), *label, FontRole::Small, p.muted, Align::Center);
        }
        let row_h = ui.row_h(true) + 4.0 * s;
        let card = ui.take(row_h * order.len() as f32 + 8.0 * s, 8.0 * s);
        ui.c.fill(card, 12.0 * s, p.pill_bg);
        let index = order.iter().position(|&i| i == active).unwrap_or_default();
        let target = Rect::new(card.x + 4.0 * s, index as f32 * row_h + 4.0 * s, card.w - 8.0 * s, row_h);
        let mut pill = st.motion.display;
        if pill.rect().is_some_and(|r| r.w != target.w || r.h != target.h || (r.y - target.y).abs() > 1.5 * target.h) {
            pill.snap(target);
        } else {
            pill.to(target);
        }
        ui.display_pill = Some(pill);
        let mut highlight = pill.rect().unwrap_or(target);
        highlight.y += card.y;
        ui.c.fill(highlight, 8.0 * s, ThemePalette::with_alpha(p.accent, 24));
        ui.c.fill(Rect::new(highlight.x, highlight.y + row_h * 0.28, 3.0 * s, row_h * 0.44), s, p.accent);
        for (rank, &i) in order.iter().enumerate() {
            let m = &st.screens[i];
            let y = card.y + 4.0 * s + rank as f32 * row_h;
            let name = Rect::new(card.x + 4.0 * s, y, x - card.x - 4.0 * s, row_h);
            ui.c.hit(name, Act::Display(i));
            if i != active && ui.c.hovered(&name) {
                ui.c.fill(name, 8.0 * s, p.pill_hover);
            }
            let n = label(m, i);
            let (bar, dock) = (bars.contains(&i), dock_on(cfg, m));
            let (iw, ih) = if m.rect.bottom - m.rect.top > m.rect.right - m.rect.left { (28.0, 40.0) } else { (44.0, 30.0) };
            let icon = Rect::new(card.x + pad + (44.0 - iw) * 0.5 * s, y + (row_h - ih * s) * 0.5, iw * s, ih * s);
            display_icon(ui, icon, &n, bar, dock, i == active);
            let left = card.x + pad + 56.0 * s;
            let tx = Rect::new(left, y + (row_h - 1.5 * (body + small)) / 2.0, (x - left - 4.0 * s).max(0.0), body * 1.5);
            let name = if m.friendly.is_empty() { format!("Display {n}") } else { m.friendly.clone() };
            ui.c.text(tx, name, if i == active { FontRole::BodyBold } else { FontRole::Body }, p.text, Align::Left);
            let role = if m.primary { "Primary  ·  " } else { "" };
            let dims = format!("{} × {}", m.rect.right - m.rect.left, m.rect.bottom - m.rect.top);
            let detail = format!("{role}{dims}  ·  {:.0}%", m.scale() * 100.0);
            let line = if (ui.measure)(&detail, FontRole::Small) <= tx.w {
                detail
            } else if m.primary && (ui.measure)(&format!("{role}{dims}"), FontRole::Small) > tx.w {
                format!("{role}{:.0}%", m.scale() * 100.0)
            } else {
                format!("{role}{dims}")
            };
            ui.c.text(Rect { y: tx.bottom(), h: small * 1.5, ..tx }, line, FontRole::Small, p.muted, Align::Left);
            switch(ui, Rect::new(x, y, col, row_h), bar, Act::BarOn(i));
            switch(ui, Rect::new(x + col, y, col, row_h), dock, Act::DockOn(i));
        }
        if cfg.dock.enabled {
            let mut rows = vec![
                Line::Spec(schema::index_of("dock.auto_hide").unwrap()),
                Line::Spec(schema::index_of("dock.lock_position").unwrap()),
            ];
            if crate::dock::placement::follows_focus(&cfg.dock) {
                rows.push(Line::Spec(schema::index_of("dock.multi_monitor").unwrap()));
            }
            ui.lines(&rows);
        }
        corners(ui, active);
    } else {
        ui.note("No displays detected. Reconnect a display or check Windows settings.");
    }
    let gone = missing(cfg, &st.screens);
    if gone > 0 {
        ui.y += 8.0 * s;
        let row = ui.take(ui.row_h(false), 0.0);
        let w = (ui.measure)("Forget", FontRole::Body) + 28.0 * s;
        let r = Rect::new(row.right() - w, row.y + (row.h - ui.control_h()) / 2.0, w, ui.control_h());
        let text = match gone {
            1 => "Corners saved for 1 disconnected display".to_string(),
            n => format!("Corners saved for {n} disconnected displays"),
        };
        ui.c.text(Rect::new(row.x + pad, row.y, (r.x - row.x - pad).max(0.0), row.h), text, FontRole::Small, p.muted, Align::Left);
        Button::new("Forget", ButtonStyle::Ghost).draw(&mut ui.c, r, Some(Act::ForgetCorners));
    }
    if cfg.hot_corners.enabled {
        ui.card("Corner sensitivity", &[Item::Spec("hot_corners.dwell_ms"), Item::Spec("hot_corners.edge_margin_px")]);
    }
}

/// The selected display drawn as a screen with its four corners on it: each corner opens its
/// action list in place, and "Edit on screen" turns the real monitor into the editor.
fn corners(ui: &mut Ui<'_>, index: usize) {
    let (s, p, cfg) = (ui.s(), ui.c.pal, ui.cfg);
    let m = &ui.st.screens[index];
    let (body, small) = (ui.c.tokens.body_size, ui.c.tokens.small_size);
    let pad = ROW_PAD * s;
    let actions = effective(cfg, m);
    let active = actions.iter().filter(|&&a| a != CornerAction::None).count();
    ui.y += GROUP_GAP * s;
    // Header: name and state on the leading edge, the on-screen editor on the trailing edge.
    let head = ui.take(body * 1.5 + small * 1.5, 8.0 * s);
    let edit_w = (ui.measure)("Edit on screen", FontRole::Body) + 52.0 * s;
    let button = Rect::new(head.right() - edit_w, head.y + (head.h - ui.control_h()) / 2.0, edit_w, ui.control_h());
    Button::new("Edit on screen", ButtonStyle::Secondary).icon("\u{E7F4}").draw(&mut ui.c, button, Some(Act::EditCorners));
    let tw = (button.x - head.x - pad - 8.0 * s).max(0.0);
    ui.c.text(Rect::new(head.x + pad, head.y, tw, body * 1.5), "Hot corners", FontRole::BodyBold, p.text, Align::Left);
    let mode = if custom(cfg, m) { "  ·  Own actions" } else { "" };
    let detail = match active {
        0 => format!("Display {}  ·  Off  ·  Choose a corner to start", label(m, index)),
        1 => format!("Display {}  ·  1 corner{mode}", label(m, index)),
        n => format!("Display {}  ·  {n} corners{mode}", label(m, index)),
    };
    let detail = if (ui.measure)(&detail, FontRole::Small) <= tw { detail } else if active == 0 { "Off".into() } else { format!("{active} on") };
    ui.c.text(Rect::new(head.x + pad, head.y + body * 1.5, tw, small * 1.5), detail, FontRole::Small, p.muted, Align::Left);

    // The screen: the display's own aspect ratio, never narrower than two corner chips.
    let gap = 8.0 * s;
    let chip_h = ui.row_h(true);
    let (mw, mh) = ((m.rect.right - m.rect.left).max(1) as f32, (m.rect.bottom - m.rect.top).max(1) as f32);
    let max_h = (240.0 * s).max(2.0 * chip_h + 64.0 * s);
    let min_w = (2.0 * 150.0 * s + 3.0 * gap).min(ui.w);
    let sw = (max_h * mw / mh).clamp(min_w, ui.w);
    let sh = (sw * mh / mw).clamp(2.0 * chip_h + 3.0 * gap + small * 1.5, max_h);
    let card = ui.take(sh, 8.0 * s);
    let screen = Rect::new(card.x + (card.w - sw) / 2.0, card.y, sw, sh);
    ui.c.fill(screen, 12.0 * s, p.pill_bg);
    if ui.c.tokens.winter_scene {
        crate::hearth::wallpaper(&mut ui.c, screen, 12. * s);
        ui.c.fill(screen, 12. * s, ThemePalette::with_alpha(p.panel_bg, 0x98));
    }
    // Recognisable furniture: the bar and Dock where they sit on this display, in muted ink.
    let furniture = ThemePalette::with_alpha(p.muted, 0x50);
    let t = 3.0 * s;
    if appbar::bar_indices(&ui.st.screens, &cfg.monitor).contains(&index) {
        let y = if ui.cfg.edge == BarEdge::Top { screen.y + 4.0 * s } else { screen.bottom() - 4.0 * s - t };
        ui.c.fill(Rect::new(screen.x + 24.0 * s, y, screen.w - 48.0 * s, t), t * 0.4, furniture);
    }
    if dock_on(cfg, m) {
        let marker = match cfg.dock.position {
            DockPosition::Bottom => {
                let lift = if cfg.edge == BarEdge::Bottom { 4.0 * s } else { 0.0 };
                Rect::new(screen.x + sw * 0.34, screen.bottom() - t - lift - 3.0 * s, sw * 0.32, t)
            }
            DockPosition::Left => Rect::new(screen.x + 3.0 * s, screen.y + sh * 0.34, t, sh * 0.32),
            DockPosition::Right => Rect::new(screen.right() - t - 3.0 * s, screen.y + sh * 0.34, t, sh * 0.32),
        };
        ui.c.fill(marker, t * 0.4, furniture);
    }
    let name = if m.friendly.is_empty() { format!("Display {}", label(m, index)) } else { m.friendly.clone() };
    let mid = Rect::new(screen.x + pad, screen.y + (screen.h - small * 1.5) / 2.0, screen.w - 2.0 * pad, small * 1.5);
    ui.c.text(mid, name, FontRole::Small, p.muted, Align::Center);

    let (values, choices) = schema::corner_choices();
    let cw = ((screen.w - 3.0 * gap) / 2.0).min(232.0 * s);
    for (n, id) in CORNERS.iter().enumerate() {
        let i = schema::index_of(id).unwrap();
        let x = if n % 2 == 0 { screen.x + gap } else { screen.right() - gap - cw };
        let y = if n < 2 { screen.y + gap } else { screen.bottom() - gap - chip_h };
        let r = Rect::new(x, y, cw, chip_h);
        let open = ui.st.popup.is_some_and(|p| p.0 == i);
        let hovered = ui.c.hovered(&r);
        ui.c.hit(r, Act::Row(i));
        ui.c.hit(r, Act::Open(i));
        ui.c.fill(r, 8.0 * s, if hovered || open { p.pill_hover } else { p.panel_bg });
        // The corner bracket points at the real corner it binds.
        let on = actions[n] != CornerAction::None;
        let ink = if open || hovered { p.accent } else if on { p.text } else { p.muted };
        let side = 12.0 * s;
        let bx = if n % 2 == 0 { r.x + 8.0 * s } else { r.right() - 8.0 * s - side };
        let by = if n < 2 { r.y + 8.0 * s } else { r.bottom() - 8.0 * s - side };
        let th = 2.0 * s;
        ui.c.fill(Rect::new(if n % 2 == 0 { bx } else { bx + side - th }, by, th, side), s, ink);
        ui.c.fill(Rect::new(bx, if n < 2 { by } else { by + side - th }, side, th), s, ink);
        // Left chips: bracket leads, chevron trails. Right chips: the bracket owns the trailing edge.
        let left = r.x + if n % 2 == 0 { 28.0 } else { 12.0 } * s;
        let tw = (r.w - 28.0 * s - 40.0 * s).max(0.0);
        let block = Rect::new(left, r.y + (r.h - 1.5 * (body + small)) / 2.0, tw, small * 1.5);
        ui.c.text(block, corner_editor::SLOTS[n], FontRole::Small, p.muted, Align::Left);
        let k = values.iter().position(|&a| a == actions[n]).unwrap_or_default();
        let action = match choices[k].0 {
            "none" => "Off",
            "dock" if !dock_on(cfg, m) => "App Dock (off)",
            _ => choices[k].1,
        };
        ui.c.text(Rect { y: block.bottom(), h: body * 1.5, ..block }, action, FontRole::Body, if on { p.text } else { p.muted }, Align::Left);
        let arrow = Rect::new(r.right() - if n % 2 == 0 { 28.0 } else { 48.0 } * s, r.y, 20.0 * s, r.h);
        ui.c.text(arrow, if open { GLYPH_UP } else { GLYPH_DOWN }, FontRole::Icon, ink, Align::Center);
        if open {
            ui.trigger = Some(r);
        }
    }

    // Per-display ways back: follow the shared actions, or turn this display's corners off.
    let shared_btn = can_use_shared(cfg, m);
    let restore_btn = active == 0 && saved(&cfg.hot_corners, m).is_some();
    if shared_btn || active > 0 || restore_btn {
        let row = ui.take(ui.control_h(), 0.0);
        let mut x = screen.right();
        for (label, act, on) in [("Turn off", Act::CornersOff, active > 0), ("Use shared", Act::UseShared, shared_btn), ("Restore corners", Act::RestoreCorners, restore_btn)] {
            if !on {
                continue;
            }
            let w = (ui.measure)(label, FontRole::Body) + 28.0 * s;
            let r = Rect::new(x - w, row.y, w, row.h);
            Button::new(label, ButtonStyle::Ghost).draw(&mut ui.c, r, Some(act));
            x = r.x - 8.0 * s;
        }
    }
}

#[cfg(test)]
#[path = "displays_tests.rs"]
mod tests;
