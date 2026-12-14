//! UI-thread state and the actions shared by the bar, hub, launcher, hotkeys and tray.
//!
//! Many Win32 calls (`ShowWindow`, `SetForegroundWindow`, `TrackPopupMenu`…) re-enter window
//! procedures. State therefore lives in a `RefCell` that is only ever *try*-borrowed through
//! [`with_app`], and such calls are made while nothing is borrowed.
//!
//! Nothing here may block: anything touching COM, processes, sockets or disks goes to [`Shared`].

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use aether_launcher::LauncherEngine;
use aether_system as sys;
use aether_types::{
    ActionId, BarEdge, Config, DesignTokens, FramePacingStats, HubTab, ObsConfig, ObsSnapshot, PomodoroPhase,
    QuickActionKind, QuickActionPref, ScreenshotItem, ThemeName, VpnKind,
};
use aether_ui::overlay::capture_card::{Anchor, CaptureCard, CaptureCardHost, CaptureKind, CardAction};
use aether_ui::overlay::menu::{MenuEntry, MenuOutcome, MenuState};
use aether_ui::overlay::tooltip::TipSide;
use parking_lot::MutexGuard;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromRect, MonitorFromWindow, HDC, HMONITOR,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, ShellExecuteW, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use aether_ui::dirty::DirtyTracker;
use aether_ui::motion::{Anim, HoverBackdrop, PressFeedback};
use aether_ui::present::Presented;
use crate::anchor::BarAnchor;
use crate::appbar::{self, Monitor};
use crate::bar_ui::{self, BarData, HitAction};
use crate::d2d::{Gfx, Retained, Surface};
use crate::hotkeys::{self, Binding};
use crate::launcher_window::{self, Launcher};
use crate::overlay_window::{self, Overlay};
use crate::scene::{Font, Rect};
use aether_ui::scene::Rect as UiRect;
use crate::tray::{self, Tray, TrayCommand};
use crate::worker::{self, Shared, VolTarget};

pub const TIMER_CLOCK: usize = 1;
pub const TIMER_LAYOUT: usize = 2;
pub const TIMER_REPOSITION: usize = 3;
pub const TIMER_HOT_CORNERS: usize = 4;
pub const TIMER_TOAST: usize = 5;
// 6 was `TIMER_TASKBAR_CONFIRM` (v5.x); the single Keep/Revert session lives in `confirm` (v6.0).
/// One-shot step of the recording square's breathing alpha; armed only while it is visible.
pub const TIMER_REC_PULSE: usize = 7;
/// Delay before the bar tooltip shows.
pub const TIMER_BAR_TIP: usize = 8;
/// Capture card time-to-live.
pub const TIMER_CARD: usize = 9;
/// Deferred bar paint while a game has the focus (at most 1 paint per second).
pub const TIMER_COALESCE: usize = 10;

pub use crate::msg::WM_APP_CARD;

/// How long the Gaming pill keeps showing a hitch.
const HITCH_SHOW: Duration = Duration::from_secs(5);
/// Minimum spacing of bar paints while a game has the focus.
const COALESCE: Duration = Duration::from_secs(1);
/// Bar menu ids start above the tray menu's.
const BAR_MENU_BASE: u32 = 500;
/// Tooltip target id of the bar (the hub uses its own ids on the same host).
const BAR_TIP_ID: ActionId = ActionId(0xBA70);

/// `scripts` next to the installed exe; debug builds fall back to the repo's `scripts` folder.
pub fn scripts_dir() -> PathBuf {
    let installed = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.join("scripts")));
    #[cfg(debug_assertions)]
    if !installed.as_ref().is_some_and(|d| d.is_dir()) {
        return PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("scripts");
    }
    installed.unwrap_or_else(|| PathBuf::from("scripts"))
}

const DEBLOAT_SCRIPT: &str = "Debloat-Windows11.ps1";

/// Hitch bookkeeping of the Gaming pill (shared by every slot).
#[derive(Default)]
struct Hitch {
    /// Last seen `hitch_count` (`None` until the first paint, so old hitches never show).
    count: Option<u32>,
    last: Option<(Instant, f32)>,
}

impl Hitch {
    /// Longest recent hitch while it is still worth showing.
    fn track(&mut self, p: &FramePacingStats, game_active: bool, now: Instant) -> Option<f32> {
        let prev = self.count.replace(p.hitch_count);
        if !game_active {
            self.last = None;
            return None;
        }
        if prev.is_some_and(|c| p.hitch_count > c) && p.max_frame_ms >= bar_ui::HITCH_MS {
            self.last = Some((now, p.max_frame_ms));
            HITCH_UNTIL.set(Some(now + HITCH_SHOW));
        }
        self.last.filter(|(t, _)| now.saturating_duration_since(*t) < HITCH_SHOW).map(|(_, ms)| ms)
    }
}

/// Dirty-tracker keys of the two non-pill items (pill keys are signatures of their module id).
const KEY_BACKGROUND: u64 = u64::MAX;
const KEY_BACKDROP: u64 = u64::MAX - 1;

/// State every bar slot shares: the island, toasts, the Shots pill, press feedback and the Quick
/// Action engine.
#[derive(Default)]
pub struct BarShared {
    pub island: crate::island::IslandAnim,
    pub toast: Option<Toast>,
    /// Subscribed to paced frames ([`crate::frame::Client::Bar`]) while something moves.
    animating: bool,
    pub wheel: i32,
    rec_pulse: bar_ui::RecPulse,
    rec_pulse_armed: bool,
    /// Latest screenshot shown by the Shots pill.
    pub shots_latest: Option<ScreenshotItem>,
    pub shots_unseen: u32,
    shots_pulse: Option<Instant>,
    hitch: Hitch,
    press: PressFeedback<HitAction>,
    /// Slot that owns the current press.
    press_slot: usize,
    pub quick: crate::quick_action::Engine,
    quick_seeded: bool,
    /// Slot of the last click: popover anchors and external `bar.rect` readers use it.
    pub anchor_slot: usize,
    /// Slot on the foreground window's monitor: the only one drawing the island and toasts.
    pub live_slot: usize,
    uipi_hinted: bool,
    discovery_hinted: bool,
}

impl BarShared {
    fn shots_scale(&self) -> f32 {
        self.shots_pulse.map_or(1.0, |t| bar_ui::shots_pulse_scale(t.elapsed().as_secs_f32()))
    }

    fn shots_pulsing(&self) -> bool {
        self.shots_pulse.is_some_and(|t| t.elapsed().as_secs_f32() < bar_ui::SHOTS_PULSE_SECS)
    }
}

/// One bar window on one monitor, painted through a retained DIB.
#[derive(Default)]
pub struct BarSlot {
    pub hwnd: HWND,
    surface: Retained,
    /// `AETHER_OPAQUE_BAR=1` fallback.
    opaque: Surface,
    tracker: DirtyTracker<u64>,
    /// `(w, h, dpi)` of the last render.
    rendered: (i32, i32, u32),
    pub hits: Vec<(Rect, HitAction)>,
    pub hover: Option<HitAction>,
    pub tracking: bool,
    backdrop: HoverBackdrop<HitAction>,
    /// Content entrance `0..=1` (6 DIP slide + alpha) of a new slot.
    entrance: Anim,
    pub rect: RECT,
    pub monitor: Monitor,
    key: appbar::SlotKey,
    pub registered: bool,
    pub fullscreen: bool,
    /// A fullscreen game has the focus on this slot's monitor: no renders.
    pub suspended: bool,
    /// A render was skipped and is owed.
    pub dirty: bool,
    last_paint: Option<Instant>,
    /// Hover the tooltip text was built for (`None` = stale).
    tip_for: Option<Option<HitAction>>,
    tip: Option<String>,
    /// Clock pill bounds (DIPs) from the last render.
    clock: Option<Rect>,
}

impl BarSlot {
    fn new(hwnd: HWND, animate: bool) -> Self {
        let mut s = Self { hwnd, ..Default::default() };
        if animate {
            s.entrance.set(1.0);
        } else {
            s.entrance.snap(1.0);
        }
        s
    }

    fn set_monitor(&mut self, m: &appbar::MonitorInfo) {
        if self.monitor.dpi != m.dpi {
            self.surface.release();
            self.opaque.release();
        }
        self.monitor = m.monitor.clone();
        self.key = appbar::SlotKey::of(m);
        self.tracker.invalidate();
        self.tip_for = None;
    }

    /// Bar size in DIPs.
    fn size_dip(&self) -> (f32, f32) {
        let s = self.monitor.scale();
        ((self.rect.right - self.rect.left) as f32 / s, (self.rect.bottom - self.rect.top) as f32 / s)
    }

    /// DIP rect -> client pixels.
    fn client_px(&self, r: Rect) -> RECT {
        let s = self.monitor.scale();
        RECT {
            left: (r.x * s).floor() as i32,
            top: (r.y * s).floor() as i32,
            right: (r.right() * s).ceil() as i32,
            bottom: (r.bottom() * s).ceil() as i32,
        }
    }

    fn client_rect(&self) -> RECT {
        RECT { left: 0, top: 0, right: self.rect.right - self.rect.left, bottom: self.rect.bottom - self.rect.top }
    }

    /// Pill rect in screen pixels.
    pub fn pill_screen_rect(&self, action: HitAction) -> Option<RECT> {
        let (r, _) = self.hits.iter().find(|(_, a)| *a == action)?;
        let c = self.client_px(*r);
        let b = self.rect;
        Some(RECT { left: b.left + c.left, top: b.top + c.top, right: b.left + c.right, bottom: b.top + c.bottom })
    }

    /// An anchor on this slot at `pill` (screen pixels).
    pub fn anchor_at(&self, pill: RECT, edge: BarEdge) -> BarAnchor {
        BarAnchor {
            hwnd: self.hwnd,
            pill,
            monitor_rect: self.monitor.rect,
            work: self.monitor.work,
            dpi: self.monitor.dpi.max(96),
            edge,
        }
    }

    /// The anchor of `action`'s pill, else the bar's right end.
    pub fn anchor_for(&self, action: HitAction, edge: BarEdge) -> BarAnchor {
        let b = self.rect;
        let pill = self.pill_screen_rect(action).unwrap_or(RECT { left: b.right - 2, top: b.top, right: b.right, bottom: b.bottom });
        self.anchor_at(pill, edge)
    }

    fn hit(&self, lp: LPARAM) -> Option<HitAction> {
        crate::scene::hit_test(&self.hits, mouse_dip(lp, self.monitor.scale()))
    }

    fn motion(&self) -> bool {
        self.backdrop.is_moving() || !self.entrance.settled()
    }
}

/// The Top Bar: one [`BarSlot`] per targeted monitor. `slots[0]` is the controller window
/// (`windows().bar`: tray, hotkeys, Win key guard, clipboard listener, shell hook, timers) and is
/// never destroyed. Derefs to the anchor slot for code that predates multi-monitor bars.
pub struct Bar {
    pub shared: BarShared,
    pub slots: Vec<BarSlot>,
}

impl Bar {
    pub fn new(controller: HWND) -> Self {
        let shared = BarShared { quick: crate::quick_action::Engine::load(), ..BarShared::default() };
        Self { shared, slots: vec![BarSlot::new(controller, animations())] }
    }

    pub fn index_of(&self, hwnd: HWND) -> Option<usize> {
        self.slots.iter().position(|s| s.hwnd == hwnd)
    }

    pub fn slot_mut(&mut self, hwnd: HWND) -> Option<&mut BarSlot> {
        self.slots.iter_mut().find(|s| s.hwnd == hwnd)
    }

    pub fn any_fullscreen(&self) -> bool {
        self.slots.iter().any(|s| s.fullscreen)
    }

    fn all_suspended(&self) -> bool {
        self.slots.iter().all(|s| s.suspended)
    }

    fn live(&self) -> &BarSlot {
        &self.slots[self.shared.live_slot.min(self.slots.len() - 1)]
    }

    fn motion(&self) -> bool {
        self.shared.island.is_moving()
            || self.shared.press.is_moving()
            || self.shared.shots_pulsing()
            || self.slots.iter().any(BarSlot::motion)
    }
}

impl std::ops::Deref for Bar {
    type Target = BarSlot;

    fn deref(&self) -> &BarSlot {
        &self.slots[self.shared.anchor_slot.min(self.slots.len() - 1)]
    }
}

impl std::ops::DerefMut for Bar {
    fn deref_mut(&mut self) -> &mut BarSlot {
        let i = self.shared.anchor_slot.min(self.slots.len() - 1);
        &mut self.slots[i]
    }
}

pub struct App {
    pub gfx: Gfx,
    pub tray: Tray,
    pub tray_menu: aether_ui::overlay::menu::ContextMenuHost,
    pub hub_tooltip: aether_ui::overlay::tooltip::TooltipHost,
    pub bindings: Vec<Binding>,
    pub win_key: crate::win_key::WinKeyGuard,
    pub hot_corners: crate::hot_corners::HotCornerTracker,
    pub taskbar: crate::taskbar_ctl::TaskbarController,
    pub replay_toast: crate::replay_toast::ReplayToastManager,
    pub capture_card: CaptureCardHost,
    /// Captures held back while the user was busy, shown as one summary card afterwards.
    pub quiet_captures: Vec<CaptureCard>,
    pub bar: Bar,
    pub launcher: Launcher,
    pub overlay: Overlay,
    pub notes: sys::NotesStore,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Windows {
    pub bar: HWND,
    pub launcher: HWND,
    pub overlay: HWND,
}

thread_local! {
    /// Raw `HMONITOR` of the focused game window (`0` when no game has the focus).
    static GAME_MONITOR: Cell<isize> = const { Cell::new(0) };
    /// The Gaming pill shows a hitch until then; the clock ticks each second meanwhile.
    static HITCH_UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static WINDOWS: Cell<Windows> = const {
        Cell::new(Windows {
            bar: HWND(std::ptr::null_mut()),
            launcher: HWND(std::ptr::null_mut()),
            overlay: HWND(std::ptr::null_mut()),
        })
    };
}
static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();

/// Runs `f` on the app state; `None` when not initialised or already borrowed (re-entrancy).
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

pub fn install(app: App, windows: Windows) {
    WINDOWS.set(windows);
    APP.with(|a| *a.borrow_mut() = Some(app));
}

/// Drops all UI state (windows, popovers, Direct2D surfaces and COM objects must go before `OleUninitialize`).
pub fn uninstall() {
    crate::ai_flyout::teardown();
    crate::background_apps::teardown();
    crate::confirm_banner::teardown();
    crate::gaming_flyout::teardown();
    crate::island::teardown();
    crate::keyboard_flyout::teardown();
    crate::osd::teardown();
    crate::quick_captures::teardown();
    crate::sound_flyout::teardown();
    crate::today::teardown();
    crate::control_center::teardown();
    crate::dock::teardown();
    crate::settings_window::teardown();
    let wins = WINDOWS.get();
    for h in [wins.launcher, wins.overlay] {
        if !h.is_invalid() {
            // SAFETY: own shell windows on the UI thread.
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }
    stop_wm();
    crate::frame::uninstall();
    let app = APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.take()));
    drop(app);
    // Final release of the UI thread's shared Direct2D / DirectWrite factories before OleUninitialize.
    aether_ui::overlay::clear_thread_gfx();
}

pub fn windows() -> Windows {
    WINDOWS.get()
}

pub fn init_shared(store: aether_config::ConfigStore, running_elevated: bool) -> Arc<Shared> {
    RUNNING_ELEVATED.set(running_elevated);
    SHARED.get_or_init(|| Shared::from_store(store, running_elevated)).clone()
}

/// Panics only if called before [`init_shared`], which `main` does first.
pub fn shared() -> &'static Arc<Shared> {
    SHARED.get().expect("init_shared runs before any window exists")
}

pub fn config() -> Arc<Config> {
    shared().config.lock().clone()
}

/// Tokens of the config `Arc` they were built from. Holding that `Arc` makes `edit_config`'s
/// `make_mut` clone, so pointer equality means "unchanged".
type TokenCache = Option<(Arc<Config>, ThemeName, Arc<DesignTokens>)>;

thread_local! {
    static TOKENS: RefCell<TokenCache> = const { RefCell::new(None) };
    static RUNNING_ELEVATED: Cell<bool> = const { Cell::new(false) };
}

/// Design tokens of the live config, rebuilt only when the config `Arc` or theme changes.
pub fn tokens() -> Arc<DesignTokens> {
    let cfg = config();
    TOKENS.with(|t| {
        let mut t = t.borrow_mut();
        if let Some((c, theme, tok)) = t.as_ref() {
            if Arc::ptr_eq(c, &cfg) && *theme == cfg.theme {
                return tok.clone();
            }
        }
        let tok = Arc::new(DesignTokens::from_config(&cfg));
        *t = Some((cfg.clone(), cfg.theme, tok.clone()));
        tok
    })
}

/// Edits the live config and persists it in the background.
pub fn edit_config(f: impl FnOnce(&mut Config)) {
    f(Arc::make_mut(&mut *shared().config.lock()));
    shared().save_config();
    sync_config_mirrors();
}

/// Copies config values that other crates read from process-wide mirrors (startup, every edit,
/// reload).
pub fn sync_config_mirrors() {
    let manager = shared().config.lock().preferred_file_manager.clone();
    sys::screenshots::set_preferred_file_manager(&manager);
}

pub fn animations() -> bool {
    shared().config.lock().animations_enabled && aether_ui::motion::enabled()
}

pub fn invalidate(hwnd: HWND) {
    if !hwnd.is_invalid() {
        // SAFETY: own window.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

/// Completes Win32 `WM_PAINT` validation and clears `WFINTERNALPAINT` on `WS_EX_LAYERED`
/// windows (`ValidateRect` alone leaves internal paint flags set and causes a 100% CPU loop).
pub fn ack_paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: own window inside its `WM_PAINT` handler, nothing borrowed.
    unsafe {
        let _ = BeginPaint(hwnd, &mut ps);
        let _ = EndPaint(hwnd, &ps);
    }
}

pub fn post(hwnd: HWND, msg: u32) {
    // SAFETY: own window.
    unsafe {
        let _ = PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0));
    }
}

/// Subscribes (or re-caps) the bar to paced frames (`WM_AETHER_FRAME` via [`crate::frame`]);
/// [`App::bar_frame`] releases them once everything settles (0 Hz at rest).
fn start_bar_frames(cap: aether_ui::pacer::RateCap) {
    crate::frame::request(crate::frame::Client::Bar, cap);
}

fn stop_bar_frames() {
    crate::frame::release(crate::frame::Client::Bar);
}

/// Stops timer `id` of `hwnd`, also forgetting a pausable [`crate::frame::arm_timer`] one.
pub fn stop_timer(hwnd: HWND, id: usize) {
    crate::frame::disarm_timer(hwnd, id);
}

pub fn set_alpha(hwnd: HWND, alpha: u8) {
    // SAFETY: own layered window.
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    }
}

/// Hands the keyboard back to `previous` so a fading popup swallows no input. Returns `false`
/// when the popup owns the foreground but nothing can take it. Call with nothing borrowed.
pub fn yield_focus(hwnd: HWND, previous: HWND) -> bool {
    // SAFETY: queries plus activation of another window while we own the foreground.
    unsafe {
        if GetForegroundWindow() != hwnd {
            return true;
        }
        IsWindow(Some(previous)).as_bool()
            && IsWindowVisible(previous).as_bool()
            && SetForegroundWindow(previous).as_bool()
    }
}

/// Classifies `fg` relative to `self_hwnd` without borrowing `App` (safe inside `WM_APP_DISMISS`).
pub fn fg_class(fg: HWND, self_hwnd: HWND) -> crate::autohide::Fg {
    use crate::autohide::Fg;
    if fg.is_invalid() {
        return Fg::foreign(0);
    }
    if fg == self_hwnd {
        return Fg::SELF;
    }
    // SAFETY: stateless Win32 window queries on `fg`.
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == std::process::id() {
            let mut buf = [0u16; 64];
            let len = GetClassNameW(fg, &mut buf) as usize;
            if String::from_utf16_lossy(&buf[..len]) == "AetherUiOverlay" {
                return Fg::MENU;
            }
            return Fg::OWN;
        }
        let root = GetAncestor(fg, GA_ROOT);
        let root_raw = if root.is_invalid() { fg.0 as isize } else { root.0 as isize };
        Fg::foreign(root_raw)
    }
}

/// Moves a window without resizing, activating or restacking it. Call with nothing borrowed.
pub fn move_window(hwnd: HWND, x: i32, y: i32) {
    // SAFETY: own window.
    unsafe {
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Creates a hidden borderless popup window. No `CS_DROPSHADOW`: our rounded layered surfaces
/// draw their own soft shadow (`aether_ui::shadow::ShadowHost`); the legacy rectangular
/// `SysShadow` would freeze below them while `SurfaceReveal` slides or the window is dragged.
pub fn create_window(class: PCWSTR, title: PCWSTR, ex: WINDOW_EX_STYLE, proc: WNDPROC) -> windows::core::Result<HWND> {
    // SAFETY: class data outlives the call (static strings).
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: proc,
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(windows::core::Error::from_win32());
        }
        CreateWindowExW(
            ex | WS_EX_TOPMOST,
            class,
            title,
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

/// Client coordinates in `lp` converted to DIPs.
/// Requests `WM_MOUSELEAVE` for `hwnd` when the pointer leaves its client area.
pub fn track_leave(hwnd: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: valid struct pointing at our own window.
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

pub fn mouse_dip(lp: LPARAM, scale: f32) -> (f32, f32) {
    let (x, y) = lparam_point(lp);
    (x as f32 / scale, y as f32 / scale)
}

pub fn lparam_point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32)
}

// ---- Bar -----------------------------------------------------------------------------------

/// `AETHER_OPAQUE_BAR=1`: every slot paints full frames through `OpaqueSurface` in `WM_PAINT`.
fn opaque_bar() -> bool {
    static OPAQUE: OnceLock<bool> = OnceLock::new();
    *OPAQUE.get_or_init(|| std::env::var("AETHER_OPAQUE_BAR").is_ok_and(|v| v.trim() == "1"))
}

/// Entrance (slide + alpha) rate of a new slot (1/s).
const RATE_ENTRANCE: f32 = 12.0;

/// [`appbar::plan_slots`] adjusted so the controller slot 0 is never destroyed: it takes over the
/// first new monitor (or another kept slot's). Returns `(slot, monitor)` assignments with slot 0
/// first, monitors that need a new slot, and slots to destroy.
pub fn home_controller(plan: &appbar::SlotPlan) -> (Vec<(usize, usize)>, Vec<usize>, Vec<usize>) {
    let mut assign: Vec<(usize, usize)> = plan.keep.iter().map(|k| (k.slot, k.monitor)).collect();
    let mut create = plan.create.clone();
    let mut remove = plan.remove.clone();
    if !assign.iter().any(|(s, _)| *s == 0) {
        remove.retain(|s| *s != 0);
        if !create.is_empty() {
            assign.push((0, create.remove(0)));
        } else if let Some(pos) = assign.iter().position(|(s, _)| *s != 0) {
            remove.push(assign[pos].0);
            assign[pos].0 = 0;
        }
    }
    assign.sort_by_key(|(s, _)| *s != 0);
    (assign, create, remove)
}

/// Reconciles the bar slots with the displays (`MonitorTarget::All`: one per monitor), then docks
/// every slot and reserves its edge.
pub fn reposition_bar() {
    reconcile_bars();
    layout_bars();
}

/// Extra slot window of the already registered "AetherShellBar" class.
fn create_slot_window() -> Option<HWND> {
    // SAFETY: the class was registered by the controller's `create_window`; static strings.
    let hwnd = unsafe {
        let instance = GetModuleHandleW(None).ok()?;
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            w!("AetherShellBar"),
            w!("AetherShell"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance.into()),
            None,
        )
        .ok()?
    };
    crate::d2d::apply_dwm_style(hwnd, false);
    // SAFETY: own window; preset IPC may target any slot (payloads are strictly validated).
    unsafe {
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
    }
    Some(hwnd)
}

fn destroy_slot_window(hwnd: HWND, registered: bool) {
    if registered {
        appbar::remove(hwnd);
    }
    // SAFETY: an extra slot window we created; nothing borrowed.
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

/// Creates, re-homes and destroys slots to match the displays and `cfg.monitor` (`WM_DISPLAYCHANGE`).
pub fn reconcile_bars() {
    let cfg = config();
    let monitors = appbar::enumerate_info();
    let Some(keys) = with_app(|a| a.bar.slots.iter().map(|s| s.key.clone()).collect::<Vec<_>>()) else {
        schedule_reposition();
        return;
    };
    let plan = appbar::plan_slots(&keys, &monitors, &cfg.monitor);
    let (assign, create, _) = home_controller(&plan);
    if !assign.iter().any(|(s, _)| *s == 0) {
        // No display matched: keep the current layout.
        return;
    }
    let fresh: Vec<(HWND, usize)> = create.iter().filter_map(|&m| create_slot_window().map(|h| (h, m))).collect();
    let animate = cfg.animations_enabled;
    let doomed = with_app(|a| {
        let mut old: Vec<Option<BarSlot>> = std::mem::take(&mut a.bar.slots).into_iter().map(Some).collect();
        let mut next = Vec::with_capacity(assign.len() + fresh.len());
        for &(s, m) in &assign {
            if let Some(mut slot) = old.get_mut(s).and_then(Option::take) {
                slot.set_monitor(&monitors[m]);
                next.push(slot);
            }
        }
        for &(h, m) in &fresh {
            let mut slot = BarSlot::new(h, animate);
            slot.set_monitor(&monitors[m]);
            next.push(slot);
        }
        a.bar.slots = next;
        a.bar.shared.anchor_slot = 0;
        a.bar.shared.live_slot = 0;
        a.bar.shared.press_slot = 0;
        old.into_iter().flatten().map(|s| (s.hwnd, s.registered)).collect::<Vec<_>>()
    });
    let Some(doomed) = doomed else {
        fresh.iter().for_each(|&(h, _)| destroy_slot_window(h, false));
        schedule_reposition();
        return;
    };
    // `ABM_REMOVE` for every dropped slot.
    doomed.into_iter().for_each(|(h, registered)| destroy_slot_window(h, registered));
    drain_quick_signals();
}

/// Docks every slot on its monitor and reserves its edge.
fn layout_bars() {
    let cfg = config();
    let Some(targets) = with_app(|a| a.bar.slots.iter().map(|s| (s.hwnd, s.monitor.clone(), s.registered)).collect::<Vec<_>>())
    else {
        return;
    };
    // AppBar messages may re-enter the window procedure: nothing is borrowed here.
    let placed: Vec<(HWND, bool, RECT)> = targets
        .into_iter()
        .map(|(hwnd, mon, registered)| {
            let registered = registered || appbar::register(hwnd, worker::WM_APP_APPBAR);
            let px = appbar::scale_px(cfg.bar_height as f32, mon.dpi);
            let rect = if registered { appbar::reserve(hwnd, &mon, cfg.edge, px) } else { appbar::edge_rect(mon.rect, cfg.edge, px) };
            (hwnd, registered, rect)
        })
        .collect();
    let fullscreen = with_app(|a| {
        placed
            .iter()
            .map(|&(h, registered, rect)| {
                let Some(s) = a.bar.slot_mut(h) else { return false };
                s.registered = registered;
                if s.rect != rect {
                    s.rect = rect;
                    s.tracker.invalidate();
                    s.tip_for = None;
                }
                s.fullscreen
            })
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    let alpha = (cfg.opacity.clamp(0.4, 1.0) * 255.0) as u8;
    for (i, &(hwnd, _, rect)) in placed.iter().enumerate() {
        let behind = fullscreen.get(i).copied().unwrap_or(false);
        set_alpha(hwnd, alpha);
        // SAFETY: own window.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(if behind { HWND_BOTTOM } else { HWND_TOPMOST }),
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
        invalidate(hwnd);
    }
    // SAFETY: plain query.
    refresh_live_slot(unsafe { GetForegroundWindow() });
}

/// Schedules a debounced [`reposition_bar`].
pub fn schedule_reposition() {
    // SAFETY: own window; re-arming replaces the pending timer.
    unsafe {
        SetTimer(Some(windows().bar), TIMER_REPOSITION, 400, None);
    }
}

/// Every bar slot window.
pub fn bar_windows() -> Vec<HWND> {
    with_app(|a| a.bar.slots.iter().map(|s| s.hwnd).collect()).unwrap_or_else(|| vec![windows().bar])
}

/// Invalidates every bar slot (the retained paint redraws only what changed).
pub fn invalidate_bars() {
    bar_windows().into_iter().for_each(invalidate);
}

fn invalidate_rect(hwnd: HWND, r: Option<RECT>) {
    // SAFETY: own window; `r` outlives the call.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), r.as_ref().map(|r| r as *const RECT), false);
    }
}

/// The slot on the foreground window's monitor draws the island and toasts.
fn refresh_live_slot(fg: HWND) {
    // SAFETY: stateless monitor lookups.
    let mon = |h: HWND| unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST).0 as isize };
    let fg_mon = if fg.is_invalid() { None } else { Some(mon(fg)) };
    let changed = with_app(|a| {
        let fg_mon = fg_mon?;
        let idx = a.bar.slots.iter().position(|s| mon(s.hwnd) == fg_mon).unwrap_or(0);
        let old = std::mem::replace(&mut a.bar.shared.live_slot, idx);
        (old != idx).then(|| [a.bar.slots.get(old).map(|s| s.hwnd), a.bar.slots.get(idx).map(|s| s.hwnd)])
    })
    .flatten();
    for h in changed.into_iter().flatten().flatten() {
        invalidate(h);
    }
}

/// The bar slot hosting monitor `monitor_rect`, if any (popover / OSD anchors).
pub fn slot_hwnd_on(monitor_rect: RECT) -> Option<HWND> {
    with_app(|a| a.bar.slots.iter().find(|s| s.monitor.rect == monitor_rect).map(|s| s.hwnd)).flatten()
}

/// A keyboard / chord invocation: a point at the cursor, owned by the slot on that monitor.
pub fn cursor_anchor() -> BarAnchor {
    BarAnchor::from_cursor()
}

/// The anchor of `action` on the slot of the last click.
fn anchor_for(action: HitAction) -> BarAnchor {
    let edge = bar_edge();
    with_app(|a| a.bar.anchor_for(action, edge)).unwrap_or_else(cursor_anchor)
}

/// The island pill on the active monitor's slot.
pub fn live_island_anchor() -> Option<BarAnchor> {
    let edge = bar_edge();
    with_app(|a| {
        let s = a.bar.live();
        s.pill_screen_rect(HitAction::IslandPrimary).map(|r| s.anchor_at(r, edge))
    })
    .flatten()
}

/// OSD anchor: the slot on the cursor's monitor (bar rect, work area, DPI); an empty bar rect
/// when that monitor has no slot.
pub fn osd_anchor() -> (RECT, RECT, u32) {
    let mon = appbar::under_cursor();
    let (work, dpi, rect) = mon.map_or((RECT::default(), 96, RECT::default()), |m| (m.work, m.dpi, m.rect));
    let bar = with_app(|a| a.bar.slots.iter().find(|s| s.monitor.rect == rect && !s.suspended).map(|s| s.rect))
        .flatten()
        .unwrap_or_default();
    (bar, work, dpi.max(96))
}

pub fn arm_clock() {
    use chrono::Timelike;
    let bar = windows().bar;
    if with_app(|a| a.bar.all_suspended()).unwrap_or(false) {
        // Fullscreen games own every bar monitor: the clock stays still until one leaves.
        stop_timer(bar, TIMER_CLOCK);
        return;
    }
    let now = chrono::Local::now();
    let ms = now.second() * 1000 + now.timestamp_subsec_millis();
    let obs = shared().obs.lock();
    let seconds = shared().config.lock().show_seconds
        || shared().pomodoro_snapshot().running
        || obs.recording
        || obs.streaming
        || HITCH_UNTIL.get().is_some_and(|t| Instant::now() < t);
    drop(obs);
    crate::frame::arm_timer(bar, TIMER_CLOCK, bar_ui::next_clock_tick_ms(ms, seconds), None);
}

/// Clock timer: invalidates only each slot's clock pill (a paint that finds more changes widens
/// its own invalidation), re-evaluates the Quick Action, and re-arms.
pub fn clock_tick() {
    let rects = with_app(|a| a.bar.slots.iter().map(|s| (s.hwnd, s.clock.map(|c| s.client_px(c)))).collect::<Vec<_>>())
        .unwrap_or_default();
    for (h, r) in rects {
        invalidate_rect(h, r);
    }
    quick_tick();
    arm_clock();
}

/// Re-evaluates the Quick Action leader while nothing is open or hovered, and flushes usage.
fn quick_tick() {
    let busy = crate::control_center::is_open() || crate::today::is_open();
    let now = chrono::Utc::now().timestamp();
    let changed = with_app(|a| {
        let idle = !busy && !a.launcher.visible && a.bar.slots.iter().all(|s| s.hover.is_none());
        let changed = idle && a.bar.shared.quick.reevaluate(now);
        a.bar.shared.quick.flush_if_due();
        changed
    })
    .unwrap_or(false);
    if changed {
        invalidate_bars();
    }
}

/// Credits the bar's Quick Action engine with the popovers' signals (capture copied / dragged),
/// queued on `Shared` because popovers never own the engine. Called on bar redraws, metrics ticks,
/// new screenshots and bar reconciles; idle stays at 0 Hz (no timer of its own).
pub fn drain_quick_signals() {
    let signals = shared().take_quick_signals();
    if signals.is_empty() {
        return;
    }
    let pref = config().bar_layout.quick_action.clone();
    let now = chrono::Utc::now().timestamp();
    let changed = with_app(|a| {
        let q = &mut a.bar.shared.quick;
        let before = q.current(&pref);
        for (kind, weight) in signals {
            q.record_for(&pref, kind, weight, now);
        }
        q.current(&pref) != before
    })
    .unwrap_or(false);
    if changed {
        invalidate_bars();
    }
}

/// Records a Quick Action use (opens, captures, Lens runs).
pub fn record_quick(kind: QuickActionKind) {
    let pref = config().bar_layout.quick_action.clone();
    let now = chrono::Utc::now().timestamp();
    with_app(|a| a.bar.shared.quick.record_for(&pref, kind, crate::quick_action::OPEN_WEIGHT, now));
}

/// Live in-memory Quick Action resolved for the current bar preference (never re-reads disk).
pub fn current_quick_action() -> Option<QuickActionKind> {
    let pref = config().bar_layout.quick_action.clone();
    with_app(|a| a.bar.shared.quick.current(&pref)).flatten()
}

/// Settings ▸ "Clear usage history": forgets the bar engine's scores and deletes `usage.json`.
/// Deleting only the file would let the next flush write the old scores back.
pub fn clear_quick_usage() -> Result<(), String> {
    shared().take_quick_signals();
    let res = with_app(|a| a.bar.shared.quick.clear()).unwrap_or_else(|| {
        match std::fs::remove_file(aether_config::usage_path()) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("remove usage.json: {e}")),
            _ => Ok(()),
        }
    });
    invalidate_bars();
    res
}

/// What a slot refresh rendered, in client pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Refresh {
    Nothing,
    Rect(RECT),
    Full,
}

fn contains(outer: &RECT, inner: &RECT) -> bool {
    inner.left >= outer.left && inner.top >= outer.top && inner.right <= outer.right && inner.bottom <= outer.bottom
}

fn rect_area(r: &RECT) -> i64 {
    i64::from((r.right - r.left).max(0)) * i64::from((r.bottom - r.top).max(0))
}

/// Bar slot `WM_PAINT`: `BeginPaint` → render the dirty region into the retained DIB → blit
/// `rcPaint` → `EndPaint`. Never `UpdateLayeredWindow` (the bar uses `LWA_ALPHA`).
pub fn paint_bar(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: own window inside its `WM_PAINT`; `EndPaint` always runs and validates the window.
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let owed = with_app(|a| a.paint_slot(hwnd, hdc, ps.rcPaint));
    // SAFETY: pairs the `BeginPaint` above.
    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }
    match owed {
        // App state is borrowed further up the stack: retry from the queue.
        None => post(hwnd, crate::msg::WM_APP_REDRAW),
        Some(Some(r)) => invalidate_rect(hwnd, Some(r)),
        Some(None) => {}
    }
}

/// Session lock / display off (`frame::on_pause_change`): 0 Hz while paused, a fresh frame and
/// clock after.
pub fn on_bar_pause(paused: bool) {
    let bar = windows().bar;
    if paused {
        stop_bar_frames();
        with_app(|a| {
            a.bar.shared.animating = false;
            a.hot_corners.pause(bar, TIMER_HOT_CORNERS);
            a.hub_tooltip.hide();
        });
    } else {
        arm_clock();
        invalidate_bars();
        sync_hot_corners();
        // Leaving a game / fullscreen pause: Explorer may have shown its taskbar meanwhile.
        crate::taskbar_ctl::reassert();
    }
}

impl App {
    /// See [`paint_bar`]; returns a client rect still owed a blit (outside `rc`).
    fn paint_slot(&mut self, hwnd: HWND, hdc: HDC, rc: RECT) -> Option<RECT> {
        let i = self.bar.index_of(hwnd)?;
        let owed = self.refresh_slot(i, true);
        let slot = &self.bar.slots[i];
        if !opaque_bar() {
            let _ = slot.surface.blit(hdc, rc);
        }
        let full = slot.client_rect();
        match owed {
            Refresh::Rect(r) if !contains(&rc, &r) => Some(r),
            Refresh::Full if !contains(&rc, &full) => Some(full),
            _ => None,
        }
    }

    /// Builds slot `i`'s frame and renders what changed into its retained DIB (in `WM_PAINT` for
    /// the opaque fallback). Returns what the window must blit.
    fn refresh_slot(&mut self, i: usize, in_paint: bool) -> Refresh {
        let now = Instant::now();
        let animating = self.bar.shared.animating;
        let Some(slot) = self.bar.slots.get_mut(i) else { return Refresh::Nothing };
        if slot.rect.right <= slot.rect.left || slot.rect.bottom <= slot.rect.top {
            return Refresh::Nothing;
        }
        if slot.suspended {
            slot.dirty = true;
            return Refresh::Nothing;
        }
        // While a game has the focus, coalesce renders to 1 Hz unless the pointer is on the bar.
        let gaming = shared().game_focus() != worker::GAME_FOCUS_NONE;
        if gaming && !slot.tracking && !animating && slot.surface.has_frame() {
            let wait = slot.last_paint.map_or(Duration::ZERO, |t| COALESCE.saturating_sub(now - t));
            if !wait.is_zero() {
                slot.dirty = true;
                arm_once(TIMER_COALESCE, wait);
                return Refresh::Nothing;
            }
        }
        if opaque_bar() && !in_paint {
            return Refresh::Full;
        }

        let s = shared();
        let cfg = config();
        let tokens = tokens();
        let now_epoch = chrono::Utc::now().timestamp();
        let (snapshot, game) = (s.snapshot.lock().clone(), s.game.lock().clone());
        let pacing = s.game_state.lock().pacing.clone();
        let (ai, schedule, obs) = (s.ai.lock().clone(), s.schedule.lock().clone(), s.obs.lock().clone());
        let (vpn, devices, localsend) = (s.vpn.lock().clone(), s.devices.lock().clone(), s.localsend.lock().clone());
        let pomo = s.pomodoro_snapshot();
        let overlay_on = cfg.obs.overlay_enabled || obs.input_overlay_visible;
        let live = bar_ui::BarLive::current();
        let launcher = self.launcher.visible;
        let (cc_open, today_open) = (crate::control_center::is_open(), crate::today::is_open());
        let sound_open = crate::sound_flyout::is_open();
        let kb_open = crate::keyboard_flyout::is_open();
        let tray_open = crate::background_apps::is_open();
        let qc_open = crate::quick_captures::is_open();
        let gaming_open = crate::gaming_flyout::is_open();
        let ai_open = crate::ai_flyout::is_open();
        let win_key_active = self.win_key.is_active();

        let App { gfx, bar, .. } = self;
        let Bar { shared: sh, slots } = bar;
        let live_island = i == sh.live_slot;
        let is_anchor = i == sh.anchor_slot;
        let pressed = i == sh.press_slot;
        let measure = |t: &str, f: Font| gfx.measure_with(&tokens, t, f).ceil();
        let pal = tokens.palette;
        let lux = cfg.theme.accent2();
        let hover = slots[i].hover;
        let toast_ref = sh.toast.as_ref().and_then(|t| t.live().then_some((t.text.as_str(), t.ok)));
        let inp = crate::island::IslandInputs {
            snap: &snapshot,
            game: &game,
            obs: &obs,
            pomo: &pomo,
            schedule: &schedule,
            overlay_on,
            toast: toast_ref,
            now: now_epoch,
        };
        let hover_island = live_island && hover.is_some_and(HitAction::is_island);
        sh.island.step(&inp, &pal, lux, &measure, 0.0, hover_island, cfg.animations_enabled);
        let hitch_ms = sh.hitch.track(&pacing, game.active_game.is_some(), now);
        if sh.shots_latest.is_none() {
            sh.shots_latest = s.shots.lock().first().cloned();
        }
        if !sh.shots_pulsing() {
            sh.shots_pulse = None;
        }
        if !sh.quick_seeded {
            let shots = s.shots.lock();
            if !shots.is_empty() {
                sh.quick.seed_from_shots(shots.iter().map(|x| x.modified_epoch), now_epoch);
                sh.quick_seeded = true;
            }
        }
        let quick = sh.quick.current(&cfg.bar_layout.quick_action);

        let active = |a: HitAction| -> f32 {
            let on = is_anchor
                && match a {
                    bar_ui::STATUS_ACTION => cc_open,
                    bar_ui::CLOCK_ACTION | HitAction::Hub(HubTab::Schedule) => today_open,
                    HitAction::Sound | HitAction::Hub(HubTab::Audio) => sound_open,
                    HitAction::KeyboardLayout => kb_open,
                    HitAction::TrayPeek => tray_open,
                    HitAction::Hub(HubTab::Captures) | HitAction::QuickAction(QuickActionKind::Captures) => qc_open,
                    HitAction::Hub(HubTab::Gaming | HubTab::Obs) => gaming_open,
                    HitAction::Hub(HubTab::AiUsage) => ai_open,
                    HitAction::Launcher => launcher,
                    _ => false,
                };
            if on { 1.0 } else { 0.0 }
        };
        let press_fx = &sh.press;
        let press = |a: HitAction| if pressed { press_fx.tint(a) } else { 0.0 };
        let slot = &slots[i];
        let backdrop = slot.backdrop.rect().map(|r| bar_ui::Backdrop {
            rect: Rect::new(r.x, r.y, r.w, r.h),
            alpha: slot.backdrop.alpha(),
            live: slot.backdrop.live(),
        });
        let entrance = slot.entrance.value();
        let (w, h) = slot.size_dip();
        let data = BarData {
            cfg: &cfg,
            snap: &snapshot,
            ai: &ai,
            schedule: &schedule,
            vpn: &vpn,
            devices: &devices,
            localsend: &localsend,
            obs: &obs,
            game: &game,
            pacing: &pacing,
            pomo: &pomo,
            island: &sh.island.state,
            hitch_ms,
            rec_alpha: sh.rec_pulse.alpha(),
            shots: bar_ui::ShotsPill {
                latest: sh.shots_latest.as_ref().map(|i| i.path.as_str()),
                unseen: sh.shots_unseen,
                scale: sh.shots_scale(),
            },
            win_key_active,
            overlay_on,
            now: now_epoch,
            hover,
            glow: &active,
            measure: &measure,
        };
        let fx = bar_ui::BarFx { press: &press, backdrop, quick, entrance, live_island };
        let frame = bar_ui::build_frame(&data, &fx, &live, &tokens, w, h, None);
        // Tooltips are built only when the hovered pill changes.
        let tip_changed = slot.tip_for != Some(hover);
        let tip = if tip_changed { hover.and_then(|a| bar_ui::tooltip_for(&data, &fx, a)) } else { None };

        let slot = &mut slots[i];
        if tip_changed {
            slot.tip = tip;
            slot.tip_for = Some(hover);
        }
        let scale = slot.monitor.scale();
        let dpi = slot.monitor.dpi.max(96);
        let size_px = (slot.rect.right - slot.rect.left, slot.rect.bottom - slot.rect.top);
        let cmds = &frame.canvas.cmds;
        let tr = &mut slot.tracker;
        if slot.rendered != (size_px.0, size_px.1, dpi) || entrance < 1.0 {
            // Size / DPI changes and the entrance slide (a transform outside the pill
            // signatures) redraw everything.
            tr.invalidate();
        }
        tr.set_surface(w, h);
        tr.begin();
        let ui_rect = |r: Rect| UiRect::new(r.x, r.y, r.w, r.h);
        tr.item(KEY_BACKGROUND, bar_ui::cmds_signature(&cmds[frame.background.clone()]), UiRect::new(0.0, 0.0, w, h));
        if let Some((r, range)) = &frame.backdrop {
            tr.item(KEY_BACKDROP, bar_ui::cmds_signature(&cmds[range.clone()]), UiRect::new(r.x - 2.0, 0.0, r.w + 4.0, h));
        }
        for seg in &frame.segments {
            tr.item(seg.key, bar_ui::cmds_signature(&cmds[seg.range.clone()]), ui_rect(seg.bounds));
        }
        let dirty = tr.finish(scale);
        slot.clock = frame.clock;
        let bg = pal.bar_bg;
        let shots = sh.shots_latest.as_slice();
        let out = if opaque_bar() {
            slot.opaque.paint(gfx, slot.hwnd, dpi, bg, cmds, shots);
            slot.rendered = (size_px.0, size_px.1, dpi);
            slot.last_paint = Some(now);
            Refresh::Nothing
        } else if dirty.is_none() && slot.surface.has_frame() {
            Refresh::Nothing
        } else {
            let ui = crate::d2d::to_ui_cmds_live(cmds, shots, &frame.live);
            match slot.surface.render_ui(gfx, size_px, dpi, &tokens, bg, &ui, dirty.as_present()) {
                Ok(p) => {
                    slot.rendered = (size_px.0, size_px.1, dpi);
                    slot.last_paint = Some(now);
                    match p {
                        Presented::Full => Refresh::Full,
                        Presented::Dirty(r) => Refresh::Rect(RECT { left: r.l, top: r.t, right: r.r, bottom: r.b }),
                    }
                }
                Err(_) if slot.surface.should_retry() => Refresh::Full,
                Err(_) => Refresh::Nothing,
            }
        };
        slot.dirty = false;
        slot.hits = frame.canvas.hits;
        let hovered = slot.hover.is_some();

        self.sync_rec_pulse(obs.recording && cfg.animations_enabled);
        self.kick_motion();
        if tip_changed && hovered {
            if let Some(delay) = self.bar_tip_hover(i) {
                arm_once(TIMER_BAR_TIP, delay.max(Duration::from_millis(1)));
            }
        }
        out
    }

    /// Arms the one-shot breathing step only while the recording square is on screen.
    fn sync_rec_pulse(&mut self, want: bool) {
        let all_suspended = self.bar.all_suspended();
        let sh = &mut self.bar.shared;
        if want && !all_suspended {
            if !sh.rec_pulse_armed {
                sh.rec_pulse_armed = true;
                arm_once(TIMER_REC_PULSE, Duration::from_millis(bar_ui::RecPulse::STEP_MS.into()));
            }
        } else {
            if std::mem::take(&mut sh.rec_pulse_armed) {
                stop_timer(windows().bar, TIMER_REC_PULSE);
            }
            sh.rec_pulse.reset();
        }
    }

    /// Subscribes to paced frames while any bar motion runs (released by [`Self::bar_frame`]).
    fn kick_motion(&mut self) {
        if self.bar.motion() && !self.bar.all_suspended() && !crate::frame::is_paused() && !self.bar.shared.animating {
            self.bar.shared.animating = true;
            start_bar_frames(aether_ui::pacer::RateCap::Monitor);
        }
    }

    /// Hover moved on slot `hwnd`: retargets its gliding backdrop and invalidates.
    pub fn set_bar_hover(&mut self, hwnd: HWND, hover: Option<HitAction>) {
        let Some(i) = self.bar.index_of(hwnd) else { return };
        let animate = animations();
        let slot = &mut self.bar.slots[i];
        if slot.hover == hover {
            return;
        }
        slot.hover = hover;
        slot.tip_for = None;
        let target = hover.filter(|h| !h.is_island());
        let rect = target.and_then(|h| slot.hits.iter().find(|(_, a)| *a == h).map(|(r, _)| UiRect::new(r.x, r.y, r.w, r.h)));
        slot.backdrop.set_animate(animate);
        slot.backdrop.retarget(target, rect);
        invalidate(slot.hwnd);
        if hover.is_none() {
            let _ = self.bar_tip_hover(i);
        }
        self.kick_motion();
    }

    /// Mouse left slot `hwnd`.
    pub fn bar_leave(&mut self, hwnd: HWND) {
        if let Some(s) = self.bar.slot_mut(hwnd) {
            s.tracking = false;
        }
        self.bar.shared.press.release_all();
        self.set_bar_hover(hwnd, None);
    }

    /// `WM_MOUSEMOVE`; returns `true` when leave tracking must start.
    pub fn bar_mouse_move(&mut self, hwnd: HWND, lp: LPARAM) -> bool {
        let Some(slot) = self.bar.slot_mut(hwnd) else { return false };
        let hit = slot.hit(lp);
        let first = !std::mem::replace(&mut slot.tracking, true);
        self.set_bar_hover(hwnd, hit);
        first
    }

    /// `WM_LBUTTONDOWN`: press feedback on the pill.
    pub fn bar_press(&mut self, hwnd: HWND, lp: LPARAM) {
        let Some(i) = self.bar.index_of(hwnd) else { return };
        let Some(hit) = self.bar.slots[i].hit(lp) else { return };
        let sh = &mut self.bar.shared;
        sh.press.set_animate(animations());
        sh.press.press(hit);
        sh.press_slot = i;
        invalidate(hwnd);
        self.kick_motion();
    }

    /// `WM_LBUTTONUP`: the clicked action and its anchor (the clicked slot becomes the anchor slot).
    pub fn bar_click(&mut self, hwnd: HWND, lp: LPARAM) -> Option<(HitAction, BarAnchor)> {
        let i = self.bar.index_of(hwnd)?;
        self.bar.shared.press.release_all();
        self.kick_motion();
        invalidate(hwnd);
        let hit = self.bar.slots[i].hit(lp)?;
        self.bar.shared.anchor_slot = i;
        Some((hit, self.bar.slots[i].anchor_for(hit, bar_edge())))
    }

    /// The pill under `lp` on slot `hwnd` (right / middle clicks), making it the anchor slot.
    pub fn bar_hit(&mut self, hwnd: HWND, lp: LPARAM) -> Option<HitAction> {
        let i = self.bar.index_of(hwnd)?;
        self.bar.shared.anchor_slot = i;
        self.bar.slots[i].hit(lp)
    }

    /// Starts or hides the bar tooltip for slot `i`'s hovered pill; returns the delay before it
    /// shows.
    fn bar_tip_hover(&mut self, i: usize) -> Option<Duration> {
        let now = Instant::now();
        let text = self.bar.slots.get(i).and_then(|s| s.hover.and(s.tip.clone()));
        let tip = &mut self.hub_tooltip;
        match text {
            Some(t) => {
                tip.state.hover(BAR_TIP_ID, &t, now);
                tip.state.remaining(now)
            }
            None => {
                if tip.state.hover_target == Some(BAR_TIP_ID) {
                    tip.state.clear();
                    tip.hide();
                }
                None
            }
        }
    }

    /// One paced frame: steps the island, backdrops, press feedback and entrances; renders every
    /// slot and invalidates only what changed; releases frames once settled (0 Hz at rest).
    pub fn bar_frame(&mut self, dt: f32) {
        let dt = if dt.is_finite() { dt.clamp(0.001, aether_ui::motion::MAX_DT) } else { aether_ui::motion::MAX_DT };
        let s = shared();
        let cfg = config();
        let tokens = tokens();
        let now_epoch = chrono::Utc::now().timestamp();
        let (snapshot, game) = (s.snapshot.lock().clone(), s.game.lock().clone());
        let (schedule, obs) = (s.schedule.lock().clone(), s.obs.lock().clone());
        let pomo = s.pomodoro_snapshot();
        let overlay_on = cfg.obs.overlay_enabled || obs.input_overlay_visible;
        {
            let App { gfx, bar, .. } = &mut *self;
            let hover_island = bar.live().hover.is_some_and(HitAction::is_island);
            let sh = &mut bar.shared;
            let toast_ref = sh.toast.as_ref().and_then(|t| t.live().then_some((t.text.as_str(), t.ok)));
            let measure = |t: &str, f: Font| gfx.measure_with(&tokens, t, f).ceil();
            let inp = crate::island::IslandInputs {
                snap: &snapshot,
                game: &game,
                obs: &obs,
                pomo: &pomo,
                schedule: &schedule,
                overlay_on,
                toast: toast_ref,
                now: now_epoch,
            };
            sh.island.step(&inp, &tokens.palette, cfg.theme.accent2(), &measure, dt, hover_island, cfg.animations_enabled);
            sh.press.step(dt);
            if !sh.shots_pulsing() {
                sh.shots_pulse = None;
            }
            for slot in &mut bar.slots {
                slot.backdrop.step(dt);
                slot.entrance.step(dt, RATE_ENTRANCE);
            }
        }
        let mut px = 0i64;
        for i in 0..self.bar.slots.len() {
            let hwnd = self.bar.slots[i].hwnd;
            match self.refresh_slot(i, false) {
                Refresh::Rect(r) => {
                    px += rect_area(&r);
                    invalidate_rect(hwnd, Some(r));
                }
                Refresh::Full => {
                    px += rect_area(&self.bar.slots[i].client_rect());
                    invalidate(hwnd);
                }
                Refresh::Nothing => {}
            }
        }
        if self.bar.all_suspended() || !self.bar.motion() {
            stop_bar_frames();
            self.bar.shared.animating = false;
        } else {
            // Full redraws cap at 120 Hz; small dirty frames run at the monitor rate.
            start_bar_frames(aether_ui::pacer::RateCap::for_frame(Some(px)));
        }
    }
}

/// Click on a pill of the anchor slot (island popover actions, legacy callers).
pub fn bar_action(action: HitAction) {
    bar_action_at(action, &anchor_for(action));
}

/// Routes a [`HubTab`] request (bar pill, hotkey, launcher action, tray menu, island) to its
/// dedicated focused flyout or standalone app — the monolithic Hub window has been retired.
pub fn open_hub_tab(tab: HubTab) {
    match tab {
        HubTab::Audio => crate::sound_flyout::toggle(),
        HubTab::Network => crate::control_center::toggle(false),
        HubTab::Captures => open_captures(),
        HubTab::Gaming | HubTab::Obs => crate::gaming_flyout::toggle(),
        HubTab::AiUsage => crate::ai_flyout::toggle(),
        HubTab::Schedule | HubTab::Productivity => crate::today::toggle(),
        HubTab::Files => open_files_app(),
        HubTab::Metrics => open_target("taskmgr.exe".into()),
    }
}

/// Like [`open_hub_tab`], anchoring bar popovers directly beneath `anchor`.
pub fn open_hub_tab_at(tab: HubTab, anchor: &BarAnchor) {
    match tab {
        HubTab::Audio => crate::sound_flyout::toggle_at(anchor),
        HubTab::Network => crate::control_center::toggle_at(anchor, aether_types::CcPage::Main),
        HubTab::Captures => open_captures_at(anchor),
        HubTab::Gaming | HubTab::Obs => crate::gaming_flyout::toggle_at(anchor),
        HubTab::AiUsage => crate::ai_flyout::toggle_at(anchor),
        HubTab::Schedule | HubTab::Productivity => crate::today::toggle_at(anchor, false),
        HubTab::Files => open_files_app(),
        HubTab::Metrics => open_target("taskmgr.exe".into()),
    }
}

/// Opens the standalone Aether Files role window (or the user's home folder in preferred manager).
pub fn open_files_app() {
    if config().apps.files_internal {
        if let Err(e) = launch_role(aether_types::AppRole::Files, &[]) {
            set_bar_toast(e, false);
        }
    } else {
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\"));
        open_folder_or_files(&home);
    }
}

/// Hides every floating bar popover at once (reload config, display change, game focus).
pub fn hide_all_popovers() {
    crate::control_center::hide();
    crate::sound_flyout::hide();
    crate::keyboard_flyout::hide();
    crate::today::hide();
    crate::quick_captures::hide();
    crate::background_apps::hide();
    crate::gaming_flyout::hide();
    crate::ai_flyout::hide();
}

/// Launches a discovered game directly via its executable (skipping storefront launchers when
/// enabled for that game) with proper working directory, or via its storefront URI/command.
pub fn launch_discovered_game(game: &aether_types::DiscoveredGame) {
    let name = game.name.clone();
    let (target, cwd, args) =
        aether_games::resolve_launch_target(game, &config().gaming.direct_launch_overrides);
    shared().record_app_use(name.clone(), 2);
    shared().run_shell(move || {
        sys::launch_game(&target, cwd.as_deref(), args.as_deref())
            .map(|()| format!("Launched {name}"))
            .map_err(|e| format!("Couldn't launch {name}: {e}"))
    });
}

/// Click on `action`, anchoring popovers at `anchor` (the clicked pill).
pub fn bar_action_at(action: HitAction, anchor: &BarAnchor) {
    match action {
        HitAction::Hub(HubTab::Captures) | HitAction::QuickAction(QuickActionKind::Captures) => open_captures_at(anchor),
        HitAction::QuickAction(kind) => quick_open(kind, anchor),
        bar_ui::STATUS_ACTION => crate::control_center::toggle_at(anchor, aether_types::CcPage::Main),
        bar_ui::CLOCK_ACTION => crate::today::toggle_at(anchor, false),
        HitAction::Sound => crate::sound_flyout::toggle_at(anchor),
        HitAction::KeyboardLayout => crate::keyboard_flyout::toggle_at(anchor),
        HitAction::Hub(tab) => open_hub_tab_at(tab, anchor),
        // The Aether mark opens the App Menu.
        HitAction::Launcher => launcher_window::toggle_mode(aether_types::LauncherMode::Apps),
        HitAction::Lens => launch_lens("--lens"),
        HitAction::TrayPeek => crate::background_apps::toggle_at(anchor),
        HitAction::IslandPrimary => {
            if crate::island::toggle_popover() {
                return;
            }
            let tab = with_app(|a| match a.bar.shared.island.state.activity.kind {
                crate::island::IslandKind::Recording { .. } | crate::island::IslandKind::Alert { .. } => HubTab::Obs,
                crate::island::IslandKind::GameArmed { .. } => HubTab::Gaming,
                crate::island::IslandKind::ImminentShift { .. } => HubTab::Schedule,
                crate::island::IslandKind::Pomodoro { .. } => HubTab::Productivity,
                _ => HubTab::Metrics,
            })
            .unwrap_or(HubTab::Metrics);
            open_hub_tab_at(tab, anchor);
        }
        HitAction::ObsRecord => obs_toggle_record(true),
        HitAction::ObsSaveReplay => obs_save_replay(true),
        HitAction::Overlay => overlay_window::toggle(),
        HitAction::PauseResume => {
            shared().pomodoro.lock().toggle_pause();
            arm_clock();
            repaint_all();
        }
        HitAction::ResetTimer => {
            shared().pomodoro.lock().reset();
            arm_clock();
            repaint_all();
        }
        HitAction::Settings => crate::settings_window::open(),
        HitAction::Notifications => {
            if config().desktop.win_n_button {
                if let Err(e) = crate::taskbar_ctl::trigger_notification_center() {
                    set_bar_toast(e, false);
                }
            } else {
                crate::settings_window::open_section("desktop");
            }
        }
        HitAction::Dock => shared().post(crate::worker::WM_APP_DOCK),
    }
}

/// Opens the Quick Action `kind` and records the use.
fn quick_open(kind: QuickActionKind, anchor: &BarAnchor) {
    match kind {
        QuickActionKind::Captures => return open_captures_at(anchor),
        // `launch_lens` records Lens runs.
        QuickActionKind::Lens => return launch_lens("--lens"),
        QuickActionKind::Clipboard => launcher_window::show(launcher_window::CLIP_PREFIX),
        QuickActionKind::Files => open_files_app(),
        QuickActionKind::Media => crate::sound_flyout::toggle_at(anchor),
        QuickActionKind::Notes => crate::today::toggle_at(anchor, true),
    }
    record_quick(kind);
}

/// Right click: mute on the volume pill, cycle keyboard layout, OBS and Shots menus, the Quick Action preference menu,
/// else the tray menu.
pub fn bar_secondary(action: Option<HitAction>) {
    match action {
        Some(HitAction::Sound | HitAction::Hub(HubTab::Audio)) => toggle_mute(),
        Some(HitAction::KeyboardLayout) => cycle_keyboard_layout(),
        Some(HitAction::Hub(HubTab::Obs | HubTab::Gaming)) => {
            let obs = shared().obs.lock().clone();
            let overlay_on = config().obs.overlay_enabled || obs.input_overlay_visible;
            show_bar_menu(obs_menu_entries(&obs, overlay_on));
        }
        Some(HitAction::Hub(HubTab::Captures)) => show_bar_menu(shots_menu_entries(latest_shot().is_some())),
        Some(HitAction::QuickAction(_)) => show_bar_menu(quick_menu_entries(&config().bar_layout.quick_action)),
        // Clock: Windows Notification Center.
        Some(bar_ui::CLOCK_ACTION) => open_target("ms-actioncenter:".into()),
        Some(HitAction::Lens) => launch_lens("--pick"),
        Some(HitAction::Hub(HubTab::Files)) => open_captures(),
        _ => tray::show_menu(windows().bar),
    }
}

/// Middle click: mute on volume pill, cycle keyboard layout, toggle Win key on Start jewel, save the replay on OBS,
/// reveal the latest capture on Shots, Lens on the Captures Quick Action.
pub fn bar_middle(action: Option<HitAction>) {
    match action {
        Some(HitAction::Sound | HitAction::Hub(HubTab::Audio)) => toggle_mute(),
        Some(HitAction::KeyboardLayout) => cycle_keyboard_layout(),
        Some(HitAction::Hub(HubTab::Obs)) => obs_save_replay(true),
        Some(HitAction::Hub(HubTab::Captures)) => run_bar_menu(BarMenuCmd::RevealLatest),
        Some(HitAction::QuickAction(QuickActionKind::Captures)) => launch_lens("--lens"),
        Some(HitAction::QuickAction(QuickActionKind::Lens)) => launch_lens("--pick"),
        Some(HitAction::QuickAction(QuickActionKind::Media)) => media_command(aether_types::MediaCmd::PlayPause),
        Some(HitAction::Launcher) => toggle_win_key(),
        // The tray peek pill opens Background apps on click; middle click peeks the real tray.
        Some(HitAction::TrayPeek) => crate::taskbar_ctl::peek_tray(!crate::taskbar_ctl::is_peeking()),
        _ => {}
    }
}

/// Cycles the foreground window's keyboard layout and updates the top bar immediately.
pub fn cycle_keyboard_layout() {
    let next = aether_system::cycle_keyboard_layout_for(None);
    shared().set_keyboard_layout_hint(next.map(|l| l.short_label), None);
    invalidate_bars();
}

/// Sends a media key to the current SMTC session (blocking: shell worker).
pub fn media_command(cmd: aether_types::MediaCmd) {
    shared().run_quiet(move || aether_audio::smtc::send(cmd));
}

/// Shows the volume OSD with the snapshot's level.
fn volume_osd() {
    let a = shared().snapshot.lock().audio.clone();
    crate::osd::show(aether_types::OsdMsg {
        kind: if a.muted { aether_types::OsdKind::Mute } else { aether_types::OsdKind::Volume },
        pct: a.volume_pct,
        muted: a.muted,
        external: false,
    });
}

/// Bar wheel: steps the volume and shows the OSD.
pub fn wheel_volume(hwnd: HWND, delta: i16) {
    let _ = hwnd;
    let change = with_app(|a| bar_ui::wheel_volume_delta(&mut a.bar.shared.wheel, delta)).unwrap_or(0);
    if change != 0 {
        change_volume(change);
        volume_osd();
    }
}

/// `WM_APP_CHORD`: a shell chord from the low-level hook.
pub fn on_chord(wp: usize) {
    use aether_types::{CcPage, LauncherMode, MediaCmd, ShellChord as C};
    let Some(chord) = C::from_wparam(wp) else { return };
    if let Some(i) = chord.dock_index() {
        crate::dock::activate_index(i);
        return;
    }
    if let Some(cmd) = chord.tile_cmd() {
        wm_tile(cmd);
        return;
    }
    match chord {
        C::AppMenu => launcher_window::toggle_mode(LauncherMode::Apps),
        C::Spotlight => launcher_window::toggle_mode(LauncherMode::Spotlight),
        C::ControlCenter => crate::control_center::toggle_at(&cursor_anchor(), CcPage::Main),
        C::Today => crate::today::toggle_at(&cursor_anchor(), false),
        C::Clipboard => {
            launcher_window::show(launcher_window::CLIP_PREFIX);
            record_quick(QuickActionKind::Clipboard);
        }
        C::LensCapture => launch_lens("--lens"),
        C::ShowDesktop => crate::hot_corners::toggle_show_desktop(),
        C::WindowPicker => launcher_window::open_windows_picker(),
        C::PowerUserMenu => crate::power_user_menu::show_at(&cursor_anchor()),
        C::VolumeUp => {
            change_volume(2);
            volume_osd();
        }
        C::VolumeDown => {
            change_volume(-2);
            volume_osd();
        }
        C::VolumeMute => {
            toggle_mute();
            volume_osd();
        }
        C::MediaPlayPause => media_command(MediaCmd::PlayPause),
        C::MediaNext => media_command(MediaCmd::Next),
        C::MediaPrev => media_command(MediaCmd::Prev),
        // v6.0-M2: Win+E (`apps.files_win_e`) opens a new Aether Files window.
        C::Files => {
            if let Err(e) = launch_role(aether_types::AppRole::Files, &[]) {
                set_bar_toast(e, false);
            }
        }
        C::Settings => crate::settings_window::open_system(),
        _ => {}
    }
}

thread_local! {
    /// The running window styler / tiler (`aether_wm`), UI thread only.
    static WM: std::cell::RefCell<Option<aether_wm::WmHandle>> = const { std::cell::RefCell::new(None) };
}

/// Game focus mirrored for the wm thread (non-zero pauses it).
fn wm_game() -> &'static std::sync::Arc<std::sync::atomic::AtomicU8> {
    static GAME: std::sync::OnceLock<std::sync::Arc<std::sync::atomic::AtomicU8>> = std::sync::OnceLock::new();
    GAME.get_or_init(|| std::sync::Arc::new(std::sync::atomic::AtomicU8::new(shared().game_focus())))
}

/// Styler colours from the active palette tokens (`COLORREF`).
fn wm_colors(cfg: &Config) -> aether_wm::WmColors {
    let pal = cfg.theme.palette();
    let cr = |rgba: u32| aether_ui::dwm::colorref(rgba).0;
    aether_wm::WmColors { accent: cr(pal.accent), border: cr(pal.border), caption: cr(pal.panel_bg), text: cr(pal.text) }
}

/// Whether the wm thread is wanted: the styler or the tiling chords are on.
pub(crate) fn wm_wanted(cfg: &Config) -> bool {
    cfg.wm.enabled || cfg.wm.tiling_chords
}

/// v6.0: starts, updates or stops the window styler (`aether_wm`) to match `config.wm`. Stopping
/// restores every window it touched.
pub(crate) fn sync_wm() {
    let cfg = config();
    let want = wm_wanted(&cfg);
    let colors = wm_colors(&cfg);
    WM.with(|w| {
        let mut w = w.borrow_mut();
        match (want, w.as_ref()) {
            (true, Some(h)) => h.update(&cfg.wm, colors),
            (true, None) => *w = Some(aether_wm::start(&cfg.wm, colors, wm_game().clone())),
            (false, Some(_)) => {
                if let Some(h) = w.take() {
                    h.stop_and_restore();
                }
            }
            (false, None) => {}
        }
    });
    // Win+Alt chords route only while `wm.tiling_chords` is on.
    sync_win_key();
}

/// Exit / end session: stops the styler and restores every window.
pub(crate) fn stop_wm() {
    if let Some(h) = WM.with(|w| w.borrow_mut().take()) {
        h.stop_and_restore();
    }
}

/// v6.0: brings the shell guard (hard lock, frozen hosts) in line with the live config.
pub(crate) fn sync_shell_guard() {
    crate::shell_guard::sync(&config());
}

/// v6.0: a Win+Alt tiling chord (`wm.tiling_chords`): tiled on the wm thread, never here.
pub(crate) fn wm_tile(cmd: aether_types::TileCmd) {
    if !config().wm.tiling_chords {
        return;
    }
    if WM.with(|w| w.borrow().is_none()) {
        sync_wm();
    }
    WM.with(|w| {
        if let Some(h) = w.borrow().as_ref() {
            h.tile(cmd);
        }
    });
}

/// Whether `raw` belongs to a configured or detected game (the Window Picker never offers the
/// experimental styler actions for it). `false` without a running worker (tests).
pub(crate) fn is_game_window(raw: isize) -> bool {
    let Some(s) = worker::current() else { return false };
    let mut pid = 0u32;
    // SAFETY: stateless window query.
    unsafe {
        GetWindowThreadProcessId(HWND(raw as *mut _), Some(&mut pid));
    }
    if pid == 0 {
        return false;
    }
    let census = s.census.lock().clone();
    let Some(name) = census.name_of(pid) else { return false };
    let active = s.game.lock().active_game.clone();
    let games = s.config.lock().game_executables.clone();
    is_game_exe(name, &games, active.as_deref())
}

/// v6.0 Window Picker: a per-window action (`hwnd` raw, never a game window).
pub(crate) fn wm_window_action(hwnd: isize, action: aether_wm::WinAction) {
    let started = WM.with(|w| w.borrow().is_some());
    if !started {
        let cfg = config();
        WM.with(|w| *w.borrow_mut() = Some(aether_wm::start(&cfg.wm, wm_colors(&cfg), wm_game().clone())));
    }
    WM.with(|w| {
        if let Some(h) = w.borrow().as_ref() {
            h.window_action(hwnd, action);
        }
    });
}

// ---- Shared actions ------------------------------------------------------------------------

pub fn set_theme(theme: ThemeName) {
    edit_config(|c| c.theme = theme);
    repaint_all();
}

pub fn cycle_theme() {
    let next = shared().config.lock().theme.next();
    set_theme(next);
}

pub fn repaint_all() {
    let w = windows();
    invalidate_bars();
    invalidate(w.launcher);
    invalidate(w.overlay);
    crate::control_center::refresh();
    crate::sound_flyout::refresh();
    crate::today::refresh();
    crate::quick_captures::refresh();
    crate::background_apps::refresh();
    crate::gaming_flyout::refresh();
    crate::ai_flyout::refresh();
    crate::dock::refresh_config();
    crate::settings_window::refresh_config();
}

fn audio_changed() {
    invalidate_bars();
    crate::control_center::refresh();
    crate::sound_flyout::refresh();
}

/// Toggles the master mute; the bar updates at once and is corrected by the audio lane.
pub fn toggle_mute() {
    {
        let mut snap = shared().snapshot.lock();
        let a = &mut Arc::make_mut(&mut *snap).audio;
        a.muted = !a.muted;
    }
    shared().audio_lane.quiet(|m, _| m.toggle_master_mute().map(drop));
    audio_changed();
}

/// Steps the master volume.
pub fn change_volume(delta: i32) {
    {
        let mut snap = shared().snapshot.lock();
        let a = &mut Arc::make_mut(&mut *snap).audio;
        a.volume_pct = (a.volume_pct as i32 + delta).clamp(0, 100) as u8;
    }
    let step = delta.clamp(-100, 100) as i8;
    shared().audio_lane.quiet(move |m, _| m.step_master_volume(step).map(drop));
    audio_changed();
}

pub fn toggle_mute_of(target: VolTarget) {
    shared().audio_lane.quiet(move |m, _| match target {
        VolTarget::Device { id, flow } => m.toggle_device_mute(&id, flow).map(drop),
        VolTarget::Session(id) => m.toggle_session_mute(&id).map(drop),
    });
}

/// Makes an output (or input) the default device; `id` may also be a device name.
pub fn switch_audio(id: String, loud: bool) {
    shared().audio_lane.run(loud, move |m, s| {
        let devices = m.snapshot();
        let mut all = devices.outputs.iter().chain(&devices.inputs);
        let found = all.find(|d| d.id == id || d.name.eq_ignore_ascii_case(&id));
        let (target, name) = found.map_or((id.clone(), id.clone()), |d| (d.id.clone(), d.name.clone()));
        m.set_default_device(&target)?;
        s.rescan_network();
        Ok(format!("Audio · {name}"))
    });
}

/// Connects or disconnects a VPN by id or name.
pub fn toggle_vpn(id: String, loud: bool) {
    let cfg = config();
    shared().net_lane.run(loud, move |_, s| {
        let known = s.vpn.lock().clone();
        let entry = known.entries.iter().find(|e| e.id == id || e.name.eq_ignore_ascii_case(&id));
        let entry = entry.ok_or_else(|| format!("VPN not found: {id}"))?;
        let r = aether_connectivity::toggle_vpn(entry, &cfg.vpn);
        if entry.kind != VpnKind::Proton {
            s.rescan_network();
        }
        r
    });
}

pub fn obs_toggle_record(loud: bool) {
    shared().obs_lane.run(loud, |o, _| o.toggle_record().map(|_| "Recording toggled".into()));
}

pub fn obs_toggle_replay(loud: bool) {
    shared().obs_lane.run(loud, |o, _| o.toggle_replay_buffer().map(|_| "Replay buffer toggled".into()));
}

pub fn obs_save_replay(loud: bool) {
    shared().obs_lane.run(loud, |o, _| o.save_replay().map(|_| "Replay saved".into()));
}

pub fn obs_launch(profile: Option<String>, collection: Option<String>, loud: bool) {
    shared().obs_lane.run(loud, move |o, _| {
        o.launch_obs(profile.as_deref(), collection.as_deref(), false).map(|_| "OBS launched".into())
    });
}

pub fn edit_ai_accounts() {
    shared().run_shell(|| open_text_file(&aether_ai::ensure_accounts_template()?).map(|_| "Opened accounts".into()));
}

pub fn open_calendars_folder() {
    shared().run_shell(|| {
        let dir = aether_schedule::ensure_calendars_dir()?;
        shell_open(&dir.display().to_string(), None).map(|_| "Opened calendars folder".into())
    });
}

pub fn open_terminal(admin: bool) {
    let cfg = config();
    shared().run_shell(move || {
        aether_files::open_terminal(&cfg.preferred_terminal, None, admin).map(|_| "Terminal opened".into())
    });
}

/// Opens `path` in `manager` (default: the preferred one), selecting it when `reveal`.
pub fn open_in_manager(manager: Option<String>, path: String, reveal: bool) {
    let cfg = config();
    shared().run_shell(move || {
        let manager = manager.as_deref().unwrap_or(&cfg.preferred_file_manager);
        aether_files::open_in_file_manager(manager, &path, reveal)
            .map(|_| if reveal { "Revealed".into() } else { "Opened".into() })
    });
}

pub fn open_target(target: String) {
    shared().run_shell(move || shell_open(&target, None).map(|_| "Opened".into()));
}

pub fn refresh_layout() {
    let layout = sys::get_keyboard_layout();
    Arc::make_mut(&mut *shared().snapshot.lock()).keyboard_layout = layout;
    audio_changed();
}

/// Locks the launcher engine unless a background scan holds it for longer than `wait`.
pub fn lock_engine(wait: Duration) -> Option<MutexGuard<'static, Option<LauncherEngine>>> {
    shared().engine.try_lock_for(wait)
}

/// Most recent clipboard text, for pasting into our inputs.
pub fn clipboard_text() -> Option<String> {
    if let Some(guard) = lock_engine(Duration::from_millis(50)) {
        if let Some(text) = guard.as_ref().and_then(|e| e.clipboard_entries().first().cloned()) {
            return Some(text);
        }
    }
    match crate::clipboard_watch::read_clipboard_once(None) {
        crate::clipboard_watch::ClipboardReadResult::Text { text, meta }
            if meta.evaluate() == aether_launcher::clipboard::CaptureVerdict::Allow =>
        {
            Some(text)
        }
        _ => None,
    }
}

pub fn notify(title: &str, text: &str) {
    tray::notify(windows().bar, title, text);
}

pub fn pomodoro_phase_changed() {
    let phase = shared().pomodoro_snapshot().phase;
    if phase != PomodoroPhase::Focus {
        notify("AetherShell", worker::phase_message(phase));
    }
    arm_clock();
    repaint_all();
}

/// Shows background-job results as bar toasts (loud outcomes and errors).
pub fn drain_results() {
    let results = std::mem::take(&mut *shared().results.lock());
    for r in results {
        match r.result {
            Ok(msg) if r.loud && !msg.is_empty() => set_bar_toast(msg, true),
            Err(err) if !err.is_empty() => set_bar_toast(err, false),
            _ => {}
        }
    }
}

/// Loads `ConfigStore` safely (`config.v3.toml` with one-way legacy import). Never overwrites invalid files.
pub fn load_config_store() -> aether_config::ConfigStore {
    aether_config::ConfigStore::load()
}

pub fn warn_config_unparseable(path: &std::path::Path) {
    notify(
        "Invalid config file",
        &format!("Loaded defaults without overwriting {}", path.display()),
    );
}

pub fn reload_config() {
    let s = shared();
    let ok = s.config_store.lock().reload_from_disk();
    if !ok {
        if let Some(bad) = s.config_store.lock().unparseable_file().map(|p| p.to_path_buf()) {
            warn_config_unparseable(&bad);
        }
        return;
    }
    let config = s.config_store.lock().config().clone();
    {
        let mut p = s.pomodoro.lock();
        if p.snapshot().phase == PomodoroPhase::Idle {
            *p = sys::PomodoroTimer::new(config.pomodoro_focus_mins, config.pomodoro_break_mins);
        }
    }
    *s.config.lock() = Arc::new(config);
    sync_config_mirrors();
    hide_all_popovers();
    reposition_bar();
    register_hotkeys();
    arm_clock();
    worker::refresh_apps(s);
    s.sync_calendars(false);
    s.refresh_ai();
    s.rescan_network();
    overlay_window::sync();
    sync_win_key();
    sync_dock();
    sync_hot_corners();
    sync_taskbar();
    crate::settings_window::refresh_config();
    repaint_all();
}

pub fn register_hotkeys() {
    let bar = windows().bar;
    let cfg = shared().config.lock();
    let (launcher, lens, dock) = (
        cfg.launcher_hotkey.clone(),
        cfg.lens_hotkey.clone(),
        cfg.dock.hotkey.clone(),
    );
    drop(cfg);
    let bindings = hotkeys::bindings_with_hotkeys(&launcher, &lens, &dock);
    let failed = with_app(|a| {
        hotkeys::unregister_all(bar, &a.bindings);
        a.bindings = bindings;
        hotkeys::register_all(bar, &a.bindings)
    })
    .unwrap_or_default();
    if !failed.is_empty() {
        notify("Hotkeys in use by another app", &failed.join(", "));
    }
}

/// Spawns `aether-shell.exe` (merged binary) with the requested Lens role (`--lens` or `--pick`).
pub fn launch_lens(arg: &str) {
    crate::launcher_window::hide_exclusive();
    if arg == "--lens" {
        record_quick(QuickActionKind::Lens);
    }
    let arg = arg.to_string();
    let Ok(exe) = std::env::current_exe() else {
        set_bar_toast("Could not locate aether-shell.exe".into(), false);
        return;
    };
    // SAFETY: plain call. We just received the hotkey/click, so we may hand the foreground on;
    // ASFW_ANY also covers hot-corner launches.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let _ = std::thread::Builder::new().name("aether-lens-spawn".into()).spawn(move || {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let child = std::process::Command::new(exe).arg(&arg).creation_flags(CREATE_NO_WINDOW).spawn();
        if let Ok(child) = child {
            // SAFETY: plain call naming the process we just started.
            unsafe {
                let _ = AllowSetForegroundWindow(child.id());
            }
        }
    });
}

/// Top-level window classes of the app roles that reload config on [`aether_ui::role_host::config_changed_msg`].
pub const ROLE_HOST_CLASSES: [&str; 3] = ["AetherFilesHost", "AetherPhotosHost", "AetherVideoHost"];

/// Starts `aether-shell.exe <role flag> <extra_args...>` (paths stay separate OS arguments) and
/// lets it take the foreground. Returns the child PID.
pub fn launch_role(role: aether_types::AppRole, extra_args: &[std::ffi::OsString]) -> Result<u32, String> {
    // SAFETY: plain call. A user action just reached us, so we may hand the foreground on.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let pid = sys::process::spawn_self_role(role, extra_args)?;
    // SAFETY: plain call naming the process we just started.
    unsafe {
        let _ = AllowSetForegroundWindow(pid);
    }
    Ok(pid)
}

// ---- v6.0-M2: Aether Files / Aether Photos routing (`apps.files_internal`) -----------------

/// Image extensions AetherShell hands to Aether Photos, and the set "Register Aether Photos"
/// offers Windows (System ▸ About & defaults).
pub const PHOTOS_EXTENSIONS: [&str; 12] =
    [".png", ".jpg", ".jpeg", ".webp", ".bmp", ".gif", ".tif", ".tiff", ".ico", ".heic", ".avif", ".jxr"];

/// Whether Aether Photos opens `path` (by extension, any case).
pub fn is_photo_path(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        PHOTOS_EXTENSIONS.iter().any(|x| x[1..].eq_ignore_ascii_case(e))
    })
}

/// Where one of AetherShell's own opens goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenRoute {
    /// `aether-shell.exe <role flag> <args...>`, each a separate OS argument.
    Role(aether_types::AppRole, Vec<std::ffi::OsString>),
    /// The Windows / preferred file manager opener (the pre-M2 behaviour).
    External,
}

/// A folder (or a file, revealed in its folder): Aether Files when `internal`.
pub fn folder_route(internal: bool, path: &std::path::Path) -> OpenRoute {
    if internal && !path.as_os_str().is_empty() {
        OpenRoute::Role(aether_types::AppRole::Files, vec![path.as_os_str().to_os_string()])
    } else {
        OpenRoute::External
    }
}

/// The Recycle Bin: Aether Files' bin view when `internal`.
pub fn recycle_bin_route(internal: bool) -> OpenRoute {
    if internal {
        OpenRoute::Role(aether_types::AppRole::Files, vec![std::ffi::OsString::from("--recycle-bin")])
    } else {
        OpenRoute::External
    }
}

/// An image: Aether Photos (`--edit` opens the editor) when `internal` and Photos reads the
/// extension; anything else keeps its Windows handler.
pub fn image_route(internal: bool, path: &std::path::Path, edit: bool) -> OpenRoute {
    if !internal || !is_photo_path(path) {
        return OpenRoute::External;
    }
    let mut args = vec![path.as_os_str().to_os_string()];
    if edit {
        args.push(std::ffi::OsString::from("--edit"));
    }
    OpenRoute::Role(aether_types::AppRole::Photos, args)
}

// ---- v6.0-M3: Aether Video routing (`apps.files_internal`) ----------------------------------

/// Video extensions AetherShell hands to Aether Video (same list Aether Video's playlist uses).
#[cfg(test)]
pub const VIDEO_EXTENSIONS: [&str; 10] = aether_video::playlist::VIDEO_EXTENSIONS;

/// Whether Aether Video opens `path` (by extension, any case).
pub fn is_video_path(path: &std::path::Path) -> bool {
    aether_video::playlist::is_video_path(path)
}

/// A video: Aether Video when `internal` and it plays the extension; anything else keeps its
/// Windows handler.
pub fn video_route(path: &std::path::Path, internal: bool) -> OpenRoute {
    if !internal || !is_video_path(path) {
        return OpenRoute::External;
    }
    OpenRoute::Role(aether_types::AppRole::Video, vec![path.as_os_str().to_os_string()])
}

/// An arbitrary launcher / Hub path: folders go to Files, images to Photos, videos to Video, the
/// rest stays external.
pub fn path_route(internal: bool, path: &std::path::Path) -> OpenRoute {
    if path.is_dir() {
        folder_route(internal, path)
    } else if is_video_path(path) {
        video_route(path, internal)
    } else {
        image_route(internal, path, false)
    }
}

/// Display name of what opens folders: "Aether Files" with `apps.files_internal`, else the
/// preferred file manager's name (never a raw exe name).
pub fn folder_opener_name(cfg: &Config) -> String {
    if cfg.apps.files_internal {
        "Aether Files".into()
    } else {
        aether_files::launchers::file_manager_display_name(&cfg.preferred_file_manager).into_owned()
    }
}

/// Runs `route`; `External` (or a role that fails to start) falls back to `external`.
fn open_via(route: OpenRoute, external: impl FnOnce() -> Result<(), String> + Send + 'static) {
    shared().run_shell(move || {
        // A role that fails to start (e.g. a missing exe) falls back silently.
        if let OpenRoute::Role(role, args) = route {
            if launch_role(role, &args).is_ok() {
                return Ok("Opened".into());
            }
        }
        external().map(|_| "Opened".into())
    });
}

/// Opens folder `path` (a file opens its folder with it selected) in Aether Files when
/// `apps.files_internal`, else in the preferred file manager.
pub fn open_folder_or_files(path: &std::path::Path) {
    let cfg = config();
    let route = folder_route(cfg.apps.files_internal, path);
    let manager = cfg.preferred_file_manager.clone();
    let target = path.to_string_lossy().into_owned();
    open_via(route, move || {
        let reveal = !std::path::Path::new(&target).is_dir();
        aether_files::open_in_file_manager(&manager, &target, reveal)
    });
}

/// Opens the Recycle Bin in Aether Files when `apps.files_internal`, else `shell:RecycleBinFolder`.
pub fn open_recycle_bin() {
    open_via(recycle_bin_route(config().apps.files_internal), || shell_open("shell:RecycleBinFolder", None));
}

/// Opens image `path` in Aether Photos (the editor when `edit`) when `apps.files_internal`,
/// else with its Windows handler.
pub fn open_image_or_photos(path: &std::path::Path, edit: bool) {
    let route = image_route(config().apps.files_internal, path, edit);
    let target = path.to_string_lossy().into_owned();
    open_via(route, move || sys::open_file(&target));
}

/// Opens video `path` in Aether Video when `apps.files_internal`, else with its Windows handler
/// (also the fallback when the role fails to start).
pub fn open_video_or_player(path: &std::path::Path) {
    let route = video_route(path, config().apps.files_internal);
    let target = path.to_string_lossy().into_owned();
    open_via(route, move || sys::open_file(&target));
}

/// A capture / stack / Hub media file: videos to [`open_video_or_player`], everything else to
/// [`open_image_or_photos`] (which keeps non-images on their Windows handler).
pub fn open_media(path: &std::path::Path) {
    if is_video_path(path) {
        open_video_or_player(path);
    } else {
        open_image_or_photos(path, false);
    }
}

/// After a successful config flush: role windows re-load `ConfigStore` and tokens.
pub fn broadcast_role_config_changed() {
    aether_ui::role_host::broadcast_config_changed(&ROLE_HOST_CLASSES);
}

/// Flips `config.replace_win_key`, updates hook state, and surfaces a 3s Dynamic Island toast.
pub fn toggle_win_key() {
    edit_config(|c| c.replace_win_key = !c.replace_win_key);
    sync_win_key();
    // Report what the hook really did, never just the config bool.
    let status = with_app(|a| a.win_key.status()).unwrap_or(crate::win_key::WinKeyStatus::Off);
    match status {
        crate::win_key::WinKeyStatus::Active => set_bar_toast("Win key opens the App Menu".into(), true),
        crate::win_key::WinKeyStatus::Off => set_bar_toast("Win key belongs to Windows".into(), true),
        crate::win_key::WinKeyStatus::Unavailable => set_bar_toast(crate::win_key::FAILURE_TEXT.into(), false),
    }
}

/// Synchronizes `WinKeyGuard` hook with `config.replace_win_key` and `config.desktop.replace_win_s` while no game is active.
pub fn sync_win_key() {
    let cfg = config();
    let no_game = shared().game.lock().active_game.is_none();
    let win_tap = cfg.replace_win_key && no_game;
    let win_s = cfg.desktop.replace_win_s && no_game;
    with_app(|a| a.win_key.set_modes(win_tap, win_s));
    invalidate_bars();
}

pub fn open_tray_menu() {
    let bar = windows().bar;
    let cfg = config();
    let tokens = aether_types::DesignTokens::from_config(&cfg);
    with_app(|a| {
        tray::show_ulw_menu(&mut a.tray_menu, a.gfx.ui(), &tokens, bar, worker::WM_APP_TRAY_MENU);
    });
}

pub fn pump_tray_menu() {
    let cfg = config();
    let tokens = aether_types::DesignTokens::from_config(&cfg);
    let Some(outcome) = with_app(|a| a.tray_menu.pump(a.gfx.ui(), &tokens)) else {
        // App state is borrowed further up the stack: retry from the queue instead of dropping it.
        post(windows().bar, crate::worker::WM_APP_TRAY_MENU);
        return;
    };
    if let Some(MenuOutcome::Activated(id)) = outcome {
        // Extras (App Menu, Restore Windows taskbar) are not `TrayCommand`s.
        if let Some(extra) = tray::extra_command(id.0 as usize) {
            tray::run_extra(extra);
            return;
        }
        if let Some(cmd) = crate::power_user_menu::command(id) {
            crate::power_user_menu::run(cmd);
            return;
        }
        if let Some(cmd) = bar_menu_command(id) {
            run_bar_menu(cmd);
        } else if let Some(cmd) = tray::command(id.0 as usize) {
            tray_command(cmd);
        }
    }
}

pub fn sync_dock() {
    let cfg = config();
    if !cfg.dock.enabled {
        crate::dock::hide();
    } else {
        crate::dock::refresh_config();
    }
}

pub fn sync_hot_corners() {
    let cfg = config();
    let bar = windows().bar;
    let mons: Vec<crate::hot_corners::MonitorBounds> = appbar::enumerate()
        .into_iter()
        .map(|m| crate::hot_corners::MonitorBounds {
            left: m.rect.left,
            top: m.rect.top,
            right: m.rect.right,
            bottom: m.rect.bottom,
        })
        .collect();
    let game_active = shared().game.lock().active_game.is_some();
    with_app(|a| {
        let fullscreen_block = a.bar.any_fullscreen() || game_active;
        // An auto-hiding Dock stays edge-revealable even with hot corners off.
        a.hot_corners.sync_runtime_with_dock(
            bar,
            TIMER_HOT_CORNERS,
            &cfg.hot_corners,
            &cfg.dock,
            &mons,
            fullscreen_block,
        );
    });
}

pub fn sync_taskbar() {
    sync_taskbar_with_confirm(false);
}

/// Applies `config.desktop.taskbar_mode`. With `arm_confirm` (Settings ▸ Desktop) a real change
/// away from `Untouched` opens the single 30 s Keep/Revert session (`confirm`, banner + tray row).
pub fn sync_taskbar_with_confirm(arm_confirm: bool) {
    let cfg = config();
    let target = cfg.desktop.taskbar_mode;
    let result = with_app(|a| {
        let prev = a.taskbar.current_mode();
        if prev == target {
            return Ok(None);
        }
        a.taskbar.apply_mode(target)?;
        Ok(Some(prev))
    });
    match result {
        Some(Ok(Some(prev))) => {
            // Lock and freeze follow the mode that is really enforced now.
            sync_shell_guard();
            if arm_confirm && target != aether_types::TaskbarMode::Untouched {
                crate::confirm::arm_taskbar(prev, &cfg);
                set_bar_toast("Taskbar changed \u{2014} Keep or Revert within 30 s".into(), true);
            } else if crate::confirm::session().is_some_and(|s| s.kind == crate::confirm::Kind::Taskbar) {
                // Back to untouched (or a non-interactive sync): nothing left to confirm.
                crate::confirm::keep();
            }
        }
        Some(Err(e)) => set_bar_toast(e, false),
        _ => {}
    }
}

pub fn dispatch_corner_action(action: aether_types::CornerAction) {
    use aether_types::CornerAction;
    match action {
        CornerAction::None => {}
        CornerAction::Launcher => launcher_window::toggle(),
        CornerAction::Dock => crate::dock::toggle(),
        CornerAction::Captures => open_hub_tab(HubTab::Captures),
        CornerAction::Obs => open_hub_tab(HubTab::Obs),
        CornerAction::Gaming => open_hub_tab(HubTab::Gaming),
        CornerAction::Settings => crate::settings_window::open(),
        CornerAction::NotificationCenter => {
            if let Err(e) = crate::taskbar_ctl::trigger_notification_center() {
                set_bar_toast(e, false);
            }
        }
        CornerAction::Lens => launch_lens("--lens"),
        CornerAction::ShowDesktop => crate::hot_corners::toggle_show_desktop(),
    }
}

fn arm_toast_timer(delay: Option<Duration>) {
    let bar = windows().bar;
    if let Some(d) = delay {
        let ms = d.as_millis().clamp(50, 60_000) as u32;
        // One-shot timer for active toasts only.
        crate::frame::arm_timer(bar, TIMER_TOAST, ms, None);
    } else {
        stop_timer(bar, TIMER_TOAST);
    }
}

pub fn on_replay_output_event() {
    let cfg = config();
    let Some(ev) = shared().last_replay.lock().take() else { return };
    if !cfg.media.replay_toast_enabled {
        return;
    }
    let path = match &ev {
        aether_types::ObsOutputEvent::ReplaySaved { path }
        | aether_types::ObsOutputEvent::RecordingStopped { path } => path.as_str(),
        _ => return,
    };
    let thumb = shared()
        .media
        .lock()
        .iter()
        .find(|m| m.path.eq_ignore_ascii_case(path) && !m.thumb_bgra.is_empty())
        .map(|m| aether_ui::scene::BitmapData {
            key: m.modified_epoch ^ (m.size_bytes << 16) ^ (m.path.len() as u64),
            width: m.thumb_width,
            height: m.thumb_height,
            bgra: m.thumb_bgra.clone(),
        });
    let tokens = aether_types::DesignTokens::from_config(&cfg);
    let game_active = shared().game.lock().active_game.is_some();
    let next = with_app(|a| {
        a.replay_toast.push_output_event(
            a.gfx.ui(),
            &tokens,
            &ev,
            cfg.media.replay_toast_secs,
            game_active,
            thumb,
        )
    })
    .flatten();
    arm_toast_timer(next);
}

pub fn tick_replay_toast() {
    let cfg = config();
    let tokens = aether_types::DesignTokens::from_config(&cfg);
    let next = with_app(|a| a.replay_toast.tick(a.gfx.ui(), &tokens)).flatten();
    arm_toast_timer(next);
}

pub fn pump_replay_toast() {
    let cfg = config();
    let tokens = aether_types::DesignTokens::from_config(&cfg);
    let pumped = with_app(|a| a.replay_toast.pump(a.gfx.ui(), &tokens));
    let Some((actions, next)) = pumped else { return };
    arm_toast_timer(next);
    for act in actions {
        match act {
            crate::replay_toast::ReplayToastAction::CopyFile(path) => copy_file(path, "replay"),
            crate::replay_toast::ReplayToastAction::Reveal(path) => {
                open_in_manager(None, path, true);
            }
            crate::replay_toast::ReplayToastAction::LocalSend(path) => {
                let exe = config().localsend_exe.clone();
                shared().run_shell(move || {
                    aether_connectivity::send_file_with_localsend(&exe, &path)
                        .map(|_| "Handed replay to LocalSend".into())
                });
            }
        }
    }
}

pub fn retarget_replay_toasts() {
    let cfg = config();
    let tokens = aether_types::DesignTokens::from_config(&cfg);
    let game_active = shared().game.lock().active_game.is_some();
    with_app(|a| a.replay_toast.retarget_if_open(a.gfx.ui(), &tokens, game_active));
}

pub fn set_bar_toast(text: String, ok: bool) {
    let live = with_app(|a| {
        a.bar.shared.toast = Some(Toast::new(if ok { Ok(text) } else { Err(text) }));
        a.bar.live().hwnd
    });
    invalidate(live.unwrap_or(windows().bar));
}

/// Opens a text file; .toml often has no association, so fall back to Notepad.
fn open_text_file(path: &std::path::Path) -> Result<(), String> {
    let p = path.display().to_string();
    shell_open(&p, None).or_else(|_| shell_open("notepad.exe", Some(&format!("\"{p}\""))))
}

pub fn open_config() {
    shared().flush_config_now(false);
    shared().run_shell(move || {
        let path = aether_config::active_config_path();
        open_text_file(&path).map(|_| "Opened config".into())
    });
}

/// Opens a file, folder or program. Blocks on the shell: worker threads only.
fn shell_open(target: &str, args: Option<&str>) -> Result<(), String> {
    let file = HSTRING::from(target);
    let params = args.map(HSTRING::from);
    let params = params.as_ref().map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr()));
    // SAFETY: NUL-terminated strings that outlive the call.
    let r = unsafe { ShellExecuteW(None, w!("open"), &file, params, PCWSTR::null(), SW_SHOWNORMAL) };
    match r.0 as isize {
        code if code > 32 => Ok(()),
        code => Err(format!("Failed to open {target} (code {code})")),
    }
}

pub fn open_scripts_folder() {
    open_target(scripts_dir().display().to_string());
}

/// PowerShell arguments for the preview run. `-WhatIf` is unconditional: the shell itself never
/// changes OS settings.
pub fn debloat_args(script: &str) -> String {
    format!("-NoProfile -NoExit -ExecutionPolicy Bypass -File \"{script}\" -WhatIf")
}

/// Opens a visible console with the `-WhatIf` dry run, or the scripts folder if unavailable.
pub fn run_debloat_preview() {
    shared().run_shell(|| {
        let dir = scripts_dir();
        let script = dir.join(DEBLOAT_SCRIPT);
        let started = script.exists()
            && shell_open("powershell.exe", Some(&debloat_args(&script.display().to_string()))).is_ok();
        if !started {
            shell_open(&dir.display().to_string(), None)?;
        }
        Ok("Debloat preview opened".into())
    });
}

pub fn tray_command(cmd: TrayCommand) {
    match cmd {
        TrayCommand::Settings => crate::settings_window::open(),
        TrayCommand::Launcher => launcher_window::show(""),
        TrayCommand::Lens => launch_lens("--lens"),
        TrayCommand::ColorPick => launch_lens("--pick"),
        TrayCommand::Dock => crate::dock::toggle(),
        TrayCommand::Hub(tab) => open_hub_tab(tab),
        TrayCommand::Overlay => overlay_window::toggle(),
        TrayCommand::SaveReplay => obs_save_replay(true),
        TrayCommand::CycleTheme => cycle_theme(),
        TrayCommand::OpenConfig => open_config(),
        TrayCommand::ReloadConfig => reload_config(),
        TrayCommand::DebloatFolder => open_scripts_folder(),
        TrayCommand::Exit => {
            // SAFETY: own window, on its own thread, nothing borrowed.
            unsafe {
                let _ = DestroyWindow(windows().bar);
            }
        }
    }
}

/// Elevated foreground windows do not receive our synthesized input (UIPI).
fn is_elevated_window(fg: HWND) -> bool {
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
    let mut pid = 0u32;
    // SAFETY: plain queries writing into sized locals; handles are closed before returning.
    unsafe {
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            // Access denied to a medium-IL query is itself a sign of a protected / elevated process.
            return false;
        };
        let mut token = windows::Win32::Foundation::HANDLE::default();
        let mut elevated = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let ok = OpenProcessToken(process, TOKEN_QUERY, &mut token).is_ok()
            && GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elevated as *mut TOKEN_ELEVATION as *mut _),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
            .is_ok();
        if !token.is_invalid() {
            let _ = windows::Win32::Foundation::CloseHandle(token);
        }
        let _ = windows::Win32::Foundation::CloseHandle(process);
        ok && elevated.TokenIsElevated != 0
    }
}

/// One hint per session when shortcuts meet an elevated foreground window.
fn maybe_uipi_hint(fg: HWND) {
    let cfg = config();
    let hooks = cfg.desktop.shell_chords || cfg.replace_win_key || cfg.desktop.replace_win_s;
    if !hooks || RUNNING_ELEVATED.get() || fg.is_invalid() {
        return;
    }
    if with_app(|a| a.bar.shared.uipi_hinted).unwrap_or(true) || !is_elevated_window(fg) {
        return;
    }
    with_app(|a| a.bar.shared.uipi_hinted = true);
    set_bar_toast("Shortcuts pause while an admin window is in front".into(), true);
}

/// One island hint per session while AetherShell runs next to the Windows shell.
pub fn maybe_discovery_hint() {
    let cfg = config();
    if cfg.desktop.first_run_banner_dismissed || !aether_types::OsSurfaceState::from_config(&cfg).all_off() {
        return;
    }
    if with_app(|a| std::mem::replace(&mut a.bar.shared.discovery_hinted, true)) != Some(false) {
        return;
    }
    set_bar_toast("Make AetherShell your desktop from the tray menu".into(), true);
}

pub fn bar_edge() -> BarEdge {
    shared().config.lock().edge
}

/// Applies an edit to the OBS section and persists it.
pub fn edit_obs(f: impl FnOnce(&mut ObsConfig)) {
    edit_config(|c| f(&mut c.obs));
}

/// Arms one-shot bar timer `id` after `delay` (re-arming replaces it).
fn arm_once(id: usize, delay: Duration) {
    let ms = delay.as_millis().clamp(1, 60_000) as u32;
    // Pausable one-shot on the controller window; its handler stops it.
    crate::frame::arm_timer(windows().bar, id, ms, None);
}

// ---- Timer hygiene ---------------------------------------------------------------------------

#[cfg(debug_assertions)]
static TIMER_FIRES: [std::sync::atomic::AtomicU32; 16] = [const { std::sync::atomic::AtomicU32::new(0) }; 16];

#[cfg(debug_assertions)]
fn timer_slot(id: usize) -> usize {
    id.min(15)
}

/// Counts a bar `WM_TIMER` (debug builds), so idle can be verified to be 0 Hz.
pub fn record_timer_fire(id: usize) {
    #[cfg(debug_assertions)]
    TIMER_FIRES[timer_slot(id)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(debug_assertions))]
    let _ = id;
}

/// Bar `WM_TIMER`s seen for `id` (ids above 14 share one slot).
#[cfg(debug_assertions)]
pub fn timer_fires(id: usize) -> u32 {
    TIMER_FIRES[timer_slot(id)].load(std::sync::atomic::Ordering::Relaxed)
}

/// One breathing step of the recording square.
pub fn rec_pulse_tick() {
    with_app(|a| {
        a.bar.shared.rec_pulse_armed = false;
        a.bar.shared.rec_pulse.advance();
    });
    // The paint re-arms the next step while recording is still on screen.
    invalidate_bars();
}

// ---- Game focus pacing -----------------------------------------------------------------------

/// `true` when `name` (a census process name) is a configured or detected game executable.
pub fn is_game_exe(name: &str, games: &[String], active: Option<&str>) -> bool {
    let base = |s: &str| s.rsplit(['\\', '/']).next().unwrap_or(s).trim().to_string();
    let name = base(name);
    !name.is_empty() && games.iter().map(|g| base(g)).chain(active.map(base)).any(|g| g.eq_ignore_ascii_case(&name))
}

/// Whether `hwnd` covers its whole monitor (exclusive or borderless fullscreen).
fn covers_monitor(hwnd: HWND) -> bool {
    let mut r = RECT::default();
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: queries writing into sized locals.
    unsafe {
        if GetWindowRect(hwnd, &mut r).is_err()
            || !GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool()
        {
            return false;
        }
    }
    let m = mi.rcMonitor;
    r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
}

/// Game focus of `fg`, from the census pid→name map (no `OpenProcess`).
fn classify_foreground(fg: HWND) -> u8 {
    if fg.is_invalid() {
        return worker::GAME_FOCUS_NONE;
    }
    let mut pid = 0u32;
    // SAFETY: stateless window query.
    unsafe {
        GetWindowThreadProcessId(fg, Some(&mut pid));
    }
    if pid == 0 || pid == std::process::id() {
        return worker::GAME_FOCUS_NONE;
    }
    let census = shared().census.lock().clone();
    let Some(name) = census.name_of(pid) else { return worker::GAME_FOCUS_NONE };
    let active = shared().game.lock().active_game.clone();
    if !is_game_exe(name, &config().game_executables, active.as_deref()) {
        return worker::GAME_FOCUS_NONE;
    }
    if covers_monitor(fg) {
        worker::GAME_FOCUS_FULLSCREEN
    } else {
        worker::GAME_FOCUS_WINDOWED
    }
}

unsafe extern "system" fn on_foreground_event(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object == OBJID_WINDOW.0 {
        refresh_game_focus(hwnd);
        // UIPI: an elevated window in front hides keys from our hook. Say so once per session.
        if crate::win_key::elevated_foreground_hint() {
            set_bar_toast(crate::win_key::ELEVATED_TEXT.into(), false);
        }
    }
}

/// Watches foreground changes on the bar thread (out of context, never our own windows).
pub fn install_focus_hook() -> HWINEVENTHOOK {
    // SAFETY: the callback is a plain function that lives for the whole process.
    unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_foreground_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    }
}

/// Re-evaluates the game focus for foreground window `fg`, then bar suspension and held cards.
pub fn refresh_game_focus(fg: HWND) {
    let focus = classify_foreground(fg);
    let prev = shared().game_focus();
    let mon = if focus == worker::GAME_FOCUS_NONE {
        0
    } else {
        // SAFETY: stateless monitor lookup.
        unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST).0 as isize }
    };
    GAME_MONITOR.set(mon);
    if prev != focus {
        shared().set_game_focus(focus);
        wm_game().store(focus, std::sync::atomic::Ordering::Release);
    }
    refresh_live_slot(fg);
    update_suspension();
    maybe_uipi_hint(fg);
    if focus == worker::GAME_FOCUS_NONE {
        maybe_flush_quiet();
    }
}

fn monitor_of(hwnd: HWND) -> HMONITOR {
    // SAFETY: stateless monitor lookup.
    unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }
}

/// The live (active monitor's) slot's monitor.
fn bar_monitor() -> HMONITOR {
    monitor_of(with_app(|a| a.bar.live().hwnd).unwrap_or(windows().bar))
}

/// Suspends each slot while a fullscreen game has the focus on its monitor.
fn update_suspension() {
    let full = shared().game_focus() == worker::GAME_FOCUS_FULLSCREEN;
    let game_mon = GAME_MONITOR.get();
    for hwnd in bar_windows() {
        set_slot_suspended(hwnd, full && game_mon != 0 && game_mon == monitor_of(hwnd).0 as isize);
    }
}

/// Per-slot fullscreen suppression; bar timers and frames stop once every slot is suspended.
pub fn set_slot_suspended(hwnd: HWND, on: bool) {
    let Some((was, all)) = with_app(|a| {
        let s = a.bar.slot_mut(hwnd)?;
        let was = std::mem::replace(&mut s.suspended, on);
        Some((was, a.bar.all_suspended()))
    })
    .flatten() else {
        return;
    };
    if was == on {
        return;
    }
    let bar = windows().bar;
    if on {
        with_app(|a| {
            if a.bar.slot_mut(hwnd).is_some_and(|s| s.hover.is_some()) {
                a.hub_tooltip.hide();
            }
        });
        if all {
            for id in [TIMER_CLOCK, TIMER_REC_PULSE, TIMER_COALESCE, TIMER_BAR_TIP] {
                stop_timer(bar, id);
            }
            stop_bar_frames();
            with_app(|a| {
                a.bar.shared.rec_pulse_armed = false;
                a.bar.shared.rec_pulse.reset();
                a.bar.shared.animating = false;
            });
        }
    } else {
        // Repaint once on exit and restart the clock.
        invalidate(hwnd);
        arm_clock();
    }
}

// ---- Captures --------------------------------------------------------------------------------

/// User is busy on `mon`: Focus assist / presentation / D3D fullscreen, a fullscreen app on the
/// bar's monitor, or a focused game there. Other monitors stay allowed.
pub fn quiet(mon: HMONITOR) -> bool {
    let game_mon = GAME_MONITOR.get();
    let on_game_mon = game_mon != 0 && game_mon == mon.0 as isize;
    // SAFETY: plain shell query.
    let busy = unsafe { SHQueryUserNotificationState() }
        .is_ok_and(|s| s == QUNS_BUSY || s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE);
    let bar_full = with_app(|a| a.bar.slots.iter().any(|s| s.fullscreen && monitor_of(s.hwnd) == mon)).unwrap_or(false);
    (busy && (game_mon == 0 || on_game_mon)) || bar_full || (shared().game_focus() != worker::GAME_FOCUS_NONE && on_game_mon)
}

fn anchor_monitor(anchor: &Anchor) -> HMONITOR {
    match anchor {
        // SAFETY: stateless monitor lookup from a rect value.
        Anchor::DockTile(r) | Anchor::BarPill(r) => unsafe { MonitorFromRect(r, MONITOR_DEFAULTTONEAREST) },
        Anchor::Corner(m) => *m,
    }
}

/// Dock stack tile, else the bar's Shots pill, else the bar monitor's corner.
fn card_anchor(tile: Option<RECT>) -> Anchor {
    if let Some(r) = tile {
        return Anchor::DockTile(r);
    }
    let pill = with_app(|a| {
        let s = a.bar.live();
        if s.suspended {
            return None;
        }
        s.pill_screen_rect(HitAction::Hub(HubTab::Captures))
            .or_else(|| s.pill_screen_rect(HitAction::QuickAction(QuickActionKind::Captures)))
    });
    pill.flatten().map_or_else(|| Anchor::Corner(bar_monitor()), Anchor::BarPill)
}

fn card_kind(kind: aether_system::folder_watch::DropKind) -> CaptureKind {
    use aether_system::folder_watch::DropKind;
    match kind {
        DropKind::Screenshot => CaptureKind::Screenshot,
        DropKind::Download => CaptureKind::Download,
        DropKind::Recording => CaptureKind::Recording,
    }
}

/// Stable bitmap cache key for a capture's thumbnail.
fn thumb_key(path: &str, epoch: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    epoch.hash(&mut h);
    h.finish()
}

/// Single router for a landed screenshot, download or recording.
pub fn on_capture(ev: worker::CaptureNotification) {
    use aether_system::folder_watch::DropKind;
    let kind = ev.event.kind;
    let path = ev.event.path.display().to_string();
    let epoch = ev.event.at.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    // (a) Dock stack: badge + bounce, and its tile anchors the card while the Dock shows.
    let tile = crate::dock::on_stack_capture(kind, &ev.event.path);
    let thumb = ev
        .thumb_bgra
        .filter(|(w, h, px)| *w > 0 && *h > 0 && px.len() >= *w as usize * *h as usize * 4)
        .map(|(w, h, px)| (w, h, Arc::<[u8]>::from(px)));
    // (b) Bar Shots pill: latest thumbnail, unseen count and one pulse.
    if kind == DropKind::Screenshot {
        let item = thumb.as_ref().map(|(w, h, px)| ScreenshotItem {
            path: path.clone(),
            name: ev.event.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            modified_epoch: epoch,
            size_bytes: 0,
            thumb_width: *w,
            thumb_height: *h,
            thumb_bgra: px.clone(),
        });
        let animate = animations();
        let now = chrono::Utc::now().timestamp();
        with_app(|a| {
            let sh = &mut a.bar.shared;
            if item.is_some() {
                sh.shots_latest = item;
            }
            sh.shots_unseen = sh.shots_unseen.saturating_add(1);
            // Bursts coalesce inside the engine.
            sh.quick.record_shot(now);
            if animate && !a.bar.all_suspended() {
                a.bar.shared.shots_pulse = Some(Instant::now());
                a.kick_motion();
            }
        });
        invalidate_bars();
    }
    // (c) Captures flyout refresh.
    crate::quick_captures::refresh();
    // (d) The card, or a held summary while the user is busy there.
    if !config().media.capture_popups {
        return;
    }
    let card = CaptureCard {
        kind: card_kind(kind),
        thumb: thumb.map(|(width, height, bgra)| aether_ui::scene::BitmapData {
            key: thumb_key(&path, epoch),
            width,
            height,
            bgra,
        }),
        path,
        title: ev.title,
        meta: ev.meta,
    };
    let anchor = card_anchor(tile);
    if quiet(anchor_monitor(&anchor)) {
        with_app(|a| a.quiet_captures.push(card));
        return;
    }
    show_card(card, anchor);
}

fn show_card(card: CaptureCard, anchor: Anchor) {
    let tokens = DesignTokens::from_config(&config());
    let shown = with_app(|a| a.capture_card.show(a.gfx.ui(), &tokens, card, anchor));
    if let Some(Err(e)) = shown {
        set_bar_toast(format!("Couldn't show capture: {e}"), false);
    }
    tick_capture_card();
}

/// Shows one summary card for captures held back while the user was busy, once it is calm.
pub fn maybe_flush_quiet() {
    if with_app(|a| a.quiet_captures.is_empty()).unwrap_or(true) {
        return;
    }
    let anchor = card_anchor(None);
    if quiet(anchor_monitor(&anchor)) {
        return;
    }
    let held = with_app(|a| std::mem::take(&mut a.quiet_captures)).unwrap_or_default();
    let n = held.len();
    let Some(mut card) = held.into_iter().last() else { return };
    if n > 1 {
        card.title = format!("{n} new captures");
        card.meta = "While you were busy".into();
    }
    show_card(card, anchor);
}

/// Expires the card; the TTL timer runs only while a card is visible.
pub fn tick_capture_card() {
    let next = with_app(|a| a.capture_card.tick(Instant::now())).flatten();
    match next {
        Some(d) => arm_once(TIMER_CARD, d),
        None => stop_timer(windows().bar, TIMER_CARD),
    }
}

/// Acts on capture-card input. Call with nothing borrowed (drag runs a modal loop).
pub fn pump_capture_card() {
    let tokens = DesignTokens::from_config(&config());
    let Some((action, card)) = with_app(|a| {
        let action = a.capture_card.pump(a.gfx.ui(), &tokens);
        (action, a.capture_card.current().cloned())
    }) else {
        // App state is borrowed further up the stack: retry from the queue.
        post(windows().bar, WM_APP_CARD);
        return;
    };
    tick_capture_card();
    let (Some(action), Some(card)) = (action, card) else { return };
    match action {
        CardAction::Copy => copy_file(card.path, "capture"),
        CardAction::Drag => {
            let thumb = card.thumb.as_ref().map(|b| crate::ole_drag::DragThumb {
                width: b.width,
                height: b.height,
                bgra: &b.bgra,
            });
            if let crate::ole_drag::DragResult::Failed(hr) = crate::ole_drag::drag_files_with(&[card.path], thumb) {
                set_bar_toast(format!("Couldn't drag capture ({hr:#010x})"), false);
            }
        }
        CardAction::Open => open_target(card.path),
        CardAction::Reveal => open_in_manager(None, card.path, true),
        CardAction::Search => shared().search_image_file(card.path),
        CardAction::Dismiss => {}
    }
}

/// Copies one file to the clipboard; a failure is shown, never reported as success.
fn copy_file(path: String, what: &str) {
    match crate::ole_drag::copy_files_to_clipboard(None, &[path]) {
        Ok(()) => set_bar_toast(format!("Copied {what}"), true),
        Err(e) => set_bar_toast(format!("Couldn't copy {what}: {e}"), false),
    }
}

/// Path of the latest screenshot.
fn latest_shot() -> Option<String> {
    with_app(|a| a.bar.shared.shots_latest.as_ref().map(|s| s.path.clone()))
        .flatten()
        .or_else(|| shared().shots.lock().first().map(|s| s.path.clone()))
}

/// Opens Captures and marks every capture as seen.
fn open_captures() {
    with_app(|a| a.bar.shared.shots_unseen = 0);
    invalidate_bars();
    crate::quick_captures::toggle();
}

/// Opens Quick Captures under `anchor`, marks every capture as seen and records the use.
fn open_captures_at(anchor: &BarAnchor) {
    with_app(|a| a.bar.shared.shots_unseen = 0);
    invalidate_bars();
    crate::quick_captures::toggle_at(anchor);
    record_quick(QuickActionKind::Captures);
}

// ---- Bar menus -------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarMenuCmd {
    ToggleRecord,
    SaveReplay,
    Overlay,
    CopyLatest,
    RevealLatest,
    OpenShots,
    SearchLatest,
    /// Quick Action preference: follow the usage engine.
    QuickAuto,
    /// Quick Action preference: pin a kind.
    QuickKind(QuickActionKind),
    /// Quick Action preference: hide the pill.
    QuickNone,
    CustomizeBar,
}

const BAR_MENU: [BarMenuCmd; 16] = [
    BarMenuCmd::ToggleRecord,
    BarMenuCmd::SaveReplay,
    BarMenuCmd::Overlay,
    BarMenuCmd::CopyLatest,
    BarMenuCmd::RevealLatest,
    BarMenuCmd::OpenShots,
    BarMenuCmd::SearchLatest,
    BarMenuCmd::QuickAuto,
    BarMenuCmd::QuickKind(QuickActionKind::Captures),
    BarMenuCmd::QuickKind(QuickActionKind::Lens),
    BarMenuCmd::QuickKind(QuickActionKind::Clipboard),
    BarMenuCmd::QuickKind(QuickActionKind::Files),
    BarMenuCmd::QuickKind(QuickActionKind::Media),
    BarMenuCmd::QuickKind(QuickActionKind::Notes),
    BarMenuCmd::QuickNone,
    BarMenuCmd::CustomizeBar,
];

/// Check mark glyph of the current Quick Action preference.
const CHECK_GLYPH: char = '\u{E73E}';

fn bar_menu_id(cmd: BarMenuCmd) -> ActionId {
    ActionId(BAR_MENU_BASE + BAR_MENU.iter().position(|c| *c == cmd).unwrap_or(0) as u32)
}

pub fn bar_menu_command(id: ActionId) -> Option<BarMenuCmd> {
    BAR_MENU.get(id.0.checked_sub(BAR_MENU_BASE)? as usize).copied()
}

/// OBS pill menu; rows that would do nothing are hidden.
pub fn obs_menu_entries(obs: &ObsSnapshot, overlay_on: bool) -> Vec<MenuEntry> {
    let item = |cmd, label: &str| MenuEntry::action(bar_menu_id(cmd), label);
    let mut v = Vec::new();
    if obs.running {
        v.push(item(BarMenuCmd::ToggleRecord, if obs.recording { "Stop recording" } else { "Start recording" }));
    }
    if obs.replay_active {
        v.push(item(BarMenuCmd::SaveReplay, "Save replay"));
    }
    v.push(item(BarMenuCmd::Overlay, if overlay_on { "Hide input overlay" } else { "Input overlay" }));
    v
}

/// Shots pill menu.
pub fn shots_menu_entries(has_latest: bool) -> Vec<MenuEntry> {
    let item = |cmd, label: &str| MenuEntry::action(bar_menu_id(cmd), label);
    let mut v = Vec::new();
    if has_latest {
        v.push(item(BarMenuCmd::CopyLatest, "Copy latest"));
        v.push(item(BarMenuCmd::RevealLatest, "Reveal latest"));
    }
    v.push(item(BarMenuCmd::OpenShots, "Open Screenshots"));
    if has_latest {
        v.push(item(BarMenuCmd::SearchLatest, "Search latest"));
    }
    v
}

/// Quick Action pill menu: the preference (current one checked) and "Customize bar…".
pub fn quick_menu_entries(pref: &QuickActionPref) -> Vec<MenuEntry> {
    let item = |cmd: BarMenuCmd, label: &str, on: bool| MenuEntry::Action {
        id: bar_menu_id(cmd),
        label: label.into(),
        shortcut: None,
        icon: on.then_some(CHECK_GLYPH),
        danger: false,
        disabled: false,
    };
    let mut v = vec![item(BarMenuCmd::QuickAuto, "Auto (most used)", pref.is_auto())];
    for kind in QuickActionKind::ALL {
        v.push(item(BarMenuCmd::QuickKind(kind), bar_ui::quick_label(kind), pref.kind() == Some(kind)));
    }
    v.push(item(BarMenuCmd::QuickNone, "None", pref.is_hidden()));
    v.push(MenuEntry::Separator);
    v.push(item(BarMenuCmd::CustomizeBar, "Customize bar\u{2026}", false));
    v
}

/// Crisp ULW menu at the cursor, pumped through `WM_APP_TRAY_MENU`.
fn show_bar_menu(entries: Vec<MenuEntry>) {
    let mut pt = POINT::default();
    // SAFETY: local out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    show_menu_at(entries, (pt.x, pt.y), None);
}

/// Shows `entries` on the shared context-menu host at `pt` (screen px) inside `work` (default:
/// the work area of the monitor under `pt`).
pub fn show_menu_at(entries: Vec<MenuEntry>, pt: (i32, i32), work: Option<(RECT, u32)>) {
    use aether_ui::overlay::toast::{enum_monitors, monitor_index_at};
    let bar = windows().bar;
    let tokens = tokens();
    let (work, dpi) = match work {
        Some((r, dpi)) if r.right > r.left && r.bottom > r.top => (
            aether_ui::scene::Rect::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32),
            dpi.max(96),
        ),
        _ => {
            let monitors = enum_monitors();
            let mon = monitor_index_at(&monitors, pt).and_then(|i| monitors.get(i));
            mon.map_or_else(|| (aether_ui::scene::Rect::new(0.0, 0.0, 1920.0, 1040.0), 96), |m| (m.rect(), m.dpi))
        }
    };
    let state = MenuState::new(entries, (pt.0 as f32, pt.1 as f32), work, dpi);
    with_app(|a| {
        a.hub_tooltip.hide();
        a.tray_menu.set_notify(bar, worker::WM_APP_TRAY_MENU);
        let _ = a.tray_menu.show(a.gfx.ui(), &tokens, state);
    });
}

fn set_quick_pref(pref: QuickActionPref) {
    edit_config(|c| c.bar_layout.quick_action = pref);
    invalidate_bars();
    crate::settings_window::refresh_config();
}

pub fn run_bar_menu(cmd: BarMenuCmd) {
    match cmd {
        BarMenuCmd::ToggleRecord => obs_toggle_record(true),
        BarMenuCmd::SaveReplay => obs_save_replay(true),
        BarMenuCmd::Overlay => overlay_window::toggle(),
        BarMenuCmd::OpenShots => open_captures(),
        BarMenuCmd::QuickAuto => set_quick_pref(QuickActionPref::Auto),
        BarMenuCmd::QuickKind(kind) => set_quick_pref(QuickActionPref::pinned(kind)),
        BarMenuCmd::QuickNone => set_quick_pref(QuickActionPref::None),
        BarMenuCmd::CustomizeBar => crate::settings_window::open_section(crate::settings_window::SettingsSection::TopBar),
        BarMenuCmd::CopyLatest | BarMenuCmd::RevealLatest | BarMenuCmd::SearchLatest => {
            let Some(path) = latest_shot() else {
                set_bar_toast("No screenshots yet".into(), false);
                return;
            };
            match cmd {
                BarMenuCmd::CopyLatest => copy_file(path, "screenshot"),
                BarMenuCmd::RevealLatest => open_in_manager(None, path, true),
                _ => shared().search_image_file(path),
            }
        }
    }
}

/// Shows the bar tooltip for the hovered pill once its delay has passed.
pub fn sync_bar_tip() {
    let tokens = tokens();
    let side = if bar_edge() == BarEdge::Bottom { TipSide::Above } else { TipSide::Below };
    with_app(|a| {
        if a.hub_tooltip.state.hover_target != Some(BAR_TIP_ID) {
            return;
        }
        // The hovered slot (only one slot holds the pointer).
        let Some(slot) = a.bar.slots.iter().find(|s| s.hover.is_some() && !s.suspended) else { return };
        let Some(r) = slot.hover.and_then(|h| slot.pill_screen_rect(h)) else { return };
        let target = aether_ui::scene::Rect::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
        let m = slot.monitor.rect;
        let work = aether_ui::scene::Rect::new(m.left as f32, m.top as f32, (m.right - m.left) as f32, (m.bottom - m.top) as f32);
        let dpi = slot.monitor.dpi.max(96);
        a.hub_tooltip.side = side;
        let _ = a.hub_tooltip.sync(a.gfx.ui(), &tokens, target, work, dpi, Instant::now());
    });
}

/// Transient message with expiry.
pub struct Toast {
    pub text: String,
    pub ok: bool,
    pub until: Instant,
}

impl Toast {
    pub fn new(r: Result<String, String>) -> Self {
        let (text, ok) = match r {
            Ok(t) => (t, true),
            Err(t) => (t, false),
        };
        Self { text, ok, until: Instant::now() + Duration::from_millis(3000) }
    }

    pub fn live(&self) -> bool {
        Instant::now() < self.until
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_internal_off_keeps_every_open_external() {
        use std::path::Path;
        let dir = std::env::temp_dir();
        assert_eq!(folder_route(false, &dir), OpenRoute::External);
        assert_eq!(recycle_bin_route(false), OpenRoute::External);
        assert_eq!(image_route(false, Path::new(r"C:\a.png"), false), OpenRoute::External);
        assert_eq!(image_route(false, Path::new(r"C:\a.png"), true), OpenRoute::External);
        assert_eq!(path_route(false, &dir), OpenRoute::External);
        // The fresh-install default never routes anything to Aether Files / Photos.
        assert!(!aether_types::Config::default().apps.files_internal);
    }

    #[test]
    fn files_internal_on_routes_folders_bin_and_images() {
        use aether_types::AppRole;
        use std::ffi::OsString;
        use std::path::Path;
        let dir = std::env::temp_dir();
        assert_eq!(folder_route(true, &dir), OpenRoute::Role(AppRole::Files, vec![dir.clone().into_os_string()]));
        assert_eq!(folder_route(true, Path::new("")), OpenRoute::External);
        assert_eq!(recycle_bin_route(true), OpenRoute::Role(AppRole::Files, vec![OsString::from("--recycle-bin")]));
        let shot = Path::new(r"C:\My Shots\a & b.PNG");
        assert_eq!(image_route(true, shot, false), OpenRoute::Role(AppRole::Photos, vec![shot.as_os_str().to_os_string()]));
        assert_eq!(
            image_route(true, shot, true),
            OpenRoute::Role(AppRole::Photos, vec![shot.as_os_str().to_os_string(), OsString::from("--edit")])
        );
        // Videos are not images (they route through `video_route`); documents stay external.
        for other in [r"C:\rec.mp4", r"C:\notes.txt", r"C:\noext"] {
            assert_eq!(image_route(true, Path::new(other), false), OpenRoute::External, "{other}");
        }
        assert_eq!(path_route(true, &dir), folder_route(true, &dir));
        assert_eq!(path_route(true, shot), image_route(true, shot, false));
        for ext in PHOTOS_EXTENSIONS {
            assert!(ext.starts_with('.') && is_photo_path(Path::new(&format!("x{}", ext.to_uppercase()))), "{ext}");
        }
    }

    #[test]
    fn videos_route_to_aether_video_only_with_files_internal() {
        use aether_types::AppRole;
        use std::path::Path;
        let rec = Path::new(r"C:\Captures\OBS 2026-12-04 & clip.MKV");
        assert_eq!(video_route(rec, true), OpenRoute::Role(AppRole::Video, vec![rec.as_os_str().to_os_string()]));
        assert_eq!(video_route(rec, false), OpenRoute::External, "off by default: Windows' player");
        assert_eq!(path_route(true, rec), video_route(rec, true));
        assert_eq!(path_route(false, rec), OpenRoute::External);
        for other in [r"C:\a.png", r"C:\a.srt", r"C:\noext", r"C:\a.mp4.txt"] {
            assert_eq!(video_route(Path::new(other), true), OpenRoute::External, "{other}");
        }
        let shot = Path::new(r"C:\shot.png");
        assert_eq!(path_route(true, shot), image_route(true, shot, false), "images still go to Photos");
        assert_eq!(VIDEO_EXTENSIONS, [".mp4", ".m4v", ".mov", ".mkv", ".webm", ".avi", ".wmv", ".asf", ".ts", ".m2ts"]);
        for ext in VIDEO_EXTENSIONS {
            assert!(is_video_path(Path::new(&format!("x{}", ext.to_uppercase()))), "{ext}");
            assert!(!PHOTOS_EXTENSIONS.contains(&ext), "{ext} is not a photo type");
        }
        assert!(!aether_types::Config::default().apps.files_internal);
    }

    #[test]
    fn debloat_is_always_a_dry_run() {
        let a = debloat_args(r"C:\x y\Debloat.ps1");
        assert!(a.ends_with(" -WhatIf"));
        assert!(a.contains("\"C:\\x y\\Debloat.ps1\""));
        assert!(!a.contains("RemoveBloatAppx") && !a.contains("DisableOldBars"));
    }

    #[test]
    fn negative_mouse_coordinates_are_sign_extended() {
        let lp = LPARAM(((-3i16 as u16 as isize) << 16) | (-7i16 as u16 as isize));
        assert_eq!(lparam_point(lp), (-7, -3));
        assert_eq!(mouse_dip(LPARAM((30 << 16) | 60), 1.5), (40.0, 20.0));
    }

    #[test]
    fn game_focus_matches_census_names_case_insensitively() {
        let games = vec![r"C:\Games\Genshin Impact Game\GenshinImpact.exe".to_string(), "StarRail.exe".into()];
        assert!(is_game_exe("genshinimpact.exe", &games, None));
        assert!(is_game_exe("StarRail.exe", &games, None));
        assert!(is_game_exe("cs2.exe", &games, Some("CS2.exe")), "the detected game counts too");
        assert!(!is_game_exe("explorer.exe", &games, None));
        assert!(!is_game_exe("", &games, Some("")));
    }

    #[test]
    fn bar_menus_hide_rows_without_effect_and_round_trip_ids() {
        let labels = |v: Vec<MenuEntry>| -> Vec<String> {
            v.into_iter()
                .filter_map(|e| match e {
                    MenuEntry::Action { id, label, .. } => {
                        assert!(bar_menu_command(id).is_some(), "{label}");
                        Some(label)
                    }
                    MenuEntry::Separator => None,
                })
                .collect()
        };
        let off = ObsSnapshot::default();
        assert_eq!(labels(obs_menu_entries(&off, false)), ["Input overlay"]);
        let rec = ObsSnapshot { running: true, recording: true, replay_active: true, ..Default::default() };
        assert_eq!(labels(obs_menu_entries(&rec, true)), ["Stop recording", "Save replay", "Hide input overlay"]);
        let idle = ObsSnapshot { running: true, ..Default::default() };
        assert_eq!(labels(obs_menu_entries(&idle, false)), ["Start recording", "Input overlay"]);
        assert_eq!(labels(shots_menu_entries(true)), ["Copy latest", "Reveal latest", "Open Screenshots", "Search latest"]);
        assert_eq!(labels(shots_menu_entries(false)), ["Open Screenshots"]);
        for cmd in BAR_MENU {
            assert_eq!(bar_menu_command(bar_menu_id(cmd)), Some(cmd));
        }
        assert_eq!(bar_menu_command(ActionId(BAR_MENU_BASE - 1)), None);
        assert_eq!(bar_menu_command(ActionId(BAR_MENU_BASE + BAR_MENU.len() as u32)), None);
        assert_eq!(bar_menu_command(ActionId(100)), None, "tray ids stay with the tray");
    }

    #[test]
    fn hitches_show_for_five_seconds_and_never_replay_old_ones() {
        let mut bar = Hitch::default();
        let t0 = Instant::now();
        let p = |hitch_count, max_frame_ms| FramePacingStats { hitch_count, max_frame_ms, ..Default::default() };
        assert_eq!(bar.track(&p(4, 600.0), true, t0), None, "hitches before the first paint stay old");
        assert_eq!(bar.track(&p(5, 512.0), true, t0), Some(512.0));
        assert_eq!(bar.track(&p(5, 512.0), true, t0 + Duration::from_secs(4)), Some(512.0));
        assert_eq!(bar.track(&p(5, 512.0), true, t0 + Duration::from_secs(5)), None);
        assert_eq!(bar.track(&p(6, 520.0), false, t0), None, "no game, no hitch");
    }

    #[test]
    fn quick_menu_checks_the_current_preference_and_round_trips_ids() {
        let checked = |pref: QuickActionPref| -> Vec<String> {
            quick_menu_entries(&pref)
                .into_iter()
                .filter_map(|e| match e {
                    MenuEntry::Action { id, label, icon, .. } => {
                        assert!(bar_menu_command(id).is_some(), "{label}");
                        icon.map(|_| label)
                    }
                    MenuEntry::Separator => None,
                })
                .collect()
        };
        assert_eq!(checked(QuickActionPref::Auto), ["Auto (most used)"]);
        assert_eq!(checked(QuickActionPref::Lens), ["Screen Lens"]);
        assert_eq!(checked(QuickActionPref::None), ["None"]);
        let labels: Vec<String> = quick_menu_entries(&QuickActionPref::Auto)
            .into_iter()
            .filter_map(|e| match e {
                MenuEntry::Action { label, .. } => Some(label),
                MenuEntry::Separator => None,
            })
            .collect();
        assert_eq!(
            labels,
            ["Auto (most used)", "Screenshots", "Screen Lens", "Clipboard", "Files", "Media", "Notes", "None", "Customize bar\u{2026}"]
        );
    }

    #[test]
    fn the_controller_slot_is_never_destroyed() {
        use appbar::{SlotMatch, SlotPlan};
        // Slot 0's monitor left; a new one appeared: slot 0 moves there.
        let plan = SlotPlan { keep: vec![SlotMatch { slot: 1, monitor: 0, moved: false }], create: vec![1], remove: vec![0] };
        let (assign, create, remove) = home_controller(&plan);
        assert_eq!(assign, [(0, 1), (1, 0)]);
        assert!(create.is_empty() && remove.is_empty());
        // Slot 0's monitor left and nothing new: slot 0 takes over slot 1's monitor.
        let plan = SlotPlan { keep: vec![SlotMatch { slot: 1, monitor: 0, moved: false }], create: vec![], remove: vec![0] };
        let (assign, create, remove) = home_controller(&plan);
        assert_eq!(assign, [(0, 0)]);
        assert!(create.is_empty());
        assert_eq!(remove, [1]);
        // Kept controller: unchanged, slot 0 first.
        let plan = SlotPlan {
            keep: vec![SlotMatch { slot: 1, monitor: 0, moved: false }, SlotMatch { slot: 0, monitor: 1, moved: true }],
            create: vec![2],
            remove: vec![],
        };
        let (assign, create, _) = home_controller(&plan);
        assert_eq!(assign, [(0, 1), (1, 0)]);
        assert_eq!(create, [2]);
        // Nothing wanted: no assignment for slot 0 (the caller keeps the layout).
        let (assign, ..) = home_controller(&SlotPlan { remove: vec![0], ..Default::default() });
        assert!(assign.is_empty());
    }

    #[cfg(debug_assertions)]
    #[test]
    fn timer_fires_are_counted_per_id() {
        let before = timer_fires(TIMER_REC_PULSE);
        record_timer_fire(TIMER_REC_PULSE);
        record_timer_fire(TIMER_REC_PULSE);
        assert_eq!(timer_fires(TIMER_REC_PULSE), before + 2);
    }

    #[test]
    fn toasts_expire() {
        let mut t = Toast::new(Err("x".into()));
        assert!(t.live() && !t.ok);
        t.until = Instant::now() - Duration::from_millis(1);
        assert!(!t.live());
    }
}
