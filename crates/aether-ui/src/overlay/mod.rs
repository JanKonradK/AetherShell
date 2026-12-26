//! Custom ULW ContextMenu, ToastStack, Tooltip, CaptureCard & Popover overlay primitives.
//!
//! Scenes are built in window-local DIPs; anchors, work areas and monitors are physical
//! virtual-screen pixels. Every host belongs to the thread that created it.
//!
//! Window motion (reveal, exit, re-pop) is a [`Transit`]: translate + alpha applied with zero-copy
//! `UpdateLayeredWindowIndirect(hdcSrc = NULL)` on paced `WM_AETHER_FRAME`s ([`crate::pacer`]), so
//! nothing is redrawn while a popup glides and no subscription exists once it has settled.

pub mod capture_card;
pub mod menu;
pub mod osd;
pub mod popover;
pub mod toast;
pub mod tooltip;
pub mod joint;
mod unfold;

pub use capture_card::{
    build_capture_card_scene, place_card, Anchor, CardAction, CaptureCard, CaptureCardHost, CaptureKind, CardHit,
};
pub use menu::{build_menu_scene, place_popup, ContextMenuHost, MenuEntry, MenuOutcome, MenuState};
pub use osd::{place_osd, OsdHost, OsdMsg};
pub use popover::{place_popover, PopoverHost};
pub use toast::{
    build_toast_scene, enum_monitors, monitor_index_at, pick_toast_monitor, MonitorRect, ToastHit, ToastHost,
    ToastItem, ToastStack,
};
pub use tooltip::{build_tooltip_scene, place_tooltip, TipSide, TooltipHost, TooltipState};

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use aether_types::{DesignTokens, ThemePalette};
use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::gfx::Gfx;
use crate::motion::{self, ease_out_cubic, lerp, Preset, Spring, MAX_DT};
use crate::pacer::{self, FrameToken, RateCap, WM_AETHER_FRAME};
use crate::present::{ulw_cached, LayeredSurface};
use crate::scene::{Canvas, Rect};
use crate::shadow::ShadowHost;

/// Overlay motion cap while it floats over a focused game.
pub(crate) const GAME_RATE_CAP: RateCap = RateCap::Max(60);
/// Exit fade of cards and toasts.
pub(crate) const EXIT_MS: u64 = 160;
/// Menu / tooltip reveal and fade.
pub(crate) const POPUP_MS: u64 = 120;

/// Defined by Win32 in `Win32_UI_Controls`, a feature this crate does not enable.
const WM_MOUSELEAVE: u32 = 0x02A3;
/// One-shot wake timer of an overlay window ([`OverlayWindow::wake_after`]).
const WAKE_TIMER_ID: usize = 0xAE71;
/// Looks for presses outside an open popup ([`OverlayWindow::watch_presses`]).
const PRESS_TIMER_ID: usize = 0xAE72;
/// Interval of that look. A press shorter than this still counts: Windows remembers it.
pub const PRESS_POLL_MS: u32 = 16;

/// Notices mouse presses anywhere on screen without taking them from the window they go to.
///
/// Losing the foreground closes a popup in most cases, but not when it never got the foreground,
/// or when the press lands on a window that does not take it (the bar, the Dock, the desktop).
#[derive(Debug, Default)]
pub struct PressWatch(Cell<bool>);

impl PressWatch {
    /// Starts over: a button that is down now (a click or a drag that opened the popup) is not a press.
    pub fn arm(&self) {
        self.0.set(Self::down().0);
    }

    /// `(held now, pressed since the last look)`.
    fn down() -> (bool, bool) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
        [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().fold((false, false), |(held, since), k| {
            // SAFETY: plain key state query.
            let v = unsafe { GetAsyncKeyState(i32::from(k.0)) };
            (held | (v < 0), since | (v & 1 != 0))
        })
    }

    /// The window under a press that started since the last look.
    pub fn pressed(&self) -> Option<HWND> {
        let (held, since) = Self::down();
        let before = self.0.replace(held);
        if before || !(held || since) {
            return None;
        }
        let mut p = windows::Win32::Foundation::POINT::default();
        // SAFETY: plain queries into a sized local.
        unsafe {
            GetCursorPos(&mut p).ok()?;
            Some(WindowFromPoint(p))
        }
    }
}

/// The bar and the Dock answer presses themselves: the button a panel hangs from closes it.
fn is_frame_window(hwnd: HWND) -> bool {
    let mut cls = [0u16; 24];
    // SAFETY: bounded buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut cls) } as usize;
    matches!(String::from_utf16_lossy(&cls[..n]).as_str(), "AetherShellBar" | "AetherShellDock")
}

thread_local! {
    static THREAD_GFX: RefCell<Option<Rc<Gfx>>> = const { RefCell::new(None) };
}

/// The calling UI thread's shared [`Gfx`]: every popover / overlay host on one thread uses the
/// same D2D + DirectWrite factories and format / layout / squircle caches, so opening a popover
/// never pays a cold start. Created on first use.
pub fn thread_gfx() -> Result<Rc<Gfx>> {
    THREAD_GFX.with(|slot| {
        if let Some(g) = slot.borrow().as_ref() {
            return Ok(g.clone());
        }
        let g = Rc::new(Gfx::new()?);
        *slot.borrow_mut() = Some(g.clone());
        Ok(g)
    })
}

/// Drops the calling thread's cached [`Gfx`] before COM / OLE teardown (`OleUninitialize` /
/// `CoUninitialize`). Direct2D / WARP factories must be released while COM is still active;
/// letting them drop later during TLS destruction triggers `STATUS_INVALID_PARAMETER` in
/// `D3D10Warp.dll`.
pub fn clear_thread_gfx() {
    let _ = THREAD_GFX.try_with(|slot| {
        if let Ok(mut g) = slot.try_borrow_mut() {
            g.take();
        }
    });
}

/// Raw input captured by an overlay window; coordinates are client physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayEvent {
    MouseMove(i32, i32),
    MouseLeave,
    LeftDown(i32, i32),
    LeftUp(i32, i32),
    RightDown(i32, i32),
    RightUp(i32, i32),
    Wheel(i32),
    Key(u16),
    Char(u16),
    Dismiss,
    /// Frame tick requested with [`OverlayWindow::start_frames`].
    Frame,
    /// A [`Transit`] finished (and hid the window if it was an exit).
    TransitDone,
}

/// Window pose relative to its resting position: physical-pixel offset and opacity in `[0, 1]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Pose {
    pub dx: f32,
    pub dy: f32,
    pub alpha: f32,
}

impl Pose {
    pub(crate) const REST: Pose = Pose { dx: 0.0, dy: 0.0, alpha: 1.0 };

    pub(crate) const fn new(dx: f32, dy: f32, alpha: f32) -> Self {
        Self { dx, dy, alpha }
    }

    pub(crate) fn alpha_u8(self) -> u8 {
        let a = if self.alpha.is_finite() { self.alpha.clamp(0.0, 1.0) } else { 1.0 };
        (a * 255.0).round() as u8
    }

    pub(crate) fn at(self, (x, y): (i32, i32)) -> (i32, i32) {
        let r = |v: f32| if v.is_finite() { v.round() as i32 } else { 0 };
        (x + r(self.dx), y + r(self.dy))
    }
}

/// How a [`Transit`] travels from its start pose to its end pose.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Curve {
    Spring(Preset),
    EaseOut(Duration),
}

/// Translate + alpha animation of an overlay window and its companions (e.g. shadows).
#[derive(Debug, Clone)]
pub(crate) struct Transit {
    /// Physical top-left of the overlay at rest.
    rest: (i32, i32),
    /// Companion windows and their rest offset from `rest`.
    companions: Vec<(HWND, (i32, i32))>,
    from: Pose,
    to: Pose,
    curve: Curve,
    springs: [Spring; 3],
    elapsed: f32,
    pub(crate) hide_at_end: bool,
}

impl Transit {
    pub(crate) fn new(rest: (i32, i32), from: Pose, to: Pose, curve: Curve) -> Self {
        let p = match curve {
            Curve::Spring(p) => p,
            Curve::EaseOut(_) => motion::preset::HOVER,
        };
        let mut springs = [p.spring(from.dx), p.spring(from.dy), p.spring(from.alpha)];
        for (s, t) in springs.iter_mut().zip([to.dx, to.dy, to.alpha]) {
            s.set(t);
        }
        Self { rest, companions: Vec::new(), from, to, curve, springs, elapsed: 0.0, hide_at_end: false }
    }

    /// Hides the window (and companions) once the end pose is reached.
    pub(crate) fn hiding(mut self) -> Self {
        self.hide_at_end = true;
        self
    }

    pub(crate) fn pose(&self) -> Pose {
        match self.curve {
            Curve::Spring(_) => Pose::new(self.springs[0].x, self.springs[1].x, self.springs[2].x.clamp(0.0, 1.0)),
            Curve::EaseOut(d) => {
                let t = ease_out_cubic(self.elapsed / d.as_secs_f32().max(1e-3));
                Pose::new(
                    lerp(self.from.dx, self.to.dx, t),
                    lerp(self.from.dy, self.to.dy, t),
                    lerp(self.from.alpha, self.to.alpha, t),
                )
            }
        }
    }

    /// Advances by `dt` seconds; returns the new pose and whether the transit is complete.
    pub(crate) fn advance(&mut self, dt: f32) -> (Pose, bool) {
        let done = match self.curve {
            Curve::Spring(_) => !self.springs.iter_mut().fold(false, |m, s| s.step(dt) | m),
            Curve::EaseOut(d) => {
                self.elapsed += dt.max(0.0);
                self.elapsed >= d.as_secs_f32()
            }
        };
        if done {
            return (self.finish(), true);
        }
        (self.pose(), false)
    }

    /// Jumps to the end pose.
    pub(crate) fn finish(&mut self) -> Pose {
        self.elapsed = f32::MAX;
        for (s, t) in self.springs.iter_mut().zip([self.to.dx, self.to.dy, self.to.alpha]) {
            s.snap(t);
        }
        self.to
    }

    fn apply(&self, hwnd: HWND, pose: Pose) {
        ulw_cached(hwnd, Some(pose.at(self.rest)), pose.alpha_u8());
        self.apply_companions(pose);
    }

    fn apply_companions(&self, pose: Pose) {
        let a = pose.alpha_u8();
        for (h, (ox, oy)) in &self.companions {
            ulw_cached(*h, Some(pose.at((self.rest.0 + ox, self.rest.1 + oy))), a);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayKind {
    /// Takes foreground so it receives keys and is dismissed on deactivation.
    Activating,
    /// Clickable, but never takes focus from the active window.
    NoActivate,
    /// Fully click-through.
    ClickThrough,
}

struct OverlayShared {
    kind: OverlayKind,
    events: RefCell<VecDeque<OverlayEvent>>,
    notify: Cell<Option<(HWND, u32)>>,
    /// A notification for the queued events was posted and the queue not drained since.
    notified: Cell<bool>,
    transit: RefCell<Option<Transit>>,
    /// Content frames requested with [`OverlayWindow::start_frames`].
    framing: Cell<bool>,
    /// Pacer subscription, held only while a transit runs or content frames are requested.
    frames: RefCell<Option<FrameToken>>,
    cap: Cell<RateCap>,
    /// `dt` of the latest paced frame, in seconds.
    last_dt: Cell<f32>,
    presses: PressWatch,
    /// Presses on the bar and the Dock are theirs to answer.
    frame_answers: Cell<bool>,
}

impl OverlayShared {
    fn push(&self, ev: OverlayEvent) {
        let coalesced = {
            let mut q = self.events.borrow_mut();
            let frame_waiting = ev == OverlayEvent::Frame && q.contains(&OverlayEvent::Frame);
            match (q.back_mut(), ev) {
                (Some(last @ OverlayEvent::MouseMove(..)), OverlayEvent::MouseMove(..)) => {
                    *last = ev;
                    true
                }
                _ if frame_waiting => true,
                _ => {
                    q.push_back(ev);
                    false
                }
            }
        };
        // Every real event posts, not only the first: an owner that was too busy to drain one
        // notification must not leave the popup deaf.
        if !coalesced || !self.notified.get() {
            self.post();
        }
    }

    /// Holds a pacer subscription exactly while something on `hwnd` moves.
    fn sync_frames(&self, hwnd: HWND) {
        let need = self.framing.get() || self.transit.borrow().is_some();
        let mut token = self.frames.borrow_mut();
        match (need, token.is_some()) {
            (true, false) => *token = Some(pacer::subscribe(hwnd, self.cap.get())),
            (false, true) => *token = None,
            _ => {}
        }
    }

    fn post(&self) {
        if let Some((hwnd, msg)) = self.notify.get() {
            // SAFETY: posting to a possibly dead HWND only fails.
            let posted = unsafe { PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0)) };
            self.notified.set(posted.is_ok());
        }
    }
}

/// Lazily created layered popup HWND whose input is queued for its host.
pub(crate) struct OverlayWindow {
    hwnd: HWND,
    // Boxed: `GWLP_USERDATA` points at it, so its address must survive moves of the host.
    shared: Box<OverlayShared>,
}

impl OverlayWindow {
    pub(crate) fn new(kind: OverlayKind) -> Self {
        Self {
            hwnd: HWND::default(),
            shared: Box::new(OverlayShared {
                kind,
                events: RefCell::new(VecDeque::new()),
                notify: Cell::new(None),
                notified: Cell::new(false),
                transit: RefCell::new(None),
                framing: Cell::new(false),
                frames: RefCell::new(None),
                cap: Cell::new(RateCap::Monitor),
                last_dt: Cell::new(0.0),
                presses: PressWatch::default(),
                frame_answers: Cell::new(false),
            }),
        }
    }

    /// Starts `t` (replacing any running transit). With motion disabled it jumps to the end pose.
    pub(crate) fn begin_transit(&self, mut t: Transit) {
        let Some(hwnd) = self.hwnd() else { return };
        self.cancel_transit();
        self.set_click_through(t.hide_at_end || self.shared.kind == OverlayKind::ClickThrough);
        let pose = if motion::enabled() { t.pose() } else { t.finish() };
        self.present_cached_transform(Some(pose.at(t.rest)), pose.alpha_u8());
        t.apply_companions(pose);
        if !motion::enabled() {
            if t.hide_at_end {
                hide_all(hwnd, &t);
            }
            return;
        }
        *self.shared.transit.borrow_mut() = Some(t);
        self.shared.sync_frames(hwnd);
    }

    /// Moves `shadow` in lockstep with the running transit, keeping its current offset.
    pub(crate) fn attach_shadow(&self, shadow: &ShadowHost) {
        let (Some(h), Some((x, y))) = (shadow.hwnd(), shadow.origin()) else { return };
        if let Some(t) = self.shared.transit.borrow_mut().as_mut() {
            let (px, py) = t.pose().at(t.rest);
            t.companions.retain(|(c, _)| *c != h);
            t.companions.push((h, (x - px, y - py)));
        }
    }

    /// Stops a running transit where it is.
    pub(crate) fn cancel_transit(&self) {
        if self.shared.transit.borrow_mut().take().is_some() {
            if let Some(hwnd) = self.hwnd() {
                self.shared.sync_frames(hwnd);
            }
        }
    }

    pub(crate) fn transit_active(&self) -> bool {
        self.shared.transit.borrow().is_some()
    }

    /// Whether a running transit ends by hiding the window.
    pub(crate) fn exiting(&self) -> bool {
        self.shared.transit.borrow().as_ref().is_some_and(|t| t.hide_at_end)
    }

    /// Pose a full repaint must be committed at, so it does not jump the running transit.
    pub(crate) fn pose(&self) -> Pose {
        self.shared.transit.borrow().as_ref().map_or(Pose::REST, Transit::pose)
    }

    /// Follows a new resting position mid-transit.
    pub(crate) fn set_transit_rest(&self, rest: (i32, i32)) {
        if let Some(t) = self.shared.transit.borrow_mut().as_mut() {
            t.rest = rest;
        }
    }

    /// Zero-copy move/fade of the last presented frame (`hdcSrc = NULL`); `false` before any frame.
    pub(crate) fn present_cached_transform(&self, pos: Option<(i32, i32)>, alpha: u8) -> bool {
        self.hwnd().is_some_and(|h| ulw_cached(h, pos, alpha))
    }

    /// Queues [`OverlayEvent::Frame`] on every paced frame until [`Self::stop_frames`].
    pub(crate) fn start_frames(&self) {
        let Some(hwnd) = self.hwnd() else { return };
        if !self.shared.framing.replace(true) {
            self.shared.sync_frames(hwnd);
        }
    }

    pub(crate) fn stop_frames(&self) {
        if self.shared.framing.replace(false) {
            if let Some(hwnd) = self.hwnd() {
                self.shared.sync_frames(hwnd);
            }
        }
    }

    /// Queues one [`OverlayEvent::Frame`] after `ms` without a pacer subscription (a 0 Hz wait,
    /// e.g. an auto-hide deadline). Replaces a pending wake.
    pub(crate) fn wake_after(&self, ms: u32) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: timer on our own window; WM_TIMER is handled by `overlay_wndproc`.
            unsafe {
                SetTimer(Some(hwnd), WAKE_TIMER_ID, ms.max(1), None);
            }
        }
    }

    pub(crate) fn cancel_wake(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: our own window's timer; a missing timer only fails.
            unsafe {
                let _ = KillTimer(Some(hwnd), WAKE_TIMER_ID);
            }
        }
    }

    /// Seconds covered by the latest paced frame (for hosts stepping motion on [`OverlayEvent::Frame`]).
    pub(crate) fn frame_dt(&self) -> f32 {
        self.shared.last_dt.get()
    }

    /// Frame-rate cap of this overlay's motion (e.g. `Max(60)` while it floats over a game).
    pub(crate) fn set_rate_cap(&self, cap: RateCap) {
        if self.shared.cap.replace(cap) != cap {
            if let Some(t) = self.shared.frames.borrow().as_ref() {
                pacer::set_cap(t, cap);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn rate_cap(&self) -> RateCap {
        self.shared.cap.get()
    }

    #[cfg(test)]
    pub(crate) fn framing(&self) -> bool {
        self.shared.framing.get()
    }

    /// Whether a pacer subscription is live (something moves).
    #[cfg(test)]
    pub(crate) fn subscribed(&self) -> bool {
        self.shared.frames.borrow().is_some()
    }

    /// Lets clicks fall through while a popup fades away.
    pub(crate) fn set_click_through(&self, on: bool) {
        let Some(hwnd) = self.hwnd() else { return };
        // SAFETY: style bits of our own window.
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let want = if on { ex | WS_EX_TRANSPARENT.0 as isize } else { ex & !(WS_EX_TRANSPARENT.0 as isize) };
            if want != ex {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, want);
            }
        }
    }

    pub(crate) fn hwnd(&self) -> Option<HWND> {
        (!self.hwnd.is_invalid()).then_some(self.hwnd)
    }

    /// Post `msg` to `hwnd` whenever input is queued, including input that is already waiting.
    pub(crate) fn set_notify(&self, hwnd: HWND, msg: u32) {
        let target = Some((hwnd, msg));
        if self.shared.notify.replace(target) != target && !self.shared.events.borrow().is_empty() {
            self.shared.post();
        }
    }

    pub(crate) fn drain(&self) -> VecDeque<OverlayEvent> {
        self.shared.notified.set(false);
        self.shared.events.take()
    }

    pub(crate) fn ensure_created(&mut self) -> Result<HWND> {
        if let Some(hwnd) = self.hwnd() {
            return Ok(hwnd);
        }
        let mut ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        match self.shared.kind {
            OverlayKind::Activating => {}
            OverlayKind::NoActivate => ex |= WS_EX_NOACTIVATE,
            OverlayKind::ClickThrough => ex |= WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
        }
        // SAFETY: registers an idempotent class and creates a hidden window owned by `self`;
        // the userdata pointee is boxed and cleared from the window before it is freed.
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let class = w!("AetherUiOverlay");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(overlay_wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                ex,
                class,
                w!(""),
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
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, &raw const *self.shared as isize);
            crate::gfx::apply_dwm_style(hwnd, false);
            self.hwnd = hwnd;
            Ok(hwnd)
        }
    }

    /// Show without activating, above any companion shadow windows.
    pub(crate) fn show_raised(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: `hwnd` is owned by `self`.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
    }

    /// Show topmost and take the foreground, so keys arrive and blur dismisses (`Activating`).
    pub(crate) fn show_activated(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: `hwnd` is owned by `self`; foreground may be refused, which only costs keys.
            unsafe {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }

    /// Shows on top without activating anything.
    pub(crate) fn show_passive(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: `hwnd` is owned by `self`.
            unsafe {
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }
        }
    }

    /// Reports a press outside this window as [`OverlayEvent::Dismiss`] until it hides. With
    /// `frame_answers`, presses on the bar and the Dock are left to them.
    pub(crate) fn watch_presses(&self, frame_answers: bool) {
        if let Some(hwnd) = self.hwnd() {
            self.shared.presses.arm();
            self.shared.frame_answers.set(frame_answers);
            // SAFETY: timer on our own window; handled by `overlay_wndproc`.
            unsafe {
                SetTimer(Some(hwnd), PRESS_TIMER_ID, PRESS_POLL_MS, None);
            }
        }
    }

    pub(crate) fn stop_watching(&self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: our own window's timer; a missing timer only fails.
            unsafe {
                let _ = KillTimer(Some(hwnd), PRESS_TIMER_ID);
            }
        }
    }

    pub(crate) fn is_shown(&self) -> bool {
        // SAFETY: plain query on our own window.
        self.hwnd().is_some_and(|h| unsafe { IsWindowVisible(h) }.as_bool())
    }

    /// Hide at once (stopping any motion) and discard queued input, including the deactivation
    /// caused by hiding.
    pub(crate) fn hide(&self) {
        self.cancel_transit();
        self.stop_frames();
        self.cancel_wake();
        self.stop_watching();
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: `hwnd` is owned by `self`.
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
        self.drain();
    }
}

impl Drop for OverlayWindow {
    fn drop(&mut self) {
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: detaches `shared` before destroying the owned window.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

fn hide_all(hwnd: HWND, t: &Transit) {
    // SAFETY: windows owned by the overlay host (main window and its companions).
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        for (h, _) in &t.companions {
            let _ = ShowWindow(*h, SW_HIDE);
        }
    }
}

/// One paced transit step of `dt` seconds: advance, apply, and finish (hide / notify) when done.
fn step_transit(hwnd: HWND, shared: &OverlayShared, dt: f32) {
    let dt = if dt.is_finite() { dt.clamp(0.0, MAX_DT) } else { MAX_DT };
    let finished = {
        let mut slot = shared.transit.borrow_mut();
        match slot.as_mut() {
            Some(t) => {
                let (pose, done) = t.advance(dt);
                t.apply(hwnd, pose);
                if done {
                    slot.take()
                } else {
                    return;
                }
            }
            None => None,
        }
    };
    shared.sync_frames(hwnd);
    if let Some(t) = finished {
        if t.hide_at_end {
            hide_all(hwnd, &t);
        }
        shared.push(OverlayEvent::TransitDone);
    }
}

fn lparam_point(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

unsafe fn is_own_overlay(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: valid out-buffer; a stale window makes the call fail.
    let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid != std::process::id() {
        return false;
    }
    let mut cls = [0u16; 32];
    // SAFETY: valid out-buffer; a stale window makes the call fail.
    let n = unsafe { GetClassNameW(hwnd, &mut cls) } as usize;
    n > 0 && String::from_utf16_lossy(&cls[..n]) == "AetherUiOverlay"
}

unsafe extern "system" fn overlay_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: runs on the thread that owns the overlay, which clears the pointer before the value goes.
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const OverlayShared;
        // SAFETY: set by `ensure_created` to a live boxed value, zeroed before it is dropped.
        let Some(shared) = ptr.as_ref() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        let (x, y) = lparam_point(lp);
        match msg {
            WM_GETOBJECT => {
                if let Some(r) = crate::uia::get_object(hwnd, wp, lp, || {}) {
                    return r;
                }
            }
            WM_MOUSEACTIVATE if shared.kind != OverlayKind::Activating => {
                return LRESULT(MA_NOACTIVATE as isize);
            }
            WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => {
                // Opening one of our own child context menus (`AetherUiOverlay`) is not a blur.
                let next = HWND(lp.0 as *mut std::ffi::c_void);
                let own_overlay = !next.0.is_null() && is_own_overlay(next);
                if !own_overlay {
                    shared.push(OverlayEvent::Dismiss);
                }
            }
            // Hosts own the window lifetime: never let DefWindowProc destroy it.
            WM_CLOSE => {
                shared.push(OverlayEvent::Dismiss);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                shared.push(OverlayEvent::MouseMove(x, y));
            }
            WM_AETHER_FRAME => {
                let info = pacer::receive(wp.0, lp.0);
                shared.last_dt.set(if info.dt.is_finite() { info.dt.clamp(0.0, MAX_DT) } else { MAX_DT });
                if shared.transit.borrow().is_some() {
                    step_transit(hwnd, shared, info.dt);
                }
                if shared.framing.get() {
                    shared.push(OverlayEvent::Frame);
                }
                shared.sync_frames(hwnd);
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == PRESS_TIMER_ID => {
                if let Some(at) = shared.presses.pressed() {
                    let theirs = shared.frame_answers.get() && is_frame_window(at);
                    if at != hwnd && !theirs && !is_own_overlay(at) {
                        shared.push(OverlayEvent::Dismiss);
                    }
                }
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == WAKE_TIMER_ID => {
                let _ = KillTimer(Some(hwnd), WAKE_TIMER_ID);
                shared.last_dt.set(0.0);
                shared.push(OverlayEvent::Frame);
                return LRESULT(0);
            }
            WM_MOUSELEAVE => shared.push(OverlayEvent::MouseLeave),
            WM_LBUTTONDOWN => {
                let _ = SetCapture(hwnd);
                shared.push(OverlayEvent::LeftDown(x, y));
            }
            WM_LBUTTONUP => {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
                shared.push(OverlayEvent::LeftUp(x, y));
            }
            WM_RBUTTONDOWN => shared.push(OverlayEvent::RightDown(x, y)),
            WM_RBUTTONUP => shared.push(OverlayEvent::RightUp(x, y)),
            WM_MOUSEWHEEL => shared.push(OverlayEvent::Wheel(((wp.0 >> 16) & 0xFFFF) as i16 as i32)),
            WM_KEYDOWN => {
                shared.push(OverlayEvent::Key(wp.0 as u16));
                return LRESULT(0);
            }
            WM_CHAR => {
                shared.push(OverlayEvent::Char(wp.0 as u16));
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

pub(crate) fn scale_of(dpi: u32) -> f32 {
    dpi.max(96) as f32 / 96.0
}

/// Physical pixel size covering a DIP size.
pub(crate) fn phys_size((w, h): (f32, f32), dpi: u32) -> (f32, f32) {
    let s = scale_of(dpi);
    ((w * s).ceil(), (h * s).ceil())
}

pub(crate) fn to_dip((x, y): (i32, i32), dpi: u32) -> (f32, f32) {
    let s = scale_of(dpi);
    (x as f32 / s, y as f32 / s)
}

pub(crate) fn to_win_rect(r: Rect) -> RECT {
    RECT {
        left: r.x.round() as i32,
        top: r.y.round() as i32,
        right: r.right().round() as i32,
        bottom: r.bottom().round() as i32,
    }
}

/// Shrink and shift `r` so it lies entirely inside `area`.
pub(crate) fn clamp_into(r: Rect, area: Rect) -> Rect {
    let w = r.w.min(area.w).max(0.0);
    let h = r.h.min(area.h).max(0.0);
    Rect::new(
        r.x.min(area.right() - w).max(area.x),
        r.y.min(area.bottom() - h).max(area.y),
        w,
        h,
    )
}

/// Conservative text width estimate, so layout stays pure and independent of DirectWrite.
pub(crate) fn estimate_text_width(text: &str, size: f32) -> f32 {
    text.chars()
        .map(|c| match c {
            '\u{2E80}'.. => 1.05,
            'W' | 'M' | 'm' | 'w' | '@' | '%' => 0.9,
            'A'..='Z' => 0.68,
            'i' | 'l' | 'j' | '.' | ',' | ':' | ';' | '\'' | '|' | '!' => 0.3,
            _ => 0.57,
        })
        .sum::<f32>()
        * size
}

pub(crate) fn card_radius_px(tokens: &DesignTokens, card: Rect, dpi: u32) -> i32 {
    (card.clamped_radius(tokens.corner_radius) * scale_of(dpi)).round() as i32
}

/// Near-opaque floating popover surface. DWM does not clip layered popups, so the card draws its own
/// squircle; the window itself is cleared to transparent.
pub(crate) fn popup_card<A>(c: &mut Canvas<A>, rect: Rect, border: u32) {
    let surface = if c.tokens.theme == aether_types::ThemeName::Hearth {
        c.pal.panel_bg
    } else { c.tokens.surface_hi };
    let bg = ThemePalette::with_alpha(surface, ((surface & 0xFF) as u8).max(0xF2));
    let (radius, width) = (c.tokens.corner_radius, c.tokens.border_width.max(1.0));
    if crate::frost::wanted(&c.tokens) {
        c.frost(rect, radius, bg);
    } else {
        c.fill(rect, radius, bg);
    }
    c.stroke(rect, radius, border, width);
}

/// Render `canvas` into `rect` (physical pixels) without changing window visibility. While `win`
/// is mid-transit the frame is committed at the transit's current pose, so repaints never jump.
pub(crate) fn present_popup<A>(
    surface: &mut LayeredSurface,
    gfx: &Gfx,
    win: &OverlayWindow,
    rect: RECT,
    dpi: u32,
    canvas: &Canvas<A>,
) -> Result<()> {
    let Some(hwnd) = win.hwnd() else { return Ok(()) };
    let rest = (rect.left, rect.top);
    win.set_transit_rest(rest);
    let pose = win.pose();
    surface.present_cmds(
        gfx,
        hwnd,
        rect.right - rect.left,
        rect.bottom - rect.top,
        dpi,
        &canvas.tokens,
        0,
        &canvas.cmds,
        Some(pose.at(rest)),
        pose.alpha_u8(),
    )
}

/// Syncs `shadow` behind an overlay at physical `rect`, following the window's current pose.
pub(crate) fn sync_shadow(shadow: &mut ShadowHost, win: &OverlayWindow, rect: RECT, radius_px: i32, strength: f32) {
    let pose = win.pose();
    let (x, y) = pose.at((rect.left, rect.top));
    let (dx, dy) = (x - rect.left, y - rect.top);
    let moved = RECT { left: rect.left + dx, top: rect.top + dy, right: rect.right + dx, bottom: rect.bottom + dy };
    shadow.sync_behind(moved, radius_px, strength, pose.alpha_u8());
}

#[cfg(test)]
pub(crate) mod test_util {
    use super::*;
    use crate::scene::Cmd;
    use aether_types::Config;

    pub fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    pub fn inside(r: Rect, area: Rect) -> bool {
        r.x >= area.x && r.y >= area.y && r.right() <= area.right() && r.bottom() <= area.bottom()
    }

    pub fn assert_circle_free(cmds: &[Cmd]) {
        crate::scene::assert_transforms_balanced(cmds);
        for c in cmds {
            if let Some((rect, radius)) = c.rounded_shape() {
                assert!(radius <= 0.4 * rect.w.min(rect.h).max(0.0) + 1e-3, "circular: {c:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::*;
    use super::*;
    use crate::scene::Cmd;

    #[test]
    fn clamp_into_handles_oversized_and_negative_areas() {
        let area = Rect::new(-1920.0, -200.0, 800.0, 600.0);
        for r in [
            Rect::new(5000.0, 5000.0, 100.0, 100.0),
            Rect::new(-9000.0, -9000.0, 100.0, 100.0),
            Rect::new(0.0, 0.0, 2000.0, 2000.0),
        ] {
            assert!(inside(clamp_into(r, area), area));
        }
    }

    #[test]
    fn mouse_moves_coalesce_and_hide_discards_input() {
        let win = OverlayWindow::new(OverlayKind::Activating);
        win.shared.push(OverlayEvent::MouseMove(1, 1));
        win.shared.push(OverlayEvent::MouseMove(2, 2));
        win.shared.push(OverlayEvent::LeftDown(2, 2));
        assert_eq!(
            win.drain(),
            [OverlayEvent::MouseMove(2, 2), OverlayEvent::LeftDown(2, 2)]
        );
        win.shared.push(OverlayEvent::Dismiss);
        win.hide();
        assert!(win.drain().is_empty());
    }

    #[test]
    fn notifications_survive_an_owner_that_missed_one() {
        let mut owner = OverlayWindow::new(OverlayKind::NoActivate);
        let hwnd = owner.ensure_created().unwrap();
        let msg = WM_APP + 1;
        // SAFETY: peeking our own thread's queue.
        let pending = || unsafe {
            let mut m = MSG::default();
            let mut n = 0;
            while PeekMessageW(&mut m, Some(hwnd), msg, msg, PM_REMOVE).as_bool() {
                n += 1;
            }
            n
        };
        let win = OverlayWindow::new(OverlayKind::Activating);
        win.shared.push(OverlayEvent::MouseMove(1, 1));
        win.set_notify(hwnd, msg);
        assert_eq!(pending(), 1, "input queued before the owner registered");
        // The owner was busy and did not drain: the next click still reaches it.
        win.shared.push(OverlayEvent::MouseMove(2, 2));
        assert_eq!(pending(), 0, "coalesced moves do not flood the owner");
        win.shared.push(OverlayEvent::LeftDown(2, 2));
        assert_eq!(pending(), 1);
        win.drain();
        win.shared.push(OverlayEvent::MouseMove(3, 3));
        assert_eq!(pending(), 1);
    }

    #[test]
    fn popup_cards_are_one_elevated_squircle() {
        let mut c = Canvas::<u32>::new(tokens(), None);
        popup_card(&mut c, Rect::new(0.0, 0.0, 200.0, 120.0), 0x8080_80FF);
        assert_circle_free(&c.cmds);
        let hi = if c.tokens.theme == aether_types::ThemeName::Hearth { c.pal.panel_bg } else { c.tokens.surface_hi };
        assert!(matches!(&c.cmds[0], Cmd::FillRect { radius, color, .. }
            if *radius == c.tokens.corner_radius && *color >> 8 == hi >> 8 && *color & 0xFF >= 0xF2));
        assert!(matches!(&c.cmds[1], Cmd::StrokeRect { .. }) && c.cmds.len() == 2);
    }

    #[test]
    fn transits_reach_their_end_pose_and_finish() {
        let from = Pose::new(0.0, 12.0, 0.0);
        let mut pop = Transit::new((100, 200), from, Pose::REST, Curve::Spring(motion::preset::POP));
        assert_eq!(pop.pose(), from);
        let mut frames = 0;
        let mut peak = 0.0f32;
        loop {
            let (pose, done) = pop.advance(1.0 / 60.0);
            assert!((0.0..=1.0).contains(&pose.alpha));
            peak = peak.max(-pose.dy);
            frames += 1;
            if done {
                assert_eq!(pose, Pose::REST);
                break;
            }
            assert!(frames < 60, "pop settles within a second");
        }
        assert!(peak > 0.0, "pop overshoots past rest");
        assert_eq!(Pose::new(0.4, -5.6, 1.0).at((100, 200)), (100, 194));

        let mut exit = Transit::new((0, 0), Pose::REST, Pose::new(0.0, -6.0, 0.0), Curve::EaseOut(Duration::from_millis(EXIT_MS))).hiding();
        let (mid, done) = exit.advance(0.08);
        assert!(!done && mid.alpha > 0.0 && mid.alpha < 0.5, "ease-out is past half way at half time");
        let (end, done) = exit.advance(0.09);
        assert!(done && end.alpha_u8() == 0 && end.dy == -6.0 && exit.hide_at_end);
    }

    /// Sends one paced frame of `dt` seconds to `hwnd`, as the pacer would post it.
    fn send_frame(hwnd: HWND, dt: f32) {
        let (wp, lp) = pacer::FrameInfo { dt, hz: 60.0, frame: 1 }.pack();
        // SAFETY: same-thread message to our own window.
        unsafe {
            SendMessageW(hwnd, WM_AETHER_FRAME, Some(WPARAM(wp)), Some(LPARAM(lp)));
        }
    }

    #[test]
    fn transit_on_a_live_window_runs_on_paced_frames_and_finishes() {
        let _g = pacer::test_guard();
        let mut win = OverlayWindow::new(OverlayKind::NoActivate);
        win.ensure_created().unwrap();
        assert!(!win.subscribed(), "nothing moves: no subscription");
        win.begin_transit(Transit::new((0, 0), Pose::new(0.0, 4.0, 0.0), Pose::REST, Curve::EaseOut(Duration::from_millis(1))));
        if !motion::enabled() {
            assert!(!win.transit_active() && !win.subscribed());
            return;
        }
        assert!(win.transit_active() && win.pose().alpha < 1.0 && win.subscribed());
        let hwnd = win.hwnd().unwrap();
        send_frame(hwnd, 0.005);
        assert!(!win.transit_active());
        assert_eq!(win.pose(), Pose::REST);
        assert_eq!(win.drain(), [OverlayEvent::TransitDone]);
        assert!(!win.subscribed(), "settled: the subscription is dropped (0 Hz)");
        win.start_frames();
        assert!(win.subscribed());
        send_frame(hwnd, 0.016);
        send_frame(hwnd, 0.016);
        assert_eq!(win.drain(), [OverlayEvent::Frame], "frames coalesce");
        win.set_rate_cap(RateCap::Max(60));
        assert_eq!(win.rate_cap(), RateCap::Max(60));
        win.hide();
        assert!(!win.framing() && !win.subscribed());
    }

    #[test]
    fn spring_transit_settles_on_real_pacer_frames() {
        let _g = pacer::test_guard();
        if !motion::enabled() {
            return;
        }
        let mut win = OverlayWindow::new(OverlayKind::NoActivate);
        let hwnd = win.ensure_created().unwrap();
        win.begin_transit(Transit::new((0, 0), Pose::new(0.0, 12.0, 0.0), Pose::REST, Curve::Spring(motion::preset::POP)));
        let end = std::time::Instant::now() + Duration::from_secs(3);
        let mut frames = 0;
        while win.transit_active() && std::time::Instant::now() < end {
            // SAFETY: pumps this thread's queue for our own window.
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                    frames += u32::from(m.message == WM_AETHER_FRAME);
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!win.transit_active(), "transit finished on paced frames");
        assert!((5..=400).contains(&frames), "{frames}");
        assert!(!win.subscribed());
    }

    #[test]
    fn lparam_points_are_signed() {
        assert_eq!(lparam_point(LPARAM(0xFFFE_FFFF)), (-1, -2));
    }

    #[test]
    fn hidden_window_queues_messages_and_survives_wm_close() {
        let mut win = OverlayWindow::new(OverlayKind::NoActivate);
        let hwnd = win.ensure_created().unwrap();
        assert_eq!(win.ensure_created().unwrap(), hwnd);
        // SAFETY: same-thread messages sent to our own hidden window.
        unsafe {
            SendMessageW(hwnd, WM_CLOSE, None, None);
            assert!(IsWindow(Some(hwnd)).as_bool());
            assert_eq!(win.drain(), [OverlayEvent::Dismiss]);
            drop(win);
            assert!(!IsWindow(Some(hwnd)).as_bool());
        }
    }

    #[test]
    fn clear_thread_gfx_releases_cached_factory_and_recreates_cleanly() {
        let _com = crate::com::ComApartment::sta();
        let g1 = thread_gfx().expect("first thread_gfx");
        let weak = Rc::downgrade(&g1);
        drop(g1);
        assert!(weak.upgrade().is_some(), "cached in THREAD_GFX until cleared");
        clear_thread_gfx();
        assert!(weak.upgrade().is_none(), "released before COM teardown");
        let g2 = thread_gfx().expect("recreated thread_gfx");
        assert!(Rc::strong_count(&g2) >= 2);
        drop(g2);
        clear_thread_gfx();
    }
}
