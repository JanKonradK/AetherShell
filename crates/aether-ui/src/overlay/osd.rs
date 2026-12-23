//! Volume / brightness / status OSD: one fixed 240×44 DIP level-2 pill hanging 12 DIP off the
//! bar on the target monitor.
//!
//! - Window: click-through [`OverlayWindow`] + [`LayeredSurface`], baked shadow in its padding.
//!   Radius `control` (8 ≤ 0.4·44); the fill track is 160×6 DIP with a clamped radius (≤ 2.4).
//!   No circles, no layout animation: the size never changes.
//! - Motion: reveal / hide are [`SurfaceReveal`] position + alpha played with zero-copy ULW
//!   transforms (`hdcSrc = NULL`); a value change springs the drawn fill ([`ValueSpring`]) and
//!   re-renders only the content row. Auto-hide [`OSD_HOLD`] after the last change, waiting on a
//!   one-shot window timer (no frames while it holds); after hiding nothing is subscribed (0 Hz).
//! - With animations off everything snaps.
//!
//! Hosts call [`OsdHost::show`] for every change and [`OsdHost::pump`] whenever the notify
//! message registered with [`OsdHost::set_notify`] arrives.

use std::time::{Duration, Instant};

use aether_types::{Config, DesignTokens, ThemePalette};
use windows::core::Result;
use windows::Win32::Foundation::{HWND, RECT};

use super::{scale_of, thread_gfx, OverlayEvent, OverlayKind, OverlayWindow};
use crate::motion::{self, SurfaceReveal, ValueSpring};
use crate::present::{Frame, LayeredSurface, RectPx};
use crate::scene::{Align, Canvas, Cmd, FontRole, Rect};
use crate::shadow::BakedShadow;

/// Card size in DIPs (fixed).
pub const OSD_SIZE_DIP: (f32, f32) = (240.0, 44.0);
/// Card radius: the `control` radius.
pub const OSD_RADIUS_DIP: f32 = 8.0;
/// Distance from the bar (or the work-area top), in DIPs.
pub const OSD_GAP_DIP: f32 = 12.0;
/// Time the pill stays after the last change.
pub const OSD_HOLD: Duration = Duration::from_millis(1200);
/// Fill track in card-local DIPs.
pub const OSD_TRACK: Rect = Rect::new(42.0, 19.0, 160.0, 6.0);
/// Content row (glyph, track, value) in card-local DIPs: the only part a value change redraws.
const ROW: Rect = Rect::new(10.0, 10.0, 224.0, 24.0);
const GLYPH: Rect = Rect::new(12.0, 12.0, 20.0, 20.0);
const VALUE: Rect = Rect::new(206.0, 12.0, 26.0, 20.0);
const LABEL: Rect = Rect::new(42.0, 12.0, 186.0, 20.0);
/// Reveal travel towards the resting position, in DIPs.
const TRAVEL_DIP: f32 = 8.0;

const GLYPH_MUTED: &str = "\u{E74F}";
const GLYPH_VOLUME: [&str; 4] = ["\u{E992}", "\u{E993}", "\u{E994}", "\u{E995}"];
const GLYPH_BRIGHTNESS: &str = "\u{E706}";

/// What the OSD shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OsdMsg {
    /// Output volume `0..=1`.
    Volume { level: f32, muted: bool },
    /// Display brightness `0..=1`.
    Brightness { level: f32 },
    /// Glyph-only status (e.g. Do not disturb on / off) with a short label.
    Status { glyph: &'static str, label: &'static str },
}

impl OsdMsg {
    fn level(&self) -> Option<f32> {
        match *self {
            OsdMsg::Volume { level, .. } | OsdMsg::Brightness { level } => {
                Some(if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 })
            }
            OsdMsg::Status { .. } => None,
        }
    }

    fn glyph(&self) -> &'static str {
        match *self {
            OsdMsg::Volume { muted: true, .. } => GLYPH_MUTED,
            OsdMsg::Volume { level, .. } => {
                let i = (level.clamp(0.0, 1.0) * 3.0).ceil() as usize;
                GLYPH_VOLUME[i.min(3)]
            }
            OsdMsg::Brightness { .. } => GLYPH_BRIGHTNESS,
            OsdMsg::Status { glyph, .. } => glyph,
        }
    }

    /// Same layout (only the value differs).
    fn same_kind(&self, other: &OsdMsg) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

/// Card rect (physical pixels) for the OSD: centred on `bar` and `OSD_GAP_DIP` below it (above it
/// for a bottom-edge bar); without a bar (`None` or empty), centred at the work-area top. Kept
/// inside `work`. Pure.
pub fn place_osd(bar: Option<RECT>, work: RECT, dpi: u32, edge_top: bool) -> RECT {
    let s = scale_of(dpi);
    let (w, h) = ((OSD_SIZE_DIP.0 * s).ceil() as i32, (OSD_SIZE_DIP.1 * s).ceil() as i32);
    let gap = (OSD_GAP_DIP * s).round() as i32;
    let bar = bar.filter(|b| b.right > b.left && b.bottom > b.top);
    let (cx, top) = match bar {
        Some(b) if edge_top => ((b.left + b.right) / 2, b.bottom + gap),
        Some(b) => ((b.left + b.right) / 2, b.top - gap - h),
        None => ((work.left + work.right) / 2, work.top + gap),
    };
    let (w, h) = (w.min((work.right - work.left).max(1)), h.min((work.bottom - work.top).max(1)));
    let left = (cx - w / 2).clamp(work.left, work.right - w);
    let top = top.clamp(work.top, work.bottom - h);
    RECT { left, top, right: left + w, bottom: top + h }
}

/// Draws the OSD card at `card` (window DIPs) with the fill at `drawn` (`0..=1`). `live`: the fill
/// width is animating (rounded-rect geometry instead of a squircle per frame).
pub fn build_osd_scene<A>(c: &mut Canvas<A>, card: Rect, msg: &OsdMsg, drawn: f32, live: bool) {
    let p = c.pal;
    let surface = c.tokens.surface_hi;
    let bg = ThemePalette::with_alpha(surface, ((surface & 0xFF) as u8).max(0xF2));
    c.fill(card, OSD_RADIUS_DIP, bg);
    c.stroke(card, OSD_RADIUS_DIP, p.border, c.tokens.border_width.max(1.0));
    let at = |r: Rect| Rect::new(card.x + r.x, card.y + r.y, r.w, r.h);
    let muted = matches!(msg, OsdMsg::Volume { muted: true, .. });
    c.text(at(GLYPH), msg.glyph(), FontRole::Icon, if muted { p.muted } else { p.text }, Align::Center);
    match msg.level() {
        Some(level) => {
            let track = at(OSD_TRACK);
            let r = track.clamped_radius(3.0);
            c.fill(track, r, p.pill_hover);
            let w = (track.w * drawn.clamp(0.0, 1.0)).round();
            if w >= 1.0 {
                let fill = Rect::new(track.x, track.y, w, track.h);
                c.fill_live(fill, r, if muted { p.muted } else { p.accent }, live);
            }
            let pct = format!("{}", (level * 100.0).round() as u32);
            c.text(at(VALUE), pct, FontRole::Small, p.muted, Align::Right);
        }
        None => {
            if let OsdMsg::Status { label, .. } = msg {
                c.text(at(LABEL), *label, FontRole::Body, p.text, Align::Left);
            }
        }
    }
}

/// Where the OSD window sits (physical pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Placed {
    /// Card plus shadow margin.
    window: RECT,
    dpi: u32,
    /// Reveal travel in pixels (negative: slides down into place below a top bar).
    travel_px: f32,
}

/// The OSD window of one UI thread.
pub struct OsdHost {
    window: OverlayWindow,
    surface: LayeredSurface,
    shadow: Option<BakedShadow>,
    reveal: SurfaceReveal,
    value: ValueSpring,
    msg: Option<OsdMsg>,
    placed: Option<Placed>,
    tokens: DesignTokens,
    hide_at: Option<Instant>,
    hold: Duration,
    closing: bool,
}

impl Default for OsdHost {
    fn default() -> Self {
        Self {
            window: OverlayWindow::new(OverlayKind::ClickThrough),
            surface: LayeredSurface::default(),
            shadow: None,
            reveal: SurfaceReveal::default(),
            value: ValueSpring::new(0.0),
            msg: None,
            placed: None,
            tokens: DesignTokens::from_config(&Config::default()),
            hide_at: None,
            hold: OSD_HOLD,
            closing: false,
        }
    }
}

impl std::fmt::Debug for OsdHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OsdHost").field("msg", &self.msg).field("placed", &self.placed).field("closing", &self.closing).finish_non_exhaustive()
    }
}

impl OsdHost {
    /// Posts `msg` to `owner` whenever the OSD needs a [`Self::pump`].
    pub fn set_notify(&mut self, owner: HWND, msg: u32) {
        self.window.set_notify(owner, msg);
    }

    /// Theme / scale tokens used from the next frame on.
    pub fn set_tokens(&mut self, tokens: &DesignTokens) {
        if self.tokens != *tokens {
            self.tokens = tokens.clone();
            self.shadow = None;
            self.surface.reset();
        }
    }

    pub fn is_visible(&self) -> bool {
        self.msg.is_some() && !self.closing
    }

    pub fn hwnd(&self) -> Option<HWND> {
        self.window.hwnd()
    }

    /// Shows `msg` below `anchor_bar_px` (an empty rect: no bar on that monitor) on the monitor
    /// whose work area is `work_px`, or updates the visible pill, and restarts the hold.
    pub fn show(&mut self, anchor_bar_px: RECT, work_px: RECT, dpi: u32, edge_top: bool, msg: OsdMsg) -> Result<()> {
        let animate = motion::enabled();
        self.reveal.set_animate(animate);
        self.value.set_animate(animate);
        let dpi = dpi.max(96);
        let s = scale_of(dpi);
        let margin = crate::shadow::baked_margin_px(dpi);
        let card = place_osd(Some(anchor_bar_px), work_px, dpi, edge_top);
        let placed = Placed {
            window: RECT { left: card.left - margin, top: card.top - margin, right: card.right + margin, bottom: card.bottom + margin },
            dpi,
            travel_px: TRAVEL_DIP * s * if edge_top { -1.0 } else { 1.0 },
        };
        let shown = self.window.is_shown() && self.msg.is_some();
        let relayout = !shown || self.placed != Some(placed) || self.msg.is_none_or(|m| !m.same_kind(&msg) || m.glyph() != msg.glyph());
        match msg.level() {
            Some(l) if shown && self.msg.is_some_and(|m| m.same_kind(&msg)) => self.value.set_external(l),
            Some(l) => self.value.snap(l),
            None => {}
        }
        let value_changed = self.msg.and_then(|m| m.level()) != msg.level();
        self.msg = Some(msg);
        self.placed = Some(placed);
        self.hide_at = Some(Instant::now() + self.hold);
        if self.closing || !shown {
            self.closing = false;
            self.reveal.show();
        }
        self.window.ensure_created()?;
        self.window.cancel_wake();
        if relayout {
            self.render(None)?;
        } else if value_changed {
            self.render(Some(self.row_px()))?;
        }
        if !self.window.is_shown() {
            self.window.show_raised();
        }
        self.schedule();
        Ok(())
    }

    /// Hides at once (no animation), dropping every subscription, surface backing, and timer.
    pub fn hide_now(&mut self) {
        self.reveal.snap(false);
        self.closing = false;
        self.msg = None;
        self.hide_at = None;
        self.window.hide();
        self.surface.reset();
        self.shadow = None;
    }

    /// Drains queued frames: plays the reveal, the value spring and the auto-hide. Returns whether
    /// anything still moves (a holding pill waits on a timer and reports `false`).
    pub fn pump(&mut self) -> bool {
        let mut frame = false;
        for ev in self.window.drain() {
            if ev == OverlayEvent::Frame {
                frame = true;
            }
        }
        if frame {
            self.step(self.window.frame_dt());
        }
        self.moving()
    }

    fn moving(&self) -> bool {
        self.reveal.is_moving() || self.value.is_moving()
    }

    /// One frame of `dt` seconds.
    fn step(&mut self, dt: f32) {
        if self.msg.is_none() {
            return;
        }
        if self.reveal.step(dt) || self.closing {
            self.transform();
        }
        if self.value.is_moving() && !self.closing {
            self.value.step(dt);
            let _ = self.render(Some(self.row_px()));
        }
        if self.closing && self.reveal.is_hidden() {
            self.hide_now();
            return;
        }
        if !self.closing && self.hide_at.is_some_and(|t| Instant::now() >= t) {
            self.closing = true;
            self.reveal.hide();
            if !self.reveal.is_moving() {
                self.hide_now();
                return;
            }
        }
        self.schedule();
    }

    /// Frames while something moves; otherwise one timer for the hold deadline (0 Hz).
    fn schedule(&mut self) {
        if self.moving() || self.closing {
            self.window.start_frames();
        } else {
            self.window.stop_frames();
            let left = self.hide_at.map_or(Duration::ZERO, |t| t.saturating_duration_since(Instant::now()));
            self.window.wake_after(left.as_millis().min(u128::from(u32::MAX)) as u32);
        }
    }

    fn pose(&self) -> ((i32, i32), u8) {
        let Some(p) = self.placed else { return ((0, 0), 0) };
        let dy = self.reveal.offset(p.travel_px);
        ((p.window.left, p.window.top + dy.round() as i32), self.reveal.alpha())
    }

    /// Moves / fades the committed frame without redrawing.
    fn transform(&self) -> bool {
        let (pos, alpha) = self.pose();
        self.window.hwnd().is_some_and(|h| self.surface.transform(h, Some(pos), alpha))
    }

    /// The content row in window pixels.
    fn row_px(&self) -> RectPx {
        let Some(p) = self.placed else { return RectPx::default() };
        let s = scale_of(p.dpi);
        let m = crate::shadow::baked_margin_px(p.dpi) as f32 / s;
        RectPx::from_dip(Rect::new(ROW.x + m, ROW.y + m, ROW.w, ROW.h), p.dpi)
    }

    fn scene(&mut self) -> Option<(Vec<Cmd>, Placed)> {
        let (msg, p) = (self.msg?, self.placed?);
        let s = scale_of(p.dpi);
        let radius_px = (OSD_RADIUS_DIP * s).round() as i32;
        if self.shadow.as_ref().is_none_or(|sh| sh.margin_px() != crate::shadow::baked_margin_px(p.dpi)) {
            self.shadow = Some(BakedShadow::new(radius_px, p.dpi, self.tokens.shadow_strength));
        }
        let shadow = self.shadow.as_ref()?;
        let m = shadow.margin_px() as f32 / s;
        let card = Rect::new(m, m, (p.window.right - p.window.left) as f32 / s - 2.0 * m, (p.window.bottom - p.window.top) as f32 / s - 2.0 * m);
        let mut c: Canvas<()> = Canvas::new(self.tokens.clone(), None);
        c.cmds.extend(shadow.cmds(card));
        build_osd_scene(&mut c, card, &msg, self.value.drawn(), self.value.is_moving());
        Some((c.cmds, p))
    }

    /// Renders and commits at the current pose; `dirty` limits it to a rect.
    fn render(&mut self, dirty: Option<RectPx>) -> Result<()> {
        let Some(hwnd) = self.window.hwnd() else { return Ok(()) };
        let Some((cmds, p)) = self.scene() else { return Ok(()) };
        let gfx = thread_gfx()?;
        let (pos, alpha) = self.pose();
        let frame = Frame {
            pos: Some(pos),
            alpha,
            dirty,
            ..Frame::new(p.window.right - p.window.left, p.window.bottom - p.window.top, p.dpi, &self.tokens, &cmds)
        };
        if let Err(e) = self.surface.present(&gfx, hwnd, &frame) {
            self.surface.reset();
            return Err(e);
        }
        Ok(())
    }
}

impl Drop for OsdHost {
    fn drop(&mut self) {
        self.window.cancel_wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay::test_util::assert_circle_free;
    use crate::pacer::{self, FrameInfo, WM_AETHER_FRAME};
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, PeekMessageW, SendMessageW, MSG, PM_REMOVE};

    const WORK: RECT = RECT { left: 0, top: 0, right: 2560, bottom: 1400 };
    const BAR: RECT = RECT { left: 0, top: 0, right: 2560, bottom: 48 };

    #[test]
    fn placement_hangs_12_dip_off_the_bar_or_the_work_area_top() {
        let r = place_osd(Some(BAR), WORK, 144, true);
        assert_eq!((r.right - r.left, r.bottom - r.top), (360, 66));
        assert_eq!(r.top, 48 + 18);
        assert_eq!((r.left + r.right) / 2, 1280);
        let bottom_bar = RECT { left: 0, top: 1352, right: 2560, bottom: 1400 };
        let r = place_osd(Some(bottom_bar), WORK, 96, false);
        assert_eq!(r.bottom, 1352 - 12);
        let r = place_osd(None, RECT { left: -1920, top: 0, right: 0, bottom: 1040 }, 96, true);
        assert_eq!((r.top, (r.left + r.right) / 2), (12, -960));
        let r = place_osd(Some(RECT::default()), WORK, 96, true);
        assert_eq!(r.top, 12, "an empty bar rect means no bar");
        let r = place_osd(Some(RECT { left: 2500, top: 0, right: 2560, bottom: 30 }), WORK, 96, true);
        assert_eq!(r.right, 2560, "kept on screen");
    }

    #[test]
    fn scene_is_circle_free_with_control_radius_and_a_thin_track() {
        let tokens = DesignTokens::from_config(&Config::default());
        for (msg, live) in [
            (OsdMsg::Volume { level: 0.42, muted: false }, true),
            (OsdMsg::Volume { level: 1.0, muted: true }, false),
            (OsdMsg::Brightness { level: 0.0 }, false),
            (OsdMsg::Status { glyph: "\u{E708}", label: "Do not disturb" }, false),
        ] {
            let mut c: Canvas<()> = Canvas::new(tokens.clone(), None);
            let card = Rect::new(12.0, 12.0, OSD_SIZE_DIP.0, OSD_SIZE_DIP.1);
            build_osd_scene(&mut c, card, &msg, msg.level().unwrap_or(0.0), live);
            assert_circle_free(&c.cmds);
            for cmd in &c.cmds {
                if let Some((r, radius)) = cmd.rounded_shape() {
                    assert!(radius <= OSD_RADIUS_DIP);
                    if r.h <= 6.0 {
                        assert!(radius <= 2.4 + 1e-4, "track radius {radius}");
                    }
                }
            }
        }
        let mut c: Canvas<()> = Canvas::new(tokens, None);
        build_osd_scene(&mut c, Rect::new(0.0, 0.0, 240.0, 44.0), &OsdMsg::Volume { level: 0.5, muted: false }, 0.5, true);
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::FillRectLive { rect, .. } if rect.w == 80.0)));
    }

    fn send_frame(hwnd: HWND, dt: f32) {
        let (wp, lp) = FrameInfo { dt, hz: 60.0, frame: 1 }.pack();
        // SAFETY: same-thread message to our own window.
        unsafe {
            SendMessageW(hwnd, WM_AETHER_FRAME, Some(WPARAM(wp)), Some(LPARAM(lp)));
        }
    }

    fn p99(mut ms: Vec<f64>) -> f64 {
        ms.sort_by(f64::total_cmp);
        ms[ms.len() * 99 / 100]
    }

    #[test]
    fn reveal_is_transform_only_value_frames_are_dirty_and_it_hides_to_0_hz() {
        let _g = pacer::test_guard();
        let mut osd = OsdHost::default();
        osd.show(BAR, WORK, 144, true, OsdMsg::Volume { level: 0.3, muted: false }).unwrap();
        let hwnd = osd.hwnd().unwrap();
        assert!(osd.window.is_shown() && osd.surface.has_frame());

        // Reveal / hide frames only move the committed bitmap: <= 0.3 ms.
        let mut best = f64::INFINITY;
        for _ in 0..3 {
            let ms: Vec<f64> = (0..300)
                .map(|i| {
                    osd.reveal.snap(i % 2 == 0);
                    let t0 = Instant::now();
                    osd.transform();
                    t0.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            best = best.min(p99(ms));
            if best <= 0.3 {
                break;
            }
        }
        eprintln!("OSD transform p99={best:.3}ms");
        // Timing gates are release-build gates (`cargo test --release`); debug builds share the CPU.
        assert!(cfg!(debug_assertions) || best <= 0.3, "OSD transform p99={best:.3}ms exceeded 0.3ms");
        osd.reveal.snap(true);

        // A value change redraws only the content row: <= 1.0 ms.
        let mut best = f64::INFINITY;
        for _ in 0..3 {
            let ms: Vec<f64> = (0..300)
                .map(|i| {
                    osd.value.snap(if i % 2 == 0 { 0.3 } else { 0.7 });
                    let t0 = Instant::now();
                    osd.render(Some(osd.row_px())).unwrap();
                    t0.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            best = best.min(p99(ms));
            if best <= 1.0 {
                break;
            }
        }
        eprintln!("OSD value dirty p99={best:.3}ms");
        assert!(cfg!(debug_assertions) || best <= 1.0, "OSD value frame p99={best:.3}ms exceeded 1.0ms");

        // Springs the drawn value on paced frames, then holds on a timer with no subscription.
        osd.show(BAR, WORK, 144, true, OsdMsg::Volume { level: 0.9, muted: false }).unwrap();
        if motion::enabled() {
            assert!(osd.value.is_moving() && osd.window.subscribed());
        }
        for _ in 0..120 {
            send_frame(hwnd, 1.0 / 60.0);
            osd.pump();
        }
        assert!(!osd.moving() && !osd.window.subscribed(), "holding: 0 Hz");
        assert_eq!(osd.value.drawn(), 0.9);

        // Auto-hide after the hold, on real timer and pacer messages.
        osd.hold = Duration::from_millis(30);
        osd.show(BAR, WORK, 144, true, OsdMsg::Brightness { level: 0.5 }).unwrap();
        let end = Instant::now() + Duration::from_secs(3);
        while osd.msg.is_some() && Instant::now() < end {
            // SAFETY: pumps this thread's queue for our own window.
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            osd.pump();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(osd.msg.is_none() && !osd.window.is_shown(), "auto-hidden");
        assert!(!osd.window.subscribed());
        assert_eq!(pacer::subscribers(), 0, "0 Hz after hide");
        osd.hide_now();
    }
}
