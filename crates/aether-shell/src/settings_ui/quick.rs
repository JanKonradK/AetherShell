//! Quick setup: the Full Shell hero ("Hide Windows"), Companion ("Restore Windows") and Gamer, and
//! the 30 s Keep/Revert bar mirroring the single `confirm` session (`confirm::view()`).
//!
//! Applying runs through `desktop_preset` (crash-safe, verified, reversible); this module only
//! describes the presets, lists what they would change and applies the pure config part of Gamer.

use aether_types::{
    BarDisplayMode, BarModuleConfig, BarModuleId, BarZone, Config, OsChange, PresetId,
};
use aether_ui::scene::{Align, FontRole, Rect};
use aether_ui::widgets::{Badge, Button, ButtonStyle, Tone};

use super::{Act, Ui, ROW_PAD};
use crate::confirm::ConfirmView;

/// Card order: the Full Shell hero, then Companion and Gamer. The deprecated Clean desktop keeps its
/// serde name and plan (old pending files) but is never offered.
pub const PRESETS: [PresetId; 3] = [PresetId::FullShell, PresetId::Companion, PresetId::Gamer];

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
        PresetId::Companion => "Snow next to Windows. Every Windows replacement stays off.",
        PresetId::CleanDesktop => "Snow replaces the taskbar, Start and Search, with the App Dock.",
        PresetId::Gamer => "Gaming and OBS on the bar. Nothing in Windows changes.",
        PresetId::FullShell => {
            "Hides the taskbar and desktop icons, and pauses Windows Start, Search and Widgets. Undo anytime."
        }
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


/// What applying `id` to `cfg` changes in Windows (empty: nothing).
pub fn os_changes(id: PresetId, cfg: &Config) -> Vec<OsChange> {
    aether_config::preset_plan(id, cfg).changes
}

/// Bar modules Gamer makes visible.
pub const GAMER_PILLS: [BarModuleId; 1] = [BarModuleId::Gaming];

/// The config part of Gamer: the Gaming pill is listed and visible (added to the right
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
        // Gamer = Companion + a visible Gaming pill: when both hold, only Companion is "In use".
        PresetId::Gamer => os && !apply_gamer(&mut cfg.clone()) && !is_current(PresetId::Companion, cfg),
        _ => os,
    }
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    for id in PRESETS {
        card(ui, id);
    }
}

/// Button of a card that is not in use: the hero's single primary, else a secondary.
pub fn button_label(id: PresetId) -> (&'static str, ButtonStyle) {
    match id {
        PresetId::FullShell => ("Hide Windows", ButtonStyle::Primary),
        PresetId::Companion => ("Restore Windows", ButtonStyle::Secondary),
        PresetId::Gamer | PresetId::CleanDesktop => ("Use", ButtonStyle::Secondary),
    }
}

fn card(ui: &mut Ui<'_>, id: PresetId) {
    let s = ui.s();
    let hero = id == PresetId::FullShell;
    let winter = ui.cfg.theme == aether_types::ThemeName::Hearth;
    let compact = ui.w < 400. * s;
    let (body, small) = (ui.c.tokens.body_size, ui.c.tokens.small_size);
    let lines = if hero { 3. } else { 2. };
    let details_h = small * 1.5 * lines;
    let head = if winter && compact {
        ui.control_h() + details_h + 24. * s
    } else if winter {
        body * 1.5 + details_h + 32. * s
    } else if hero { ui.row_h(true) + 24.0 * s } else { ui.row_h(true) };
    ui.y += 12.0 * s;
    let r = ui.take(head, 0.0);
    let (pal, radius) = (ui.c.pal, ui.c.tokens.corner_radius);
    // A pressed card sinks a little: its fill only, never the text (`PressFeedback`).
    let press = ui.st.motion.press.scale(Act::QuickPreset(id));
    let fill = if press < 1.0 { scaled(r, press) } else { r };
    if winter {
        let lit = if hero { ui.c.tokens.selected_bg } else { ui.c.tokens.surface_hi };
        ui.c.grad(fill, radius, lit, pal.pill_bg, false);
    } else {
        ui.c.fill(fill, radius.min(0.4 * fill.w.min(fill.h)), pal.pill_bg);
    }
    let i = super::schema::index_of(spec_id(id));
    if let Some(i) = i {
        ui.c.hit(r, Act::Row(i));
    }

    let pad = ROW_PAD * s;
    let inner = r.inset(pad, 0.0);
    let btn_h = ui.control_h().min(head - 4.0);
    let cy = if winter && compact { r.y + 8. * s + btn_h * 0.5 } else { r.y + head * 0.5 };
    let y = cy - btn_h * 0.5;
    let current = is_current(id, ui.cfg);
    let right = if current {
        let text = "In use";
        let (bw, bh) = Badge::size(&ui.c.tokens, (ui.measure)(text, Badge::ROLE));
        let b = Rect::new(inner.right() - bw, cy - bh * 0.5, bw, bh);
        Badge::new(text, Tone::Neutral).draw(&mut ui.c, b);
        b.x
    } else {
        let (label, style) = button_label(id);
        let w = (ui.measure)(label, FontRole::Body) + 28.0 * s;
        let b = Rect::new(inner.right() - w, y, w, btn_h);
        Button::new(label, style).draw(&mut ui.c, b, Some(Act::QuickPreset(id)));
        b.x
    };
    if winter {
        let mut x = inner.x;
        if !compact {
            let size = 38. * s;
            let tile = Rect::new(x, r.y + (head - size) * 0.5, size, size);
            let glyph = match id {
                PresetId::FullShell => "\u{E8A7}",
                PresetId::Companion => "\u{E737}",
                PresetId::Gamer => "\u{E7FC}",
                PresetId::CleanDesktop => "\u{E7F4}",
            };
            ui.c.fill(tile, 10. * s, pal.panel_bg);
            ui.c.text(tile, glyph, FontRole::Icon, if hero { pal.accent } else { pal.text }, Align::Center);
            x += size + 12. * s;
        }
        let w = (right - x - 12. * s).max(0.);
        let desc = description(id);
        let desc_w = if compact { inner.w } else { w };
        // Leave headroom for the last word to move onto the next line.
        let n = ((ui.measure)(desc, FontRole::Small) / (desc_w - 32. * s).max(1.)).ceil().clamp(1., lines);
        let top = if compact { cy - body * 0.75 } else {
            r.y + (head - body * 1.5 - small * 1.5 * n - 4. * s) * 0.5
        };
        let label = Rect::new(x, top, w, body * 1.5);
        ui.c.text(label, title(id), FontRole::BodyBold, pal.text, Align::Left);
        let detail_y = if compact { y + btn_h + 4. * s } else { label.bottom() + 4. * s };
        let detail = Rect::new(x, detail_y, desc_w, (r.bottom() - detail_y - 6. * s).min(details_h));
        ui.c.text_wrap(detail, desc, FontRole::Small, pal.muted, Align::Left);
        return;
    }
    let text_w = (right - inner.x - 12.0 * s).max(0.0);
    let title_role = if hero { FontRole::BodyBold } else { FontRole::Body };
    let top = r.y + (head - body * 1.5 - small * 1.5) * 0.5;
    ui.c.text(Rect::new(inner.x, top, text_w, body * 1.5), title(id), title_role, pal.text, Align::Left);
    let detail = Rect::new(inner.x, top + body * 1.5, text_w, small * 1.5);
    ui.c.text(detail, description(id), FontRole::Small, pal.muted, Align::Left);
}

/// `r` scaled about its centre (press feedback on a fill).
fn scaled(r: Rect, k: f32) -> Rect {
    let (w, h) = (r.w * k, r.h * k);
    Rect::new(r.x + (r.w - w) * 0.5, r.y + (r.h - h) * 0.5, w, h)
}

/// Bottom bar while an applied OS change waits for Keep (the same session as the floating banner):
/// countdown, Revert and Keep.
pub(super) fn strip(ui: &mut Ui<'_>, r: Rect, view: ConfirmView) {
    let secs = view.secs_left;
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
    let line = format!("{}: keep these changes? Otherwise they revert.", view.title);
    ui.c.text(text, line, FontRole::Body, pal.text, Align::Left);
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{OsSurfaceState, TaskbarMode};

    /// One plain sentence per OS change. The inline Clean desktop list is gone from the UI; the
    /// wording stays pinned by tests for the Keep/Revert summary that will reuse it.
    fn change_label(change: OsChange) -> &'static str {
        match change {
            OsChange::ReplaceWinKey(true) => "Win opens the App Menu instead of Start",
            OsChange::ReplaceWinKey(false) => "Win opens Start again",
            OsChange::ReplaceWinS(true) => "Win+S opens Snow search instead of Windows Search",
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
            OsChange::ShellChords(true) => "Win+A, Win+N, Win+V and similar shortcuts open Snow",
            OsChange::ShellChords(false) => "Windows shortcuts open Windows again",
            OsChange::ReplaceOsd(true) => "Volume and media keys show the Snow indicator",
            OsChange::ReplaceOsd(false) => "Volume and media keys show the Windows indicator again",
            OsChange::HideDesktopIcons(true) => "Desktop icons are hidden",
            OsChange::HideDesktopIcons(false) => "Desktop icons come back",
            OsChange::BarAllMonitors(true) => "The top bar appears on every display",
            OsChange::BarAllMonitors(false) => "The top bar returns to one display",
            OsChange::HardLock(true) => "The Windows taskbar stays locked away",
            OsChange::HardLock(false) => "The Windows taskbar lock is released",
            OsChange::FreezeStart(true) => "Windows Start is paused",
            OsChange::FreezeStart(false) => "Windows Start runs again",
            OsChange::FreezeSearch(true) => "Windows Search is paused",
            OsChange::FreezeSearch(false) => "Windows Search runs again",
            OsChange::FreezeWidgets(true) => "Windows Widgets are paused",
            OsChange::FreezeWidgets(false) => "Windows Widgets run again",
            OsChange::SettingsWinI(true) => "Win+I opens Snow Settings",
            OsChange::SettingsWinI(false) => "Win+I opens Windows Settings again",
            OsChange::WmEnabled(true) => "Window styling turns on",
            OsChange::WmEnabled(false) => "Window styling turns off",
            OsChange::WmTilingChords(true) => "Win+Alt and the arrow keys tile windows",
            OsChange::WmTilingChords(false) => "Win+Alt and the arrow keys belong to Windows again",
            OsChange::AltTab(true) => "Alt+Tab opens the Snow window switcher",
            OsChange::AltTab(false) => "Alt+Tab opens the Windows switcher again",
            OsChange::KeepInReach(true) => "Windows with a hidden title bar move back into view",
            OsChange::KeepInReach(false) => "Windows stay where they are",
        }
    }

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
                "Win+S opens Snow search instead of Windows Search",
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
    fn gamer_shows_gaming_and_never_touches_windows() {
        let mut cfg = Config::default();
        assert!(os_changes(PresetId::Gamer, &cfg).is_empty());
        for m in cfg.bar_layout.modules.iter_mut().filter(|m| GAMER_PILLS.contains(&m.id)) {
            m.visible = false;
        }
        cfg.bar_layout.modules.retain(|m| m.id != BarModuleId::Gaming);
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
        assert!(is_current(PresetId::Companion, &cfg) && !is_current(PresetId::Gamer, &cfg), "one In use badge");
    }

    #[test]
    fn full_shell_is_the_hero_and_clean_desktop_is_not_offered() {
        assert_eq!(PRESETS[0], PresetId::FullShell);
        assert!(!PRESETS.contains(&PresetId::CleanDesktop));
        assert_eq!(button_label(PresetId::FullShell), ("Hide Windows", ButtonStyle::Primary));
        assert_eq!(button_label(PresetId::Companion).0, "Restore Windows");
        // Exactly one primary button among the cards.
        assert_eq!(PRESETS.iter().filter(|p| button_label(**p).1 == ButtonStyle::Primary).count(), 1);
        let cfg = Config::default();
        let changes = os_changes(PresetId::FullShell, &cfg);
        for want in [OsChange::HideDesktopIcons(true), OsChange::ShellChords(true), OsChange::BarAllMonitors(true)] {
            assert!(changes.contains(&want), "{want:?}");
        }
        assert!(!is_current(PresetId::FullShell, &cfg) && is_current(PresetId::Companion, &cfg));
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
