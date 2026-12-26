//! The Dock window: lifecycle (show / hide / auto-hide / AppBar reservation), the worker-cached
//! window model fed by persistent WinEvents, paced frames, dirty-rect painting and the actions
//! behind clicks and menus. Pure pieces live in `state`, `layout`, `render`, `menu`, `drag` and
//! `drop`; pointer and keyboard routing in `input`; window cards in `stacks`.
//!
//! One fixed-capacity layered canvas holds the body, its baked 9-slice shadow, the tiles and the
//! gliding label pill. The reveal slides that committed frame with `LayeredSurface::transform`
//! (no redraw); content motion re-renders only the tiles whose signature changed.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use aether_types::{DesignTokens, DockAppItem, DockPosition, LauncherMode, ThemePalette};
use aether_ui::icons::{self as ui_icons, IconStore, Slot, FAILED_RETRY};
use aether_ui::motion::{preset, Motion, Preset, SelectionPill, SlotSprings, Spring, SurfaceReveal, MAX_DT};
use aether_ui::overlay::menu::{ContextMenuHost, MenuOutcome, MenuState};
use aether_ui::pacer::{FrameInfo, RateCap};
use aether_ui::present::{Frame, LayeredSurface, LivePatch, RectPx};
use aether_ui::scene::{Cmd, FontRole, Rect};
use aether_ui::shadow::BakedShadow;
use aether_ui::{Joint, Side};
use parking_lot::Mutex;
use windows::core::{s, w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{
    SHAppBarMessage, SHChangeNotification_Lock, SHChangeNotification_Unlock, ShellExecuteW, ABE_BOTTOM, ABE_LEFT, ABE_RIGHT,
    ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use aether_system::windows_ctl::{self, MruTracker};

use super::activity::{self, Sound};
use super::drop::{self as dock_drop, DropAction, SpringLoad, ZoneTarget};
use super::icons as dock_icons;
use super::input::{self, KbSession};
use super::placement;
use super::layout::{self, DockGeom, Screen, LABEL_H, LABEL_PAD_X};
use super::menu::{self, DockMenu, DockMenuAction};
use super::ring::{self, Look, Rings};
use super::render::{self, LabelView, TileArt, TileView, GLYPH_APPS, GLYPH_MORE, GLYPH_TRASH};

mod actions;
mod chrome;
mod model;
#[cfg(test)]
pub(crate) mod tests;

pub use actions::*;
pub use chrome::*;
pub use model::*;

use super::stacks::{self, Popover};
#[cfg(test)]
use super::state::build_groups;
use super::state::{configured_groups, build_tiles, digit_of, nth_app, CycleRing, DockGroup, Launching, Tile, TileKey};
use super::drag::DragState;
use super::web;
use crate::app;
use crate::appbar::{self, Monitor};
use crate::autohide::{self, AutoHide, Fg, Signal, Verdict};
use crate::frame::{self, Client};
use crate::msg::WM_DOCK_APPBAR;
use crate::folders::Folder;
use crate::msg::{
    WM_APP_DOCK_EVENT, WM_APP_DOCK_ICONS, WM_APP_DOCK_MENU, WM_APP_DOCK_REVEAL, WM_APP_RECYCLE_CHANGED, WM_DOCK_RECYCLE,
    WM_DOCK_AUDIO, WM_DOCK_WINDOWS,
};

/// `WM_APP_DOCK_EVENT` kinds (`wParam`).
const EV_WINDOWS: usize = 0;
const EV_FOREGROUND: usize = 1;
const EV_CAPTURE: usize = 2;
const EV_TITLES: usize = 3;

// One-shot timers (delays, never animation frames).
const TIMER_REFRESH: usize = 0xD0C1;
const TIMER_AUTOHIDE: usize = 0xD0C2;
const TIMER_LABEL: usize = 0xD0C3;
const TIMER_ICON: usize = 0xD0C4;
/// Polls the OLE drop session while a foreign drag may be over the Dock.
const TIMER_DRAGWATCH: usize = 0xD0C5;
/// Hover delay before opening a running app's Window Preview Card (`!pure_macos`).
const TIMER_PREVIEW: usize = 0xD0C6;

/// Re-home to the focused app's display once focus has settled there.
const TIMER_FOLLOW: usize = 0xD0C7;
/// Title changes are batched (an app may animate its title many times a second).
const TIMER_TITLES: usize = 0xD0C8;
/// Which apps play sound.
const TIMER_SOUND: usize = 0xD0C9;
/// Drops the Win+1..9 numbers if Win went up unheard.
const TIMER_NUMBERS: usize = 0xD0CA;
/// One step of the active app's turning ring.
const TIMER_RING: usize = 0xD0CB;
const NUMBERS_MS: u32 = 300;
const REFRESH_MS: u32 = 60;
const TITLES_MS: u32 = 700;
/// Long enough to ignore windows that take focus in passing (Alt+Tab, splash screens).
const FOLLOW_MS: u32 = 250;
const DRAGWATCH_MS: u32 = 100;
/// Dwell before the window list opens; a pointer crossing the Dock never reaches it.
const PREVIEW_DELAY_MS: u32 = 850;
/// The label pill appears after this hover delay; within `LABEL_WARM` of the last one it
/// follows the pointer at once.
const LABEL_DELAY_MS: u32 = 400;
/// Cold delay while inline labels already name the tiles.
const LABEL_DELAY_INLINE_MS: u32 = 600;
const LABEL_WARM: Duration = Duration::from_millis(500);
/// A pending icon shows a placeholder this long before falling back to a monogram.
const ICON_TIMEOUT: Duration = Duration::from_millis(250);
/// Upward velocity (DIP/s) of the single launch / capture bounce.
const BOUNCE_KICK: f32 = 180.0;
/// One clean hop, no visible second bounce.
const HOP: Preset = preset::POP;
/// Hover release: gone in ~100 ms, so a sweep leaves no trail of lifted tiles.
const HOVER_OUT: Preset = Preset::new(40.0, 1.0);

// Motion channels per tile.
pub(super) const CH_HOVER: u8 = 0;
pub(super) const CH_PRESS: u8 = 1;
const CH_BOUNCE: u8 = 2;
/// `1` while the app is in front: its ring turns.
const CH_RING: u8 = 3;

const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_CAPTURESTART: u32 = 0x0008;
const EVENT_SYSTEM_CAPTUREEND: u32 = 0x0009;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
const EVENT_OBJECT_DESTROY: u32 = 0x8001;
const EVENT_OBJECT_HIDE: u32 = 0x8003;
const EVENT_OBJECT_NAMECHANGE: u32 = 0x800C;
const EVENT_OBJECT_CLOAKED: u32 = 0x8017;
const EVENT_OBJECT_UNCLOAKED: u32 = 0x8018;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
const ABN_POSCHANGED: u32 = 1;
const ABN_FULLSCREENAPP: u32 = 2;

static DOCK_HWND: AtomicIsize = AtomicIsize::new(0);
static WINDOWS_PENDING: AtomicBool = AtomicBool::new(false);
static WINDOWS_DIRTY: AtomicBool = AtomicBool::new(false);
static EVENT_PENDING: AtomicBool = AtomicBool::new(false);
static TITLES_PENDING: AtomicBool = AtomicBool::new(false);
static FRAMES_ON: AtomicBool = AtomicBool::new(false);
/// Latest worker enumeration (taken by the UI thread on `WM_DOCK_WINDOWS`).
static WINDOW_CACHE: OnceLock<Mutex<Option<Vec<DockAppItem>>>> = OnceLock::new();

fn window_cache() -> &'static Mutex<Option<Vec<DockAppItem>>> {
    WINDOW_CACHE.get_or_init(|| Mutex::new(None))
}

/// What the worker last found out about `hwnd` (program, icon, app id); any thread.
pub(crate) fn known_window(hwnd: isize) -> Option<DockAppItem> {
    window_cache().lock().as_ref()?.iter().find(|i| i.hwnd == hwnd).cloned()
}

/// The gliding label pill.
#[derive(Default)]
pub(super) struct LabelState {
    pub key: Option<TileKey>,
    pub text: Arc<str>,
    pub pill: SelectionPill,
    pub fade: Spring,
    /// Last time a label was visible (warm window).
    pub last_shown: Option<Instant>,
    /// Waiting for the cold delay on this tile.
    pub pending: Option<TileKey>,
}

/// Paint signatures for dirty-rect presents, plus buffers reused across frames.
#[derive(Default)]
struct PaintCache {
    statics: u64,
    tiles: HashMap<TileKey, (u64, Rect)>,
    /// Next frame's signatures (swapped with `tiles`, so neither map reallocates).
    next: HashMap<TileKey, (u64, Rect)>,
    label: Option<(u64, Rect)>,
    full: bool,
    /// Per-tile hover amounts (magnification input), reused.
    hover: Vec<f32>,
    /// Baked shadow commands for `(body, radius px, dpi)`.
    shadow_cmds: Option<((i32, i32, i32, i32), i32, u32, Arc<[Cmd]>)>,
}

/// Everything the Dock owns (UI thread only).
pub(super) struct DockState {
    pub hwnd: HWND,
    layered: LayeredSurface,
    pub icons: IconStore,
    icon_since: HashMap<String, Instant>,
    pub reveal: SurfaceReveal,
    pub visible: bool,
    pub monitor: Monitor,
    /// Stable id of the display the Dock was last shown on (GDI names are renumbered).
    home: String,
    /// Reserved AppBar strip (locked Dock).
    reserved: Option<RECT>,
    appbar: bool,
    /// Shared snapshot: paint clones the `Arc`, never the groups.
    pub groups: Arc<Vec<DockGroup>>,
    /// Stable first-seen horizontal order of unpinned running apps (`app_id`s).
    pub open_order: Vec<String>,
    pub geom: Option<Arc<DockGeom>>,
    /// Presented canvas origin (screen px, including the reveal offset).
    pub origin: (i32, i32),
    cap: usize,
    pos: Option<DockPosition>,
    pub hits: Vec<(Rect, TileKey)>,
    pub hover: Option<TileKey>,
    /// Running app tile waiting for the hover preview delay.
    preview_pending: Option<TileKey>,
    pub pressed: Option<(TileKey, POINT)>,
    pub tracking: bool,
    pub motion: Motion<(TileKey, u8)>,
    pub slots: SlotSprings<TileKey>,
    pub label: LabelState,
    /// The folders of the folder tiles.
    folders: Vec<Folder>,
    /// Captures and downloads since their folder was last open.
    unseen: HashMap<TileKey, u32>,
    trash_items: u64,
    /// Unread counts and sound marks of the app tiles (`dock.activity`).
    unread: HashMap<TileKey, u32>,
    sound: HashMap<TileKey, Sound>,
    /// Win is held: tiles carry the digit that opens them.
    numbers: bool,
    /// Wheel movement short of a whole notch.
    pub wheel: i32,
    pub pop: Popover,
    menu: DockMenu,
    menu_open: bool,
    pub policy: AutoHide,
    launching: Launching,
    pub cycle: CycleRing,
    flash: Vec<TileKey>,
    rings: Rings,
    /// How long the active ring has turned; it rests where it stopped.
    turned: Duration,
    /// Last step of the turning ring, `None` while it rests.
    turning: Option<Instant>,
    pub drag: Option<DragState>,
    drop_hover: Option<TileKey>,
    spring: SpringLoad,
    drop_targets: Vec<ZoneTarget>,
    pub kb: Option<KbSession>,
    fs_hidden: bool,
    paint_cache: PaintCache,
    /// [`web::changes`] the tiles were built from.
    web_seen: u64,
    shadow: Option<(i32, u32, BakedShadow)>,
    /// The frame on screen, and its split around the turning ring once a step needed it.
    drawn: Vec<Cmd>,
    split: Option<(u64, LivePatch)>,
    holds: u32,
    recycle: Option<aether_system::recycle::RecycleWatch>,
    hooks: Vec<HWINEVENTHOOK>,
}

impl Default for DockState {
    fn default() -> Self {
        Self {
            hwnd: HWND::default(),
            layered: LayeredSurface::default(),
            icons: IconStore::new(),
            icon_since: HashMap::new(),
            reveal: SurfaceReveal::default(),
            visible: false,
            monitor: Monitor::default(),
            home: String::new(),
            reserved: None,
            appbar: false,
            groups: Arc::default(),
            open_order: Vec::new(),
            geom: None,
            origin: (0, 0),
            cap: 0,
            pos: None,
            hits: Vec::new(),
            hover: None,
            preview_pending: None,
            pressed: None,
            tracking: false,
            motion: Motion::new(),
            slots: SlotSprings::default(),
            label: LabelState::default(),
            folders: Vec::new(),
            unseen: HashMap::new(),
            trash_items: 0,
            unread: HashMap::new(),
            sound: HashMap::new(),
            numbers: false,
            wheel: 0,
            pop: Popover::default(),
            menu: DockMenu::default(),
            menu_open: false,
            policy: AutoHide::for_dock(true),
            launching: Launching::default(),
            cycle: CycleRing::default(),
            flash: Vec::new(),
            rings: Rings::default(),
            turned: Duration::ZERO,
            turning: None,
            drag: None,
            drop_hover: None,
            spring: SpringLoad::default(),
            drop_targets: Vec::new(),
            kb: None,
            fs_hidden: false,
            paint_cache: PaintCache::default(),
            web_seen: 0,
            shadow: None,
            drawn: Vec::new(),
            split: None,
            holds: 0,
            recycle: None,
            hooks: Vec::new(),
        }
    }
}

impl DockState {
    fn folder(&self, id: u64) -> Option<&Folder> {
        self.folders.iter().find(|f| f.id() == id)
    }

    pub fn group(&self, key: TileKey) -> Option<&DockGroup> {
        self.groups.iter().find(|g| g.key() == key)
    }

    /// Updates `open_order` to preserve first-seen positions of active unpinned apps while pruning
    /// exited ones and appending newly launched apps at the right end.
    fn sync_open_order(&mut self, groups: &[DockGroup]) {
        let live: Vec<&str> = groups.iter().filter(|g| !g.pinned && g.is_running()).map(|g| g.app_id.as_str()).collect();
        self.open_order.retain(|id| live.iter().any(|l| *l == id.as_str()));
        for id in live {
            if !self.open_order.iter().any(|cur| cur == id) {
                self.open_order.push(id.to_string());
            }
        }
    }
}

/// Per-window input, painting and popup state. Only the first host owns WinEvent
/// hooks, the recycle watch and the worker notification HWND.
#[derive(Default)]
pub(super) struct DockHost {
    hwnd: Cell<HWND>,
    pub pop: Cell<HWND>,
    menu_hwnd: Cell<isize>,
    menu: RefCell<ContextMenuHost>,
    state: RefCell<DockState>,
    frames: Cell<bool>,
    pub keyboard: Cell<bool>,
    /// The flush strip on screen, readable while `state` is borrowed.
    strip: Cell<Option<Strip>>,
}

/// A side Dock that is one sheet with the bar on `monitor`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Strip {
    pub monitor: RECT,
    pub side: Side,
    /// Width in DIPs.
    pub thick: f32,
}

thread_local! {
    static PRIMARY: Rc<DockHost> = Rc::default();
    static EXTRA: RefCell<Vec<Rc<DockHost>>> = const { RefCell::new(Vec::new()) };
    static CURRENT: RefCell<Rc<DockHost>> = RefCell::new(PRIMARY.with(Rc::clone));
    static MRU: RefCell<MruTracker> = RefCell::new(MruTracker::default());
}

pub(super) fn host() -> Rc<DockHost> {
    CURRENT.with(|h| h.borrow().clone())
}

fn primary() -> bool {
    PRIMARY.with(|p| Rc::ptr_eq(p, &host()))
}

/// Scope nested Win32 callbacks to the receiving window. Never hold the registry
/// borrowed across an AppBar call, DestroyWindow, or a synchronous paint.
fn scoped<R>(h: &Rc<DockHost>, f: impl FnOnce() -> R) -> R {
    struct Restore(Rc<DockHost>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.with(|c| c.replace(self.0.clone()));
        }
    }
    let _guard = Restore(CURRENT.with(|c| c.replace(h.clone())));
    f()
}

fn hosts() -> Vec<Rc<DockHost>> {
    let mut list = vec![PRIMARY.with(Rc::clone)];
    EXTRA.with(|v| list.extend(v.borrow().iter().cloned()));
    list
}

fn each(f: impl Fn()) {
    for h in hosts() {
        scoped(&h, &f);
    }
}

pub(super) fn for_window<R>(hwnd: HWND, f: impl FnOnce() -> R) -> R {
    let owns = |h: &DockHost| h.hwnd.get() == hwnd || h.pop.get() == hwnd;
    if owns(&host()) {
        return f();
    }
    if let Some(h) = hosts().into_iter().find(|h| owns(h)) {
        return scoped(&h, f);
    }
    // Messages sent synchronously inside CreateWindowExW, before it returns the handle.
    f()
}

pub(super) fn with_dock<R>(f: impl FnOnce(&mut DockState) -> R) -> Option<R> {
    host().state.try_borrow_mut().ok().map(|mut s| f(&mut s))
}

pub(crate) fn dock_hwnd() -> HWND {
    host().hwnd.get()
}

/// Motion on: app animations and the system's reduced-motion switch.
pub(super) fn animate() -> bool {
    app::animations() && aether_ui::motion::enabled()
}

/// The side Dock that is part of the frame on the display at `monitor`.
pub fn strip_on(monitor: RECT) -> Option<Strip> {
    hosts().iter().filter_map(|h| h.strip.get()).find(|s| s.monitor == monitor)
}

pub fn side_on(monitor: RECT) -> Option<Side> {
    strip_on(monitor).map(|s| s.side)
}

/// Tells the bar about the strip: it puts Snow over it.
fn publish_strip() {
    let now = with_dock(|s| {
        let g = s.geom.as_ref().filter(|g| s.visible && g.flush)?;
        let side = if g.pos == DockPosition::Right { Side::Right } else { Side::Left };
        Some(Strip { monitor: s.monitor.rect, side, thick: g.thick })
    });
    let h = host();
    if now.is_some_and(|now| h.strip.replace(now) != now) {
        app::invalidate_bars();
    }
}

/// A bar appeared, moved or went away: the corner it shares with the Dock and Snow follow.
pub fn on_bars_changed() {
    each(|| {
        if is_visible() {
            relayout();
            paint();
        }
    });
}

// ---- Lifecycle -------------------------------------------------------------------------------

pub fn create() -> windows::core::Result<HWND> {
    // SAFETY: registers and creates the hidden no-activate layered Dock once on the UI thread.
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("AetherShellDock");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            class,
            w!("AetherShell Dock"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst.into()),
            None,
        )?;
        crate::d2d::apply_dwm_style(hwnd, false);
        host().hwnd.set(hwnd);
        let watch = if primary() {
            DOCK_HWND.store(hwnd.0 as isize, Ordering::Release);
            aether_system::recycle::RecycleWatch::start(hwnd.0 as isize, WM_APP_RECYCLE_CHANGED)
        } else {
            None
        };
        let items = PRIMARY.with(|p| p.state.try_borrow().map(|s| s.trash_items).unwrap_or_default());
        with_dock(|s| {
            s.hwnd = hwnd;
            s.trash_items = items;
            s.icons.set_notify(hwnd.0 as isize, WM_APP_DOCK_ICONS);
            s.recycle = watch;
        });
        crate::ole_drop::register(hwnd);
        if primary() { request_recycle_state(); }
        Ok(hwnd)
    }
}

fn ensure_hwnd() -> HWND {
    let h = dock_hwnd();
    if !h.is_invalid() {
        return h;
    }
    create().unwrap_or_default()
}

pub fn is_visible() -> bool {
    with_dock(|s| s.visible).unwrap_or(false)
}

/// Hotkeys can still reach a pinned Dock from an unselected screen. Edge
/// gestures, including a Dock hot corner, stay local to the pointer.
pub fn toggle() {
    toggle_at_cursor(true);
}

/// Win+T: keyboard focus on the Dock, and on the next app each further time.
pub fn focus() {
    if !app::config().dock.enabled {
        return;
    }
    match hosts().into_iter().find(|h| h.keyboard.get()) {
        Some(h) => scoped(&h, input::advance),
        None => toggle_at_cursor(true),
    }
}

/// Win held or let go: number the apps Win+1..9 opens.
pub fn show_numbers(on: bool) {
    let hwnd = HWND(DOCK_HWND.load(Ordering::Acquire) as *mut _);
    if hwnd.is_invalid() {
        return;
    }
    each(|| {
        let on = on && with_dock(|s| s.visible && !s.menu_open).unwrap_or(false);
        if with_dock(|s| std::mem::replace(&mut s.numbers, on) != on).unwrap_or(false) {
            repaint();
        }
    });
    if on {
        // SAFETY: repeating timer on the own Dock window; stops itself.
        unsafe {
            SetTimer(Some(hwnd), TIMER_NUMBERS, NUMBERS_MS, None);
        }
    } else {
        app::stop_timer(hwnd, TIMER_NUMBERS);
    }
}

/// The key hook never hears Win go up on the lock screen or over an administrator window.
fn check_numbers() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LWIN, VK_RWIN};
    // SAFETY: stateless key-state queries.
    let held = unsafe { GetAsyncKeyState(i32::from(VK_LWIN.0)) < 0 || GetAsyncKeyState(i32::from(VK_RWIN.0)) < 0 };
    if !held {
        show_numbers(false);
    }
}

/// Auto-hide, a locked position and automatic follow mode all use a single
/// host. An explicitly pinned, always-visible Dock needs its own host instead.
fn follows_request(dock: &aether_types::DockConfig) -> bool {
    dock.auto_hide || dock.lock_position || (dock.displays.is_empty() && dock.multi_monitor)
}

pub fn toggle_at_cursor(fallback: bool) {
    let cfg = app::config();
    let dock = &cfg.dock;
    let Some(target) = dock.enabled.then(|| cursor_target(dock, fallback)).flatten() else {
        app::set_bar_toast("Enable App Dock here in Settings → Displays".into(), false);
        return;
    };
    let list = hosts();
    if let Some(h) = list.iter().find(|h| h.keyboard.get()) {
        // A gesture on a different screen must not toggle the original
        // keyboard session closed. An explicit shortcut always ends it.
        if fallback || h.state.try_borrow().is_ok_and(|s| s.monitor.name == target.name) {
            scoped(h, || {
                input::end_session(true);
                if dock.auto_hide {
                    hide_local();
                }
            });
        }
        return;
    }

    let on_target = |h: &Rc<DockHost>| h.state.try_borrow().is_ok_and(|s| s.visible && s.monitor.name == target.name);
    let movable = follows_request(dock);
    let list = if !movable && !list.iter().any(on_target) {
        // Recreate a missing host even when another selected Dock is healthy.
        refresh_config();
        hosts()
    } else {
        list
    };
    let at = list.iter().find(|h| on_target(h));
    if at.is_none() && !movable {
        app::set_bar_toast("Check App Dock placement in Settings → Displays".into(), false);
        return;
    }
    let h = at.unwrap_or(&list[0]);
    scoped(h, || {
        if at.is_none() {
            if is_visible() {
                if with_dock(|s| s.menu_open || s.pop.open.is_some() || s.holds != 0 || s.drag.is_some() || s.pressed.is_some()) != Some(false) {
                    return;
                }
                // Release the former monitor's AppBar before reserving the new one.
                hide_local();
                conceal();
            }
            show_on(target);
        } else if with_dock(|s| s.fs_hidden) == Some(true) {
            set_fullscreen_hidden(false);
        }
        if is_visible() {
            input::begin_session();
        }
    });
}

fn cursor_target(dock: &aether_types::DockConfig, fallback: bool) -> Option<Monitor> {
    if dock.lock_position {
        return locked_monitor(dock, &appbar::enumerate_info());
    }
    let cursor = appbar::under_cursor();
    if dock.displays.is_empty() {
        return if follows_request(dock) {
            cursor
        } else if fallback {
            Some(pick_monitor(true, false))
        } else {
            cursor.filter(|m| m.primary)
        };
    }
    let screens = appbar::enumerate_info();
    let allowed = selected_monitors(&screens, &dock.displays, app::taskbar_hidden(&app::config()));
    let at = allowed.iter().find(|m| cursor.as_ref().is_some_and(|c| c.name == m.name));
    at.or_else(|| allowed.first().filter(|_| fallback)).cloned()
}

fn home() -> String {
    with_dock(|s| s.home.clone()).unwrap_or_default()
}

fn locked_monitor(dock: &aether_types::DockConfig, screens: &[appbar::MonitorInfo]) -> Option<Monitor> {
    placement::lock_index(dock, screens, &home()).map(|i| screens[i].monitor.clone())
}

/// Saves where the Dock is once its position is locked. Waits for a stable device path: a GDI
/// name can belong to another display after a reconnect.
fn record_lock() {
    let cfg = app::config();
    if !cfg.dock.enabled || !cfg.dock.lock_position || !cfg.dock.lock_display.is_empty() {
        return;
    }
    let screens = appbar::enumerate_info();
    let Some(id) = placement::lock_index(&cfg.dock, &screens, &home()).and_then(|i| screens[i].device_path.clone()) else { return };
    app::edit_config(|c| c.dock.lock_display = id);
    app::sync_hot_corners();
}

fn selected_monitors(screens: &[appbar::MonitorInfo], ids: &[String], borrow: bool) -> Vec<Monitor> {
    appbar::selection(screens, ids, borrow).into_iter().map(|i| screens[i].monitor.clone()).collect()
}

fn pick_monitor(locked: bool, multi_monitor: bool) -> Monitor {
    if locked && !multi_monitor {
        if let Some(m) = appbar::enumerate().into_iter().find(|m| m.primary) {
            return m;
        }
    }
    appbar::under_cursor()
        .or_else(|| appbar::enumerate().into_iter().find(|m| m.primary))
        .unwrap_or_default()
}

fn monitor_for_window(hwnd: HWND) -> Option<Monitor> {
    let mut rc = RECT::default();
    // SAFETY: stateless window rect query.
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return None;
    }
    let cx = (rc.left + rc.right) / 2;
    let cy = (rc.top + rc.bottom) / 2;
    appbar::enumerate()
        .into_iter()
        .find(|m| cx >= m.rect.left && cx < m.rect.right && cy >= m.rect.top && cy < m.rect.bottom)
}

/// An auto-hidden Dock on another display should not consume this edge visit.
/// A menu, keyboard session or drag keeps its original window until released.
/// A Dock concealed by a fullscreen app (or a busy host, re-checked by `show`) never occupies
/// the edge: either used to latch the edge visit and swallow the reveal.
pub fn edge_occupied(pt: (i32, i32)) -> bool {
    let busy = |h: &Rc<DockHost>| h.state.try_borrow().is_ok_and(|s| occupies(&s, h.keyboard.get(), pt));
    PRIMARY.with(busy) || EXTRA.with(|v| v.borrow().iter().any(busy))
}

fn occupies(s: &DockState, keyboard: bool, pt: (i32, i32)) -> bool {
    let r = s.monitor.rect;
    s.visible && !s.fs_hidden && (keyboard || s.menu_open || s.pop.open.is_some()
        || s.holds != 0 || s.drag.is_some() || s.pressed.is_some()
        || (pt.0 >= r.left && pt.0 < r.right && pt.1 >= r.top && pt.1 < r.bottom))
}

pub fn show() {
    let cfg = app::config();
    if !cfg.dock.enabled || !cfg.dock.auto_hide {
        return;
    }
    let Some(mon) = cursor_target(&cfg.dock, false) else { return };
    if edge_occupied((mon.rect.left, mon.rect.top)) {
        return;
    }
    if is_visible() {
        hide_local();
        conceal();
    }
    show_on(mon);
}

fn show_on(mon: Monitor) {
    let cfg = app::config();
    if !cfg.dock.enabled {
        return;
    }
    let hwnd = ensure_hwnd();
    if hwnd.is_invalid() {
        return;
    }
    sync_hooks(true);
    let locked = !cfg.dock.auto_hide;
    let animate = animate();
    let cached = window_cache().lock().clone();
    let id = appbar::enumerate_info().iter().find(|m| m.name == mon.name).map(|m| m.id().to_owned());
    with_dock(|s| {
        if let Some(id) = id {
            s.home = id;
        }
        let was_visible = s.visible;
        s.visible = true;
        if s.monitor.name != mon.name || s.monitor.dpi != mon.dpi || s.monitor.rect != mon.rect {
            s.cap = 0;
            s.slots = SlotSprings::default();
        }
        s.monitor = mon;
        s.reveal.set_animate(animate);
        if !was_visible && !s.reveal.is_moving() {
            s.reveal.snap(false);
        }
        s.reveal.show();
        s.motion.enabled = animate;
        s.slots.set_animate(animate);
        s.label.pill.set_animate(animate);
        s.policy.locked = locked;
        s.fs_hidden = false;
        // Always merge the live windows: pinned and unpinned running apps both show, keeping
        // unpinned apps in stable first-seen horizontal order.
        let running = cached.map(mru_sorted).unwrap_or_else(|| s.groups.iter().flat_map(|g| g.windows.clone()).collect());
        let mut groups = configured_groups(&cfg.dock, running, &s.open_order);
        s.sync_open_order(&groups);
        apply_names(&mut groups);
        s.groups = Arc::new(groups);
        s.paint_cache.full = true;
    });
    if locked {
        reserve();
    }
    relayout();
    paint();
    // SAFETY: own no-activate topmost Dock window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    request_frames();
    let inside = cursor_in_dock();
    let verdict = with_dock(|s| {
        s.policy.pointer_inside = inside;
        s.policy.on(Signal::Shown, Fg::OWN, Instant::now())
    });
    if let Some(v) = verdict {
        apply_verdict(v);
    }
    if primary() {
        request_windows();
        poll_sound();
    }
    // SAFETY: foreground window query only.
    check_fullscreen(unsafe { GetForegroundWindow() });
}

/// Destroys Dock windows (running `WM_DESTROY` / `ole_drop::revoke`) and drops all Dock Direct2D
/// surfaces and context menus before `OleUninitialize()`.
pub fn teardown() {
    each(destroy_host);
    EXTRA.with(|v| v.borrow_mut().clear());
}

fn destroy_host() {
    input::end_session(false);
    stacks::destroy_window();
    let hwnd = dock_hwnd();
    if !hwnd.is_invalid() {
        // SAFETY: own layered Dock window on the UI thread; triggers `WM_DESTROY` synchronously.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    with_menu(|m| {
        if let Ok(mut g) = m.try_borrow_mut() {
            g.dismiss();
            *g = ContextMenuHost::default();
        }
    });
    with_dock(|s| *s = DockState::default());
}

pub fn hide() {
    each(hide_local);
}

fn hide_local() {
    let hwnd = dock_hwnd();
    dismiss_menu();
    stacks::close(false);
    input::end_session(false);
    unreserve();
    let animate = animate();
    let was = with_dock(|s| {
        let was = s.visible;
        s.visible = false;
        s.hover = None;
        s.preview_pending = None;
        s.pressed = None;
        s.drag = None;
        s.tracking = false;
        s.holds = 0;
        s.label.key = None;
        s.label.pending = None;
        fade_label(s, 0.0);
        s.policy.on(Signal::Hidden, Fg::OWN, Instant::now());
        s.reveal.set_animate(animate);
        s.reveal.hide();
        was
    })
    .unwrap_or(false);
    publish_strip();
    if hwnd.is_invalid() {
        return;
    }
    with_dock(|s| s.turning = None);
    frame::disarm_timer(hwnd, TIMER_RING);
    for t in [TIMER_AUTOHIDE, TIMER_LABEL, TIMER_DRAGWATCH, TIMER_PREVIEW, TIMER_FOLLOW] {
        app::stop_timer(hwnd, t);
    }
    if !app::config().dock.enabled {
        sync_hooks(false);
    }
    if was && animate {
        request_frames();
    } else {
        conceal();
    }
}

/// Hides the window at once (end of the hide slide, display change).
fn conceal() {
    let hwnd = dock_hwnd();
    stacks::close(false);
    with_dock(|s| {
        s.layered.reset();
        s.split = None;
        s.reveal.snap(false);
        s.tracking = false;
        s.paint_cache = PaintCache::default();
    });
    if !hwnd.is_invalid() {
        // SAFETY: own Dock window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    release_frames();
}

/// One persistent notification window, plus one interactive host per additional
/// locked display. Auto-hide only needs a single canvas at the active edge.
pub fn refresh_config() {
    record_lock();
    let cfg = app::config();
    let dock = &cfg.dock;
    let locked = dock.enabled && !dock.auto_hide;
    let pinned = dock.lock_position || !dock.displays.is_empty();
    let screens = if dock.enabled { appbar::enumerate_info() } else { Vec::new() };
    let targets = if dock.lock_position {
        locked_monitor(dock, &screens).into_iter().collect()
    } else if pinned {
        selected_monitors(&screens, &dock.displays, app::taskbar_hidden(&cfg))
    } else {
        Vec::new()
    };
    let extra_count = if locked { targets.len().saturating_sub(1) } else { 0 };
    for h in hosts().into_iter().skip(1 + extra_count) {
        scoped(&h, destroy_host);
    }
    EXTRA.with(|v| v.borrow_mut().resize_with(extra_count, Rc::default));
    for (i, h) in hosts().into_iter().enumerate() {
        scoped(&h, || {
            if !dock.enabled || (pinned && targets.is_empty()) {
                if !dock_hwnd().is_invalid() {
                    hide_local();
                    sync_hooks(false);
                }
                return;
            }
            if ensure_hwnd().is_invalid() {
                return;
            }
            sync_hooks(true);
            let current = with_dock(|s| s.monitor.clone()).unwrap_or_default();
            if locked {
                let mon = if pinned {
                    targets[i].clone()
                } else if dock.multi_monitor {
                    // Stay put through a display change, also while hidden for it.
                    let home = home();
                    screens.iter().find(|m| !home.is_empty() && m.matches(&home))
                        .map_or_else(|| pick_monitor(true, true), |m| m.monitor.clone())
                } else {
                    pick_monitor(true, dock.multi_monitor)
                };
                if !is_visible() || current.name != mon.name || current.rect != mon.rect || current.dpi != mon.dpi {
                    if is_visible() {
                        hide_local();
                        conceal();
                    }
                    show_on(mon);
                    return;
                }
            } else if is_visible() {
                let mon = if pinned {
                    targets.iter().find(|m| m.name == current.name).cloned()
                } else {
                    appbar::enumerate().into_iter().find(|m| m.name == current.name)
                };
                if let Some(mon) = mon {
                    with_dock(|s| {
                        if s.monitor.dpi != mon.dpi || s.monitor.rect != mon.rect {
                            s.cap = 0;
                        }
                        s.monitor = mon;
                    });
                } else {
                    hide_local();
                    conceal();
                }
            }
            refresh_host(locked);
        });
    }
}

fn refresh_host(locked: bool) {
    let cfg = app::config();
    let cached = window_cache().lock().clone();
    let animate = animate();
    let moved = with_dock(|s| {
        let moved = s.pos.is_some_and(|p| p != cfg.dock.position);
        s.policy.locked = locked;
        let running: Vec<DockAppItem> = match &cached {
            Some(v) => v.clone(),
            None => s.groups.iter().flat_map(|g| g.windows.clone()).collect(),
        };
        let mut groups = configured_groups(&cfg.dock, mru_sorted(running), &s.open_order);
        s.sync_open_order(&groups);
        apply_names(&mut groups);
        s.groups = Arc::new(groups);
        s.paint_cache.full = true;
        if moved {
            s.cap = 0;
            s.slots = SlotSprings::default();
            s.motion = Motion::new();
        }
        s.motion.enabled = animate;
        s.reveal.set_animate(animate);
        s.slots.set_animate(animate);
        s.label.pill.set_animate(animate);
        moved
    })
    .unwrap_or(false);
    if moved {
        unreserve();
    }
    if is_visible() {
        if locked {
            reserve();
        } else {
            unreserve();
        }
        relayout();
        paint();
        if !locked && !cursor_in_dock() {
            let v = with_dock(|s| s.policy.on(Signal::PointerLeave, Fg::OWN, Instant::now()));
            if let Some(v) = v {
                apply_verdict(v);
            }
        }
    }
    if primary() {
        request_windows();
    }
}

/// A changed topology or restarted Explorer invalidates all AppBar reservations.
pub fn on_display_change() {
    each(|| {
        if !dock_hwnd().is_invalid() {
            hide_local();
            conceal();
            with_dock(|s| s.cap = 0);
        }
    });
    refresh_config();
}

// ---- AppBar (locked Dock) --------------------------------------------------------------------

fn reserve() {
    let hwnd = dock_hwnd();
    let cfg = app::config();
    if hwnd.is_invalid() {
        return;
    }
    let Some((mon, registered, previous, thick)) = with_dock(|s| {
        // The strip fits the Dock as laid out: crowded icons shrink below the configured size.
        let g = geometry(s, &cfg);
        (s.monitor.clone(), s.appbar, s.reserved, g.reserve_px())
    }) else { return };
    let mut d = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() };
    d.uCallbackMessage = WM_DOCK_APPBAR;
    let edge_rect = |rc: RECT| match cfg.dock.position {
        DockPosition::Bottom => RECT { top: rc.bottom - thick, ..rc },
        DockPosition::Left => RECT { right: rc.left + thick, ..rc },
        DockPosition::Right => RECT { left: rc.right - thick, ..rc },
    };
    d.uEdge = match cfg.dock.position {
        DockPosition::Bottom => ABE_BOTTOM,
        DockPosition::Left => ABE_LEFT,
        DockPosition::Right => ABE_RIGHT,
    };
    // SAFETY: APPBARDATA sized correctly; the Dock window outlives its registration (removed in
    // `unreserve`, on hide and before destruction).
    let granted = unsafe {
        if !registered && SHAppBarMessage(ABM_NEW, &mut d) == 0 {
            return;
        }
        d.rc = edge_rect(mon.rect);
        SHAppBarMessage(ABM_QUERYPOS, &mut d);
        // Keep the strip on the requested edge at the requested thickness.
        d.rc = match cfg.dock.position {
            DockPosition::Bottom => RECT { top: d.rc.bottom - thick, ..d.rc },
            DockPosition::Left => RECT { right: d.rc.left + thick, ..d.rc },
            DockPosition::Right => RECT { left: d.rc.right - thick, ..d.rc },
        };
        // Avoid waking all other AppBars for an unchanged reservation.
        if registered && previous == Some(d.rc) {
            return;
        }
        SHAppBarMessage(ABM_SETPOS, &mut d);
        d.rc
    };
    with_dock(|s| {
        s.appbar = true;
        s.reserved = Some(granted);
        s.pos = Some(cfg.dock.position);
    });
}

fn unreserve() {
    let hwnd = dock_hwnd();
    let registered = with_dock(|s| {
        let r = s.appbar;
        s.appbar = false;
        // `monitor.work` was read with our strip in place. Give it back, or the Dock floats one
        // strip above the edge until the next enumeration.
        if let (Some(strip), Some(pos)) = (s.reserved.take(), s.pos) {
            s.monitor.work = effective_work(&s.monitor, Some(strip), pos);
        }
        r
    })
    .unwrap_or(false);
    if registered && !hwnd.is_invalid() {
        let mut d = APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: hwnd, ..Default::default() };
        // SAFETY: balances ABM_NEW for this window.
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut d);
        }
    }
}

/// Work area the Dock lays out in: the monitor work area with our own reserved strip added back.
fn effective_work(mon: &Monitor, reserved: Option<RECT>, pos: DockPosition) -> RECT {
    let mut w = mon.work;
    if let Some(r) = reserved {
        match pos {
            DockPosition::Bottom => w.bottom = w.bottom.max(r.bottom),
            DockPosition::Left => w.left = w.left.min(r.left),
            DockPosition::Right => w.right = w.right.max(r.right),
        }
    }
    w
}

/// Another monitor continues past the Dock edge of `mon` (the reveal only slides a little).
fn has_seam(mon: &Monitor, pos: DockPosition) -> bool {
    let r = mon.rect;
    let probe = match pos {
        DockPosition::Bottom => ((r.left + r.right) / 2, r.bottom),
        DockPosition::Left => (r.left - 1, (r.top + r.bottom) / 2),
        DockPosition::Right => (r.right, (r.top + r.bottom) / 2),
    };
    appbar::enumerate().iter().any(|m| probe.0 >= m.rect.left && probe.0 < m.rect.right && probe.1 >= m.rect.top && probe.1 < m.rect.bottom)
}


// ---- Icons -----------------------------------------------------------------------------------

/// Drains finished icon loads (and the display names resolved with them) and repaints.
pub fn drain_icons() {
    let changed = with_dock(|s| {
        let changed = s.icons.drain();
        if changed {
            apply_names(Arc::make_mut(&mut s.groups).as_mut_slice());
        }
        changed
    });
    match changed {
        Some(true) => {
            if is_visible() {
                if let Some(k) = with_dock(|s| s.label.key).flatten() {
                    show_label(k, false);
                }
                paint();
            }
            if stacks::popover_open() {
                stacks::paint();
            }
        }
        Some(false) => {}
        None => {
            let h = dock_hwnd();
            if !h.is_invalid() {
                app::post(h, WM_APP_DOCK_ICONS);
            }
        }
    }
}

// ---- Window procedure ------------------------------------------------------------------------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    for_window(hwnd, || dispatch(hwnd, msg, wp, lp))
}

unsafe fn dispatch(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if let Some(r) = input::handle(hwnd, msg, wp, lp) {
        return r;
    }
    match msg {
        WM_GETOBJECT => aether_ui::uia::get_object(hwnd, wp, lp, repaint)
            // SAFETY: default handling with the original parameters.
            .unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) }),
        WM_NCHITTEST => {
            let sx = (lp.0 & 0xFFFF) as u16 as i16 as i32;
            let sy = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let hit_body = with_dock(|s| {
                if s.drag.is_some() || s.pressed.is_some() || input::kb_active() {
                    return true;
                }
                let Some(g) = s.geom.as_ref() else { return false };
                let scale = g.scale().max(0.5);
                let pt = ((sx - s.origin.0) as f32 / scale, (sy - s.origin.1) as f32 / scale);
                // A flush strip touches its neighbours, so it takes no pixels past its edge.
                let slop = if g.flush { 0.0 } else { 2.0 };
                let in_body = g.body.inset(-slop, -slop).contains(pt);
                let in_label = s.label.fade.value() > 0.05 && s.label.pill.rect().is_some_and(|r| r.contains(pt));
                in_body || in_label
            })
            .unwrap_or(false);
            LRESULT(if hit_body { HTCLIENT as isize } else { HTTRANSPARENT as isize })
        }
        WM_MOUSEACTIVATE => {
            if input::kb_active() {
                LRESULT(MA_ACTIVATE as isize)
            } else {
                LRESULT(MA_NOACTIVATE as isize)
            }
        }
        WM_APP_DOCK_EVENT => {
            match wp.0 {
                EV_FOREGROUND => each(|| on_foreground(HWND(lp.0 as *mut _))),
                EV_CAPTURE => each(on_capture_start),
                EV_TITLES => {
                    SetTimer(Some(hwnd), TIMER_TITLES, TITLES_MS, None);
                }
                _ => {
                    SetTimer(Some(hwnd), TIMER_REFRESH, REFRESH_MS, None);
                }
            }
            LRESULT(0)
        }
        WM_DOCK_WINDOWS => {
            each(on_windows_ready);
            LRESULT(0)
        }
        WM_DOCK_AUDIO => {
            let on = app::config().dock.activity;
            each(|| {
                if with_dock(|s| sync_activity(s, on)).unwrap_or(false) {
                    repaint();
                }
            });
            LRESULT(0)
        }
        WM_DOCK_RECYCLE => {
            let items = wp.0 as u64;
            each(|| {
                if with_dock(|s| std::mem::replace(&mut s.trash_items, items) != items).unwrap_or(false) {
                    repaint();
                }
            });
            LRESULT(0)
        }
        WM_APP_RECYCLE_CHANGED => {
            on_recycle_changed(wp, lp);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            crate::schedule_display_recheck();
            LRESULT(0)
        }
        WM_DOCK_APPBAR => {
            match wp.0 as u32 {
                ABN_POSCHANGED => {
                    if is_visible() && !app::config().dock.auto_hide {
                        let name = with_dock(|s| s.monitor.name.clone()).unwrap_or_default();
                        if let Some(m) = appbar::enumerate().into_iter().find(|m| m.name == name) {
                            with_dock(|s| s.monitor = m);
                        }
                        reserve();
                        relayout();
                        paint();
                    }
                }
                ABN_FULLSCREENAPP => {
                    // Scope fullscreen hiding strictly to the monitor hosting this Dock so a
                    // fullscreen app on Monitor 1 never conceals a Dock on Monitor 2.
                    check_fullscreen(GetForegroundWindow());
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_APP_DOCK_ICONS => {
            drain_icons();
            LRESULT(0)
        }
        WM_APP_DOCK_MENU => {
            pump_menu();
            LRESULT(0)
        }
        WM_APP_DOCK_REVEAL => {
            show();
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_REFRESH => {
                    app::stop_timer(hwnd, TIMER_REFRESH);
                    EVENT_PENDING.store(false, Ordering::Release);
                    request_windows();
                }
                TIMER_TITLES => {
                    app::stop_timer(hwnd, TIMER_TITLES);
                    TITLES_PENDING.store(false, Ordering::Release);
                    request_windows();
                }
                TIMER_SOUND => {
                    poll_sound();
                    look_at_web_apps();
                }
                TIMER_NUMBERS => check_numbers(),
                TIMER_AUTOHIDE => on_autohide_timer(),
                TIMER_LABEL => {
                    app::stop_timer(hwnd, TIMER_LABEL);
                    let k = with_dock(|s| s.label.pending.filter(|k| s.hover == Some(*k))).flatten();
                    if let Some(k) = k {
                        show_label(k, true);
                    }
                }
                TIMER_PREVIEW => {
                    app::stop_timer(hwnd, TIMER_PREVIEW);
                    let k = with_dock(|s| s.preview_pending.take().filter(|k| s.hover == Some(*k) && !s.menu_open && s.pressed.is_none() && s.drag.is_none())).flatten();
                    if let Some(k) = k {
                        if app::hover_hints_allowed() && !app::config().dock.pure_macos && !stacks::popover_open() {
                            hide_label();
                            stacks::open_windows_hover(k);
                        }
                    }
                }
                TIMER_ICON => {
                    app::stop_timer(hwnd, TIMER_ICON);
                    repaint();
                }
                TIMER_DRAGWATCH => on_dragwatch(),
                TIMER_RING => on_ring_step(),
                TIMER_FOLLOW => on_follow_timer(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            frame::disarm_timer(hwnd, TIMER_RING);
            dismiss_menu();
            stacks::close(false);
            unreserve();
            crate::ole_drop::revoke(hwnd);
            sync_hooks(false);
            with_dock(|s| s.recycle = None);
            release_frames();
            host().hwnd.set(HWND::default());
            if primary() {
                DOCK_HWND.store(0, Ordering::Release);
            }
            host().menu_hwnd.set(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
