//! Window styler and tiling for AetherShell v6.0 (`[wm]`).
//!
//! Design rules:
//! - **Zero injection.** Only `DwmSetWindowAttribute` / `SetWindowPos` / `SetWindowLongPtrW` from
//!   our own process on other processes' top-level windows. No hooks inside other processes
//!   (`WINEVENT_OUTOFCONTEXT`), no input injection, and no `OpenProcess` beyond
//!   `PROCESS_QUERY_LIMITED_INFORMATION`. Elevated windows are skipped.
//! - Everything runs on the wm's own thread with WinEvent hooks (SHOW, DESTROY, FOREGROUND). It
//!   pauses completely (hooks removed) while a game owns the foreground; the UI thread only posts
//!   requests, so the 4.0 ms UI budget is untouched.
//! - Every touched window is remembered, in memory and on disk, and restored by
//!   [`WmHandle::stop_and_restore`]; [`restore_recorded`] does it after a crash. A value the window
//!   got from someone else in the meantime stays.
//! - [`eligible`] never accepts our own windows, games, cloaked, elevated, tool or child windows.
//! - Default-off: nothing here runs unless the shell starts it for `wm.enabled` or
//!   `wm.tiling_chords`. Zero `VK_TAB` handling: chords are routed by the shell.

use std::sync::atomic::AtomicU8;
use std::sync::Arc;

use aether_types::{TileCmd, WmConfig};

mod facts;
mod journal;
mod styler;
pub mod tiling;

/// Styler colours (`COLORREF`, `0x00BBGGRR`), taken from the active palette tokens.
///
/// `border` is the unfocused border; [`COLOR_NONE`] hides it instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct WmColors {
    pub accent: u32,
    pub border: u32,
    pub caption: u32,
    pub text: u32,
}

/// `DWMWA_COLOR_DEFAULT`: the system colour (what restore writes back).
pub const COLOR_DEFAULT: u32 = 0xFFFF_FFFF;
/// `DWMWA_COLOR_NONE`: no border at all (valid for [`WmColors::border`]).
pub const COLOR_NONE: u32 = 0xFFFF_FFFE;

/// A one-shot action on a window (Window Picker / Win+W).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WinAction {
    ToggleTopmost,
    Center,
    /// Experimental; never offered for games. `255` = opaque (restores the window).
    Opacity(u8),
    /// Experimental; never offered for games. A second toggle restores the frame.
    ToggleBorderless,
}

/// Running window styler. [`WmHandle::stop_and_restore`] stops it explicitly; dropping the handle
/// does the same, so no window is ever left styled by a dead thread.
#[derive(Debug)]
pub struct WmHandle {
    inner: Option<styler::Handle>,
}

/// Starts the wm thread. `game` is the worker's `GameFocus::as_u8` atomic (non-zero pauses
/// everything: hooks are removed until it returns to zero).
pub fn start(cfg: &WmConfig, colors: WmColors, game: Arc<AtomicU8>) -> WmHandle {
    WmHandle { inner: styler::Handle::spawn(cfg.clone(), colors, game) }
}

impl WmHandle {
    /// Applies a new config/palette; windows or attributes no longer covered are restored.
    pub fn update(&self, cfg: &WmConfig, colors: WmColors) {
        if let Some(h) = &self.inner {
            h.send(styler::Req::Update(cfg.clone(), colors));
        }
    }

    /// Tiles the foreground window (runs on the wm thread, never the UI thread).
    pub fn tile(&self, c: TileCmd) {
        if let Some(h) = &self.inner {
            h.send(styler::Req::Tile(c));
        }
    }

    /// Runs `a` on `hwnd` (raw `HWND` value, `0` = the foreground window) if it is eligible.
    pub fn window_action(&self, hwnd: isize, a: WinAction) {
        if let Some(h) = &self.inner {
            h.send(styler::Req::Action(hwnd, a));
        }
    }

    /// Stops the thread and restores every window it touched.
    pub fn stop_and_restore(mut self) {
        if let Some(h) = self.inner.take() {
            h.stop();
        }
    }

    /// Whether the wm thread is running.
    pub fn is_running(&self) -> bool {
        self.inner.is_some()
    }
}

impl Drop for WmHandle {
    fn drop(&mut self) {
        if let Some(h) = self.inner.take() {
            h.stop();
        }
    }
}

/// Gives back the windows a styler that never got to stop left changed (`--restore-windows`, the
/// guard, the next start). Only windows on record are touched. Returns how many.
pub fn restore_recorded() -> usize {
    journal::default_path().map_or(0, |p| journal::replay(&p))
}

/// Screen rectangle in physical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct WinRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WinRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }

    pub const fn width(&self) -> i32 {
        self.right - self.left
    }

    pub const fn height(&self) -> i32 {
        self.bottom - self.top
    }

    /// Whether `self` covers all of `o`.
    pub const fn covers(&self, o: &WinRect) -> bool {
        self.left <= o.left && self.top <= o.top && self.right >= o.right && self.bottom >= o.bottom
    }
}

/// Facts about a top-level window, gathered on the wm thread, that decide [`eligible`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WinFacts {
    /// `GWL_STYLE` (includes `WS_VISIBLE`).
    pub style: u32,
    /// `GWL_EXSTYLE`.
    pub ex_style: u32,
    /// Window class name.
    pub class: String,
    /// Lower-case exe file name (empty when the process could not be queried).
    pub exe: String,
    /// `DWMWA_CLOAKED` is non-zero.
    pub cloaked: bool,
    /// The owning process runs elevated (or could not be queried).
    pub elevated: bool,
    pub rect: WinRect,
    /// Work area of the monitor the window is on.
    pub monitor_rect: WinRect,
    /// The window belongs to AetherShell itself.
    pub own_pid: bool,
    /// The owning process is a detected game (a game owns the foreground and this is it).
    pub is_game: bool,
}

const WS_CHILD: u32 = 0x4000_0000;
const WS_POPUP: u32 = 0x8000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_THICKFRAME: u32 = 0x0004_0000;
const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

/// Window classes the styler never touches: the taskbars, the desktop, CoreWindow hosts (Start,
/// Search, Action Center) and menus.
pub const DENY_CLASSES: &[&str] = &[
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Progman",
    "WorkerW",
    "Windows.UI.Core.CoreWindow",
    "#32768",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "XamlExplorerHostIslandWindow",
];

/// Shell host processes the styler never touches (lower-case exe names).
pub const DENY_EXES: &[&str] = &[
    "aether-shell.exe",
    "lockapp.exe",
    "searchhost.exe",
    "shellexperiencehost.exe",
    "startmenuexperiencehost.exe",
    "textinputhost.exe",
    "dwm.exe",
    "csrss.exe",
    "winlogon.exe",
];

/// Whether the window has a real title bar (`WS_CAPTION` = border + dialog frame).
pub const fn has_caption(style: u32) -> bool {
    style & WS_CAPTION == WS_CAPTION
}

/// Whether the styler/tiler may touch a window (Plan A §3 rules, pure).
pub fn eligible(f: &WinFacts) -> bool {
    let caption = has_caption(f.style);
    if f.style & WS_VISIBLE == 0 || f.cloaked {
        return false;
    }
    if !caption && f.style & WS_THICKFRAME == 0 {
        return false;
    }
    if f.style & WS_CHILD != 0 || f.ex_style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) != 0 {
        return false;
    }
    // Popups without a caption: borderless games, splash screens, menus, flyouts.
    if f.style & WS_POPUP != 0 && !caption {
        return false;
    }
    // Monitor-sized without a caption: fullscreen apps and games.
    let real_monitor = f.monitor_rect.width() > 0 && f.monitor_rect.height() > 0;
    if !caption && real_monitor && f.rect.covers(&f.monitor_rect) {
        return false;
    }
    if f.own_pid || f.elevated || f.is_game {
        return false;
    }
    if DENY_CLASSES.contains(&f.class.as_str()) {
        return false;
    }
    !DENY_EXES.contains(&f.exe.as_str())
}

/// Whether `exe` (lower-case file name) is in the user's `wm.exclude_exes`.
pub fn excluded(exe: &str, cfg: &WmConfig) -> bool {
    !exe.is_empty() && cfg.exclude_exes.iter().any(|e| e.eq_ignore_ascii_case(exe))
}

/// [`eligible`] plus the user's exclude list.
pub fn eligible_for(f: &WinFacts, cfg: &WmConfig) -> bool {
    eligible(f) && !excluded(&f.exe, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// A normal visible, captioned, resizable app window on a 1920x1080 monitor.
    fn app() -> WinFacts {
        WinFacts {
            style: WS_VISIBLE | WS_CAPTION | WS_THICKFRAME | 0x0002_0000 | 0x0001_0000 | 0x0008_0000,
            ex_style: 0x0000_0100,
            class: "Notepad".into(),
            exe: "notepad.exe".into(),
            rect: WinRect::new(100, 100, 900, 700),
            monitor_rect: WinRect::new(0, 0, 1920, 1032),
            ..Default::default()
        }
    }

    #[test]
    fn eligible_table() {
        let full = WinRect::new(0, 0, 1920, 1080);
        let cases: Vec<(&str, WinFacts, bool)> = vec![
            ("normal app", app(), true),
            ("caption only (fixed size dialog)", WinFacts { style: WS_VISIBLE | WS_CAPTION, ..app() }, true),
            ("thick frame only", WinFacts { style: WS_VISIBLE | WS_THICKFRAME, ..app() }, true),
            ("maximized with caption", WinFacts { rect: WinRect::new(-8, -8, 1928, 1040), ..app() }, true),
            ("popup with caption", WinFacts { style: app().style | WS_POPUP, ..app() }, true),
            ("WS_EX_APPWINDOW stays fine", WinFacts { ex_style: 0x0004_0000, ..app() }, true),
            ("hidden", WinFacts { style: app().style & !WS_VISIBLE, ..app() }, false),
            ("cloaked", WinFacts { cloaked: true, ..app() }, false),
            ("no caption, no frame", WinFacts { style: WS_VISIBLE, ..app() }, false),
            ("half caption (WS_BORDER only)", WinFacts { style: WS_VISIBLE | 0x0080_0000, ..app() }, false),
            ("child", WinFacts { style: app().style | WS_CHILD, ..app() }, false),
            ("tool window", WinFacts { ex_style: WS_EX_TOOLWINDOW, ..app() }, false),
            ("no-activate", WinFacts { ex_style: WS_EX_NOACTIVATE, ..app() }, false),
            ("borderless popup", WinFacts { style: WS_VISIBLE | WS_POPUP | WS_THICKFRAME, ..app() }, false),
            ("borderless fullscreen", WinFacts { style: WS_VISIBLE | WS_THICKFRAME, rect: full, ..app() }, false),
            ("fullscreen on work area", WinFacts { style: WS_VISIBLE | WS_THICKFRAME, rect: WinRect::new(0, 0, 1920, 1032), ..app() }, false),
            ("framed but nearly fullscreen", WinFacts { style: WS_VISIBLE | WS_THICKFRAME, rect: WinRect::new(1, 0, 1920, 1080), ..app() }, true),
            ("own process", WinFacts { own_pid: true, ..app() }, false),
            ("elevated", WinFacts { elevated: true, ..app() }, false),
            ("game", WinFacts { is_game: true, ..app() }, false),
            ("taskbar", WinFacts { class: "Shell_TrayWnd".into(), ..app() }, false),
            ("secondary taskbar", WinFacts { class: "Shell_SecondaryTrayWnd".into(), ..app() }, false),
            ("desktop", WinFacts { class: "Progman".into(), ..app() }, false),
            ("desktop worker", WinFacts { class: "WorkerW".into(), ..app() }, false),
            ("core window", WinFacts { class: "Windows.UI.Core.CoreWindow".into(), ..app() }, false),
            ("menu", WinFacts { class: "#32768".into(), ..app() }, false),
            ("dialogs are styled", WinFacts { class: "#32770".into(), ..app() }, true),
            ("shell host exe", WinFacts { exe: "searchhost.exe".into(), ..app() }, false),
            ("our own exe", WinFacts { exe: "aether-shell.exe".into(), ..app() }, false),
            ("unknown exe (query failed but not elevated)", WinFacts { exe: String::new(), ..app() }, true),
            ("default facts", WinFacts::default(), false),
        ];
        for (name, f, want) in cases {
            assert_eq!(eligible(&f), want, "{name}: {f:?}");
        }
    }

    #[test]
    fn exclude_list_is_case_insensitive() {
        let cfg = WmConfig { exclude_exes: vec!["Code.exe".into(), "steam.exe".into()], ..WmConfig::default() };
        assert!(excluded("code.exe", &cfg) && excluded("STEAM.EXE", &cfg));
        assert!(!excluded("notepad.exe", &cfg) && !excluded("", &cfg));
        assert!(eligible_for(&app(), &cfg));
        assert!(!eligible_for(&WinFacts { exe: "code.exe".into(), ..app() }, &cfg));
        assert!(!eligible_for(&WinFacts { own_pid: true, ..app() }, &WmConfig::default()));
        assert!(has_caption(WS_CAPTION) && !has_caption(0x0080_0000));
        assert!(WinRect::new(0, 0, 10, 10).covers(&WinRect::new(1, 1, 9, 9)));
        assert!(!WinRect::new(1, 0, 10, 10).covers(&WinRect::new(0, 0, 10, 10)));
    }

    #[test]
    fn handle_lifecycle_is_clean_and_inert_for_own_windows() {
        let game = Arc::new(AtomicU8::new(0));
        let cfg = WmConfig { enabled: true, focus_border: true, caption_tint: true, tiling_chords: true, ..WmConfig::default() };
        let h = start(&cfg, WmColors { accent: 0x00FF_8800, border: COLOR_NONE, caption: 0x0020_2020, text: 0x00FF_FFFF }, game.clone());
        assert!(h.is_running());
        h.update(&WmConfig::default(), WmColors::default());
        h.update(&cfg, WmColors::default());
        game.store(2, Ordering::Relaxed);
        h.tile(TileCmd::Left);
        h.window_action(0, WinAction::Center);
        let t0 = std::time::Instant::now();
        h.stop_and_restore();
        // Reset only after the join: queued tile/action requests must still see the game.
        game.store(0, Ordering::Relaxed);
        assert!(t0.elapsed() < std::time::Duration::from_secs(5), "stop joins promptly");
        // Dropping a handle also stops its thread.
        drop(start(&WmConfig::default(), WmColors::default(), Arc::new(AtomicU8::new(0))));
    }
}
