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
    ScreenshotItem, ThemeName, ThemePalette, VpnKind,
};
use aether_ui::overlay::capture_card::{Anchor, CaptureCard, CaptureCardHost, CaptureKind, CardAction};
use aether_ui::overlay::menu::{MenuEntry, MenuOutcome, MenuState};
use aether_ui::overlay::tooltip::TipSide;
use parking_lot::MutexGuard;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetMonitorInfoW, InvalidateRect, MonitorFromRect, MonitorFromWindow, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, ShellExecuteW, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use aether_ui::motion::Anim;
use crate::appbar::{self, Monitor};
use crate::bar_ui::{self, BarData, HitAction};
use crate::d2d::{Gfx, Surface};
use crate::hotkeys::{self, Binding};
use crate::hub_window::{self, Hub};
use crate::launcher_window::{self, Launcher};
use crate::overlay_window::{self, Overlay};
use crate::scene::{Font, Rect};
use crate::tray::{self, Tray, TrayCommand};
use crate::worker::{self, Shared, VolTarget};

pub const TIMER_CLOCK: usize = 1;
pub const TIMER_LAYOUT: usize = 2;
pub const TIMER_REPOSITION: usize = 3;
pub const TIMER_HOT_CORNERS: usize = 4;
pub const TIMER_TOAST: usize = 5;
pub const TIMER_TASKBAR_CONFIRM: usize = 6;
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

#[derive(Default)]
pub struct Bar {
    pub surface: Surface,
    pub hits: Vec<(Rect, HitAction)>,
    pub hover: Option<HitAction>,
    pub tracking: bool,
    /// Animated hover/active intensity per pill.
    glow: Vec<(HitAction, Anim)>,
    pub island: crate::island::IslandAnim,
    pub toast: Option<Toast>,
    /// Subscribed to paced frames ([`crate::frame::Client::Bar`]) while something moves.
    animating: bool,
    pub wheel: i32,
    pub rect: RECT,
    pub monitor: Monitor,
    pub registered: bool,
    pub fullscreen: bool,
    /// A fullscreen game has the focus on this bar's monitor: no paints, no clock.
    pub suspended: bool,
    /// A paint was skipped and is owed.
    pub dirty: bool,
    last_paint: Option<Instant>,
    rec_pulse: bar_ui::RecPulse,
    rec_pulse_armed: bool,
    /// Hover text per pill from the last paint.
    pub tips: Vec<(HitAction, String)>,
    /// Latest screenshot shown by the Shots pill.
    pub shots_latest: Option<ScreenshotItem>,
    pub shots_unseen: u32,
    shots_pulse: Option<Instant>,
    /// Last seen `hitch_count` (`None` until the first paint, so old hitches never show).
    hitch_count: Option<u32>,
    hitch: Option<(Instant, f32)>,
}

impl Bar {
    /// Longest recent hitch while it is still worth showing.
    fn track_hitch(&mut self, p: &FramePacingStats, game_active: bool, now: Instant) -> Option<f32> {
        let prev = self.hitch_count.replace(p.hitch_count);
        if !game_active {
            self.hitch = None;
            return None;
        }
        if prev.is_some_and(|c| p.hitch_count > c) && p.max_frame_ms >= bar_ui::HITCH_MS {
            self.hitch = Some((now, p.max_frame_ms));
            HITCH_UNTIL.set(Some(now + HITCH_SHOW));
        }
        self.hitch.filter(|(t, _)| now.saturating_duration_since(*t) < HITCH_SHOW).map(|(_, ms)| ms)
    }

    fn shots_scale(&self) -> f32 {
        self.shots_pulse.map_or(1.0, |t| bar_ui::shots_pulse_scale(t.elapsed().as_secs_f32()))
    }

    fn shots_pulsing(&self) -> bool {
        self.shots_pulse.is_some_and(|t| t.elapsed().as_secs_f32() < bar_ui::SHOTS_PULSE_SECS)
    }

    /// Pill rect in screen pixels.
    fn pill_screen_rect(&self, action: HitAction) -> Option<RECT> {
        let (r, _) = self.hits.iter().find(|(_, a)| *a == action)?;
        let s = self.monitor.scale();
        let b = self.rect;
        Some(RECT {
            left: b.left + (r.x * s).round() as i32,
            top: b.top + (r.y * s).round() as i32,
            right: b.left + (r.right() * s).round() as i32,
            bottom: b.top + (r.bottom() * s).round() as i32,
        })
    }
}

pub struct App {
    pub gfx: Gfx,
    pub tray: Tray,
    pub tray_menu: aether_ui::overlay::menu::ContextMenuHost,
    pub hub_menu: aether_ui::overlay::menu::ContextMenuHost,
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
    pub hub: Hub,
    pub launcher: Launcher,
    pub overlay: Overlay,
    pub notes: sys::NotesStore,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Windows {
    pub bar: HWND,
    pub hub: HWND,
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
            hub: HWND(std::ptr::null_mut()),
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

/// Drops all UI state (COM objects must go before `CoUninitialize`).
pub fn uninstall() {
    let app = APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.take()));
    drop(app);
}

pub fn windows() -> Windows {
    WINDOWS.get()
}

pub fn init_shared(store: aether_config::ConfigStore, running_elevated: bool) -> Arc<Shared> {
    SHARED.get_or_init(|| Shared::from_store(store, running_elevated)).clone()
}

/// Panics only if called before [`init_shared`], which `main` does first.
pub fn shared() -> &'static Arc<Shared> {
    SHARED.get().expect("init_shared runs before any window exists")
}

pub fn config() -> Arc<Config> {
    shared().config.lock().clone()
}

/// v5.1 seam: design tokens of the current config.
#[allow(dead_code)] // TODO(seam): W2A caches by `Arc::ptr_eq` of the config + DPI/theme and migrates callers.
pub fn tokens() -> Arc<aether_types::DesignTokens> {
    Arc::new(aether_types::DesignTokens::from_config(&config()))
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
    shared().config.lock().animations_enabled
}

pub fn palette(theme: ThemeName) -> ThemePalette {
    theme.palette()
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

/// Pill glow exponential rate (1/s).
const RATE_GLOW: f32 = 16.0;

/// Subscribes the bar to paced frames (`WM_AETHER_FRAME` via [`crate::frame`]); [`App::bar_frame`]
/// releases them once everything settles (0 Hz at rest).
fn start_bar_frames() {
    crate::frame::request(crate::frame::Client::Bar, aether_ui::pacer::RateCap::Monitor);
}

fn stop_bar_frames() {
    crate::frame::release(crate::frame::Client::Bar);
}

pub fn stop_timer(hwnd: HWND, id: usize) {
    // SAFETY: own window; unknown timers are ignored.
    unsafe {
        let _ = KillTimer(Some(hwnd), id);
    }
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

/// Returns the root top-level HWND currently under the cursor (0 when none), used after OLE drops.
pub fn drop_target_root_at_cursor() -> isize {
    // SAFETY: stateless cursor & window lookup.
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() {
            return 0;
        }
        let h = WindowFromPoint(pt);
        if h.is_invalid() {
            return 0;
        }
        let root = GetAncestor(h, GA_ROOT);
        if root.is_invalid() { h.0 as isize } else { root.0 as isize }
    }
}

/// Moves a window without resizing, activating or restacking it. Call with nothing borrowed.
pub fn move_window(hwnd: HWND, x: i32, y: i32) {
    // SAFETY: own window.
    unsafe {
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Creates a hidden borderless popup window.
pub fn create_window(class: PCWSTR, title: PCWSTR, ex: WINDOW_EX_STYLE, proc: WNDPROC) -> windows::core::Result<HWND> {
    // SAFETY: class data outlives the call (static strings).
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DROPSHADOW | CS_DBLCLKS,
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
pub fn mouse_dip(lp: LPARAM, scale: f32) -> (f32, f32) {
    let (x, y) = lparam_point(lp);
    (x as f32 / scale, y as f32 / scale)
}

pub fn lparam_point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32)
}

// ---- Bar -----------------------------------------------------------------------------------

/// Docks the bar on the configured monitor and reserves its edge.
pub fn reposition_bar() {
    let bar = windows().bar;
    let cfg = config();
    let monitors = appbar::enumerate();
    let Some(mon) = appbar::select(&monitors, &cfg.monitor).map(|i| monitors[i].clone()) else { return };
    let registered = with_app(|a| a.bar.registered).unwrap_or(false) || appbar::register(bar, worker::WM_APP_APPBAR);
    let px = appbar::scale_px(cfg.bar_height as f32, mon.dpi);
    let rect = if registered {
        appbar::reserve(bar, &mon, cfg.edge, px)
    } else {
        appbar::edge_rect(mon.rect, cfg.edge, px)
    };
    with_app(|a| {
        a.bar.registered = registered;
        a.bar.rect = rect;
        a.bar.monitor = mon;
    });
    let fullscreen = with_app(|a| a.bar.fullscreen).unwrap_or(false);
    set_alpha(bar, (cfg.opacity.clamp(0.4, 1.0) * 255.0) as u8);
    // SAFETY: own window.
    unsafe {
        let _ = SetWindowPos(
            bar,
            Some(if fullscreen { HWND_BOTTOM } else { HWND_TOPMOST }),
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
    invalidate(bar);
}

/// Schedules a debounced [`reposition_bar`].
pub fn schedule_reposition() {
    // SAFETY: own window; re-arming replaces the pending timer.
    unsafe {
        SetTimer(Some(windows().bar), TIMER_REPOSITION, 400, None);
    }
}

pub fn arm_clock() {
    use chrono::Timelike;
    if with_app(|a| a.bar.suspended).unwrap_or(false) {
        // A fullscreen game owns this monitor: the clock stays still until it leaves.
        stop_timer(windows().bar, TIMER_CLOCK);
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
    // SAFETY: own window.
    unsafe {
        SetTimer(Some(windows().bar), TIMER_CLOCK, bar_ui::next_clock_tick_ms(ms, seconds), None);
    }
}

impl App {
    pub fn paint_bar(&mut self) {
        let now = Instant::now();
        if self.bar.suspended {
            self.bar.dirty = true;
            return;
        }
        // While a game has the focus, coalesce bar paints to 1 Hz unless the pointer is on it.
        let gaming = shared().game_focus() != worker::GAME_FOCUS_NONE;
        if gaming && !self.bar.tracking && !self.bar.animating {
            let wait = self.bar.last_paint.map_or(Duration::ZERO, |t| COALESCE.saturating_sub(now - t));
            if !wait.is_zero() {
                self.bar.dirty = true;
                arm_once(TIMER_COALESCE, wait);
                return;
            }
        }
        self.bar.last_paint = Some(now);
        self.bar.dirty = false;
        let s = shared();
        let cfg = config();
        let now_epoch = chrono::Utc::now().timestamp();
        let (snapshot, game) = (s.snapshot.lock().clone(), s.game.lock().clone());
        let pacing = s.game_state.lock().pacing.clone();
        let (ai, schedule, obs) = (s.ai.lock().clone(), s.schedule.lock().clone(), s.obs.lock().clone());
        let (vpn, devices, localsend) = (s.vpn.lock().clone(), s.devices.lock().clone(), s.localsend.lock().clone());
        let pomo = s.pomodoro_snapshot();
        let overlay_on = cfg.obs.overlay_enabled || obs.input_overlay_visible;
        let toast_ref = self.bar.toast.as_ref().and_then(|t| t.live().then_some((t.text.as_str(), t.ok)));

        let gfx = &self.gfx;
        let measure = |t: &str, f: Font| gfx.measure(t, f).ceil();
        let pal = palette(cfg.theme);
        let lux = cfg.theme.accent2();
        let hover_island = self.bar.hover.is_some_and(HitAction::is_island);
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
        let island_moving = self.bar.island.step(&inp, &pal, lux, &measure, 0.0, hover_island, cfg.animations_enabled);
        let hitch_ms = self.bar.track_hitch(&pacing, game.active_game.is_some(), now);
        if self.bar.shots_latest.is_none() {
            self.bar.shots_latest = s.shots.lock().first().cloned();
        }
        if !self.bar.shots_pulsing() {
            self.bar.shots_pulse = None;
        }

        let levels = &self.bar.glow;
        let glow = |a: HitAction| levels.iter().find(|(x, _)| *x == a).map_or(0.0, |(_, g)| g.value());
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
            island: &self.bar.island.state,
            hitch_ms,
            rec_alpha: self.bar.rec_pulse.alpha(),
            shots: bar_ui::ShotsPill {
                latest: self.bar.shots_latest.as_ref().map(|i| i.path.as_str()),
                unseen: self.bar.shots_unseen,
                scale: self.bar.shots_scale(),
            },
            win_key_active: self.win_key.is_active(),
            overlay_on,
            now: now_epoch,
            hover: self.bar.hover,
            glow: &glow,
            measure: &measure,
        };
        let scale = self.bar.monitor.scale();
        let r = self.bar.rect;
        let (w, h) = ((r.right - r.left) as f32 / scale, (r.bottom - r.top) as f32 / scale);
        let canvas = bar_ui::build(&data, w, h, None);
        let tips = bar_ui::tooltips(&data);
        let dpi = self.bar.monitor.dpi.max(96);
        let bg = pal.bar_bg;
        let shots = self.bar.shots_latest.as_ref().map_or(&[][..], std::slice::from_ref);
        self.bar.surface.paint(gfx, windows().bar, dpi, bg, &canvas.cmds, shots);
        self.bar.hits = canvas.hits;
        self.bar.tips = tips;
        self.sync_rec_pulse(obs.recording && cfg.animations_enabled);
        self.update_glow_with_island(cfg.animations_enabled, island_moving);
    }

    /// Arms the one-shot breathing step only while the recording square is on screen.
    fn sync_rec_pulse(&mut self, want: bool) {
        let bar = &mut self.bar;
        if want && !bar.suspended {
            if !bar.rec_pulse_armed {
                bar.rec_pulse_armed = true;
                arm_once(TIMER_REC_PULSE, Duration::from_millis(bar_ui::RecPulse::STEP_MS.into()));
            }
        } else {
            if std::mem::take(&mut bar.rec_pulse_armed) {
                stop_timer(windows().bar, TIMER_REC_PULSE);
            }
            bar.rec_pulse.reset();
        }
    }

    pub fn update_glow(&mut self, animate: bool) {
        self.update_glow_with_island(animate, false);
    }

    /// Retargets pill glows after a hover, hub or layout change.
    pub fn update_glow_with_island(&mut self, animate: bool, island_moving: bool) {
        let (hub, launcher) = (self.hub.visible.then_some(self.hub.tab), self.launcher.visible);
        let bar = &mut self.bar;
        bar.glow.retain(|(a, _)| bar.hits.iter().any(|(_, h)| h == a));
        let mut dirty = false;
        for (_, action) in &bar.hits {
            let active = match action {
                HitAction::Hub(t) => hub == Some(*t),
                HitAction::Launcher => launcher,
                _ => false,
            };
            let target = if active || bar.hover == Some(*action) { 1.0 } else { 0.0 };
            let i = match bar.glow.iter().position(|(a, _)| a == action) {
                Some(i) => i,
                None => {
                    bar.glow.push((*action, Anim::default()));
                    bar.glow.len() - 1
                }
            };
            let g = &mut bar.glow[i].1;
            if g.target() != target {
                dirty = true;
                if animate {
                    g.set(target);
                } else {
                    g.snap(target);
                }
            }
        }
        let any_moving = island_moving
            || bar.shots_pulsing()
            || bar.glow.iter().any(|(_, g)| !g.settled())
            || !bar.island.width.settled()
            || !bar.island.expand.settled();
        if any_moving && !bar.suspended {
            if !bar.animating {
                bar.animating = true;
                start_bar_frames();
            }
        } else if dirty {
            invalidate(windows().bar);
        }
    }

    pub fn set_bar_hover(&mut self, hover: Option<HitAction>) {
        if self.bar.hover != hover {
            self.bar.hover = hover;
            self.update_glow(animations());
            invalidate(windows().bar);
            if let Some(delay) = self.bar_tip_hover() {
                arm_once(TIMER_BAR_TIP, delay.max(Duration::from_millis(1)));
            }
        }
    }

    /// Starts or hides the bar tooltip for the hovered pill; returns the delay before it shows.
    fn bar_tip_hover(&mut self) -> Option<Duration> {
        let now = Instant::now();
        let text = self.bar.hover.and_then(|h| self.bar.tips.iter().find(|(a, _)| *a == h)).map(|(_, t)| t.clone());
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

    /// One paced frame: steps pill glow & Dynamic Island springs; releases frames once settled.
    pub fn bar_frame(&mut self, dt: f32) {
        let dt = if dt.is_finite() { dt.clamp(0.001, aether_ui::motion::MAX_DT) } else { aether_ui::motion::MAX_DT };
        let s = shared();
        let cfg = config();
        let now_epoch = chrono::Utc::now().timestamp();
        let (snapshot, game) = (s.snapshot.lock().clone(), s.game.lock().clone());
        let (schedule, obs) = (s.schedule.lock().clone(), s.obs.lock().clone());
        let pomo = s.pomodoro_snapshot();
        let overlay_on = cfg.obs.overlay_enabled || obs.input_overlay_visible;
        let toast_ref = self.bar.toast.as_ref().and_then(|t| t.live().then_some((t.text.as_str(), t.ok)));
        let hover_island = self.bar.hover.is_some_and(HitAction::is_island);
        let gfx = &self.gfx;
        let measure = |t: &str, f: Font| gfx.measure(t, f).ceil();
        let pal = palette(cfg.theme);
        let lux = cfg.theme.accent2();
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
        let island_moving = self.bar.island.step(&inp, &pal, lux, &measure, dt, hover_island, cfg.animations_enabled);
        let glow_moving = self.bar.glow.iter_mut().fold(false, |m, (_, g)| g.step(dt, RATE_GLOW) | m);
        let pulse_moving = self.bar.shots_pulsing();
        if !pulse_moving {
            self.bar.shots_pulse = None;
        }
        // Every bar animation settled (or the bar is suspended): 0 Hz.
        if self.bar.suspended || (!island_moving && !glow_moving && !pulse_moving) {
            stop_bar_frames();
            self.bar.animating = false;
        }
        invalidate(windows().bar);
    }
}

pub fn bar_action(action: HitAction) {
    match action {
        HitAction::Hub(HubTab::Captures) => open_captures(),
        // Status cluster and clock route to the Control Center / Today popovers (see `hub_window::entry`).
        HitAction::Hub(tab) => hub_window::toggle(tab),
        // The Aether mark opens the App Menu.
        HitAction::Launcher => launcher_window::toggle_mode(aether_types::LauncherMode::Apps),
        HitAction::Lens => launch_lens("--lens"),
        HitAction::TrayPeek => crate::taskbar_ctl::peek_tray(!crate::taskbar_ctl::is_peeking()),
        HitAction::IslandPrimary => {
            if crate::island::toggle_popover() {
                return;
            }
            // Activities without actions open their hub tab.
            let tab = with_app(|a| match a.bar.island.state.activity.kind {
                crate::island::IslandKind::Recording { .. }
                | crate::island::IslandKind::Alert { .. } => HubTab::Obs,
                crate::island::IslandKind::GameArmed { .. } => HubTab::Gaming,
                crate::island::IslandKind::ImminentShift { .. } => HubTab::Schedule,
                crate::island::IslandKind::Pomodoro { .. } => HubTab::Productivity,
                _ => HubTab::Metrics,
            })
            .unwrap_or(HubTab::Metrics);
            hub_window::toggle(tab);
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
        HitAction::MuteMaster => toggle_mute(),
        HitAction::Settings => crate::settings_window::open(),
        HitAction::Notifications => {
            if config().desktop.win_n_button {
                if let Err(e) = crate::taskbar_ctl::trigger_notification_center() {
                    set_bar_toast(e, false);
                }
            } else {
                crate::settings_window::open_section("launcher");
            }
        }
        HitAction::Dock => {
            crate::app::shared().post(crate::worker::WM_APP_DOCK);
        }
    }
}

/// Right click: mute on the volume pill, theme on clock/Focus pill, OBS and Shots menus, else
/// the tray menu.
pub fn bar_secondary(action: Option<HitAction>) {
    match action {
        Some(HitAction::MuteMaster | HitAction::Hub(HubTab::Audio)) => toggle_mute(),
        Some(HitAction::Hub(HubTab::Obs | HubTab::Gaming)) => {
            let obs = shared().obs.lock().clone();
            let overlay_on = config().obs.overlay_enabled || obs.input_overlay_visible;
            show_bar_menu(obs_menu_entries(&obs, overlay_on));
        }
        Some(HitAction::Hub(HubTab::Captures)) => show_bar_menu(shots_menu_entries(latest_shot().is_some())),
        // Clock: Windows Notification Center.
        Some(bar_ui::CLOCK_ACTION) => open_target("ms-actioncenter:".into()),
        Some(HitAction::Lens) => launch_lens("--pick"),
        Some(HitAction::Hub(HubTab::Files)) => hub_window::toggle(HubTab::Captures),
        _ => tray::show_menu(windows().bar),
    }
}

/// Middle click: mute on volume pill, toggle Win key on Start jewel, save the replay on OBS,
/// reveal the latest capture on Shots.
pub fn bar_middle(action: Option<HitAction>) {
    match action {
        Some(HitAction::MuteMaster | HitAction::Hub(HubTab::Audio)) => toggle_mute(),
        Some(HitAction::Hub(HubTab::Obs)) => obs_save_replay(true),
        Some(HitAction::Hub(HubTab::Captures)) => run_bar_menu(BarMenuCmd::RevealLatest),
        Some(HitAction::Launcher) => toggle_win_key(),
        _ => {}
    }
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
    invalidate(w.bar);
    invalidate(w.hub);
    invalidate(w.launcher);
    invalidate(w.overlay);
    crate::dock::refresh_config();
    crate::settings_window::refresh_config();
}

fn audio_changed() {
    let w = windows();
    invalidate(w.bar);
    invalidate(w.hub);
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

pub fn cycle_layout() {
    const HKL_NEXT: isize = 1;
    let w = windows();
    // While the hub has focus, also switch the window the user will return to.
    let previous = with_app(|a| a.hub.previous).unwrap_or_default();
    // SAFETY: posting a standard message; stale handles are rejected by IsWindow.
    unsafe {
        if GetForegroundWindow() == w.hub && IsWindow(Some(previous)).as_bool() {
            let _ = PostMessageW(Some(previous), WM_INPUTLANGCHANGEREQUEST, WPARAM(0), LPARAM(HKL_NEXT));
        }
    }
    sys::cycle_keyboard_layout();
    // SAFETY: own window. The switch is asynchronous, so read it back shortly after.
    unsafe {
        SetTimer(Some(w.bar), TIMER_LAYOUT, 150, None);
    }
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

/// Shows background-job results: as a hub toast when open, else errors and loud outcomes as
/// notifications.
pub fn drain_results() {
    let results = std::mem::take(&mut *shared().results.lock());
    for r in results {
        hub_window::toast(r.result, r.loud);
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
    hub_window::hide();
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
    invalidate(windows().bar);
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
        let fullscreen_block = a.bar.fullscreen || game_active;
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

pub fn sync_taskbar_with_confirm(arm_confirm: bool) {
    let target = config().desktop.taskbar_mode;
    let bar = windows().bar;
    let result = with_app(|a| {
        let prev = a.taskbar.current_mode();
        if prev == target {
            return Ok(None);
        }
        a.taskbar.apply_mode(target)?;
        if target == aether_types::TaskbarMode::Untouched || !arm_confirm {
            a.taskbar.confirm_guard.confirm();
            Ok(Some(false))
        } else {
            a.taskbar.confirm_guard.arm(prev, Instant::now());
            Ok(Some(true))
        }
    });
    match result {
        Some(Ok(Some(true))) => {
            // SAFETY: own bar window; one-shot 10s confirmation deadline.
            unsafe {
                SetTimer(Some(bar), TIMER_TASKBAR_CONFIRM, 10_000, None);
            }
            set_bar_toast("Taskbar updated — Keep changes in Settings within 10s".into(), true);
        }
        Some(Ok(Some(false))) => {
            stop_timer(bar, TIMER_TASKBAR_CONFIRM);
        }
        Some(Err(e)) => {
            stop_timer(bar, TIMER_TASKBAR_CONFIRM);
            set_bar_toast(e, false);
        }
        _ => {}
    }
}

pub fn confirm_taskbar_change() {
    with_app(|a| {
        a.taskbar.confirm_guard.confirm();
    });
    stop_timer(windows().bar, TIMER_TASKBAR_CONFIRM);
}

pub fn expire_taskbar_confirm() {
    let revert_to = with_app(|a| a.taskbar.confirm_guard.revert_if_expired(Instant::now())).flatten();
    if let Some(prev) = revert_to {
        edit_config(|c| c.desktop.taskbar_mode = prev);
        sync_taskbar_with_confirm(false);
        crate::settings_window::refresh_config();
        set_bar_toast("Taskbar reverted cleanly after 10s timeout".into(), true);
    }
}

pub fn dispatch_corner_action(action: aether_types::CornerAction) {
    use aether_types::CornerAction;
    match action {
        CornerAction::None => {}
        CornerAction::Launcher => launcher_window::toggle(),
        CornerAction::Dock => crate::dock::toggle(),
        CornerAction::Captures => hub_window::toggle(HubTab::Captures),
        CornerAction::Obs => hub_window::toggle(HubTab::Obs),
        CornerAction::Gaming => hub_window::toggle(HubTab::Gaming),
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
        // SAFETY: own bar window; one-shot timer for active toasts only.
        unsafe {
            SetTimer(Some(bar), TIMER_TOAST, ms, None);
        }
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
    with_app(|a| {
        a.bar.toast = Some(Toast::new(if ok { Ok(text) } else { Err(text) }));
    });
    invalidate(windows().bar);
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
        TrayCommand::Hub(tab) => hub_window::show(tab),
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

/// Popup anchor: left edge of the tab's pill in screen pixels.
pub fn pill_anchor(app: &App, tab: HubTab) -> i32 {
    let owner = |a: &HitAction| match a {
        HitAction::Hub(t) => *t == tab,
        _ => false,
    };
    let x = app.bar.hits.iter().find(|(_, a)| owner(a)).map_or(8.0, |(r, _)| r.x);
    app.bar.rect.left + (x * app.bar.monitor.scale()).round() as i32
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
    // SAFETY: own bar window; one-shot timers are killed by their handler.
    unsafe {
        SetTimer(Some(windows().bar), id, ms, None);
    }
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
        a.bar.rec_pulse_armed = false;
        a.bar.rec_pulse.advance();
    });
    // The paint re-arms the next step while recording is still on screen.
    invalidate(windows().bar);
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
    }
    update_suspension();
    if focus == worker::GAME_FOCUS_NONE {
        maybe_flush_quiet();
    }
}

fn bar_monitor() -> HMONITOR {
    // SAFETY: stateless monitor lookup of our own window.
    unsafe { MonitorFromWindow(windows().bar, MONITOR_DEFAULTTONEAREST) }
}

/// Suspends the bar while a fullscreen game has the focus on its monitor.
fn update_suspension() {
    let full = shared().game_focus() == worker::GAME_FOCUS_FULLSCREEN;
    let on = full && GAME_MONITOR.get() == bar_monitor().0 as isize;
    set_bar_suspended(on);
}

pub fn set_bar_suspended(on: bool) {
    let Some(was) = with_app(|a| std::mem::replace(&mut a.bar.suspended, on)) else { return };
    if was == on {
        return;
    }
    let bar = windows().bar;
    if on {
        for id in [TIMER_CLOCK, TIMER_REC_PULSE, TIMER_COALESCE, TIMER_BAR_TIP] {
            stop_timer(bar, id);
        }
        stop_bar_frames();
        with_app(|a| {
            a.bar.rec_pulse_armed = false;
            a.bar.rec_pulse.reset();
            a.bar.animating = false;
            a.hub_tooltip.hide();
        });
    } else {
        // Repaint once on exit and restart the clock.
        invalidate(bar);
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
    let bar_full = with_app(|a| a.bar.fullscreen).unwrap_or(false) && bar_monitor() == mon;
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
    let pill = with_app(|a| (!a.bar.suspended).then(|| a.bar.pill_screen_rect(HitAction::Hub(HubTab::Captures))).flatten());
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
        with_app(|a| {
            if item.is_some() {
                a.bar.shots_latest = item;
            }
            a.bar.shots_unseen = a.bar.shots_unseen.saturating_add(1);
            if animate && !a.bar.suspended {
                a.bar.shots_pulse = Some(Instant::now());
                if !std::mem::replace(&mut a.bar.animating, true) {
                    start_bar_frames();
                }
            }
        });
        invalidate(windows().bar);
    }
    // (c) Hub Captures refresh.
    hub_window::on_capture();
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
    with_app(|a| a.bar.shots_latest.as_ref().map(|s| s.path.clone()))
        .flatten()
        .or_else(|| shared().shots.lock().first().map(|s| s.path.clone()))
}

/// Opens Captures and marks every capture as seen.
fn open_captures() {
    with_app(|a| a.bar.shots_unseen = 0);
    invalidate(windows().bar);
    hub_window::toggle(HubTab::Captures);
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
}

const BAR_MENU: [BarMenuCmd; 7] = [
    BarMenuCmd::ToggleRecord,
    BarMenuCmd::SaveReplay,
    BarMenuCmd::Overlay,
    BarMenuCmd::CopyLatest,
    BarMenuCmd::RevealLatest,
    BarMenuCmd::OpenShots,
    BarMenuCmd::SearchLatest,
];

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

/// Crisp ULW menu at the cursor, pumped through `WM_APP_TRAY_MENU`.
fn show_bar_menu(entries: Vec<MenuEntry>) {
    use aether_ui::overlay::toast::{enum_monitors, monitor_index_at};
    let bar = windows().bar;
    let tokens = DesignTokens::from_config(&config());
    let mut pt = POINT::default();
    // SAFETY: local out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let monitors = enum_monitors();
    let mon = monitor_index_at(&monitors, (pt.x, pt.y)).and_then(|i| monitors.get(i));
    let (work, dpi) = mon.map_or_else(|| (aether_ui::scene::Rect::new(0.0, 0.0, 1920.0, 1040.0), 96), |m| (m.rect(), m.dpi));
    let state = MenuState::new(entries, (pt.x as f32, pt.y as f32), work, dpi);
    with_app(|a| {
        a.hub_tooltip.hide();
        a.tray_menu.set_notify(bar, worker::WM_APP_TRAY_MENU);
        let _ = a.tray_menu.show(a.gfx.ui(), &tokens, state);
    });
}

pub fn run_bar_menu(cmd: BarMenuCmd) {
    match cmd {
        BarMenuCmd::ToggleRecord => obs_toggle_record(true),
        BarMenuCmd::SaveReplay => obs_save_replay(true),
        BarMenuCmd::Overlay => overlay_window::toggle(),
        BarMenuCmd::OpenShots => open_captures(),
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
    let tokens = DesignTokens::from_config(&config());
    let side = if bar_edge() == BarEdge::Bottom { TipSide::Above } else { TipSide::Below };
    with_app(|a| {
        if a.bar.suspended || a.hub_tooltip.state.hover_target != Some(BAR_TIP_ID) {
            return;
        }
        let Some(r) = a.bar.hover.and_then(|h| a.bar.pill_screen_rect(h)) else { return };
        let target = aether_ui::scene::Rect::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
        let m = a.bar.monitor.rect;
        let work = aether_ui::scene::Rect::new(m.left as f32, m.top as f32, (m.right - m.left) as f32, (m.bottom - m.top) as f32);
        a.hub_tooltip.side = side;
        let dpi = a.bar.monitor.dpi.max(96);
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
        let mut bar = Bar::default();
        let t0 = Instant::now();
        let p = |hitch_count, max_frame_ms| FramePacingStats { hitch_count, max_frame_ms, ..Default::default() };
        assert_eq!(bar.track_hitch(&p(4, 600.0), true, t0), None, "hitches before the first paint stay old");
        assert_eq!(bar.track_hitch(&p(5, 512.0), true, t0), Some(512.0));
        assert_eq!(bar.track_hitch(&p(5, 512.0), true, t0 + Duration::from_secs(4)), Some(512.0));
        assert_eq!(bar.track_hitch(&p(5, 512.0), true, t0 + Duration::from_secs(5)), None);
        assert_eq!(bar.track_hitch(&p(6, 520.0), false, t0), None, "no game, no hitch");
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
