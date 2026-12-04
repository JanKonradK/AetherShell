//! Dedicated Settings & Customization window.
//!
//! Owned by the UI thread. As in [`app`], state is only ever *try*-borrowed through [`with_win`], and
//! calls that can re-enter a window procedure are made while nothing is borrowed. Motion (first-paint
//! veil, sidebar pill, section fade-through, smooth scroll, toggle thumbs) runs on paced frames
//! (`WM_AETHER_FRAME`) only while something moves; the one-second timer only runs during a
//! Keep/Revert countdown.
//!
//! It is a normal captioned window: a press on empty space starts the native move (with Snap), and
//! the position is remembered in `state.toml` (see [`crate::window_move`]).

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
    GetLastError, COLORREF, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, ClientToScreen, EndPaint, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::app::{self, with_app};
use crate::desktop_preset;
use crate::hub_window::track_leave;
use crate::cmd_dirty::CmdDirty;
use crate::settings_ui::sections::{Health, TrayHealth};
use crate::settings_ui::system::jobs::{self, Job};
use crate::settings_ui::system::{self, MenuKind, Pick, Step, SysAct, SysDrag, SysSlider};
use crate::settings_ui::{
    self, appearance, bar_composer, quick, schema, scrolled, Act, Disclosure, Drag, Effects, Field, Fix, Frame,
    SettingsState, TextSlot,
};
use crate::window_move::{SavedPos, WindowState};
use crate::worker::{WM_APP_SETTINGS, WM_APP_SETTINGS_MENU};
use crate::{appbar, overlay_window};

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
/// `menu_spec` of the Top bar "…" menu (not a setting row).
const BAR_MENU: usize = usize::MAX;
/// `menu_spec` of a System picker; its entries are `ActionId(SYS_MENU_BASE + i)` into `Win::sys_menu`.
const SYS_MENU: usize = usize::MAX - 1;
const SYS_MENU_BASE: u32 = 100;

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
    surface: Surface,
    /// Precision-touchpad deltas of the running gesture, for the fling when it goes quiet.
    fling: FlingTracker,
    last_wheel: Option<Instant>,
    st: SettingsState,
    hits: Vec<(Rect, Act)>,
    sliders: Vec<(usize, Rect)>,
    sys_sliders: Vec<(SysSlider, Rect)>,
    /// Choices of the open System picker menu, by entry.
    sys_menu: Vec<Pick>,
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

/// Win+I (`ShellChord::Settings`, `apps.settings_win_i`): opens Settings at System ▸ Display.
pub fn open_system() {
    open_section("system_display");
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
            app::notify("AetherShell", &format!("Could not open Settings: {e}"));
        }
    }
}

pub fn is_open() -> bool {
    SETTINGS_HWND.load(Ordering::Acquire) != 0
}

/// Shows configuration that was changed elsewhere.
pub fn refresh_config() {
    if !is_open() {
        return;
    }
    let modules = app::config().bar_layout.modules.len();
    with_win(|w| w.st.module = w.st.module.filter(|i| *i < modules));
    load_toml();
    sync_caption(hwnd());
    app::invalidate(hwnd());
}

pub fn hwnd() -> HWND {
    HWND(SETTINGS_HWND.load(Ordering::Acquire) as *mut _)
}

// ---- Window --------------------------------------------------------------------------------

const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 & !WS_MAXIMIZEBOX.0);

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
            w!("AetherShell Settings"),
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
        let (xor, and) = (icon_pixels(), [0u8; ICON_PX * ICON_PX / 8]);
        let n = ICON_PX as i32;
        // SAFETY: buffers match `n` x `n` at 32 bpp / 1 bpp.
        unsafe { CreateIcon(None, n, n, 1, 32, and.as_ptr(), xor.as_ptr()) }.ok().map(|i| i.0 as isize)
    });
    handle.map(|h| HICON(h as *mut _))
}

const ICON_PX: usize = 32;

/// Rounded-square frame with a chevron and crossbar, straight-alpha BGRA.
fn icon_pixels() -> Vec<u8> {
    let segment = |p: (f32, f32), a: (f32, f32), b: (f32, f32)| {
        let (v, w) = ((b.0 - a.0, b.1 - a.1), (p.0 - a.0, p.1 - a.1));
        let t = ((w.0 * v.0 + w.1 * v.1) / (v.0 * v.0 + v.1 * v.1)).clamp(0.0, 1.0);
        (w.0 - t * v.0).hypot(w.1 - t * v.1)
    };
    let mut px = Vec::with_capacity(ICON_PX * ICON_PX * 4);
    for i in 0..ICON_PX * ICON_PX {
        let p = ((i % ICON_PX) as f32, (i / ICON_PX) as f32);
        // 26 px frame with a 5 px radius.
        let q = ((p.0 - 15.5).abs() - 8.0, (p.1 - 15.5).abs() - 8.0);
        let edge = q.0.max(0.0).hypot(q.1.max(0.0)) + q.0.max(q.1).min(0.0) - 5.0;
        let frame = (1.6 - edge.abs()).clamp(0.0, 1.0);
        let glyph = [((15.5, 7.5), (9.5, 22.5)), ((15.5, 7.5), (21.5, 22.5)), ((11.8, 17.5), (19.2, 17.5))]
            .into_iter()
            .map(|(a, b)| segment(p, a, b))
            .fold(f32::INFINITY, f32::min);
        let glyph = (1.9 - glyph).clamp(0.0, 1.0);
        let alpha = frame.max(glyph).max((0.5 - edge).clamp(0.0, 1.0) * 0.18);
        let bgr = if glyph > frame * 0.8 { [0xF8, 0xBD, 0x38] } else { [0x75, 0xC2, 0xE2] };
        px.extend_from_slice(&bgr);
        px.push((alpha * 255.0).round() as u8);
    }
    px
}

/// Opaque `COLORREF` of `rgba` over `under`.
fn colorref(rgba: u32, under: u32) -> COLORREF {
    let (r, g, b, a) = ThemePalette::to_rgba_f32(rgba);
    let (ur, ug, ub, _) = ThemePalette::to_rgba_f32(under);
    let ch = |c: f32, u: f32| ((c * a + u * (1.0 - a)) * 255.0).round().clamp(0.0, 255.0) as u32;
    COLORREF(ch(r, ur) | ch(g, ug) << 8 | ch(b, ub) << 16)
}

/// Makes the title bar continue the rail.
fn sync_caption(h: HWND) {
    if h.is_invalid() {
        return;
    }
    let pal = app::config().theme.palette();
    let set = |attr: DWMWINDOWATTRIBUTE, color: COLORREF| {
        // SAFETY: own window and a local of the documented size; unsupported before Windows 11.
        unsafe {
            let _ = DwmSetWindowAttribute(h, attr, (&raw const color).cast(), std::mem::size_of::<COLORREF>() as u32);
        }
    };
    set(DWMWA_CAPTION_COLOR, colorref(pal.bar_bg, pal.panel_bg));
    set(DWMWA_TEXT_COLOR, colorref(pal.text, pal.panel_bg));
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
                w.st.scroll = scroll;
                frame = draw(w);
            }
            if let Some(slot) = frame.texts.iter().find(|t| w.st.focus == Some(t.field)) {
                w.st.edit_scroll = slot.scroll;
            }
            w.st.motion.scroll.set_max(frame.area.max_scroll());
            if let Some(target) = frame.rail_target {
                w.st.motion.rail.to(target);
                glide = w.st.motion.is_moving();
            }
            let Frame { canvas, sliders, texts, area, popup, sys_sliders, .. } = frame;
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
            w.sys_sliders = sys_sliders;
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
    if e.overlay {
        overlay_window::sync();
    }
    if e.clock {
        app::arm_clock();
    }
    if e.dock {
        app::sync_dock();
    }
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
    if with_win(|w| w.st.guard.is_active() || w.st.sys.guard.is_active()).unwrap_or(false) || preset {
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
        app::confirm_taskbar_change();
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
        // A typed Wi-Fi key never outlives its field.
        if w.st.focus == Some(Field::WifiKey) {
            w.st.edit.set("");
        }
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

fn job_done(wp: WPARAM) {
    let (toml, legacy, notice) = (TOML.lock().take(), LEGACY.lock().take(), NOTICE.lock().take());
    let (tray, bar_notice) = (TRAY.lock().take(), BAR_NOTICE.lock().take());
    let system = jobs::take();
    let had_system = !system.is_empty();
    with_win(|w| {
        let now = Instant::now();
        for done in system {
            if let Some(status) = w.st.sys.apply(done, now) {
                w.st.status = Some(status);
            }
        }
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
    if had_system {
        // A display change arms its own 15 s Keep/Revert.
        sync_guard_timer();
    }
    if wp.0 == RELOADED {
        refresh_config();
        apply(Effects::ALL);
    }
    app::invalidate(hwnd());
}

// ---- Actions -------------------------------------------------------------------------------

fn section_shown(h: HWND) {
    load_toml();
    refresh_section_data();
    app::invalidate(h);
}

/// Reads what the visible section shows about the live system: the Full Shell checklist (Desktop)
/// or the resolved center action and the migration notice (Top bar). Slow probes (tray UIA, the
/// backup file) run on threads and land through [`job_done`].
fn refresh_section_data() {
    if !is_open() {
        return;
    }
    let Some((section, searching)) = with_win(|w| (w.st.section, w.st.searching())) else { return };
    let id = schema::SECTIONS.get(section).map_or("", |s| s.id);
    let cfg = app::config();
    if let Some(page) = system::Page::of(id).filter(|_| !searching) {
        jobs::spawn_probe(page, SETTINGS_HWND.load(Ordering::Acquire), cfg.vpn.clone());
    }
    if id == "desktop" || id == "system_about" || searching {
        let tray = with_win(|w| w.st.health.as_ref().map(|h| h.tray)).flatten().unwrap_or_default();
        let health = Health { tray, ..probe_health(&cfg) };
        with_win(|w| w.st.health = Some(health));
        if cfg.desktop.taskbar_mode == aether_types::TaskbarMode::Replace && cfg.desktop.tray_uia {
            probe_tray();
        }
    }
    if id == "bar" || searching {
        let now = crate::quick_action::Engine::load().current(&cfg.bar_layout.quick_action);
        with_win(|w| w.st.quick_now = now);
        probe_bar_notice(cfg.bar_layout.clone());
    }
}

/// Quick, read-only checks of what Full Shell achieved (never the config bools).
fn probe_health(cfg: &Config) -> Health {
    let trays = taskbars();
    let total = appbar::enumerate().len().max(1);
    let bar = app::windows().bar;
    // SAFETY: visibility query of our own bar window.
    let bars = usize::from(!bar.is_invalid() && unsafe { IsWindowVisible(bar).as_bool() });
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

fn act(a: Act) {
    if a != button("advanced.reimport") {
        with_win(|w| w.st.confirm_reimport = false);
    }
    match a {
        Act::Section(i) => go(i),
        Act::ClearSearch => {
            with_win(|w| {
                w.st.search.set("");
                w.st.set_scroll(0.0);
            });
        }
        Act::Open(i) => {
            with_win(|w| w.st.popup = Some((i, 0.0)));
        }
        Act::Dismiss => {
            with_win(|w| w.st.popup = None);
        }
        Act::Pick(i, _) if Some(i) == schema::index_of("bar.layout_preset") => {
            with_win(|w| w.st.popup = None);
            change_layout(|c| settings_ui::edit(a, c));
        }
        Act::Pick(..) => {
            with_win(|w| w.st.popup = None);
            commit(|c| settings_ui::edit(a, c));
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
        Act::Sys(s) => sys_act(s),
        Act::Toggle(_) | Act::Visible(_) => {
            let before = toggle_on(a);
            commit(|c| settings_ui::edit(a, c));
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
        Act::Focus(_) | Act::Slider(_) | Act::Thumb | Act::Row(_) => {}
        _ => {
            commit(|c| settings_ui::edit(a, c));
        }
    }
    app::invalidate(hwnd());
}

/// Current value of a toggle action.
fn toggle_on(a: Act) -> Option<bool> {
    let cfg = app::config();
    match a {
        Act::Toggle(i) => match schema::get(&cfg, schema::SPECS.get(i)?.id) {
            Some(SettingValue::Bool(b)) => Some(b),
            _ => None,
        },
        Act::Visible(i) => cfg.bar_layout.modules.get(i).map(|m| m.visible),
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
        "bar.layout" => go(schema::section_index("bar").unwrap_or(0)),
        // Search results reach the reset too, but only through the same confirmation.
        "bar.reset" => {
            go(schema::section_index("bar").unwrap_or(0));
            with_win(|w| w.st.confirm_reset_bar = true);
        }
        "bar.clear_usage" => clear_usage(),
        "gaming.extra_game_dirs" => go(schema::section_index("gaming").unwrap_or(0)),
        "launcher.quicklinks" | "launcher.snippets" | "advanced.open_config" => app::open_config(),
        "advanced.reimport" => reimport_legacy(),
        // System rows found by search open their page.
        id if id.starts_with("system.") => {
            let section = schema::SPECS.iter().find(|s| s.id == id).and_then(|s| schema::section_index(s.section));
            go(section.unwrap_or(0));
        }
        id => {
            if let Some(p) = quick::of_spec(id) {
                go(schema::section_index("quick").unwrap_or(0));
                quick_preset(p);
            }
        }
    }
}

// ---- System pages --------------------------------------------------------------------------

/// A System target: resolved against the last probe, then run (jobs on threads, never here).
fn sys_act(a: SysAct) {
    let Some(step) = with_win(|w| system::plan(&mut w.st, a)) else { return };
    match step {
        Step::Redraw => {}
        Step::Menu(kind) => open_sys_menu(hwnd(), kind),
        Step::Job(job) => spawn_sys(job),
        Step::Focus(f) => {
            with_win(|w| w.st.focus = Some(f));
        }
        Step::Open(uri) => app::open_target(uri.to_string()),
        Step::RestoreDisplay => restore_display(),
        Step::Browse => spawn_sys(Job::Browse(SETTINGS_HWND.load(Ordering::Acquire))),
        Step::Status(text, ok) => {
            with_win(|w| w.st.status = Some((text, ok)));
        }
    }
    app::invalidate(hwnd());
}

fn spawn_sys(job: Job) {
    jobs::spawn_job(job, SETTINGS_HWND.load(Ordering::Acquire), app::config().vpn.clone());
}

/// Display Revert (button, Esc, timeout or closing the window): puts the snapshot back.
fn restore_display() {
    if let Some(snapshot) = with_win(|w| w.st.sys.guard.take()).flatten() {
        spawn_sys(Job::DisplayRestore(snapshot));
    }
    sync_guard_timer();
}

/// Native picker menu of a System row, under its trigger.
fn open_sys_menu(h: HWND, kind: MenuKind) {
    let target = Act::Sys(SysAct::Menu(kind));
    let found = with_win(|w| {
        let anchor = w.hits.iter().rev().find(|x| x.1 == target).map(|x| x.0)?;
        Some((anchor, system::menu(&w.st.sys, kind)))
    })
    .flatten();
    let Some((r, items)) = found else { return };
    let mut picks = Vec::new();
    let entries: Vec<MenuEntry> = items
        .into_iter()
        .map(|m| match m.pick {
            None => MenuEntry::info(m.label),
            Some(p) => {
                picks.push(p);
                MenuEntry::Action {
                    id: ActionId(SYS_MENU_BASE + picks.len() as u32 - 1),
                    label: m.label,
                    shortcut: None,
                    icon: m.checked.then_some('\u{E73E}'),
                    danger: m.danger,
                    disabled: false,
                }
            }
        })
        .collect();
    if picks.is_empty() {
        return;
    }
    with_win(|w| w.sys_menu = picks);
    show_menu(h, entries, SYS_MENU, (r.x, r.bottom()));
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
    let hit = with_win(|w| hit_test(&w.hits, p)).flatten();
    let field = match hit {
        Some(Act::Focus(f)) => Some(f),
        // The button acts on the field's text, so the field stays focused.
        Some(Act::GameDirs(ListAction::Add) | Act::Sys(SysAct::WifiSubmit)) => with_win(|w| w.st.focus).flatten(),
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
        Some(Act::Sys(SysAct::Slider(k))) => {
            with_win(|w| {
                if let Some((_, track)) = w.sys_sliders.iter().find(|s| s.0 == k) {
                    let value = w.st.sys.slider_value(k).unwrap_or_default();
                    let mut drag = SysDrag { slider: k, track: *track, value };
                    drag.follow(p.0);
                    w.st.sys.drag = Some(drag);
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
        if let Some(d) = &mut w.st.drag {
            return d.follow(p.0);
        }
        if let Some(d) = &mut w.st.sys.drag {
            return d.follow(p.0);
        }
        if let (Some(grab), Some(area)) = (w.thumb, w.area) {
            let next = area.scroll_for_thumb_y(&tokens, p.1 - grab);
            let moved = w.st.scroll != next;
            w.st.set_scroll(next);
            return moved;
        }
        let hover = hit_test(&w.hits, p);
        std::mem::replace(&mut w.hover, hover) != hover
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
    let sys_job = with_win(|w| {
        let d = w.st.sys.drag.take()?;
        system::slider_job(&w.st.sys, d.slider, d.value)
    })
    .flatten();
    if let Some(job) = sys_job {
        spawn_sys(job);
    }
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
        w.st.drag.take().is_some() | w.st.sys.drag.take().is_some() | w.thumb.take().is_some()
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
        if w.st.drag.is_some() || w.st.sys.drag.is_some() || w.thumb.is_some() {
            return false;
        }
        if let (Some((i, s)), Some((view, content))) = (w.st.popup, w.popup) {
            w.st.popup = Some((i, scrolled(s, delta, content, view)));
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
    let entries = menu_entries(&app::config(), spec);
    show_menu(h, entries, spec, p);
}

/// The Top bar "…" menu: the bar reset lives here, behind an inline confirmation.
fn bar_menu_entries() -> Vec<MenuEntry> {
    vec![MenuEntry::Action {
        id: MENU_RESET_BAR,
        label: "Reset bar layout\u{2026}".into(),
        shortcut: None,
        icon: None,
        danger: true,
        disabled: false,
    }]
}

fn open_bar_menu(h: HWND) {
    let anchor = with_win(|w| w.hits.iter().find(|x| x.1 == Act::BarMore).map(|x| x.0)).flatten();
    let Some(r) = anchor else { return };
    show_menu(h, bar_menu_entries(), BAR_MENU, (r.x, r.bottom()));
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
    let row = with_win(|w| {
        let rect = |i| w.hits.iter().find(|x| x.1 == Act::Row(i)).map(|x| (i, x.0));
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
    match (outcome, schema::SPECS.get(spec).map(|s| s.id)) {
        (Some(MenuOutcome::Activated(ActionId(n))), _) if spec == SYS_MENU => {
            let pick = with_win(|w| w.sys_menu.get(n.wrapping_sub(SYS_MENU_BASE) as usize).copied()).flatten();
            if let Some(p) = pick {
                sys_act(SysAct::Pick(p));
            }
        }
        (Some(MenuOutcome::Activated(MENU_RESET_BAR)), _) if spec == BAR_MENU => {
            with_win(|w| w.st.confirm_reset_bar = true);
            app::invalidate(h);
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
        if w.st.focus == Some(Field::AppFilter) {
            w.st.sys.app_filter = w.st.edit.text().to_string();
        }
    });
    app::invalidate(hwnd());
}

/// Backs out one level: popup, field, search, then the window itself.
fn escape(h: HWND) {
    // A display change waiting for Keep is reverted first (Esc is not consent).
    if with_win(|w| w.st.sys.guard.is_active()) == Some(true) {
        restore_display();
        return app::invalidate(h);
    }
    let close = with_win(|w| {
        let st = &mut w.st;
        if st.popup.take().is_some() {
        } else if st.focus == Some(Field::WifiKey) {
            st.edit.set("");
            st.focus = None;
            st.sys.key_for = None;
        } else if st.focus.is_some_and(|f| f != Field::Search) {
            st.focus = None;
        } else if st.searching() {
            st.search.set("");
            st.set_scroll(0.0);
        } else if st.confirm_reset_bar {
            st.confirm_reset_bar = false;
        } else if st.sys.confirm.take().is_some() || st.sys.key_for.take().is_some() {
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

fn key_down(h: HWND, vk: u16) {
    // SAFETY: key state query.
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    let (ctrl, shift) = (down(VK_CONTROL), down(VK_SHIFT));
    // AltGr arrives as Ctrl+Alt and must keep typing characters.
    let ctrl = ctrl && !down(VK_MENU);
    let key = VIRTUAL_KEY(vk);
    match key {
        VK_ESCAPE => return escape(h),
        VK_TAB if ctrl => {
            let n = schema::SECTIONS.len();
            let now = with_win(|w| w.st.section).unwrap_or(0);
            return go((now + if shift { n - 1 } else { 1 }) % n);
        }
        VK_F if ctrl => {
            blur();
            with_win(|w| {
                w.st.focus = Some(Field::Search);
                w.st.search.select_all();
            });
            return app::invalidate(h);
        }
        VK_APPS => return open_menu_from_keyboard(h),
        VK_K if ctrl => return open_menu_from_keyboard(h),
        VK_PRIOR => return scroll_by(-400.0),
        VK_NEXT => return scroll_by(400.0),
        VK_RETURN => {
            return match with_win(|w| w.st.focus).flatten() {
                Some(Field::GameDir) => add_game_dir(),
                Some(Field::WifiKey) => sys_act(SysAct::WifiSubmit),
                Some(Field::Search | Field::AppFilter) | None => {}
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

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: standard window procedure; all handles are our own.
    unsafe {
        match msg {
            WM_PAINT => paint(hwnd),
            WM_ERASEBKGND => return LRESULT(1),
            WM_SIZE => {
                with_win(|w| {
                    w.st.popup = None;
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
                    // The key and filter fields keep focus (and text) while the user looks elsewhere.
                    let keeps = |f: Field| matches!(f, Field::Search | Field::GameDir | Field::WifiKey | Field::AppFilter);
                    let editing = with_win(|w| w.st.focus.is_some_and(|f| !keeps(f)));
                    if editing == Some(true) {
                        blur();
                    }
                    with_win(|w| w.st.popup = None);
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
            WM_TIMER if wp.0 == TIMER_GUARD => {
                revert_changes(true);
                if with_win(|w| w.st.sys.guard.expired(Instant::now())) == Some(true) {
                    restore_display();
                }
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
                blur();
                // Closing without confirming is not consent (appearance / Display guard). A pending
                // desktop preset is not reverted here: its own Keep/Revert window keeps running (T10).
                revert_changes(false);
                restore_display();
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
        assert_eq!(colorref(0x1122_33FF, 0), COLORREF(0x33_2211));
        assert_eq!(colorref(0xFFFF_FF00, 0x1122_33FF), COLORREF(0x33_2211));
        for t in ThemeName::all() {
            let p = t.palette();
            assert_ne!(colorref(p.bar_bg, p.panel_bg), colorref(p.text, p.panel_bg), "{t:?}");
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
    fn bar_notice_only_for_a_moved_default_center_and_reset_is_behind_a_menu() {
        let now = BarLayoutConfig::v51_default();
        assert!(notice_applies(&BarLayoutConfig::v5_0_default(), &now));
        assert!(notice_applies(&BarLayoutConfig::v4_default(), &now));
        assert!(!notice_applies(&now, &now), "nothing moved");
        let mut custom = now.clone();
        custom.modules[0].visible = !custom.modules[0].visible;
        assert!(!notice_applies(&BarLayoutConfig::v5_0_default(), &custom), "user edited the bar since");
        assert!(matches!(&bar_menu_entries()[..], [MenuEntry::Action { danger: true, id: MENU_RESET_BAR, .. }]));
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
        let px = icon_pixels();
        assert_eq!(px.len(), ICON_PX * ICON_PX * 4);
        assert!(px.chunks(4).any(|p| p[3] == 255) && px[3] == 0, "visible, with clear corners");
    }
}
