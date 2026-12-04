//! Auto-hiding bottom HUD (W1B): the pure state machine and geometry behind [`crate::ui`].
//!
//! - Visibility: revealed by pointer movement, keys and pause; hidden after [`HIDE_AFTER`] of
//!   idle unless pinned (pointer over the HUD, scrubbing, drawer open, error shown). Reveal and
//!   hide glide position + alpha only.
//! - Scrub: press pauses and does a keyframe seek, drags do keyframe seeks throttled to
//!   [`SCRUB_PER_SEC`] per second, release does one accurate seek and resumes.
//! - A/B loop, the speed ladder ([`SPEEDS`]) and J / L (±10 s, a quick repeat steps the rate).
//!
//! Every shape is a rect; [`HudLayout`] radii stay under `0.4 * min(w, h)` (zero circles).

use std::time::{Duration, Instant};

use aether_types::DesignTokens;
use aether_ui::motion::{Spring, ValueSpring};
use aether_ui::scene::{FontRole, Rect};
use aether_ui::widgets::Segmented;

use crate::ui::Act;

/// Idle time before the HUD hides.
pub const HIDE_AFTER: Duration = Duration::from_secs(2);
/// Keyframe seeks per second while dragging the scrub thumb.
pub const SCRUB_PER_SEC: u32 = 10;
const SCRUB_INTERVAL: Duration = Duration::from_millis(1000 / SCRUB_PER_SEC as u64);
/// A second J / L press within this window steps the rate instead of seeking again.
pub const JL_REPEAT: Duration = Duration::from_millis(600);
/// J / L seek distance.
pub const JL_SEEK_MS: i64 = 10_000;
/// Smallest A→B loop.
pub const MIN_LOOP_MS: u64 = 200;

/// The speed ladder (`[` / `]`, J / L repeats, the segmented control).
pub const SPEEDS: [f32; 5] = [0.25, 0.5, 1.0, 1.5, 2.0];
pub const SPEED_LABELS: [&str; 5] = ["0.25\u{D7}", "0.5\u{D7}", "1\u{D7}", "1.5\u{D7}", "2\u{D7}"];

/// Index of the ladder entry nearest `rate`.
pub fn speed_index(rate: f32) -> usize {
    let r = if rate.is_finite() { rate } else { 1.0 };
    SPEEDS.iter().enumerate().min_by(|a, b| (a.1 - r).abs().total_cmp(&(b.1 - r).abs())).map_or(2, |(i, _)| i)
}

/// The next ladder rate above (`dir > 0`) or below `rate`, clamped to the ladder.
pub fn step_speed(rate: f32, dir: i8) -> f32 {
    let r = if rate.is_finite() { rate } else { 1.0 };
    if dir > 0 {
        SPEEDS.iter().copied().find(|s| *s > r + 1e-3).unwrap_or(SPEEDS[SPEEDS.len() - 1])
    } else {
        SPEEDS.iter().rev().copied().find(|s| *s < r - 1e-3).unwrap_or(SPEEDS[0])
    }
}

/// `M:SS`, or `H:MM:SS` when `long` (the duration reaches an hour).
pub fn fmt_time(ms: u64, long: bool) -> String {
    let s = ms / 1000;
    let (h, m, sec) = (s / 3600, (s / 60) % 60, s % 60);
    if long || h > 0 {
        format!("{h}:{m:02}:{sec:02}")
    } else {
        format!("{m}:{sec:02}")
    }
}

/// A seek the host sends to the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seek {
    pub ms: u64,
    pub accurate: bool,
}

/// An active scrub drag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scrub {
    /// Pointer position on the timeline.
    pub ms: u64,
    /// Resume playback on release.
    pub resume: bool,
    last_seek: Instant,
    /// A drag position not yet sent because of the throttle.
    pending: bool,
}

/// A→B loop markers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AbLoop {
    pub a: Option<u64>,
    pub b: Option<u64>,
}

impl AbLoop {
    /// `A`: sets marker A at `pos`, or clears the loop when A is already set.
    pub fn press_a(&mut self, pos: u64) {
        if self.a.is_some() {
            *self = Self::default();
        } else {
            self.a = Some(pos);
        }
    }

    /// `B`: sets marker B at `pos` (after A), or clears B when it is set. No-op without A.
    pub fn press_b(&mut self, pos: u64) {
        match (self.a, self.b) {
            (_, Some(_)) => self.b = None,
            (Some(a), None) if pos >= a + MIN_LOOP_MS => self.b = Some(pos),
            _ => {}
        }
    }

    /// The HUD button: none → A → A-B → none.
    pub fn cycle(&mut self, pos: u64) {
        match (self.a, self.b) {
            (None, _) => self.a = Some(pos),
            (Some(a), None) if pos >= a + MIN_LOOP_MS => self.b = Some(pos),
            (Some(_), None) => {}
            (Some(_), Some(_)) => *self = Self::default(),
        }
    }

    pub fn active(&self) -> Option<(u64, u64)> {
        Some((self.a?, self.b?))
    }

    /// Where to jump when playback reaches B (or the end) inside an active loop.
    pub fn wrap(&self, pos: u64, ended: bool) -> Option<u64> {
        let (a, b) = self.active()?;
        (pos >= b || ended).then_some(a)
    }
}

/// What a J / L press does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JlAction {
    /// Relative seek in milliseconds.
    Seek(i64),
    /// New playback rate.
    Rate(f32),
}

/// HUD state of one window.
#[derive(Debug, Clone)]
pub struct Hud {
    reveal: Spring,
    drawer: Spring,
    /// Drawn scrub thumb (fraction of the duration).
    pub thumb: ValueSpring,
    /// Drawn volume (0..1).
    pub volume: ValueSpring,
    last_input: Instant,
    /// Pointer x (DIPs) over the scrub track: the timecode tooltip.
    pub hover_track: Option<f32>,
    /// Pointer over the HUD panel (pins it).
    pub over_hud: bool,
    pub scrub: Option<Scrub>,
    pub volume_drag: bool,
    pub ab: AbLoop,
    jl: Option<(i8, Instant)>,
    animate: bool,
}

impl Hud {
    /// Visible, as when a window opens.
    pub fn new(now: Instant) -> Self {
        let s = |v| Spring::new(v, 26.0, 1.0).with_eps(1e-3, 1e-2);
        Self {
            reveal: s(1.0),
            drawer: s(0.0),
            thumb: ValueSpring::new(0.0).with_eps(1e-4, 1e-3),
            volume: ValueSpring::new(1.0),
            last_input: now,
            hover_track: None,
            over_hud: false,
            scrub: None,
            volume_drag: false,
            ab: AbLoop::default(),
            jl: None,
            animate: true,
        }
    }

    /// Animations off (`motion::enabled() == false`): every spring jumps to its target.
    pub fn set_animate(&mut self, on: bool) {
        self.animate = on;
        self.thumb.set_animate(on);
        self.volume.set_animate(on);
        if !on {
            self.reveal.snap(self.reveal.target);
            self.drawer.snap(self.drawer.target);
        }
    }

    /// Pointer movement, a key, a pause: reveal and restart the idle timer.
    pub fn poke(&mut self, now: Instant) {
        self.last_input = now;
        self.go_reveal(1.0);
    }

    fn go_reveal(&mut self, target: f32) {
        if self.animate {
            self.reveal.set(target);
        } else {
            self.reveal.snap(target);
        }
    }

    /// Whether something keeps the HUD up regardless of idle time.
    pub fn pinned(&self, extra: bool) -> bool {
        extra || self.over_hud || self.scrub.is_some() || self.volume_drag || self.drawer_open()
    }

    /// Re-evaluates the idle timer: hides after [`HIDE_AFTER`] unless pinned (`extra` = an error
    /// card or anything else the host shows).
    pub fn update(&mut self, now: Instant, extra_pin: bool) {
        if self.pinned(extra_pin) {
            self.last_input = now;
            self.go_reveal(1.0);
        } else if now.saturating_duration_since(self.last_input) >= HIDE_AFTER {
            self.go_reveal(0.0);
        }
    }

    /// Time until the idle hide fires (`None` once hiding / hidden).
    pub fn hide_in(&self, now: Instant) -> Option<Duration> {
        (self.reveal.target > 0.5).then(|| HIDE_AFTER.saturating_sub(now.saturating_duration_since(self.last_input)))
    }

    /// Opens / closes the playlist drawer (glides).
    pub fn set_drawer(&mut self, open: bool) {
        let t = if open { 1.0 } else { 0.0 };
        if self.animate {
            self.drawer.set(t);
        } else {
            self.drawer.snap(t);
        }
    }

    pub fn drawer_open(&self) -> bool {
        self.drawer.target > 0.5
    }

    /// Drawer reveal in `0..=1`.
    pub fn drawer_t(&self) -> f32 {
        self.drawer.value().clamp(0.0, 1.0)
    }

    /// HUD reveal in `0..=1`.
    pub fn reveal(&self) -> f32 {
        self.reveal.value().clamp(0.0, 1.0)
    }

    /// Whether the HUD is drawn at all.
    pub fn shown(&self) -> bool {
        self.reveal() > 1e-3
    }

    /// Advances every spring; `true` while any still moves.
    pub fn step(&mut self, dt: f32) -> bool {
        let a = self.reveal.step(dt);
        let b = self.drawer.step(dt);
        let c = self.thumb.step(dt);
        let d = self.volume.step(dt);
        a | b | c | d
    }

    /// Whether any spring is away from its target.
    pub fn animating(&self) -> bool {
        let thumb = (self.thumb.drawn() - self.thumb.target()).abs() > 1e-4;
        let volume = (self.volume.drawn() - self.volume.target()).abs() > 1e-3;
        !self.reveal.settled() || !self.drawer.settled() || thumb || volume
    }

    /// Feeds the playback position (ignored while scrubbing: the pointer owns the thumb).
    /// Continuous playback snaps; jumps (seeks, steps) glide.
    pub fn set_position(&mut self, pos_ms: u64, dur_ms: u64, playing: bool) {
        if self.scrub.is_some() || dur_ms == 0 {
            return;
        }
        let f = (pos_ms as f64 / dur_ms as f64).clamp(0.0, 1.0) as f32;
        if playing && (f - self.thumb.drawn()).abs() < 0.02 {
            self.thumb.snap(f);
        } else {
            self.thumb.set_external(f);
        }
    }

    /// Press on the scrub track: pause (the host does it when `resume`) and seek to the keyframe.
    pub fn begin_scrub(&mut self, ms: u64, dur_ms: u64, now: Instant, playing: bool) -> Seek {
        self.scrub = Some(Scrub { ms, resume: playing, last_seek: now, pending: false });
        if dur_ms > 0 {
            self.thumb.track((ms as f64 / dur_ms as f64).clamp(0.0, 1.0) as f32);
        }
        self.poke(now);
        Seek { ms, accurate: false }
    }

    /// Drag on the scrub track: a keyframe seek at most every 1 / [`SCRUB_PER_SEC`] s.
    pub fn drag_scrub(&mut self, ms: u64, dur_ms: u64, now: Instant) -> Option<Seek> {
        let s = self.scrub.as_mut()?;
        s.ms = ms;
        if dur_ms > 0 {
            self.thumb.track((ms as f64 / dur_ms as f64).clamp(0.0, 1.0) as f32);
        }
        let s = self.scrub.as_mut()?;
        if now.saturating_duration_since(s.last_seek) >= SCRUB_INTERVAL {
            s.last_seek = now;
            s.pending = false;
            Some(Seek { ms, accurate: false })
        } else {
            s.pending = true;
            None
        }
    }

    /// A throttled drag position whose slot has come (the host polls it on frames).
    pub fn flush_scrub(&mut self, now: Instant) -> Option<Seek> {
        let s = self.scrub.as_mut()?;
        if s.pending && now.saturating_duration_since(s.last_seek) >= SCRUB_INTERVAL {
            s.last_seek = now;
            s.pending = false;
            return Some(Seek { ms: s.ms, accurate: false });
        }
        None
    }

    /// Release: one accurate seek; the bool says whether to resume playback.
    pub fn end_scrub(&mut self) -> Option<(Seek, bool)> {
        let s = self.scrub.take()?;
        self.thumb.end_track();
        Some((Seek { ms: s.ms, accurate: true }, s.resume))
    }

    /// J (`dir < 0`) / L (`dir > 0`). The first press seeks 10 s; another press of the same key
    /// within [`JL_REPEAT`] steps the rate along [`SPEEDS`] instead.
    pub fn jl(&mut self, dir: i8, now: Instant, rate: f32) -> JlAction {
        let dir = dir.signum();
        let repeat = self.jl.is_some_and(|(d, t)| d == dir && now.saturating_duration_since(t) <= JL_REPEAT);
        self.jl = Some((dir, now));
        if repeat {
            JlAction::Rate(step_speed(rate, dir))
        } else {
            JlAction::Seek(i64::from(dir) * JL_SEEK_MS)
        }
    }
}

/// Which optional HUD controls fit / apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HudFeatures {
    /// The folder has other videos (prev / next and the playlist button).
    pub playlist: bool,
    /// A sidecar `.srt` exists (the captions button).
    pub captions: bool,
    pub fullscreen: bool,
    /// The player has an audio stream (volume and mute).
    pub audio: bool,
}

/// HUD geometry at rest (the host offsets it by the reveal).
#[derive(Debug, Clone, PartialEq)]
pub struct HudLayout {
    pub panel: Rect,
    pub elapsed: Rect,
    /// Pointer target of the timeline (taller than the drawn track).
    pub track_hit: Rect,
    /// The drawn 4 DIP timeline.
    pub track: Rect,
    pub remaining: Rect,
    /// Transport and toggle buttons, left to right.
    pub buttons: Vec<(Act, Rect)>,
    /// Speed control (dropped first when narrow).
    pub speed: Option<Rect>,
    /// Volume bar (dropped when narrow; mute stays).
    pub volume: Option<Rect>,
}

pub const PANEL_H: f32 = 100.0;
pub const PANEL_MAX_W: f32 = 960.0;
pub const PANEL_MARGIN: f32 = 16.0;
pub const BUTTON: f32 = 40.0;
const GAP: f32 = 4.0;
const GROUP_GAP: f32 = 16.0;
const VOLUME_W: f32 = 96.0;
const TIME_W: f32 = 64.0;

/// Panel card radius (level-2 popover radius `card = 12`).
pub const PANEL_RADIUS: f32 = 12.0;

impl HudLayout {
    /// Lays the HUD out at the bottom of a `w x h` DIP client. Narrow windows drop the speed
    /// control, then the volume bar, then prev / next, then the A-B loop.
    pub fn compute(tokens: &DesignTokens, (w, h): (f32, f32), f: HudFeatures, measure: &dyn Fn(&str, FontRole) -> f32) -> Self {
        let pw = (w - 2.0 * PANEL_MARGIN).min(PANEL_MAX_W).max(0.0);
        let panel = Rect::new(((w - pw) * 0.5).max(0.0), (h - PANEL_MARGIN - PANEL_H).max(0.0), pw, PANEL_H.min(h.max(0.0)));
        let inner = panel.inset(16.0, 0.0);
        let row1 = Rect::new(inner.x, panel.y + 12.0, inner.w.max(0.0), 24.0);
        let elapsed = Rect::new(row1.x, row1.y, TIME_W.min(row1.w * 0.25), row1.h);
        let remaining = Rect::new(row1.right() - elapsed.w, row1.y, elapsed.w, row1.h);
        let track_hit = Rect::new(elapsed.right() + 8.0, row1.y, (remaining.x - 8.0 - elapsed.right() - 8.0).max(0.0), row1.h);
        let track = Rect::new(track_hit.x, track_hit.y + (track_hit.h - 4.0) * 0.5, track_hit.w, 4.0);

        let mut left: Vec<Act> = vec![Act::PlayPause, Act::Back10, Act::Fwd10];
        let mut nav = f.playlist;
        let mut ab = true;
        let mut volume = f.audio;
        let mut speed = true;
        let seg = Segmented { items: &SPEED_LABELS, selected: None };
        let seg_w = seg.width(tokens, |t| measure(t, FontRole::Body));
        let right_of = |nav: bool, ab: bool| {
            let mut r: Vec<Act> = Vec::new();
            if f.audio {
                r.push(Act::Mute);
            }
            if ab {
                r.push(Act::Loop);
            }
            if f.captions {
                r.push(Act::Captions);
            }
            r.push(Act::Capture);
            if nav {
                r.push(Act::Playlist);
            }
            r.push(Act::Fullscreen);
            r
        };
        let group_w = |n: usize| if n == 0 { 0.0 } else { n as f32 * BUTTON + (n - 1) as f32 * GAP };
        loop {
            let l = 3 + if nav { 2 } else { 0 };
            let r = right_of(nav, ab).len();
            let need = group_w(l) + group_w(r) + if volume { VOLUME_W + GAP } else { 0.0 } + if speed { seg_w + 2.0 * GROUP_GAP } else { GROUP_GAP };
            if need <= inner.w {
                break;
            }
            if speed {
                speed = false;
            } else if volume {
                volume = false;
            } else if nav {
                nav = false;
            } else if ab {
                ab = false;
            } else {
                break;
            }
        }
        if nav {
            left.push(Act::Prev);
            left.push(Act::Next);
        }
        let right = right_of(nav, ab);
        let row2_y = panel.y + 48.0;
        let mut buttons = Vec::new();
        let mut x = inner.x;
        for a in left {
            buttons.push((a, Rect::new(x, row2_y, BUTTON, BUTTON)));
            x += BUTTON + GAP;
        }
        let left_end = x - GAP;
        let right_x = inner.right() - group_w(right.len()) - if volume { VOLUME_W + GAP } else { 0.0 };
        let mut rx = right_x;
        let mut vol = None;
        for a in right {
            buttons.push((a, Rect::new(rx, row2_y, BUTTON, BUTTON)));
            rx += BUTTON + GAP;
            // The volume bar sits right of Mute.
            if a == Act::Mute && volume {
                vol = Some(Rect::new(rx, row2_y, VOLUME_W, BUTTON));
                rx += VOLUME_W + GAP;
            }
        }
        let speed_rect = speed.then(|| {
            let cx = (left_end + right_x) * 0.5;
            Rect::new(cx - seg_w * 0.5, row2_y + 2.0, seg_w, BUTTON - 4.0)
        });
        Self { panel, elapsed, track_hit, track, remaining, buttons, speed: speed_rect, volume: vol }
    }

    /// Timeline position under pointer `x`.
    pub fn ms_at(&self, x: f32, dur_ms: u64) -> u64 {
        if self.track.w <= 0.0 || dur_ms == 0 {
            return 0;
        }
        let f = ((x - self.track.x) / self.track.w).clamp(0.0, 1.0);
        (f64::from(f) * dur_ms as f64).round() as u64
    }

    /// Volume under pointer `x`.
    pub fn volume_at(&self, x: f32) -> Option<f32> {
        let v = self.volume?;
        Some(((x - v.x - 5.0) / (v.w - 10.0).max(1.0)).clamp(0.0, 1.0))
    }

    /// The layout moved down by `dy` (hide glide).
    pub fn offset(&self, dy: f32) -> Self {
        let m = |r: Rect| Rect { y: r.y + dy, ..r };
        Self {
            panel: m(self.panel),
            elapsed: m(self.elapsed),
            track_hit: m(self.track_hit),
            track: m(self.track),
            remaining: m(self.remaining),
            buttons: self.buttons.iter().map(|(a, r)| (*a, m(*r))).collect(),
            speed: self.speed.map(m),
            volume: self.volume.map(m),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::Config;

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn hides_after_two_idle_seconds_unless_pinned() {
        let now = t0();
        let mut h = Hud::new(now);
        h.set_animate(false);
        assert!(h.shown());
        h.update(now + Duration::from_millis(1_900), false);
        assert!(h.shown());
        assert_eq!(h.hide_in(now + Duration::from_millis(1_500)), Some(Duration::from_millis(500)));
        h.update(now + HIDE_AFTER, false);
        assert!(!h.shown(), "hidden after 2 s idle");
        assert_eq!(h.hide_in(now + HIDE_AFTER), None);
        h.poke(now + Duration::from_secs(3));
        assert!(h.shown(), "pointer / key / pause reveals");
        h.update(now + Duration::from_secs(10), true);
        assert!(h.shown(), "an error card pins it");
        h.over_hud = true;
        h.update(now + Duration::from_secs(20), false);
        assert!(h.shown(), "pointer over the HUD pins it");
        h.over_hud = false;
        h.set_drawer(true);
        h.update(now + Duration::from_secs(30), false);
        assert!(h.shown(), "the open drawer pins it");
        h.set_drawer(false);
        h.update(now + Duration::from_secs(40), false);
        assert!(!h.shown());
    }

    #[test]
    fn reveal_glides_and_settles() {
        let now = t0();
        let mut h = Hud::new(now);
        assert!(!h.animating());
        h.update(now + HIDE_AFTER, false);
        assert!(h.animating());
        let mut frames = 0;
        while h.step(1.0 / 60.0) {
            frames += 1;
            assert!(frames < 120, "settles within 2 s");
        }
        assert!(!h.shown() && !h.animating());
    }

    #[test]
    fn scrub_throttles_keyframe_seeks_and_ends_accurate() {
        let now = t0();
        let mut h = Hud::new(now);
        let first = h.begin_scrub(5_000, 60_000, now, true);
        assert_eq!(first, Seek { ms: 5_000, accurate: false });
        let mut seeks = vec![first];
        // 100 pointer moves over one second (every 10 ms).
        for i in 1..=100u64 {
            let t = now + Duration::from_millis(i * 10);
            if let Some(s) = h.drag_scrub(5_000 + i * 100, 60_000, t) {
                assert!(!s.accurate);
                seeks.push(s);
            }
            if let Some(s) = h.flush_scrub(t) {
                seeks.push(s);
            }
        }
        assert!(seeks.len() <= 1 + SCRUB_PER_SEC as usize, "{} seeks in 1 s", seeks.len());
        assert!(seeks.len() >= SCRUB_PER_SEC as usize, "keeps scrubbing live: {}", seeks.len());
        assert!((h.thumb.target() - 15_000.0 / 60_000.0).abs() < 1e-4, "thumb follows the pointer");
        h.set_position(0, 60_000, true);
        assert!((h.thumb.target() - 0.25).abs() < 1e-4, "playback never fights the drag");
        let (end, resume) = h.end_scrub().unwrap();
        assert_eq!(end, Seek { ms: 15_000, accurate: true });
        assert!(resume);
        assert!(h.end_scrub().is_none());
        assert!(h.drag_scrub(1, 60_000, now).is_none(), "no drag without a press");
    }

    #[test]
    fn ab_loop_set_clear_and_wrap() {
        let mut ab = AbLoop::default();
        ab.press_b(5_000);
        assert_eq!(ab, AbLoop::default(), "B needs A");
        ab.press_a(2_000);
        assert_eq!(ab.wrap(10_000, false), None, "not active yet");
        ab.press_b(2_100);
        assert_eq!(ab.b, None, "too short");
        ab.press_b(6_000);
        assert_eq!(ab.active(), Some((2_000, 6_000)));
        assert_eq!(ab.wrap(5_999, false), None);
        assert_eq!(ab.wrap(6_000, false), Some(2_000));
        assert_eq!(ab.wrap(3_000, true), Some(2_000), "end of file loops too");
        ab.press_b(0);
        assert_eq!(ab.b, None, "B clears B");
        ab.press_a(0);
        assert_eq!(ab, AbLoop::default(), "A clears the loop");
        let mut c = AbLoop::default();
        c.cycle(1_000);
        c.cycle(1_050);
        assert_eq!(c.b, None);
        c.cycle(4_000);
        assert_eq!(c.active(), Some((1_000, 4_000)));
        c.cycle(9_000);
        assert_eq!(c, AbLoop::default());
    }

    #[test]
    fn speed_ladder_and_jl() {
        assert_eq!(step_speed(1.0, 1), 1.5);
        assert_eq!(step_speed(2.0, 1), 2.0);
        assert_eq!(step_speed(1.0, -1), 0.5);
        assert_eq!(step_speed(0.25, -1), 0.25);
        assert_eq!(step_speed(1.2, 1), 1.5);
        assert_eq!(step_speed(f32::NAN, 1), 1.5);
        assert_eq!(speed_index(1.0), 2);
        assert_eq!(speed_index(0.3), 0);
        assert_eq!(speed_index(9.0), 4);
        let now = t0();
        let mut h = Hud::new(now);
        assert_eq!(h.jl(1, now, 1.0), JlAction::Seek(10_000));
        assert_eq!(h.jl(1, now + Duration::from_millis(300), 1.0), JlAction::Rate(1.5), "quick repeat steps the rate");
        assert_eq!(h.jl(1, now + Duration::from_millis(600), 1.5), JlAction::Rate(2.0));
        assert_eq!(h.jl(-1, now + Duration::from_millis(700), 2.0), JlAction::Seek(-10_000), "other key seeks");
        assert_eq!(h.jl(-1, now + Duration::from_millis(2_000), 2.0), JlAction::Seek(-10_000), "slow repeat seeks");
        assert_eq!(fmt_time(0, false), "0:00");
        assert_eq!(fmt_time(65_432, false), "1:05");
        assert_eq!(fmt_time(65_432, true), "0:01:05");
        assert_eq!(fmt_time(3_725_000, false), "1:02:05");
    }

    #[test]
    fn layout_fits_and_drops_controls_when_narrow() {
        let tokens = DesignTokens::from_config(&Config::default());
        let measure = |t: &str, _: FontRole| t.chars().count() as f32 * 7.0;
        let all = HudFeatures { playlist: true, captions: true, fullscreen: false, audio: true };
        for (w, h) in [(1920.0, 1080.0), (1280.0, 720.0), (760.0, 480.0), (520.0, 400.0), (360.0, 300.0), (200.0, 150.0)] {
            let l = HudLayout::compute(&tokens, (w, h), all, &measure);
            assert!(l.panel.w <= PANEL_MAX_W && l.panel.right() <= w + 0.01);
            let mut rects: Vec<Rect> = l.buttons.iter().map(|(_, r)| *r).collect();
            rects.extend(l.speed);
            rects.extend(l.volume);
            if w >= 400.0 {
                for r in &rects {
                    assert!(r.x >= l.panel.x + 15.9 && r.right() <= l.panel.right() - 15.9, "{w}: {r:?} inside the panel");
                }
                for (i, a) in rects.iter().enumerate() {
                    for b in &rects[i + 1..] {
                        assert!(a.intersect(b).is_none_or(|x| x.w < 0.01 || x.h < 0.01), "{w}: {a:?} overlaps {b:?}");
                    }
                }
            }
            let has = |act| l.buttons.iter().any(|(a, _)| *a == act);
            assert!(has(Act::PlayPause) && has(Act::Fullscreen) && has(Act::Capture));
            if w >= 1280.0 {
                assert!(l.speed.is_some() && l.volume.is_some() && has(Act::Prev) && has(Act::Loop) && has(Act::Captions));
            }
            assert!(l.track.h == 4.0 && l.track_hit.h >= 20.0);
        }
        let l = HudLayout::compute(&tokens, (1280.0, 720.0), HudFeatures { playlist: false, captions: false, fullscreen: false, audio: false }, &measure);
        let has = |act| l.buttons.iter().any(|(a, _)| *a == act);
        assert!(!has(Act::Prev) && !has(Act::Playlist) && !has(Act::Captions) && !has(Act::Mute) && l.volume.is_none(), "hidden, not disabled");
        let l = HudLayout::compute(&tokens, (1280.0, 720.0), all, &measure);
        assert_eq!(l.ms_at(l.track.x - 50.0, 60_000), 0);
        assert_eq!(l.ms_at(l.track.right() + 50.0, 60_000), 60_000);
        assert_eq!(l.ms_at(l.track.x + l.track.w * 0.5, 60_000), 30_000);
        let v = l.volume.unwrap();
        assert_eq!(l.volume_at(v.x - 10.0), Some(0.0));
        assert_eq!(l.volume_at(v.right() + 10.0), Some(1.0));
        assert_eq!(l.offset(10.0).panel.y, l.panel.y + 10.0);
    }
}
