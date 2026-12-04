//! Notification-area icon, balloon notifications and custom ULW context menu.

use aether_types::{ActionId, DesignTokens, HubTab};
use aether_ui::gfx::Gfx;
use aether_ui::overlay::menu::{ContextMenuHost, MenuEntry, MenuState};
use aether_ui::overlay::toast::{enum_monitors, monitor_index_at};
use aether_ui::scene::Rect;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::worker::WM_APP_TRAY;

const UID: u32 = 1;
const BASE_ID: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Settings,
    Launcher,
    Lens,
    ColorPick,
    Dock,
    Hub(HubTab),
    Overlay,
    SaveReplay,
    CycleTheme,
    OpenConfig,
    ReloadConfig,
    DebloatFolder,
    Exit,
}

#[derive(Clone, Copy)]
struct Spec {
    label: &'static str,
    shortcut: Option<&'static str>,
    icon: Option<char>,
    danger: bool,
    cmd: TrayCommand,
}

const fn item(
    label: &'static str,
    shortcut: Option<&'static str>,
    icon: Option<char>,
    cmd: TrayCommand,
) -> Option<Spec> {
    Some(Spec { label, shortcut, icon, danger: false, cmd })
}

const fn danger_item(label: &'static str, icon: Option<char>, cmd: TrayCommand) -> Option<Spec> {
    Some(Spec { label, shortcut: None, icon, danger: true, cmd })
}

/// Structured ULW menu entries (`None` = separator). Command IDs map to `BASE_ID + index`.
const MENU: [Option<Spec>; 27] = [
    item("AetherShell Settings", None, Some('\u{E713}'), TrayCommand::Settings),
    item("Open Launcher", Some("Alt+Space"), Some('\u{E721}'), TrayCommand::Launcher),
    item("Screen Lens", Some("Win+Alt+Q"), Some('\u{F406}'), TrayCommand::Lens),
    item("Color Eyedropper", Some("Win+Alt+C"), Some('\u{EF3C}'), TrayCommand::ColorPick),
    item("Toggle App Dock", Some("Win+Alt+D"), Some('\u{E8A9}'), TrayCommand::Dock),
    None,
    item("Metrics", None, Some('\u{E9D9}'), TrayCommand::Hub(HubTab::Metrics)),
    item("AI Usage", Some("Ctrl+Alt+A"), Some('\u{E99A}'), TrayCommand::Hub(HubTab::AiUsage)),
    item("Audio Mixer", Some("Ctrl+Alt+V"), Some('\u{E767}'), TrayCommand::Hub(HubTab::Audio)),
    item("Gaming", Some("Ctrl+Alt+G"), Some('\u{E7FC}'), TrayCommand::Hub(HubTab::Gaming)),
    item("OBS", Some("Ctrl+Alt+O"), Some('\u{E714}'), TrayCommand::Hub(HubTab::Obs)),
    item("Schedule", Some("Ctrl+Alt+C"), Some('\u{E787}'), TrayCommand::Hub(HubTab::Schedule)),
    item("Network", Some("Ctrl+Alt+N"), Some('\u{E701}'), TrayCommand::Hub(HubTab::Network)),
    item("Files", Some("Ctrl+Alt+F"), Some('\u{E8B7}'), TrayCommand::Hub(HubTab::Files)),
    item("Captures", Some("Ctrl+Alt+S"), Some('\u{E722}'), TrayCommand::Hub(HubTab::Captures)),
    item("Focus", None, Some('\u{E916}'), TrayCommand::Hub(HubTab::Productivity)),
    None,
    item("Input Overlay", Some("Ctrl+Alt+K"), Some('\u{E765}'), TrayCommand::Overlay),
    item("Save Replay", Some("Ctrl+Alt+R"), Some('\u{E72C}'), TrayCommand::SaveReplay),
    None,
    item("Cycle Theme", None, Some('\u{E790}'), TrayCommand::CycleTheme),
    item("Open config.v3.toml", None, Some('\u{E8A5}'), TrayCommand::OpenConfig),
    item("Reload Config", None, Some('\u{E72C}'), TrayCommand::ReloadConfig),
    item("Debloat Script Folder", None, Some('\u{E8B7}'), TrayCommand::DebloatFolder),
    None,
    danger_item("Exit AetherShell", Some('\u{E7E8}'), TrayCommand::Exit),
    None,
];

// Trim trailing dummy separator in MENU_ENTRIES via clean slice length:
const MENU_LEN: usize = 26;

pub fn command(id: usize) -> Option<TrayCommand> {
    let idx = id.checked_sub(BASE_ID)?;
    if idx >= MENU_LEN {
        return None;
    }
    MENU.get(idx)?.map(|s| s.cmd)
}

/// Menu entries with the launcher, lens and dock shortcuts read from the live config.
pub fn build_menu_entries() -> Vec<MenuEntry> {
    build_menu_entries_for(&crate::app::config())
}

pub fn build_menu_entries_for(cfg: &aether_types::Config) -> Vec<MenuEntry> {
    let mut entries = build_menu_entries_with(&cfg.launcher_hotkey, &cfg.lens_hotkey, &cfg.dock.hotkey);
    with_extras(&mut entries, cfg);
    entries
}

/// Tray rows outside [`TrayCommand`] (whose dispatch lives in `app::tray_command`); run them with
/// [`run_extra`] after [`extra_command`] resolves the id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayExtra {
    /// Opens the launcher on its Apps page.
    AppMenu,
    /// Applies the Full Shell preset (30 s Keep window); listed while every OS replacement is off.
    MakeDesktop,
    /// "Restore Windows desktop": applies and keeps the Companion preset (every OS replacement
    /// off); listed while any replacement is on.
    RestoreTaskbar,
    /// Keeps the pending 30 s change (same as the banner's primary button); listed only while a
    /// Keep/Revert banner is up.
    KeepPending,
}

const EXTRA_BASE: usize = 200;
const EXTRAS: [TrayExtra; 4] =
    [TrayExtra::AppMenu, TrayExtra::MakeDesktop, TrayExtra::RestoreTaskbar, TrayExtra::KeepPending];

/// Label of the Keep row for a pending session of `kind`.
fn keep_label(kind: crate::confirm::Kind) -> &'static str {
    match kind {
        crate::confirm::Kind::Preset(aether_types::PresetId::FullShell) => "Keep Full Shell",
        _ => "Keep changes",
    }
}

pub fn extra_command(id: usize) -> Option<TrayExtra> {
    EXTRAS.get(id.checked_sub(EXTRA_BASE)?).copied()
}

fn extra_entry(x: TrayExtra) -> MenuEntry {
    let (label, icon) = match x {
        TrayExtra::AppMenu => ("Open App Menu", '\u{E8FC}'),
        TrayExtra::MakeDesktop => ("Make AetherShell your desktop", '\u{E7F4}'),
        TrayExtra::RestoreTaskbar => ("Restore Windows desktop", '\u{E7C4}'),
        TrayExtra::KeepPending => (crate::confirm::session().map_or("Keep changes", |s| keep_label(s.kind)), '\u{E73E}'),
    };
    let id = EXTRA_BASE + EXTRAS.iter().position(|e| *e == x).unwrap_or(0);
    MenuEntry::Action {
        id: ActionId(id as u32),
        label: label.into(),
        shortcut: None,
        icon: Some(icon),
        danger: false,
        disabled: false,
    }
}

/// "Open App Menu" after "Open Launcher"; before the exit group, "Make AetherShell your desktop"
/// while every OS replacement is off, else "Restore Windows desktop".
fn with_extras(entries: &mut Vec<MenuEntry>, cfg: &aether_types::Config) {
    let launcher = entries.iter().position(|e| {
        matches!(e, MenuEntry::Action { id, .. } if command(id.0 as usize) == Some(TrayCommand::Launcher))
    });
    entries.insert(launcher.map_or(0, |i| i + 1), extra_entry(TrayExtra::AppMenu));
    let row = if aether_types::OsSurfaceState::from_config(cfg).all_off() { TrayExtra::MakeDesktop } else { TrayExtra::RestoreTaskbar };
    let exit_group = entries.iter().rposition(|e| matches!(e, MenuEntry::Separator)).unwrap_or(entries.len());
    entries.insert(exit_group, extra_entry(row));
    if crate::confirm::is_pending() {
        // First row: the change reverts on its own unless kept.
        entries.insert(0, extra_entry(TrayExtra::KeepPending));
    }
}

/// Runs a [`TrayExtra`] row.
pub fn run_extra(x: TrayExtra) {
    match x {
        TrayExtra::AppMenu => crate::launcher_window::open_mode(aether_types::LauncherMode::Apps),
        TrayExtra::MakeDesktop => match crate::desktop_preset::apply(aether_types::PresetId::FullShell) {
            Ok(()) => {
                let secs = crate::desktop_preset::CONFIRM_SECS;
                crate::app::set_bar_toast(format!("AetherShell is your desktop \u{2014} Keep or Revert on the banner within {secs} s"), true);
            }
            Err(e) => crate::app::set_bar_toast(e, false),
        },
        TrayExtra::RestoreTaskbar => match crate::desktop_preset::apply(aether_types::PresetId::Companion) {
            Ok(()) => {
                crate::desktop_preset::keep();
                crate::app::set_bar_toast("Windows desktop restored".into(), true);
            }
            Err(e) => crate::app::set_bar_toast(e, false),
        },
        TrayExtra::KeepPending => {
            if crate::confirm::keep() {
                crate::app::set_bar_toast("Kept".into(), true);
            }
        }
    }
}

/// Shortcut label shown for `cmd`: the effective registered binding (same fallbacks as
/// `hotkeys`) for the configurable ones, else the fixed label.
fn shortcut_label(cmd: TrayCommand, fixed: Option<&'static str>, bindings: &[crate::hotkeys::Binding]) -> Option<String> {
    use crate::hotkeys::Hotkey;
    let key = match cmd {
        TrayCommand::Launcher => Hotkey::Launcher,
        TrayCommand::Lens => Hotkey::Lens,
        TrayCommand::Dock => Hotkey::Dock,
        _ => return fixed.map(str::to_string),
    };
    bindings.iter().find(|b| b.key == key).map(|b| b.label.clone()).or_else(|| fixed.map(str::to_string))
}

pub fn build_menu_entries_with(launcher: &str, lens: &str, dock: &str) -> Vec<MenuEntry> {
    let bindings = crate::hotkeys::bindings_with_hotkeys(launcher, lens, dock);
    MENU[..MENU_LEN]
        .iter()
        .enumerate()
        .map(|(i, spec)| match spec {
            None => MenuEntry::Separator,
            Some(s) => MenuEntry::Action {
                id: ActionId((BASE_ID + i) as u32),
                label: s.label.to_string(),
                shortcut: shortcut_label(s.cmd, s.shortcut, &bindings),
                icon: s.icon,
                danger: s.danger,
                disabled: false,
            },
        })
        .collect()
}

/// Presents the custom ULW context menu anchored at the cursor inside its monitor work area.
pub fn show_ulw_menu(
    host: &mut ContextMenuHost,
    gfx: &Gfx,
    tokens: &DesignTokens,
    owner_hwnd: HWND,
    notify_msg: u32,
) {
    host.set_notify(owner_hwnd, notify_msg);
    let mut pt = POINT::default();
    // SAFETY: local POINT out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let monitors = enum_monitors();
    let mon = monitor_index_at(&monitors, (pt.x, pt.y)).and_then(|i| monitors.get(i));
    let (work_area, dpi) = mon.map_or_else(
        || (Rect::new(0.0, 0.0, 1920.0, 1040.0), 96),
        |m| (m.rect(), m.dpi),
    );
    let state = MenuState::new(
        build_menu_entries(),
        (pt.x as f32, pt.y as f32),
        work_area,
        dpi,
    );
    let _ = host.show(gfx, tokens, state);
}

pub struct Tray {
    icon: Option<HICON>,
}

impl Tray {
    pub fn add(hwnd: HWND) -> Self {
        let tray = Self { icon: make_icon() };
        tray.show(hwnd);
        tray
    }

    /// (Re)adds the icon idempotently (safe under duplicate `TaskbarCreated` broadcasts).
    pub fn show(&self, hwnd: HWND) {
        let mut d = data(hwnd);
        d.uFlags = NIF_MESSAGE | NIF_TIP | NIF_ICON;
        d.uCallbackMessage = WM_APP_TRAY;
        // SAFETY: struct fully initialised; falls back to the stock icon.
        unsafe {
            d.hIcon = self.icon.or_else(|| LoadIconW(None, IDI_APPLICATION).ok()).unwrap_or_default();
            copy_wide(&mut d.szTip, "AetherShell");
            if !Shell_NotifyIconW(NIM_MODIFY, &d).as_bool() {
                let _ = Shell_NotifyIconW(NIM_ADD, &d);
            }
            let mut ver = data(hwnd);
            ver.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &ver);
        }
    }

    pub fn remove(&mut self, hwnd: HWND) {
        // SAFETY: removing our own icon.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data(hwnd));
            if let Some(i) = self.icon.take() {
                let _ = DestroyIcon(i);
            }
        }
    }
}

/// Shows a balloon/toast notification from the tray icon.
pub fn notify(hwnd: HWND, title: &str, text: &str) {
    let mut d = data(hwnd);
    d.uFlags = NIF_INFO;
    d.dwInfoFlags = NIIF_NONE | NIIF_RESPECT_QUIET_TIME;
    copy_wide(&mut d.szInfoTitle, title);
    copy_wide(&mut d.szInfo, text);
    // SAFETY: struct fully initialised.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &d);
    }
}

/// Opens the custom ULW context menu at the cursor. Call with no state borrowed.
pub fn show_menu(_hwnd: HWND) {
    crate::app::open_tray_menu();
}

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: UID,
        ..Default::default()
    }
}

/// Copies `s` NUL-terminated, truncating on a character boundary.
fn copy_wide(dst: &mut [u16], s: &str) {
    let mut n = 0;
    let mut buf = [0u16; 2];
    for c in s.chars() {
        let u = c.encode_utf16(&mut buf);
        if n + u.len() >= dst.len() {
            break;
        }
        dst[n..n + u.len()].copy_from_slice(u);
        n += u.len();
    }
    dst[n..].fill(0);
}

/// 32×32 rounded-square geometric AetherShell monogram (circle-free, straight-alpha BGRA).
fn icon_pixels() -> Vec<u8> {
    const N: i32 = 32;
    let mut px = Vec::with_capacity((N * N * 4) as usize);
    let rounded_box = |px_x: f32, px_y: f32, half: f32, rad: f32| -> f32 {
        let qx = (px_x - 15.5).abs() - (half - rad);
        let qy = (px_y - 15.5).abs() - (half - rad);
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad
    };
    let seg_dist = |px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32| -> f32 {
        let (vx, vy) = (bx - ax, by - ay);
        let (wx, wy) = (px - ax, py - ay);
        let len2 = vx * vx + vy * vy;
        let t = if len2 > 0.0 { ((wx * vx + wy * vy) / len2).clamp(0.0, 1.0) } else { 0.0 };
        (px - (ax + t * vx)).hypot(py - (ay + t * vy))
    };

    for y in 0..N {
        for x in 0..N {
            let (fx, fy) = (x as f32, y as f32);
            // Outer rounded-square frame (radius 5 <= 0.4 * 26)
            let d_outer = rounded_box(fx, fy, 13.0, 5.0);
            let frame = (1.6 - d_outer.abs()).clamp(0.0, 1.0);
            let inner_bg = (0.5 - d_outer).clamp(0.0, 1.0) * 0.18;
            // Geometric Aether Chevron + crossbar silhouette
            let left_arm = seg_dist(fx, fy, 15.5, 7.5, 9.5, 22.5);
            let right_arm = seg_dist(fx, fy, 15.5, 7.5, 21.5, 22.5);
            let cross = seg_dist(fx, fy, 11.8, 17.5, 19.2, 17.5);
            let glyph_d = left_arm.min(right_arm).min(cross);
            let glyph = (1.9 - glyph_d).clamp(0.0, 1.0);

            let a = (frame.max(glyph).max(inner_bg) * 255.0).round().clamp(0.0, 255.0) as u8;
            if glyph > frame * 0.8 {
                px.extend_from_slice(&[0xF8, 0xBD, 0x38, a]); // BGRA #38BDF8
            } else {
                px.extend_from_slice(&[0x75, 0xC2, 0xE2, a]); // BGRA #E2C275
            }
        }
    }
    px
}

fn make_icon() -> Option<HICON> {
    let xor = icon_pixels();
    let and = [0u8; 32 * 4];
    // SAFETY: buffers match 32x32 at 32 bpp / 1 bpp.
    unsafe { CreateIcon(None, 32, 32, 1, 32, and.as_ptr(), xor.as_ptr()).ok() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_round_trip() {
        assert_eq!(command(BASE_ID), Some(TrayCommand::Settings));
        assert_eq!(command(BASE_ID + 1), Some(TrayCommand::Launcher));
        assert_eq!(command(BASE_ID + 5), None);
        assert_eq!(command(BASE_ID + MENU_LEN - 1), Some(TrayCommand::Exit));
        assert_eq!(command(0), None);
        for t in HubTab::ALL {
            assert!(
                MENU[..MENU_LEN].iter().flatten().any(|s| s.cmd == TrayCommand::Hub(*t)),
                "{t:?}"
            );
        }
        assert_eq!(command(9999), None);
    }

    #[test]
    fn shortcut_hints_follow_the_configured_hotkeys() {
        let shortcut = |entries: &[MenuEntry], cmd: TrayCommand| {
            entries.iter().find_map(|e| match e {
                MenuEntry::Action { id, shortcut, .. } if command(id.0 as usize) == Some(cmd) => shortcut.clone(),
                _ => None,
            })
        };
        let e = build_menu_entries_with("Ctrl+Shift+Space", "Win+Shift+L", "Ctrl+Alt+J");
        assert_eq!(shortcut(&e, TrayCommand::Launcher).as_deref(), Some("Ctrl+Shift+Space"));
        assert_eq!(shortcut(&e, TrayCommand::Lens).as_deref(), Some("Win+Shift+L"));
        assert_eq!(shortcut(&e, TrayCommand::Dock).as_deref(), Some("Ctrl+Alt+J"));
        assert_eq!(shortcut(&e, TrayCommand::SaveReplay).as_deref(), Some("Ctrl+Alt+R"));
        // Unparseable config falls back to the defaults hotkeys actually registers.
        let e = build_menu_entries_with("nonsense", "", "Tab");
        assert_eq!(shortcut(&e, TrayCommand::Launcher).as_deref(), Some("Alt+Space"));
        assert_eq!(shortcut(&e, TrayCommand::Lens).as_deref(), Some("Win+Alt+Q"));
        assert_eq!(shortcut(&e, TrayCommand::Dock).as_deref(), Some("Win+Alt+D"));
    }

    #[test]
    fn ulw_menu_entries_match_commands_and_flag_exit_danger() {
        let entries = build_menu_entries_with("Alt+Space", "Win+Alt+Q", "Win+Alt+D");
        assert_eq!(entries.len(), MENU_LEN);
        match entries.last().unwrap() {
            MenuEntry::Action { id, label, danger, .. } => {
                assert!(danger);
                assert!(label.contains("Exit"));
                assert_eq!(command(id.0 as usize), Some(TrayCommand::Exit));
            }
            MenuEntry::Separator => panic!("expected Exit entry"),
        }
        assert!(entries.iter().any(|e| matches!(
            e,
            MenuEntry::Action { id, label, .. }
                if label.contains("Settings") && command(id.0 as usize) == Some(TrayCommand::Settings)
        )));
    }

    #[test]
    fn app_menu_is_offered_and_the_desktop_row_follows_os_replacements() {
        let labels = |e: &[MenuEntry]| -> Vec<String> {
            e.iter()
                .filter_map(|e| match e {
                    MenuEntry::Action { label, .. } => Some(label.clone()),
                    MenuEntry::Separator => None,
                })
                .collect()
        };
        let mut cfg = aether_types::Config::default();
        let e = build_menu_entries_for(&cfg);
        let l = labels(&e);
        let launcher = l.iter().position(|s| s == "Open Launcher").unwrap();
        assert_eq!(l[launcher + 1], "Open App Menu");
        assert!(l.iter().any(|s| s == "Make AetherShell your desktop"), "defaults keep every OS replacement off");
        assert!(!l.iter().any(|s| s == "Restore Windows desktop"));
        cfg.desktop.taskbar_mode = aether_types::TaskbarMode::AutoHide;
        let e = build_menu_entries_for(&cfg);
        assert!(labels(&e).iter().any(|s| s == "Restore Windows desktop"));
        assert!(!labels(&e).iter().any(|s| s == "Make AetherShell your desktop"));
        // Exit stays last; extra ids resolve and never collide with tray commands.
        assert!(matches!(e.last(), Some(MenuEntry::Action { danger: true, .. })));
        for entry in &e {
            if let MenuEntry::Action { id, .. } = entry {
                let id = id.0 as usize;
                assert!(command(id).is_some() ^ extra_command(id).is_some(), "{id}");
            }
        }
        assert_eq!(extra_command(EXTRA_BASE + 1), Some(TrayExtra::MakeDesktop));
        assert_eq!(extra_command(EXTRA_BASE + 2), Some(TrayExtra::RestoreTaskbar));
        assert_eq!(extra_command(EXTRA_BASE + 3), Some(TrayExtra::KeepPending));
        assert_eq!(extra_command(EXTRA_BASE + 4), None);
        assert!(!labels(&e).iter().any(|s| s.starts_with("Keep")), "no Keep row without a pending change");
        assert_eq!(keep_label(crate::confirm::Kind::Preset(aether_types::PresetId::FullShell)), "Keep Full Shell");
        assert_eq!(keep_label(crate::confirm::Kind::Taskbar), "Keep changes");
    }

    #[test]
    fn wide_copy_truncates_safely() {
        let mut b = [1u16; 4];
        copy_wide(&mut b, "ab😀");
        assert_eq!(b, [b'a' as u16, b'b' as u16, 0, 0]);
    }

    #[test]
    fn icon_buffer_size() {
        assert_eq!(icon_pixels().len(), 32 * 32 * 4);
    }
}
