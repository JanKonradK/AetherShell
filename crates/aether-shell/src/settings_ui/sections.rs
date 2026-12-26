//! Launcher, Media, Gaming, Dock & desktop and Advanced sections.

use aether_types::{Config, MonitorTarget, QuickActionKind, TaskbarMode, ThemePalette, WinKeysPolicy};
use aether_ui::scene::{inner_radius, Align, Canvas, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, EditableList, ListRow, Toggle, GLYPH_ADD};

use super::{schema, Act, Disclosure, Field, Fix, Item, Ui, GROUP_GAP, ROW_PAD};
use crate::launcher_widgets::{self, WidgetCard, WidgetId};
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
    "Snow's Win shortcuts still work in Full Shell; Windows' own ones won't.",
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
    widgets_group(ui);
    ui.card("File search", &[Spec("files.reindex")]);
    ui.card("Hotkeys", &[Spec("launcher_hotkey"), Spec("lens_hotkey"), Spec("lens_auto_search")]);
    ui.card("", &[More(Disclosure::MoreSpotlight, "Web answers, shortcuts and apps", &[
        Spec("launcher_web.fx_enabled"), Spec("launcher_web.translate_enabled"),
        Spec("launcher.quicklinks"), Spec("launcher.snippets"),
        Spec("preferred_terminal"), Spec("preferred_file_manager"),
    ])]);
}

/// Live description for the native file index status row.
pub fn file_index_summary(st: Option<&aether_files::FileIndexStatus>) -> Option<String> {
    let s = st?;
    let n = format_count(s.entry_count);
    match s.phase {
        aether_files::IndexPhase::Ready => Some(format!("{n} entries indexed \u{B7} live watching")),
        aether_files::IndexPhase::PriorityReady | aether_files::IndexPhase::Indexing => {
            Some(format!("{} \u{B7} {n} entries so far", s.phase.label()))
        }
        aether_files::IndexPhase::Cold => Some("Warming up local file index\u{2026}".to_string()),
    }
}

fn format_count(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// Widgets group at the top of Settings -> Launcher: master toggle, inert live preview using the
/// exact launcher row layout math, and a fixed-order source list.
fn widgets_group(ui: &mut Ui<'_>) {
    let s = ui.s();
    let pal = ui.c.pal;
    let visible = launcher_widgets::visible_items(&ui.cfg.launcher_widgets);

    // Header line: "Widgets" on the left and active count right-aligned on the same baseline.
    let small = ui.c.tokens.small_size;
    ui.y += GROUP_GAP * s;
    let head = ui.take(small * 1.5, 8.0 * s);
    let pad = ROW_PAD * s;
    let head_inner = Rect::new(head.x + pad, head.y, (head.w - 2.0 * pad).max(0.0), head.h);
    let head_bg = launcher_widgets::composite(pal.panel_bg, 0x0000_00FF);
    let head_muted = launcher_widgets::readable_muted(&pal, head_bg);
    ui.c.text(head_inner, "Widgets", FontRole::Small, head_muted, Align::Left);
    let count_label = format!("{} of {} active", visible.len(), launcher_widgets::MAX_WIDGETS);
    ui.c.text(head_inner, count_label, FontRole::Small, head_muted, Align::Right);

    let toggle_spec = schema::index_of("launcher_widgets.enabled");
    let toggle_h = toggle_spec.map_or(0.0, |i| ui.row_h(!ui.detail(i).is_empty()));
    let extra_h = launcher_widgets::row_height_extra(&ui.c.tokens);
    let preview_row_h = launcher_widgets::ROW_H + extra_h;
    let stage_pad = (10.0 * s).round();
    let band_pad_y = (12.0 * s).round();
    let stage_h = preview_row_h + 2.0 * stage_pad;
    let preview_band_h = stage_h + 2.0 * band_pad_y;
    let source_row_h = ui.row_h(false);
    let total_h = toggle_h + preview_band_h + source_row_h * WidgetId::ALL.len() as f32;

    // Level-1 pill_bg card, no stroke.
    let card = ui.take(total_h, 0.0);
    let radius = ui.c.tokens.corner_radius;
    ui.c.fill(card, radius, pal.pill_bg);
    let hairline = ThemePalette::with_alpha(pal.border, (pal.border & 0xFF) as u8 / 2);

    let mut y = card.y;
    if let Some(i) = toggle_spec {
        let r = Rect::new(card.x, y, card.w, toggle_h);
        ui.row_at(i, r);
        y += toggle_h;
        ui.c.fill(Rect::new(card.x + pad, y.round(), (card.w - pad).max(0.0), 1.0), 0.0, hairline);
    }

    // Inert live preview inset on a panel_bg stage (matching the Spotlight surface, no border).
    let stage = Rect::new(card.x + pad, y + band_pad_y, (card.w - 2.0 * pad).max(0.0), stage_h);
    let stage_radius = inner_radius(radius, 4.0 * s);
    ui.c.fill(stage, stage_radius, pal.panel_bg);
    let inner = stage.inset(stage_pad, stage_pad);
    draw_widget_preview(ui, inner, &visible, extra_h);
    y += preview_band_h;

    let card_bg = launcher_widgets::card_surface(&pal, pal.pill_bg);
    let row_muted = launcher_widgets::readable_muted(&pal, card_bg);
    for id in WidgetId::ALL {
        ui.c.fill(Rect::new(card.x + pad, y.round(), (card.w - pad).max(0.0), 1.0), 0.0, hairline);
        let r = Rect::new(card.x, y, card.w, source_row_h);
        widget_source_row(ui, r, id, &visible, row_muted);
        y += source_row_h;
    }
}

/// Maps a launcher row rectangle (`ROW_X..ROW_X+ROW_W`) proportionally into the Settings preview box.
fn map_preview_rect(src: crate::scene::Rect, inner: Rect) -> Rect {
    let scale_x = inner.w / launcher_widgets::ROW_W;
    let x = inner.x + (src.x - launcher_widgets::ROW_X) * scale_x;
    let right = inner.x + (src.right() - launcher_widgets::ROW_X) * scale_x;
    Rect::new(x, inner.y, (right - x).max(0.0), inner.h)
}

/// Renders the inert live preview row using `launcher_widgets::layout_widget_row` and sample cards.
fn draw_widget_preview(ui: &mut Ui<'_>, inner: Rect, visible: &[(WidgetId, u8)], extra_h: f32) {
    let pal = ui.c.pal;
    if visible.is_empty() {
        let stage_bg = launcher_widgets::composite(pal.panel_bg, 0x0000_00FF);
        let hint_ink = launcher_widgets::readable_muted(&pal, stage_bg);
        ui.c.text(
            inner,
            "Select up to 3 widgets below to preview the row",
            FontRole::Small,
            hint_ink,
            Align::Center,
        );
        return;
    }
    let min_w = launcher_widgets::min_card_width(&ui.c.tokens);
    let layout = launcher_widgets::layout_widget_row(visible, 0, 1.0, min_w, extra_h);
    for slot in &layout.cards {
        let rect = map_preview_rect(slot.rect, inner);
        let card = launcher_widgets::build_sample_card(slot.id, slot.rect.w);
        draw_preview_card(&mut ui.c, rect, &card);
    }
    if let Some(btn) = layout.page_button {
        let rect = map_preview_rect(btn, inner);
        ui.c.fill(rect, launcher_widgets::CARD_RADIUS, pal.pill_bg);
        ui.c.text(rect, layout.page_label(), FontRole::Small, pal.text, Align::Center);
    }
}

/// Borderless, inert preview card matching `launcher_widgets::draw_card` hierarchy and contrast.
fn draw_preview_card(c: &mut Canvas<Act>, r: Rect, card: &WidgetCard) {
    let pal = c.pal;
    let small_h = (c.tokens.small_size * 1.4).ceil();
    let value_h = (c.tokens.body_size * 1.5).ceil();
    let fill = pal.pill_bg;
    c.fill(r, launcher_widgets::CARD_RADIUS, fill);
    let bg = launcher_widgets::card_surface(&pal, fill);
    let muted = launcher_widgets::readable_muted(&pal, bg);
    let warn = if launcher_widgets::contrast_ratio(pal.warn, bg) >= 4.5 { pal.warn } else { pal.text };
    let pad_x = 12.0_f32.min(r.w * 0.12);
    let pad_y = 12.0_f32.min(r.h * 0.15);
    let line_gap = 2.0;
    let bar_h = 4.0;
    let inner = r.inset(pad_x, pad_y);

    let icon = Rect::new(inner.x, inner.y, small_h.min(inner.w), small_h);
    c.text(icon, card.id.glyph(), FontRole::Icon, muted, Align::Center);
    let topic_x = icon.right() + 6.0;
    let topic = Rect::new(topic_x, inner.y, (inner.right() - topic_x).max(0.0), small_h);
    c.text(topic, card.topic, FontRole::Small, muted, Align::Left);

    let value = Rect::new(inner.x, topic.bottom() + line_gap, inner.w, value_h);
    let ink = if card.alert { warn } else { pal.text };
    c.text(value, card.value.as_str(), FontRole::BodyBold, ink, Align::Left);

    let line: Vec<&str> = card.detail.iter().chain(&card.context).map(String::as_str).collect();
    if !line.is_empty() {
        let rect = Rect::new(inner.x, value.bottom() + line_gap, inner.w, small_h);
        c.text(rect, line.join(" \u{B7} "), FontRole::Small, muted, Align::Left);
    }
    if let Some(p) = card.progress {
        let track = Rect::new(inner.x, inner.bottom() - bar_h, inner.w, bar_h);
        c.fill(track, 0.4 * bar_h, ThemePalette::with_alpha(pal.text, 0x26));
        let done = Rect::new(track.x, track.y, track.w * p, bar_h);
        if done.w > 0.5 {
            c.fill(done, 0.4 * bar_h, if card.alert { warn } else { muted });
        }
    }
}

/// One fixed-position widget source row: icon + label on the left, contextual reorder/resize
/// controls and aligned toggle on the right.
fn widget_source_row(ui: &mut Ui<'_>, r: Rect, id: WidgetId, visible: &[(WidgetId, u8)], muted: u32) {
    let s = ui.s();
    let pal = ui.c.pal;
    let pad = ROW_PAD * s;
    let wcfg = &ui.cfg.launcher_widgets;
    let included = visible.iter().any(|(w, _)| *w == id);
    let can_add = visible.len() < launcher_widgets::MAX_WIDGETS;

    let (tw, th) = Toggle::size(&ui.c.tokens);
    let toggle_r = Rect::new(r.right() - pad - tw, r.y + (r.h - th) * 0.5, tw, th);
    if included || can_add {
        ui.toggle(included, toggle_r, Act::WidgetToggle(id));
    } else {
        Toggle::new(false).draw::<Act>(&mut ui.c, toggle_r, None);
    }

    let btn_h = (28.0 * s).min(r.h - 8.0 * s).max(18.0);
    let btn_w = btn_h;
    let btn_gap = 4.0 * s;
    let btn_y = r.y + (r.h - btn_h) * 0.5;
    let mut x = toggle_r.x - 12.0 * s;
    let mut next_slot = || {
        x -= btn_w;
        let rect = Rect::new(x, btn_y, btn_w, btn_h);
        x -= btn_gap;
        rect
    };
    let larger_r = next_slot();
    let smaller_r = next_slot();
    let right_r = next_slot();
    let left_r = next_slot();

    let mut text_right = toggle_r.x - 12.0 * s;
    if included {
        text_right = left_r.x - 8.0 * s;
        for (show, glyph, rect, act) in [
            (launcher_widgets::can_move(wcfg, id, -1), "\u{E76B}", left_r, Act::WidgetMove(id, -1)),
            (launcher_widgets::can_move(wcfg, id, 1), "\u{E76C}", right_r, Act::WidgetMove(id, 1)),
            (launcher_widgets::can_resize(wcfg, id, false), "\u{E738}", smaller_r, Act::WidgetResize(id, false)),
            (launcher_widgets::can_resize(wcfg, id, true), GLYPH_ADD, larger_r, Act::WidgetResize(id, true)),
        ] {
            if show {
                Button::new("", ButtonStyle::Ghost).icon(glyph).draw(&mut ui.c, rect, Some(act));
            }
        }
    }

    let ink = if included { pal.text } else { muted };
    let icon_w = ui.c.tokens.body_size * 1.5;
    let icon_r = Rect::new(r.x + pad, r.y, icon_w, r.h);
    ui.c.text(icon_r, id.glyph(), FontRole::Icon, ink, Align::Center);
    let label_x = icon_r.right() + 8.0 * s;
    let label_r = Rect::new(label_x, r.y, (text_right - label_x).max(0.0), r.h);
    ui.c.text(label_r, id.label(), FontRole::Body, ink, Align::Left);
}

pub(super) fn gaming_ai_system(ui: &mut Ui<'_>) {
    // Snow's own views first: sound, Wi-Fi and Bluetooth open in Control Center; the rest is
    // still Windows Settings.
    ui.card("System", &[
        Spec("win.sound"), Spec("win.network"), Spec("win.bluetooth"), Spec("win.display"),
        Spec("win.power"), Spec("win.startup"), Spec("win.defaults"),
    ]);
    super::win_catalog::draw(ui);
    ui.card("", &[More(Disclosure::MoreSystem, "Gaming, AI and media", &[])]);
    if ui.st.is_open(Disclosure::MoreSystem) {
        ui.card("Gaming", &[Spec("gaming.rtss_exe"), Spec("gaming.auto_cap_margin_hz")]);
        ui.group("Extra game folders");
        game_dirs(ui);
        if !ui.cfg.gaming.elevated_game_tasks.is_empty() {
            ui.group("Games that start without an admin prompt");
            game_tasks(ui);
        }
        ui.card("AI usage", &[Spec("ai.auto_discover_t3"), Spec("ai.edit_accounts"), Spec("ai.refresh")]);
        ui.card("Media & clipboard", &[
            Spec("media.watch_downloads"),
            More(Disclosure::ClipLimits, "Clipboard history limits", &[Spec("media.clipboard_max_items"), Spec("media.clipboard_max_ram_mb")]),
        ]);
    }
    advanced(ui);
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

/// Opt-in prompt-free game launches (set up from a game's actions in Spotlight); removing one
/// deletes its scheduled task after one administrator prompt.
fn game_tasks(ui: &mut Ui<'_>) {
    let cfg = ui.cfg;
    let rows: Vec<ListRow<'_>> = cfg
        .gaming
        .elevated_game_tasks
        .iter()
        .map(|t| ListRow { label: &t.name, detail: &t.exe_path, icon: Some("\u{E7FC}") })
        .collect();
    let list = EditableList { rows: &rows, selected: None, add_label: None };
    let h = list.height(&ui.c.tokens);
    let area = ui.take(h, 0.0);
    list.draw(&mut ui.c, area, Act::GameTasks);
}

pub(super) fn desktop(ui: &mut Ui<'_>) {
    full_shell_health(ui);
    policy_notice(ui);
    // Open-apps Dock front and center with pure-macOS toggle, labels, and multi-monitor follow.
    ui.card("App Dock", &[
        Spec("dock.enabled"), Spec("dock.auto_hide"), Spec("dock.lock_position"), Spec("dock.pure_macos"), Spec("dock.show_labels"),
        Spec("dock.multi_monitor"), Spec("dock.position"), Spec("dock.icon_size"), Spec("dock.magnification_pct"), Spec("dock.pinned_only"),
        Spec("dock.activity"), Spec("dock.ring_colors"), Spec("dock.stacks"),
        Spec("dock.trash"), Spec("dock.hotkey"),
    ]);
    ui.card("Windows integration", &[
        Spec("desktop.taskbar_mode"), Spec("replace_win_key"), Spec("desktop.replace_win_s"), Spec("desktop.alt_tab"), Spec("apps.settings_win_i"),
        More(Disclosure::MoreWindows, "More replacements", &[
            Spec("desktop.keep_in_reach"), Spec("desktop.shell_chords"), Spec("desktop.hide_desktop_icons"),
            Spec("desktop.replace_osd"), Spec("desktop.pass_media_keys"), Spec("desktop.win_n_button"),
        ]),
    ]);
    // Only while Full Shell owns the taskbar and the Win key (rows without effect are hidden).
    ui.card("Full Shell lock", &[
        Spec("shell.hard_lock"), Spec("shell.freeze_start"), Spec("shell.freeze_search"), Spec("shell.freeze_widgets"),
    ]);
    ui.card("Window styling & tiling", &[
        Spec("wm.enabled"),
        More(Disclosure::WmFineTune, "Borders, corners and tiling", &[
            Spec("wm.focus_border"), Spec("wm.caption_tint"), Spec("wm.corners"),
            Spec("wm.dark_titlebars"), Spec("wm.tiling_chords"), Spec("wm.gap_dip"),
        ]),
        More(Disclosure::WmExclude, "Excluded apps", &[Spec("wm.exclude_exes")]),
    ]);
    ui.card("Advanced", &[More(Disclosure::SharedCorners, "Shared corner defaults", &[
        Spec("hot_corners.enabled"), Spec("hot_corners.top_left"), Spec("hot_corners.top_right"),
        Spec("hot_corners.bottom_left"), Spec("hot_corners.bottom_right"),
    ])]);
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
            "A Windows policy on this PC turns off Windows key shortcuts. Snow's Win shortcuts still work in Full Shell; Windows' own ones won't."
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
