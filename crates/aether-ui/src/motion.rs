//! Analytic spring motion shared by every surface: [`Spring`], named [`preset`]s, a bounded frame
//! [`Clock`], keyed [`Motion`] tracks and pointer [`Interact`] state.
//!
//! Frame contract: input handlers retarget tracks and subscribe to [`crate::pacer`] only when
//! [`Motion::tick`] reports movement; the `WM_AETHER_FRAME` handler drops its token as soon as
//! `tick` returns `false`, so nothing runs (0 Hz) while everything is settled.

use std::hash::Hash;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use windows::core::BOOL;
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

/// Largest frame step; a stalled thread resumes smoothly instead of jumping.
pub const MAX_DT: f32 = 0.05;
/// Positional tolerance at which a spring lands exactly on its target.
const SETTLE_X: f32 = 0.002;
/// Velocity tolerance at which a spring lands exactly on its target.
const SETTLE_V: f32 = 0.02;
/// Positional tolerance of springs measured in DIPs (selection pills, scrolling, slots): the final
/// snap is at most 0.1 device px at 200%.
pub const PX_EPS: f32 = 0.05;
/// Velocity tolerance of DIP springs, in DIP/s.
pub const PX_V_EPS: f32 = 2.0;

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

pub fn ease_out_cubic(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

static APP_MOTION: AtomicBool = AtomicBool::new(true);

/// App-level switch (`config.animations_enabled`); combined with the OS setting by [`enabled`].
pub fn set_app_enabled(on: bool) {
    APP_MOTION.store(on, Ordering::Relaxed);
}

/// Whether animations may run: the app switch and Windows "Animation effects" are both on.
pub fn enabled() -> bool {
    if !APP_MOTION.load(Ordering::Relaxed) {
        return false;
    }
    let mut on = BOOL(1);
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL into the provided local.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&raw mut on).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_err() || on.as_bool()
}

/// Stiffness/damping pair of a spring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Preset {
    pub omega: f32,
    pub zeta: f32,
}

impl Preset {
    pub const fn new(omega: f32, zeta: f32) -> Self {
        Self { omega, zeta }
    }

    /// A spring resting at `value`.
    pub fn spring(self, value: f32) -> Spring {
        Spring::new(value, self.omega, self.zeta)
    }
}

/// Named motion curves. Underdamped presets overshoot slightly; none oscillates visibly for long.
pub mod preset {
    use super::Preset;

    /// Hover fills and lifts: critically damped, no overshoot.
    pub const HOVER: Preset = Preset::new(28.0, 1.0);
    /// Press squish and its release overshoot.
    pub const PRESS: Preset = Preset::new(42.0, 0.72);
    /// Toggle / segmented thumbs.
    pub const THUMB: Preset = Preset::new(26.0, 0.86);
    /// Window open/close.
    pub const WINDOW: Preset = Preset::new(20.0, 0.80);
    /// Pop-up cards and toasts entering.
    pub const POP: Preset = Preset::new(24.0, 0.62);
    /// Dock stack bounce after an impulse.
    pub const BOUNCE: Preset = Preset::new(26.0, 0.42);
    /// Shared highlight glides and list reflow.
    pub const GLIDE: Preset = Preset::new(30.0, 0.92);

    pub const ALL: [Preset; 7] = [HOVER, PRESS, THUMB, WINDOW, POP, BOUNCE, GLIDE];
}

/// Analytic damped-harmonic oscillator (unconditionally stable, interruptible mid-flight).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    pub x: f32,
    pub v: f32,
    pub target: f32,
    pub omega: f32,
    pub zeta: f32,
    /// Distance from the target at which the spring lands exactly on it (in its own unit).
    pub eps: f32,
    /// Speed below which the spring may land (units per second).
    pub v_eps: f32,
}

impl Default for Spring {
    fn default() -> Self {
        preset::GLIDE.spring(0.0)
    }
}

impl Spring {
    pub fn new(value: f32, omega: f32, zeta: f32) -> Self {
        Self { x: value, v: 0.0, target: value, omega, zeta, eps: SETTLE_X, v_eps: SETTLE_V }
    }

    /// Unit-aware settle tolerances: springs moving DIPs use [`PX_EPS`] / [`PX_V_EPS`] instead of
    /// the unit-range defaults, which would spend ~25 % of a glide on invisible tail frames.
    pub fn with_eps(mut self, eps: f32, v_eps: f32) -> Self {
        if eps.is_finite() && eps > 0.0 {
            self.eps = eps;
        }
        if v_eps.is_finite() && v_eps > 0.0 {
            self.v_eps = v_eps;
        }
        self
    }

    /// [`Self::with_eps`] with the DIP tolerances.
    pub fn px(self) -> Self {
        self.with_eps(PX_EPS, PX_V_EPS)
    }

    /// Liquid Tourbillon morph curve (gentle underdamped settle, ω=22, ζ=0.82).
    pub fn morph(value: f32) -> Self {
        Self::new(value, 22.0, 0.82)
    }

    /// Snappy critically-damped curve (no overshoot, ω=30, ζ=1.0).
    pub fn snappy(value: f32) -> Self {
        Self::new(value, 30.0, 1.0)
    }

    pub fn value(&self) -> f32 {
        self.x
    }

    pub fn set(&mut self, target: f32) {
        self.target = target;
    }

    /// Switches curve without disturbing position or velocity.
    pub fn retune(&mut self, p: Preset) {
        self.omega = p.omega;
        self.zeta = p.zeta;
    }

    pub fn snap(&mut self, value: f32) {
        self.x = value;
        self.target = value;
        self.v = 0.0;
    }

    /// Adds velocity (units per second), e.g. a bounce kick that springs back to the target.
    pub fn impulse(&mut self, v: f32) {
        if v.is_finite() {
            self.v += v;
        }
    }

    pub fn settled(&self) -> bool {
        (self.target - self.x).abs() < self.eps && self.v.abs() < self.v_eps
    }

    /// Advances by `dt` seconds analytically; returns whether still moving.
    pub fn step(&mut self, dt: f32) -> bool {
        let dt = if dt.is_finite() { dt.clamp(0.0, MAX_DT) } else { 0.0 };
        if dt == 0.0 {
            return !self.settled();
        }
        if !(self.x.is_finite() && self.v.is_finite() && self.target.is_finite()) {
            let t = if self.target.is_finite() { self.target } else { 0.0 };
            self.snap(t);
            return false;
        }
        let dx = self.x - self.target;
        let w = self.omega.max(0.1);
        let z = self.zeta.clamp(0.05, 4.0);
        let (next_dx, next_v) = if z < 0.9999 {
            let wd = w * (1.0 - z * z).sqrt();
            let decay = (-z * w * dt).exp();
            let b = (self.v + z * w * dx) / wd;
            let (s, c) = (wd * dt).sin_cos();
            let nx = decay * (dx * c + b * s);
            let nv = decay * ((b * wd - z * w * dx) * c - (dx * wd + z * w * b) * s);
            (nx, nv)
        } else if (z - 1.0).abs() <= 1e-4 {
            let decay = (-w * dt).exp();
            let c2 = self.v + w * dx;
            (decay * (dx + c2 * dt), decay * (c2 - w * (dx + c2 * dt)))
        } else {
            let sq = (z * z - 1.0).sqrt();
            let r1 = -w * (z - sq);
            let r2 = -w * (z + sq);
            let c2 = (self.v - r1 * dx) / (r2 - r1);
            let c1 = dx - c2;
            let e1 = (r1 * dt).exp();
            let e2 = (r2 * dt).exp();
            (c1 * e1 + c2 * e2, c1 * r1 * e1 + c2 * r2 * e2)
        };
        self.x = self.target + next_dx;
        self.v = next_v;
        if self.settled() {
            self.x = self.target;
            self.v = 0.0;
            false
        } else {
            true
        }
    }
}

/// Distance at which an [`Anim`] jumps onto its target so it settles exactly.
pub const APPROACH_SNAP: f32 = 0.004;

/// One frame-rate independent exponential step towards `target` (snaps within [`APPROACH_SNAP`]).
pub fn approach(current: f32, target: f32, dt: f32, rate: f32) -> f32 {
    let next = lerp(current, target, 1.0 - (-rate * dt).exp());
    if (target - next).abs() < APPROACH_SNAP {
        target
    } else {
        next
    }
}

/// A value gliding exponentially towards its target (hover glows, cross-fades).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Anim {
    value: f32,
    target: f32,
}

impl Anim {
    pub fn value(&self) -> f32 {
        self.value
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    pub fn set(&mut self, target: f32) {
        self.target = target;
    }

    /// Jumps to `v` without animating.
    pub fn snap(&mut self, v: f32) {
        *self = Self { value: v, target: v };
    }

    pub fn settled(&self) -> bool {
        self.value == self.target
    }

    /// Advances by `dt` seconds at `rate` (1/s); returns whether it is still moving.
    pub fn step(&mut self, dt: f32, rate: f32) -> bool {
        self.value = approach(self.value, self.target, dt, rate);
        !self.settled()
    }
}

/// Frame clock: seconds since the previous frame, bounded so a stall cannot cause a jump.
#[derive(Debug, Clone, Copy, Default)]
pub struct Clock(Option<Instant>);

impl Clock {
    pub fn tick(&mut self) -> f32 {
        let now = Instant::now();
        let dt = self.0.replace(now).map_or(0.016, |t| (now - t).as_secs_f32());
        dt.clamp(0.001, MAX_DT)
    }

    pub fn stop(&mut self) {
        self.0 = None;
    }

    pub fn running(&self) -> bool {
        self.0.is_some()
    }
}

/// Keyed set of springs for one window. Tracks are created on first use and garbage collected
/// with [`Motion::retain`]; a disabled set snaps every change and never reports movement.
#[derive(Debug, Clone)]
pub struct Motion<K: Copy + Eq + Hash> {
    tracks: Vec<(K, Spring)>,
    clock: Clock,
    pub enabled: bool,
}

impl<K: Copy + Eq + Hash> Default for Motion<K> {
    fn default() -> Self {
        Self { tracks: Vec::new(), clock: Clock::default(), enabled: true }
    }
}

impl<K: Copy + Eq + Hash> Motion<K> {
    pub fn new() -> Self {
        Self::default()
    }

    fn find(&mut self, k: K) -> Option<&mut Spring> {
        self.tracks.iter_mut().find(|(key, _)| *key == k).map(|(_, s)| s)
    }

    /// Retargets `k`; a new track starts resting at `target`.
    pub fn to(&mut self, k: K, target: f32, p: Preset) {
        let enabled = self.enabled;
        match self.find(k) {
            Some(s) => {
                s.retune(p);
                if enabled {
                    s.set(target);
                } else {
                    s.snap(target);
                }
            }
            None => self.tracks.push((k, p.spring(target))),
        }
    }

    /// Retargets `k`, starting a new track at `from` so its first appearance animates.
    pub fn to_from(&mut self, k: K, from: f32, target: f32, p: Preset) {
        if self.find(k).is_none() {
            self.tracks.push((k, p.spring(from)));
        }
        self.to(k, target, p);
    }

    /// Adds velocity to `k` (a new track rests at `0`).
    pub fn kick(&mut self, k: K, v: f32, p: Preset) {
        if !self.enabled {
            return;
        }
        if self.find(k).is_none() {
            self.tracks.push((k, p.spring(0.0)));
        }
        if let Some(s) = self.find(k) {
            s.retune(p);
            s.impulse(v);
        }
    }

    /// Current value of `k`, `0.0` when unknown.
    pub fn get(&self, k: K) -> f32 {
        self.get_or(k, 0.0)
    }

    pub fn get_or(&self, k: K, default: f32) -> f32 {
        self.tracks.iter().find(|(key, _)| *key == k).map_or(default, |(_, s)| s.x)
    }

    pub fn spring(&self, k: K) -> Option<&Spring> {
        self.tracks.iter().find(|(key, _)| *key == k).map(|(_, s)| s)
    }

    /// Advances by wall-clock time; `true` while any track moves. Stops the clock once idle.
    pub fn tick(&mut self) -> bool {
        if !self.enabled || self.is_idle() {
            self.snap_all();
            self.clock.stop();
            return false;
        }
        let dt = self.clock.tick();
        let moving = self.step(dt);
        if !moving {
            self.clock.stop();
        }
        moving
    }

    /// Advances every track by `dt` seconds; `true` while any track moves.
    pub fn step(&mut self, dt: f32) -> bool {
        if !self.enabled {
            self.snap_all();
            return false;
        }
        self.tracks.iter_mut().fold(false, |m, (_, s)| s.step(dt) | m)
    }

    pub fn is_idle(&self) -> bool {
        self.tracks.iter().all(|(_, s)| s.settled())
    }

    /// Jumps every track to its target.
    pub fn snap_all(&mut self) {
        for (_, s) in &mut self.tracks {
            let t = s.target;
            s.snap(t);
        }
    }

    /// Drops tracks of widgets that no longer exist.
    pub fn retain(&mut self, live: impl Fn(&K) -> bool) {
        self.tracks.retain(|(k, _)| live(k));
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }
}

/// Pointer state fed from hit-testing on mouse move / button down / up / leave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interact<K> {
    pub hover: Option<K>,
    pub press: Option<K>,
}

impl<K> Default for Interact<K> {
    fn default() -> Self {
        Self { hover: None, press: None }
    }
}

impl<K: Copy + Eq + Hash> Interact<K> {
    /// Updates the hovered target; returns whether it changed.
    pub fn hover(&mut self, k: Option<K>) -> bool {
        let changed = self.hover != k;
        self.hover = k;
        changed
    }

    pub fn press(&mut self, k: Option<K>) {
        self.press = k;
        if k.is_some() {
            self.hover = k;
        }
    }

    /// Ends a press; returns the target only when released over the pressed one (a click).
    pub fn release(&mut self, over: Option<K>) -> Option<K> {
        let pressed = self.press.take();
        self.hover = over;
        pressed.filter(|p| Some(*p) == over)
    }

    pub fn leave(&mut self) {
        self.hover = None;
        self.press = None;
    }

    /// `(hover, press)` targets in `[0, 1]` for `k`.
    pub fn targets(&self, k: K) -> (f32, f32) {
        let pressed = self.press == Some(k);
        (f32::from(u8::from(self.hover == Some(k) || pressed)), f32::from(u8::from(pressed)))
    }

    /// Retargets hover (`HOVER`) and press (`PRESS`) tracks of every key in `keys`.
    pub fn drive<C: Copy + Eq + Hash>(
        &self,
        motion: &mut Motion<(K, C)>,
        keys: impl IntoIterator<Item = K>,
        hover_ch: C,
        press_ch: C,
    ) {
        for k in keys {
            let (h, p) = self.targets(k);
            motion.to((k, hover_ch), h, preset::HOVER);
            motion.to((k, press_ch), p, preset::PRESS);
        }
    }
}

// ---- v5 motion vocabulary -------------------------------------------------------------------
//
// Every primitive is analytic (exact for any frame rate), interruptible (retargeting keeps
// position and velocity) and has an `animate` switch: with it off, changes snap and `step`
// reports no movement, so a disabled surface schedules 0 frames.

/// Extra v5 curves (kept out of [`preset::ALL`], whose length is part of the frozen contract).
pub mod preset_v5 {
    use super::Preset;

    /// Smooth scrolling: critically damped, so wheel-notch spam is monotonic.
    pub const SCROLL: Preset = Preset::new(24.0, 1.0);
    /// Reveal opacity: critically damped, never flickers past 0 / 1.
    pub const FADE: Preset = Preset::new(26.0, 1.0);
}

/// Largest positional overshoot of a surface reveal, in DIPs.
pub const REVEAL_MAX_OVERSHOOT_DIP: f32 = 1.0;
/// Fade-through duration in seconds.
pub const FADE_THROUGH_SECS: f32 = 0.12;
/// Fade-through rise of the incoming content, in DIPs.
pub const FADE_THROUGH_RISE_DIP: f32 = 6.0;
/// Share of a fade-through spent fading the old content out.
const FADE_OUT_SHARE: f32 = 0.35;
/// `|wheel delta|` of one mouse-wheel notch; smaller deltas come from precision touchpads.
pub const WHEEL_DELTA: i32 = 120;
/// Touchpad inertia decay rate (1/s).
pub const FLING_DECAY: f32 = 6.0;
/// Inertia below this speed (DIP/s) stops.
const FLING_MIN_V: f32 = 5.0;
/// Largest rubber-band overscroll, in DIPs.
pub const OVERSCROLL_MAX_DIP: f32 = 24.0;

impl Spring {
    /// Spring described like a design tool: `response` = seconds per undamped period, `damping` =
    /// damping ratio (`1.0` = no overshoot).
    pub fn with_response(value: f32, response: f32, damping: f32) -> Self {
        let omega = std::f32::consts::TAU / response.max(0.01);
        Self::new(value, omega, damping.clamp(0.05, 4.0))
    }

    /// Retargets, or jumps there when `animate` is off.
    fn go(&mut self, target: f32, animate: bool) {
        if animate {
            self.set(target);
        } else {
            self.snap(target);
        }
    }

    /// Steps, or snaps to the target when `animate` is off; returns whether still moving.
    fn advance(&mut self, dt: f32, animate: bool) -> bool {
        if animate {
            self.step(dt)
        } else {
            let t = self.target;
            self.snap(t);
            false
        }
    }
}

/// Window open/close: position progress (`WINDOW`) and opacity (critically damped) only, never
/// a root scale. Re-opening mid-close continues from the current position and velocity.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceReveal {
    pos: Spring,
    fade: Spring,
    animate: bool,
}

impl Default for SurfaceReveal {
    fn default() -> Self {
        Self { pos: preset::WINDOW.spring(0.0), fade: preset_v5::FADE.spring(0.0), animate: true }
    }
}

impl SurfaceReveal {
    pub fn show(&mut self) {
        self.pos.retune(preset::WINDOW);
        self.pos.go(1.0, self.animate);
        self.fade.go(1.0, self.animate);
    }

    pub fn hide(&mut self) {
        // Critically damped on exit so position and opacity settle together without leaving an
        // invisible `WS_VISIBLE` tail or ghost shadow frame.
        self.pos.retune(preset_v5::FADE);
        self.pos.go(0.0, self.animate);
        self.fade.go(0.0, self.animate);
    }

    /// Jumps to the end state (animations off).
    pub fn snap(&mut self, shown: bool) {
        let v = f32::from(u8::from(shown));
        self.pos.snap(v);
        self.fade.snap(v);
    }

    /// Motion on/off (`motion::enabled()`); turning it off snaps to the current targets.
    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.step(0.0);
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.pos.advance(dt, self.animate);
        self.fade.advance(dt, self.animate) | a
    }

    /// Position progress `0..=1`.
    pub fn progress(&self) -> f32 {
        self.pos.value().clamp(0.0, 1.0)
    }

    /// Window opacity `0..=1`.
    pub fn opacity(&self) -> f32 {
        self.fade.value().clamp(0.0, 1.0)
    }

    /// Window alpha for `UpdateLayeredWindowIndirect`.
    pub fn alpha(&self) -> u8 {
        (self.opacity() * 255.0).round() as u8
    }

    /// Slide offset in DIPs for a reveal travelling `travel` DIPs; overshoot past rest is held to
    /// [`REVEAL_MAX_OVERSHOOT_DIP`].
    pub fn offset(&self, travel: f32) -> f32 {
        let off = (1.0 - self.pos.value()) * travel;
        if self.pos.value() > 1.0 {
            off.clamp(-REVEAL_MAX_OVERSHOOT_DIP, REVEAL_MAX_OVERSHOOT_DIP)
        } else {
            off
        }
    }

    /// Position-progress velocity (per second).
    pub fn velocity(&self) -> f32 {
        self.pos.v
    }

    pub fn is_shown(&self) -> bool {
        self.pos.target == 1.0
    }

    pub fn is_hidden(&self) -> bool {
        self.pos.target == 0.0 && self.pos.settled() && self.fade.settled()
    }

    pub fn is_moving(&self) -> bool {
        !(self.pos.settled() && self.fade.settled())
    }
}

/// Shared selection highlight gliding (`GLIDE`) between rows / tabs. Rects are in content space
/// (before scrolling), so scrolling never makes the pill glide; map with [`Self::rect_at`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SelectionPill {
    x: Spring,
    y: Spring,
    w: Spring,
    h: Spring,
    placed: bool,
    animate: bool,
}

impl Default for SelectionPill {
    fn default() -> Self {
        let s = preset::GLIDE.spring(0.0).px();
        Self { x: s, y: s, w: s, h: s, placed: false, animate: true }
    }
}

impl SelectionPill {
    fn springs(&mut self) -> [&mut Spring; 4] {
        [&mut self.x, &mut self.y, &mut self.w, &mut self.h]
    }

    /// Glides to `r`; the first placement snaps.
    pub fn to(&mut self, r: crate::scene::Rect) {
        if !self.placed || !self.animate {
            return self.snap(r);
        }
        for (s, v) in self.springs().into_iter().zip([r.x, r.y, r.w, r.h]) {
            s.retune(preset::GLIDE);
            s.set(v);
        }
    }

    pub fn snap(&mut self, r: crate::scene::Rect) {
        for (s, v) in self.springs().into_iter().zip([r.x, r.y, r.w, r.h]) {
            s.retune(preset::GLIDE);
            s.snap(v);
        }
        self.placed = true;
    }

    /// Forgets the placement, so the next [`Self::to`] snaps (e.g. the list was replaced).
    pub fn clear(&mut self) {
        self.placed = false;
    }

    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.step(0.0);
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let animate = self.animate;
        self.springs().into_iter().fold(false, |m, s| s.advance(dt, animate) | m)
    }

    pub fn is_moving(&self) -> bool {
        ![self.x, self.y, self.w, self.h].iter().all(Spring::settled)
    }

    /// Current rect in content space, `None` before the first placement.
    pub fn rect(&self) -> Option<crate::scene::Rect> {
        self.placed.then(|| crate::scene::Rect::new(self.x.value(), self.y.value(), self.w.value(), self.h.value()))
    }

    /// Current rect in view space for a list scrolled by `(scroll_x, scroll_y)`.
    pub fn rect_at(&self, (scroll_x, scroll_y): (f32, f32)) -> Option<crate::scene::Rect> {
        self.rect().map(|r| crate::scene::Rect::new(r.x - scroll_x, r.y - scroll_y, r.w, r.h))
    }
}

/// Wheel / keyboard scrolling: a critically damped glide (`ω = 24, ζ = 1`) to a clamped target,
/// monotonic under notch spam; precision-touchpad deltas move 1:1 without a glide.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothScroll {
    spring: Spring,
    max: f32,
    animate: bool,
    /// Touchpad inertia velocity (DIP/s, positive = towards `max`).
    inertia: f32,
    /// Rubber-band displacement past an edge (DIPs, clamped to [`OVERSCROLL_MAX_DIP`]).
    over: Spring,
}

impl Default for SmoothScroll {
    fn default() -> Self {
        Self {
            spring: preset_v5::SCROLL.spring(0.0).px(),
            max: 0.0,
            animate: true,
            inertia: 0.0,
            over: preset::GLIDE.spring(0.0).px(),
        }
    }
}

impl SmoothScroll {
    pub fn set_max(&mut self, max: f32) {
        self.max = if max.is_finite() { max.max(0.0) } else { 0.0 };
        let t = self.spring.target.clamp(0.0, self.max);
        self.spring.go(t, self.animate);
    }

    pub fn max(&self) -> f32 {
        self.max
    }

    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.step(0.0);
        }
    }

    /// Glides the target by `delta` (accumulating with a glide in flight).
    pub fn scroll_by(&mut self, delta: f32) {
        if !delta.is_finite() {
            return;
        }
        self.inertia = 0.0;
        let t = (self.spring.target + delta).clamp(0.0, self.max);
        self.spring.retune(preset_v5::SCROLL);
        self.spring.go(t, self.animate);
    }

    pub fn scroll_to(&mut self, offset: f32) {
        if !offset.is_finite() {
            return;
        }
        self.inertia = 0.0;
        self.spring.retune(preset_v5::SCROLL);
        self.spring.go(offset.clamp(0.0, self.max), self.animate);
    }

    /// Jumps to `offset` (clamped) without gliding.
    pub fn jump_to(&mut self, offset: f32) {
        let o = if offset.is_finite() { offset.clamp(0.0, self.max) } else { 0.0 };
        self.inertia = 0.0;
        self.spring.snap(o);
    }

    /// Lifts the finger off a precision touchpad at `v` DIP/s (positive = towards `max`): the list
    /// keeps moving with exponential decay ([`FLING_DECAY`]/s); running into an edge turns the
    /// remaining speed into a rubber band of at most [`OVERSCROLL_MAX_DIP`] that glides back.
    pub fn fling(&mut self, v_dip_s: f32) {
        if !v_dip_s.is_finite() || v_dip_s.abs() < FLING_MIN_V {
            return;
        }
        if !self.animate {
            let at = self.offset() + v_dip_s / FLING_DECAY;
            return self.jump_to(at);
        }
        let at = self.offset();
        self.spring.snap(at);
        self.inertia = v_dip_s;
    }

    /// Rubber-band displacement in DIPs (negative past the top, positive past `max`); content
    /// moves by it visually only, layout never changes.
    pub fn overscroll(&self) -> f32 {
        self.over.value().clamp(-OVERSCROLL_MAX_DIP, OVERSCROLL_MAX_DIP)
    }

    /// `WM_MOUSEWHEEL` delta (`+120` = one notch up). Whole notches glide `notch_px` each;
    /// precision-touchpad deltas (`|delta| < 120`) move 1:1 from what is on screen.
    pub fn wheel(&mut self, delta: i32, notch_px: f32) {
        if delta == 0 {
            return;
        }
        let d = -(delta as f32 / WHEEL_DELTA as f32) * notch_px;
        if delta.abs() < WHEEL_DELTA {
            let at = self.offset();
            self.jump_to(at + d);
        } else {
            self.scroll_by(d);
        }
    }

    /// Scrolls the least distance that shows content `top..bottom` in a `view_h` viewport, with
    /// `margin` of breathing room; returns whether the target changed.
    pub fn ensure_visible(&mut self, top: f32, bottom: f32, view_h: f32, margin: f32) -> bool {
        let t = self.spring.target;
        let want = if top - margin < t {
            top - margin
        } else if bottom + margin > t + view_h {
            (bottom + margin - view_h).min(top - margin)
        } else {
            return false;
        };
        let want = want.clamp(0.0, self.max);
        if (want - t).abs() < 0.5 {
            return false;
        }
        self.scroll_to(want);
        true
    }

    pub fn step(&mut self, dt: f32) -> bool {
        if !self.animate {
            self.inertia = 0.0;
            self.over.snap(0.0);
            return self.spring.advance(dt, false);
        }
        let dt = if dt.is_finite() { dt.clamp(0.0, MAX_DT) } else { 0.0 };
        if self.inertia != 0.0 && dt > 0.0 {
            // Exact integral of v·e^(-k·t) over the step.
            let decay = (-FLING_DECAY * dt).exp();
            let next = self.spring.x + self.inertia * (1.0 - decay) / FLING_DECAY;
            let v = self.inertia * decay;
            let clamped = next.clamp(0.0, self.max);
            self.spring.snap(clamped);
            if next != clamped {
                // Hit an edge: the remaining speed stretches the band, which glides back.
                self.over.impulse(v);
                self.inertia = 0.0;
            } else {
                self.inertia = if v.abs() < FLING_MIN_V { 0.0 } else { v };
            }
        }
        let over = self.over.step(dt);
        // The band never stretches past its limit: stop outward motion there.
        if self.over.x > OVERSCROLL_MAX_DIP {
            (self.over.x, self.over.v) = (OVERSCROLL_MAX_DIP, self.over.v.min(0.0));
        } else if self.over.x < -OVERSCROLL_MAX_DIP {
            (self.over.x, self.over.v) = (-OVERSCROLL_MAX_DIP, self.over.v.max(0.0));
        }
        let glide = self.spring.advance(dt, true);
        glide | over | (self.inertia != 0.0)
    }

    pub fn offset(&self) -> f32 {
        self.spring.value().clamp(0.0, self.max)
    }

    pub fn target(&self) -> f32 {
        self.spring.target
    }

    pub fn is_moving(&self) -> bool {
        !self.spring.settled() || self.inertia != 0.0 || !self.over.settled()
    }
}

/// Toggle switch: thumb travel `0..=1` (`THUMB`) and press squish `0..=1` (`PRESS`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToggleThumb {
    spring: Spring,
    press: Spring,
    animate: bool,
}

impl ToggleThumb {
    pub fn new(on: bool) -> Self {
        Self { spring: preset::THUMB.spring(f32::from(u8::from(on))), press: preset::PRESS.spring(0.0), animate: true }
    }

    pub fn set(&mut self, on: bool) {
        self.spring.go(f32::from(u8::from(on)), self.animate);
    }

    /// Pointer down / up on the switch.
    pub fn press(&mut self, down: bool) {
        self.press.go(f32::from(u8::from(down)), self.animate);
    }

    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.step(0.0);
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.spring.advance(dt, self.animate);
        self.press.advance(dt, self.animate) | a
    }

    /// Thumb travel `0..=1` (may overshoot slightly while settling).
    pub fn t(&self) -> f32 {
        self.spring.value()
    }

    /// Press squish `0..=1`.
    pub fn pressed(&self) -> f32 {
        self.press.value().clamp(0.0, 1.0)
    }

    pub fn is_on(&self) -> bool {
        self.spring.target >= 0.5
    }
}

impl Default for ToggleThumb {
    fn default() -> Self {
        Self::new(false)
    }
}

/// Content replacement: the old content fades out over the first 35% of 120 ms, then the new
/// content fades in while rising 6 DIP into place.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FadeThrough {
    elapsed: f32,
    animate: bool,
}

impl Default for FadeThrough {
    fn default() -> Self {
        Self { elapsed: FADE_THROUGH_SECS, animate: true }
    }
}

impl FadeThrough {
    /// Restarts the transition from the old content.
    pub fn start(&mut self) {
        self.elapsed = if self.animate { 0.0 } else { FADE_THROUGH_SECS };
    }

    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.elapsed = FADE_THROUGH_SECS;
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        if !self.animate || self.elapsed >= FADE_THROUGH_SECS {
            self.elapsed = FADE_THROUGH_SECS;
            return false;
        }
        let dt = if dt.is_finite() { dt.clamp(0.0, MAX_DT) } else { MAX_DT };
        self.elapsed = (self.elapsed + dt).min(FADE_THROUGH_SECS);
        self.elapsed < FADE_THROUGH_SECS
    }

    fn progress(&self) -> f32 {
        (self.elapsed / FADE_THROUGH_SECS).clamp(0.0, 1.0)
    }

    /// Opacity of the outgoing content.
    pub fn out_alpha(&self) -> f32 {
        1.0 - ease_out_cubic(self.progress() / FADE_OUT_SHARE)
    }

    /// Opacity of the incoming content.
    pub fn in_alpha(&self) -> f32 {
        ease_out_cubic((self.progress() - FADE_OUT_SHARE) / (1.0 - FADE_OUT_SHARE))
    }

    /// Downward offset of the incoming content in DIPs (`6 -> 0`).
    pub fn in_offset(&self) -> f32 {
        (1.0 - self.in_alpha()) * FADE_THROUGH_RISE_DIP
    }

    pub fn is_moving(&self) -> bool {
        self.elapsed < FADE_THROUGH_SECS
    }
}

/// Per-key slot positions for list / dock reflow: new keys appear in place, moved keys glide.
#[derive(Debug, Clone)]
pub struct SlotSprings<K: Copy + Eq + Hash> {
    slots: Vec<(K, Spring)>,
    animate: bool,
}

impl<K: Copy + Eq + Hash> Default for SlotSprings<K> {
    fn default() -> Self {
        Self { slots: Vec::new(), animate: true }
    }
}

impl<K: Copy + Eq + Hash> SlotSprings<K> {
    /// Targets `k` at `pos`; a new key starts resting there.
    pub fn place(&mut self, k: K, pos: f32) {
        let animate = self.animate;
        match self.slots.iter_mut().find(|(key, _)| *key == k) {
            Some((_, s)) => s.go(pos, animate),
            None => self.slots.push((k, preset::GLIDE.spring(pos).px())),
        }
    }

    /// Jumps `k` to `pos` (e.g. the dragged tile follows the pointer 1:1).
    pub fn snap(&mut self, k: K, pos: f32) {
        match self.slots.iter_mut().find(|(key, _)| *key == k) {
            Some((_, s)) => s.snap(pos),
            None => self.slots.push((k, preset::GLIDE.spring(pos).px())),
        }
    }

    pub fn get(&self, k: K) -> Option<f32> {
        self.slots.iter().find(|(key, _)| *key == k).map(|(_, s)| s.value())
    }

    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.step(0.0);
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let animate = self.animate;
        self.slots.iter_mut().fold(false, |m, (_, s)| s.advance(dt, animate) | m)
    }

    pub fn is_moving(&self) -> bool {
        !self.slots.iter().all(|(_, s)| s.settled())
    }

    pub fn retain(&mut self, live: impl Fn(&K) -> bool) {
        self.slots.retain(|(k, _)| live(k));
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

// ---- v5.1 motion primitives -----------------------------------------------------------------

/// Pointer-tracking curve of [`ValueSpring`]: critically damped and quick (ω≈40).
pub const VALUE_TRACK: Preset = Preset::new(40.0, 1.0);
/// Smallest press scale [`PressFeedback`] applies (fills and icons only, never text).
pub const PRESS_MIN_SCALE: f32 = 0.96;
/// Per-index delay of a [`Stagger`] and the index after which it stops growing.
pub const STAGGER_STEP_SECS: f32 = 0.018;
pub const STAGGER_MAX_INDEX: usize = 6;
/// Reveal time of one staggered item, and its rise in DIPs.
pub const STAGGER_ITEM_SECS: f32 = 0.18;
pub const STAGGER_RISE_DIP: f32 = 4.0;

/// One shared hover backdrop gliding between hit rects (`GLIDE`) with its own alpha (`HOVER`):
/// fades in where hover starts, glides from item to item, fades out in place on leave. Retarget
/// only on a hit-key change ([`Self::retarget`] ignores repeats), so `WM_MOUSEMOVE` floods never
/// restart motion. While [`Self::live`], draw it with `Canvas::fill_live`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoverBackdrop<K: Copy + Eq = u32> {
    pill: SelectionPill,
    alpha: Spring,
    key: Option<K>,
    animate: bool,
}

impl<K: Copy + Eq> Default for HoverBackdrop<K> {
    fn default() -> Self {
        Self { pill: SelectionPill::default(), alpha: preset::HOVER.spring(0.0), key: None, animate: true }
    }
}

impl<K: Copy + Eq> HoverBackdrop<K> {
    /// Hover moved to `key` at `rect` (`None` = left). Returns whether anything was retargeted.
    pub fn retarget(&mut self, key: Option<K>, rect: Option<crate::scene::Rect>) -> bool {
        if key == self.key {
            return false;
        }
        self.key = key;
        match (key, rect) {
            (Some(_), Some(r)) => {
                if self.alpha.value() <= 0.01 && self.alpha.target <= 0.0 {
                    // Appearing: start where the pointer is instead of gliding in from the last spot.
                    self.pill.snap(r);
                } else {
                    self.pill.to(r);
                }
                self.alpha.go(1.0, self.animate);
            }
            _ => {
                self.key = None;
                self.alpha.go(0.0, self.animate);
            }
        }
        true
    }

    /// The hovered item moved (layout change) without a key change: follow it.
    pub fn follow(&mut self, rect: crate::scene::Rect) {
        if self.key.is_some() {
            self.pill.to(rect);
        }
    }

    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        self.pill.set_animate(on);
        if !on {
            self.alpha.advance(0.0, false);
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.pill.step(dt);
        self.alpha.advance(dt, self.animate) | a
    }

    /// Current rect, `None` while fully faded out.
    pub fn rect(&self) -> Option<crate::scene::Rect> {
        self.pill.rect().filter(|_| self.alpha() > 0.0)
    }

    pub fn alpha(&self) -> f32 {
        self.alpha.value().clamp(0.0, 1.0)
    }

    pub fn key(&self) -> Option<K> {
        self.key
    }

    /// The rect's size is animating (draw with live geometry).
    pub fn live(&self) -> bool {
        self.pill.is_moving()
    }

    pub fn is_moving(&self) -> bool {
        self.pill.is_moving() || !self.alpha.settled()
    }
}

/// Per-key press feedback: a `PRESS` spring per pressed key driving a fill tint `0..=1` and a
/// scale of at least [`PRESS_MIN_SCALE`] for fills and icons (never text). Released keys are
/// dropped once they settle, so the set never grows.
#[derive(Debug, Clone, PartialEq)]
pub struct PressFeedback<K: Copy + Eq> {
    tracks: Vec<(K, Spring)>,
    animate: bool,
}

impl<K: Copy + Eq> Default for PressFeedback<K> {
    fn default() -> Self {
        Self { tracks: Vec::new(), animate: true }
    }
}

impl<K: Copy + Eq> PressFeedback<K> {
    fn find(&mut self, k: K) -> Option<&mut Spring> {
        self.tracks.iter_mut().find(|(key, _)| *key == k).map(|(_, s)| s)
    }

    pub fn press(&mut self, k: K) {
        let animate = self.animate;
        match self.find(k) {
            Some(s) => s.go(1.0, animate),
            None => {
                let mut s = preset::PRESS.spring(0.0);
                s.go(1.0, animate);
                self.tracks.push((k, s));
            }
        }
    }

    pub fn release(&mut self, k: K) {
        let animate = self.animate;
        if let Some(s) = self.find(k) {
            s.go(0.0, animate);
        }
    }

    pub fn release_all(&mut self) {
        let animate = self.animate;
        for (_, s) in &mut self.tracks {
            s.go(0.0, animate);
        }
    }

    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.step(0.0);
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let animate = self.animate;
        let moving = self.tracks.iter_mut().fold(false, |m, (_, s)| s.advance(dt, animate) | m);
        self.tracks.retain(|(_, s)| !(s.target == 0.0 && s.settled()));
        moving
    }

    /// Fill tint `0..=1` of `k`.
    pub fn tint(&self, k: K) -> f32 {
        self.tracks.iter().find(|(key, _)| *key == k).map_or(0.0, |(_, s)| s.value().clamp(0.0, 1.0))
    }

    /// Scale of `k`'s fill / icon, in `[PRESS_MIN_SCALE, 1]`.
    pub fn scale(&self, k: K) -> f32 {
        1.0 - (1.0 - PRESS_MIN_SCALE) * self.tint(k)
    }

    pub fn is_moving(&self) -> bool {
        self.tracks.iter().any(|(_, s)| !s.settled())
    }

    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }
}

/// Drawn value of a slider: follows the pointer quickly ([`VALUE_TRACK`]) while dragged and
/// glides (`GLIDE`) to external changes (worker updates, wheel). The value written to the system
/// stays immediate; only the drawn fill springs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueSpring {
    spring: Spring,
    tracking: bool,
    animate: bool,
}

impl ValueSpring {
    pub fn new(value: f32) -> Self {
        Self { spring: preset::GLIDE.spring(value), tracking: false, animate: true }
    }

    /// Custom settle tolerances (e.g. [`PX_EPS`] for DIP values).
    pub fn with_eps(mut self, eps: f32, v_eps: f32) -> Self {
        self.spring = self.spring.with_eps(eps, v_eps);
        self
    }

    /// A change from outside (ignored while the pointer drags, so they never fight).
    pub fn set_external(&mut self, v: f32) {
        if self.tracking || !v.is_finite() {
            return;
        }
        self.spring.retune(preset::GLIDE);
        self.spring.go(v, self.animate);
    }

    /// Pointer drag at `v`.
    pub fn track(&mut self, v: f32) {
        if !v.is_finite() {
            return;
        }
        self.tracking = true;
        self.spring.retune(VALUE_TRACK);
        self.spring.go(v, self.animate);
    }

    /// Pointer released.
    pub fn end_track(&mut self) {
        self.tracking = false;
    }

    pub fn snap(&mut self, v: f32) {
        if v.is_finite() {
            self.spring.snap(v);
        }
    }

    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.step(0.0);
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.spring.advance(dt, self.animate)
    }

    /// Value to draw.
    pub fn drawn(&self) -> f32 {
        self.spring.value()
    }

    pub fn target(&self) -> f32 {
        self.spring.target
    }

    pub fn is_tracking(&self) -> bool {
        self.tracking
    }

    pub fn is_moving(&self) -> bool {
        !self.spring.settled()
    }
}

/// Reusable content replacement: a snapshot of the outgoing commands fades out, then the new
/// content fades in rising [`FADE_THROUGH_RISE_DIP`] ([`FadeThrough`] timing). Heights snap at the
/// midpoint ([`Self::past_midpoint`]); nothing scales.
#[derive(Debug, Clone, Default)]
pub struct ContentSwap {
    fade: FadeThrough,
    old: Vec<crate::scene::Cmd>,
}

impl ContentSwap {
    /// Starts a swap away from `old` (the previous frame's content commands).
    pub fn begin(&mut self, old: Vec<crate::scene::Cmd>) {
        self.fade.start();
        self.old = if self.fade.is_moving() { old } else { Vec::new() };
    }

    pub fn set_animate(&mut self, on: bool) {
        self.fade.set_animate(on);
        if !on {
            self.old = Vec::new();
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        let moving = self.fade.step(dt);
        if !moving {
            self.old = Vec::new();
        }
        moving
    }

    pub fn alpha_old(&self) -> f32 {
        self.fade.out_alpha()
    }

    pub fn alpha_new(&self) -> f32 {
        self.fade.in_alpha()
    }

    /// Downward offset of the new content in DIPs (`6 -> 0`).
    pub fn rise(&self) -> f32 {
        self.fade.in_offset()
    }

    /// The old content is gone: container heights may snap to the new content now.
    pub fn past_midpoint(&self) -> bool {
        self.alpha_old() <= 0.0
    }

    pub fn is_moving(&self) -> bool {
        self.fade.is_moving()
    }

    /// Draws the swap into `c`: the faded snapshot, then `new` faded and risen inside `area`.
    pub fn draw<A, R>(&self, c: &mut crate::scene::Canvas<A>, area: crate::scene::Rect, new: impl FnOnce(&mut crate::scene::Canvas<A>) -> R) -> R {
        if !self.is_moving() {
            return new(c);
        }
        let a = self.alpha_old();
        if a > 0.0 && !self.old.is_empty() {
            let mut old = self.old.clone();
            crate::scene::fade(&mut old, a);
            c.cmds.extend(old);
        }
        let (alpha, rise) = (self.alpha_new(), self.rise());
        c.with_opacity(alpha, |c| c.with_transform(area, 1.0, (0.0, rise), new))
    }
}

/// Open stagger: item `i` starts `min(i, 6) × 18 ms` late and fades in rising 4 DIP. Alpha and
/// position only.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stagger {
    elapsed: f32,
    animate: bool,
}

impl Default for Stagger {
    fn default() -> Self {
        Self { elapsed: Self::total(), animate: true }
    }
}

impl Stagger {
    fn total() -> f32 {
        STAGGER_MAX_INDEX as f32 * STAGGER_STEP_SECS + STAGGER_ITEM_SECS
    }

    /// Start delay of item `i`, in seconds.
    pub fn delay(i: usize) -> f32 {
        i.min(STAGGER_MAX_INDEX) as f32 * STAGGER_STEP_SECS
    }

    pub fn start(&mut self) {
        self.elapsed = if self.animate { 0.0 } else { Self::total() };
    }

    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.elapsed = Self::total();
        }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        if !self.animate || !self.is_moving() {
            self.elapsed = Self::total();
            return false;
        }
        let dt = if dt.is_finite() { dt.clamp(0.0, MAX_DT) } else { MAX_DT };
        self.elapsed = (self.elapsed + dt).min(Self::total());
        self.is_moving()
    }

    fn progress(&self, i: usize) -> f32 {
        ease_out_cubic((self.elapsed - Self::delay(i)) / STAGGER_ITEM_SECS)
    }

    /// Opacity of item `i`.
    pub fn alpha(&self, i: usize) -> f32 {
        self.progress(i)
    }

    /// Downward offset of item `i` in DIPs (`4 -> 0`).
    pub fn rise(&self, i: usize) -> f32 {
        (1.0 - self.progress(i)) * STAGGER_RISE_DIP
    }

    pub fn is_moving(&self) -> bool {
        self.elapsed < Self::total()
    }
}

/// Fling velocity from the last precision-touchpad deltas (DIP/s; positive = towards `max`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FlingTracker {
    /// `(seconds since the previous sample, delta in DIPs)`, newest last.
    samples: [(f32, f32); 3],
    len: usize,
}

impl FlingTracker {
    /// Samples older than this break the gesture.
    const GAP_SECS: f32 = 0.1;

    /// A precision delta of `delta_dip` arriving `dt` seconds after the previous one.
    pub fn push(&mut self, dt: f32, delta_dip: f32) {
        if !(dt.is_finite() && delta_dip.is_finite()) || dt > Self::GAP_SECS {
            self.len = 0;
        }
        self.samples.rotate_left(1);
        self.samples[2] = (dt.clamp(0.001, Self::GAP_SECS), delta_dip);
        self.len = (self.len + 1).min(3);
    }

    pub fn reset(&mut self) {
        self.len = 0;
    }

    /// Mean velocity of the gesture's last samples (0 without at least two).
    pub fn velocity(&self) -> f32 {
        if self.len < 2 {
            return 0.0;
        }
        let tail = &self.samples[3 - self.len..];
        let (t, d) = tail.iter().fold((0.0, 0.0), |(t, d), (dt, dd)| (t + dt, d + dd));
        if t > 0.0 { d / t } else { 0.0 }
    }
}

#[cfg(test)]
mod v5_tests {
    use super::*;
    use crate::scene::Rect;

    const DT: f32 = 1.0 / 60.0;

    fn run(mut f: impl FnMut(f32) -> bool) -> usize {
        let mut n = 0;
        while f(DT) {
            n += 1;
            assert!(n < 120, "settles within 2s");
        }
        n
    }

    #[test]
    fn v5_primitives_settle_on_their_targets() {
        let s = Spring::with_response(0.0, 0.35, 1.0);
        assert!((s.omega - std::f32::consts::TAU / 0.35).abs() < 1e-3 && s.zeta == 1.0);

        let mut r = SurfaceReveal::default();
        assert!(r.is_hidden() && r.alpha() == 0);
        r.show();
        run(|dt| r.step(dt));
        assert_eq!((r.alpha(), r.offset(12.0)), (255, 0.0));
        r.hide();
        run(|dt| r.step(dt));
        assert!(r.is_hidden());

        let mut p = SelectionPill::default();
        assert!(p.rect().is_none());
        p.to(Rect::new(0.0, 0.0, 10.0, 10.0));
        p.to(Rect::new(0.0, 44.0, 10.0, 10.0));
        run(|dt| p.step(dt));
        assert_eq!(p.rect(), Some(Rect::new(0.0, 44.0, 10.0, 10.0)));
        assert_eq!(p.rect_at((0.0, 40.0)), Some(Rect::new(0.0, 4.0, 10.0, 10.0)));

        let mut sc = SmoothScroll::default();
        sc.set_max(100.0);
        sc.scroll_by(250.0);
        run(|dt| sc.step(dt));
        assert_eq!(sc.offset(), 100.0);
        sc.set_max(40.0);
        assert_eq!(sc.target(), 40.0);

        let mut t = ToggleThumb::new(false);
        t.set(true);
        t.press(true);
        run(|dt| t.step(dt));
        assert_eq!((t.t(), t.pressed()), (1.0, 1.0));
        t.press(false);
        run(|dt| t.step(dt));
        assert_eq!(t.pressed(), 0.0);

        let mut f = FadeThrough::default();
        f.start();
        assert_eq!((f.out_alpha(), f.in_alpha(), f.in_offset()), (1.0, 0.0, FADE_THROUGH_RISE_DIP));
        let frames = run(|dt| f.step(dt));
        assert!((6..=8).contains(&frames), "120 ms at 60 Hz: {frames}");
        assert_eq!((f.out_alpha(), f.in_alpha(), f.in_offset()), (0.0, 1.0, 0.0));

        let mut slots: SlotSprings<u8> = SlotSprings::default();
        slots.place(1, 0.0);
        slots.place(1, 50.0);
        slots.place(2, 7.0);
        assert_eq!(slots.get(2), Some(7.0));
        run(|dt| slots.step(dt));
        assert_eq!(slots.get(1), Some(50.0));
        slots.retain(|k| *k == 2);
        assert_eq!(slots.len(), 1);
    }

    /// Samples a 0 -> 1 spring at `t = k/12 s` (common to 60, 144 and 240 Hz).
    fn trajectory(p: Preset, hz: u32) -> Vec<f32> {
        let mut s = p.spring(0.0);
        s.set(1.0);
        let per_sample = hz / 12;
        (0..12)
            .map(|_| {
                for _ in 0..per_sample {
                    s.step(1.0 / hz as f32);
                }
                s.x
            })
            .collect()
    }

    #[test]
    fn trajectories_agree_at_60_144_and_240_hz() {
        for p in preset::ALL.into_iter().chain([preset_v5::SCROLL, preset_v5::FADE]) {
            let a = trajectory(p, 60);
            for hz in [144, 240] {
                for (x, y) in a.iter().zip(trajectory(p, hz)) {
                    assert!((x - y).abs() <= 0.005, "{p:?} at {hz} Hz: {x} vs {y}");
                }
            }
        }
    }

    #[test]
    fn retargeting_keeps_position_and_velocity() {
        for p in preset::ALL {
            let mut s = p.spring(0.0);
            s.set(100.0);
            for _ in 0..5 {
                s.step(DT);
            }
            let (x, v) = (s.x, s.v);
            s.set(-40.0);
            assert_eq!((s.x, s.v), (x, v));
            // The next tiny step continues smoothly from there.
            s.step(1e-4);
            assert!((s.x - (x + v * 1e-4)).abs() < 0.01, "{p:?}");
        }
    }

    #[test]
    fn settle_times_fit_the_budget() {
        let settle_ms = |p: Preset| {
            let mut s = p.spring(0.0);
            s.set(1.0);
            let mut n = 0;
            while s.step(DT) {
                n += 1;
            }
            n as f32 * DT * 1000.0
        };
        for p in preset::ALL.into_iter().chain([preset_v5::SCROLL, preset_v5::FADE]) {
            let ms = settle_ms(p);
            let budget = if p == preset::BOUNCE { 900.0 } else { 600.0 };
            assert!(ms < budget, "{p:?} took {ms} ms");
        }
        let mut r = SurfaceReveal::default();
        r.show();
        assert!((run(|dt| r.step(dt)) as f32) * DT < 0.6);
    }

    #[test]
    fn smooth_scroll_is_monotonic_under_notch_spam_and_clamped() {
        let mut sc = SmoothScroll::default();
        sc.set_max(2000.0);
        let mut last = sc.offset();
        for frame in 0..120 {
            if frame < 10 {
                sc.wheel(-120, 48.0);
            }
            sc.step(DT);
            assert!(sc.offset() >= last, "frame {frame}: {} < {last}", sc.offset());
            last = sc.offset();
        }
        assert_eq!(sc.offset(), 480.0);
        // Spam past the end clamps to the bounds, monotonically.
        for _ in 0..200 {
            sc.wheel(-120, 48.0);
        }
        assert_eq!(sc.target(), 2000.0);
        let mut last = sc.offset();
        while sc.step(DT) {
            assert!(sc.offset() >= last && sc.offset() <= 2000.0);
            last = sc.offset();
        }
        for _ in 0..200 {
            sc.wheel(120, 48.0);
        }
        assert_eq!(sc.target(), 0.0);
        run(|dt| sc.step(dt));
        assert_eq!(sc.offset(), 0.0);
        // Precision touchpad deltas move 1:1, immediately.
        sc.wheel(-30, 48.0);
        assert_eq!((sc.offset(), sc.is_moving()), (12.0, false));
        sc.wheel(10, 48.0);
        assert_eq!(sc.offset(), 8.0);
        sc.wheel(60, 48.0);
        assert_eq!(sc.offset(), 0.0, "clamped");
    }

    #[test]
    fn ensure_visible_scrolls_the_least_distance() {
        let mut sc = SmoothScroll::default();
        sc.set_max(1000.0);
        assert!(!sc.ensure_visible(100.0, 144.0, 400.0, 8.0), "already visible");
        assert!(sc.ensure_visible(600.0, 644.0, 400.0, 8.0));
        assert_eq!(sc.target(), 252.0);
        assert!(sc.ensure_visible(20.0, 64.0, 400.0, 8.0));
        assert_eq!(sc.target(), 12.0);
        // Taller than the view: its top wins.
        assert!(sc.ensure_visible(500.0, 1500.0, 400.0, 0.0));
        assert_eq!(sc.target(), 500.0);
        assert!(sc.ensure_visible(5000.0, 5044.0, 400.0, 8.0));
        assert_eq!(sc.target(), 1000.0, "clamped to max");
    }

    #[test]
    fn surface_reveal_reopens_continuously_and_overshoots_at_most_1_dip() {
        let mut r = SurfaceReveal::default();
        r.show();
        let mut peak = 0.0f32;
        while r.step(DT) {
            peak = peak.max(-r.offset(24.0));
        }
        assert!(peak <= REVEAL_MAX_OVERSHOOT_DIP, "{peak}");
        r.hide();
        for _ in 0..4 {
            r.step(DT);
        }
        let (alpha, v) = (r.opacity(), r.velocity());
        assert!(alpha > 0.05 && alpha < 0.95 && v < 0.0, "mid-close: {alpha} {v}");
        r.show();
        assert_eq!((r.opacity(), r.velocity()), (alpha, v), "re-open keeps state");
        let mut prev = alpha;
        for _ in 0..60 {
            r.step(DT);
            assert!((r.opacity() - prev).abs() < 0.3, "no alpha jump");
            prev = r.opacity();
        }
        assert_eq!(r.alpha(), 255);
    }

    #[test]
    fn disabled_primitives_snap_with_zero_frames() {
        let mut r = SurfaceReveal::default();
        r.set_animate(false);
        r.show();
        assert_eq!((r.step(DT), r.alpha(), r.offset(12.0)), (false, 255, 0.0));

        let mut p = SelectionPill::default();
        p.set_animate(false);
        p.to(Rect::new(0.0, 0.0, 10.0, 10.0));
        p.to(Rect::new(0.0, 44.0, 10.0, 10.0));
        assert!(!p.step(DT) && !p.is_moving());
        assert_eq!(p.rect(), Some(Rect::new(0.0, 44.0, 10.0, 10.0)));

        let mut sc = SmoothScroll::default();
        sc.set_animate(false);
        sc.set_max(500.0);
        sc.wheel(-120, 48.0);
        assert_eq!((sc.step(DT), sc.offset()), (false, 48.0));

        let mut t = ToggleThumb::new(false);
        t.set_animate(false);
        t.set(true);
        t.press(true);
        assert_eq!((t.step(DT), t.t(), t.pressed()), (false, 1.0, 1.0));

        let mut f = FadeThrough::default();
        f.set_animate(false);
        f.start();
        assert_eq!((f.step(DT), f.in_alpha()), (false, 1.0));

        let mut slots: SlotSprings<u8> = SlotSprings::default();
        slots.set_animate(false);
        slots.place(1, 0.0);
        slots.place(1, 50.0);
        assert_eq!((slots.step(DT), slots.get(1)), (false, Some(50.0)));

        // Turning motion off mid-flight lands on the target at once.
        let mut r = SurfaceReveal::default();
        r.show();
        r.step(DT);
        r.set_animate(false);
        assert_eq!((r.alpha(), r.is_moving()), (255, false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approach_converges_monotonically_snaps_and_is_frame_rate_independent() {
        let (mut v, mut frames) = (0.0f32, 0);
        while v != 1.0 {
            let n = approach(v, 1.0, 0.016, 18.0);
            assert!(n > v && n <= 1.0);
            v = n;
            frames += 1;
            assert!(frames < 60, "must settle within a second");
        }
        assert_eq!(approach(0.997, 1.0, 0.0, 1.0), 1.0);
        let one = approach(0.0, 1.0, 0.032, 5.0);
        let two = approach(approach(0.0, 1.0, 0.016, 5.0), 1.0, 0.016, 5.0);
        assert!((one - two).abs() < 1e-5);
    }

    #[test]
    fn anim_settles_and_reports_it() {
        let mut a = Anim::default();
        assert!(a.settled());
        a.set(1.0);
        assert!(!a.settled());
        while a.step(0.016, 16.0) {}
        assert_eq!(a.value(), 1.0);
        a.snap(3.0);
        assert!(a.settled() && a.target() == 3.0);
        a.set(5000.0);
        assert!((0..600).take_while(|_| a.step(0.016, 22.0)).count() < 120, "large distances settle");
    }

    const DT: f32 = 1.0 / 60.0;

    fn settle_ms(mut s: Spring) -> f32 {
        let mut t = 0.0;
        while s.step(DT) {
            t += DT;
            assert!(t < 5.0, "never settled: {s:?}");
        }
        t * 1000.0
    }

    #[test]
    fn motion_settles_and_reports_idle() {
        for p in preset::ALL {
            let mut s = p.spring(0.0);
            s.set(1.0);
            let ms = settle_ms(s);
            assert!(ms < 900.0, "{p:?} took {ms}ms");
        }
        // Large travel (DIPs) also lands inside the budget for the window and glide curves.
        for p in [preset::WINDOW, preset::GLIDE, preset::POP] {
            let mut s = p.spring(0.0);
            s.set(12.0);
            assert!(settle_ms(s) < 900.0, "{p:?}");
        }
        let mut bounce = preset::BOUNCE.spring(0.0);
        bounce.impulse(-180.0);
        assert!(settle_ms(bounce) < 900.0);

        let mut m: Motion<u8> = Motion::new();
        m.to(1, 0.0, preset::HOVER);
        assert!(m.is_idle() && !m.tick(), "a new track rests at its target");
        m.to(1, 1.0, preset::HOVER);
        m.to_from(2, 12.0, 0.0, preset::POP);
        m.kick(3, -180.0, preset::BOUNCE);
        assert!(!m.is_idle());
        let mut frames = 0;
        while m.step(DT) {
            frames += 1;
            assert!(frames < 60, "settles within 900ms");
        }
        assert!(m.is_idle());
        assert_eq!((m.get(1), m.get(2), m.get(3)), (1.0, 0.0, 0.0));
        assert!(!m.tick(), "idle motion reports no frames");
        assert!(!m.clock.running(), "idle motion leaves no clock running");
    }

    #[test]
    fn disabled_motion_snaps_and_never_schedules() {
        let mut m: Motion<u8> = Motion::new();
        m.enabled = false;
        m.to(1, 0.0, preset::POP);
        m.to(1, 5.0, preset::POP);
        m.kick(1, 100.0, preset::BOUNCE);
        assert_eq!(m.get(1), 5.0);
        assert!(!m.tick() && !m.step(DT));
    }

    #[test]
    fn presets_overshoot_only_where_intended() {
        let peak = |p: Preset| {
            let mut s = p.spring(0.0);
            s.set(1.0);
            let mut max = 0.0f32;
            while s.step(DT) {
                max = max.max(s.x);
            }
            max
        };
        assert!(peak(preset::HOVER) <= 1.0 + 1e-4);
        assert!(peak(preset::GLIDE) < 1.01);
        assert!(peak(preset::POP) > 1.05, "pop visibly overshoots");
        assert!(peak(preset::BOUNCE) > peak(preset::POP));
    }

    #[test]
    fn retain_and_interact() {
        let mut m: Motion<(u8, bool)> = Motion::new();
        let mut i = Interact::default();
        assert!(i.hover(Some(1)));
        assert!(!i.hover(Some(1)));
        i.press(Some(1));
        i.drive(&mut m, [1, 2], false, true);
        assert_eq!(i.targets(1), (1.0, 1.0));
        assert_eq!(i.targets(2), (0.0, 0.0));
        assert_eq!(i.release(Some(2)), None, "release elsewhere is not a click");
        i.press(Some(2));
        assert_eq!(i.release(Some(2)), Some(2));
        assert_eq!(m.len(), 4);
        m.retain(|(k, _)| *k == 1);
        assert_eq!(m.len(), 2);
        i.leave();
        assert_eq!(i, Interact::default());
    }

    #[test]
    fn spring_survives_bad_input() {
        let mut s = Spring::default();
        s.set(f32::NAN);
        assert!(!s.step(DT));
        assert_eq!(s.value(), 0.0);
        s.impulse(f32::INFINITY);
        assert!(s.settled());
    }
}

#[cfg(test)]
mod v51_tests {
    use super::*;
    use crate::scene::Rect;

    const DT: f32 = 1.0 / 60.0;

    #[test]
    fn px_springs_settle_a_300_dip_glide_within_20_frames_without_a_visible_snap() {
        // At 200% one DIP is two device pixels: the last jump must stay <= 0.25 px.
        // `frames` counts animated frames (steps that still report motion); the next step lands.
        let mut s = preset::GLIDE.spring(0.0).px();
        s.set(300.0);
        let mut frames = 0;
        let snap;
        loop {
            let mut probe = s;
            probe.eps = 0.0;
            probe.v_eps = 0.0;
            probe.step(DT);
            if !s.step(DT) {
                snap = (s.x - probe.x).abs();
                break;
            }
            frames += 1;
            assert!(frames < 120);
        }
        let mut unit = preset::GLIDE.spring(0.0);
        unit.set(300.0);
        let unit_frames = (0..240).take_while(|_| unit.step(DT)).count();
        eprintln!("300 DIP GLIDE: {frames} animated frames (unit eps: {unit_frames}), final snap {:.3} device px @200%", snap * 2.0);
        assert!(frames <= 20, "300 DIP glide took {frames} frames");
        assert!(frames * 4 <= unit_frames * 3, "at least 25 % fewer tail frames than unit tolerances");
        assert!(snap * 2.0 <= 0.25, "final snap {} device px at 200%", snap * 2.0);
        // Unit springs keep their tight defaults.
        let u = Spring::default();
        assert_eq!((u.eps, u.v_eps), (0.002, 0.02));
        assert_eq!(Spring::default().with_eps(f32::NAN, -1.0), Spring::default());
        // The DIP primitives use the DIP tolerances.
        let mut p = SelectionPill::default();
        p.to(Rect::new(0.0, 0.0, 100.0, 40.0));
        p.to(Rect::new(300.0, 0.0, 100.0, 40.0));
        let n = (0..120).take_while(|_| p.step(DT)).count();
        assert!(n <= 20, "pill glide {n} frames");
        let mut sc = SmoothScroll::default();
        sc.set_max(1000.0);
        sc.scroll_to(300.0);
        let n = (0..120).take_while(|_| sc.step(DT)).count();
        let mut unit = preset_v5::SCROLL.spring(0.0);
        unit.set(300.0);
        let unit_n = (0..240).take_while(|_| unit.step(DT)).count();
        assert!(n * 4 <= unit_n * 3, "scroll glide {n} frames vs {unit_n} with unit tolerances");
    }

    #[test]
    fn hover_backdrop_fades_in_in_place_glides_and_fades_out() {
        let mut h: HoverBackdrop<u8> = HoverBackdrop::default();
        let (a, b) = (Rect::new(10.0, 4.0, 80.0, 28.0), Rect::new(120.0, 4.0, 60.0, 28.0));
        assert!(h.rect().is_none() && !h.is_moving());
        assert!(h.retarget(Some(1), Some(a)));
        assert!(!h.retarget(Some(1), Some(a)), "repeats never retarget");
        h.step(DT);
        assert_eq!(h.rect(), Some(a), "appears where hover starts");
        while h.step(DT) {}
        assert_eq!(h.alpha(), 1.0);
        h.retarget(Some(2), Some(b));
        h.step(DT);
        let mid = h.rect().unwrap();
        assert!(mid.x > a.x && mid.x < b.x && h.live(), "glides between items");
        while h.step(DT) {}
        assert_eq!(h.rect(), Some(b));
        h.retarget(None, None);
        while h.step(DT) {}
        assert!(h.rect().is_none() && h.key().is_none() && !h.is_moving());
        h.set_animate(false);
        h.retarget(Some(3), Some(a));
        assert!(!h.step(DT) && h.alpha() == 1.0 && h.rect() == Some(a));
    }

    #[test]
    fn press_feedback_tints_scales_at_least_096_and_forgets_released_keys() {
        let mut p: PressFeedback<u8> = PressFeedback::default();
        assert_eq!((p.tint(1), p.scale(1)), (0.0, 1.0));
        p.press(1);
        let mut min_scale = 1.0f32;
        for _ in 0..60 {
            p.step(DT);
            min_scale = min_scale.min(p.scale(1));
        }
        assert!(min_scale >= PRESS_MIN_SCALE - 1e-6 && (p.scale(1) - PRESS_MIN_SCALE).abs() < 1e-4);
        p.release(1);
        while p.step(DT) {}
        assert!(p.is_empty() && p.tint(1) == 0.0);
        p.set_animate(false);
        p.press(2);
        assert_eq!((p.step(DT), p.tint(2)), (false, 1.0));
        p.release_all();
        p.step(DT);
        assert!(p.is_empty());
    }

    #[test]
    fn value_spring_tracks_fast_glides_external_and_never_fights_the_pointer() {
        let mut v = ValueSpring::new(0.2);
        v.track(0.8);
        let fast = (0..120).take_while(|_| v.step(DT)).count();
        v.end_track();
        v.set_external(0.2);
        let glide = (0..120).take_while(|_| v.step(DT)).count();
        assert!(fast < glide, "pointer tracking ({fast}) is quicker than an external glide ({glide})");
        assert_eq!(v.drawn(), 0.2);
        v.track(0.5);
        v.set_external(0.9);
        assert_eq!(v.target(), 0.5, "drag owns the value");
        v.set_animate(false);
        v.track(0.7);
        assert_eq!((v.step(DT), v.drawn()), (false, 0.7));
    }

    #[test]
    fn content_swap_cross_fades_a_snapshot_and_frees_it() {
        let tokens = aether_types::DesignTokens::from_config(&aether_types::Config::default());
        let mut c: crate::scene::Canvas<u8> = crate::scene::Canvas::new(tokens.clone(), None);
        c.fill(Rect::new(0.0, 0.0, 10.0, 10.0), 0.0, 0xFFFF_FFFF);
        let mut swap = ContentSwap::default();
        swap.begin(c.cmds.clone());
        assert!(swap.is_moving() && !swap.past_midpoint());
        swap.step(DT);
        let mut out: crate::scene::Canvas<u8> = crate::scene::Canvas::new(tokens, None);
        swap.draw(&mut out, Rect::new(0.0, 0.0, 100.0, 100.0), |c| c.fill(Rect::new(0.0, 0.0, 5.0, 5.0), 0.0, 0x0000_00FF));
        assert!(matches!(out.cmds[0], crate::scene::Cmd::FillRect { color, .. } if color & 0xFF < 0xFF));
        crate::scene::assert_transforms_balanced(&out.cmds);
        while swap.step(DT) {}
        assert!(swap.past_midpoint() && swap.alpha_new() == 1.0 && swap.rise() == 0.0 && swap.old.is_empty());
    }

    #[test]
    fn stagger_delays_are_capped_and_settle() {
        assert_eq!(Stagger::delay(0), 0.0);
        assert!((Stagger::delay(3) - 0.054).abs() < 1e-6);
        assert_eq!(Stagger::delay(40), Stagger::delay(6));
        let mut st = Stagger::default();
        assert!(!st.is_moving() && st.alpha(9) == 1.0);
        st.start();
        st.step(DT);
        assert!(st.alpha(0) > st.alpha(3) && st.rise(6) == STAGGER_RISE_DIP);
        let n = (0..120).take_while(|_| st.step(DT)).count();
        assert!(n < 20 && st.alpha(6) == 1.0 && st.rise(6) == 0.0);
    }

    #[test]
    fn fling_decays_and_rubber_bands_at_most_24_dip() {
        let mut sc = SmoothScroll::default();
        sc.set_max(500.0);
        sc.fling(600.0);
        let mut last = sc.offset();
        let mut frames = 0;
        while sc.step(DT) {
            assert!(sc.offset() >= last);
            last = sc.offset();
            frames += 1;
            assert!(frames < 200);
        }
        // Distance of v·e^(-6t) is v/6.
        assert!((sc.offset() - 100.0).abs() < 2.0, "{}", sc.offset());
        // Into the end: the band stretches <= 24 DIP and glides back to 0.
        sc.fling(20_000.0);
        let mut peak = 0.0f32;
        while sc.step(DT) {
            peak = peak.max(sc.overscroll());
            assert!(sc.overscroll().abs() <= OVERSCROLL_MAX_DIP);
        }
        assert!(peak > 1.0 && sc.offset() == 500.0 && sc.overscroll() == 0.0 && !sc.is_moving());
        // Any explicit scroll cancels inertia; a disabled scroller jumps.
        sc.fling(-800.0);
        sc.scroll_to(100.0);
        while sc.step(DT) {}
        assert_eq!(sc.offset(), 100.0);
        sc.set_animate(false);
        sc.fling(-60.0);
        assert_eq!((sc.offset(), sc.step(DT)), (90.0, false));

        let mut t = FlingTracker::default();
        assert_eq!(t.velocity(), 0.0);
        for _ in 0..4 {
            t.push(0.01, 5.0);
        }
        assert!((t.velocity() - 500.0).abs() < 1e-3);
        t.push(0.5, 5.0);
        assert_eq!(t.velocity(), 0.0, "a pause starts a new gesture");
    }
}

/// Total length of an [`AuraBloom`] envelope in seconds.
pub const AURA_SECS: f32 = 1.1;
/// Share of [`AURA_SECS`] spent rising to the peak.
const AURA_ATTACK: f32 = 0.24;
/// Angle the gradient sweeps through during one bloom, in degrees.
pub const AURA_SWEEP_DEG: f32 = 300.0;
/// Peak of [`AuraBloom::pulse`] relative to [`AuraBloom::trigger`].
const AURA_PULSE_PEAK: f32 = 0.6;

/// One frame of an aura: what [`crate::widgets::draw_luminous_aura`] draws.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AuraFrame {
    /// Overall rim intensity `0..=1` (0 draws nothing).
    pub intensity: f32,
    /// Gradient angle in degrees.
    pub angle_deg: f32,
    /// Outer bloom spread `0..=1` (wide soft glow while blooming, 0 at rest).
    pub bloom: f32,
}

/// Luminous perimeter "aura" envelope (Apple Intelligence / Circle to Search style): on
/// [`Self::trigger`] the rim rises to full intensity, sweeps its gradient angle and blooms outward,
/// then settles over [`AURA_SECS`] to a resting intensity ([`Self::set_rest`], `0` = off).
/// Once settled, [`Self::is_moving`] is `false` and [`Self::step`] returns `false`, so the pacer
/// stops (0 Hz idle) while an active target keeps a static, refined rim.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AuraBloom {
    elapsed: f32,
    peak: f32,
    /// Intensity the envelope starts from (the previous rest or current value).
    from: f32,
    rest: f32,
    base_deg: f32,
    animate: bool,
}

impl Default for AuraBloom {
    fn default() -> Self {
        Self { elapsed: AURA_SECS, peak: 1.0, from: 0.0, rest: 0.0, base_deg: 0.0, animate: true }
    }
}

impl AuraBloom {
    /// Full bloom from the current intensity.
    pub fn trigger(&mut self) {
        self.start(1.0);
    }

    /// Softer re-bloom (attention without a full flourish); ignored while a stronger bloom runs.
    pub fn pulse(&mut self) {
        if self.is_moving() && self.peak >= AURA_PULSE_PEAK {
            return;
        }
        self.start(AURA_PULSE_PEAK);
    }

    fn start(&mut self, peak: f32) {
        let now = self.intensity();
        self.base_deg = self.angle().rem_euclid(360.0);
        self.from = now;
        self.peak = peak.max(now);
        self.elapsed = if self.animate { 0.0 } else { AURA_SECS };
    }

    /// Resting rim intensity after the bloom (`0` = fully off). Takes effect immediately when
    /// settled (no motion is started, so idle stays at 0 Hz).
    pub fn set_rest(&mut self, rest: f32) {
        self.rest = if rest.is_finite() { rest.clamp(0.0, 1.0) } else { 0.0 };
    }

    pub fn rest(&self) -> f32 {
        self.rest
    }

    /// Off when animations are disabled: blooms jump straight to rest.
    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        if !on {
            self.elapsed = AURA_SECS;
        }
    }

    /// Stops any bloom at rest.
    pub fn settle(&mut self) {
        self.elapsed = AURA_SECS;
    }

    /// Advances by `dt`; `true` while the envelope still moves.
    pub fn step(&mut self, dt: f32) -> bool {
        if !self.animate || self.elapsed >= AURA_SECS {
            self.elapsed = AURA_SECS;
            return false;
        }
        let dt = if dt.is_finite() { dt.clamp(0.0, MAX_DT) } else { MAX_DT };
        self.elapsed = (self.elapsed + dt).min(AURA_SECS);
        self.elapsed < AURA_SECS
    }

    pub fn is_moving(&self) -> bool {
        self.animate && self.elapsed < AURA_SECS
    }

    fn t(&self) -> f32 {
        (self.elapsed / AURA_SECS).clamp(0.0, 1.0)
    }

    /// Current rim intensity `0..=1`.
    pub fn intensity(&self) -> f32 {
        let t = self.t();
        if t >= 1.0 {
            return self.rest;
        }
        if t < AURA_ATTACK {
            return lerp(self.from, self.peak, ease_out_cubic(t / AURA_ATTACK));
        }
        let u = (t - AURA_ATTACK) / (1.0 - AURA_ATTACK);
        // Smoothstep decay: no velocity jump at the peak or at rest.
        lerp(self.peak, self.rest, u * u * (3.0 - 2.0 * u))
    }

    /// Current gradient angle in degrees (sweeps [`AURA_SWEEP_DEG`] per bloom, static at rest).
    pub fn angle(&self) -> f32 {
        self.base_deg + AURA_SWEEP_DEG * ease_out_cubic(self.t())
    }

    /// Outer bloom spread `0..=1`: rises with the attack and falls to 0 by the end.
    pub fn bloom(&self) -> f32 {
        let t = self.t();
        if t >= 1.0 {
            return 0.0;
        }
        let rise = ease_out_cubic(t / AURA_ATTACK).min(1.0);
        let fall = 1.0 - ((t - AURA_ATTACK).max(0.0) / (1.0 - AURA_ATTACK));
        (rise * fall * fall * self.peak).clamp(0.0, 1.0)
    }

    pub fn frame(&self) -> AuraFrame {
        AuraFrame { intensity: self.intensity(), angle_deg: self.angle(), bloom: self.bloom() }
    }
}

#[cfg(test)]
mod aura_tests {
    use super::*;

    fn run(a: &mut AuraBloom) -> usize {
        let mut frames = 0;
        while a.step(1.0 / 60.0) {
            frames += 1;
            assert!(frames < 200, "never settles");
        }
        frames
    }

    #[test]
    fn bloom_rises_sweeps_and_settles_to_zero_hz() {
        let mut a = AuraBloom::default();
        assert!(!a.is_moving() && !a.step(0.016));
        assert_eq!((a.frame().intensity, a.frame().bloom), (0.0, 0.0));
        let a0 = a.angle().rem_euclid(360.0);
        a.trigger();
        assert!(a.is_moving());
        let mut peak = 0.0f32;
        let mut last_angle = a.angle();
        let mut frames = 0;
        while a.step(1.0 / 60.0) {
            frames += 1;
            peak = peak.max(a.intensity());
            assert!(a.angle() >= last_angle - 1e-4, "monotonic sweep");
            last_angle = a.angle();
            assert!((0.0..=1.0).contains(&a.bloom()));
        }
        assert!((60..=70).contains(&frames), "~1.1 s at 60 Hz: {frames}");
        assert!(peak > 0.98);
        // Settled: no motion, nothing to animate, rest intensity (0 = off), static angle.
        assert!(!a.is_moving());
        assert!(!a.step(1.0 / 60.0) && !a.step(1.0));
        assert_eq!(a.intensity(), 0.0);
        assert_eq!(a.bloom(), 0.0);
        assert!((a.angle() - (a0 + AURA_SWEEP_DEG)).abs() < 1e-3);
    }

    #[test]
    fn rest_rim_pulse_and_disabled_motion() {
        let mut a = AuraBloom::default();
        a.set_rest(0.35);
        assert_eq!(a.intensity(), 0.35, "rest applies at once without motion");
        assert!(!a.is_moving());
        a.trigger();
        run(&mut a);
        assert!(!a.is_moving() && (a.intensity() - 0.35).abs() < 1e-6);
        // A pulse peaks lower than a trigger and also settles.
        a.pulse();
        let mut peak = 0.0f32;
        while a.step(1.0 / 60.0) {
            peak = peak.max(a.intensity());
        }
        assert!(peak > 0.55 && peak < 0.65, "{peak}");
        // A pulse never interrupts a running full bloom.
        a.trigger();
        a.step(0.1);
        let before = a.frame();
        a.pulse();
        assert_eq!(a.frame(), before);
        // Animations off: blooms jump straight to rest.
        a.set_animate(false);
        assert!(!a.is_moving());
        a.trigger();
        assert!(!a.is_moving() && !a.step(0.016));
        assert_eq!(a.intensity(), 0.35);
        a.set_rest(f32::NAN);
        assert_eq!(a.intensity(), 0.0);
    }
}
