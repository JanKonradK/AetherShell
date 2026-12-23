//! The Dock window: lifecycle (show / hide / auto-hide / AppBar reservation), the worker-cached
//! window model fed by persistent WinEvents, paced frames, dirty-rect painting and the actions
//! behind clicks and menus. Pure pieces live in `state`, `layout`, `render`, `menu`, `drag` and
//! `drop`; pointer and keyboard routing in `input`; stack popovers in `stacks`.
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

use aether_types::{DesignTokens, DockAppItem, DockPosition, HubTab, LauncherMode, ThemePalette};
use aether_ui::icons::{self as ui_icons, CachedIcon, IconSource, IconStore, Slot, FAILED_RETRY};
use aether_ui::motion::{preset, AuraBloom, Motion, Preset, SelectionPill, SlotSprings, Spring, SurfaceReveal, MAX_DT};
use aether_ui::overlay::menu::{ContextMenuHost, MenuOutcome, MenuState};
use aether_ui::pacer::{FrameInfo, RateCap};
use aether_ui::present::{Frame, LayeredSurface, RectPx};
use aether_ui::scene::{Cmd, FontRole, Rect};
use aether_ui::shadow::BakedShadow;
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
use super::layout::{self, DockGeom, Screen, LABEL_H, LABEL_PAD_X, LIFT};
use super::menu::{self, DockMenu, DockMenuAction};
use super::render::{self, LabelView, TileArt, TileView, GLYPH_APPS, GLYPH_MORE, GLYPH_TRASH};
use super::stacks::{self, PopKind, Popover};
#[cfg(test)]
use super::state::build_groups;
use super::state::{configured_groups, build_tiles, digit_of, nth_app, CycleRing, DockGroup, DockStack, Launching, StackKind, Tile, TileKey};
use super::drag::DragState;
use super::web;
use crate::app;
use crate::appbar::{self, Monitor};
use crate::autohide::{self, AutoHide, Fg, Signal, Verdict};
use crate::frame::{self, Client};
use crate::msg::WM_DOCK_APPBAR;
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
const CH_IND: u8 = 3;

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

/// Icon-store identity of the Screenshots pile. Rebuilt only when the newest screenshot or the
/// reported capture changes (a hash check per frame).
#[derive(Default)]
struct StackArtKeys {
    fingerprint: Option<u64>,
    /// Newest screenshot `(path, "thumb:" identity)`.
    shot: Option<(String, String)>,
}

impl StackArtKeys {
    fn refresh(&mut self, reported_shot: Option<&String>) {
        let fp = stacks::art_fingerprint(reported_shot);
        if self.fingerprint == Some(fp) {
            return;
        }
        self.fingerprint = Some(fp);
        self.shot = stacks::latest_path(reported_shot, StackKind::Screenshots).map(|p| {
            let ident = format!("thumb:{}", p.to_ascii_lowercase());
            (p, ident)
        });
    }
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
    pub stacks: [DockStack; 2],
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
    /// Per-tile luminous aura (launch / activation bloom, soft rim while active).
    auras: HashMap<TileKey, AuraBloom>,
    pub drag: Option<DragState>,
    drop_hover: Option<TileKey>,
    spring: SpringLoad,
    drop_targets: Vec<ZoneTarget>,
    pub kb: Option<KbSession>,
    fs_hidden: bool,
    paint_cache: PaintCache,
    stack_art: StackArtKeys,
    /// [`web::changes`] the tiles were built from.
    web_seen: u64,
    shadow: Option<(i32, u32, BakedShadow)>,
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
            stacks: Default::default(),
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
            auras: HashMap::new(),
            drag: None,
            drop_hover: None,
            spring: SpringLoad::default(),
            drop_targets: Vec::new(),
            kb: None,
            fs_hidden: false,
            paint_cache: PaintCache::default(),
            stack_art: StackArtKeys::default(),
            web_seen: 0,
            shadow: None,
            holds: 0,
            recycle: None,
            hooks: Vec::new(),
        }
    }
}

impl DockState {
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
        sync_auras(&mut s.auras, &s.groups, animate);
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
    if hwnd.is_invalid() {
        return;
    }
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
        sync_auras(&mut s.auras, &s.groups, animate);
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
    let shots = stacks::screenshots_nonempty();
    let Some((mon, registered, previous, thick)) = with_dock(|s| {
        // The strip fits the Dock as laid out: crowded icons shrink below the configured size.
        let g = geometry(s, &cfg, shots);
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

// ---- Window model ----------------------------------------------------------------------------

/// Installs (or removes) the persistent WinEvent hooks feeding the window model.
fn sync_hooks(on: bool) {
    if !primary() { return; }
    with_dock(|s| {
        if on && s.hooks.is_empty() {
            let ranges = [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_SYSTEM_CAPTURESTART, EVENT_SYSTEM_CAPTUREEND),
                (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
                (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
                (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            ];
            for (a, b) in ranges {
                // SAFETY: out-of-context hooks delivered on this (UI) thread; removed below.
                let h = unsafe { SetWinEventHook(a, b, None, Some(win_event_proc), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) };
                if !h.is_invalid() {
                    s.hooks.push(h);
                }
            }
            // SAFETY: repeating timer on the own Dock window; killed below.
            unsafe {
                SetTimer(Some(s.hwnd), TIMER_SOUND, activity::POLL_MS, None);
            }
        } else if !on {
            app::stop_timer(s.hwnd, TIMER_SOUND);
            activity::clear();
            for h in s.hooks.drain(..) {
                // SAFETY: balances SetWinEventHook.
                unsafe {
                    let _ = UnhookWinEvent(h);
                }
            }
        }
    });
}

unsafe extern "system" fn win_event_proc(_hook: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _thread: u32, _time: u32) {
    let dock = DOCK_HWND.load(Ordering::Acquire);
    if dock == 0 {
        return;
    }
    let target = HWND(dock as *mut _);
    match event {
        EVENT_SYSTEM_FOREGROUND => {
            let _ = PostMessageW(Some(target), WM_APP_DOCK_EVENT, WPARAM(EV_FOREGROUND), LPARAM(hwnd.0 as isize));
        }
        EVENT_SYSTEM_CAPTURESTART => {
            if is_visible() {
                let _ = PostMessageW(Some(target), WM_APP_DOCK_EVENT, WPARAM(EV_CAPTURE), LPARAM(0));
            }
        }
        EVENT_SYSTEM_CAPTUREEND => {}
        _ => {
            if id_object != 0 || id_child != 0 || hwnd.is_invalid() {
                return;
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if style & WS_CHILD.0 != 0 {
                return;
            }
            // Tooltips, menus and owned popups come and go constantly and are never Dock apps.
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let app_window = ex & WS_EX_APPWINDOW.0 != 0;
            let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
            let visible_owner = !owner.is_invalid() && IsWindowVisible(owner).as_bool();
            if event != EVENT_OBJECT_DESTROY && !app_window && (ex & WS_EX_TOOLWINDOW.0 != 0 || visible_owner) {
                return;
            }
            if event == EVENT_OBJECT_NAMECHANGE && !IsWindowVisible(hwnd).as_bool() {
                return;
            }
            if !EVENT_PENDING.swap(true, Ordering::AcqRel) && PostMessageW(Some(target), WM_APP_DOCK_EVENT, WPARAM(EV_WINDOWS), LPARAM(0)).is_err() {
                EVENT_PENDING.store(false, Ordering::Release);
            }
        }
    }
}

type GetAumidFn = unsafe extern "system" fn(HANDLE, *mut u32, PWSTR) -> i32;

fn aumid_fn() -> Option<GetAumidFn> {
    static F: OnceLock<Option<usize>> = OnceLock::new();
    let raw = *F.get_or_init(|| {
        // SAFETY: kernel32 stays loaded for the process lifetime.
        unsafe { GetModuleHandleW(w!("kernel32.dll")).ok().and_then(|m| GetProcAddress(m, s!("GetApplicationUserModelId"))).map(|p| p as usize) }
    });
    // SAFETY: the export has exactly this signature.
    raw.map(|p| unsafe { std::mem::transmute::<usize, GetAumidFn>(p) })
}

pub(crate) fn query_exe(pid: u32) -> Option<String> {
    // SAFETY: transient handle closed before returning.
    let direct = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok().and_then(|h| {
            let mut buf = [0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(h);
            ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
        })
    };
    // Handle-free fallback (NtQuerySystemInformation(88) + QueryDosDeviceW) for anti-cheat / PPL / elevated apps.
    direct.or_else(|| aether_system::app_identity::image_path_no_handle(pid))
}

fn query_aumid(pid: u32) -> Option<String> {
    let f = aumid_fn()?;
    // SAFETY: transient process handle with a stack UTF-16 buffer.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 130];
        let mut len = buf.len() as u32;
        let rc = f(h, &mut len, PWSTR(buf.as_mut_ptr()));
        let _ = CloseHandle(h);
        (rc == 0 && len > 1).then(|| String::from_utf16_lossy(&buf[..(len - 1) as usize]))
    }
}

fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: fixed buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Classes that are never Dock apps (shell surfaces and our own windows).
pub fn is_excluded_class(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow" | "AetherShellBar" | "AetherShellHub" | "AetherShellLauncher" | "AetherShellDock"
    )
}

/// Worker-side enumeration: Alt-Tab windows (`windows_ctl` resolves the hosted app pid of
/// ApplicationFrameHost frames) with their exe and AUMID (per-window `SHGetPropertyStoreForWindow`
/// first so PWAs / Chrome profiles stay distinct, then per-process AUMID). Z-order, topmost first.
fn enumerate_windows() -> Vec<DockAppItem> {
    web::learn(&app::config().dock.pin_apps);
    windows_ctl::top_level_windows()
        .into_iter()
        .filter_map(|w| {
            let h = HWND(w.hwnd as *mut _);
            let cls = class_of(h);
            if is_excluded_class(&cls) || w.title.trim() == "Program Manager" {
                return None;
            }
            let exe_path = query_exe(w.pid).unwrap_or_default();
            let aumid = aether_system::app_identity::window_aumid(h)
                .map(|s| s.to_string())
                .or_else(|| query_aumid(w.pid));
            // Standalone AetherShell role windows (separate processes) get distinct Dock tiles.
            let (app_id, display_name) = match cls.as_str() {
                "AetherExplorer" => ("aether:files".to_string(), "Aether Files".to_string()),
                "AetherPhotos" => ("aether:photos".to_string(), "Aether Photos".to_string()),
                "AetherVideo" => ("aether:video".to_string(), "Aether Video".to_string()),
                _ => (String::new(), String::new()),
            };
            let mut item = DockAppItem {
                hwnd: w.hwnd,
                pid: w.pid,
                exe_path,
                aumid,
                title: w.title,
                is_active: false,
                is_minimized: w.minimized,
                is_cloaked: false,
                app_id,
                display_name,
                ..DockAppItem::default()
            };
            web::identify(&mut item);
            Some(item)
        })
        .collect()
}

/// This desktop's app groups, for native proofs.
#[cfg(test)]
pub(super) fn live_groups(dock: &aether_types::DockConfig) -> Vec<DockGroup> {
    configured_groups(dock, mru_sorted(enumerate_windows()), &[])
}

/// Triggers a debounced Dock window re-enumeration (used by SHELLHOOK and preview close/minimize).
pub fn notify_windows_changed() {
    let dock = DOCK_HWND.load(Ordering::Acquire);
    if dock == 0 {
        return;
    }
    if !EVENT_PENDING.swap(true, Ordering::AcqRel) {
        // SAFETY: posting to own Dock window.
        if unsafe { PostMessageW(Some(HWND(dock as *mut _)), WM_APP_DOCK_EVENT, WPARAM(EV_WINDOWS), LPARAM(0)) }.is_err() {
            EVENT_PENDING.store(false, Ordering::Release);
        }
    }
}

/// A window changed its title: refresh names, unread counts and open window lists soon.
pub fn notify_titles_changed() {
    let dock = DOCK_HWND.load(Ordering::Acquire);
    if dock == 0 || TITLES_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    // SAFETY: posting to own Dock window.
    if unsafe { PostMessageW(Some(HWND(dock as *mut _)), WM_APP_DOCK_EVENT, WPARAM(EV_TITLES), LPARAM(0)) }.is_err() {
        TITLES_PENDING.store(false, Ordering::Release);
    }
}

/// Forwards a SHELLHOOK activation event to the Dock.
pub fn notify_foreground(raw: isize) {
    let dock = DOCK_HWND.load(Ordering::Acquire);
    if dock == 0 || raw == 0 {
        return;
    }
    // SAFETY: posting to own Dock window.
    unsafe {
        let _ = PostMessageW(Some(HWND(dock as *mut _)), WM_APP_DOCK_EVENT, WPARAM(EV_FOREGROUND), LPARAM(raw));
    }
}

/// Called on `WM_APP_ENGINE`: invalidates cached stem/monogram names so Dock tiles pick up clean
/// Start Menu / app-index display names once indexing completes.
pub fn on_engine_ready() {
    dock_icons::clear_resolved_names();
    each(|| {
        with_dock(|s| s.paint_cache.full = true);
    });
    if is_visible() {
        request_windows();
    }
}

/// Queues one enumeration on the worker (coalesced with a dirty rerun latch so no event is lost).
fn request_windows() {
    let hwnd = DOCK_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    if WINDOWS_PENDING.swap(true, Ordering::AcqRel) {
        WINDOWS_DIRTY.store(true, Ordering::Release);
        return;
    }
    let queued = app::shared().run_quiet(move || {
        loop {
            WINDOWS_DIRTY.store(false, Ordering::Release);
            let items = enumerate_windows();
            *window_cache().lock() = Some(items);
            // SAFETY: posting to the Dock window (a stale handle just fails).
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_DOCK_WINDOWS, WPARAM(0), LPARAM(0));
            }
            if !WINDOWS_DIRTY.swap(false, Ordering::AcqRel) {
                WINDOWS_PENDING.store(false, Ordering::Release);
                // Re-check once after releasing PENDING in case a dirty signal raced right before store.
                if !WINDOWS_DIRTY.swap(false, Ordering::AcqRel) || WINDOWS_PENDING.swap(true, Ordering::AcqRel) {
                    break;
                }
            }
        }
        Ok(())
    });
    if !queued {
        WINDOWS_PENDING.store(false, Ordering::Release);
    }
}

/// Sorts `windows` most-recently-used first with the Dock's MRU (shared with the Win+W picker);
/// windows never activated keep their Z-order behind the known ones.
pub(crate) fn sort_by_mru(windows: &mut [windows_ctl::TopWindow]) {
    MRU.with(|m| m.borrow().sort(windows));
}

/// App name of `pid` for the window picker: the exe stem, never a path.
pub(crate) fn app_name_of(pid: u32) -> String {
    query_exe(pid)
        .and_then(|p| std::path::Path::new(&p).file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// Orders windows most-recently-used first and marks the foreground one active.
fn mru_sorted(mut items: Vec<DockAppItem>) -> Vec<DockAppItem> {
    // SAFETY: stateless query.
    let fg = unsafe { GetForegroundWindow() };
    let fg_root = if fg.is_invalid() { 0 } else { active_root(fg).0 as isize };
    MRU.with(|m| {
        let mut m = m.borrow_mut();
        let live: Vec<isize> = items.iter().map(|w| w.hwnd).collect();
        m.retain_live(&live);
        // Unknown windows enter in Z-order behind the known ones.
        for w in items.iter().rev() {
            if m.rank(w.hwnd).is_none() {
                let known: Vec<isize> = m.iter().collect();
                m.touch(w.hwnd);
                for k in known.into_iter().rev() {
                    m.touch(k);
                }
            }
        }
        items.sort_by_key(|w| m.rank(w.hwnd).unwrap_or(usize::MAX));
    });
    for w in &mut items {
        w.is_active = w.hwnd == fg.0 as isize || w.hwnd == fg_root;
    }
    items
}

fn apply_names(groups: &mut [DockGroup]) {
    for g in groups {
        if let Some(n) = dock_icons::resolved_name(g.ident()) {
            g.display_name = n;
        }
    }
}

fn on_windows_ready() {
    let Some(items) = window_cache().lock().clone() else { return };
    let cfg = app::config();
    let items = mru_sorted(items);
    let now = Instant::now();
    let changed = with_dock(|s| {
        let groups = {
            let mut g = configured_groups(&cfg.dock, items, &s.open_order);
            s.sync_open_order(&g);
            apply_names(&mut g);
            g
        };
        let seen = std::mem::replace(&mut s.web_seen, web::changes());
        let changed = groups != *s.groups || seen != s.web_seen;
        s.groups = Arc::new(groups);
        let running: Vec<String> = s.groups.iter().filter(|g| g.is_running()).map(|g| g.identity()).collect();
        let settled = s.launching.settle(|id| running.iter().any(|r| r == id), now);
        s.flash.retain(|k| s.groups.iter().any(|g| g.key() == *k && g.is_running()));
        let ind = sync_indicators(s);
        let aura = sync_auras(&mut s.auras, &s.groups, s.motion.enabled);
        let marks = sync_activity(s, cfg.dock.activity);
        (changed || settled, ind || aura || marks)
    });
    let Some((changed, moving)) = changed else { return };
    if primary() {
        look_at_web_apps();
    }
    if !is_visible() {
        return;
    }
    if changed {
        relayout();
        paint();
        if let Some(PopKind::Windows(k)) = stacks::open_kind() {
            stacks::refresh_windows(k);
        }
    } else if moving {
        paint();
    }
    if changed || moving {
        request_frames();
    }
}

/// Unread counts and sound marks for the current groups; `true` when one changed.
fn sync_activity(s: &mut DockState, on: bool) -> bool {
    let (mut unread, mut sound) = (HashMap::new(), HashMap::new());
    if on {
        let playing = activity::sounds();
        for g in s.groups.iter().filter(|g| g.is_running()) {
            let n = activity::group_unread(g);
            if n > 0 {
                unread.insert(g.key(), n);
            }
            if let Some(v) = activity::sound_of(g, &s.groups, &playing) {
                sound.insert(g.key(), v);
            }
        }
    }
    let changed = unread != s.unread || sound != s.sound;
    (s.unread, s.sound) = (unread, sound);
    changed
}

/// Whether a poll is worth its cost: a Dock is on screen and no game is running.
fn watched() -> bool {
    hosts().iter().any(|h| h.state.try_borrow().is_ok_and(|s| s.visible && !s.fs_hidden)) && app::shared().game.lock().active_game.is_none()
}

/// Asks which apps play sound, unless nobody could see the answer.
fn poll_sound() {
    if app::config().dock.activity && watched() {
        activity::poll(HWND(DOCK_HWND.load(Ordering::Acquire) as *mut _));
    }
}

fn open_sites(groups: &[DockGroup]) -> Vec<web::Open> {
    let one = |g: &DockGroup| {
        let w = g.windows.first()?;
        Some(web::Open { site: g.site.as_deref()?.to_string(), hwnd: w.hwnd, exe: w.exe_path.clone(), unread: activity::group_unread(g) > 0 })
    };
    groups.iter().filter_map(one).collect()
}

/// Fetches the icons open web apps show in their windows. A page sets it some time after its
/// window opens and Windows does not announce it, so this repeats while such an app is open.
fn look_at_web_apps() {
    if !watched() {
        return;
    }
    let windows = with_dock(|s| open_sites(&s.groups)).unwrap_or_default();
    if windows.is_empty() {
        return;
    }
    let dock = DOCK_HWND.load(Ordering::Acquire);
    app::shared().run_quiet(move || {
        if web::look(&windows) {
            app::post(HWND(dock as *mut _), WM_DOCK_WINDOWS);
        }
        Ok(())
    });
}

/// Retargets every app tile's running-indicator spring; `true` when one moved.
fn sync_indicators(s: &mut DockState) -> bool {
    let keys: Vec<TileKey> = s.groups.iter().map(DockGroup::key).collect();
    let mut moved = false;
    for k in keys {
        let w = indicator_target(s, k).map_or(0.0, |(w, _)| w);
        moved |= (s.motion.get((k, CH_IND)) - w).abs() > 0.01;
        s.motion.to((k, CH_IND), w, preset::HOVER);
    }
    moved
}

/// Soft rim left on the active app's tile once its bloom settles.
pub(super) const AURA_REST: f32 = 0.35;

/// Pinned apps plus every live window: `cached` (fresh enumeration) when present, else the
/// windows the current groups already know. Pure.
#[cfg(test)]
pub(super) fn merged_groups(pins: &[String], cached: Option<Vec<DockAppItem>>, current: &[DockGroup]) -> Vec<DockGroup> {
    let running = cached.unwrap_or_else(|| current.iter().flat_map(|g| g.windows.clone()).collect());
    build_groups(pins, running)
}

/// Brings the per-tile auras in line with the groups: an app that just became active blooms and
/// keeps a soft rest rim; an inactive one fades to off; gone or settled-off tiles are dropped.
/// `true` when a bloom started or a rim changed. Pure (no window, no pacer).
pub(super) fn sync_auras(auras: &mut HashMap<TileKey, AuraBloom>, groups: &[DockGroup], animate: bool) -> bool {
    let mut changed = false;
    for g in groups {
        let k = g.key();
        let active = g.is_running() && g.is_active();
        match auras.get_mut(&k) {
            Some(a) => {
                a.set_animate(animate);
                if active && a.rest() == 0.0 {
                    a.trigger();
                    a.set_rest(AURA_REST);
                    changed = true;
                } else if !active && a.rest() > 0.0 {
                    a.set_rest(0.0);
                    changed = true;
                }
            }
            None if active => {
                let mut a = AuraBloom::default();
                a.set_animate(animate);
                a.trigger();
                a.set_rest(AURA_REST);
                auras.insert(k, a);
                changed = true;
            }
            None => {}
        }
    }
    auras.retain(|k, a| groups.iter().any(|g| g.key() == *k) && (a.is_moving() || a.rest() > 0.0));
    changed
}

/// Launch bloom on `key` (rim off afterwards unless the app becomes active).
fn aura_launch(auras: &mut HashMap<TileKey, AuraBloom>, key: TileKey, animate: bool) {
    let a = auras.entry(key).or_default();
    a.set_animate(animate);
    a.trigger();
}

/// Advances every aura; `true` while any was moving at the start of the frame (the frame that
/// lands on rest still paints).
fn step_auras(auras: &mut HashMap<TileKey, AuraBloom>, dt: f32) -> bool {
    let mut any = false;
    for a in auras.values_mut() {
        any |= a.is_moving();
        a.step(dt);
    }
    auras.retain(|_, a| a.is_moving() || a.rest() > 0.0);
    any
}

/// The app window a foreground `fg` belongs to. GA_ROOTOWNER so a modal dialog keeps its app
/// active (a re-enumeration used GA_ROOT and dropped it, so the next click activated instead of
/// minimizing).
fn active_root(fg: HWND) -> HWND {
    // SAFETY: stateless queries.
    unsafe {
        let ro = GetAncestor(fg, GA_ROOTOWNER);
        if !ro.is_invalid() {
            return ro;
        }
        let r = GetAncestor(fg, GA_ROOT);
        if r.is_invalid() { fg } else { r }
    }
}

/// Foreground changed: MRU, active indicators, popover (B8), fullscreen concealment (B5) and the
/// keyboard session.
fn on_foreground(fg: HWND) {
    if fg.is_invalid() {
        return;
    }
    let root = active_root(fg);
    let raw = root.0 as isize;
    let own = app::fg_class(fg, dock_hwnd());
    if own.class == autohide::FgClass::Foreign {
        MRU.with(|m| m.borrow_mut().touch(raw));
        if stacks::popover_open() && fg != stacks::pop_hwnd() {
            stacks::close(true);
        }
        if input::kb_active() {
            input::end_session(false);
        }
    }
    let changed = with_dock(|s| {
        let mut changed = false;
        for g in Arc::make_mut(&mut s.groups).iter_mut() {
            let mut has = false;
            for w in &mut g.windows {
                let a = w.hwnd == raw;
                changed |= w.is_active != a;
                w.is_active = a;
                has |= a;
            }
            if has {
                if let Some(i) = g.windows.iter().position(|w| w.is_active) {
                    let w = g.windows.remove(i);
                    g.windows.insert(0, w);
                }
                let k = g.key();
                s.flash.retain(|f| *f != k);
            }
        }
        let known = s.groups.iter().any(|g| g.windows.iter().any(|w| w.hwnd == raw));
        let ind = sync_indicators(s);
        let aura = sync_auras(&mut s.auras, &s.groups, s.motion.enabled);
        (changed || ind || aura, known)
    });
    let (changed, known) = changed.unwrap_or((false, true));
    if primary() {
        let hwnd = dock_hwnd();
        if follow_target(root).is_some() {
            // SAFETY: one-shot timer on the own Dock window; a new focus change restarts it.
            unsafe {
                SetTimer(Some(hwnd), TIMER_FOLLOW, FOLLOW_MS, None);
            }
        } else {
            app::stop_timer(hwnd, TIMER_FOLLOW);
        }
    }
    if changed && is_visible() {
        paint();
        request_frames();
    }
    // A window the Dock has never seen (a new unpinned app): enumerate so its tile appears.
    if primary() && !known && own.class == autohide::FgClass::Foreign {
        request_windows();
    }
    check_fullscreen(root);
}

/// Display the visible Dock should follow `root` to. The desktop, the taskbar, our own windows and
/// fullscreen apps never pull it over.
fn follow_target(root: HWND) -> Option<Monitor> {
    if !placement::follows_focus(&app::config().dock)
        || !is_visible()
        || is_excluded_class(&class_of(root))
        || app::fg_class(root, dock_hwnd()).class != autohide::FgClass::Foreign
    {
        return None;
    }
    let target = monitor_for_window(root)?;
    let here = with_dock(|s| s.monitor.name == target.name).unwrap_or(true);
    (!here && !fullscreen_on(root, target.rect)).then_some(target)
}

/// Moves the Dock in one step: release the old strip, hide, then show on the new display. Waits
/// while the user works with the Dock.
fn on_follow_timer() {
    let hwnd = dock_hwnd();
    app::stop_timer(hwnd, TIMER_FOLLOW);
    // SAFETY: foreground window query only.
    let Some(target) = follow_target(active_root(unsafe { GetForegroundWindow() })) else { return };
    let busy = host().keyboard.get()
        || with_dock(|s| s.menu_open || s.pop.open.is_some() || s.holds != 0 || s.drag.is_some() || s.pressed.is_some()) != Some(false);
    if busy {
        // SAFETY: one-shot timer on the own Dock window.
        unsafe {
            SetTimer(Some(hwnd), TIMER_FOLLOW, FOLLOW_MS, None);
        }
        return;
    }
    hide_local();
    conceal();
    show_on(target);
}

/// B5: a fullscreen foreground app on the Dock's monitor conceals the Dock (no config change).
fn check_fullscreen(fg: HWND) {
    let Some((visible, mon, hidden, locked)) = with_dock(|s| (s.visible, s.monitor.clone(), s.fs_hidden, s.policy.locked)) else { return };
    if !visible {
        return;
    }
    let full = fullscreen_on(fg, mon.rect);
    if full && !locked {
        // Auto-hide has no ABN_FULLSCREENAPP to undo a concealment, and a concealed-but-visible
        // Dock blocked the edge reveal and `show` until the next foreground change. Hide for real.
        hide_local();
        conceal();
        with_dock(|s| s.fs_hidden = false);
        return;
    }
    if full != hidden {
        set_fullscreen_hidden(full);
    }
}

pub(crate) fn fullscreen_on(fg: HWND, rect: RECT) -> bool {
    let class = class_of(fg);
    let mut rc = RECT::default();
    // SAFETY: stateless window-rect query.
    let covers = !is_excluded_class(&class)
        && app::fg_class(fg, dock_hwnd()).class == autohide::FgClass::Foreign
        && unsafe { GetWindowRect(fg, &mut rc) }.is_ok()
        && rc.left <= rect.left && rc.top <= rect.top && rc.right >= rect.right && rc.bottom >= rect.bottom;
    // SAFETY: stateless style queries.
    covers && unsafe { fullscreen_frame(GetWindowLongW(fg, GWL_STYLE) as u32, IsZoomed(fg).as_bool()) }
}

/// For a window covering the monitor: fullscreen unless it is an ordinary maximized window. Those
/// spill past the monitor edge and keep a caption or a sizing frame (frameless Electron / CEF apps
/// drop only the caption), so they must not hide the Dock or block the hot corners.
pub(crate) fn fullscreen_frame(style: u32, zoomed: bool) -> bool {
    let framed = style & WS_CAPTION.0 == WS_CAPTION.0 || style & WS_THICKFRAME.0 != 0;
    !(zoomed && framed)
}

fn set_fullscreen_hidden(on: bool) {
    let hwnd = dock_hwnd();
    let changed = with_dock(|s| {
        let c = s.fs_hidden != on && s.visible;
        s.fs_hidden = on;
        c
    })
    .unwrap_or(false);
    if !changed || hwnd.is_invalid() {
        return;
    }
    if on {
        stacks::close(true);
        dismiss_menu();
        // SAFETY: own Dock window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    } else {
        with_dock(|s| s.paint_cache.full = true);
        paint();
        // SAFETY: own Dock window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
}

// ---- Layout ----------------------------------------------------------------------------------

fn geometry(s: &DockState, cfg: &aether_types::Config, shots: bool) -> DockGeom {
    let dock = &cfg.dock;
    let tiles: Vec<Tile> = build_tiles(&s.groups, dock, shots || s.stacks[StackKind::Screenshots.index()].latest.is_some());
    let pos = dock.position;
    let label_h = if dock.show_labels && !dock.pure_macos { layout::label_strip(DesignTokens::from_config(cfg).small_size) } else { 0.0 };
    let screen = Screen { work: effective_work(&s.monitor, s.reserved, pos), dpi: s.monitor.dpi.max(96), seam: has_seam(&s.monitor, pos) };
    layout::compute_with_labels(&tiles, screen, pos, dock.icon_size, s.cap, label_h, placement::flush_side(dock))
}

/// Recomputes tiles and geometry from the groups, places slot springs and publishes drop zones.
pub(super) fn relayout() {
    let cfg = app::config();
    let shots = stacks::screenshots_nonempty();
    let zones = with_dock(|s| {
        let pos = cfg.dock.position;
        let g = geometry(s, &cfg, shots);
        s.cap = g.cap;
        s.pos = Some(pos);
        if s.geom.as_ref().is_none_or(|o| o.phys != g.phys || o.dpi != g.dpi || o.pos != g.pos) {
            s.paint_cache.full = true;
        }
        let live: Vec<TileKey> = g.tiles.iter().map(|(t, _)| t.key).collect();
        s.slots.retain(|k| live.contains(k));
        s.motion.retain(|(k, _)| live.contains(k));
        s.auras.retain(|k, _| live.contains(k));
        if let Some(d) = &s.drag {
            if !live.contains(&d.key) {
                s.drag = None;
            }
        }
        match &s.drag {
            Some(d) => {
                let preview = d.preview(&g);
                for (k, m) in preview {
                    s.slots.place(k, m);
                }
            }
            None => {
                for (t, m) in &g.tiles {
                    s.slots.place(t.key, *m);
                }
            }
        }
        for (t, _) in &g.tiles {
            let w = indicator_target(s, t.key);
            s.motion.to((t.key, CH_IND), w.map_or(0.0, |(w, _)| w), preset::HOVER);
        }
        if s.hover.is_some_and(|h| !live.contains(&h)) {
            s.hover = None;
        }
        let origin = g.reveal_origin(s.reveal.offset(g.travel));
        s.origin = origin;
        let groups = &s.groups;
        let (zones, targets) = dock_drop::zones(&g, g.origin, |k| {
            groups.iter().find(|x| x.key() == k).is_some_and(|x| x.is_running() || x.open_with_exe().is_some())
        });
        s.drop_targets = targets;
        s.geom = Some(Arc::new(g));
        zones
    });
    if let Some(z) = zones {
        crate::ole_drop::set_zones(&z);
    }
    // Apps opening or closing can change the fitted icon, so the reserved strip follows it.
    // `reserve` returns early when the strip is unchanged.
    if with_dock(|s| s.visible && s.appbar) == Some(true) {
        reserve();
    }
}

/// Running indicator `(width, color)` of an app tile; flash wins.
fn indicator_target(s: &DockState, key: TileKey) -> Option<(f32, u32)> {
    let g = s.group(key)?;
    let pal = app::tokens().palette;
    if s.flash.contains(&key) {
        return Some((layout::IND_ACTIVE, pal.warn));
    }
    if s.launching.is_launching(g.ident(), Instant::now()) && !g.is_running() {
        return Some((layout::IND_INACTIVE, pal.muted));
    }
    if !g.is_running() {
        return None;
    }
    if g.is_active() {
        Some((layout::IND_ACTIVE, pal.accent))
    } else if g.windows.iter().all(|w| w.is_minimized) {
        Some((layout::IND_INACTIVE, pal.muted))
    } else {
        Some((layout::IND_INACTIVE, pal.text))
    }
}

// ---- Frames ----------------------------------------------------------------------------------

/// Starts paced frames (animations on) until everything settles.
pub(super) fn request_frames() {
    if !animate() {
        return;
    }
    host().frames.set(true);
    if !FRAMES_ON.swap(true, Ordering::AcqRel) {
        frame::request(Client::Dock, RateCap::Monitor);
    }
}

fn release_frames() {
    host().frames.set(false);
    if !hosts().iter().any(|h| h.frames.get()) && FRAMES_ON.swap(false, Ordering::AcqRel) {
        frame::release(Client::Dock);
    }
}

/// `WM_AETHER_FRAME` for the Dock.
pub fn on_frame(info: FrameInfo) {
    for h in hosts() {
        if h.frames.get() {
            scoped(&h, || step_frame(info));
        }
    }
}

fn step_frame(info: FrameInfo) {
    let dt = if info.dt.is_finite() { info.dt.clamp(0.0, MAX_DT) } else { MAX_DT };
    let res = with_dock(|s| {
        let reveal = s.reveal.step(dt);
        let mut content = s.motion.step(dt);
        content |= s.slots.step(dt);
        content |= s.label.pill.step(dt);
        content |= s.label.fade.step(dt);
        content |= step_auras(&mut s.auras, dt);
        let done = !s.visible && s.reveal.is_hidden();
        (reveal, content, done)
    });
    let Some((reveal, content, done)) = res else { return };
    let pop = stacks::step(dt);
    if pop {
        stacks::paint();
    }
    if done {
        conceal();
        return;
    }
    if content {
        paint();
    } else if reveal {
        transform_only();
    }
    if !(reveal || content || pop) {
        release_frames();
    }
}

/// Reveal-only frame: move / fade the committed canvas without redrawing.
fn transform_only() {
    let hwnd = dock_hwnd();
    let ok = with_dock(|s| {
        let Some(g) = s.geom.as_ref() else { return true };
        let pos = g.reveal_origin(s.reveal.offset(g.travel));
        s.origin = pos;
        s.fs_hidden || s.layered.transform(hwnd, Some(pos), s.reveal.alpha())
    })
    .unwrap_or(true);
    if !ok {
        paint();
    }
}

// ---- Paint -----------------------------------------------------------------------------------

pub(super) fn repaint() {
    if is_visible() {
        paint();
    }
}

pub(super) fn cached_icon(store: &mut IconStore, ident: &str, px: u32, job: impl FnOnce() -> IconSource) -> Option<CachedIcon> {
    match store.slot(ident, px).cloned() {
        Some(Slot::Ready(icon)) => Some(icon),
        Some(Slot::Pending) => None,
        Some(Slot::Failed(at)) if at.elapsed() < FAILED_RETRY => None,
        _ => store.request(ident, px, job()),
    }
}

fn monogram_color(pal: &ThemePalette, hue: u32) -> u32 {
    match hue % 3 {
        0 => pal.accent,
        1 => pal.ok,
        _ => pal.muted,
    }
}

fn is_dark(pal: &ThemePalette) -> bool {
    let (r, g, b, _) = ThemePalette::to_rgba_f32(pal.panel_bg);
    0.2126 * r + 0.7152 * g + 0.0722 * b < 0.5
}

/// Art of an app tile; `true` when a timed placeholder needs a repaint later.
fn app_art(s: &mut DockState, g: &DockGroup, px: u32, pal: &ThemePalette, now: Instant) -> (TileArt, bool, bool) {
    let ident = g.ident();
    let dark_plate = |ident: &str| is_dark(pal) && dock_icons::icon_luma(ident).is_some_and(|l| l < 0.2);
    let monogram = || {
        let seed = dock_icons::monogram_seed(&g.display_name);
        TileArt::Monogram { initial: seed.initial, color: monogram_color(pal, seed.hue) }
    };
    if let Some(site) = g.site.as_deref() {
        // The site's own icon, else its letter: the browser's icon would name the wrong app.
        let Some(icon) = web::site_icon(site) else { return (monogram(), false, false) };
        let art = s.icons.ready(&format!("site:{site}:{:x}", icon.key), px, &icon.raw);
        return (TileArt::Icon(art), is_dark(pal) && icon.luma < 0.2, false);
    }
    match s.icons.slot(ident, px).cloned() {
        Some(Slot::Ready(icon)) => (TileArt::Icon(icon), dark_plate(ident), false),
        Some(Slot::Pending) => {
            let since = match s.icon_since.get(ident) {
                Some(t) => *t,
                None => *s.icon_since.entry(ident.to_string()).or_insert(now),
            };
            if now.saturating_duration_since(since) >= ICON_TIMEOUT {
                (monogram(), false, false)
            } else {
                (TileArt::Placeholder, false, true)
            }
        }
        Some(Slot::Failed(at)) if at.elapsed() < FAILED_RETRY => (monogram(), false, false),
        _ => {
            let job = dock_icons::app_icon_job(ident.to_string(), g.spec.clone(), g.windows.first().cloned());
            match s.icons.request(ident, px, job) {
                Some(icon) => (TileArt::Icon(icon), dark_plate(ident), false),
                None => {
                    s.icon_since.insert(ident.to_string(), now);
                    (TileArt::Placeholder, false, true)
                }
            }
        }
    }
}

fn label_text(s: &DockState, key: TileKey) -> Option<String> {
    if let Some(d) = &s.drag {
        return (d.key == key && d.removing).then(|| "Remove".to_string());
    }
    Some(match key {
        TileKey::Apps => "Apps".into(),
        TileKey::App(_) => s.group(key)?.label(),
        TileKey::Stack(k) => k.label().into(),
        TileKey::Trash => "Recycle Bin".into(),
        TileKey::More => "More apps".into(),
    })
}

/// Paints the Dock canvas (dirty rects when only tiles / the label changed).
pub(super) fn paint() {
    let hwnd = dock_hwnd();
    if hwnd.is_invalid() {
        return;
    }
    let tokens = app::tokens();
    let pal = tokens.palette;
    let zoom = app::config().dock.magnification_pct.min(15) as f32 * 0.01;
    let now = Instant::now();
    let pending_icon = app::with_app(|a| {
        with_dock(|s| {
            if !s.visible && s.reveal.is_hidden() {
                return false;
            }
            // Snapshots: `Arc` clones, never the geometry, the tiles or the groups.
            let Some(g) = s.geom.clone() else { return false };
            let groups = s.groups.clone();
            let scale = g.scale();
            let px = ui_icons::px_bucket((g.icon * scale).round() as u32);
            let mut waiting = false;
            let mut views: Vec<TileView> = Vec::with_capacity(g.tiles.len());
            let drop_hover = s.drop_hover;
            let kb_sel = s.kb.as_ref().map(|k| k.sel);
            let dragged = s.drag.as_ref().map(|d| d.key);
            // Hover amounts feed the scale-only magnification (off with animations off).
            let shown: Vec<Tile> = if s.numbers { g.tiles.iter().map(|(t, _)| *t).collect() } else { Vec::new() };
            let mut hover_amt = std::mem::take(&mut s.paint_cache.hover);
            hover_amt.clear();
            hover_amt.extend(g.tiles.iter().map(|(t, _)| {
                let k = t.key;
                if !s.motion.enabled || dragged.is_some() || s.pop.open.is_some() || s.menu_open {
                    0.0
                } else {
                    s.motion.get((k, CH_HOVER))
                }
            }));
            s.stack_art.refresh(s.stacks[StackKind::Screenshots.index()].latest.as_ref());
            for (i, &(t, rest)) in g.tiles.iter().enumerate() {
                let k = t.key;
                let hover = s.motion.get((k, CH_HOVER)).max(if drop_hover == Some(k) { 1.0 } else { 0.0 });
                let press = s.motion.get((k, CH_PRESS));
                let bounce = s.motion.get((k, CH_BOUNCE));
                let (mut lift, mut alpha) = (LIFT * hover + bounce.max(-2.0), 1.0);
                let mut main = s.slots.get(k).unwrap_or(rest);
                let peak = render::magnification(&hover_amt, i);
                let mut wash = ((peak - 1.) / (render::MAG_PEAK - 1.)).clamp(0., 1.);
                let mut magnify = 1. + wash * zoom;
                if let Some(d) = s.drag.as_ref().filter(|d| d.key == k) {
                    (lift, alpha) = d.look();
                    main = d.main;
                    magnify = 1.0;
                    wash = 0.;
                }
                let (art, plate, window_count, inline_label) = match k {
                    TileKey::App(_) => {
                        let grp = t.group.and_then(|gi| groups.get(gi)).filter(|x| x.key() == k).or_else(|| groups.iter().find(|x| x.key() == k));
                        match grp {
                            Some(grp) => {
                                let (art, plate, w) = app_art(s, grp, px, &pal, now);
                                waiting |= w;
                                let wc = grp.windows.len().min(255) as u8;
                                let lbl = g.show_labels().then(|| {
                                    let name = grp.display_name.trim();
                                    let short = if name.chars().count() <= 10 {
                                        name.to_string()
                                    } else {
                                        let mut out: String = name.chars().take(9).collect();
                                        out.push('\u{2026}');
                                        out
                                    };
                                    Arc::<str>::from(short)
                                });
                                (art, plate, wc, lbl)
                            }
                            None => (TileArt::Placeholder, false, 0, None),
                        }
                    }
                    TileKey::Apps => (TileArt::Glyph { glyph: GLYPH_APPS, ink: pal.text }, false, 0, g.show_labels().then(|| Arc::from("Apps"))),
                    TileKey::More => (TileArt::Glyph { glyph: GLYPH_MORE, ink: pal.text }, false, 0, g.show_labels().then(|| Arc::from("More"))),
                    TileKey::Trash => (TileArt::Glyph { glyph: GLYPH_TRASH, ink: if s.trash_items > 0 { pal.text } else { pal.muted } }, false, 0, g.show_labels().then(|| Arc::from("Trash"))),
                    TileKey::Stack(StackKind::Screenshots) => {
                        let thumb = match &s.stack_art.shot {
                            Some((p, ident)) => cached_icon(&mut s.icons, ident, px, || dock_icons::thumb_job(p.clone())),
                            None => None,
                        };
                        (TileArt::Pile(thumb), false, 0, g.show_labels().then(|| Arc::from("Shots")))
                    }
                    TileKey::Stack(StackKind::Downloads) => (TileArt::Downloads, false, 0, g.show_labels().then(|| Arc::from("Downloads"))),
                };
                let indicator = indicator_target(s, k).map(|(_, c)| (s.motion.get((k, CH_IND)), c)).filter(|(w, _)| *w > 0.5);
                let fill = indicator.map_or(0, |(w, c)| {
                    let on = ((w - layout::IND_INACTIVE) / (layout::IND_ACTIVE - layout::IND_INACTIVE)).clamp(0.0, 1.0);
                    let (ink, a) = if s.flash.contains(&k) { (c, render::ATTENTION_FILL) } else { (pal.text, render::ACTIVE_FILL) };
                    ThemePalette::with_alpha(ink, (f32::from(a) * on) as u8)
                });
                let badge = match k {
                    TileKey::Stack(sk) => s.stacks[sk.index()].unseen,
                    _ => s.unread.get(&k).copied().unwrap_or(0),
                };
                views.push(TileView {
                    key: k,
                    main,
                    rest,
                    lift,
                    scale: 1.0 - render::PRESS_SQUISH * press,
                    magnify,
                    wash,
                    alpha,
                    art,
                    plate,
                    fill,
                    indicator,
                    window_count,
                    inline_label,
                    badge,
                    sound: s.sound.get(&k).copied(),
                    digit: digit_of(&shown, k),
                    selected: kb_sel == Some(k),
                    aura: s.auras.get(&k).map(AuraBloom::frame).unwrap_or_default(),
                });
            }
            s.paint_cache.hover = hover_amt;
            let label = s.label.pill.rect().filter(|_| s.label.fade.value() > 0.01 && !s.label.text.is_empty()).map(|rect| LabelView {
                rect,
                text: s.label.text.clone(),
                alpha: s.label.fade.value().clamp(0.0, 1.0),
            });
            // Baked shadow for the body (rebuilt on radius / DPI changes only; its commands on
            // body moves only).
            let r = render::surface_radius(&tokens, &g);
            let radius_px = (r * scale).round() as i32;
            if s.shadow.as_ref().is_none_or(|(rp, dpi, _)| *rp != radius_px || *dpi != g.dpi) {
                s.shadow = Some((radius_px, g.dpi, BakedShadow::new(radius_px, g.dpi, tokens.shadow_strength)));
                s.paint_cache.shadow_cmds = None;
            }
            let body_key = |b: Rect| ((b.x * 64.0) as i32, (b.y * 64.0) as i32, (b.w * 64.0) as i32, (b.h * 64.0) as i32);
            let shadow: Arc<[Cmd]> = match &s.paint_cache.shadow_cmds {
                Some((bk, rp, dpi, cmds)) if *bk == body_key(g.body) && *rp == radius_px && *dpi == g.dpi => cmds.clone(),
                _ => {
                    let cmds: Arc<[Cmd]> = s.shadow.as_ref().map(|(_, _, b)| b.cmds(g.body)).unwrap_or_default().into();
                    s.paint_cache.shadow_cmds = Some((body_key(g.body), radius_px, g.dpi, cmds.clone()));
                    cmds
                }
            };
            let canvas = render::build(&tokens, &g, &views, dragged, label.as_ref(), &shadow);

            // Dirty region: static layer signature, then per-tile and label signatures.
            let statics = {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                (g.phys, g.dpi, g.cap, g.seps.len()).hash(&mut h);
                for v in [g.body.x, g.body.y, g.body.w, g.body.h] {
                    ((v * 64.0).round() as i32).hash(&mut h);
                }
                for sep in &g.seps {
                    ((sep * 64.0).round() as i32).hash(&mut h);
                }
                (pal.panel_bg, pal.border, pal.text, tokens.surface_hi).hash(&mut h);
                h.finish()
            };
            let cache = &mut s.paint_cache;
            let mut full = cache.full || cache.statics != statics;
            let mut dirty: Option<Rect> = None;
            let mut grow = |r: Rect| {
                dirty = Some(match dirty {
                    Some(d) => {
                        let (x0, y0) = (d.x.min(r.x), d.y.min(r.y));
                        let (x1, y1) = (d.right().max(r.right()), d.bottom().max(r.bottom()));
                        Rect::new(x0, y0, x1 - x0, y1 - y0)
                    }
                    None => r,
                })
            };
            let mut next_tiles = std::mem::take(&mut cache.next);
            next_tiles.clear();
            for v in &views {
                let sig = v.sig();
                let b = v.bounds(&g);
                match cache.tiles.get(&v.key) {
                    Some((old, ob)) if *old == sig => {
                        let _ = ob;
                    }
                    Some((_, ob)) => {
                        grow(*ob);
                        grow(b);
                    }
                    None => full = true,
                }
                next_tiles.insert(v.key, (sig, b));
            }
            if cache.tiles.keys().any(|k| !next_tiles.contains_key(k)) {
                full = true;
            }
            let next_label = label.as_ref().map(|l| (l.sig(), l.rect.inset(-2.0, -2.0)));
            if next_label.map(|l| l.0) != cache.label.map(|l| l.0) {
                if let Some((_, r)) = cache.label {
                    grow(r);
                }
                if let Some((_, r)) = next_label {
                    grow(r);
                }
            }
            cache.next = std::mem::replace(&mut cache.tiles, next_tiles);
            cache.label = next_label;
            cache.statics = statics;
            cache.full = false;
            let dirty_px = if full {
                None
            } else {
                Some(dirty.map_or(RectPx::new(0, 0, 0, 0), |d| {
                    let r = RectPx::from_dip(d, g.dpi);
                    RectPx::new((r.l - 1).max(0), (r.t - 1).max(0), (r.r + 1).min(g.phys.0), (r.b + 1).min(g.phys.1))
                }))
            };
            let pos = g.reveal_origin(s.reveal.offset(g.travel));
            s.origin = pos;
            if s.fs_hidden {
                s.hits = canvas.hits;
                return waiting;
            }
            let frame = Frame { pos: Some(pos), alpha: s.reveal.alpha(), dirty: dirty_px, ..Frame::new(g.phys.0, g.phys.1, g.dpi, &tokens, &canvas.cmds) };
            if s.layered.present(a.gfx.ui(), hwnd, &frame).is_err() {
                s.paint_cache.full = true;
            }
            s.hits = canvas.hits;
            waiting
        })
        .unwrap_or(false)
    })
    .unwrap_or(false);
    if pending_icon {
        // SAFETY: one-shot placeholder → monogram repaint on the own window.
        unsafe {
            SetTimer(Some(hwnd), TIMER_ICON, ICON_TIMEOUT.as_millis() as u32 + 10, None);
        }
    }
}

// ---- Hover / label ---------------------------------------------------------------------------

/// The hover card shows live windows, so one is enough.
pub(super) fn preview_worthy(windows: usize) -> bool {
    windows > 0
}

fn label_delay(inline_labels: bool) -> u32 {
    if inline_labels { LABEL_DELAY_INLINE_MS } else { LABEL_DELAY_MS }
}

/// A hover window list just closed while the pointer rests on another tile: name that tile.
pub(super) fn resume_label() {
    let k = with_dock(|s| s.hover.filter(|_| s.visible && !s.menu_open && s.pressed.is_none() && s.drag.is_none())).flatten();
    if let Some(k) = k {
        show_label(k, true);
    }
}

/// Pointer hover moved to `key`: lift springs, hover Window Preview Cards (`!pure_macos`),
/// and the gliding label pill.
pub(super) fn set_hover(key: Option<TileKey>) {
    let hwnd = dock_hwnd();
    let cfg = app::config();
    let now = Instant::now();
    let hints = app::hover_hints_allowed();
    let allow_preview = hints && !cfg.dock.pure_macos;

    enum PreviewPlan {
        None,
        Immediate(TileKey),
        Delay,
        ScheduleClose,
    }

    let (warm_or_cold, preview_plan) = with_dock(|s| {
        if s.hover == key {
            return (None, PreviewPlan::None);
        }
        if let Some(old) = s.hover {
            s.motion.to((old, CH_HOVER), 0.0, HOVER_OUT);
        }
        s.hover = key;
        if let Some(k) = key {
            s.motion.to((k, CH_HOVER), 1.0, preset::HOVER);
        }
        let drag_or_menu = s.menu_open || (s.drag.is_some() && !s.drag.as_ref().is_some_and(|d| d.removing));
        let stack_open = matches!(s.pop.open, Some(PopKind::Stack(_)));
        let win_pop_open = matches!(s.pop.open, Some(PopKind::Windows(_)));
        let has_choice = key.is_some_and(|k| s.group(k).is_some_and(|g| preview_worthy(g.windows.len())));

        let preview = if allow_preview && !drag_or_menu && !stack_open && (!win_pop_open || s.pop.hover_opened) {
            match key {
                Some(k) if has_choice => {
                    if win_pop_open {
                        s.preview_pending = None;
                        PreviewPlan::Immediate(k)
                    } else {
                        s.preview_pending = Some(k);
                        PreviewPlan::Delay
                    }
                }
                _ => {
                    s.preview_pending = None;
                    if win_pop_open && s.pop.hover_opened {
                        PreviewPlan::ScheduleClose
                    } else {
                        PreviewPlan::None
                    }
                }
            }
        } else {
            s.preview_pending = None;
            PreviewPlan::None
        };

        // Suppress floating label pill when a popover is open (especially Window Preview Cards).
        let label_blocked = !hints || s.pop.open.is_some() || drag_or_menu || matches!(preview, PreviewPlan::Immediate(_));
        let label = match key.filter(|_| !label_blocked) {
            Some(k) => {
                let warm = s.label.fade.value() > 0.05 || s.label.last_shown.is_some_and(|t| now.saturating_duration_since(t) < LABEL_WARM);
                if warm {
                    s.label.pending = None;
                    Some(Some((k, true)))
                } else {
                    s.label.pending = Some(k);
                    Some(Some((k, false)))
                }
            }
            None => {
                if s.label.fade.value() > 0.01 {
                    s.label.last_shown = Some(now);
                }
                s.label.pending = None;
                s.label.key = None;
                fade_label(s, 0.0);
                Some(None)
            }
        };
        (label, preview)
    })
    .unwrap_or((None, PreviewPlan::None));

    match preview_plan {
        PreviewPlan::Immediate(k) => {
            app::stop_timer(hwnd, TIMER_PREVIEW);
            hide_label();
            stacks::open_windows_hover(k);
        }
        PreviewPlan::Delay => {
            stacks::cancel_hover_close();
            // SAFETY: one-shot hover preview timer on own window.
            unsafe {
                SetTimer(Some(hwnd), TIMER_PREVIEW, PREVIEW_DELAY_MS, None);
            }
        }
        PreviewPlan::ScheduleClose => {
            app::stop_timer(hwnd, TIMER_PREVIEW);
            stacks::schedule_hover_close();
        }
        PreviewPlan::None => {
            app::stop_timer(hwnd, TIMER_PREVIEW);
        }
    }

    match warm_or_cold {
        Some(Some((k, true))) => show_label(k, false),
        Some(Some((_, false))) => {
            let inline = with_dock(|s| s.geom.as_ref().is_some_and(|g| g.show_labels())).unwrap_or(false);
            // SAFETY: one-shot label delay on the own window.
            unsafe {
                SetTimer(Some(hwnd), TIMER_LABEL, label_delay(inline), None);
            }
        }
        _ => {}
    }
    request_frames();
    paint();
}

/// Label opacity target (snaps with animations off, so no frame is needed).
fn fade_label(s: &mut DockState, v: f32) {
    if s.motion.enabled {
        s.label.fade.set(v);
    } else {
        s.label.fade.snap(v);
    }
}

/// Shows (or retargets) the label pill over `key`; `snap` = cold appearance.
pub(super) fn show_label(key: TileKey, snap: bool) {
    if !app::hover_hints_allowed() { return; }
    if let Some(text) = with_dock(|s| label_text(s, key)).flatten() {
        show_text(key, text, snap);
    }
}

/// The label pill over `key` with `text` in it.
fn show_text(key: TileKey, text: String, snap: bool) {
    let cfg = app::config();
    let tokens = DesignTokens::from_config(&cfg);
    let width = app::with_app(|a| a.gfx.ui().measure(&tokens, &text, FontRole::Body)).unwrap_or(text.chars().count() as f32 * 7.0);
    with_dock(|s| {
        let Some(g) = s.geom.as_ref() else { return };
        let Some((_, m)) = g.tile(key) else { return };
        let main = s.slots.get(key).unwrap_or(m);
        let center = main + g.slot() * 0.5;
        let rect = g.label_rect(center, (width + 2.0 * LABEL_PAD_X).max(LABEL_H));
        let animate = s.motion.enabled;
        if snap || s.label.fade.value() < 0.05 {
            s.label.pill.clear();
        }
        s.label.pill.set_animate(animate);
        s.label.pill.to(rect);
        s.label.key = Some(key);
        s.label.text = text.into();
        s.label.pending = None;
        fade_label(s, 1.0);
        s.label.last_shown = Some(Instant::now());
    });
    request_frames();
    paint();
}

fn drop_hints(s: &mut DockState) {
    s.preview_pending = None;
    if s.label.fade.value() > 0.01 {
        s.label.last_shown = Some(Instant::now());
    }
    s.label.key = None;
    s.label.pending = None;
    fade_label(s, 0.0);
}

/// Drops every hover hint: the label and a window list still waiting to open.
pub(super) fn hide_label() {
    with_dock(drop_hints);
    request_frames();
    if !animate() {
        repaint();
    }
}

// ---- Auto-hide -------------------------------------------------------------------------------

pub(super) fn apply_verdict(v: Verdict) {
    let hwnd = dock_hwnd();
    match v {
        Verdict::Stay | Verdict::Focus => app::stop_timer(hwnd, TIMER_AUTOHIDE),
        Verdict::HideAfter(d) => {
            let ms = d.as_millis().clamp(10, 60_000) as u32;
            // SAFETY: own window; re-arming replaces the pending one-shot.
            unsafe {
                SetTimer(Some(hwnd), TIMER_AUTOHIDE, ms, None);
            }
        }
        Verdict::Hide => hide_local(),
    }
}

/// Pointer inside the Dock body (+16 DIP hysteresis on the inner side), the popover or the menu.
pub(super) fn cursor_in_dock() -> bool {
    let mut pt = POINT::default();
    // SAFETY: stateless cursor query.
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return false;
    }
    let in_pop = {
        let p = stacks::pop_hwnd();
        let mut rc = RECT::default();
        // SAFETY: stateless queries on the own popover.
        !p.is_invalid() && stacks::popover_open() && unsafe { GetWindowRect(p, &mut rc) }.is_ok() && pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom
    };
    let menu_raw = host().menu_hwnd.get();
    // SAFETY: stateless foreground query.
    let menu_fg = menu_raw != 0 && unsafe { GetForegroundWindow() }.0 as isize == menu_raw;
    in_pop
        || menu_fg
        || with_dock(|s| {
            let Some(g) = s.geom.as_ref() else { return false };
            let body = g.to_screen(g.origin, g.body);
            let hyst = (autohide::DOCK_HOLD_DIP * g.scale()).round() as i32;
            let edge = match g.pos {
                DockPosition::Bottom => 0,
                DockPosition::Left => 1,
                DockPosition::Right => 2,
            };
            let m = s.monitor.rect;
            let z = autohide::dock_hold_zone((body.left, body.top, body.right, body.bottom), (m.left, m.top, m.right, m.bottom), edge, hyst);
            autohide::in_zone((pt.x, pt.y), z)
        })
        .unwrap_or(false)
}

fn on_autohide_timer() {
    app::stop_timer(dock_hwnd(), TIMER_AUTOHIDE);
    let inside = cursor_in_dock();
    let v = with_dock(|s| s.policy.on(Signal::Timer { pointer_inside: inside }, Fg::OWN, Instant::now()));
    if let Some(v) = v {
        apply_verdict(v);
    }
}

/// Keeps the Dock up while a popover / menu / drag / keyboard session needs it.
pub(super) fn hold(on: bool) {
    let v = with_dock(|s| {
        if on {
            s.holds += 1;
            s.policy.on(Signal::MenuOpened, Fg::OWN, Instant::now())
        } else {
            s.holds = s.holds.saturating_sub(1);
            if s.holds > 0 || s.menu_open {
                return Verdict::Stay;
            }
            s.policy.pointer_inside = false;
            s.policy.on(Signal::MenuClosed, Fg::OWN, Instant::now())
        }
    });
    if let Some(v) = v {
        let v = if matches!(v, Verdict::HideAfter(_)) && cursor_in_dock() { Verdict::Stay } else { v };
        apply_verdict(v);
    }
}

// ---- Menus -----------------------------------------------------------------------------------

fn with_menu<R>(f: impl FnOnce(&RefCell<ContextMenuHost>) -> R) -> R {
    f(&host().menu)
}

fn dismiss_menu() {
    with_menu(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            if m.is_open() {
                m.dismiss();
            }
        }
    });
}

/// Opens a Dock menu at the cursor (or at the keyboard selection).
pub(super) fn open_menu(menu: DockMenu) {
    open_menu_at(menu, None);
}

pub(super) fn open_menu_at(menu: DockMenu, anchor: Option<(i32, i32)>) {
    if menu.entries.is_empty() {
        return;
    }
    let hwnd = ensure_hwnd();
    let tokens = DesignTokens::from_config(&app::config());
    let mut pt = POINT::default();
    // SAFETY: local out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let (x, y) = anchor.unwrap_or((pt.x, pt.y));
    hide_label();
    if stacks::is_hover_opened() {
        stacks::close(true);
    }
    let state = with_dock(|s| {
        s.pressed = None;
        s.menu_open = true;
        s.policy.on(Signal::MenuOpened, Fg::OWN, Instant::now());
        let wk = s.monitor.work;
        let work = Rect::new(wk.left as f32, wk.top as f32, (wk.right - wk.left) as f32, (wk.bottom - wk.top) as f32);
        let st = MenuState::new(menu.entries.clone(), (x as f32, y as f32), work, s.monitor.dpi);
        s.menu = menu;
        st
    });
    let Some(state) = state else { return };
    app::stop_timer(hwnd, TIMER_AUTOHIDE);
    let shown = app::with_app(|a| {
        with_menu(|m| {
            m.try_borrow_mut().ok().and_then(|mut m| {
                m.set_notify(hwnd, WM_APP_DOCK_MENU);
                m.show(a.gfx.ui(), &tokens, state).ok()?;
                Some(m.hwnd().map_or(0, |h| h.0 as isize))
            })
        })
    })
    .flatten();
    match shown {
        Some(raw) => host().menu_hwnd.set(raw),
        None => menu_closed(),
    }
}

/// Pumps the Dock menu; a busy borrow re-posts so no input is lost.
pub fn pump_menu() {
    let tokens = DesignTokens::from_config(&app::config());
    let res = app::with_app(|a| with_menu(|m| m.try_borrow_mut().ok().map(|mut m| m.pump(a.gfx.ui(), &tokens))));
    let outcome = match res {
        Some(Some(o)) => o,
        _ => {
            let h = dock_hwnd();
            if !h.is_invalid() {
                app::post(h, WM_APP_DOCK_MENU);
            }
            return;
        }
    };
    let Some(outcome) = outcome else { return };
    let action = with_dock(|s| match outcome {
        MenuOutcome::Activated(id) => s.menu.action(id),
        MenuOutcome::Dismissed => None,
    })
    .flatten();
    menu_closed();
    if let Some(a) = action {
        run_action(a);
    }
}

fn menu_closed() {
    host().menu_hwnd.set(0);
    let inside = cursor_in_dock();
    let v = with_dock(|s| {
        s.menu_open = false;
        if s.holds > 0 {
            return Verdict::Stay;
        }
        s.policy.pointer_inside = inside;
        s.policy.on(Signal::MenuClosed, Fg::OWN, Instant::now())
    });
    if let Some(v) = v {
        apply_verdict(v);
    }
}

/// Other ways to open the game behind `g`: known by its windows, or by what its pin starts.
fn game_choices(g: &DockGroup, dock: &aether_types::DockConfig) -> Vec<(String, aether_types::LauncherAction)> {
    let spec = g.spec.as_deref().map(str::trim);
    let mut windows: Vec<&str> = g.windows.iter().map(|w| w.exe_path.as_str()).collect();
    windows.extend(spec.and_then(|s| dock.window_exes.get(s)).map(String::as_str));
    crate::worker::game_choices(app::shared(), spec, &windows)
}

/// Context menu for a tile (`None` = the Dock surface). `shift` adds Force quit (B9).
pub(super) fn menu_for(key: Option<TileKey>, shift: bool) -> Option<DockMenu> {
    let cfg = app::config();
    let fm = cfg.preferred_file_manager.clone();
    let own = std::process::id();
    // Reads the pinned shortcut, so not while the Dock state is borrowed.
    let group = key.and_then(|k| with_dock(|s| s.group(k).cloned()).flatten());
    let game = group.map(|g| game_choices(&g, &cfg.dock)).unwrap_or_default();
    with_dock(|s| match key {
        Some(TileKey::App(_)) => s.group(key?).map(|g| menu::app_menu(g, own, shift, &fm, s.sound.get(&g.key()).copied(), game)),
        Some(TileKey::Stack(k)) => Some(menu::stack_menu(k, stacks::stack_folder(k, &cfg), s.stacks[k.index()].unseen)),
        Some(TileKey::Trash) => Some(menu::trash_menu(s.trash_items)),
        Some(TileKey::More) => s.geom.as_ref().map(|g| menu::more_menu(&s.groups, &g.hidden)),
        Some(TileKey::Apps) | None => Some(menu::surface_menu(&cfg.dock)),
    })
    .flatten()
}

fn run_action(action: DockMenuAction) {
    match action {
        DockMenuAction::Activate(h) => activate_window(h),
        DockMenuAction::Launch(t) => {
            if !crate::launch_layouts::launch_pin(&t) { shell_open(t, None); }
        }
        DockMenuAction::Pin(spec) => {
            let group = with_dock(|s| s.groups.iter().find(|g| g.pin_spec().as_deref() == Some(&spec)).cloned()).flatten();
            let Some(spec) = group.map_or(Some(spec), |g| web::keep(&g, &web::shortcuts_dir())) else {
                app::set_bar_toast("Couldn't keep this app in the Dock".into(), false);
                return;
            };
            app::edit_config(|c| {
                if !c.dock.pin_apps.iter().any(|p| p.trim().eq_ignore_ascii_case(spec.trim())) {
                    c.dock.pin_apps.push(spec);
                }
            });
            refresh_config();
        }
        DockMenuAction::Unpin(spec) => {
            app::edit_config(|c| c.dock.pin_apps.retain(|p| !p.trim().eq_ignore_ascii_case(spec.trim())));
            refresh_config();
        }
        DockMenuAction::Reveal(p) | DockMenuAction::RevealPath(p) => reveal(p),
        DockMenuAction::CloseWindows(list) => {
            for raw in list {
                // SAFETY: posting WM_CLOSE to a user window.
                unsafe {
                    let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        DockMenuAction::MinimizeWindows(list) => list.into_iter().for_each(minimize_window),
        DockMenuAction::RestoreWindows(list) => {
            // Bottom-up so the most recent window ends on top, then give it the focus.
            for &raw in list.iter().skip(1).rev() {
                // SAFETY: asynchronous show-state change of a user window.
                unsafe {
                    let _ = ShowWindowAsync(HWND(raw as *mut _), SW_RESTORE);
                }
            }
            if let Some(&first) = list.first() {
                activate_window(first);
            }
        }
        DockMenuAction::ForceQuitAsk(item, name) => open_menu(menu::force_quit_confirm(&item, &name)),
        DockMenuAction::ForceQuit(item) => {
            if menu::guarded_terminate(&item, item.pid) {
                request_windows();
            }
        }
        DockMenuAction::SetAutoHide(on) => {
            app::edit_config(|c| c.dock.auto_hide = on);
            app::sync_hot_corners();
            refresh_config();
        }
        DockMenuAction::SetShowLabels(on) => {
            app::edit_config(|c| c.dock.show_labels = on);
            refresh_config();
        }
        DockMenuAction::SetPureMacOs(on) => {
            app::edit_config(|c| c.dock.pure_macos = on);
            stacks::close(true);
            refresh_config();
        }
        DockMenuAction::SetMultiMonitor(on) => {
            app::edit_config(|c| c.dock.multi_monitor = on);
            refresh_config();
        }
        DockMenuAction::LockPosition(on) => {
            app::edit_config(|c| c.dock.set_locked(on));
            refresh_config();
            app::sync_hot_corners();
        }
        DockMenuAction::Position(p) => {
            app::edit_config(|c| c.dock.position = p);
            app::sync_hot_corners();
            refresh_config();
        }
        DockMenuAction::Displays => crate::settings_window::open_section("displays"),
        DockMenuAction::Settings => crate::settings_window::open_section(crate::settings_window::SettingsSection::Desktop),
        DockMenuAction::Group(i) => {
            if let Some(k) = with_dock(|s| s.groups.get(i).map(|g| g.key())).flatten() {
                click_tile(k);
            }
        }
        DockMenuAction::OpenFolder(dir) => app::open_folder(std::path::Path::new(&dir)),
        DockMenuAction::OpenPath(path) => open_item(path),
        DockMenuAction::OpenHub => crate::app::open_hub_tab(HubTab::Captures),
        DockMenuAction::ClearUnseen(kind) => {
            with_dock(|s| s.stacks[kind.index()].unseen = 0);
            repaint();
        }
        DockMenuAction::CopyPath(kind, path) => stacks::copy_path(kind, path),
        DockMenuAction::OpenTrash => app::open_recycle_bin(),
        DockMenuAction::EmptyTrashAsk(n) => open_menu(menu::empty_trash_confirm(n)),
        DockMenuAction::EmptyTrash => {
            app::shared().run(|| aether_system::recycle::empty_recycle_bin().map(|_| "Recycle Bin emptied".into()));
        }
        DockMenuAction::HideTrash => {
            app::edit_config(|c| c.dock.trash = false);
            refresh_config();
        }
        DockMenuAction::TaskManager => shell_open("taskmgr.exe".into(), None),
        DockMenuAction::ToggleMute(key) => toggle_app_mute(key),
        DockMenuAction::RunAsAdmin(t) => run_as_admin(t),
        DockMenuAction::TerminalAdmin(t) => open_terminal_admin(t),
        DockMenuAction::StartScreen(spec) => {
            hold(true);
            crate::launch_layouts::pin_menu(&spec);
            hold(false);
        }
        DockMenuAction::Layouts => {
            // Modal on this thread: keep the Dock in place while it is open.
            hold(true);
            crate::launch_layouts::menu();
            hold(false);
        }
        DockMenuAction::Game(cmd) => app::shared().run_shell(move || {
            crate::worker::run_game_command(app::shared(), &cmd).unwrap_or_else(|| Ok(String::new()))
        }),
        DockMenuAction::Cancel => {}
    }
}

// ---- Actions ---------------------------------------------------------------------------------

pub(crate) fn activate_window(raw: isize) {
    match super::activation::activate(HWND(raw as *mut _)) {
        Ok(()) => MRU.with(|m| m.borrow_mut().touch(raw)),
        Err(message) => {
            notify_windows_changed();
            app::set_bar_toast(message.into(), false);
        }
    }
}

pub(super) fn minimize_window(raw: isize) {
    // SAFETY: asynchronous show-state change of a user window.
    unsafe {
        let _ = ShowWindowAsync(HWND(raw as *mut _), SW_MINIMIZE);
    }
}

pub(super) fn close_window(raw: isize) {
    // SAFETY: posting WM_CLOSE to a user window.
    unsafe {
        let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// `ShellExecuteW` on the shell thread (exe, shortcut, folder, `shell:` target or document).
pub(super) fn shell_open(target: String, args: Option<String>) {
    if let Some((exe, args)) = aether_system::web_app::split_command(&target).filter(|_| args.is_none()) {
        return shell_open(exe, Some(args));
    }
    if args.is_none() && crate::settings_window::open_page(&target) { return; }
    app::shared().run_shell(move || {
        if args.is_none() {
            if let Some(plan) = crate::worker::approved_game_plan(app::shared(), &target) {
                return aether_games::execute(&plan);
            }
        }
        let file = HSTRING::from(target.as_str());
        let params = args.as_deref().map(HSTRING::from);
        // SAFETY: valid NUL-terminated strings for the duration of the call.
        let h = unsafe {
            ShellExecuteW(None, w!("open"), &file, params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())), PCWSTR::null(), SW_SHOWNORMAL)
        };
        if h.0 as isize > 32 {
            Ok(String::new())
        } else {
            Err(format!("Couldn't open {target}"))
        }
    });
}

/// Starts a terminal through the `runas` verb. Declining the UAC prompt is a choice, not an error.
fn open_terminal_admin(terminal: String) {
    app::shared().run_shell(move || {
        aether_files::open_terminal(&terminal, None, true).map(|()| String::new()).or_else(|e| if uac_declined(&e) { Ok(String::new()) } else { Err(e) })
    });
}

/// Starts a program or shortcut elevated. Declining the UAC prompt is a choice, not an error.
fn run_as_admin(target: String) {
    app::shared().run_shell(move || {
        let file = HSTRING::from(target.as_str());
        // SAFETY: valid NUL-terminated strings for the duration of the call.
        let (h, err) = unsafe {
            let h = ShellExecuteW(None, w!("runas"), &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
            (h, windows::Win32::Foundation::GetLastError())
        };
        if h.0 as isize > 32 || err == windows::Win32::Foundation::ERROR_CANCELLED {
            Ok(String::new())
        } else {
            Err(format!("Couldn't open {} as administrator", dock_icons::clean_stem_name(&target)))
        }
    });
}

/// Mutes or unmutes every sound session of an app, so they end up in one state.
fn toggle_app_mute(key: TileKey) {
    let Some((ids, mute)) = with_dock(|s| {
        let all = activity::sounds();
        let mine = activity::sessions_of(s.group(key)?, &s.groups, &all);
        let mute = mine.iter().any(|x| !x.muted);
        Some((mine.iter().filter(|x| x.muted != mute).map(|x| x.id.clone()).collect::<Vec<_>>(), mute))
    })
    .flatten() else {
        return;
    };
    app::shared().audio_lane.quiet(move |m, _| ids.iter().try_for_each(|id| m.toggle_session_mute(id).map(drop)));
    with_dock(|s| s.sound.insert(key, if mute { Sound::Muted } else { Sound::Playing }));
    repaint();
    poll_sound();
}

/// Ctrl+wheel on a tile: that app's volume, named in the label.
pub(super) fn app_volume(key: TileKey, delta: i16) {
    let step = with_dock(|s| activity::notches(&mut s.wheel, delta)).unwrap_or(0) * 4;
    if step == 0 {
        return;
    }
    let Some((name, ids, pct)) = with_dock(|s| {
        let g = s.group(key)?;
        let all = activity::sounds();
        let mine = activity::sessions_of(g, &s.groups, &all);
        let pct = i32::from(mine.iter().map(|x| x.volume_pct).max()?);
        Some((g.display_name.clone(), mine.iter().map(|x| x.id.clone()).collect::<Vec<_>>(), (pct + step).clamp(0, 100) as u8))
    })
    .flatten() else {
        show_text(key, "No sound playing".into(), false);
        return;
    };
    activity::set_volume(&ids, pct);
    for id in ids {
        app::shared().set_volume(crate::worker::VolTarget::Session(id), pct);
    }
    show_text(key, format!("{name} \u{B7} {pct}%"), false);
}

fn uac_declined(err: &str) -> bool {
    err.ends_with("elevation cancelled")
}

/// A stack item opens with its Windows handler.
pub(super) fn open_item(path: String) {
    shell_open(path, None);
}

fn reveal(path: String) {
    app::open_folder(std::path::Path::new(&path));
}

/// Launches an app once per in-flight launch (B3) with a single bounce.
fn launch(key: TileKey, target: String, ident: String) {
    let ok = with_dock(|s| {
        let ok = s.launching.begin(&ident, Instant::now());
        if ok {
            s.motion.kick((key, CH_BOUNCE), BOUNCE_KICK, HOP);
            aura_launch(&mut s.auras, key, s.motion.enabled);
            if let Some((w, _)) = indicator_target(s, key) {
                s.motion.to((key, CH_IND), w, preset::HOVER);
            }
        }
        ok
    })
    .unwrap_or(false);
    if ok {
        // A command line is not an app the launcher could list or place.
        let command = aether_system::web_app::split_command(&target).is_some();
        if !command {
            app::shared().record_app_use(target.clone(), 2);
        }
        if command || !crate::launch_layouts::launch_pin(&target) {
            shell_open(target, None);
        }
        request_frames();
        repaint();
    }
}

/// Middle click / Shift+Enter: a new window (never a kill).
pub(super) fn new_window(key: TileKey) {
    let Some(g) = with_dock(|s| s.group(key).cloned()).flatten() else { return };
    if let Some(t) = g.launch_target() {
        launch(key, t, g.identity());
    }
}

/// Primary click with modifiers, as on the Windows taskbar: Shift opens a new window, Ctrl+Shift
/// starts the app elevated and Ctrl steps through its windows.
pub(super) fn click_with(key: TileKey, shift: bool, ctrl: bool) {
    let g = with_dock(|s| s.group(key).cloned()).flatten();
    match (g, shift, ctrl) {
        (Some(g), true, true) => match (g.terminal_target(), g.admin_target()) {
            (Some(t), _) => open_terminal_admin(t),
            (None, Some(t)) => run_as_admin(t),
            (None, None) => new_window(key),
        },
        (Some(_), true, false) => new_window(key),
        (Some(g), false, true) if g.windows.len() > 1 => cycle(key, true),
        _ => click_tile(key),
    }
}

/// Primary click on a tile.
pub(super) fn click_tile(key: TileKey) {
    match key {
        TileKey::Apps => {
            stacks::close(true);
            crate::launcher_window::toggle_mode(LauncherMode::Apps);
        }
        TileKey::Trash => app::open_recycle_bin(),
        TileKey::More => {
            if let Some(m) = menu_for(Some(TileKey::More), false) {
                open_menu(m);
            }
        }
        TileKey::Stack(k) => stacks::toggle(PopKind::Stack(k)),
        TileKey::App(_) => click_app(key),
    }
}

/// B2: 0 windows → launch; 1 → activate, or minimize when it is already in front; several →
/// the window picker when the app is in front, else its most recent window.
fn click_app(key: TileKey) {
    let Some(g) = with_dock(|s| s.group(key).cloned()).flatten() else { return };
    with_dock(|s| s.cycle.reset());
    match g.windows.len() {
        0 => {
            if let Some(t) = g.launch_target() {
                launch(key, t, g.identity());
            }
        }
        1 => {
            let w = &g.windows[0];
            if w.is_active && !w.is_minimized && super::activation::can_minimize(HWND(w.hwnd as *mut _)) {
                minimize_window(w.hwnd);
            } else {
                activate_window(w.hwnd);
            }
        }
        _ => {
            if g.is_active() {
                stacks::toggle(PopKind::Windows(key));
            } else {
                stacks::close(true);
                activate_window(g.windows[0].hwnd);
            }
        }
    }
}

/// Win+1..9 (`index` `0..=8` = the digit minus one): the n-th visible app, pins first. Not running → launch; in front → minimize (one window) or the next window (several);
/// otherwise its most recent window. Works while the Dock is hidden or off (pins + live windows).
pub fn activate_index(index: u8) {
    let cfg = app::config();
    // Without the Dock its window hooks are off, so groups and the cache go stale: enumerate.
    let live = cfg.dock.enabled && DOCK_HWND.load(Ordering::Acquire) != 0;
    let key = with_dock(|s| {
        if s.groups.is_empty() || !live {
            let cached = if live { window_cache().lock().clone() } else { None };
            let running = cached.unwrap_or_else(enumerate_windows);
            let mut groups = configured_groups(&cfg.dock, mru_sorted(running), &[]);
            apply_names(&mut groups);
            s.groups = Arc::new(groups);
        }
        match s.geom.as_ref().filter(|_| live) {
            Some(g) => {
                let tiles: Vec<Tile> = g.tiles.iter().map(|(t, _)| *t).collect();
                nth_app(&tiles, usize::from(index))
            }
            None => nth_app(&build_tiles(&s.groups, &cfg.dock, false), usize::from(index)),
        }
    })
    .flatten();
    let Some(key) = key else { return };
    let Some(g) = with_dock(|s| s.group(key).cloned()).flatten() else { return };
    match (g.windows.len(), g.is_active()) {
        (0, _) => {
            with_dock(|s| s.cycle.reset());
            if let Some(t) = g.launch_target() {
                launch(key, t, g.identity());
            }
        }
        (1, true) if !g.windows[0].is_minimized => {
            with_dock(|s| s.cycle.reset());
            minimize_window(g.windows[0].hwnd);
        }
        (n, true) if n > 1 => cycle(key, true),
        _ => {
            with_dock(|s| s.cycle.reset());
            activate_window(g.windows[0].hwnd);
        }
    }
}

/// Wheel / repeated cycling through an app's windows on the frozen 2 s ring (B2).
pub(super) fn cycle(key: TileKey, forward: bool) {
    let next = with_dock(|s| {
        let mru: Vec<isize> = s.group(key)?.windows.iter().map(|w| w.hwnd).collect();
        if mru.len() < 2 {
            return None;
        }
        s.cycle.step(key, &mru, forward, Instant::now())
    })
    .flatten();
    if let Some(h) = next {
        activate_window(h);
    }
}

// ---- Stacks / trash / flash hooks ------------------------------------------------------------

/// A new capture landed in a stack folder: unseen badge, one bounce, and the tile's screen rect
/// as the capture card's anchor while the Dock is up.
pub fn on_stack_capture(kind: aether_system::folder_watch::DropKind, path: &std::path::Path) -> Option<RECT> {
    let mut anchor = None;
    for h in hosts() {
        let rect = scoped(&h, || capture_local(kind, path));
        anchor = anchor.or(rect);
    }
    anchor
}

fn capture_local(kind: aether_system::folder_watch::DropKind, path: &std::path::Path) -> Option<RECT> {
    let stack = StackKind::from_drop(kind)?;
    let path = path.to_string_lossy().into_owned();
    let open = stacks::open_kind();
    let appeared = with_dock(|s| {
        let st = &mut s.stacks[stack.index()];
        let first = st.latest.is_none();
        st.latest = Some(path);
        if open != Some(PopKind::Stack(stack)) {
            st.unseen = st.unseen.saturating_add(1);
        }
        first && stack == StackKind::Screenshots && s.geom.as_ref().is_some_and(|g| g.tile(TileKey::Stack(stack)).is_none())
    })
    .unwrap_or(false);
    if !is_visible() {
        return None;
    }
    if appeared {
        relayout();
    }
    let rect = with_dock(|s| {
        s.motion.kick((TileKey::Stack(stack), CH_BOUNCE), BOUNCE_KICK, HOP);
        let g = s.geom.as_ref()?;
        let (_, m) = g.tile(TileKey::Stack(stack))?;
        Some(g.to_screen(s.origin, g.icon_rect(m, 0.0)))
    })
    .flatten();
    request_frames();
    paint();
    rect
}

/// `WM_APP_SHELL_FLASH`: the app owning `target` asks for attention.
pub fn on_shell_flash(target: isize) {
    each(|| flash_local(target));
}

fn flash_local(target: isize) {
    let changed = with_dock(|s| {
        let key = s.groups.iter().find(|g| g.windows.iter().any(|w| w.hwnd == target) && !g.is_active()).map(|g| g.key())?;
        if !s.flash.contains(&key) {
            s.flash.push(key);
        }
        s.motion.to((key, CH_IND), layout::IND_ACTIVE, preset::HOVER);
        s.motion.kick((key, CH_BOUNCE), BOUNCE_KICK * 0.6, HOP);
        Some(())
    })
    .flatten();
    if changed.is_some() && is_visible() {
        request_frames();
        paint();
    }
}

fn request_recycle_state() {
    let hwnd = DOCK_HWND.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    app::shared().run_quiet(move || {
        let st = aether_system::recycle::state();
        // SAFETY: posting to the Dock window (a stale handle just fails).
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_DOCK_RECYCLE, WPARAM(st.items as usize), LPARAM(0));
        }
        Ok(())
    });
}

/// `WM_APP_RECYCLE_CHANGED` (`SHCNRF_NewDelivery`: the lock must be taken and released).
fn on_recycle_changed(wp: WPARAM, lp: LPARAM) {
    // SAFETY: NewDelivery hands a shared-memory lock owned by the shell; released right away.
    unsafe {
        let lock = SHChangeNotification_Lock(HANDLE(wp.0 as *mut _), lp.0 as u32, None, None);
        if !lock.is_invalid() {
            let _ = SHChangeNotification_Unlock(lock);
        }
    }
    request_recycle_state();
}

// ---- External drops --------------------------------------------------------------------------

/// `WM_APP_DOCK_DROP`: pin / open-with / recycle.
pub(super) fn handle_drop(payload: crate::ole_drop::DropPayload) {
    let (x, y) = payload.pt;
    if let Some(h) = hosts().into_iter().find(|h| h.state.try_borrow().is_ok_and(|s| {
        let r = s.monitor.rect;
        s.visible && x >= r.left && x < r.right && y >= r.top && y < r.bottom
    })) {
        scoped(&h, || drop_local(payload));
    }
}

fn drop_local(payload: crate::ole_drop::DropPayload) {
    let target = with_dock(|s| payload.slot.and_then(|i| s.drop_targets.get(i).copied())).flatten();
    let open_with = match target {
        Some(ZoneTarget::Tile(k)) => with_dock(|s| s.group(k).and_then(|g| g.open_with_exe())).flatten(),
        _ => None,
    };
    with_dock(|s| {
        s.drop_hover = None;
        s.spring = SpringLoad::default();
    });
    match dock_drop::decide(&payload.paths, target, open_with) {
        DropAction::Pin { paths, index } => {
            app::edit_config(|c| {
                let mut at = index;
                for p in paths {
                    c.dock.pin_apps = super::state::pins_with(&c.dock.pin_apps, &p, at);
                    at = at.saturating_add(1);
                }
            });
            refresh_config();
        }
        DropAction::OpenWith { exe, paths } => shell_open(exe, Some(dock_drop::quoted_args(&paths))),
        DropAction::Recycle(paths) => {
            app::shared().run(move || aether_system::recycle::recycle_paths(&paths).map(|_| "Moved to the Recycle Bin".into()));
        }
        DropAction::None => {}
    }
    repaint();
}

/// A foreign capture started (possibly a file drag): watch the OLE session while it lasts.
fn on_capture_start() {
    if is_visible() {
        // SAFETY: one-shot polling of the in-process OLE drop session; stops itself.
        unsafe {
            SetTimer(Some(dock_hwnd()), TIMER_DRAGWATCH, DRAGWATCH_MS, None);
        }
    }
}

fn on_dragwatch() {
    let hwnd = dock_hwnd();
    let session = crate::ole_drop::session();
    // SAFETY: stateless key-state query.
    let button = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x01) } as u16 & 0x8000 != 0;
    let now = Instant::now();
    let res = with_dock(|s| {
        let hovered = session.slot.and_then(|i| s.drop_targets.get(i).copied()).and_then(|t| match t {
            ZoneTarget::Tile(k) => Some(k),
            ZoneTarget::Gap(_) => None,
        });
        let hovered = hovered.filter(|_| session.accept);
        let changed = s.drop_hover != hovered;
        s.drop_hover = hovered;
        let fire = s.spring.hover(hovered.filter(|k| k.is_app()), now);
        let win = fire.and_then(|k| s.group(k)).and_then(|g| g.windows.first()).map(|w| w.hwnd);
        (changed, win)
    });
    let Some((changed, win)) = res else { return };
    if let Some(h) = win {
        activate_window(h);
    }
    if changed {
        paint();
    }
    if !button && !session.accept {
        app::stop_timer(hwnd, TIMER_DRAGWATCH);
        with_dock(|s| s.spring = SpringLoad::default());
    }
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
                TIMER_FOLLOW => on_follow_timer(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_hints_name_the_app_first_then_show_its_windows() {
        assert!(!preview_worthy(0) && preview_worthy(1) && preview_worthy(2));
        assert!(label_delay(false) < label_delay(true), "inline labels already name the tile");
        assert!(label_delay(false) >= 300 && PREVIEW_DELAY_MS >= label_delay(false));
        // A press, menu or drag drops a window list that has not opened yet.
        with_dock(|s| {
            s.preview_pending = Some(TileKey::App(1));
            s.label.pending = Some(TileKey::App(1));
            drop_hints(s);
            assert!(s.preview_pending.is_none() && s.label.pending.is_none());
        })
        .unwrap();
    }

    #[test]
    fn hover_clears_fast_and_hops_do_not_ring() {
        let mut out = HOVER_OUT.spring(1.0);
        out.set(0.0);
        (0..6).for_each(|_| { out.step(1.0 / 60.0); });
        assert!(out.value() < 0.1, "released within 100 ms: {}", out.value());
        let mut hop = HOP.spring(0.0);
        hop.v = BOUNCE_KICK;
        let (mut hi, mut lo) = (0.0f32, 0.0f32);
        for _ in 0..120 {
            hop.step(1.0 / 120.0);
            (hi, lo) = (hi.max(hop.value()), lo.min(hop.value()));
        }
        assert!(hi > 3.0 && -lo < hi * 0.12, "one hop: {hi} / {lo}");
    }

    #[test]
    fn declined_uac_is_silent_but_failures_are_not() {
        assert!(uac_declined("wt.exe: access denied or elevation cancelled"));
        assert!(!uac_declined("wt.exe: file not found"));
    }

    #[test]
    fn paced_frames_release_once_hover_label_and_magnification_settle() {
        with_dock(|s| {
            s.visible = true;
            s.motion.enabled = true;
            s.slots.set_animate(true);
            s.label.pill.set_animate(true);
            // Hover lift + magnification, a press, the label fade and pill glide all in flight.
            s.motion.to((TileKey::Apps, CH_HOVER), 1.0, preset::HOVER);
            s.motion.to((TileKey::Trash, CH_PRESS), 1.0, preset::PRESS);
            s.label.fade.set(1.0);
            s.label.pill.to(Rect::new(0.0, 0.0, 80.0, 28.0));
            s.label.pill.to(Rect::new(60.0, 0.0, 80.0, 28.0));
            // A launch bloom and an activation bloom (with its rest rim) in flight too.
            aura_launch(&mut s.auras, TileKey::Trash, true);
            let mut a = AuraBloom::default();
            a.trigger();
            a.set_rest(AURA_REST);
            s.auras.insert(TileKey::Apps, a);
        });
        host().frames.set(true);
        FRAMES_ON.store(true, Ordering::Release);
        frame::request(Client::Dock, RateCap::Monitor);
        let mut n = 0;
        while FRAMES_ON.load(Ordering::Acquire) {
            on_frame(FrameInfo { dt: 1.0 / 60.0, hz: 60.0, frame: n });
            n += 1;
            assert!(n < 120, "settles within 2 s");
        }
        crate::control_center::pop::test_util::assert_zero_subscribers();
    }

    fn mon(l: i32, t: i32, r: i32, b: i32) -> Monitor {
        Monitor { rect: RECT { left: l, top: t, right: r, bottom: b }, work: RECT { left: l, top: t, right: r, bottom: b - 48 }, dpi: 96, ..Monitor::default() }
    }

    #[test]
    fn edge_visit_can_transfer_an_idle_dock_but_preserves_active_input() {
        let dock = Rc::<DockHost>::default();
        EXTRA.with(|list| list.borrow_mut().push(dock.clone()));
        scoped(&dock, || {
            with_dock(|s| {
                s.visible = true;
                s.monitor = mon(-1920, 0, 0, 1080);
            });
            assert!(edge_occupied((-1, 1079)));
            assert!(!edge_occupied((0, 1079)));
            dock.keyboard.set(true);
            assert!(edge_occupied((900, 1079)));
            dock.keyboard.set(false);
            with_dock(|s| s.menu_open = true);
            assert!(edge_occupied((900, 1079)));
        });
        assert!(edge_occupied((900, 1079)), "a menu on an extra host protects it");
        EXTRA.with(|list| list.borrow_mut().clear());
    }

    #[test]
    fn automatic_follow_can_move_a_locked_dock_but_pinned_hosts_stay_put() {
        let mut dock = aether_types::DockConfig { enabled: true, multi_monitor: true, auto_hide: false, ..Default::default() };
        assert!(follows_request(&dock));
        dock.displays.push("right".into());
        assert!(!follows_request(&dock));
        dock.displays.clear();
        dock.multi_monitor = false;
        assert!(!follows_request(&dock));
        dock.auto_hide = true;
        assert!(follows_request(&dock));
        (dock.auto_hide, dock.lock_position) = (false, true);
        assert!(follows_request(&dock), "a lock uses one host, shown where it is locked");
    }

    #[test]
    fn independent_dock_windows_route_nested_callbacks() {
        let first = host();
        let other = Rc::<DockHost>::default();
        first.hwnd.set(HWND(101 as *mut _));
        other.hwnd.set(HWND(102 as *mut _));
        other.pop.set(HWND(103 as *mut _));
        EXTRA.with(|v| v.borrow_mut().push(other.clone()));
        with_dock(|s| s.trash_items = 1);
        for_window(other.pop.get(), || {
            with_dock(|s| {
                s.trash_items = 2;
                for_window(first.hwnd.get(), || assert_eq!(with_dock(|s| s.trash_items), Some(1)));
                assert_eq!(dock_hwnd(), other.hwnd.get());
            });
        });
        assert_eq!(dock_hwnd(), first.hwnd.get());
        assert_eq!(for_window(other.hwnd.get(), || with_dock(|s| s.trash_items)), Some(2));
        EXTRA.with(|v| v.borrow_mut().clear());
        first.hwnd.set(HWND::default());
    }

    #[test]
    fn title_and_window_refreshes_use_their_own_timers() {
        let ids = [TIMER_REFRESH, TIMER_AUTOHIDE, TIMER_LABEL, TIMER_ICON, TIMER_DRAGWATCH, TIMER_PREVIEW, TIMER_FOLLOW, TIMER_TITLES, TIMER_SOUND, TIMER_NUMBERS];
        assert!((1..ids.len()).all(|i| !ids[i..].contains(&ids[i - 1])));
        assert!(TITLES_MS > REFRESH_MS, "an animated title never re-reads every window at its own pace");
    }

    /// Read the real topology and test native dispatch without showing windows,
    /// reserving work areas or loading the interactive user's configuration.
    #[test]
    #[ignore = "requires an interactive extended Windows desktop"]
    fn native_dual_display_routing() {
        let screens = appbar::enumerate_info();
        let ids = appbar::all_indices(&screens);
        assert!(ids.len() >= 2, "connect two extended displays");
        let ids: Vec<_> = ids.iter().take(2).map(|&i| screens[i].id().to_owned()).collect();
        let targets = selected_monitors(&screens, &ids, false);
        assert_eq!(targets.len(), 2);
        let mut cfg = aether_types::Config::default();
        cfg.animations_enabled = false;
        app::init_shared(aether_config::ConfigStore::in_memory(cfg), false);
        EXTRA.with(|v| v.borrow_mut().push(Rc::default()));
        let list = hosts();
        let mut handles = Vec::new();
        for (h, target) in list.iter().zip(&targets) {
            scoped(h, || {
                let hwnd = create().unwrap();
                handles.push(hwnd);
                with_dock(|s| s.monitor = target.clone());
                relayout();
                let g = with_dock(|s| s.geom.clone()).flatten().unwrap();
                let (x, y) = g.origin;
                let r = g.to_screen(g.origin, g.body);
                assert!(r.left >= target.rect.left && r.right <= target.rect.right);
                assert!(r.top >= target.rect.top && r.bottom <= target.rect.bottom);
                with_dock(|s| s.origin = (x, y));
                // SAFETY: position our own hidden tool window only.
                unsafe {
                    SetWindowPos(hwnd, None, x, y, g.phys.0, g.phys.1, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
                    assert!(!IsWindowVisible(hwnd).as_bool());
                }
            });
        }
        assert_ne!(handles[0], handles[1]);
        for (idx, &hwnd) in handles.iter().enumerate() {
            let r = scoped(&list[idx], || with_dock(|s| {
                let g = s.geom.as_ref().unwrap();
                g.to_screen(g.origin, g.body)
            }).unwrap());
            let point = |x: i32, y: i32| LPARAM(((y as u16 as usize) << 16 | x as u16 as usize) as isize);
            // SAFETY: synchronous hit testing of a window created by this test thread.
            let hit = unsafe { SendMessageW(hwnd, WM_NCHITTEST, None, Some(point((r.left+r.right)/2, (r.top+r.bottom)/2))) };
            assert_eq!(hit.0, HTCLIENT as isize);
        }
        teardown();
        for hwnd in handles {
            // SAFETY: test reads liveness only.
            assert!(!unsafe { IsWindow(Some(hwnd)) }.as_bool());
        }
    }

    #[test]
    fn reserved_strip_is_added_back_to_the_work_area_on_every_edge() {
        let m = mon(0, 0, 1920, 1080);
        assert_eq!(effective_work(&m, None, DockPosition::Bottom), m.work);
        let mut left = m.clone();
        left.work.left = 84;
        let strip = RECT { left: 0, top: 0, right: 84, bottom: 1032 };
        assert_eq!(effective_work(&left, Some(strip), DockPosition::Left).left, 0);
        let mut right = m.clone();
        right.work.right = 1836;
        let strip = RECT { left: 1836, top: 0, right: 1920, bottom: 1032 };
        assert_eq!(effective_work(&right, Some(strip), DockPosition::Right).right, 1920);
        let strip = RECT { left: 0, top: 948, right: 1920, bottom: 1032 };
        let mut bottom = m.clone();
        bottom.work.bottom = 948;
        assert_eq!(effective_work(&bottom, Some(strip), DockPosition::Bottom).bottom, 1032);
        // Releasing the strip restores the work area at once.
        with_dock(|s| (s.monitor, s.reserved, s.pos) = (bottom, Some(strip), Some(DockPosition::Bottom)));
        unreserve();
        assert_eq!(with_dock(|s| (s.monitor.work.bottom, s.reserved)), Some((1032, None)));
    }

    #[test]
    #[ignore = "draws this PC's own Dock (settings, open windows, icons) into AETHER_DISPLAY_PROOFS"]
    fn native_own_dock_proof() {
        // SAFETY: test-thread COM for the window property stores.
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        let cfg = aether_config::load_readonly().config;
        app::init_shared(aether_config::ConfigStore::in_memory(cfg.clone()), false);
        let groups = configured_groups(&cfg.dock, mru_sorted(enumerate_windows()), &[]);
        // Open web apps show their site's icon once it stayed the same for two looks.
        let sites = open_sites(&groups);
        for _ in 0..if sites.is_empty() { 0 } else { 3 } {
            web::look(&sites);
            std::thread::sleep(Duration::from_millis(2100));
        }
        for g in groups.iter().filter(|g| g.site.is_some() && !g.windows.is_empty()) {
            println!("web app {} ({:?}): icon {}", g.display_name, g.site, g.site.as_deref().and_then(web::site_icon).is_some());
        }
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let mut s = DockState { groups: Arc::new(groups), ..Default::default() };
        for (theme, pos, flush, dpi) in [
            (cfg.theme, DockPosition::Left, true, 96),
            (cfg.theme, DockPosition::Bottom, false, 144),
            (aether_types::ThemeName::Snow, DockPosition::Bottom, false, 144),
            (aether_types::ThemeName::TokyoNight, DockPosition::Left, true, 144),
        ] {
            let tokens = DesignTokens::from_config(&aether_types::Config { theme, ..cfg.clone() });
            let pal = tokens.palette;
            let work = RECT { left: 0, top: 40, right: 2560, bottom: 1000 };
            let tiles = build_tiles(&s.groups, &cfg.dock, false);
            let g = layout::compute_with_labels(&tiles, Screen { work, dpi, seam: false }, pos, cfg.dock.icon_size, 0, 0.0, flush);
            let px = ui_icons::px_bucket((g.icon * g.scale()).round() as u32);
            let groups = s.groups.clone();
            let until = Instant::now() + Duration::from_secs(8);
            for g in groups.iter() {
                app_art(&mut s, g, px, &pal, Instant::now());
            }
            while s.icons.pending_count() > 0 && Instant::now() < until {
                s.icons.drain();
                std::thread::sleep(Duration::from_millis(20));
            }
            let mut n = 0;
            let shown: Vec<Tile> = g.tiles.iter().map(|(t, _)| *t).collect();
            let views: Vec<TileView> = g.tiles.iter().map(|(t, m)| {
                let grp = t.group.map(|i| &groups[i]);
                let (art, plate) = match (grp, t.key) {
                    (Some(x), _) => { let (a, p, _) = app_art(&mut s, x, px, &pal, Instant::now()); (a, p) }
                    (_, TileKey::Apps) => (TileArt::Glyph { glyph: GLYPH_APPS, ink: pal.text }, false),
                    _ => (TileArt::Downloads, false),
                };
                let windows = grp.map_or(0, |x| x.windows.len() as u8);
                n += usize::from(windows > 0);
                let active = windows > 0 && n == 2;
                TileView {
                    key: t.key, main: *m, rest: *m, lift: 0.0, scale: 1.0, magnify: 1.0, wash: 0.0, alpha: 1.0, art, plate,
                    fill: if active { ThemePalette::with_alpha(pal.text, render::ACTIVE_FILL) } else { 0 },
                    indicator: (windows > 0).then_some(if active { (layout::IND_ACTIVE, pal.accent) } else { (layout::IND_INACTIVE, pal.text) }),
                    window_count: windows, inline_label: None, badge: if n == 1 && windows > 0 { 3 } else { 0 },
                    sound: active.then_some(Sound::Playing), digit: if theme == aether_types::ThemeName::Snow { digit_of(&shown, t.key) } else { None }, selected: false, aura: Default::default(),
                }
            }).collect();
            let shadow = BakedShadow::new((render::surface_radius(&tokens, &g) * g.scale()) as i32, dpi, tokens.shadow_strength).cmds(g.body);
            let c = render::build(&tokens, &g, &views, None, None, &shadow);
            crate::d2d::review_scene(&gfx, &tokens, &c.cmds, g.canvas, dpi, &format!("own-dock-{}-{}", tokens.theme.label().to_lowercase(), if flush { "strip" } else { "float" }));
        }
    }

    #[test]
    fn shell_surfaces_are_never_dock_apps() {
        for c in ["Progman", "WorkerW", "Shell_TrayWnd", "AetherShellDock", "Windows.UI.Core.CoreWindow"] {
            assert!(is_excluded_class(c), "{c}");
        }
        assert!(!is_excluded_class("Chrome_WidgetWin_1"));
        assert!(!is_excluded_class("ApplicationFrameWindow"));
    }

    fn item(hwnd: isize, exe: &str, active: bool) -> DockAppItem {
        DockAppItem { hwnd, pid: hwnd as u32, title: exe.into(), exe_path: format!(r"C:\Apps\{exe}.exe"), is_active: active, ..DockAppItem::default() }
    }

    #[test]
    fn pinned_and_unpinned_running_apps_both_show() {
        let pins = vec![r"C:\Apps\editor.exe".to_string(), r"C:\Apps\mail.exe".to_string()];
        // A pins-only Dock (built before the first enumeration) gains the live windows on merge.
        let first = merged_groups(&pins, Some(Vec::new()), &[]);
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|g| !g.is_running()));
        let live = vec![item(10, "editor", false), item(20, "browser", true), item(30, "terminal", false)];
        let merged = merged_groups(&pins, Some(live), &first);
        assert_eq!(merged.len(), 4, "2 pins (one running) + 2 unpinned running apps: {merged:?}");
        assert!(merged.iter().filter(|g| g.is_running()).count() == 3);
        assert!(merged.iter().any(|g| g.spec.is_none() && g.windows.iter().any(|w| w.hwnd == 20)));
        assert!(merged.iter().any(|g| g.spec.is_some() && g.windows.iter().any(|w| w.hwnd == 10)));
        // No fresh enumeration: the known windows survive a re-merge.
        let again = merged_groups(&pins, None, &merged);
        assert_eq!(again, merged);
    }

    #[test]
    fn auras_bloom_on_activation_rest_while_active_and_release_the_pacer() {
        let pins = vec![r"C:\Apps\editor.exe".to_string()];
        let mut groups = build_groups(&pins, vec![item(10, "editor", false), item(20, "browser", true)]);
        let mut auras = HashMap::new();
        assert!(sync_auras(&mut auras, &groups, true));
        let active = groups.iter().find(|g| g.is_active()).unwrap().key();
        assert_eq!(auras.len(), 1);
        assert!(auras[&active].is_moving());
        // Settles in finite frames to a static rest rim: zero motion, the pacer can stop.
        let mut n = 0;
        while step_auras(&mut auras, 1.0 / 60.0) {
            n += 1;
            assert!(n < 120);
        }
        assert!(!auras[&active].is_moving());
        assert!((auras[&active].frame().intensity - AURA_REST).abs() < 1e-6);
        assert_eq!(auras[&active].frame().bloom, 0.0);
        assert!(!sync_auras(&mut auras, &groups, true), "steady state changes nothing");
        // Focus moves to the editor: it blooms, the browser rim goes off and is dropped.
        for g in &mut groups {
            for w in &mut g.windows {
                w.is_active = w.hwnd == 10;
            }
        }
        assert!(sync_auras(&mut auras, &groups, true));
        while step_auras(&mut auras, 1.0 / 60.0) {}
        assert_eq!(auras.len(), 1);
        assert!(!auras.contains_key(&active));
        // Animations off: blooms jump straight to rest (never moving).
        let mut still = HashMap::new();
        sync_auras(&mut still, &groups, false);
        assert!(still.values().all(|a| !a.is_moving()));
        assert!(!step_auras(&mut still, 1.0 / 60.0));
        // A launch bloom on an inactive tile ends fully off and is dropped.
        aura_launch(&mut still, TileKey::Trash, true);
        while step_auras(&mut still, 1.0 / 60.0) {}
        assert!(!still.contains_key(&TileKey::Trash));
        crate::control_center::pop::test_util::assert_zero_subscribers();
    }

    #[test]
    fn dock_channels_are_distinct() {
        let all = [CH_HOVER, CH_PRESS, CH_BOUNCE, CH_IND];
        for (i, a) in all.iter().enumerate() {
            assert!(all[i + 1..].iter().all(|b| b != a));
        }
        assert!(LABEL_DELAY_MS == 400 && LABEL_WARM.as_millis() == 500);

    }

    #[test]
    fn maximized_framed_windows_are_not_fullscreen() {
        let popup = WS_POPUP.0 | WS_VISIBLE.0;
        assert!(fullscreen_frame(popup, false), "borderless fullscreen");
        assert!(fullscreen_frame(popup, true), "maximized borderless game");
        assert!(!fullscreen_frame(WS_OVERLAPPEDWINDOW.0, true), "maximized captioned app");
        assert!(!fullscreen_frame(WS_POPUP.0 | WS_THICKFRAME.0, true), "maximized frameless Electron/CEF app");
        assert!(fullscreen_frame(WS_POPUP.0 | WS_THICKFRAME.0, false), "covering, not maximized");
    }

    #[test]
    fn concealed_or_offscreen_docks_never_occupy_the_edge() {
        let mut s = DockState::default();
        s.monitor.rect = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(!occupies(&s, false, (960, 1079)), "hidden");
        s.visible = true;
        assert!(occupies(&s, false, (960, 1079)));
        assert!(!occupies(&s, false, (2500, 1079)), "another screen's edge stays free");
        assert!(occupies(&s, true, (2500, 1079)), "a keyboard session keeps its window");
        s.fs_hidden = true;
        assert!(!occupies(&s, true, (960, 1079)), "fullscreen-concealed Dock must not swallow the reveal");
    }
}
