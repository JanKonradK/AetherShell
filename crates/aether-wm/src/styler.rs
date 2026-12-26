//! The wm thread: WinEvent hooks, the DWM styler, the `Touched` restore map, tiling and window
//! actions.
//!
//! Threading: one dedicated thread owns all state ([`State`], thread-local). The UI thread only
//! pushes [`Req`]s into a queue and posts [`WM_WAKE`]. WinEvent callbacks (out of context, so
//! delivered by this thread's message loop) are queued and drained outside any state borrow, so a
//! callback that re-enters during a cross-process call never aliases the state.
//!
//! Game pause: while the shared game atomic is non-zero every hook is removed and a 2 s thread
//! timer polls for the game to end (only while a game runs); then hooks return and windows are
//! re-scanned. With no game and nothing happening, the thread sleeps in `GetMessageW` (0 Hz).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use aether_types::{TileCmd, WmConfig, WmCorners};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use windows::core::BOOL;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWCP_DONOTROUND, DWMWCP_ROUND,
    DWMWCP_ROUNDSMALL, DWMWINDOWATTRIBUTE,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EnumWindows, GetForegroundWindow, GetLayeredWindowAttributes, GetMessageW, GetWindowLongPtrW, KillTimer, PeekMessageW,
    PostThreadMessageW, SetLayeredWindowAttributes, SetTimer, SetWindowLongPtrW, SetWindowPos, TranslateMessage,
    CHILDID_SELF, EVENT_OBJECT_DESTROY, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, GWL_STYLE,
    HWND_NOTOPMOST, HWND_TOPMOST, LAYERED_WINDOW_ATTRIBUTES_FLAGS, LWA_ALPHA, MSG, OBJID_WINDOW, PM_NOREMOVE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_APP, WM_TIMER,
};

use crate::facts::{self, ProcCache};
use crate::journal::{self, Entry};
use crate::{eligible, eligible_for, tiling, WinAction, WmColors, COLOR_DEFAULT};

/// Posted to the wm thread when requests are queued.
const WM_WAKE: u32 = WM_APP + 0x57;
/// Game-end poll interval while paused.
const GAME_POLL_MS: u32 = 2000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_THICKFRAME: u32 = 0x0004_0000;
const WS_EX_LAYERED: u32 = 0x0008_0000;
const WS_EX_TOPMOST: u32 = 0x0000_0008;

/// A request from the UI thread.
#[derive(Debug, Clone)]
pub(crate) enum Req {
    Update(WmConfig, WmColors),
    Tile(TileCmd),
    Action(isize, WinAction),
    Stop,
}

#[derive(Debug, Default)]
struct Shared {
    queue: Mutex<VecDeque<Req>>,
}

/// Owner side of the wm thread.
#[derive(Debug)]
pub(crate) struct Handle {
    thread_id: u32,
    shared: Arc<Shared>,
    join: Option<JoinHandle<()>>,
}

impl Handle {
    pub(crate) fn spawn(cfg: WmConfig, colors: WmColors, game: Arc<AtomicU8>) -> Option<Self> {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = std::sync::mpsc::sync_channel::<u32>(1);
        let worker_shared = shared.clone();
        let join = std::thread::Builder::new()
            .name("aether-wm".into())
            .spawn(move || run(cfg, colors, game, worker_shared, tx))
            .ok()?;
        let thread_id = rx.recv().ok()?;
        Some(Self { thread_id, shared, join: Some(join) })
    }

    pub(crate) fn send(&self, r: Req) {
        self.shared.queue.lock().push_back(r);
        // SAFETY: posting to our own wm thread's queue (created before its id was published).
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_WAKE, WPARAM(0), LPARAM(0));
        }
    }

    pub(crate) fn stop(mut self) {
        self.send(Req::Stop);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// One changed value: what was there and what we put there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mark {
    pub was: u32,
    pub ours: u32,
}

impl Mark {
    /// The value to put back, or `None` when the window has another value than ours by now: someone
    /// else changed it since, and that stays. DWM does not tell every attribute; `now` is `None` then.
    fn back(self, now: Option<u32>) -> Option<u32> {
        now.is_none_or(|n| n == self.ours).then_some(self.was)
    }
}

/// What the styler changed on one window.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Touched {
    pub border: Option<Mark>,
    pub caption: Option<Mark>,
    pub text: Option<Mark>,
    pub corners: Option<Mark>,
    pub dark: Option<Mark>,
    /// `GWL_STYLE` while borderless.
    pub style: Option<Mark>,
    /// Opacity (0..=255) while translucent; the window was not layered before.
    pub alpha: Option<Mark>,
}

impl Touched {
    fn is_empty(&self) -> bool {
        *self == Touched::default()
    }
}

/// What the styler wants on one window, from the config (pure).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Plan {
    pub border: Option<u32>,
    pub caption: Option<u32>,
    pub text: Option<u32>,
    pub corners: Option<WmCorners>,
    pub dark: bool,
}

pub(crate) fn plan(cfg: &WmConfig, colors: WmColors, focused: bool) -> Plan {
    if !cfg.enabled {
        return Plan { border: None, caption: None, text: None, corners: None, dark: false };
    }
    Plan {
        border: cfg.focus_border.then_some(if focused { colors.accent } else { colors.border }),
        caption: cfg.caption_tint.then_some(colors.caption),
        text: cfg.caption_tint.then_some(colors.text),
        corners: (cfg.corners != WmCorners::Default).then_some(cfg.corners),
        dark: cfg.dark_titlebars,
    }
}

/// Styling attributes of `t` that `p` no longer wants (to reset to the system default).
pub(crate) fn stale(t: &Touched, p: &Plan) -> Touched {
    Touched {
        border: t.border.filter(|_| p.border.is_none()),
        caption: t.caption.filter(|_| p.caption.is_none()),
        text: t.text.filter(|_| p.text.is_none()),
        corners: t.corners.filter(|_| p.corners.is_none()),
        dark: t.dark.filter(|_| !p.dark),
        style: None,
        alpha: None,
    }
}

fn set_attr(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, v: u32) -> bool {
    // SAFETY: 4-byte local of the size passed; DWM refuses (harmlessly) what it cannot apply.
    unsafe { DwmSetWindowAttribute(hwnd, attr, (&raw const v).cast(), 4).is_ok() }
}

fn corner_value(c: WmCorners) -> u32 {
    match c {
        WmCorners::Default => DWMWCP_DEFAULT.0 as u32,
        WmCorners::Round => DWMWCP_ROUND.0 as u32,
        WmCorners::RoundSmall => DWMWCP_ROUNDSMALL.0 as u32,
        WmCorners::Square => DWMWCP_DONOTROUND.0 as u32,
    }
}

/// What DWM says `attr` is. It answers for dark mode; most builds refuse the colours and corners.
fn attr_now(hwnd: HWND, attr: DWMWINDOWATTRIBUTE) -> Option<u32> {
    let mut v = 0u32;
    // SAFETY: 4-byte out-buffer of the size passed.
    unsafe { DwmGetWindowAttribute(hwnd, attr, (&raw mut v).cast(), 4).ok().map(|()| v) }
}

/// The mark for putting `ours` on `attr`: keeps the first original, else asks DWM, else `default`.
fn mark(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, old: Option<Mark>, ours: u32, default: u32) -> Mark {
    Mark { was: old.map_or_else(|| attr_now(hwnd, attr).unwrap_or(default), |m| m.was), ours }
}

/// The DWM attributes of `t` with their marks.
fn attrs(t: &Touched) -> [(DWMWINDOWATTRIBUTE, Option<Mark>); 5] {
    [
        (DWMWA_BORDER_COLOR, t.border),
        (DWMWA_CAPTION_COLOR, t.caption),
        (DWMWA_TEXT_COLOR, t.text),
        (DWMWA_WINDOW_CORNER_PREFERENCE, t.corners),
        (DWMWA_USE_IMMERSIVE_DARK_MODE, t.dark),
    ]
}

/// Puts back every DWM attribute marked in `r` that still has our value.
fn reset_styling(hwnd: HWND, r: &Touched) {
    for (attr, m) in attrs(r) {
        if let Some(was) = m.and_then(|m| m.back(attr_now(hwnd, attr))) {
            set_attr(hwnd, attr, was);
        }
    }
}

/// The frame bits a borderless window lost, on top of whatever style it has now; `None` when it has
/// a frame again already.
fn framed(now: u32, m: Mark) -> Option<u32> {
    const FRAME: u32 = WS_CAPTION | WS_THICKFRAME;
    (now & FRAME == 0).then_some(now | m.was & FRAME)
}

fn alpha_now(hwnd: HWND) -> Option<u32> {
    let (mut alpha, mut flags) = (0u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS::default());
    // SAFETY: out-pointers to locals.
    unsafe { GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).ok()? };
    (flags & LWA_ALPHA == LWA_ALPHA).then_some(u32::from(alpha))
}

/// Puts back a borderless window's frame and a translucent window's opacity.
fn reset_actions(hwnd: HWND, t: &Touched) {
    // SAFETY: restores style bits we changed on a top-level window; frame change notification.
    unsafe {
        if let Some(style) = t.style.and_then(|m| framed(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32, m)) {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
            let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        if t.alpha.is_some_and(|m| alpha_now(hwnd) == Some(m.ours)) {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !WS_EX_LAYERED) as isize);
        }
    }
}

/// Everything `t` says we changed, back as it was.
pub(crate) fn give_back(hwnd: HWND, t: &Touched) {
    reset_styling(hwnd, t);
    reset_actions(hwnd, t);
}

/// All state of the wm thread.
struct State {
    cfg: WmConfig,
    colors: WmColors,
    game: Arc<AtomicU8>,
    hooks: Vec<HWINEVENTHOOK>,
    /// Game-end poll timer while paused.
    timer: usize,
    touched: HashMap<isize, Entry>,
    focused: isize,
    procs: ProcCache,
    /// The record on disk (`None` in unit tests).
    record: Option<PathBuf>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// WinEvents received while the state was busy (or not yet drained).
    static PENDING: RefCell<VecDeque<(u32, isize)>> = const { RefCell::new(VecDeque::new()) };
    static DRAINING: Cell<bool> = const { Cell::new(false) };
}

/// Hooks are wanted when styling is on and no game runs.
fn game_active(game: &AtomicU8) -> bool {
    game.load(Ordering::Relaxed) != 0
}

impl State {
    fn new(cfg: WmConfig, colors: WmColors, game: Arc<AtomicU8>) -> Self {
        Self { cfg, colors, game, hooks: Vec::new(), timer: 0, touched: HashMap::new(), focused: 0, procs: ProcCache::default(), record: None }
    }

    fn paused(&self) -> bool {
        self.timer != 0
    }

    /// Installs or removes hooks for the current config / game state.
    fn sync_hooks(&mut self) {
        if game_active(&self.game) {
            self.pause();
            return;
        }
        let want = self.cfg.enabled;
        if want && self.hooks.is_empty() {
            let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            for (lo, hi) in [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_OBJECT_DESTROY, EVENT_OBJECT_SHOW),
            ] {
                // SAFETY: out-of-context hook delivered to this thread's message loop; the callback
                // is a plain function that only queues work.
                let h = unsafe { SetWinEventHook(lo, hi, None, Some(on_win_event), 0, 0, flags) };
                if !h.is_invalid() {
                    self.hooks.push(h);
                }
            }
            self.restyle_all();
        } else if !want {
            self.unhook();
        }
    }

    fn unhook(&mut self) {
        for h in self.hooks.drain(..) {
            // SAFETY: hooks installed by this thread.
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }

    /// A game took over: drop every hook and poll (slowly) for it to end.
    fn pause(&mut self) {
        self.unhook();
        if self.timer == 0 {
            // SAFETY: thread timer (no window); WM_TIMER arrives in this thread's queue.
            self.timer = unsafe { SetTimer(None, 0, GAME_POLL_MS, None) };
        }
    }

    fn on_timer(&mut self, id: usize) {
        if id != self.timer || game_active(&self.game) {
            return;
        }
        // SAFETY: our own thread timer.
        unsafe {
            let _ = KillTimer(None, self.timer);
        }
        self.timer = 0;
        self.sync_hooks();
    }

    fn on_event(&mut self, event: u32, hwnd: isize) {
        if game_active(&self.game) {
            self.pause();
            return;
        }
        let h = HWND(hwnd as *mut _);
        match event {
            EVENT_OBJECT_DESTROY => {
                if self.touched.remove(&hwnd).is_some() {
                    self.procs.forget(facts::window_pid(h));
                }
                if self.focused == hwnd {
                    self.focused = 0;
                }
            }
            EVENT_SYSTEM_FOREGROUND => {
                let old = std::mem::replace(&mut self.focused, hwnd);
                if old != 0 && old != hwnd && self.touched.contains_key(&old) {
                    self.style(old);
                }
                self.style(hwnd);
            }
            EVENT_OBJECT_SHOW => self.style(hwnd),
            _ => {}
        }
    }

    /// Applies the plan to `hwnd` (resetting what is no longer wanted).
    fn style(&mut self, hwnd: isize) {
        let h = HWND(hwnd as *mut _);
        if !facts::is_root(h) {
            return;
        }
        let f = facts::gather(h, &mut self.procs, game_active(&self.game));
        let p = plan(&self.cfg, self.colors, hwnd == self.focused);
        if !eligible_for(&f, &self.cfg) {
            // Became ineligible (fullscreen, excluded): give it back.
            if let Some(t) = self.known(hwnd) {
                reset_styling(h, &t);
                self.remember(h, Touched { style: t.style, alpha: t.alpha, ..Touched::default() });
            }
            return;
        }
        let old = self.known(hwnd).unwrap_or_default();
        reset_styling(h, &stale(&old, &p));
        let next = Touched {
            border: p.border.map(|c| mark(h, DWMWA_BORDER_COLOR, old.border, c, COLOR_DEFAULT)),
            caption: p.caption.map(|c| mark(h, DWMWA_CAPTION_COLOR, old.caption, c, COLOR_DEFAULT)),
            text: p.text.map(|c| mark(h, DWMWA_TEXT_COLOR, old.text, c, COLOR_DEFAULT)),
            corners: p.corners.map(|c| mark(h, DWMWA_WINDOW_CORNER_PREFERENCE, old.corners, corner_value(c), corner_value(WmCorners::Default))),
            dark: p.dark.then(|| mark(h, DWMWA_USE_IMMERSIVE_DARK_MODE, old.dark, 1, u32::from(aether_system::input_spi::is_windows_dark_mode()))),
            style: old.style,
            alpha: old.alpha,
        };
        // On record first: a crash right after this still finds the way back.
        if !self.remember(h, next.clone()) {
            return;
        }
        for (attr, m) in attrs(&next) {
            if let Some(m) = m {
                set_attr(h, attr, m.ours);
            }
        }
    }

    /// What we changed on `hwnd`, unless another process owns that handle by now.
    fn known(&mut self, hwnd: isize) -> Option<Touched> {
        let e = self.touched.get(&hwnd)?;
        if e.is_same() {
            return Some(e.touched.clone());
        }
        self.touched.remove(&hwnd);
        None
    }

    /// Records `t` for `h`, in memory and on disk. `false` when it cannot be recorded: the window
    /// must not be changed then.
    fn remember(&mut self, h: HWND, t: Touched) -> bool {
        let hwnd = h.0 as isize;
        let before = if t.is_empty() {
            let Some(e) = self.touched.remove(&hwnd) else { return true };
            Some(e)
        } else {
            let pid = facts::window_pid(h);
            let Some(created) = facts::created(pid) else { return false };
            let e = Entry { hwnd, pid, created, touched: t };
            if self.touched.get(&hwnd) == Some(&e) {
                return true;
            }
            self.touched.insert(hwnd, e)
        };
        if self.save() {
            return true;
        }
        match before {
            Some(e) => self.touched.insert(hwnd, e),
            None => self.touched.remove(&hwnd),
        };
        false
    }

    fn save(&self) -> bool {
        let Some(path) = &self.record else { return true };
        journal::write(path, &self.touched.values().cloned().collect::<Vec<_>>()).is_ok()
    }

    fn restyle_all(&mut self) {
        // SAFETY: trivial query.
        self.focused = unsafe { GetForegroundWindow() }.0 as isize;
        // Unit tests never restyle the developer's real windows.
        if cfg!(test) {
            return;
        }
        for h in top_level_windows() {
            self.style(h);
        }
    }

    fn update(&mut self, cfg: WmConfig, colors: WmColors) {
        self.cfg = cfg;
        self.colors = colors;
        // Reset what the new config no longer covers on every touched window.
        let keys: Vec<isize> = self.touched.keys().copied().collect();
        for k in keys {
            if self.cfg.enabled && !self.paused() {
                self.style(k);
            } else if let Some(t) = self.known(k) {
                let h = HWND(k as *mut _);
                reset_styling(h, &stale(&t, &plan(&self.cfg, self.colors, false)));
                self.remember(h, Touched { style: t.style, alpha: t.alpha, ..Touched::default() });
            }
        }
        let had_hooks = !self.hooks.is_empty();
        self.sync_hooks();
        if had_hooks && !self.hooks.is_empty() {
            self.restyle_all();
        }
    }

    /// Target of a tile / action: `hwnd`, or the foreground window, if eligible and no game runs.
    fn target(&mut self, hwnd: isize) -> Option<HWND> {
        if game_active(&self.game) {
            return None;
        }
        // SAFETY: trivial query.
        let h = if hwnd == 0 { unsafe { GetForegroundWindow() } } else { HWND(hwnd as *mut _) };
        if !facts::is_root(h) {
            return None;
        }
        let f = facts::gather(h, &mut self.procs, false);
        eligible(&f).then_some(h)
    }

    fn tile(&mut self, cmd: TileCmd) {
        if let Some(h) = self.target(0) {
            tiling::apply(h, cmd, self.cfg.gap_dip);
        }
    }

    fn action(&mut self, hwnd: isize, a: WinAction) {
        let Some(h) = self.target(hwnd) else { return };
        let t = self.known(h.0 as isize).unwrap_or_default();
        // SAFETY: plain style / z-order requests on an eligible top-level window.
        unsafe {
            match a {
                WinAction::ToggleTopmost => {
                    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
                    let after = if ex & WS_EX_TOPMOST != 0 { HWND_NOTOPMOST } else { HWND_TOPMOST };
                    let _ = SetWindowPos(h, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
                WinAction::Center => {
                    tiling::apply(h, TileCmd::Center, self.cfg.gap_dip);
                }
                WinAction::Opacity(alpha) => {
                    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
                    match (t.alpha, alpha) {
                        (Some(_), 255) => {
                            reset_actions(h, &Touched { alpha: t.alpha, ..Touched::default() });
                            self.remember(h, Touched { alpha: None, ..t });
                        }
                        // Windows that are already layered (they present with ULW) are left alone.
                        (None, _) if ex & WS_EX_LAYERED != 0 => {}
                        (None, 255) => {}
                        (_, a) => {
                            let ours = a.max(26);
                            let next = Touched { alpha: Some(Mark { was: 255, ours: u32::from(ours) }), ..t };
                            if self.remember(h, next) {
                                SetWindowLongPtrW(h, GWL_EXSTYLE, (ex | WS_EX_LAYERED) as isize);
                                let _ = SetLayeredWindowAttributes(h, COLORREF(0), ours, LWA_ALPHA);
                            }
                        }
                    }
                }
                WinAction::ToggleBorderless => {
                    if t.style.is_some() {
                        reset_actions(h, &Touched { style: t.style, ..Touched::default() });
                        self.remember(h, Touched { style: None, ..t });
                    } else {
                        let was = GetWindowLongPtrW(h, GWL_STYLE) as u32;
                        let ours = was & !(WS_CAPTION | WS_THICKFRAME);
                        if self.remember(h, Touched { style: Some(Mark { was, ours }), ..t }) {
                            SetWindowLongPtrW(h, GWL_STYLE, ours as isize);
                            let _ = SetWindowPos(h, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                        }
                    }
                }
            }
        }
    }

    /// Gives every touched window back, then stops hooks and timers.
    fn restore_all(&mut self) {
        self.unhook();
        if self.timer != 0 {
            // SAFETY: our own thread timer.
            unsafe {
                let _ = KillTimer(None, self.timer);
            }
            self.timer = 0;
        }
        for e in self.touched.drain().map(|(_, e)| e).filter(Entry::is_same) {
            give_back(HWND(e.hwnd as *mut _), &e.touched);
        }
        self.save();
    }
}

unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if hwnd.is_invalid() || id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 {
        return;
    }
    PENDING.with(|p| {
        if let Ok(mut p) = p.try_borrow_mut() {
            if p.len() < 4096 {
                p.push_back((event, hwnd.0 as isize));
            }
        }
    });
    drain_pending();
}

/// Feeds queued WinEvents to the state, unless already draining further up the stack.
fn drain_pending() {
    if DRAINING.with(|d| d.replace(true)) {
        return;
    }
    loop {
        let next = PENDING.with(|p| p.try_borrow_mut().ok().and_then(|mut p| p.pop_front()));
        let Some((event, hwnd)) = next else { break };
        STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                if let Some(s) = s.as_mut() {
                    s.on_event(event, hwnd);
                }
            }
        });
    }
    DRAINING.with(|d| d.set(false));
}

fn with_state(f: impl FnOnce(&mut State)) {
    DRAINING.with(|d| d.set(true));
    STATE.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            f(s);
        }
    });
    DRAINING.with(|d| d.set(false));
    drain_pending();
}

fn run(cfg: WmConfig, colors: WmColors, game: Arc<AtomicU8>, shared: Arc<Shared>, ready: std::sync::mpsc::SyncSender<u32>) {
    let mut msg = MSG::default();
    // SAFETY: forces this thread's message queue into existence before its id is published.
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        let _ = ready.send(GetCurrentThreadId());
    }
    let record = if cfg!(test) { None } else { journal::default_path() };
    STATE.with(|s| *s.borrow_mut() = Some(State { record, ..State::new(cfg, colors, game) }));
    with_state(State::sync_hooks);
    loop {
        // SAFETY: standard message loop of this thread.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 <= 0 {
            break;
        }
        match msg.message {
            WM_WAKE => {
                let mut stop = false;
                loop {
                    let Some(r) = shared.queue.lock().pop_front() else { break };
                    match r {
                        Req::Update(c, k) => with_state(|s| s.update(c, k)),
                        Req::Tile(t) => with_state(|s| s.tile(t)),
                        Req::Action(h, a) => with_state(|s| s.action(h, a)),
                        Req::Stop => {
                            stop = true;
                            break;
                        }
                    }
                }
                if stop {
                    break;
                }
            }
            WM_TIMER if msg.hwnd.is_invalid() => with_state(|s| s.on_timer(msg.wParam.0)),
            // SAFETY: dispatch of this thread's own messages.
            _ => unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            },
        }
    }
    with_state(State::restore_all);
    STATE.with(|s| *s.borrow_mut() = None);
}

/// Every top-level window (raw handles), in z-order.
fn top_level_windows() -> Vec<isize> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let v = &mut *(lp.0 as *mut Vec<isize>);
        v.push(h.0 as isize);
        BOOL(1)
    }
    let mut out: Vec<isize> = Vec::new();
    // SAFETY: the callback only pushes into `out`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&raw mut out as isize));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::COLOR_NONE;

    fn colors() -> WmColors {
        WmColors { accent: 0x00FF_8800, border: 0x0040_4040, caption: 0x0020_2020, text: 0x00EE_EEEE }
    }

    #[test]
    fn plan_follows_each_switch() {
        let off = plan(&WmConfig::default(), colors(), true);
        assert_eq!(off, Plan { border: None, caption: None, text: None, corners: None, dark: false });
        let on = WmConfig { enabled: true, focus_border: true, caption_tint: true, corners: WmCorners::RoundSmall, dark_titlebars: true, ..WmConfig::default() };
        let p = plan(&on, colors(), true);
        assert_eq!(p.border, Some(0x00FF_8800), "focused: accent");
        assert_eq!(plan(&on, colors(), false).border, Some(0x0040_4040), "unfocused: border token");
        let none = WmColors { border: COLOR_NONE, ..colors() };
        assert_eq!(plan(&on, none, false).border, Some(COLOR_NONE), "unfocused: hidden border option");
        assert_eq!((p.caption, p.text, p.corners, p.dark), (Some(0x0020_2020), Some(0x00EE_EEEE), Some(WmCorners::RoundSmall), true));
        // Master switch off: nothing, whatever the sub-switches say.
        let master_off = WmConfig { enabled: false, ..on.clone() };
        assert_eq!(plan(&master_off, colors(), true), off);
        let only_corners = WmConfig { enabled: true, corners: WmCorners::Square, ..WmConfig::default() };
        let p = plan(&only_corners, colors(), true);
        assert_eq!((p.border, p.caption, p.corners), (None, None, Some(WmCorners::Square)));
    }

    #[test]
    fn stale_resets_only_what_the_new_plan_drops() {
        let m = |ours| Some(Mark { was: 7, ours });
        let t = Touched { border: m(1), caption: m(2), text: m(3), corners: m(4), dark: Some(Mark { was: 0, ours: 1 }), style: m(5), alpha: m(6) };
        let off = plan(&WmConfig::default(), colors(), false);
        assert_eq!(stale(&t, &off), Touched { style: None, alpha: None, ..t.clone() });
        let borders_only = WmConfig { enabled: true, focus_border: true, ..WmConfig::default() };
        let s = stale(&t, &plan(&borders_only, colors(), false));
        assert!(s.border.is_none() && s.caption.is_some() && s.text.is_some() && s.corners.is_some() && s.dark.is_some());
        assert!(stale(&Touched::default(), &off).is_empty());
        assert!(!t.is_empty() && Touched::default().is_empty());
        assert_eq!(corner_value(WmCorners::Default), DWMWCP_DEFAULT.0 as u32);
        assert_eq!(corner_value(WmCorners::Square), DWMWCP_DONOTROUND.0 as u32);
    }

    #[test]
    fn only_our_own_values_are_put_back() {
        let m = Mark { was: 1, ours: 2 };
        assert_eq!(m.back(Some(2)), Some(1));
        assert_eq!(m.back(Some(3)), None, "the app or the user set another value since");
        assert_eq!(m.back(None), Some(1), "DWM does not tell: undo our own write");
        let frame = WS_CAPTION | WS_THICKFRAME;
        let m = Mark { was: frame | 0x10, ours: 0x10 };
        assert_eq!(framed(0x1000_0000, m), Some(0x1000_0000 | frame), "other style changes stay");
        assert_eq!(framed(WS_CAPTION, m), None, "the app gave itself a frame again");
    }

    /// Styles a window of this process through the record, then replays the record: the same end
    /// state as before, twice, and nothing for a record that names another process.
    #[test]
    fn a_crash_record_gives_back_exactly_what_was_changed() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW};
        let path = std::env::temp_dir().join(format!("aether-wm-record-{}.json", std::process::id()));
        // SAFETY: creates, changes and destroys our own hidden window on this thread.
        unsafe {
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("Static"), w!("wm record"), WS_OVERLAPPEDWINDOW, 0, 0, 300, 200, None, None, None, None).unwrap();
            let look = |h| (GetWindowLongPtrW(h, GWL_STYLE), GetWindowLongPtrW(h, GWL_EXSTYLE), attr_now(h, DWMWA_USE_IMMERSIVE_DARK_MODE));
            let before = look(hwnd);
            let mut s = State { record: Some(path.clone()), ..State::new(WmConfig::default(), colors(), Arc::new(AtomicU8::new(0))) };
            let (was, ours) = (before.0 as u32, before.0 as u32 & !(WS_CAPTION | WS_THICKFRAME));
            let dark = mark(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, None, 1, 0);
            let t = Touched { dark: Some(dark), style: Some(Mark { was, ours }), alpha: Some(Mark { was: 255, ours: 100 }), ..Touched::default() };
            assert!(s.remember(hwnd, t));
            assert!(path.exists(), "on disk before the window changes");
            let restyle = || {
                set_attr(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
                SetWindowLongPtrW(hwnd, GWL_STYLE, ours as isize);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, before.1 | WS_EX_LAYERED as isize);
                SetLayeredWindowAttributes(hwnd, COLORREF(0), 100, LWA_ALPHA).unwrap();
            };
            restyle();
            let raw = std::fs::read(&path).unwrap();
            assert_eq!(journal::replay(&path), 1);
            assert_eq!(look(hwnd), before);
            assert!(!path.exists());
            assert_eq!(journal::replay(&path), 0, "nothing left to do");
            // The handle belongs to another process now: hands off.
            let mut other: Vec<Entry> = serde_json::from_slice(&raw).unwrap();
            other[0].created += 1;
            journal::write(&path, &other).unwrap();
            restyle();
            let changed = look(hwnd);
            assert_eq!(journal::replay(&path), 0);
            assert_eq!(look(hwnd), changed);
            // The running styler forgets such a window as well.
            s.touched.insert(hwnd.0 as isize, other[0].clone());
            assert_eq!(s.known(hwnd.0 as isize), None);
            let _ = DestroyWindow(hwnd);
            // No place for the record: nothing may be changed.
            s.record = Some(PathBuf::from("Z:\\no\\such\\drive?\\r.json"));
            assert!(!s.save() || s.touched.is_empty());
        }
    }

    #[test]
    fn game_pauses_hooks_and_resumes_on_the_timer() {
        // Runs on its own thread: hooks and thread timers belong to the calling thread.
        std::thread::spawn(|| {
            let game = Arc::new(AtomicU8::new(0));
            let cfg = WmConfig { enabled: true, focus_border: true, ..WmConfig::default() };
            let mut s = State::new(cfg.clone(), colors(), game.clone());
            s.sync_hooks();
            assert_eq!(s.hooks.len(), 2, "SHOW..DESTROY range and FOREGROUND hooks");
            assert!(!s.paused());
            game.store(2, Ordering::Relaxed);
            s.on_event(EVENT_SYSTEM_FOREGROUND, 0x1234);
            assert!(s.hooks.is_empty() && s.paused(), "a game removes every hook");
            assert!(s.touched.is_empty(), "nothing styled while paused");
            assert_ne!(s.focused, 0x1234, "foreground events are dropped while paused");
            s.on_timer(s.timer);
            assert!(s.paused(), "still paused while the game runs");
            s.update(WmConfig { caption_tint: true, ..cfg.clone() }, colors());
            assert!(s.hooks.is_empty(), "updates never re-hook during a game");
            game.store(0, Ordering::Relaxed);
            s.on_timer(s.timer);
            assert!(!s.paused() && s.hooks.len() == 2, "resumed");
            s.update(WmConfig::default(), colors());
            assert!(s.hooks.is_empty(), "disabled: unhooked");
            assert!(s.target(0).is_none() || game.load(Ordering::Relaxed) == 0);
            game.store(1, Ordering::Relaxed);
            assert!(s.target(0).is_none(), "no tiling or actions during a game");
            s.restore_all();
            assert!(s.touched.is_empty() && s.hooks.is_empty() && !s.paused());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn own_windows_are_never_touched() {
        use windows::core::w;
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, WNDCLASSEXW, WS_EX_APPWINDOW,
            WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };
        unsafe extern "system" fn wp(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> windows::Win32::Foundation::LRESULT {
            // SAFETY: forwards messages received by this window procedure to DefWindowProcW.
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        // SAFETY: creates, inspects and destroys our own window on this thread.
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let class = w!("AetherWmTestWindow");
            let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(wp), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
            let _ = RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(WS_EX_APPWINDOW, class, w!("wm test"), WS_OVERLAPPEDWINDOW & !WS_VISIBLE, 0, 0, 300, 200, None, None, Some(hinst.into()), None).unwrap();
            let cfg = WmConfig { enabled: true, focus_border: true, caption_tint: true, corners: WmCorners::Square, dark_titlebars: true, ..WmConfig::default() };
            let mut s = State::new(cfg, colors(), Arc::new(AtomicU8::new(0)));
            s.style(hwnd.0 as isize);
            s.action(hwnd.0 as isize, WinAction::ToggleBorderless);
            s.action(hwnd.0 as isize, WinAction::Opacity(100));
            assert!(s.touched.is_empty(), "own-process windows are ineligible");
            assert_eq!(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_CAPTION, WS_CAPTION, "style untouched");
            let _ = DestroyWindow(hwnd);
        }
    }
}
