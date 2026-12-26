//! Dedicated Settings & Customization window.
//!
//! Owned by the UI thread. As in [`app`], state is only ever *try*-borrowed through [`with_win`], and
//! calls that can re-enter a window procedure are made while nothing is borrowed. Motion (first-paint
//! veil, sidebar pill, section fade-through, smooth scroll, toggle thumbs) runs on paced frames
//! (`WM_AETHER_FRAME`) only while something moves; the one-second timer only runs during a
//! Keep/Revert countdown.
//!
//! It draws its own title bar (`settings_ui::TitleBar`) over a borderless top edge: `WM_NCCALCSIZE`
//! drops only the caption, `WM_NCHITTEST` maps the strip and caption buttons to their native codes,
//! so resize, Snap, maximize and the Snap layouts flyout stay native. A press on empty space also
//! starts the native move, and the position is remembered in `state.toml` (see [`crate::window_move`]).

use std::cell::RefCell;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use aether_types::{ActionId, BarLayoutConfig, Config, PresetId, SettingValue, ThemePalette, TrayState};
use aether_ui::dirty::Dirty;
use aether_ui::motion::{preset, FlingTracker, Spring};
use aether_ui::pacer::{self, FrameToken, RateCap, WM_AETHER_FRAME};
use aether_ui::overlay::{enum_monitors, monitor_index_at, ContextMenuHost, MenuEntry, MenuOutcome, MenuState};
use aether_ui::present::{OpaqueSurface, RectPx, RetainedSurface};
use aether_ui::scene::{hit_test, Canvas, FontRole, Rect};
use aether_ui::widgets::{clamp_scroll, ListAction, ScrollArea};
use parking_lot::Mutex;
use windows::core::w;
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, ClientToScreen, EndPaint, ScreenToClient, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{self, with_app};
use crate::desktop_preset;
use crate::app::track_leave;
use crate::cmd_dirty::CmdDirty;
use crate::settings_ui::sections::{Health, TrayHealth};
use crate::settings_ui::{
    self, appearance, bar_composer, displays, quick, schema, scrolled, Act, Disclosure, Drag, Effects, Field, Fix, Frame,
    Caption, SettingsState, TextSlot, TitleBar,
};
use crate::window_move::{SavedPos, WindowState};

#[path = "corner_overlay.rs"]
mod corner_overlay;
#[path = "display_modes.rs"]
mod display_modes;
#[path = "power_settings.rs"]
mod power_settings;
#[path = "system_tools.rs"]
mod system_tools;
use crate::worker::{WM_APP_SETTINGS, WM_APP_SETTINGS_MENU};
use crate::appbar;

const SIZE: (i32, i32) = (880, 640);
const MIN_SIZE: (i32, i32) = (720, 480);
const TIMER_GUARD: usize = 1;
/// One-shot: a precision-touchpad gesture went quiet, so the finger is up and the list flings.
const TIMER_FLING: usize = 2;
/// Quiet time that ends a touchpad gesture.
const FLING_QUIET_MS: u32 = 60;
const WHEEL_STEP: f32 = 64.0;
const WM_MOUSELEAVE: u32 = 0x02A3;
/// [`WM_APP_SETTINGS`] `wParam`: the config was replaced on a worker.
const RELOADED: usize = 1;
/// Context menu entries.
const MENU_RESET: ActionId = ActionId(1);
const MENU_COPY: ActionId = ActionId(2);
const MENU_RESET_BAR: ActionId = ActionId(3);
const SHORTCUT_BASE: u32 = 20;
/// `menu_spec` of the Top bar "…" menu (not a setting row).
const BAR_MENU: usize = usize::MAX;
const DISPLAY_MENU: usize = usize::MAX - 1;
const PRIMARY_BAR: ActionId = ActionId(10);
const ALL_BARS: ActionId = ActionId(11);
const AUTO_DOCK: ActionId = ActionId(12);
const SHARED_CORNERS: ActionId = ActionId(13);
const WINDOWS_DISPLAY: ActionId = ActionId(14);

static SETTINGS_HWND: AtomicIsize = AtomicIsize::new(0);
/// Results of worker jobs, collected on [`WM_APP_SETTINGS`].
static TOML: Mutex<Option<String>> = Mutex::new(None);
static LEGACY: Mutex<Option<bool>> = Mutex::new(None);
static NOTICE: Mutex<Option<(String, bool)>> = Mutex::new(None);
static TRAY: Mutex<Option<TrayHealth>> = Mutex::new(None);
static TRAY_PROBING: AtomicBool = AtomicBool::new(false);
/// Pre-migration bar layout for the notice: `Some(None)` = nothing to offer.
static BAR_NOTICE: Mutex<Option<Option<BarLayoutConfig>>> = Mutex::new(None);

/// Software Direct2D target of the window. Retained by default: the frame lives in a DIB, only the
/// part of the display list that changed is rendered, and `WM_PAINT` blits `rcPaint` from it
/// (`BeginPaint` -> render -> `BitBlt` -> `EndPaint`). `AETHER_OPAQUE_SETTINGS=1` (or
/// `AETHER_OPAQUE_BAR=1`) falls back to the full-frame HWND target.
enum Surface {
    Retained { surface: RetainedSurface, diff: CmdDirty },
    Opaque(OpaqueSurface),
}

impl Default for Surface {
    fn default() -> Self {
        if opaque_fallback(|k| std::env::var(k).ok()) {
            Surface::Opaque(OpaqueSurface::default())
        } else {
            Surface::Retained { surface: RetainedSurface::default(), diff: CmdDirty::default() }
        }
    }
}

impl Surface {
    /// Size, DPI or device change: the next frame is complete.
    fn reset(&mut self) {
        match self {
            Surface::Retained { surface, diff } => {
                surface.reset();
                diff.invalidate();
            }
            Surface::Opaque(s) => s.reset(),
        }
    }
}

fn opaque_fallback(var: impl Fn(&str) -> Option<String>) -> bool {
    ["AETHER_OPAQUE_SETTINGS", "AETHER_OPAQUE_BAR"].iter().any(|k| var(k).is_some_and(|v| v.trim() == "1"))
}

/// What [`RetainedSurface::render`] redraws for a display-list diff.
fn render_region(d: Dirty) -> Option<RectPx> {
    d.as_present()
}

#[derive(Default)]
struct Win {
    modes: display_modes::Picker,
    prefs_result: Option<std::sync::mpsc::Receiver<settings_ui::win_catalog::WinPrefs>>,
    system_targets: Vec<String>,
    power_plan: Option<aether_types::Guid128>,
    power_timer: Option<(aether_types::Guid128, aether_system::power::IdleTimer)>,
    startup_result: Option<std::sync::mpsc::Receiver<Vec<aether_system::startup::StartupEntry>>>,
    surface: Surface,
    /// Precision-touchpad deltas of the running gesture, for the fling when it goes quiet.
    fling: FlingTracker,
    last_wheel: Option<Instant>,
    st: SettingsState,
    hits: Vec<(Rect, Act)>,
    sliders: Vec<(usize, Rect)>,
    texts: Vec<TextSlot>,
    area: Option<ScrollArea>,
    popup: Option<(f32, f32)>,
    mouse: Option<(f32, f32)>,
    hover: Option<Act>,
    pressed: Option<Act>,
    /// Scrollbar drag: pointer offset from the thumb's top edge.
    thumb: Option<f32>,
    tracking: bool,
    menu: ContextMenuHost,
    /// Setting the context menu was opened for.
    menu_spec: usize,
    legacy_checked: bool,
    /// Content fade-in after the window opens: `0` = background only, `1` = fully drawn.
    veil: Option<Spring>,
    /// Paced frames while anything moves; `None` at rest (0 Hz).
    frames: Option<FrameToken>,
    /// Title bar of the last frame, for non-client hit testing.
    title: TitleBar,
    nc_tracking: bool,
}

/// Opacity of the background veil drawn over the content while it fades in.
fn veil_alpha(progress: f32) -> u8 {
    ((1.0 - progress.clamp(0.0, 1.0)) * 255.0).round() as u8
}

/// Settings changes that need the hot-corner / Dock-edge poll re-armed: the auto-hide Dock's edge
/// reveal runs on the same timer, so Dock edits count even with hot corners off.
fn needs_hot_corner_sync(e: &Effects) -> bool {
    e.dock || e.hot_corners
}

thread_local! {
    // Not dropped at thread exit: releasing Direct2D objects that late is unsafe once the process
    // is detaching its libraries. `WM_NCDESTROY` frees it in the normal case.
    static WIN: RefCell<Option<ManuallyDrop<Win>>> = const { RefCell::new(None) };
}

fn with_win<R>(f: impl FnOnce(&mut Win) -> R) -> Option<R> {
    WIN.with(|w| w.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(|w| f(w))))
}

// ---- Public entry points -------------------------------------------------------------------

/// Opens the window, or brings it forward without changing its section.
pub fn open() {
    if is_open() {
        activate(hwnd());
    } else {
        open_section(schema::SECTIONS[0].id);
    }
}

/// Win+I (`ShellChord::Settings`, `apps.settings_win_i`): opens Snow Settings at System.
/// Only handle pages that Snow can present directly. Keep explicit Windows links
/// and advanced system pages available without changing URI registration.
pub(crate) fn system_page(uri: &str) -> Option<&'static str> {
    Some(match uri {
        "ms-settings:" => "",
        "ms-settings:network" | "ms-settings:network-status" => "network",
        "ms-settings:mousetouchpad" | "ms-settings:devices" | "ms-settings:typing" => "devices",
        "ms-settings:personalization" | "ms-settings:colors" | "ms-settings:personalization-background" => "personalization",
        "ms-settings:easeofaccess-visualeffects" => "accessibility",
        "ms-settings:display" | "ms-settings:display-advanced" => "win.display",
        "ms-settings:sound" | "ms-settings:sound-devices" => "win.sound",
        "ms-settings:network-wifi" => "win.network",
        "ms-settings:bluetooth" => "win.bluetooth",
        "ms-settings:powersleep" => "win.power",
        "ms-settings:about" => "win.about",
        "ms-settings:storagesense" => "win.storage",
        "ms-settings:focus" => "win.focus",
        "ms-settings:startupapps" => "win.startup",
        _ => return None,
    })
}

pub(crate) fn open_page(uri: &str) -> bool {
    let Some(id) = system_page(uri) else { return false };
    if !id.is_empty() && !id.starts_with("win.") { return open_windows_setting(id); }
    if matches!(id, "win.sound" | "win.network" | "win.bluetooth") {
        press(id);
    } else {
        open_system();
        if !id.is_empty() && is_open() { press(id); }
    }
    true
}

pub fn open_system() {
    open_section("system");
}

/// Opens System ▸ Windows settings at the category of a `win_catalog::ITEMS` id (e.g.
/// `devices.mouse_speed`) or a `win_catalog::CATEGORIES` id (e.g. `devices`). `false` when unknown.
pub fn open_windows_setting(id: &str) -> bool {
    use settings_ui::win_catalog::{category_index, index_of, navigate, ITEMS};
    let Some(c) = category_index(id).or_else(|| index_of(id).and_then(|i| category_index(ITEMS[i].category))) else {
        return false;
    };
    open_system();
    with_win(|w| navigate(&mut w.st, Some(c)));
    if is_open() {
        app::invalidate(hwnd());
    }
    true
}

/// Typed Settings sections for v5.1 entry points (Full Shell health row, Win+X menu, bar menus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsSection {
    QuickSetup,
    Desktop,
    TopBar,
}

impl SettingsSection {
    /// The `schema::SECTIONS` id.
    pub const fn id(self) -> &'static str {
        match self {
            Self::QuickSetup => "quick",
            Self::Desktop => "desktop",
            Self::TopBar => "bar",
        }
    }
}

impl AsRef<str> for SettingsSection {
    fn as_ref(&self) -> &str {
        self.id()
    }
}

/// Opens the window at a section: a `schema::SECTIONS` id or a [`SettingsSection`] (unknown ids
/// fall back to the first).
pub fn open_section(section: impl AsRef<str>) {
    let index = schema::section_index(section.as_ref()).unwrap_or(0);
    if is_open() {
        blur();
        with_win(|w| w.st.go(index));
        section_shown(hwnd());
        return activate(hwnd());
    }
    let mut win = Win::default();
    win.st.go(index);
    // Opening is not a section switch: the veil fades the whole window in instead.
    win.st.motion.fade = Default::default();
    if app::tokens().winter_scene && app::animations() { win.st.motion.snow = 1.; }
    win.st.focus = Some(Field::Search);
    if app::animations() {
        let mut veil = preset::WINDOW.spring(0.0);
        veil.set(1.0);
        win.veil = Some(veil);
    }
    WIN.with(|w| {
        if let Ok(mut slot) = w.try_borrow_mut() {
            *slot = Some(ManuallyDrop::new(win));
        }
    });
    match create() {
        Ok(h) => {
            SETTINGS_HWND.store(h.0 as isize, Ordering::Release);
            place(h);
            section_shown(h);
            activate(h);
            if with_win(|w| w.veil.is_some()) == Some(true) {
                start_frames(h);
            }
        }
        Err(e) => {
            release();
            app::notify("Snow", &format!("Could not open Settings: {e}"));
        }
    }
}

pub fn displays_changed() {
    if is_open() {
        let screens = appbar::enumerate_info();
        corner_overlay::displays_changed(&screens);
        with_win(|w| {
            if w.st.screens != screens {
                w.st.screens = screens;
                if displays::active(&w.st) {
                    // A queued release must not edit a new display at the old index.
                    w.pressed = None;
                    w.st.popup = None;
                    w.st.kbd_focus = None;
                    w.st.motion.display = Default::default();
                    w.st.motion.toggles.clear();
                }
            }
        });
        app::invalidate(hwnd());
    }
}

pub fn is_open() -> bool {
    SETTINGS_HWND.load(Ordering::Acquire) != 0
}

/// The full-monitor hot corner editor is open: the hot corner runtime should stay quiet so
/// pointing at a corner edits it instead of running it. Readable from any thread.
pub fn editing_corners() -> bool {
    corner_overlay::editing()
}

/// Shows configuration that was changed elsewhere.
pub fn refresh_config() {
    if !is_open() {
        return;
    }
    let modules = app::config().bar_layout.modules.len();
    with_win(|w| w.st.module = w.st.module.filter(|i| *i < modules));
    corner_overlay::refresh();
    load_toml();
    sync_caption(hwnd());
    app::invalidate(hwnd());
}

pub fn hwnd() -> HWND {
    HWND(SETTINGS_HWND.load(Ordering::Acquire) as *mut _)
}

// ---- Window --------------------------------------------------------------------------------

const STYLE: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;

fn create() -> windows::core::Result<HWND> {
    // SAFETY: class data outlives the call (static strings); the class is registered once.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("AetherShellSettings"),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(windows::core::Error::from_win32());
        }
        let h = CreateWindowExW(
            WS_EX_APPWINDOW,
            w!("AetherShellSettings"),
            w!("Snow Settings"),
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            SIZE.0,
            SIZE.1,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let dark = windows::core::BOOL(1);
        let _ = DwmSetWindowAttribute(
            h,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            std::mem::size_of_val(&dark) as u32,
        );
        if let Some(icon) = window_icon() {
            for size in [ICON_SMALL, ICON_BIG] {
                SendMessageW(h, WM_SETICON, Some(WPARAM(size as usize)), Some(LPARAM(icon.0 as isize)));
            }
        }
        sync_caption(h);
        Ok(h)
    }
}

/// The tray monogram, created once and kept for the life of the process.
fn window_icon() -> Option<HICON> {
    static ICON: OnceLock<Option<isize>> = OnceLock::new();
    let handle = ICON.get_or_init(|| {
        let (xor, and) = (crate::tray::icon_pixels(), [0u8; 32 * 32 / 8]);
        // SAFETY: buffers match 32x32 at 32 bpp / 1 bpp.
        unsafe { CreateIcon(None, 32, 32, 1, 32, and.as_ptr(), xor.as_ptr()) }.ok().map(|i| i.0 as isize)
    });
    handle.map(|h| HICON(h as *mut _))
}

/// Makes the title bar continue the rail; caption buttons follow a light or dark theme.
fn sync_caption(h: HWND) {
    if h.is_invalid() {
        return;
    }
    let cfg = app::config();
    let pal = cfg.theme_palette();
    aether_ui::dwm::set_dark(h, !cfg.theme.is_light());
    aether_ui::dwm::set_caption(h, aether_ui::dwm::colorref_over(pal.bar_bg, pal.panel_bg).0);
    aether_ui::dwm::set_text(h, aether_ui::dwm::colorref_over(pal.text, pal.panel_bg).0);
}

/// Restores the remembered position (when its monitor is still there), else centers the window
/// on the monitor under the cursor; sized for the target monitor's DPI.
fn place(h: HWND) {
    let monitors = appbar::enumerate();
    let saved = WindowState::load().settings;
    let home = saved.as_ref().and_then(|p| monitors.iter().find(|m| m.name == p.monitor)).cloned();
    let Some(mon) = home.or_else(appbar::under_cursor) else { return };
    let (cw, ch) = (appbar::scale_px(SIZE.0 as f32, mon.dpi), appbar::scale_px(SIZE.1 as f32, mon.dpi));
    let mut r = RECT { left: 0, top: 0, right: cw, bottom: ch };
    // SAFETY: own window and a local rect.
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut r, STYLE, false, WS_EX_APPWINDOW, mon.dpi);
        // No caption or top frame: the client area starts at the window's top edge.
        r.top = 0;
        let work = mon.work;
        let (ww, wh) = ((r.right - r.left).min(work.right - work.left), (r.bottom - r.top).min(work.bottom - work.top));
        let (x, y) = match saved.and_then(|p| p.restore((ww, wh), &monitors)) {
            Some(r) => (r.left, r.top),
            None => (work.left + (work.right - work.left - ww) / 2, work.top + (work.bottom - work.top - wh) / 2),
        };
        // Moving first settles the DPI (and its WM_DPICHANGED resize) before the final size is set.
        let _ = SetWindowPos(h, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        let _ = SetWindowPos(h, None, x, y, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Remembers where the user left the window (after a native move or resize).
fn save_position(h: HWND) {
    let mut r = RECT::default();
    // SAFETY: own window and a local rect.
    if h.is_invalid() || unsafe { IsIconic(h).as_bool() || GetWindowRect(h, &mut r).is_err() } {
        return;
    }
    let Some(pos) = SavedPos::capture(r, &appbar::enumerate()) else { return };
    let mut state = WindowState::load();
    if state.settings.as_ref() != Some(&pos) {
        state.settings = Some(pos);
        let _ = state.save();
    }
}

/// Hands an empty-space press to the system move loop (keeps Snap and the native feel).
fn begin_native_move(h: HWND) {
    // SAFETY: own window, nothing borrowed; the modal loop re-enters `wndproc`.
    unsafe {
        let _ = ReleaseCapture();
        SendMessageW(h, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(LPARAM(0)));
    }
}

/// Subscribes to paced frames (`WM_AETHER_FRAME`) until everything settles.
fn start_frames(h: HWND) {
    if h.is_invalid() {
        return;
    }
    with_win(|w| {
        if w.frames.is_none() {
            // Settings redraws a display list per frame: capped like every full-redraw client.
            w.frames = Some(pacer::subscribe(h, RateCap::FULL_REDRAW));
        }
    });
}

/// One paced frame: veil, sidebar pill, fade-through, smooth scroll and toggle thumbs. The
/// subscription is dropped as soon as nothing moves.
fn on_frame(h: HWND, dt: f32) {
    let dt = if dt.is_finite() { dt.clamp(0.0, aether_ui::motion::MAX_DT) } else { aether_ui::motion::MAX_DT };
    with_win(|w| {
        let veil = w.veil.as_mut().is_some_and(|v| v.step(dt));
        if !veil {
            w.veil = None;
        }
        let scrolling = w.st.motion.scroll.is_moving();
        let moving = w.st.motion.step(dt) | veil;
        if scrolling {
            w.st.scroll = w.st.motion.scroll.offset();
        }
        if !moving {
            w.frames = None;
        }
    });
    app::invalidate(h);
}

fn activate(h: HWND) {
    // SAFETY: own window, nothing borrowed.
    unsafe {
        let _ = ShowWindow(h, if IsIconic(h).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(h);
    }
    app::invalidate(h);
}

fn release() {
    let win = WIN.with(|w| w.try_borrow_mut().ok().and_then(|mut g| g.take()));
    drop(win.map(ManuallyDrop::into_inner));
}

/// Destroys the Settings window (if still open) and drops its Direct2D surface before `OleUninitialize`.
pub fn teardown() {
    let h = hwnd();
    if !h.is_invalid() {
        // SAFETY: own top-level Settings window on the UI thread.
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
    SETTINGS_HWND.store(0, Ordering::Release);
    release();
}

fn scale(h: HWND) -> f32 {
    // SAFETY: own window.
    unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96.0
}

fn client_dip(h: HWND) -> (f32, f32) {
    let mut r = RECT::default();
    // SAFETY: own window and a local rect.
    unsafe {
        let _ = GetClientRect(h, &mut r);
    }
    let s = scale(h);
    ((r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s)
}

fn client_px(h: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    // SAFETY: own window and a local rect.
    unsafe {
        let _ = GetClientRect(h, &mut r);
    }
    (r.right - r.left, r.bottom - r.top)
}

/// `WM_PAINT`. Retained: `BeginPaint` -> build -> render only what the display list changed ->
/// blit `rcPaint` from the retained frame -> `EndPaint` (always paired, so no paint spin). Opaque
/// fallback: validate, then a full frame on the HWND target.
fn paint(h: HWND) {
    let retained = with_win(|w| matches!(w.surface, Surface::Retained { .. })).unwrap_or(false);
    let mut ps = PAINTSTRUCT::default();
    if retained {
        // SAFETY: own window inside its WM_PAINT; paired with EndPaint below on every path.
        unsafe {
            BeginPaint(h, &mut ps);
        }
    } else {
        app::ack_paint(h);
    }
    let cfg = app::config();
    let tokens = app::tokens();
    let size = client_dip(h);
    let px = client_px(h);
    let s = scale(h);
    let dpi = (s * 96.0).round() as u32;
    let pending = crate::confirm::view();
    let stats = crate::frame::stats();
    let pacing = format!(
        "Frame pacing: {:.0} fps at {:.0} Hz \u{B7} {} missed vblanks \u{B7} {} skipped",
        stats.fps, stats.hz, stats.missed_vblanks, stats.skipped
    );
    let animate = app::animations();
    let mut glide = false;
    let mut retry = false;
    let painted = with_win(|w| {
        w.st.preset_pending = pending;
        w.st.pacing = Some(pacing);
        w.st.motion.set_animate(animate);
        let drawn = with_app(|a| {
            let gfx = a.gfx.ui();
            let measure = |t: &str, role: FontRole| gfx.measure(&tokens, t, role);
            let draw = |w: &Win| {
                settings_ui::build(&w.st, &cfg, (*tokens).clone(), size, w.mouse, &measure, Instant::now())
            };
            let mut frame: Frame = draw(w);
            // Content shrank (or the window grew) under the scroll offset: lay out once more.
            let scroll = clamp_scroll(w.st.scroll, frame.area.content_h, frame.area.viewport.h);
            if scroll != w.st.scroll {
                w.st.set_scroll(scroll);
                frame = draw(w);
            }
            if let Some(slot) = frame.texts.iter().find(|t| w.st.focus == Some(t.field)) {
                w.st.edit_scroll = slot.scroll;
            }
            w.st.motion.scroll.set_max(frame.area.max_scroll());
            if let Some(display) = frame.display_pill {
                w.st.motion.display = display;
            }
            if let Some(target) = frame.rail_target {
                w.st.motion.rail.to(target);
            }
            glide = w.st.motion.is_moving();
            let Frame { canvas, sliders, texts, area, popup, title, .. } = frame;
            w.title = title;
            aether_ui::uia::publish(h, || {
                aether_ui::uia::canvas_tree("Snow Settings", &canvas, ((0, 0), s), |a| settings_ui::describe(&w.st, &cfg, *a))
            });
            let Canvas { mut cmds, hits, pal, .. } = canvas;
            if let Some(spring) = &w.veil {
                let veil = veil_alpha(spring.value());
                if veil > 0 {
                    let color = ThemePalette::with_alpha(pal.panel_bg, veil);
                    let rect = Rect::new(0.0, 0.0, size.0, size.1);
                    cmds.push(aether_ui::scene::Cmd::FillRect { rect, radius: 0.0, color });
                }
            }
            match &mut w.surface {
                Surface::Opaque(surface) => surface.paint(gfx, h, dpi, &tokens, pal.panel_bg, &cmds),
                Surface::Retained { surface, diff } => {
                    let region = render_region(diff.diff(&cmds, size, s));
                    if surface.render(gfx, px, dpi, &tokens, pal.panel_bg, &cmds, region).is_err() {
                        // The baseline the diff assumed was not drawn.
                        diff.invalidate();
                        retry = surface.should_retry();
                    }
                }
            }
            (w.hits, w.sliders, w.texts, w.area, w.popup) = (hits, sliders, texts, Some(area), popup);
        })
        .is_some();
        if let Surface::Retained { surface, .. } = &w.surface {
            if retained && !ps.hdc.is_invalid() {
                // Busy or failed renders still show the last complete frame.
                surface.blit(ps.hdc, ps.rcPaint);
            }
        }
        drawn
    });
    if retained {
        // SAFETY: pairs the BeginPaint above.
        unsafe {
            let _ = EndPaint(h, &ps);
        }
    }
    if painted == Some(false) || retry {
        // The app state was busy (re-entrant paint) or the target failed; try again once free.
        app::invalidate(h);
    }
    if glide {
        start_frames(h);
    }
}

// ---- Config edits --------------------------------------------------------------------------

/// Applies an edit to the live config, arms the Keep/Revert guard when it is dramatic, and persists
/// everything that does not await confirmation. Returns whether anything changed.
fn commit(f: impl FnOnce(&mut Config) -> bool) -> bool {
    let old = app::config();
    let mut new = (*old).clone();
    if !f(&mut new) {
        return false;
    }
    let held = with_win(|w| {
        if appearance::guarded_differs(&old, &new) {
            w.st.guard.arm_or_refresh(&old, Instant::now());
        }
        w.st.guard.settle(&new);
        w.st.status = None;
        w.st.guard.is_active().then(|| w.st.guard.persistable(&new))
    })
    .flatten();
    let effects = Effects::between(&old, &new);
    match held {
        Some(safe) => {
            let s = app::shared();
            *s.config.lock() = Arc::new(new);
            s.config_store.lock().update(|c| *c = safe);
        }
        None => app::edit_config(|c| *c = new),
    }
    sync_guard_timer();
    apply(effects);
    true
}

fn apply(e: Effects) {
    if e.reposition {
        app::reposition_bar();
    }
    if e.hotkeys {
        app::register_hotkeys();
    }
    if e.win_key {
        app::sync_win_key();
    }
    if e.clock {
        app::arm_clock();
    }
    // repaint_all below also reconciles Dock hosts and reservations.
    if needs_hot_corner_sync(&e) {
        app::sync_hot_corners();
    }
    if e.taskbar {
        app::sync_taskbar_with_confirm(true);
        sync_guard_timer();
    }
    if e.icons {
        if let Err(err) = desktop_preset::sync_desktop_icons() {
            with_win(|w| w.st.status = Some((err, false)));
        }
    }
    if e.wm {
        app::sync_wm();
    }
    if e.shell_guard {
        app::sync_shell_guard();
    }
    app::repaint_all();
    sync_caption(hwnd());
    app::invalidate(hwnd());
    load_toml();
    refresh_section_data();
}

fn sync_guard_timer() {
    let h = hwnd();
    if h.is_invalid() {
        return;
    }
    let preset = crate::confirm::view().is_some();
    if with_win(|w| w.st.guard.is_active()).unwrap_or(false) || preset {
        // SAFETY: own window; re-arming replaces the pending timer.
        unsafe {
            SetTimer(Some(h), TIMER_GUARD, 1000, None);
        }
    } else {
        app::stop_timer(h, TIMER_GUARD);
    }
}

fn keep_changes() {
    if with_win(|w| w.st.guard.keep()) == Some(true) {
        // The live values were held back from disk until now.
        app::edit_config(|_| ());
        sync_guard_timer();
        apply(Effects::default());
    }
}

/// Reverts a pending dramatic change; with `expired_only`, not before its time is up.
fn revert_changes(expired_only: bool) {
    let old = app::config();
    let mut new = (*old).clone();
    let reverted = with_win(|w| match expired_only {
        true => w.st.guard.auto_revert_if_expired(Instant::now(), &mut new),
        false => w.st.guard.revert_now(&mut new),
    });
    if reverted == Some(true) {
        let effects = Effects::between(&old, &new);
        app::edit_config(|c| *c = new);
        sync_guard_timer();
        apply(effects);
    } else {
        app::invalidate(hwnd());
    }
}

/// Commits the focused field and leaves it. Invalid input is reported and discarded.
fn blur() {
    let mut error = None;
    commit(|c| match with_win(|w| w.st.commit_field(c)) {
        Some(Ok(changed)) => changed,
        Some(Err(e)) => {
            error = Some(e);
            false
        }
        None => false,
    });
    with_win(|w| {
        w.st.focus = None;
        if let Some(e) = error {
            w.st.status = Some((e.into(), false));
        }
    });
    app::invalidate(hwnd());
}

/// Reads the config file for the preview, if it is on screen, after flushing pending edits. The first
/// call also looks for a legacy config.
fn load_toml() {
    if !is_open() {
        return;
    }
    let advanced = schema::section_index("advanced");
    let wanted = with_win(|w| {
        let st = &w.st;
        let shown = Some(st.section) == advanced && !st.searching();
        let toml = shown && st.is_open(Disclosure::Toml);
        (toml, !std::mem::replace(&mut w.legacy_checked, true))
    });
    let Some((toml, legacy)) = wanted.filter(|w| w.0 || w.1) else { return };
    let target = SETTINGS_HWND.load(Ordering::Acquire);
    let shared = app::shared().clone();
    let _ = std::thread::Builder::new().name("aether-settings-toml".into()).spawn(move || {
        if legacy {
            *LEGACY.lock() = Some(aether_config::legacy_path().exists());
        }
        if toml {
            // A conflict or write error is reported by the regular flush.
            let _ = shared.config_store.lock().flush(false);
            *TOML.lock() = Some(std::fs::read_to_string(aether_config::v3_path()).unwrap_or_default());
        }
        post(target, 0);
    });
}

fn post(target: isize, wp: usize) {
    // SAFETY: posting to our own window; a stale handle only fails.
    unsafe {
        let _ = PostMessageW(Some(HWND(target as *mut _)), WM_APP_SETTINGS, WPARAM(wp), LPARAM(0));
    }
}

fn reimport_legacy() {
    if with_win(|w| !std::mem::replace(&mut w.st.confirm_reimport, true)) == Some(true) {
        return app::invalidate(hwnd());
    }
    with_win(|w| {
        w.st.confirm_reimport = false;
        // The whole config is about to be replaced.
        w.st.guard.keep();
    });
    sync_guard_timer();
    let target = SETTINGS_HWND.load(Ordering::Acquire);
    app::shared().run_shell(move || {
        let s = app::shared();
        let imported = {
            let mut store = s.config_store.lock();
            store.reimport_legacy().map(|found| found.then(|| store.config().clone()))
        };
        let result = match imported {
            Ok(Some(cfg)) => {
                *s.config.lock() = Arc::new(cfg);
                Ok("Imported legacy config".to_string())
            }
            Ok(None) => Err("No legacy config.toml found".to_string()),
            Err(e) => Err(e),
        };
        *NOTICE.lock() = Some(match &result {
            Ok(t) => (t.clone(), true),
            Err(t) => (t.clone(), false),
        });
        post(target, if result.is_ok() { RELOADED } else { 0 });
        result
    });
}

fn open_startup() {
    go(schema::section_index("system").unwrap_or(0));
    let (tx, rx) = std::sync::mpsc::channel();
    with_win(|w| {
        w.st.startup = Some(Vec::new());
        w.st.startup_loading = true;
        w.startup_result = Some(rx);
    });
    let target = SETTINGS_HWND.load(Ordering::Acquire);
    app::shared().run_shell(move || {
        let mut rows = aether_system::startup::list();
        rows.sort_by_cached_key(|e| e.name.to_lowercase());
        if tx.send(rows).is_ok() { post(target, 0); }
        Ok(String::new())
    });
}

fn job_done(wp: WPARAM) {
    with_win(|w| {
        if let Some(prefs) = w.prefs_result.as_ref().and_then(|rx| rx.try_recv().ok()) {
            w.prefs_result = None;
            w.st.win_prefs = prefs;
        }
        if let Some(rows) = w.startup_result.as_ref().and_then(|rx| rx.try_recv().ok()) {
            w.startup_result = None;
            w.st.startup_loading = false;
            if w.st.startup.is_some() { w.st.startup = Some(rows); }
        }
    });
    let (toml, legacy, notice) = (TOML.lock().take(), LEGACY.lock().take(), NOTICE.lock().take());
    let (tray, bar_notice) = (TRAY.lock().take(), BAR_NOTICE.lock().take());
    with_win(|w| {
        if let (Some(t), Some(h)) = (tray, w.st.health.as_mut()) {
            h.tray = t;
        }
        if let Some(n) = bar_notice {
            w.st.bar_notice = n;
        }
        if toml.is_some() {
            w.st.toml = toml;
        }
        if let Some(found) = legacy {
            w.st.legacy_exists = found;
        }
        if notice.is_some() {
            w.st.status = notice;
        }
    });
    if wp.0 == RELOADED {
        refresh_config();
        apply(Effects::ALL);
    }
    app::invalidate(hwnd());
}

// ---- Actions -------------------------------------------------------------------------------

fn section_shown(h: HWND) {
    if with_win(|w| displays::active(&w.st)) == Some(true) {
        displays_changed();
    }
    load_toml();
    refresh_section_data();
    app::invalidate(h);
}

/// Reads what the visible section shows about the live system: the Full Shell checklist (Desktop),
/// the live in-memory center action and migration notice (Top bar), or the native file index status
/// (Spotlight & files). Slow probes (tray UIA, backup file) run on threads and land through [`job_done`].
fn refresh_section_data() {
    if !is_open() {
        return;
    }
    let Some((section, searching)) = with_win(|w| (w.st.section, w.st.searching())) else { return };
    let id = schema::SECTIONS.get(section).map_or("", |s| s.id);
    let cfg = app::config();
    if with_win(|w| w.prefs_result.is_none() && (w.st.win_prefs.0.is_empty() || id == "gaming" || searching)) == Some(true) {
        let (tx, rx) = std::sync::mpsc::channel();
        with_win(|w| w.prefs_result = Some(rx));
        let target = SETTINGS_HWND.load(Ordering::Acquire);
        app::shared().run_shell(move || {
            if tx.send(settings_ui::win_catalog::read_all()).is_ok() { post(target, 0); }
            Ok(String::new())
        });
    }
    if id == "desktop" || id == "quick" || searching {
        let tray = with_win(|w| w.st.health.as_ref().map(|h| h.tray)).flatten().unwrap_or_default();
        let health = Health { tray, ..probe_health(&cfg) };
        with_win(|w| w.st.health = Some(health));
        if cfg.desktop.taskbar_mode == aether_types::TaskbarMode::Replace && cfg.desktop.tray_uia {
            probe_tray();
        }
    }
    if id == "bar" || searching {
        let now = app::current_quick_action();
        with_win(|w| w.st.quick_now = now);
        probe_bar_notice(cfg.bar_layout.clone());
    }
    if id == "launcher" || searching {
        let status = app::shared().file_index_status();
        with_win(|w| w.st.file_index = status);
    }
}

/// Quick, read-only checks of what Full Shell achieved (never the config bools).
fn probe_health(cfg: &Config) -> Health {
    let trays = taskbars();
    let total = appbar::enumerate().len().max(1);
    let bars = app::bar_windows()
        .into_iter()
        // SAFETY: takes any handle value; a stale one only answers no.
        .filter(|&b| !b.is_invalid() && unsafe { IsWindowVisible(b).as_bool() })
        .count();
    let game = app::shared().game.lock().active_game.is_some();
    let win_key = crate::win_key::honest_status(crate::win_key::hook_wanted(cfg, game), crate::win_key::hook_installed());
    let journal = crate::taskbar_ctl::default_journal_path();
    let icons_hidden = crate::taskbar_ctl::journal_hides_icons(&journal, Some(std::process::id()))
        || aether_system::desktop_icons::user_hides_icons();
    Health {
        trays: (trays.iter().filter(|v| !**v).count(), trays.len()),
        bars: (bars, total),
        win_key,
        icons_hidden,
        tray: TrayHealth::Unknown,
        policy: aether_system::policy::win_keys_policy(),
    }
}

/// Visibility of every Windows taskbar (`Shell_TrayWnd`, `Shell_SecondaryTrayWnd`). Read-only.
fn taskbars() -> Vec<bool> {
    let mut out = Vec::new();
    // SAFETY: plain window lookups and visibility queries.
    unsafe {
        if let Ok(h) = FindWindowW(w!("Shell_TrayWnd"), None) {
            out.push(IsWindowVisible(h).as_bool());
        }
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(None, after, w!("Shell_SecondaryTrayWnd"), None) {
            if h.is_invalid() || out.len() > 16 {
                break;
            }
            out.push(IsWindowVisible(h).as_bool());
            after = Some(h);
        }
    }
    out
}

/// Reads the tray through UI Automation (up to 500 ms) on a thread; one probe at a time.
fn probe_tray() {
    if TRAY_PROBING.swap(true, Ordering::AcqRel) {
        return;
    }
    let target = SETTINGS_HWND.load(Ordering::Acquire);
    let spawned = std::thread::Builder::new().name("aether-settings-tray".into()).spawn(move || {
        let state = match aether_system::tray_icons::snapshot() {
            TrayState::Live(items) => TrayHealth::Live(items.len()),
            TrayState::Unavailable => TrayHealth::Unavailable,
        };
        *TRAY.lock() = Some(state);
        TRAY_PROBING.store(false, Ordering::Release);
        post(target, 0);
    });
    if spawned.is_err() {
        TRAY_PROBING.store(false, Ordering::Release);
    }
}

/// Reads the pre-v5.1 backup on a thread and offers its bar layout as the notice's Undo when the
/// v5.1 migration moved the clock and the notice was not dismissed.
fn probe_bar_notice(current: BarLayoutConfig) {
    let target = SETTINGS_HWND.load(Ordering::Acquire);
    let _ = std::thread::Builder::new().name("aether-settings-notice".into()).spawn(move || {
        let snapshot = (!WindowState::load().bar_notice_dismissed)
            .then(pre_migration_layout)
            .flatten()
            .filter(|before| notice_applies(before, &current));
        *BAR_NOTICE.lock() = Some(snapshot);
        post(target, 0);
    });
}

/// The bar layout of `config.v3.toml.pre-v5.1`, exactly as it was (no migration). Read-only: the
/// pinned copy goes to a temp file that is removed right away.
fn pre_migration_layout() -> Option<BarLayoutConfig> {
    let text = std::fs::read_to_string(aether_config::pre_v51_path()).ok()?;
    let dir = std::env::temp_dir();
    let tmp = dir.join(format!("aether-bar-pre-v51-{}.toml", std::process::id()));
    std::fs::write(&tmp, bar_composer::pin_bar_version(&text)).ok()?;
    let report = aether_config::load_readonly_from(&tmp, &dir.join("aether-no-legacy.toml"));
    let _ = std::fs::remove_file(&tmp);
    if report.unparseable_file.is_some() {
        return None;
    }
    Some(BarLayoutConfig { version: 6, ..report.config.bar_layout })
}

/// The notice shows while the live bar is still the migrated one: the old center was a default
/// one (the clock moved), and the user has not customized the bar since.
fn notice_applies(before: &BarLayoutConfig, now: &BarLayoutConfig) -> bool {
    use aether_config::BarShape;
    let moved = matches!(aether_config::classify_bar(before), BarShape::Pristine | BarShape::V4Center | BarShape::V50Center);
    moved && before.modules != now.modules && schema::layout_preset(now) != "custom"
}

fn dismiss_bar_notice() {
    with_win(|w| w.st.bar_notice = None);
    let mut state = WindowState::load();
    if !state.bar_notice_dismissed {
        state.bar_notice_dismissed = true;
        let _ = state.save();
    }
}

/// "Reset appearance": defaults for theme, accent, sizes and surfaces under the 15 s Keep/Revert
/// guard (Revert or a crash restores the previous look as one).
fn reset_appearance() -> bool {
    let before = app::config();
    commit(|c| {
        if !appearance::reset_look(c) {
            return false;
        }
        with_win(|w| w.st.guard.arm_look(&before, Instant::now()));
        true
    })
}

/// Changes `bar_layout` under the Keep/Revert guard (layout presets, the notice's actions).
fn change_layout(f: impl FnOnce(&mut Config) -> bool) -> bool {
    let before = app::config();
    commit(|c| {
        if !f(c) || c.bar_layout == before.bar_layout {
            return false;
        }
        with_win(|w| w.st.guard.arm_layout(&before, Instant::now()));
        true
    })
}

/// One Full Shell checklist fix. Every fix re-runs the owning sync; nothing writes the registry.
fn fix(f: Fix) {
    match f {
        Fix::Trays => app::sync_taskbar(),
        Fix::Bars => app::reposition_bar(),
        Fix::WinKey => app::sync_win_key(),
        Fix::Icons => {
            if let Err(err) = desktop_preset::sync_desktop_icons() {
                with_win(|w| w.st.status = Some((err, false)));
            }
        }
        Fix::Tray => {
            with_win(|w| {
                if let Some(h) = w.st.health.as_mut() {
                    h.tray = TrayHealth::Unknown;
                }
            });
            probe_tray();
        }
    }
    refresh_section_data();
}

/// Copies where the Windows-key policy lives, for the user to review themselves (never edited here).
fn copy_policy_path() {
    let policy = with_win(|w| w.st.health.as_ref().map(|h| h.policy.clone()))
        .flatten()
        .unwrap_or_else(aether_system::policy::win_keys_policy);
    let path = aether_system::policy::diagnostic_path(&policy);
    let copied = path.is_some();
    copy(path);
    with_win(|w| w.st.status = copied.then(|| ("Policy path copied".to_string(), true)));
}

fn go(section: usize) {
    blur();
    with_win(|w| w.st.go(section));
    section_shown(hwnd());
}

fn edit_control(a: Act) {
    commit(|cfg| with_win(|w| displays::edit(&w.st, cfg, a)).unwrap_or(false));
}

fn close_popup(st: &mut SettingsState) {
    if let Some((i, _)) = st.popup.take() {
        st.motion.menu = None;
        if matches!(st.kbd_focus, Some(Act::Pick(..))) {
            st.kbd_focus = Some(Act::Open(i));
        }
    }
}

fn act(a: Act) {
    if a != button("advanced.reimport") {
        with_win(|w| w.st.confirm_reimport = false);
    }
    match a {
        Act::Section(i) => go(i),
        Act::StartupToggle(i) => {
            with_win(|w| {
                let Some(entry) = w.st.startup.as_mut().and_then(|rows| rows.get_mut(i)) else { return };
                if !entry.source.user_writable() { return; }
                match aether_system::startup::set_enabled(entry, !entry.enabled) {
                    Ok(()) => entry.enabled = !entry.enabled,
                    Err(e) => w.st.status = Some((e, false)),
                }
            });
        }
        Act::Display(i) => {
            with_win(|w| {
                if let Some(m) = w.st.screens.get(i) {
                    w.st.selected_display = Some(m.id().into());
                }
            });
        }
        Act::UseShared | Act::CornersOff | Act::ForgetCorners | Act::RestoreCorners => edit_control(a),
        Act::EditCorners => {
            let target = with_win(|w| displays::selected_monitor(&w.st).map(|m| (m.clone(), w.st.screens.iter().position(|x| x == m))))
                .flatten();
            if let Some((m, Some(i))) = target {
                corner_overlay::open(&m, i);
            }
            return;
        }
        Act::ClearSearch => {
            with_win(|w| {
                w.st.search.set("");
                w.st.set_scroll(0.0);
            });
        }
        Act::Open(i) => {
            let cfg = app::config();
            let animate = app::animations();
            with_win(|w| {
                if animate {
                    let mut menu = aether_ui::motion::SurfaceReveal::default();
                    menu.set_animate(true);
                    menu.show();
                    w.st.motion.menu = Some(menu);
                }
                w.st.popup = Some((i, 0.0));
                if w.st.kbd_focus.is_some() {
                    let k = choice_index(&w.st, &cfg, i);
                    w.st.kbd_focus = Some(Act::Pick(i, k));
                }
            });
            if animate { start_frames(hwnd()); }
        }
        Act::Dismiss => {
            with_win(|w| close_popup(&mut w.st));
        }
        Act::Pick(i, _) if Some(i) == schema::index_of("bar.layout_preset") => {
            with_win(|w| close_popup(&mut w.st));
            change_layout(|c| settings_ui::edit(a, c));
        }
        Act::Pick(..) => {
            with_win(|w| close_popup(&mut w.st));
            edit_control(a);
        }
        Act::Button(i) => press(schema::SPECS[i].id),
        Act::Zone(z) => {
            with_win(|w| {
                w.st.zone = z;
                w.st.module = None;
                w.st.set_scroll(0.0);
            });
        }
        Act::Module(i) => {
            with_win(|w| w.st.module = if w.st.module == Some(i) { None } else { Some(i) });
        }
        Act::ResetBar => {
            with_win(|w| {
                w.st.module = None;
                w.st.confirm_reset_bar = false;
            });
            commit(|c| settings_ui::edit(a, c));
        }
        Act::ResetBarCancel => {
            with_win(|w| w.st.confirm_reset_bar = false);
        }
        Act::BarMore => open_bar_menu(hwnd()),
        Act::NoticeUndo => {
            if let Some(before) = with_win(|w| w.st.bar_notice.clone()).flatten() {
                change_layout(|c| {
                    let quick_action = c.bar_layout.quick_action.clone();
                    c.bar_layout = BarLayoutConfig { quick_action, ..before };
                    true
                });
            }
            dismiss_bar_notice();
        }
        Act::NoticeMinimal => {
            change_layout(|c| settings_ui::edit(a, c));
            dismiss_bar_notice();
        }
        Act::NoticeDismiss => dismiss_bar_notice(),
        Act::Fix(f) => fix(f),
        Act::CopyPolicyPath => copy_policy_path(),
        Act::GameDirs(ListAction::Add) => add_game_dir(),
        Act::GameTasks(ListAction::Remove(i)) => remove_game_task(i),
        // Clicking a folder loads it into the field to copy or adapt it.
        Act::GameDirs(ListAction::Select(i)) => {
            let cfg = app::config();
            with_win(|w| {
                if let Some(d) = cfg.gaming.extra_game_dirs.get(i) {
                    w.st.focus_field(Field::GameDir, &cfg);
                    w.st.edit.set(d.clone());
                }
            });
        }
        Act::Keep => keep_changes(),
        Act::Revert => revert_changes(false),
        Act::QuickPreset(id) => quick_preset(id),
        Act::PresetKeep => {
            crate::confirm::keep();
            preset_settled();
        }
        Act::PresetRevert => {
            crate::confirm::revert();
            preset_settled();
        }
        Act::Toggle(_) | Act::Visible(_) | Act::WidgetToggle(_) | Act::BarOn(_) | Act::DockOn(_) => {
            let before = toggle_on(a);
            edit_control(a);
            let after = toggle_on(a);
            if let (Some(b), Some(n)) = (before, after) {
                if b != n {
                    with_win(|w| w.st.motion.flip(a, n));
                    start_frames(hwnd());
                }
            }
        }
        Act::Disclose(d) => {
            with_win(|w| w.st.disclose(d));
            load_toml();
        }
        Act::WinCategory(c) => {
            blur();
            with_win(|w| settings_ui::win_catalog::navigate(&mut w.st, Some(c)));
        }
        Act::WinBack => {
            with_win(|w| settings_ui::win_catalog::navigate(&mut w.st, None));
        }
        Act::WinToggle(_) | Act::WinStep(..) | Act::WinPick(..) => win_pref(a),
        Act::WinOpen(i) => win_open(i),
        Act::Focus(_) | Act::Slider(_) | Act::Thumb | Act::Row(_) => {}
        _ => {
            commit(|c| settings_ui::edit(a, c));
        }
    }
    app::invalidate(hwnd());
}

/// Native Windows preference row (System ▸ Windows settings): writes through
/// `aether_system::preferences`; a refusal leaves the row unchanged and says so.
fn win_pref(a: Act) {
    use settings_ui::win_catalog;
    let before = with_win(|w| win_catalog::toggle_on(&w.st.win_prefs, a)).flatten();
    match with_win(|w| {
        // A pending read begun before this user edit must not overwrite it.
        w.prefs_result = None;
        win_catalog::apply(&mut w.st, a, win_catalog::write)
    }).flatten() {
        Some(Ok(())) => {
            if let Some(b) = before {
                with_win(|w| w.st.motion.flip(a, !b));
                start_frames(hwnd());
            }
        }
        Some(Err(e)) => {
            with_win(|w| w.st.status = Some((e, false)));
        }
        None => {}
    }
}

/// Snow surface, Snow section or Windows Settings page of a Windows settings row.
fn win_open(i: usize) {
    use settings_ui::win_catalog::{route, Route};
    match route(i) {
        Some(Route::Snow(id)) => press(id),
        Some(Route::Section(id)) => go(schema::section_index(id).unwrap_or(0)),
        Some(Route::Windows(uri)) => app::open_target(uri.into()),
        None => {}
    }
}

/// Current value of a toggle action.
fn toggle_on(a: Act) -> Option<bool> {
    let cfg = app::config();
    match a {
        Act::Toggle(i) => match schema::get(&cfg, schema::SPECS.get(i)?.id) {
            Some(SettingValue::Bool(b)) => Some(b),
            _ => None,
        },
        Act::BarOn(_) | Act::DockOn(_) => with_win(|w| displays::checked(&w.st, &cfg, a)).flatten(),
        Act::Visible(i) => cfg.bar_layout.modules.get(i).map(|m| m.visible),
        Act::WidgetToggle(id) => {
            Some(crate::launcher_widgets::visible_items(&cfg.launcher_widgets).iter().any(|(w, _)| *w == id))
        }
        _ => None,
    }
}

/// A Quick setup card button. Every preset applies at once through `desktop_preset` and real OS
/// changes open the 30 s Keep/Revert bar ("Hide Windows" = Full Shell, "Restore Windows" =
/// Companion). Clean desktop is no longer offered; old callers get the same verified path.
fn quick_preset(id: PresetId) {
    if id == PresetId::Gamer {
        commit(quick::apply_gamer);
    }
    apply_preset(id);
}

#[cfg(test)]
mod seam_tests {
    use super::*;

    #[test]
    fn settings_sections_name_real_schema_ids() {
        for s in [SettingsSection::QuickSetup, SettingsSection::Desktop, SettingsSection::TopBar] {
            assert!(schema::section_index(s.as_ref()).is_some(), "{s:?}");
        }
    }
}

/// Applies a preset through `desktop_preset` (verified, crash-safe); a real OS change opens the 30 s
/// Keep/Revert bar.
fn apply_preset(id: PresetId) {
    let result = desktop_preset::apply(id);
    let pending = desktop_preset::remaining_secs(Instant::now()).is_some();
    with_win(|w| {
        w.st.status = match &result {
            Err(e) => Some((e.clone(), false)),
            Ok(()) if !pending => Some((format!("{} is in use", quick::title(id)), true)),
            Ok(()) => None,
        };
    });
    preset_settled();
}

/// The live config changed under the window (preset applied, kept or reverted).
fn preset_settled() {
    refresh_config();
    sync_guard_timer();
    app::repaint_all();
}

fn button(id: &str) -> Act {
    Act::Button(schema::index_of(id).unwrap_or(usize::MAX))
}

fn press(id: &str) {
    match id {
        "display.layout" => {
            if with_win(|w| displays::active(&w.st)) == Some(true) {
                open_display_menu(hwnd());
            } else {
                go(schema::section_index("displays").unwrap_or(0));
            }
        }
        "bar.layout" => go(schema::section_index("bar").unwrap_or(0)),
        // Search results reach the reset too, but only through the same confirmation.
        "bar.reset" => {
            go(schema::section_index("bar").unwrap_or(0));
            with_win(|w| w.st.confirm_reset_bar = true);
        }
        "bar.clear_usage" => clear_usage(),
        "files.reindex" => {
            app::shared().request_file_reindex();
            let status = app::shared().file_index_status();
            with_win(|w| {
                w.st.file_index = status;
                w.st.status = Some(("Rebuilding file index\u{2026}".into(), true));
            });
        }
        "ai.edit_accounts" => app::edit_ai_accounts(),
        "ai.refresh" => {
            app::shared().refresh_ai();
            with_win(|w| w.st.status = Some(("Refreshing AI usage\u{2026}".into(), true)));
        }
        "win.picture" | "win.storage" | "win.about" => system_tools::open(hwnd(),id),
        "win.focus" => crate::today::toggle(),
        "win.display" => display_modes::open(hwnd()),
        // Snow's native views; Control Center links on to Windows for the rest.
        "win.sound" => crate::control_center::toggle_at(&app::cursor_anchor(), aether_types::CcPage::Sound),
        "win.network" => crate::control_center::toggle_at(&app::cursor_anchor(), aether_types::CcPage::WiFi),
        "win.bluetooth" => crate::control_center::toggle_at(&app::cursor_anchor(), aether_types::CcPage::Bluetooth),
        "win.startup" => open_startup(),
        "win.defaults" => app::open_target("ms-settings:defaultapps".into()),
        "win.power" => power_settings::open(hwnd()),
        "gaming.extra_game_dirs" => go(schema::section_index("gaming").unwrap_or(0)),
        "launcher.quicklinks" | "launcher.snippets" | "advanced.open_config" => app::open_config(),
        "advanced.reimport" => reimport_legacy(),
        "appearance.reset" => {
            reset_appearance();
        }
        id => {
            if let Some(p) = quick::of_spec(id) {
                go(schema::section_index("quick").unwrap_or(0));
                quick_preset(p);
            }
        }
    }
}

/// Forgets the Auto center action's scores and deletes `usage.json`; it is rebuilt from scratch.
fn clear_usage() {
    let status = match app::clear_quick_usage() {
        Ok(()) => ("Usage history cleared".to_string(), true),
        Err(e) => (format!("Could not clear usage history: {e}"), false),
    };
    with_win(|w| w.st.status = Some(status));
    refresh_section_data();
    app::repaint_all();
}

/// Adds the typed folder, or focuses the field when there is nothing to add.
/// Removes prompt-free game launch `i`: deletes its `\AetherShell\Games` task (one UAC prompt,
/// off the UI thread), then drops it from the config. A task that no longer exists is dropped too.
fn remove_game_task(i: usize) {
    let Some(task) = app::config().gaming.elevated_game_tasks.get(i).cloned() else { return };
    app::shared().run_shell(move || {
        let result = aether_games::unregister_prompt_free(&task);
        if result.is_ok() || !task_exists(&task) {
            app::edit_config(|c| c.gaming.elevated_game_tasks.retain(|t| t.game_id != task.game_id));
        }
        result.map(|()| format!("{} will ask for admin rights again", task.name))
    });
}

/// `true` unless the task is known to be gone (its name only; no prompt needed to check).
fn task_exists(task: &aether_types::ElevatedGameTask) -> bool {
    use std::os::windows::process::CommandExt;
    let tn = format!(r"{}\{}", aether_games::launch::TASK_FOLDER, aether_games::launch::task_name(&task.task));
    std::process::Command::new("schtasks")
        .args(["/query", "/tn", &tn])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0800_0000)
        .status()
        .map_or(true, |s| s.success())
}

fn add_game_dir() {
    if with_win(|w| w.st.focus == Some(Field::GameDir)) == Some(true)
        && commit(|c| with_win(|w| w.st.commit_field(c)) == Some(Ok(true)))
    {
        with_win(|w| w.st.edit.set(""));
    } else {
        let cfg = app::config();
        with_win(|w| w.st.focus_field(Field::GameDir, &cfg));
    }
}

// ---- Pointer -------------------------------------------------------------------------------

fn capture(h: HWND) {
    // SAFETY: own window, nothing borrowed.
    unsafe {
        SetCapture(h);
    }
}

fn release_capture(h: HWND) {
    // SAFETY: own window, nothing borrowed (WM_CAPTURECHANGED re-enters).
    unsafe {
        if GetCapture() == h {
            let _ = ReleaseCapture();
        }
    }
}

fn mouse_down(h: HWND, p: (f32, f32), double: bool) {
    with_win(|w| w.st.kbd_focus = None);
    let hit = with_win(|w| hit_test(&w.hits, p)).flatten();
    let field = match hit {
        Some(Act::Focus(f)) => Some(f),
        // The button acts on the field's text, so the field stays focused.
        Some(Act::GameDirs(ListAction::Add)) => with_win(|w| w.st.focus).flatten(),
        _ => None,
    };
    if with_win(|w| w.st.focus.is_some() && w.st.focus != field) == Some(true) {
        blur();
    }
    match hit {
        Some(Act::Focus(f)) => place_caret(f, p.0, double),
        Some(Act::Slider(i)) => {
            let cfg = app::config();
            with_win(|w| {
                if let Some((_, track)) = w.sliders.iter().find(|s| s.0 == i) {
                    let value = schema::get(&cfg, schema::SPECS[i].id).as_ref().and_then(schema::number);
                    let mut drag = Drag { spec: i, track: *track, value: value.unwrap_or_default() };
                    drag.follow(p.0);
                    w.st.drag = Some(drag);
                }
            });
            capture(h);
        }
        Some(Act::Thumb) => {
            with_win(|w| {
                let rect = w.hits.iter().rev().find(|x| x.1 == Act::Thumb).map(|x| x.0);
                w.thumb = rect.map(|r| p.1 - r.y);
            });
            capture(h);
        }
        Some(a) => {
            let on = toggle_on(a);
            let card = presses_card(a);
            with_win(|w| {
                w.pressed = Some(a);
                if let Some(on) = on {
                    w.st.motion.press(a, on, true);
                }
                if card {
                    w.st.motion.press.press(a);
                }
            });
            if on.is_some() || card {
                start_frames(h);
            }
            capture(h);
        }
        // Empty space (rail gaps, header, page margins) moves the window; never on a double click.
        None if !double => {
            app::invalidate(h);
            return begin_native_move(h);
        }
        None => {}
    }
    app::invalidate(h);
}

fn place_caret(f: Field, x: f32, double: bool) {
    let cfg = app::config();
    let tokens = app::tokens();
    with_win(|w| {
        w.st.popup = None;
        let fresh = w.st.focus != Some(f);
        w.st.focus_field(f, &cfg);
        let Some(slot) = w.texts.iter().find(|t| t.field == f).copied() else { return };
        let local = x - slot.rect.x + if fresh { 0.0 } else { slot.scroll };
        let Some(input) = w.st.editor() else { return };
        let text = input.text().to_string();
        let i = with_app(|a| a.gfx.ui().hit_test_x(&tokens, &text, FontRole::Body, local)).unwrap_or(0);
        if double {
            input.select_word_at(i);
        } else {
            input.set_cursor(i, false);
        }
    });
}

fn mouse_move(h: HWND, p: (f32, f32)) {
    let mut track = false;
    let tokens = app::tokens();
    let dirty = with_win(|w| {
        track = !std::mem::replace(&mut w.tracking, true);
        w.mouse = Some(p);
        let cleared_kbd = w.st.kbd_focus.take().is_some();
        if let Some(d) = &mut w.st.drag {
            return d.follow(p.0) || cleared_kbd;
        }
        if let (Some(grab), Some(area)) = (w.thumb, w.area) {
            let next = area.scroll_for_thumb_y(&tokens, p.1 - grab);
            let moved = w.st.scroll != next;
            w.st.set_scroll(next);
            return moved || cleared_kbd;
        }
        let hover = hit_test(&w.hits, p);
        (std::mem::replace(&mut w.hover, hover) != hover) || cleared_kbd
    });
    if track {
        track_leave(h);
    }
    if dirty == Some(true) {
        app::invalidate(h);
    }
}

fn mouse_up(h: HWND, p: (f32, f32)) {
    let Some((drag, thumb, pressed, hit)) =
        with_win(|w| (w.st.drag.take(), w.thumb.take(), w.pressed.take(), hit_test(&w.hits, p)))
    else {
        return;
    };
    release_capture(h);
    if let Some(a) = pressed {
        release_press(a);
    }
    if let Some(d) = drag {
        let id = schema::SPECS[d.spec].id;
        commit(|c| {
            let before = schema::get(c, id);
            schema::set(c, id, &SettingValue::Float(d.value)) && schema::get(c, id) != before
        });
    } else if let (None, Some(a)) = (thumb, pressed) {
        if hit == Some(a) {
            act(a);
        }
    }
    app::invalidate(h);
}

/// Actions whose whole card sinks under the pointer (fill only, never its text).
fn presses_card(a: Act) -> bool {
    matches!(a, Act::QuickPreset(_))
}

/// Lets a pressed toggle thumb or card spring back.
fn release_press(a: Act) {
    if let Some(on) = toggle_on(a) {
        with_win(|w| w.st.motion.press(a, on, false));
        start_frames(hwnd());
    }
    if presses_card(a) {
        with_win(|w| w.st.motion.press.release(a));
        start_frames(hwnd());
    }
}

/// Another window took the mouse: abandon the gesture without applying it.
fn capture_lost(h: HWND) {
    if let Some(a) = with_win(|w| w.pressed).flatten() {
        release_press(a);
    }
    let had = with_win(|w| {
        w.pressed = None;
        w.st.drag.take().is_some() | w.thumb.take().is_some()
    });
    if had == Some(true) {
        app::invalidate(h);
    }
}

/// Scrolls the open dropdown at once, else glides the content (`SmoothScroll`). A whole wheel
/// notch glides; `raw_wheel` deltas below one notch (precision touchpads) move 1:1.
fn scroll(delta: f32, raw_wheel: Option<i32>) {
    let glide = with_win(|w| {
        // Geometry is frozen while a gesture is in progress.
        if w.st.drag.is_some() || w.thumb.is_some() {
            return false;
        }
        if let (Some((i, s)), Some((view, content))) = (w.st.popup, w.popup) {
            let mut offset = s;
            if let Some(Act::Pick(j, k)) = w.st.kbd_focus {
                if let aether_types::SettingKind::Dropdown { choices } = schema::SPECS[j].kind {
                    let row = content / choices.len() as f32;
                    let top = k as f32 * row;
                    offset = offset.min(top).max(top + row - view);
                }
                w.st.kbd_focus = None;
            }
            w.st.popup = Some((i, scrolled(offset, delta, content, view)));
            return false;
        }
        let Some(a) = w.area else { return false };
        let m = &mut w.st.motion.scroll;
        m.set_max(a.max_scroll());
        if !m.is_moving() {
            m.jump_to(w.st.scroll);
        }
        match raw_wheel {
            Some(d) => {
                m.wheel(d, WHEEL_STEP);
                // Precision-touchpad deltas are tracked for the fling once the gesture goes quiet.
                let now = Instant::now();
                if d.abs() < WHEEL_DELTA as i32 {
                    let dt = w.last_wheel.map_or(1.0, |t| now.duration_since(t).as_secs_f32());
                    w.fling.push(dt, -(d as f32 / WHEEL_DELTA as f32) * WHEEL_STEP);
                    w.last_wheel = Some(now);
                } else {
                    w.fling.reset();
                    w.last_wheel = None;
                }
            }
            None => m.scroll_by(delta),
        }
        // Without animations the jump is immediate.
        w.st.scroll = m.offset();
        m.is_moving()
    });
    if glide == Some(true) {
        start_frames(hwnd());
    }
    if with_win(|w| w.last_wheel.is_some()) == Some(true) {
        crate::frame::arm_timer(hwnd(), TIMER_FLING, FLING_QUIET_MS, None);
    }
    app::invalidate(hwnd());
}

/// The touchpad gesture went quiet (finger lifted): the content keeps its speed and decays,
/// rubber-banding at an edge.
fn fling(h: HWND) {
    crate::frame::disarm_timer(h, TIMER_FLING);
    let moving = with_win(|w| {
        let v = w.fling.velocity();
        w.fling.reset();
        w.last_wheel = None;
        w.st.motion.scroll.fling(v);
        w.st.motion.scroll.is_moving()
    });
    if moving == Some(true) {
        start_frames(h);
    }
}

fn scroll_by(delta: f32) {
    scroll(delta, None);
}

// ---- Context menu --------------------------------------------------------------------------

/// Setting row at a client point, unless a dropdown covers it.
fn row_under(p: (f32, f32)) -> Option<usize> {
    with_win(|w| match w.st.popup {
        Some(_) => None,
        None => row_at(&w.hits, p),
    })
    .flatten()
}

fn row_at(hits: &[(Rect, Act)], p: (f32, f32)) -> Option<usize> {
    hits.iter().rev().find_map(|(r, a)| match a {
        Act::Row(i) if r.contains(p) => Some(*i),
        _ => None,
    })
}

fn menu_entries(cfg: &Config, spec: usize) -> Vec<MenuEntry> {
    let s = &schema::SPECS[spec];
    if schema::get(cfg, s.id).is_none() {
        return Vec::new();
    }
    let reset = MenuEntry::Action {
        id: MENU_RESET,
        label: "Reset to default".into(),
        shortcut: None,
        icon: None,
        danger: false,
        disabled: schema::is_default(cfg, s.id),
    };
    vec![MenuEntry::info(s.title), reset, MenuEntry::action(MENU_COPY, "Copy value")]
}

/// Opens a row's menu at a client point. The menu takes the foreground, so edits are committed first.
fn open_menu(h: HWND, spec: usize, p: (f32, f32)) {
    if with_win(|w| w.st.focus.is_some_and(|f| f != Field::Search)) == Some(true) {
        blur();
    }
    if with_win(|w| displays::corner(&w.st, spec).is_some()) == Some(true) {
        return open_display_menu(h);
    }
    let entries = menu_entries(&app::config(), spec);
    show_menu(h, entries, spec, p);
}

/// The Top bar "…" menu: the bar reset lives here, behind an inline confirmation.
fn bar_menu_entries(layout: &BarLayoutConfig) -> Vec<MenuEntry> {
    let mut entries = vec![MenuEntry::info("Bar shortcuts")];
    for (n, id) in BarLayoutConfig::SHORTCUTS.iter().enumerate() {
        let visible = layout.modules.iter().any(|m| m.id == *id && m.visible);
        let (label, glyph) = settings_ui::bar_composer::module_info(id);
        entries.push(MenuEntry::Action {
            id: ActionId(SHORTCUT_BASE + n as u32),
            label: label.into(),
            shortcut: Some(if visible { "Hide" } else { "Show" }.into()),
            icon: glyph.chars().next(),
            danger: false,
            disabled: false,
        });
    }
    entries.push(MenuEntry::Separator);
    entries.push(MenuEntry::Action {
        id: MENU_RESET_BAR,
        label: "Reset bar layout…".into(),
        shortcut: None,
        icon: None,
        danger: true,
        disabled: false,
    });
    entries
}

fn open_display_menu(h: HWND) {
    let r = with_win(|w| w.hits.iter().find(|x| x.1 == button("display.layout")).map(|x| x.0))
        .flatten().unwrap_or(Rect::new(220.0, 8.0, 0.0, 0.0));
    let entries = vec![
        MenuEntry::action(PRIMARY_BAR, "Top bar on primary display"),
        MenuEntry::action(ALL_BARS, "Top bar on all displays"),
        MenuEntry::action(AUTO_DOCK, "Automatic dock placement"),
        MenuEntry::Separator,
        MenuEntry::action(SHARED_CORNERS, "Edit shared corner actions"),
        MenuEntry::action(WINDOWS_DISPLAY, "Windows display settings"),
    ];
    show_menu(h, entries, DISPLAY_MENU, (r.x, r.bottom()));
}

fn open_bar_menu(h: HWND) {
    let anchor = with_win(|w| w.hits.iter().find(|x| x.1 == Act::BarMore).map(|x| x.0)).flatten();
    let Some(r) = anchor else { return };
    show_menu(h, bar_menu_entries(&app::config().bar_layout), BAR_MENU, (r.x, r.bottom()));
}

fn show_menu(h: HWND, entries: Vec<MenuEntry>, spec: usize, p: (f32, f32)) {
    if entries.is_empty() {
        return;
    }
    let s = scale(h);
    let mut pt = POINT { x: (p.0 * s).round() as i32, y: (p.1 * s).round() as i32 };
    // SAFETY: own window and a local point.
    unsafe {
        let _ = ClientToScreen(h, &mut pt);
    }
    let monitors = enum_monitors();
    let Some(mon) = monitor_index_at(&monitors, (pt.x, pt.y)).and_then(|i| monitors.get(i)) else { return };
    let state = MenuState::new(entries, (pt.x as f32, pt.y as f32), mon.rect(), mon.dpi);
    let tokens = app::tokens();
    with_win(|w| {
        with_app(|a| {
            w.menu_spec = spec;
            w.menu.set_notify(h, WM_APP_SETTINGS_MENU);
            let _ = w.menu.show(a.gfx.ui(), &tokens, state);
        })
    });
}

/// The keyboard's way to a row menu: the focused field's row, or the one under the pointer.
fn open_menu_from_keyboard(h: HWND) {
    let focused = with_win(|w| w.st.kbd_focus).flatten();
    if matches!(focused, Some(Act::Display(_) | Act::BarOn(_) | Act::DockOn(_))) || focused == Some(button("display.layout")) {
        return open_display_menu(h);
    }
    let row = with_win(|w| {
        let rect = |i| w.hits.iter().find(|x| x.1 == Act::Row(i)).map(|x| (i, x.0));
        if let Some(Act::Toggle(i) | Act::Slider(i) | Act::Open(i) | Act::Pick(i, _)) = focused {
            return rect(i);
        }
        match (w.st.focus, w.mouse) {
            (Some(Field::Spec(i)), _) => rect(i),
            (_, Some(p)) => row_at(&w.hits, p).and_then(rect),
            _ => None,
        }
    })
    .flatten();
    if let Some((i, r)) = row {
        open_menu(h, i, (r.x + 16.0, r.bottom()));
    }
}

fn pump_menu(h: HWND) {
    let tokens = app::tokens();
    let pumped = with_win(|w| with_app(|a| (w.menu.pump(a.gfx.ui(), &tokens), w.menu_spec))).flatten();
    let Some((outcome, spec)) = pumped else {
        // Busy (re-entrant message): the queued input is still there, so come back for it.
        // SAFETY: posting to our own window.
        unsafe {
            let _ = PostMessageW(Some(h), WM_APP_SETTINGS_MENU, WPARAM(0), LPARAM(0));
        }
        return;
    };
    if system_tools::handle(spec, outcome.as_ref()) || power_settings::handle(h, spec, outcome.as_ref()) { return; }
    if spec == display_modes::MENU {
        if let Some(result) = outcome { display_modes::handle(h, result); }
        return;
    }
    match (outcome, schema::SPECS.get(spec).map(|s| s.id)) {
        (Some(MenuOutcome::Activated(id)), _) if spec == DISPLAY_MENU => {
            use aether_types::MonitorTarget;
            match id {
                PRIMARY_BAR | ALL_BARS => {
                    let target = if id == ALL_BARS { MonitorTarget::All } else { MonitorTarget::Primary };
                    commit(|c| {
                        if c.monitor == target { return false; }
                        c.desktop.restore_monitor = (target == MonitorTarget::All).then(|| c.monitor.clone());
                        c.monitor = target;
                        true
                    });
                }
                AUTO_DOCK => {
                    commit(|c| {
                        let locked = c.dock.lock_position;
                        c.dock.set_locked(false);
                        !std::mem::take(&mut c.dock.displays).is_empty() || locked
                    });
                }
                SHARED_CORNERS => {
                    go(schema::section_index("desktop").unwrap_or(0));
                    with_win(|w| {
                        if !w.st.is_open(Disclosure::SharedCorners) {
                            w.st.disclose(Disclosure::SharedCorners);
                        }
                        w.st.set_scroll(100_000.0);
                    });
                }
                WINDOWS_DISPLAY => app::open_target("ms-settings:display".into()),
                _ => {}
            }
        }
        (Some(MenuOutcome::Activated(MENU_RESET_BAR)), _) if spec == BAR_MENU => {
            with_win(|w| w.st.confirm_reset_bar = true);
            app::invalidate(h);
        }
        (Some(MenuOutcome::Activated(ActionId(id))), _) if spec == BAR_MENU && id >= SHORTCUT_BASE => {
            if let Some(shortcut) = BarLayoutConfig::SHORTCUTS.get((id - SHORTCUT_BASE) as usize) {
                change_layout(|c| {
                    let shown = c.bar_layout.modules.iter().any(|m| m.id == *shortcut && m.visible);
                    c.bar_layout.set_shortcut(shortcut.clone(), !shown)
                });
            }
        }
        (Some(MenuOutcome::Activated(MENU_RESET)), Some(id)) => {
            commit(|c| schema::reset(c, id));
        }
        (Some(MenuOutcome::Activated(MENU_COPY)), Some(id)) => copy(schema::value_text(&app::config(), id)),
        _ => {}
    }
}

// ---- Keyboard ------------------------------------------------------------------------------

fn type_char(unit: u16) {
    let changed = with_win(|w| {
        // Typing anywhere starts a search.
        if w.st.focus.is_none() && unit > 0x20 && unit != 0x7F {
            w.st.focus = Some(Field::Search);
            w.st.search.move_end(false);
        }
        w.st.editor().is_some_and(|e| e.push_unit(unit))
    });
    if changed == Some(true) {
        text_changed();
    }
}

fn text_changed() {
    with_win(|w| {
        w.st.status = None;
        w.st.popup = None;
        if w.st.focus == Some(Field::Search) {
            w.st.set_scroll(0.0);
        }
    });
    app::invalidate(hwnd());
}

/// Backs out one level: popup, field, search, keyboard focus, then the window itself.
fn escape(h: HWND) {
    let close = with_win(|w| {
        let st = &mut w.st;
        if st.popup.is_some() {
            close_popup(st);
        } else if st.focus.is_some_and(|f| f != Field::Search) {
            st.focus = None;
        } else if st.searching() {
            st.search.set("");
            st.set_scroll(0.0);
        } else if st.startup.take().is_some() {
            st.go(st.section);
        } else if st.confirm_reset_bar {
            st.confirm_reset_bar = false;
        } else if st.kbd_focus.take().is_some() {
        } else if st.module.take().is_none() {
            return true;
        }
        false
    });
    if close == Some(true) {
        // SAFETY: own window, nothing borrowed.
        unsafe {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    app::invalidate(h);
}

/// Build an unclipped tab order on demand. Pointer hits stay clipped to the
/// viewport, while Tab can reach the last control even on a short display.
fn step_kbd_focus(h: HWND, back: bool) {
    let size = client_dip(h);
    let next = with_win(|w| {
        let full = w.area.filter(|area| area.max_scroll() > 0.0).and_then(|area| {
            let tokens = app::tokens();
            let cfg = app::config();
            let offset = std::mem::take(&mut w.st.scroll);
            let result = with_app(|a| {
                let gfx = a.gfx.ui();
                let measure = |t: &str, role| gfx.measure(&tokens, t, role);
                let tall = (size.0, size.1 + area.max_scroll() + 1.0);
                settings_ui::build(&w.st, &cfg, (*tokens).clone(), tall, None, &measure, Instant::now()).canvas.hits
            });
            w.st.scroll = offset;
            result
        });
        let hits = full.as_ref().unwrap_or(&w.hits);
        let mut order = Vec::new();
        for (_, a) in hits {
            if settings_ui::is_focusable(*a) && !order.contains(a) {
                order.push(*a);
            }
        }
        if order.is_empty() {
            return None;
        }
        let cur = w.st.kbd_focus.and_then(|f| order.iter().position(|a| *a == f));
        let idx = match cur {
            Some(i) if back => (i + order.len() - 1) % order.len(),
            Some(i) => (i + 1) % order.len(),
            None if back => order.len() - 1,
            None => 0,
        };
        let picked = order[idx];
        if let (Some(area), Some((r, _))) = (w.area, hits.iter().find(|h| h.1 == picked)) {
            if full.is_some() && r.x >= area.viewport.x && !matches!(picked, Act::Keep | Act::Revert | Act::PresetKeep | Act::PresetRevert) {
                let offset = w.st.scroll.min(r.y - 8.0).max(r.bottom() + 8.0 - area.viewport.h);
                if (offset - w.st.scroll).abs() > 0.1 {
                    w.st.set_scroll(offset.min(area.max_scroll()));
                }
            }
        }
        w.st.kbd_focus = Some(picked);
        Some(picked)
    })
    .flatten();
    if let Some(Act::Focus(f)) = next {
        let cfg = app::config();
        with_win(|w| w.st.focus_field(f, &cfg));
    } else if with_win(|w| w.st.focus.is_some()) == Some(true) {
        blur();
    }
    app::invalidate(h);
}

fn step_focused_slider(spec: usize, dir: f32) -> bool {
    let aether_types::SettingKind::Slider { min, max, step, .. } = schema::SPECS[spec].kind else { return false };
    let id = schema::SPECS[spec].id;
    commit(|c| {
        let cur = schema::get(c, id).as_ref().and_then(schema::number).unwrap_or(min);
        let next = appearance::tidy((cur + dir * step).clamp(min, max), step);
        (next - cur).abs() > 1e-5 && schema::set(c, id, &SettingValue::Float(next))
    })
}

fn choice_index(st: &SettingsState, cfg: &Config, i: usize) -> usize {
    let aether_types::SettingKind::Dropdown { choices } = schema::SPECS[i].kind else { return 0 };
    let Some(SettingValue::Choice(key)) = displays::value(st, cfg, i) else { return 0 };
    choices.iter().position(|c| c.0 == key).unwrap_or(0)
}

fn popup_key(st: &mut SettingsState, cfg: &Config, key: VIRTUAL_KEY) -> Option<Act> {
    let (i, _) = st.popup?;
    let aether_types::SettingKind::Dropdown { choices } = schema::SPECS[i].kind else { return None };
    let k = match st.kbd_focus {
        Some(Act::Pick(j, k)) if i == j => k,
        _ => choice_index(st, cfg, i),
    };
    let n = choices.len();
    let next = match key {
        VK_UP => (k + n - 1) % n,
        VK_DOWN => (k + 1) % n,
        VK_HOME => 0,
        VK_END => n - 1,
        VK_RETURN | VK_SPACE => return Some(Act::Pick(i, k)),
        VK_ESCAPE => return Some(Act::Dismiss),
        _ => return None,
    };
    st.kbd_focus = Some(Act::Pick(i, next));
    None
}

fn key_down(h: HWND, vk: u16) {
    // SAFETY: key state query.
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    let (ctrl, shift) = (down(VK_CONTROL), down(VK_SHIFT));
    // AltGr arrives as Ctrl+Alt and must keep typing characters.
    let ctrl = ctrl && !down(VK_MENU);
    let key = VIRTUAL_KEY(vk);
    if with_win(|w| w.st.popup.is_some()) == Some(true) {
        if key == VK_TAB {
            with_win(|w| close_popup(&mut w.st));
        } else if matches!(key, VK_UP | VK_DOWN | VK_HOME | VK_END | VK_RETURN | VK_SPACE | VK_ESCAPE) {
            let cfg = app::config();
            if let Some(a) = with_win(|w| popup_key(&mut w.st, &cfg, key)).flatten() {
                act(a);
            }
            return app::invalidate(h);
        }
    }
    let text_focused = with_win(|w| w.st.focus.is_some()).unwrap_or(false);
    match key {
        VK_ESCAPE => return escape(h),
        VK_TAB if ctrl => {
            let n = schema::SECTIONS.len();
            let now = with_win(|w| w.st.section).unwrap_or(0);
            return go((now + if shift { n - 1 } else { 1 }) % n);
        }
        VK_TAB => return step_kbd_focus(h, shift),
        VK_F if ctrl => {
            blur();
            with_win(|w| {
                w.st.focus = Some(Field::Search);
                w.st.kbd_focus = None;
                w.st.search.select_all();
            });
            return app::invalidate(h);
        }
        VK_APPS => return open_menu_from_keyboard(h),
        VK_K if ctrl => return open_menu_from_keyboard(h),
        VK_PRIOR => return scroll_by(-400.0),
        VK_NEXT => return scroll_by(400.0),
        VK_SPACE if !text_focused => {
            if let Some(a) = with_win(|w| w.st.kbd_focus).flatten() {
                if !matches!(a, Act::Focus(_) | Act::Slider(_)) {
                    act(a);
                    return;
                }
            }
        }
        VK_LEFT if !text_focused => {
            if let Some(Act::Slider(i)) = with_win(|w| w.st.kbd_focus).flatten() {
                let _ = step_focused_slider(i, -1.0);
                return;
            }
        }
        VK_RIGHT if !text_focused => {
            if let Some(Act::Slider(i)) = with_win(|w| w.st.kbd_focus).flatten() {
                let _ = step_focused_slider(i, 1.0);
                return;
            }
        }
        VK_RETURN => {
            if !text_focused {
                if let Some(a) = with_win(|w| w.st.kbd_focus).flatten() {
                    if !matches!(a, Act::Slider(_)) {
                        act(a);
                        return;
                    }
                }
            }
            return match with_win(|w| w.st.focus).flatten() {
                Some(Field::GameDir) => add_game_dir(),
                Some(Field::Search) | None => {}
                Some(_) => blur(),
            }
        }
        _ => {}
    }
    let edit = |f: fn(&mut crate::input::TextInput, bool, bool) -> bool| {
        with_win(|w| w.st.editor().map(|e| f(e, ctrl, shift))).flatten()
    };
    let changed = match key {
        VK_LEFT => edit(|e, c, s| {
            e.move_left(c, s);
            false
        }),
        VK_RIGHT => edit(|e, c, s| {
            e.move_right(c, s);
            false
        }),
        VK_HOME => edit(|e, _, s| {
            e.move_home(s);
            false
        }),
        VK_END => edit(|e, _, s| {
            e.move_end(s);
            false
        }),
        VK_BACK => edit(|e, c, _| if c { e.backspace_word() } else { e.backspace() }),
        VK_DELETE => edit(|e, c, _| e.delete_forward(c)),
        VK_A if ctrl => edit(|e, _, _| {
            e.select_all();
            false
        }),
        VK_Z if ctrl => edit(|e, _, s| if s { e.redo() } else { e.undo() }),
        VK_Y if ctrl => edit(|e, _, _| e.redo()),
        VK_C if ctrl => {
            let text = with_win(|w| w.st.editor().and_then(|e| e.selected_text().map(str::to_string))).flatten();
            copy(text);
            None
        }
        VK_X if ctrl => {
            let text = with_win(|w| w.st.editor().and_then(|e| e.cut())).flatten();
            let cut = text.is_some();
            copy(text);
            Some(cut)
        }
        VK_V if ctrl => {
            app::clipboard_text().and_then(|t| with_win(|w| w.st.editor().map(|e| e.paste(&t))).flatten())
        }
        _ => return,
    };
    if changed == Some(true) {
        text_changed();
    } else {
        app::invalidate(h);
    }
}

fn copy(text: Option<String>) {
    if let Some(t) = text {
        app::shared().run_quiet(move || aether_launcher::copy_text(&t));
    }
}

/// Resize border thickness in pixels (frame plus padded border) at the window's DPI.
fn frame_px(h: HWND) -> i32 {
    // SAFETY: plain metric queries.
    unsafe {
        let dpi = GetDpiForWindow(h).max(96);
        GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

fn maximized(h: HWND) -> bool {
    // SAFETY: own window.
    unsafe { IsZoomed(h).as_bool() }
}

/// Client point of a screen-coordinate `lParam`.
fn screen_to_client(h: HWND, lp: LPARAM) -> POINT {
    let mut p = POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
    // SAFETY: own window and a local point.
    unsafe {
        let _ = ScreenToClient(h, &mut p);
    }
    p
}

/// Non-client hit code of a client pixel: top resize edge, caption buttons, then the drag strip.
fn nc_hit(title: &TitleBar, p: (f32, f32), py: i32, edge: Option<i32>) -> Option<u32> {
    if let Some(cap) = title.button_at(p) {
        return Some(match cap {
            Caption::Minimize => HTMINBUTTON,
            Caption::Maximize => HTMAXBUTTON,
            Caption::Close => HTCLOSE,
        });
    }
    if edge.is_some_and(|e| py < e) {
        return Some(HTTOP);
    }
    title.bar.contains(p).then_some(HTCAPTION)
}

fn caption_of(code: usize) -> Option<Caption> {
    match code as u32 {
        HTMINBUTTON => Some(Caption::Minimize),
        HTMAXBUTTON => Some(Caption::Maximize),
        HTCLOSE => Some(Caption::Close),
        _ => None,
    }
}

/// Hover or press change on a caption button; repaints only on change.
fn set_chrome(h: HWND, f: impl FnOnce(&mut settings_ui::Chrome)) {
    let changed = with_win(|w| {
        let before = w.st.chrome;
        f(&mut w.st.chrome);
        w.st.chrome != before
    });
    if changed == Some(true) {
        app::invalidate(h);
    }
}

fn track_nc_leave(h: HWND) {
    if with_win(|w| std::mem::replace(&mut w.nc_tracking, true)) == Some(false) {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE | TME_NONCLIENT,
            hwndTrack: h,
            dwHoverTime: 0,
        };
        // SAFETY: valid struct pointing at our own window.
        unsafe {
            let _ = TrackMouseEvent(&mut tme);
        }
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: standard window procedure; all handles are our own.
    unsafe {
        match msg {
            WM_GETOBJECT => {
                if let Some(r) = aether_ui::uia::get_object(hwnd, wp, lp, || app::invalidate(hwnd)) {
                    return r;
                }
            }
            WM_PAINT => paint(hwnd),
            WM_ERASEBKGND => return LRESULT(1),
            WM_NCCALCSIZE if wp.0 != 0 => {
                // Keep the side and bottom resize frame; drop the caption and the top frame. A
                // maximized window overhangs the monitor by its frame, so inset it instead.
                let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
                let top = params.rgrc[0].top;
                let r = DefWindowProcW(hwnd, msg, wp, lp);
                params.rgrc[0].top = if maximized(hwnd) { top + frame_px(hwnd) } else { top };
                return r;
            }
            WM_NCHITTEST => {
                let hit = DefWindowProcW(hwnd, msg, wp, lp);
                if hit.0 as u32 != HTCLIENT {
                    return hit;
                }
                let p = screen_to_client(hwnd, lp);
                let s = scale(hwnd);
                let edge = (!maximized(hwnd)).then(|| frame_px(hwnd));
                let title = with_win(|w| w.title).unwrap_or_default();
                let code = nc_hit(&title, (p.x as f32 / s, p.y as f32 / s), p.y, edge);
                return LRESULT(code.unwrap_or(HTCLIENT) as isize);
            }
            WM_NCMOUSEMOVE => {
                let cap = caption_of(wp.0);
                set_chrome(hwnd, |c| {
                    c.hover = cap;
                    if c.pressed.is_some() && c.pressed != cap {
                        c.pressed = None;
                    }
                });
                track_nc_leave(hwnd);
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_NCMOUSELEAVE => {
                with_win(|w| w.nc_tracking = false);
                set_chrome(hwnd, |c| {
                    c.hover = None;
                    c.pressed = None;
                });
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if caption_of(wp.0).is_some() => {
                // Caption buttons are ours: no classic button tracking from DefWindowProc.
                let cap = caption_of(wp.0);
                set_chrome(hwnd, |c| c.pressed = cap);
            }
            WM_NCLBUTTONUP if caption_of(wp.0).is_some() => {
                let cap = caption_of(wp.0);
                let pressed = with_win(|w| std::mem::take(&mut w.st.chrome.pressed)).flatten();
                app::invalidate(hwnd);
                if pressed == cap {
                    let cmd = match cap {
                        Some(Caption::Minimize) => SC_MINIMIZE,
                        Some(Caption::Maximize) if maximized(hwnd) => SC_RESTORE,
                        Some(Caption::Maximize) => SC_MAXIMIZE,
                        _ => SC_CLOSE,
                    };
                    PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0)).ok();
                }
            }
            WM_SIZE => {
                let zoomed = wp.0 == SIZE_MAXIMIZED as usize;
                with_win(|w| {
                    w.st.popup = None;
                    w.st.chrome.maximized = zoomed;
                    w.st.chrome.hover = None;
                    w.st.chrome.pressed = None;
                    w.surface.reset();
                });
                app::invalidate(hwnd);
            }
            WM_GETMINMAXINFO => {
                let s = scale(hwnd);
                let info = &mut *(lp.0 as *mut MINMAXINFO);
                info.ptMinTrackSize.x = (MIN_SIZE.0 as f32 * s) as i32;
                info.ptMinTrackSize.y = (MIN_SIZE.1 as f32 * s) as i32;
            }
            WM_DPICHANGED => {
                let r = *(lp.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                with_win(|w| w.surface.reset());
                app::invalidate(hwnd);
            }
            WM_ACTIVATE => {
                if wp.0 & 0xFFFF == WA_INACTIVE as usize {
                    let keeps = |f: Field| matches!(f, Field::Search | Field::GameDir);
                    let editing = with_win(|w| w.st.focus.is_some_and(|f| !keeps(f)));
                    if editing == Some(true) {
                        blur();
                    }
                    with_win(|w| close_popup(&mut w.st));
                } else {
                    refresh_config();
                }
                app::invalidate(hwnd);
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_LBUTTONDOWN => mouse_down(hwnd, app::mouse_dip(lp, scale(hwnd)), false),
            WM_LBUTTONDBLCLK => mouse_down(hwnd, app::mouse_dip(lp, scale(hwnd)), true),
            WM_LBUTTONUP => mouse_up(hwnd, app::mouse_dip(lp, scale(hwnd))),
            WM_RBUTTONUP => {
                let p = app::mouse_dip(lp, scale(hwnd));
                if let Some(i) = row_under(p) {
                    open_menu(hwnd, i, p);
                } else if matches!(with_win(|w| hit_test(&w.hits, p)).flatten(), Some(Act::Display(_) | Act::BarOn(_) | Act::DockOn(_))) {
                    open_display_menu(hwnd);
                }
            }
            WM_MOUSEMOVE => mouse_move(hwnd, app::mouse_dip(lp, scale(hwnd))),
            WM_CAPTURECHANGED => capture_lost(hwnd),
            WM_MOUSELEAVE => {
                with_win(|w| {
                    w.tracking = false;
                    w.mouse = None;
                    w.hover = None;
                });
                app::invalidate(hwnd);
            }
            WM_MOUSEWHEEL => {
                let raw = (wp.0 >> 16) as u16 as i16;
                let notches = f32::from(raw) / WHEEL_DELTA as f32;
                scroll(-notches * WHEEL_STEP, Some(i32::from(raw)));
            }
            WM_KEYDOWN => key_down(hwnd, wp.0 as u16),
            WM_CHAR => type_char(wp.0 as u16),
            WM_TIMER if wp.0 == display_modes::TIMER => {
                with_win(|w| { if w.menu_spec == display_modes::MENU { w.menu.dismiss(); } });
                display_modes::finish(hwnd, false);
            }
            WM_TIMER if wp.0 == TIMER_GUARD => {
                revert_changes(true);
                // The preset countdown (reverted by the confirm session itself) also ticks here.
                sync_guard_timer();
                if crate::confirm::view().is_none() {
                    refresh_config();
                }
                app::invalidate(hwnd);
            }
            WM_TIMER if wp.0 == TIMER_FLING => fling(hwnd),
            WM_AETHER_FRAME => {
                let info = pacer::receive(wp.0, lp.0);
                on_frame(hwnd, info.dt);
            }
            WM_EXITSIZEMOVE => save_position(hwnd),
            WM_APP_SETTINGS => job_done(wp),
            WM_APP_SETTINGS_MENU => pump_menu(hwnd),
            WM_DESTROY => {
                display_modes::finish(hwnd, false);
                corner_overlay::close(false);
                blur();
                // Closing without confirming is not consent (appearance guard). A pending
                // desktop preset is not reverted here: its own Keep/Revert window keeps running (T10).
                revert_changes(false);
                app::stop_timer(hwnd, TIMER_GUARD);
                crate::frame::disarm_timer(hwnd, TIMER_FLING);
                with_win(|w| w.frames = None);
                SETTINGS_HWND.store(0, Ordering::Release);
            }
            WM_NCDESTROY => {
                release();
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{DesignTokens, ThemeName};

    fn labels(entries: &[MenuEntry]) -> Vec<(&str, bool)> {
        entries
            .iter()
            .map(|e| match e {
                MenuEntry::Action { label, disabled, .. } => (label.as_str(), *disabled),
                MenuEntry::Separator => ("-", true),
            })
            .collect()
    }

    #[test]
    fn keyboard_corner_picker_wraps_commits_and_returns_focus() {
        let mut st = SettingsState::default();
        st.go(schema::section_index("displays").unwrap());
        st.screens.push(appbar::MonitorInfo {
            monitor: appbar::Monitor {
                name: "test".into(), rect: RECT { right: 1920, bottom: 1080, ..Default::default() }, ..Default::default()
            }, ..Default::default()
        });
        let mut cfg = Config::default();
        cfg.hot_corners.enabled = true;
        let spec = schema::index_of("hot_corners.top_left").unwrap();
        st.kbd_focus = Some(Act::Open(spec));
        st.popup = Some((spec, 0.0));
        assert_eq!(popup_key(&mut st, &cfg, VK_UP), None);
        let picked = popup_key(&mut st, &cfg, VK_RETURN).unwrap();
        close_popup(&mut st);
        assert_eq!(st.kbd_focus, Some(Act::Open(spec)));
        assert!(displays::edit(&st, &mut cfg, picked));
        assert_eq!(cfg.hot_corners.overrides[0].actions[0], *schema::corner_choices().0.last().unwrap());
        assert_eq!(cfg.hot_corners.top_left, aether_types::CornerAction::None);
        st.popup = Some((spec, 0.0));
        assert_eq!(popup_key(&mut st, &cfg, VK_DOWN), None);
        assert_eq!(st.kbd_focus, Some(Act::Pick(spec, 0)));
        assert_eq!(popup_key(&mut st, &cfg, VK_ESCAPE), Some(Act::Dismiss));
        close_popup(&mut st);
        assert_eq!(st.kbd_focus, Some(Act::Open(spec)));
        assert_eq!(cfg.hot_corners.overrides[0].actions[0], *schema::corner_choices().0.last().unwrap());
    }

    #[test]
    fn row_menu_offers_reset_only_for_changed_values_and_nothing_for_actions() {
        let mut cfg = Config::default();
        let i = schema::index_of("opacity").unwrap();
        assert_eq!(
            labels(&menu_entries(&cfg, i)),
            [("Opacity", true), ("Reset to default", true), ("Copy value", false)]
        );
        cfg.opacity = 0.5;
        assert!(!labels(&menu_entries(&cfg, i))[1].1);
        assert!(schema::reset(&mut cfg, "opacity") && appearance::guarded_differs(&cfg, &{
            let mut c = cfg.clone();
            c.opacity = 0.5;
            c
        }));
        assert!(menu_entries(&cfg, schema::index_of("advanced.open_config").unwrap()).is_empty());
    }

    #[test]
    fn right_click_finds_the_row_beneath_a_control() {
        let hits = [
            (Rect::new(0.0, 0.0, 400.0, 44.0), Act::Row(3)),
            (Rect::new(340.0, 10.0, 38.0, 20.0), Act::Toggle(3)),
            (Rect::new(0.0, 44.0, 400.0, 44.0), Act::Row(4)),
        ];
        assert_eq!(row_at(&hits, (350.0, 20.0)), Some(3));
        assert_eq!(row_at(&hits, (10.0, 50.0)), Some(4));
        assert_eq!(row_at(&hits, (10.0, 100.0)), None);
    }

    #[test]
    fn caption_color_is_the_opaque_rail_color() {
        use aether_ui::dwm::colorref_over;
        assert_eq!(colorref_over(0x1122_33FF, 0).0, 0x33_2211);
        assert_eq!(colorref_over(0xFFFF_FF00, 0x1122_33FF).0, 0x33_2211);
        for t in ThemeName::all() {
            let p = t.palette();
            assert_ne!(colorref_over(p.bar_bg, p.panel_bg), colorref_over(p.text, p.panel_bg), "{t:?}");
        }
    }

    #[test]
    fn dock_edits_resync_the_hot_corner_poll() {
        let mut old = Config::default();
        old.hot_corners.enabled = false;
        let mut new = old.clone();
        new.dock.enabled = true;
        let e = Effects::between(&old, &new);
        assert!(e.dock && !e.hot_corners);
        assert!(needs_hot_corner_sync(&e), "auto-hide Dock edge reveal needs the poll armed");
        new = old.clone();
        new.dock.auto_hide = !old.dock.auto_hide;
        assert!(needs_hot_corner_sync(&Effects::between(&old, &new)));
        new = old.clone();
        new.hot_corners.enabled = true;
        assert!(needs_hot_corner_sync(&Effects::between(&old, &new)));
        assert!(!needs_hot_corner_sync(&Effects::default()));
        assert!(needs_hot_corner_sync(&Effects::ALL));
    }

    #[test]
    fn fade_in_veil_clears_and_the_window_spring_settles() {
        assert_eq!((veil_alpha(0.0), veil_alpha(1.0), veil_alpha(1.04)), (255, 0, 0));
        assert!(veil_alpha(0.5) > 100 && veil_alpha(0.5) < 155);
        let mut s = preset::WINDOW.spring(0.0);
        s.set(1.0);
        let frames = (0..120).take_while(|_| s.step(1.0 / 60.0)).count();
        assert!(frames < 60 && veil_alpha(s.value()) == 0, "{frames}");
    }

    #[test]
    fn retained_surface_by_default_with_an_opaque_escape_hatch() {
        assert!(!opaque_fallback(|_| None));
        assert!(opaque_fallback(|k| (k == "AETHER_OPAQUE_SETTINGS").then(|| "1".into())));
        assert!(opaque_fallback(|k| (k == "AETHER_OPAQUE_BAR").then(|| "1".into())));
        assert!(!opaque_fallback(|_| Some("0".into())));
        assert_eq!(render_region(Dirty::None), Some(RectPx::default()), "settled frames render nothing");
        assert_eq!(render_region(Dirty::Full), None);
        let r = RectPx::new(1, 2, 3, 4);
        assert_eq!(render_region(Dirty::Rect(r)), Some(r));
    }

    #[test]
    fn settled_settings_frames_render_nothing_and_a_hover_only_its_row() {
        let cfg = Config::default();
        let tokens = DesignTokens::from_config(&cfg);
        let measure = |t: &str, _: FontRole| t.len() as f32 * 7.0;
        let st = SettingsState::default();
        let size = (SIZE.0 as f32, SIZE.1 as f32);
        let cmds = |mouse| {
            settings_ui::build(&st, &cfg, tokens.clone(), size, mouse, &measure, Instant::now()).canvas.cmds
        };
        let mut diff = CmdDirty::default();
        assert_eq!(diff.diff(&cmds(None), size, 1.0), Dirty::Full);
        assert_eq!(diff.diff(&cmds(None), size, 1.0), Dirty::None, "idle repaint: 0 px rendered");
        let hits = settings_ui::build(&st, &cfg, tokens.clone(), size, None, &measure, Instant::now()).canvas.hits;
        let (r, _) = hits.iter().find(|h| matches!(h.1, Act::Section(1))).copied().unwrap();
        match diff.diff(&cmds(Some((r.x + 4.0, r.y + 4.0))), size, 1.0) {
            Dirty::Rect(d) => assert!(d.area() * 4 < i64::from(SIZE.0 * SIZE.1), "{d:?}"),
            other => panic!("hover should be a small dirty rect: {other:?}"),
        }
    }

    #[test]
    fn caption_hover_dirties_only_its_button_at_200_percent() {
        let cfg = Config::default();
        let tokens = DesignTokens::from_config(&cfg);
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let measure = |text: &str, role| gfx.measure(&tokens, text, role);
        let mut st = SettingsState::default();
        st.motion.set_animate(false);
        let mut diff = CmdDirty::default();
        let size = (880., 640.);
        let mut surface = RetainedSurface::default();
        let mut samples = Vec::new();
        for i in 0..200 {
            st.chrome.hover = [None, Some(Caption::Minimize), Some(Caption::Maximize), Some(Caption::Close)].get(i % 4).copied().flatten();
            let start = Instant::now();
            let frame = settings_ui::build(&st, &cfg, tokens.clone(), size, None, &measure, start);
            let dirty = diff.diff(&frame.canvas.cmds, size, 2.);
            if i > 0 {
                let Dirty::Rect(bounds) = dirty else { panic!("caption frame {i}: {dirty:?}") };
                assert!(bounds.area() < 1760 * 1280 / 16, "{bounds:?}");
            }
            surface.render(&gfx, (1760, 1280), 192, &tokens, tokens.palette.panel_bg, &frame.canvas.cmds, render_region(dirty)).unwrap();
            if i >= 10 { samples.push(start.elapsed()); }
        }
        samples.sort_unstable();
        let p99 = samples[samples.len() * 99 / 100];
        eprintln!("Settings 1760x1280 @200% caption hover p99 {p99:?}");
    }

    #[test]
    fn title_strip_maps_to_native_hit_codes() {
        let title = TitleBar::new(880.0, 1.0);
        let close = title.buttons[2].1;
        assert_eq!(nc_hit(&title, (close.x + 2.0, 10.0), 10, Some(8)), Some(HTCLOSE));
        assert_eq!(nc_hit(&title, (title.buttons[1].1.x + 2.0, 20.0), 20, Some(8)), Some(HTMAXBUTTON));
        assert_eq!(nc_hit(&title, (300.0, 3.0), 3, Some(8)), Some(HTTOP));
        assert_eq!(nc_hit(&title, (300.0, 3.0), 3, None), Some(HTCAPTION), "maximized: no top resize edge");
        assert_eq!(nc_hit(&title, (300.0, 20.0), 20, Some(8)), Some(HTCAPTION));
        assert_eq!(nc_hit(&title, (300.0, 60.0), 60, Some(8)), None);
        assert_eq!(caption_of(HTMAXBUTTON as usize), Some(Caption::Maximize));
        assert_eq!(caption_of(HTCAPTION as usize), None);
    }

    #[test]
    fn bar_notice_only_for_a_moved_default_center_and_reset_is_behind_a_menu() {
        let now = BarLayoutConfig::v51_default();
        assert!(notice_applies(&BarLayoutConfig::v5_0_default(), &now));
        assert!(notice_applies(&BarLayoutConfig::v4_default(), &now));
        assert!(!notice_applies(&now, &now), "nothing moved");
        let mut custom = now.clone();
        custom.modules[0].visible = !custom.modules[0].visible;
        assert!(!notice_applies(&BarLayoutConfig::v5_0_default(), &custom), "user edited the bar since");
        let menu = bar_menu_entries(&now);
        assert!(matches!(menu.last(), Some(MenuEntry::Action { danger: true, id: MENU_RESET_BAR, .. })));
        assert_eq!(menu.iter().filter(|e| matches!(e, MenuEntry::Action { danger: false, disabled: false, .. })).count(), 4);
    }

    #[test]
    fn paced_frames_unsubscribe_once_the_veil_and_motion_settle() {
        let mut win = Win::default();
        let mut veil = preset::WINDOW.spring(0.0);
        veil.set(1.0);
        win.veil = Some(veil);
        win.st.motion.set_animate(true);
        win.frames = Some(pacer::subscribe(HWND::default(), RateCap::FULL_REDRAW));
        WIN.with(|w| *w.borrow_mut() = Some(ManuallyDrop::new(win)));
        let mut n = 0;
        while with_win(|w| w.frames.is_some()) == Some(true) {
            on_frame(HWND::default(), 1.0 / 60.0);
            n += 1;
            assert!(n < 120, "settles within 2 s");
        }
        assert!(with_win(|w| w.veil.is_none()) == Some(true));
        release();
        crate::control_center::pop::test_util::assert_zero_subscribers();
    }

    #[test]
    fn only_quick_setup_cards_sink_when_pressed() {
        assert!(presses_card(Act::QuickPreset(PresetId::FullShell)));
        assert!(!presses_card(Act::Toggle(0)) && !presses_card(Act::Section(0)));
    }

    #[test]
    fn window_icon_is_a_full_bgra_buffer() {
        let px = crate::tray::icon_pixels();
        assert_eq!(px.len(), 32 * 32 * 4);
        assert!(px.chunks(4).any(|p| p[3] == 255) && px[3] == 0, "visible, with clear corners");
    }
}
