//! Pure auto-hide + lock policy shared by the Hub, Launcher and Dock (no Win32, borrow-free).
//!
//! Callers translate window events into [`Signal`]s, classify the current foreground window
//! outside any `with_app` borrow into an [`Fg`], and act on the returned [`Verdict`].
//! - Hub / Launcher are focus-based: losing foreground to a foreign or other own window hides.
//! - Dock is pointer-based (never activates): leaving starts a 500 ms timer, a reveal without
//!   the pointer inside starts a 2.5 s timer; the timer fire re-checks the cursor.
//! - Lock: Hub and Launcher lock for the session (cleared by Esc, Close or a hotkey close);
//!   the Dock lock is persisted as `!dock.auto_hide`. `RunExclusive` (Lens, Color Pick) hides
//!   even when locked.

use std::time::{Duration, Instant};

/// Dock: delay between the pointer leaving and hiding.
pub const DOCK_LEAVE_DELAY: Duration = Duration::from_millis(500);
/// Dock: hysteresis (DIP) past the body on its inner side that still counts as "inside", so a
/// pointer grazing the Dock's edge does not start the leave timer.
pub const DOCK_HOLD_DIP: f32 = 16.0;
/// Dock: delay after a reveal when the pointer never entered.
pub const DOCK_SHOWN_DELAY: Duration = Duration::from_millis(2500);
/// Absorbs a drop target activating asynchronously after `DoDragDrop` returns.
pub const DRAG_GRACE: Duration = Duration::from_millis(900);
/// Window in which the first activation of the drop target's root window is ignored.
pub const DROP_TARGET_IGNORE: Duration = Duration::from_secs(2);

/// Which surface a policy instance governs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Kind {
    Hub,
    Launcher,
    Dock,
}

/// Foreground window class relative to the governed surface (HWND identity, not class name).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FgClass {
    /// The surface itself.
    SelfWindow,
    /// The surface's own context menu (`HUB/LAUNCHER/DOCK_MENU_HWND`).
    OwnMenu,
    /// Another window of this process (Settings, Dock, toasts, tooltips).
    OwnOther,
    /// Any other process.
    Foreign,
}

/// Foreground snapshot: class plus `GetAncestor(fg, GA_ROOT)` (0 when unknown).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fg {
    pub class: FgClass,
    pub root: isize,
}

impl Fg {
    pub const SELF: Fg = Fg { class: FgClass::SelfWindow, root: 0 };
    pub const MENU: Fg = Fg { class: FgClass::OwnMenu, root: 0 };
    pub const OWN: Fg = Fg { class: FgClass::OwnOther, root: 0 };

    pub const fn foreign(root: isize) -> Fg {
        Fg { class: FgClass::Foreign, root }
    }
}

/// Events fed into the policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Signal {
    /// The surface became visible.
    Shown,
    /// The surface was hidden (bookkeeping only).
    Hidden,
    /// `WM_ACTIVATE(WA_INACTIVE)` resolved in the posted `WM_APP_DISMISS` handler.
    Deactivated,
    /// `EVENT_SYSTEM_FOREGROUND` (out-of-context hook) resolved in `WM_APP_DISMISS`.
    ForegroundChanged,
    PointerEnter,
    PointerLeave,
    MenuOpened,
    MenuClosed,
    DragStart,
    /// `DoDragDrop` returned; `drop_target` = root HWND under the drop point (0 when none).
    DragEnd { drop_target: isize },
    LockToggled,
    Escape,
    CloseButton,
    /// The surface's own hotkey while it is visible.
    HotkeyToggle,
    /// Lens / Color Pick need the screen: hide even when locked.
    RunExclusive,
    /// Dock auto-hide timer fired; `pointer_inside` = fresh `GetCursorPos` ∈ dock rect.
    Timer { pointer_inside: bool },
}

/// What the caller must do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Stay,
    Hide,
    /// (Re)arm the auto-hide timer for this delay; on fire send [`Signal::Timer`].
    HideAfter(Duration),
    /// Locked but unfocused surface: bring it to the foreground instead of toggling.
    Focus,
}

/// Per-surface auto-hide state.
#[derive(Debug, Clone)]
pub struct AutoHide {
    pub kind: Kind,
    pub locked: bool,
    pub menu_open: bool,
    pub ole_drag: bool,
    pub grace_until: Option<Instant>,
    pub pointer_inside: bool,
    pub leave_at: Option<Instant>,
    /// `(root hwnd, ignore-until)`: first activation of the drop target after a drop.
    pub drop_target_hwnd: Option<(isize, Instant)>,
}

impl AutoHide {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            locked: false,
            menu_open: false,
            ole_drag: false,
            grace_until: None,
            pointer_inside: false,
            leave_at: None,
            drop_target_hwnd: None,
        }
    }

    /// Dock policy whose lock mirrors the persisted `dock.auto_hide` flag.
    pub fn for_dock(auto_hide: bool) -> Self {
        let mut s = Self::new(Kind::Dock);
        s.locked = !auto_hide;
        s
    }

    /// Value to persist as `cfg.dock.auto_hide` (Dock only).
    #[cfg(test)]
    pub fn dock_auto_hide(&self) -> bool {
        !self.locked
    }

    fn in_grace(&self, now: Instant) -> bool {
        self.grace_until.is_some_and(|g| now < g)
    }

    /// Any condition that keeps the surface regardless of focus/pointer.
    pub fn held(&self, now: Instant) -> bool {
        self.locked || self.menu_open || self.ole_drag || self.in_grace(now)
    }

    fn session_lock_clears(&mut self) {
        if self.kind != Kind::Dock {
            self.locked = false;
        }
    }

    fn hide(&mut self) -> Verdict {
        self.leave_at = None;
        Verdict::Hide
    }

    fn hide_after(&mut self, d: Duration, now: Instant) -> Verdict {
        self.leave_at = Some(now + d);
        Verdict::HideAfter(d)
    }

    fn focus_verdict(&mut self, fg: Fg, now: Instant) -> Verdict {
        if self.kind == Kind::Dock {
            return Verdict::Stay;
        }
        if let Some((root, until)) = self.drop_target_hwnd {
            if now >= until {
                self.drop_target_hwnd = None;
            } else if fg.class == FgClass::Foreign && root != 0 && fg.root == root {
                self.drop_target_hwnd = None;
                return Verdict::Stay;
            }
        }
        if self.held(now) {
            return Verdict::Stay;
        }
        match fg.class {
            FgClass::SelfWindow | FgClass::OwnMenu => Verdict::Stay,
            FgClass::OwnOther | FgClass::Foreign => self.hide(),
        }
    }

    fn dock_leave_verdict(&mut self, delay: Duration, now: Instant) -> Verdict {
        if self.pointer_inside || self.held(now) {
            self.leave_at = None;
            return Verdict::Stay;
        }
        self.hide_after(delay, now)
    }

    /// Feed one signal; `fg` is the current foreground snapshot.
    pub fn on(&mut self, s: Signal, fg: Fg, now: Instant) -> Verdict {
        match s {
            Signal::Escape | Signal::CloseButton => {
                self.session_lock_clears();
                self.hide()
            }
            Signal::RunExclusive => self.hide(),
            Signal::HotkeyToggle => {
                if self.kind != Kind::Dock && self.locked && fg.class != FgClass::SelfWindow {
                    Verdict::Focus
                } else {
                    self.session_lock_clears();
                    self.hide()
                }
            }
            Signal::Hidden => {
                self.menu_open = false;
                self.ole_drag = false;
                self.pointer_inside = false;
                self.leave_at = None;
                self.grace_until = None;
                self.drop_target_hwnd = None;
                Verdict::Stay
            }
            Signal::Shown => {
                self.menu_open = false;
                self.ole_drag = false;
                self.leave_at = None;
                match self.kind {
                    Kind::Dock => self.dock_leave_verdict(DOCK_SHOWN_DELAY, now),
                    Kind::Hub | Kind::Launcher => Verdict::Stay,
                }
            }
            Signal::LockToggled => {
                self.locked = !self.locked;
                if self.locked {
                    self.leave_at = None;
                    return Verdict::Stay;
                }
                match self.kind {
                    Kind::Dock => self.dock_leave_verdict(DOCK_LEAVE_DELAY, now),
                    Kind::Hub | Kind::Launcher => self.focus_verdict(fg, now),
                }
            }
            Signal::MenuOpened => {
                self.menu_open = true;
                self.leave_at = None;
                Verdict::Stay
            }
            Signal::MenuClosed => {
                self.menu_open = false;
                match self.kind {
                    Kind::Dock => self.dock_leave_verdict(DOCK_LEAVE_DELAY, now),
                    Kind::Hub | Kind::Launcher => self.focus_verdict(fg, now),
                }
            }
            Signal::DragStart => {
                self.ole_drag = true;
                self.leave_at = None;
                Verdict::Stay
            }
            Signal::DragEnd { drop_target } => {
                self.ole_drag = false;
                self.grace_until = Some(now + DRAG_GRACE);
                self.drop_target_hwnd = (drop_target != 0).then_some((drop_target, now + DROP_TARGET_IGNORE));
                Verdict::Stay
            }
            Signal::Deactivated | Signal::ForegroundChanged => self.focus_verdict(fg, now),
            Signal::PointerEnter => {
                self.pointer_inside = true;
                self.leave_at = None;
                Verdict::Stay
            }
            Signal::PointerLeave => {
                self.pointer_inside = false;
                match self.kind {
                    Kind::Dock => self.dock_leave_verdict(DOCK_LEAVE_DELAY, now),
                    Kind::Hub | Kind::Launcher => Verdict::Stay,
                }
            }
            Signal::Timer { pointer_inside } => {
                if self.kind != Kind::Dock {
                    return Verdict::Stay;
                }
                self.pointer_inside = pointer_inside;
                let Some(at) = self.leave_at else {
                    return Verdict::Stay;
                };
                if pointer_inside || self.held(now) {
                    self.leave_at = None;
                    return Verdict::Stay;
                }
                if now < at {
                    return Verdict::HideAfter(at - now);
                }
                self.hide()
            }
        }
    }
}

/// Rect `(left, top, right, bottom)` in which the pointer keeps an auto-hide Dock: its body grown
/// by `hyst` on the inner side and to the screen edge on the outer side (never past it).
/// `edge` is the Dock's screen edge: 0 = bottom, 1 = left, 2 = right.
pub fn dock_hold_zone(body: (i32, i32, i32, i32), screen: (i32, i32, i32, i32), edge: u8, hyst: i32) -> (i32, i32, i32, i32) {
    let (l, t, r, b) = body;
    let (sl, _st, sr, sb) = screen;
    let h = hyst.max(0);
    match edge {
        1 => (sl.min(l), t, r + h, b),
        2 => (l - h, t, sr.max(r), b),
        _ => (l, t - h, r, sb.max(b)),
    }
}

/// Whether `pt` lies in a hold zone from [`dock_hold_zone`].
pub fn in_zone(pt: (i32, i32), z: (i32, i32, i32, i32)) -> bool {
    pt.0 >= z.0 && pt.0 < z.2 && pt.1 >= z.1 && pt.1 < z.3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_hold_zone_adds_inner_hysteresis_on_every_edge() {
        let screen = (0, 0, 1920, 1080);
        // Bottom body 600..1320 x 1000..1072: 16 px above, down to the screen edge.
        let z = dock_hold_zone((600, 1000, 1320, 1072), screen, 0, 16);
        assert_eq!(z, (600, 984, 1320, 1080));
        assert!(in_zone((700, 990), z) && !in_zone((700, 980), z) && in_zone((700, 1079), z));
        // Left body 8..76: out to x = 0, 16 px to the right.
        let z = dock_hold_zone((8, 300, 76, 800), screen, 1, 16);
        assert_eq!(z, (0, 300, 92, 800));
        assert!(in_zone((0, 500), z) && in_zone((91, 500), z) && !in_zone((92, 500), z));
        // Right body 1844..1912.
        let z = dock_hold_zone((1844, 300, 1912, 800), screen, 2, 16);
        assert_eq!(z, (1828, 300, 1920, 800));
        assert!(!in_zone((1827, 500), z) && in_zone((1919, 500), z));
    }

    const FOREIGN: Fg = Fg::foreign(0x1234);

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn escape_and_close_always_hide_and_clear_session_lock() {
        for kind in [Kind::Hub, Kind::Launcher] {
            for sig in [Signal::Escape, Signal::CloseButton] {
                let mut p = AutoHide::new(kind);
                p.locked = true;
                p.menu_open = true;
                assert_eq!(p.on(sig, Fg::SELF, t0()), Verdict::Hide);
                assert!(!p.locked, "{kind:?} lock is session-only");
            }
        }
        let mut dock = AutoHide::for_dock(false);
        assert_eq!(dock.on(Signal::Escape, Fg::SELF, t0()), Verdict::Hide);
        assert!(dock.locked, "dock lock is persisted, not cleared by Esc");
    }

    #[test]
    fn focus_truth_table_hub_and_launcher() {
        let cases = [
            (FgClass::SelfWindow, Verdict::Stay),
            (FgClass::OwnMenu, Verdict::Stay),
            (FgClass::OwnOther, Verdict::Hide),
            (FgClass::Foreign, Verdict::Hide),
        ];
        for kind in [Kind::Hub, Kind::Launcher] {
            for sig in [Signal::Deactivated, Signal::ForegroundChanged, Signal::MenuClosed] {
                for (class, want) in cases {
                    let mut p = AutoHide::new(kind);
                    let got = p.on(sig, Fg { class, root: 7 }, t0());
                    assert_eq!(got, want, "{kind:?} {sig:?} {class:?}");
                }
            }
        }
    }

    #[test]
    fn holds_block_focus_hide() {
        let now = t0();
        let holds: [fn(&mut AutoHide, Instant); 4] = [
            |p, _| p.locked = true,
            |p, _| p.menu_open = true,
            |p, _| p.ole_drag = true,
            |p, n| p.grace_until = Some(n + Duration::from_millis(100)),
        ];
        for kind in [Kind::Hub, Kind::Launcher] {
            for hold in holds {
                let mut p = AutoHide::new(kind);
                hold(&mut p, now);
                assert_eq!(p.on(Signal::Deactivated, FOREIGN, now), Verdict::Stay);
            }
        }
    }

    #[test]
    fn grace_expires() {
        let now = t0();
        let mut p = AutoHide::new(Kind::Hub);
        assert_eq!(p.on(Signal::DragStart, Fg::SELF, now), Verdict::Stay);
        assert_eq!(p.on(Signal::Deactivated, FOREIGN, now), Verdict::Stay, "mid-drag never hides");
        assert_eq!(p.on(Signal::DragEnd { drop_target: 0 }, Fg::SELF, now), Verdict::Stay);
        assert_eq!(p.on(Signal::Deactivated, FOREIGN, now + Duration::from_millis(500)), Verdict::Stay);
        assert_eq!(p.on(Signal::Deactivated, FOREIGN, now + DRAG_GRACE), Verdict::Hide);
    }

    #[test]
    fn drop_target_first_activation_ignored_once() {
        let now = t0();
        let discord = Fg::foreign(0xD15C);
        let mut p = AutoHide::new(Kind::Hub);
        p.on(Signal::DragStart, Fg::SELF, now);
        p.on(Signal::DragEnd { drop_target: 0xD15C }, Fg::SELF, now);
        let later = now + Duration::from_millis(1200); // past grace, inside 2 s window
        assert_eq!(p.on(Signal::ForegroundChanged, discord, later), Verdict::Stay);
        assert_eq!(p.on(Signal::ForegroundChanged, discord, later), Verdict::Hide, "only the first");
    }

    #[test]
    fn drop_target_ignore_expires_and_other_roots_hide() {
        let now = t0();
        let mut p = AutoHide::new(Kind::Launcher);
        p.on(Signal::DragEnd { drop_target: 0xAA }, Fg::SELF, now);
        let later = now + Duration::from_millis(1000);
        assert_eq!(p.on(Signal::ForegroundChanged, Fg::foreign(0xBB), later), Verdict::Hide);
        let mut q = AutoHide::new(Kind::Hub);
        q.on(Signal::DragEnd { drop_target: 0xAA }, Fg::SELF, now);
        assert_eq!(q.on(Signal::ForegroundChanged, Fg::foreign(0xAA), now + DROP_TARGET_IGNORE), Verdict::Hide);
    }

    #[test]
    fn menu_open_then_close_with_focus_back() {
        let now = t0();
        let mut p = AutoHide::new(Kind::Hub);
        assert_eq!(p.on(Signal::MenuOpened, Fg::MENU, now), Verdict::Stay);
        assert_eq!(p.on(Signal::Deactivated, Fg::MENU, now), Verdict::Stay);
        assert_eq!(p.on(Signal::Deactivated, FOREIGN, now), Verdict::Stay, "menu open holds");
        assert_eq!(p.on(Signal::MenuClosed, Fg::SELF, now), Verdict::Stay);
        assert_eq!(p.on(Signal::MenuClosed, FOREIGN, now), Verdict::Hide);
    }

    #[test]
    fn launcher_lock_and_run_exclusive() {
        let now = t0();
        let mut p = AutoHide::new(Kind::Launcher);
        assert_eq!(p.on(Signal::LockToggled, Fg::SELF, now), Verdict::Stay);
        assert!(p.locked);
        assert_eq!(p.on(Signal::Deactivated, FOREIGN, now), Verdict::Stay);
        assert_eq!(p.on(Signal::RunExclusive, FOREIGN, now), Verdict::Hide);
        assert!(p.locked, "RunExclusive hides without clearing the lock");
    }

    #[test]
    fn hotkey_focuses_locked_unfocused_else_hides_and_unlocks() {
        let now = t0();
        for kind in [Kind::Hub, Kind::Launcher] {
            let mut p = AutoHide::new(kind);
            p.locked = true;
            assert_eq!(p.on(Signal::HotkeyToggle, FOREIGN, now), Verdict::Focus);
            assert!(p.locked);
            assert_eq!(p.on(Signal::HotkeyToggle, Fg::SELF, now), Verdict::Hide);
            assert!(!p.locked);
            let mut q = AutoHide::new(kind);
            assert_eq!(q.on(Signal::HotkeyToggle, FOREIGN, now), Verdict::Hide);
        }
    }

    #[test]
    fn unlock_while_unfocused_hides_hub() {
        let now = t0();
        let mut p = AutoHide::new(Kind::Hub);
        p.locked = true;
        assert_eq!(p.on(Signal::LockToggled, FOREIGN, now), Verdict::Hide);
        let mut q = AutoHide::new(Kind::Hub);
        q.locked = true;
        assert_eq!(q.on(Signal::LockToggled, Fg::SELF, now), Verdict::Stay);
    }

    #[test]
    fn dock_pointer_timers() {
        let now = t0();
        let mut d = AutoHide::for_dock(true);
        assert_eq!(d.on(Signal::Shown, Fg::OWN, now), Verdict::HideAfter(DOCK_SHOWN_DELAY));
        assert_eq!(d.on(Signal::PointerEnter, Fg::OWN, now), Verdict::Stay);
        assert_eq!(d.leave_at, None, "enter cancels");
        assert_eq!(d.on(Signal::PointerLeave, Fg::OWN, now), Verdict::HideAfter(DOCK_LEAVE_DELAY));
        // Early fire re-arms for the remainder.
        let early = now + Duration::from_millis(300);
        assert_eq!(
            d.on(Signal::Timer { pointer_inside: false }, Fg::OWN, early),
            Verdict::HideAfter(Duration::from_millis(200))
        );
        assert_eq!(d.on(Signal::Timer { pointer_inside: false }, Fg::OWN, now + DOCK_LEAVE_DELAY), Verdict::Hide);
    }

    #[test]
    fn dock_timer_rechecks_cursor_and_cancellation() {
        let now = t0();
        let mut d = AutoHide::for_dock(true);
        d.on(Signal::PointerLeave, Fg::OWN, now);
        // Spurious leave (tooltip/menu window): cursor still inside the dock rect.
        assert_eq!(d.on(Signal::Timer { pointer_inside: true }, Fg::OWN, now + DOCK_LEAVE_DELAY), Verdict::Stay);
        assert!(d.pointer_inside);
        // Timer with nothing armed is a no-op.
        assert_eq!(d.on(Signal::Timer { pointer_inside: false }, Fg::OWN, now + DOCK_LEAVE_DELAY), Verdict::Stay);
    }

    #[test]
    fn dock_lock_menu_drag_hold() {
        let now = t0();
        let mut locked = AutoHide::for_dock(false);
        assert!(!locked.dock_auto_hide());
        assert_eq!(locked.on(Signal::Shown, Fg::OWN, now), Verdict::Stay);
        assert_eq!(locked.on(Signal::PointerLeave, Fg::OWN, now), Verdict::Stay);

        let mut d = AutoHide::for_dock(true);
        d.on(Signal::PointerEnter, Fg::OWN, now);
        d.on(Signal::MenuOpened, Fg::MENU, now);
        assert_eq!(d.on(Signal::PointerLeave, Fg::MENU, now), Verdict::Stay, "menu holds dock");
        assert_eq!(d.on(Signal::MenuClosed, FOREIGN, now), Verdict::HideAfter(DOCK_LEAVE_DELAY));
        d.on(Signal::PointerEnter, Fg::OWN, now);
        assert_eq!(d.on(Signal::MenuClosed, FOREIGN, now), Verdict::Stay, "pointer inside after menu");
    }

    #[test]
    fn dock_lock_toggle_persists_and_rearms() {
        let now = t0();
        let mut d = AutoHide::for_dock(true);
        assert_eq!(d.on(Signal::LockToggled, Fg::OWN, now), Verdict::Stay);
        assert!(!d.dock_auto_hide());
        assert_eq!(d.on(Signal::LockToggled, Fg::OWN, now), Verdict::HideAfter(DOCK_LEAVE_DELAY));
        assert!(d.dock_auto_hide());
    }

    #[test]
    fn dock_ignores_focus_signals() {
        let mut d = AutoHide::for_dock(true);
        assert_eq!(d.on(Signal::Deactivated, FOREIGN, t0()), Verdict::Stay);
        assert_eq!(d.on(Signal::ForegroundChanged, FOREIGN, t0()), Verdict::Stay);
    }

    #[test]
    fn hidden_resets_transient_state_keeps_lock() {
        let now = t0();
        let mut p = AutoHide::new(Kind::Hub);
        p.locked = true;
        p.menu_open = true;
        p.ole_drag = true;
        p.pointer_inside = true;
        p.on(Signal::DragEnd { drop_target: 5 }, Fg::SELF, now);
        assert_eq!(p.on(Signal::Hidden, Fg::OWN, now), Verdict::Stay);
        assert!(p.locked && !p.menu_open && !p.ole_drag && !p.pointer_inside);
        assert!(p.grace_until.is_none() && p.drop_target_hwnd.is_none());
    }

    #[test]
    fn pointer_signals_do_not_hide_focus_surfaces() {
        for kind in [Kind::Hub, Kind::Launcher] {
            let mut p = AutoHide::new(kind);
            assert_eq!(p.on(Signal::PointerLeave, FOREIGN, t0()), Verdict::Stay);
            assert_eq!(p.on(Signal::Timer { pointer_inside: false }, FOREIGN, t0()), Verdict::Stay);
            assert_eq!(p.on(Signal::Shown, FOREIGN, t0()), Verdict::Stay);
        }
    }
}
