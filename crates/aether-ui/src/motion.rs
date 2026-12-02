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
}

impl Default for Spring {
    fn default() -> Self {
        preset::GLIDE.spring(0.0)
    }
}

impl Spring {
    pub fn new(value: f32, omega: f32, zeta: f32) -> Self {
        Self { x: value, v: 0.0, target: value, omega, zeta }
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
        (self.target - self.x).abs() < SETTLE_X && self.v.abs() < SETTLE_V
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
        self.pos.go(1.0, self.animate);
        self.fade.go(1.0, self.animate);
    }

    pub fn hide(&mut self) {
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
        let s = preset::GLIDE.spring(0.0);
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
}

impl Default for SmoothScroll {
    fn default() -> Self {
        Self { spring: preset_v5::SCROLL.spring(0.0), max: 0.0, animate: true }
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
        let t = (self.spring.target + delta).clamp(0.0, self.max);
        self.spring.retune(preset_v5::SCROLL);
        self.spring.go(t, self.animate);
    }

    pub fn scroll_to(&mut self, offset: f32) {
        if !offset.is_finite() {
            return;
        }
        self.spring.retune(preset_v5::SCROLL);
        self.spring.go(offset.clamp(0.0, self.max), self.animate);
    }

    /// Jumps to `offset` (clamped) without gliding.
    pub fn jump_to(&mut self, offset: f32) {
        let o = if offset.is_finite() { offset.clamp(0.0, self.max) } else { 0.0 };
        self.spring.snap(o);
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
        self.spring.advance(dt, self.animate)
    }

    pub fn offset(&self) -> f32 {
        self.spring.value().clamp(0.0, self.max)
    }

    pub fn target(&self) -> f32 {
        self.spring.target
    }

    pub fn is_moving(&self) -> bool {
        !self.spring.settled()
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
            None => self.slots.push((k, preset::GLIDE.spring(pos))),
        }
    }

    /// Jumps `k` to `pos` (e.g. the dragged tile follows the pointer 1:1).
    pub fn snap(&mut self, k: K, pos: f32) {
        match self.slots.iter_mut().find(|(key, _)| *key == k) {
            Some((_, s)) => s.snap(pos),
            None => self.slots.push((k, preset::GLIDE.spring(pos))),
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
