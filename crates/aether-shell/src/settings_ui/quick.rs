//! Quick setup: three one-click presets and the 10 s Keep/Revert bar of an applied one.
//!
//! Applying runs through `desktop_preset` (crash-safe, verified, reversible); this module only
//! describes the presets, lists what they would change and applies the pure config part of Gamer.

use aether_types::{
    BarDisplayMode, BarModuleConfig, BarModuleId, BarZone, Config, OsChange, PresetId, TaskbarMode,
};
use aether_ui::scene::{Align, FontRole, Rect};
use aether_ui::widgets::{Badge, Button, ButtonStyle, Tone};

use super::{Act, Ui, ROW_PAD};

/// Card order.
pub const PRESETS: [PresetId; 3] = [PresetId::Companion, PresetId::CleanDesktop, PresetId::Gamer];

pub fn title(id: PresetId) -> &'static str {
    match id {
        PresetId::Companion => "Companion",
        PresetId::CleanDesktop => "Clean desktop",
        PresetId::Gamer => "Gamer",
        PresetId::FullShell => "Full Shell",
    }
}

pub fn description(id: PresetId) -> &'static str {
    match id {
        PresetId::Companion => "AetherShell next to Windows. Every Windows replacement stays off.",
        PresetId::CleanDesktop => "AetherShell replaces the taskbar, Start and Search, with the App Dock.",
        PresetId::Gamer => "Gaming and OBS on the bar. Nothing in Windows changes.",
        PresetId::FullShell => "Hides the taskbar, Start, Search, desktop icons and Windows pop-ups. Undo anytime.",
    }
}

/// Settings spec id of a preset (search and the row menu).
pub fn spec_id(id: PresetId) -> &'static str {
    match id {
        PresetId::Companion => "preset.companion",
        PresetId::CleanDesktop => "preset.clean_desktop",
        PresetId::Gamer => "preset.gamer",
        PresetId::FullShell => "preset.full_shell",
    }
}

pub fn of_spec(id: &str) -> Option<PresetId> {
    PRESETS.into_iter().find(|p| spec_id(*p) == id)
}

/// One plain sentence per OS change, as listed in the Clean desktop confirmation.
pub fn change_label(change: OsChange) -> &'static str {
    match change {
        OsChange::ReplaceWinKey(true) => "Win opens the App Menu instead of Start",
        OsChange::ReplaceWinKey(false) => "Win opens Start again",
        OsChange::ReplaceWinS(true) => "Win+S opens AetherShell search instead of Windows Search",
        OsChange::ReplaceWinS(false) => "Win+S opens Windows Search again",
        OsChange::TaskbarMode(TaskbarMode::Replace) => "The Windows taskbar is hidden; the top bar replaces it",
        OsChange::TaskbarMode(TaskbarMode::AutoHide) => "The Windows taskbar hides until you point at it",
        OsChange::TaskbarMode(TaskbarMode::Untouched) => "The Windows taskbar comes back",
        OsChange::Dock(true) => "The App Dock turns on",
        OsChange::Dock(false) => "The App Dock turns off",
        OsChange::HotCorners(true) => "Hot corners turn on",
        OsChange::HotCorners(false) => "Hot corners turn off",
        OsChange::WinNButton(true) => "The notification button appears on the bar",
        OsChange::WinNButton(false) => "The notification button leaves the bar",
        OsChange::ClipboardDiskCache(true) => "Clipboard history is kept on disk",
        OsChange::ClipboardDiskCache(false) => "Clipboard history stays in memory",
        OsChange::ShellChords(true) => "Win+A, Win+N, Win+V and similar shortcuts open AetherShell",
        OsChange::ShellChords(false) => "Windows shortcuts open Windows again",
        OsChange::ReplaceOsd(true) => "Volume and media keys show the AetherShell indicator",
        OsChange::ReplaceOsd(false) => "Volume and media keys show the Windows indicator again",
        OsChange::HideDesktopIcons(true) => "Desktop icons are hidden",
        OsChange::HideDesktopIcons(false) => "Desktop icons come back",
        OsChange::BarAllMonitors(true) => "The top bar appears on every display",
        OsChange::BarAllMonitors(false) => "The top bar returns to one display",
    }
}

/// What applying `id` to `cfg` changes in Windows (empty: nothing).
pub fn os_changes(id: PresetId, cfg: &Config) -> Vec<OsChange> {
    aether_config::preset_plan(id, cfg).changes
}

/// Bar modules Gamer makes visible.
pub const GAMER_PILLS: [BarModuleId; 2] = [BarModuleId::Gaming, BarModuleId::Obs];

/// The config part of Gamer: the Gaming and OBS pills are listed and visible (added to the right
/// zone when missing). Touches no OS replacement. Returns whether `cfg` changed.
pub fn apply_gamer(cfg: &mut Config) -> bool {
    let mut changed = false;
    for id in GAMER_PILLS {
        let modules = &mut cfg.bar_layout.modules;
        match modules.iter_mut().find(|m| m.id == id) {
            Some(m) if m.visible => {}
            Some(m) => {
                m.visible = true;
                changed = true;
            }
            None => {
                let order = modules.iter().filter(|m| m.zone == BarZone::Right).map(|m| m.order).min().unwrap_or(10);
                modules.push(BarModuleConfig {
                    id,
                    zone: BarZone::Right,
                    order: order.saturating_sub(1),
                    visible: true,
                    display_mode: BarDisplayMode::IconAndText,
                    priority: 40,
                    ..BarModuleConfig::default()
                });
                changed = true;
            }
        }
    }
    changed
}

/// Whether `id` is already in effect: applying it would change nothing.
pub fn is_current(id: PresetId, cfg: &Config) -> bool {
    let os = os_changes(id, cfg).is_empty();
    match id {
        PresetId::Gamer => os && !apply_gamer(&mut cfg.clone()),
        _ => os,
    }
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    for id in PRESETS {
        card(ui, id);
    }
}

fn card(ui: &mut Ui<'_>, id: PresetId) {
    let s = ui.s();
    let confirming = id == PresetId::CleanDesktop && ui.st.confirm_preset;
    let changes = if confirming { os_changes(id, ui.cfg) } else { Vec::new() };
    let line_h = (ui.c.tokens.body_size * 1.6).round();
    let head = ui.row_h(true);
    let list_h = if confirming { (changes.len().max(1) as f32) * line_h + ui.control_h() + 24.0 * s } else { 0.0 };
    ui.y += 12.0 * s;
    let r = ui.take(head + list_h, 0.0);
    let (pal, radius) = (ui.c.pal, ui.c.tokens.corner_radius);
    ui.c.fill(r, radius, pal.pill_bg);
    let i = super::schema::index_of(spec_id(id));
    if let Some(i) = i {
        ui.c.hit(Rect { h: head, ..r }, Act::Row(i));
    }

    let pad = ROW_PAD * s;
    let inner = r.inset(pad, 0.0);
    let btn_h = ui.control_h().min(head - 4.0);
    let y = r.y + (head - btn_h) * 0.5;
    let current = is_current(id, ui.cfg);
    let right = if current {
        let text = "In use";
        let (bw, bh) = Badge::size(&ui.c.tokens, (ui.measure)(text, Badge::ROLE));
        let b = Rect::new(inner.right() - bw, r.y + (head - bh) * 0.5, bw, bh);
        Badge::new(text, Tone::Neutral).draw(&mut ui.c, b);
        b.x
    } else if confirming {
        inner.right()
    } else {
        let label = if id == PresetId::CleanDesktop { "Review" } else { "Use" };
        let w = (ui.measure)(label, FontRole::Body) + 28.0 * s;
        let b = Rect::new(inner.right() - w, y, w, btn_h);
        Button::new(label, ButtonStyle::Secondary).draw(&mut ui.c, b, Some(Act::QuickPreset(id)));
        b.x
    };
    let (body, small) = (ui.c.tokens.body_size, ui.c.tokens.small_size);
    let text_w = (right - inner.x - 12.0 * s).max(0.0);
    let top = r.y + (head - body * 1.5 - small * 1.5) * 0.5;
    ui.c.text(Rect::new(inner.x, top, text_w, body * 1.5), title(id), FontRole::Body, pal.text, Align::Left);
    let detail = Rect::new(inner.x, top + body * 1.5, text_w, small * 1.5);
    ui.c.text(detail, description(id), FontRole::Small, pal.muted, Align::Left);
    if !confirming {
        return;
    }

    // Inline confirm: the exact changes, then Apply / Cancel.
    let hairline = aether_types::ThemePalette::with_alpha(pal.border, (pal.border & 0xFF) as u8 / 2);
    ui.c.fill(Rect::new(inner.x, (r.y + head).round(), r.right() - inner.x, 1.0), 0.0, hairline);
    let mut ly = r.y + head + 8.0 * s;
    if changes.is_empty() {
        let t = Rect::new(inner.x, ly, inner.w, line_h);
        ui.c.text(t, "Nothing to change: this setup is already in use.", FontRole::Small, pal.muted, Align::Left);
        ly += line_h;
    }
    for c in &changes {
        let t = Rect::new(inner.x, ly, inner.w, line_h);
        ui.c.text(t, format!("\u{2022} {}", change_label(*c)), FontRole::Body, pal.text, Align::Left);
        ly += line_h;
    }
    let by = ly + 8.0 * s;
    let apply_w = (ui.measure)("Apply", FontRole::Body) + 28.0 * s;
    let cancel_w = (ui.measure)("Cancel", FontRole::Body) + 28.0 * s;
    let apply = Rect::new(inner.right() - apply_w, by, apply_w, ui.control_h());
    let cancel = Rect::new(apply.x - 8.0 * s - cancel_w, by, cancel_w, ui.control_h());
    Button::new("Cancel", ButtonStyle::Secondary).draw(&mut ui.c, cancel, Some(Act::PresetCancel));
    let can = !changes.is_empty();
    Button::new("Apply", ButtonStyle::Primary).draw(&mut ui.c, apply, can.then_some(Act::PresetApply));
}

/// Bottom bar while an applied preset waits for Keep: countdown, Revert and Keep.
pub(super) fn strip(ui: &mut Ui<'_>, r: Rect, preset: PresetId, secs: u64) {
    let s = ui.s();
    let (pal, radius, surface) = (ui.c.pal, ui.c.tokens.corner_radius, ui.c.tokens.surface_hi);
    ui.c.fill(r, radius, surface);
    let h = ui.control_h().min(r.h - 4.0);
    let y = r.y + (r.h - h) * 0.5;
    let keep_w = (ui.measure)("Keep", FontRole::Body) + 36.0 * s;
    let revert_w = (ui.measure)("Revert", FontRole::Body) + 28.0 * s;
    let keep = Rect::new(r.right() - 10.0 * s - keep_w, y, keep_w, h);
    let revert = Rect::new(keep.x - 8.0 * s - revert_w, y, revert_w, h);
    Button::new("Keep", ButtonStyle::Primary).draw(&mut ui.c, keep, Some(Act::PresetKeep));
    Button::new("Revert", ButtonStyle::Secondary).draw(&mut ui.c, revert, Some(Act::PresetRevert));
    let secs = format!("{secs}s");
    let (bw, bh) = Badge::size(&ui.c.tokens, (ui.measure)(&secs, Badge::ROLE));
    let badge = Rect::new(r.x + 12.0 * s, r.y + (r.h - bh) * 0.5, bw, bh);
    Badge::new(&secs, Tone::Warn).draw(&mut ui.c, badge);
    let x = badge.right() + 10.0 * s;
    let text = Rect::new(x, r.y, (revert.x - x - 8.0 * s).max(0.0), r.h);
    let line = format!("Keep {}? Otherwise it reverts.", title(preset));
    ui.c.text(text, line, FontRole::Body, pal.text, Align::Left);
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::OsSurfaceState;

    #[test]
    fn companion_is_current_by_default_and_turns_every_replacement_off() {
        let mut cfg = Config::default();
        assert!(is_current(PresetId::Companion, &cfg));
        cfg.replace_win_key = true;
        cfg.dock.enabled = true;
        cfg.desktop.taskbar_mode = TaskbarMode::AutoHide;
        let changes = os_changes(PresetId::Companion, &cfg);
        assert!(!changes.is_empty() && !is_current(PresetId::Companion, &cfg));
        let plan = aether_config::preset_plan(PresetId::Companion, &cfg);
        assert!(plan.after.all_off());
    }

    #[test]
    fn clean_desktop_lists_every_exact_change_in_plain_words() {
        let cfg = Config::default();
        let changes = os_changes(PresetId::CleanDesktop, &cfg);
        let labels: Vec<&str> = changes.iter().map(|c| change_label(*c)).collect();
        assert_eq!(
            labels,
            [
                "Win opens the App Menu instead of Start",
                "Win+S opens AetherShell search instead of Windows Search",
                "The App Dock turns on",
                "The Windows taskbar is hidden; the top bar replaces it",
            ]
        );
        // Every label is sentence case and never mentions config keys.
        for l in &labels {
            assert!(l.chars().next().is_some_and(char::is_uppercase) && !l.contains('_'), "{l}");
        }
        assert!(!is_current(PresetId::CleanDesktop, &cfg));
    }

    #[test]
    fn gamer_shows_gaming_and_obs_and_never_touches_windows() {
        let mut cfg = Config::default();
        assert!(os_changes(PresetId::Gamer, &cfg).is_empty());
        for m in cfg.bar_layout.modules.iter_mut().filter(|m| GAMER_PILLS.contains(&m.id)) {
            m.visible = false;
        }
        cfg.bar_layout.modules.retain(|m| m.id != BarModuleId::Obs);
        let before = OsSurfaceState::from_config(&cfg);
        assert!(!is_current(PresetId::Gamer, &cfg));
        assert!(apply_gamer(&mut cfg));
        for id in GAMER_PILLS {
            let m = cfg.bar_layout.modules.iter().find(|m| m.id == id).unwrap();
            assert!(m.visible, "{id:?}");
        }
        assert_eq!(OsSurfaceState::from_config(&cfg), before, "zero OS replacements");
        assert!(OsSurfaceState::from_config(&cfg).all_off());
        assert!(!apply_gamer(&mut cfg), "idempotent");
        assert!(is_current(PresetId::Gamer, &cfg));
    }

    #[test]
    fn presets_map_to_their_specs() {
        for id in PRESETS {
            assert_eq!(of_spec(spec_id(id)), Some(id));
            assert!(super::super::schema::index_of(spec_id(id)).is_some());
        }
        assert_eq!(of_spec("theme"), None);
    }
}
