//! Launcher, Media, Gaming, Dock & desktop and Advanced sections.

use aether_types::{Config, MonitorTarget, QuickActionKind, TaskbarMode, WinKeysPolicy};
use aether_ui::scene::{Align, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, EditableList, ListRow};

use super::{Act, Disclosure, Field, Fix, Item, Ui, ROW_PAD};
use crate::win_key::WinKeyStatus;
use Item::{More, Spec};

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

fn count_with_keys<'a>(n: usize, noun: &str, sigil: char, keys: impl Iterator<Item = &'a str>) -> String {
    let keys: Vec<String> = keys.take(4).map(|k| format!("{sigil}{k}")).collect();
    if keys.is_empty() {
        count(n, noun)
    } else {
        format!("{}: {}", count(n, noun), keys.join(" "))
    }
}

/// Live description replacing a spec's static one.
pub fn summary(cfg: &Config, id: &str) -> Option<String> {
    Some(match id {
        "launcher.quicklinks" => {
            let keys = cfg.quicklinks.iter().map(|q| q.keyword.as_str());
            count_with_keys(cfg.quicklinks.len(), "quicklink", '@', keys)
        }
        "launcher.snippets" => {
            let keys = cfg.snippets.iter().map(|s| s.keyword.as_str());
            count_with_keys(cfg.snippets.len(), "snippet", ';', keys)
        }
        "gaming.extra_game_dirs" => count(cfg.gaming.extra_game_dirs.len(), "extra folder"),
        _ => return None,
    })
}

/// User-facing name of a center action kind.
pub fn quick_label(k: QuickActionKind) -> &'static str {
    match k {
        QuickActionKind::Captures => "Screenshots",
        QuickActionKind::Lens => "Screen Lens",
        QuickActionKind::Clipboard => "Clipboard",
        QuickActionKind::Files => "Files",
        QuickActionKind::Media => "Media",
        QuickActionKind::Notes => "Notes",
    }
}

/// Detail of the Center action row: what Auto resolves to right now (empty otherwise).
pub fn quick_now(cfg: &Config, now: Option<QuickActionKind>) -> String {
    match now {
        Some(k) if cfg.bar_layout.quick_action.is_auto() => format!("Now: {}", quick_label(k)),
        _ => String::new(),
    }
}

/// Tray icons read through UI Automation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TrayHealth {
    /// Not read yet.
    #[default]
    Unknown,
    Live(usize),
    Unavailable,
}

/// What the Full Shell actually achieved on this PC, read by the window (never the config bools).
#[derive(Debug, Clone, PartialEq)]
pub struct Health {
    /// Hidden / all Windows taskbars.
    pub trays: (usize, usize),
    /// Displays with a top bar / all displays.
    pub bars: (usize, usize),
    pub win_key: WinKeyStatus,
    pub icons_hidden: bool,
    pub tray: TrayHealth,
    pub policy: WinKeysPolicy,
}

impl Default for Health {
    fn default() -> Self {
        Self {
            trays: (0, 0),
            bars: (0, 0),
            win_key: WinKeyStatus::Off,
            icons_hidden: false,
            tray: TrayHealth::Unknown,
            policy: WinKeysPolicy::default(),
        }
    }
}

/// One status line with at most one fix.
#[derive(Debug, Clone, PartialEq)]
pub struct HealthLine {
    pub text: String,
    pub ok: bool,
    pub fix: Option<(&'static str, Fix)>,
}

fn line(text: String, ok: bool, fix: (&'static str, Fix)) -> HealthLine {
    HealthLine { text, ok, fix: (!ok).then_some(fix) }
}

/// Honest checklist of the Full Shell parts `cfg` asks for (empty when it asks for none).
pub fn health_lines(cfg: &Config, h: &Health) -> Vec<HealthLine> {
    let mut out = Vec::new();
    let replace = cfg.desktop.taskbar_mode == TaskbarMode::Replace;
    if replace {
        let (hidden, total) = h.trays;
        let text = format!("Windows taskbar hidden on {hidden}/{total} displays");
        out.push(line(text, hidden >= total, ("Hide again", Fix::Trays)));
    }
    if cfg.monitor == MonitorTarget::All {
        let (bars, total) = h.bars;
        out.push(line(format!("Top bar on {bars}/{total} displays"), bars >= total, ("Refresh", Fix::Bars)));
    }
    if crate::win_key::hook_wanted(cfg, false) {
        let (text, ok) = match h.win_key {
            WinKeyStatus::Active => ("Windows key shortcuts are active", true),
            WinKeyStatus::Unavailable => ("Windows key shortcuts are unavailable", false),
            WinKeyStatus::Off => ("Windows key shortcuts pause while a game runs", true),
        };
        out.push(line(text.into(), ok, ("Retry", Fix::WinKey)));
    }
    if cfg.desktop.hide_desktop_icons {
        let text = if h.icons_hidden { "Desktop icons are hidden" } else { "Desktop icons are still showing" };
        out.push(line(text.into(), h.icons_hidden, ("Hide again", Fix::Icons)));
    }
    if replace && cfg.desktop.tray_uia {
        let (text, ok) = match h.tray {
            TrayHealth::Live(n) => (format!("Tray icons read ({n})"), true),
            TrayHealth::Unavailable => ("Tray icons unavailable; the tray peek shows them".into(), false),
            TrayHealth::Unknown => ("Reading tray icons\u{2026}".into(), true),
        };
        out.push(line(text, ok, ("Retry", Fix::Tray)));
    }
    out
}

/// The `NoWinKeys` / `DisabledHotkeys` notice (two lines), when such a policy is set.
pub const POLICY_NOTICE: [&str; 2] = [
    "A Windows policy on this PC turns off Windows key shortcuts.",
    "AetherShell's Win shortcuts still work in Full Shell; Windows' own ones won't.",
];

pub fn policy_applies(p: &WinKeysPolicy) -> bool {
    p.hkcu_no_win_keys || p.hklm_no_win_keys || !p.disabled_hotkeys.is_empty()
}

/// Adds a game folder; blank and duplicate (case-insensitive) paths are ignored.
pub fn add_game_dir(cfg: &mut Config, path: &str) -> bool {
    let path = path.trim().trim_matches('"');
    let bare = path.trim_end_matches('\\');
    // "D:" alone would mean the drive's current directory, so roots keep their backslash.
    let path = if bare.ends_with(':') { path } else { bare };
    let dirs = &mut cfg.gaming.extra_game_dirs;
    if path.is_empty() || dirs.iter().any(|d| d.eq_ignore_ascii_case(path)) {
        return false;
    }
    dirs.push(path.to_string());
    true
}

pub(super) fn launcher(ui: &mut Ui<'_>) {
    ui.card("Hotkeys", &[Spec("launcher_hotkey"), Spec("lens_hotkey")]);
    ui.card("Web answers", &[Spec("launcher_web.fx_enabled"), Spec("launcher_web.translate_enabled")]);
    ui.card("Shortcuts", &[Spec("launcher.quicklinks"), Spec("launcher.snippets")]);
    ui.card("Apps", &[Spec("preferred_terminal"), Spec("preferred_file_manager"), Spec("everything_exe")]);
}

pub(super) fn media(ui: &mut Ui<'_>) {
    ui.card(
        "Media hub",
        &[
            Spec("media.discord_limit_mb"),
            Spec("media.watch_downloads"),
            Spec("media.watch_obs"),
            Spec("media.replay_toast_enabled"),
            Spec("media.replay_toast_secs"),
        ],
    );
    ui.card(
        "Clipboard",
        &[
            Spec("media.clipboard_disk_cache"),
            More(
                Disclosure::ClipLimits,
                "History limits",
                &[Spec("media.clipboard_max_items"), Spec("media.clipboard_max_ram_mb")],
            ),
        ],
    );
}

pub(super) fn gaming(ui: &mut Ui<'_>) {
    ui.card("Frame cap", &[Spec("gaming.rtss_exe"), Spec("gaming.auto_cap_margin_hz")]);
    ui.group("Extra game folders");
    game_dirs(ui);
    ui.card(
        "OBS",
        &[
            Spec("obs.overlay_enabled"),
            Spec("obs.auto_read_ws_config"),
            More(Disclosure::ObsConn, "Connection", &[Spec("obs.host"), Spec("obs.port")]),
        ],
    );
}

fn game_dirs(ui: &mut Ui<'_>) {
    let s = ui.s();
    let cfg = ui.cfg;
    let rows: Vec<ListRow<'_>> = cfg
        .gaming
        .extra_game_dirs
        .iter()
        .map(|d| ListRow { label: d, detail: "", icon: Some("\u{E8B7}") })
        .collect();
    let list = EditableList { rows: &rows, selected: None, add_label: Some("Add folder") };
    let field = ui.take(ui.control_h(), 6.0 * s);
    ui.input(Field::GameDir, field, "", r"Folder path, e.g. D:\Games");
    let h = list.height(&ui.c.tokens);
    let area = ui.take(h, 0.0);
    list.draw(&mut ui.c, area, Act::GameDirs);
}

pub(super) fn desktop(ui: &mut Ui<'_>) {
    full_shell_health(ui);
    policy_notice(ui);
    ui.card(
        "Windows integration",
        &[
            Spec("desktop.taskbar_mode"),
            Spec("replace_win_key"),
            Spec("desktop.replace_win_s"),
            Spec("desktop.shell_chords"),
            Spec("apps.settings_win_i"),
            Spec("desktop.hide_desktop_icons"),
            Spec("desktop.replace_osd"),
            Spec("desktop.pass_media_keys"),
            Spec("desktop.win_n_button"),
        ],
    );
    // Only while Full Shell owns the taskbar and the Win key (rows without effect are hidden).
    ui.card(
        "Full Shell lock",
        &[
            Spec("shell.hard_lock"),
            Spec("shell.freeze_start"),
            Spec("shell.freeze_search"),
            Spec("shell.freeze_widgets"),
        ],
    );
    // v6.0-M2: Win+E and AetherShell's own folder / image opens (both off by default).
    ui.card("Aether apps", &[Spec("apps.files_win_e"), Spec("apps.files_internal")]);
    // Edge reveal: 120 ms dwell at the screen edge; the Dock hides 500 ms after the pointer leaves.
    ui.card(
        "App Dock",
        &[
            Spec("dock.enabled"),
            Spec("dock.position"),
            Spec("dock.icon_size"),
            Spec("dock.stacks"),
            Spec("dock.trash"),
            Spec("dock.hotkey"),
        ],
    );
    ui.card(
        "Hot corners",
        &[
            Spec("hot_corners.enabled"),
            Spec("hot_corners.top_left"),
            Spec("hot_corners.top_right"),
            Spec("hot_corners.bottom_left"),
            Spec("hot_corners.bottom_right"),
        ],
    );
}

/// Live checklist of what Full Shell achieved, one fix per failing line. Nothing at all when Full
/// Shell asks for nothing (Desktop and About & defaults).
pub(super) fn full_shell_health(ui: &mut Ui<'_>) {
    let Some(h) = ui.st.health.clone() else { return };
    let lines = health_lines(ui.cfg, &h);
    let s = ui.s();
    let pal = ui.c.pal;
    if !lines.is_empty() {
        ui.group("Full Shell");
        let row = ui.row_h(false);
        let card = ui.take(row * lines.len() as f32, 0.0);
        let radius = ui.c.tokens.corner_radius;
        ui.c.fill(card, radius, pal.pill_bg);
        let hairline = aether_types::ThemePalette::with_alpha(pal.border, (pal.border & 0xFF) as u8 / 2);
        let pad = ROW_PAD * s;
        for (n, l) in lines.iter().enumerate() {
            let r = Rect::new(card.x, card.y + n as f32 * row, card.w, row);
            if n > 0 {
                ui.c.fill(Rect::new(r.x + pad, r.y.round(), r.w - pad, 1.0), 0.0, hairline);
            }
            let side = ui.c.tokens.body_size * 1.5;
            // Semantic color only where action is needed; a good line stays muted.
            let (glyph, ink) = if l.ok { ("\u{E73E}", pal.muted) } else { ("\u{E7BA}", pal.warn) };
            ui.c.text(Rect::new(r.x + pad, r.y, side, r.h), glyph, FontRole::Icon, ink, Align::Left);
            let mut right = r.right() - pad;
            if let Some((label, fix)) = l.fix {
                let w = (ui.measure)(label, FontRole::Body) + 28.0 * s;
                let h = ui.control_h().min(r.h - 4.0);
                let b = Rect::new(right - w, r.y + (r.h - h) * 0.5, w, h);
                Button::new(label, ButtonStyle::Secondary).draw(&mut ui.c, b, Some(Act::Fix(fix)));
                right = b.x - 12.0 * s;
            }
            let x = r.x + pad + side + 8.0 * s;
            ui.c.text(Rect::new(x, r.y, (right - x).max(0.0), r.h), l.text.clone(), FontRole::Body, pal.text, Align::Left);
        }
    }
}

/// The read-only Windows-key policy notice with "Copy path", when such a policy is set.
fn policy_notice(ui: &mut Ui<'_>) {
    let Some(h) = ui.st.health.clone() else { return };
    let s = ui.s();
    let pal = ui.c.pal;
    if policy_applies(&h.policy) {
        ui.y += 12.0 * s;
        let small = ui.c.tokens.small_size;
        let line_h = (small * 1.5).round();
        let card = ui.take(2.0 * line_h + 24.0 * s, 0.0);
        let radius = ui.c.tokens.corner_radius;
        ui.c.fill(card, radius, pal.pill_bg);
        let pad = ROW_PAD * s;
        let label = "Copy path";
        let w = (ui.measure)(label, FontRole::Body) + 28.0 * s;
        let bh = ui.control_h().min(card.h - 4.0);
        let b = Rect::new(card.right() - pad - w, card.y + (card.h - bh) * 0.5, w, bh);
        Button::new(label, ButtonStyle::Secondary).draw(&mut ui.c, b, Some(Act::CopyPolicyPath));
        let tw = (b.x - card.x - pad - 12.0 * s).max(0.0);
        for (i, t) in POLICY_NOTICE.iter().enumerate() {
            let r = Rect::new(card.x + pad, card.y + 12.0 * s + i as f32 * line_h, tw, line_h);
            ui.c.text(r, *t, FontRole::Small, if i == 0 { pal.text } else { pal.muted }, Align::Left);
        }
    }
}

pub(super) fn advanced(ui: &mut Ui<'_>) {
    ui.card(
        "Configuration",
        &[Spec("advanced.open_config"), Spec("advanced.reimport"), More(Disclosure::Toml, "Show raw config", &[])],
    );
    if ui.st.is_open(Disclosure::Toml) {
        toml_preview(ui);
    }
    if ui.st.pacing.is_some() {
        ui.card("", &[More(Disclosure::Diagnostics, "Diagnostics", &[])]);
        if ui.st.is_open(Disclosure::Diagnostics) {
            let line = ui.st.pacing.clone().unwrap_or_default();
            ui.take(0.0, 8.0 * ui.s());
            ui.note(&line);
        }
    }
}

fn toml_preview(ui: &mut Ui<'_>) {
    let s = ui.s();
    // Still being read.
    let Some(toml) = ui.st.toml.as_deref() else { return };
    if toml.is_empty() {
        ui.note("The config file has not been written yet.");
        return;
    }
    ui.take(0.0, 8.0 * s);
    let line_h = (ui.c.tokens.small_size * 1.5).round();
    let pad = 12.0 * s;
    let panel = ui.take(toml.lines().count() as f32 * line_h + 2.0 * pad, 0.0);
    let (pal, radius) = (ui.c.pal, ui.c.tokens.corner_radius);
    ui.c.fill(panel, radius, pal.pill_bg);
    let view = ui.viewport;
    for (i, line) in toml.lines().enumerate() {
        let r = Rect::new(panel.x + pad, panel.y + pad + i as f32 * line_h, panel.w - 2.0 * pad, line_h);
        if r.bottom() < view.y || r.y > view.bottom() {
            continue;
        }
        let ink = match line.trim_start().as_bytes().first() {
            Some(b'[') => pal.accent,
            Some(b'#') => pal.muted,
            _ => pal.text,
        };
        ui.c.text(r, line, FontRole::Mono, ink, Align::Left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_count_entries() {
        let mut c = Config::default();
        assert!(summary(&c, "launcher.quicklinks").unwrap().starts_with("8 quicklinks: @g "));
        assert_eq!(summary(&c, "launcher.snippets").unwrap(), "0 snippets");
        c.gaming.extra_game_dirs.push(r"D:\G".into());
        assert_eq!(summary(&c, "gaming.extra_game_dirs").unwrap(), "1 extra folder");
        assert!(summary(&c, "theme").is_none());
    }

    #[test]
    fn health_lists_only_wanted_parts_honestly_with_one_fix_each() {
        let mut cfg = Config::default();
        let h = Health::default();
        assert!(health_lines(&cfg, &h).is_empty(), "Companion: nothing to check");
        cfg.desktop.taskbar_mode = TaskbarMode::Replace;
        cfg.monitor = MonitorTarget::All;
        cfg.desktop.shell_chords = true;
        cfg.desktop.hide_desktop_icons = true;
        let h = Health {
            trays: (1, 2),
            bars: (2, 2),
            win_key: WinKeyStatus::Unavailable,
            icons_hidden: true,
            tray: TrayHealth::Unavailable,
            ..Health::default()
        };
        let lines = health_lines(&cfg, &h);
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Windows taskbar hidden on 1/2 displays",
                "Top bar on 2/2 displays",
                "Windows key shortcuts are unavailable",
                "Desktop icons are hidden",
                "Tray icons unavailable; the tray peek shows them",
            ]
        );
        for l in &lines {
            assert_eq!(l.fix.is_some(), !l.ok, "{}", l.text);
        }
        assert_eq!(lines[0].fix, Some(("Hide again", Fix::Trays)));
        assert_eq!(lines[2].fix, Some(("Retry", Fix::WinKey)));
    }

    #[test]
    fn policy_notice_reads_as_one_sentence_pair() {
        let mut p = WinKeysPolicy::default();
        assert!(!policy_applies(&p));
        p.hklm_no_win_keys = true;
        assert!(policy_applies(&p));
        assert_eq!(
            POLICY_NOTICE.join(" "),
            "A Windows policy on this PC turns off Windows key shortcuts. AetherShell's Win shortcuts still work in Full Shell; Windows' own ones won't."
        );
        let p = WinKeysPolicy { disabled_hotkeys: "X".into(), ..WinKeysPolicy::default() };
        assert!(policy_applies(&p));
    }

    #[test]
    fn center_action_detail_names_the_resolved_kind_in_auto_only() {
        let mut c = Config::default();
        assert_eq!(quick_now(&c, Some(QuickActionKind::Captures)), "Now: Screenshots");
        assert_eq!(quick_now(&c, None), "");
        c.bar_layout.quick_action = aether_types::QuickActionPref::Lens;
        assert_eq!(quick_now(&c, Some(QuickActionKind::Captures)), "");
    }

    #[test]
    fn game_dirs_are_cleaned_and_unique() {
        let mut c = Config::default();
        assert!(add_game_dir(&mut c, r#" "D:\Games\" "#));
        assert!(!add_game_dir(&mut c, r"d:\games"));
        assert!(!add_game_dir(&mut c, "  "));
        assert!(add_game_dir(&mut c, r"E:\"));
        assert_eq!(c.gaming.extra_game_dirs, [r"D:\Games", r"E:\"]);
    }
}
