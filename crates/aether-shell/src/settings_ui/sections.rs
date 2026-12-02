//! Launcher, Media, Gaming, Dock & desktop and Advanced sections.

use aether_types::Config;
use aether_ui::scene::{Align, FontRole, Rect};
use aether_ui::widgets::{EditableList, ListRow};

use super::{Act, Disclosure, Field, Item, Ui};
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
    ui.card(
        "Windows integration",
        &[
            Spec("desktop.taskbar_mode"),
            Spec("replace_win_key"),
            Spec("desktop.replace_win_s"),
            Spec("desktop.win_n_button"),
        ],
    );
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
    fn game_dirs_are_cleaned_and_unique() {
        let mut c = Config::default();
        assert!(add_game_dir(&mut c, r#" "D:\Games\" "#));
        assert!(!add_game_dir(&mut c, r"d:\games"));
        assert!(!add_game_dir(&mut c, "  "));
        assert!(add_game_dir(&mut c, r"E:\"));
        assert_eq!(c.gaming.extra_game_dirs, [r"D:\Games", r"E:\"]);
    }
}
