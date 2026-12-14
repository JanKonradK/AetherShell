//! Capture pop-up card: a never-activating card that pops up above the Dock stack, the bar pill or
//! the screen corner when a screenshot, download or recording lands.
//!
//! - 288 DIP wide: 256x144 rounded thumbnail (r 8, drag source), title, muted meta line and a
//!   Copy · Open · Reveal · Search row. Zero circles or arcs.
//! - Enter: `POP` spring, 12 DIP rise + fade-in. Exit: 160 ms ease-out, 6 DIP + fade-out. Both are
//!   cached ULW transforms (no redraws); the shadow moves in lockstep.
//! - 6 s TTL, paused while hovered; a new capture replaces the content with a small re-pop, and
//!   three or more within 2 s collapse into one "3 new screenshots" stack card.
//! - Kinds are mirrored here ([`CaptureKind`]) so `aether-ui` stays independent of `aether-system`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use aether_types::{DesignTokens, ThemePalette};
use windows::core::Result;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromRect, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXDRAG, SM_CYDRAG};

use crate::pacer::RateCap;

use super::{
    GAME_RATE_CAP, card_radius_px, clamp_into, phys_size, popup_card, present_popup, scale_of, sync_shadow, to_dip, to_win_rect, Curve,
    OverlayEvent, OverlayKind, OverlayWindow, Pose, Transit, EXIT_MS,
};
use crate::gfx::Gfx;
use crate::motion::preset;
use crate::present::LayeredSurface;
use crate::scene::{hit_test, Align, BitmapData, Canvas, FontRole, Rect};
use crate::shadow::ShadowHost;
use crate::widgets::{Button, ButtonStyle};

pub const CARD_W: f32 = 288.0;
pub const THUMB_W: f32 = 256.0;
pub const THUMB_H: f32 = 144.0;
pub const THUMB_R: f32 = 8.0;
/// Time on screen without hover.
pub const TTL: Duration = Duration::from_secs(6);
/// Captures within this window count towards a burst.
pub const BURST_WINDOW: Duration = Duration::from_secs(2);
/// Captures in [`BURST_WINDOW`] that collapse into one stack card.
pub const BURST_MIN: usize = 3;
const PAD: f32 = 16.0;
const GAP: f32 = 12.0;
const BUTTON_H: f32 = 32.0;
const BUTTON_GAP: f32 = 8.0;
const CLOSE: f32 = 24.0;
/// Distance between the anchor and the card, in DIPs.
const ANCHOR_GAP: f32 = 8.0;
/// Distance from the work-area corner, in DIPs.
const MARGIN: f32 = 16.0;
const ENTER_DY: f32 = 12.0;
const REPOP_DY: f32 = 4.0;
const EXIT_DY: f32 = 6.0;
const HOVER_POLL: Duration = Duration::from_millis(500);

/// What landed; mirrors the watcher's drop kinds without depending on `aether-system`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CaptureKind {
    #[default]
    Screenshot,
    Download,
    Recording,
}

impl CaptureKind {
    fn glyph(self) -> &'static str {
        match self {
            Self::Screenshot => "\u{E722}",
            Self::Download => "\u{E896}",
            Self::Recording => "\u{E714}",
        }
    }

    fn plural(self) -> &'static str {
        match self {
            Self::Screenshot => "screenshots",
            Self::Download => "downloads",
            Self::Recording => "recordings",
        }
    }
}

/// Content of one card. `thumb` keys must be unique per image (bitmaps are cached by key).
#[derive(Debug, Clone, Default)]
pub struct CaptureCard {
    pub kind: CaptureKind,
    pub path: String,
    pub title: String,
    pub meta: String,
    pub thumb: Option<BitmapData>,
}

impl CaptureCard {
    fn valid_thumb(&self) -> Option<&BitmapData> {
        self.thumb
            .as_ref()
            .filter(|b| b.width > 0 && b.height > 0 && b.bgra.len() >= b.width as usize * b.height as usize * 4)
    }
}

/// Where the card pops up from (physical pixels / monitor).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Anchor {
    /// Dock Screenshots/Downloads stack tile.
    DockTile(RECT),
    /// Bar media/shots pill.
    BarPill(RECT),
    /// Bottom-right of this monitor's work area.
    Corner(HMONITOR),
}

/// What the user asked for; the host acts on [`CaptureCardHost::current`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardAction {
    Copy,
    /// The thumbnail was dragged past the system drag threshold: start an OLE file drag.
    Drag,
    Open,
    Reveal,
    Search,
    Dismiss,
}

/// Interactive region of the card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardHit {
    Thumb,
    Action(CardAction),
}

const ROW: [(CardAction, &str); 4] = [
    (CardAction::Copy, "Copy"),
    (CardAction::Open, "Open"),
    (CardAction::Reveal, "Reveal"),
    (CardAction::Search, "Search"),
];

fn title_h(tokens: &DesignTokens) -> f32 {
    (tokens.body_size * 1.5).ceil()
}

fn meta_h(tokens: &DesignTokens) -> f32 {
    (tokens.small_size * 1.5).ceil()
}

/// Card size in DIPs.
pub fn card_size(tokens: &DesignTokens) -> (f32, f32) {
    (CARD_W, PAD + THUMB_H + GAP + title_h(tokens) + meta_h(tokens) + GAP + BUTTON_H + PAD)
}

/// Thumbnail fitted inside the slot at its own aspect ratio (letterboxed, never cropped or stretched).
fn fit(slot: Rect, w: u32, h: u32) -> Rect {
    let k = (slot.w / w as f32).min(slot.h / h as f32);
    let (fw, fh) = (w as f32 * k, h as f32 * k);
    Rect::new(slot.x + (slot.w - fw) * 0.5, slot.y + (slot.h - fh) * 0.5, fw, fh)
}

/// Build the card scene; `burst` > 1 draws the collapsed stack variant. `mouse` is in card DIPs.
pub fn build_capture_card_scene(
    tokens: &DesignTokens,
    card: &CaptureCard,
    burst: usize,
    mouse: Option<(f32, f32)>,
    pressed: Option<CardHit>,
) -> Canvas<CardHit> {
    let mut c = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let (w, h) = card_size(tokens);
    let root = Rect::new(0.0, 0.0, w, h);
    popup_card(&mut c, root, p.border);
    let slot = Rect::new(PAD, PAD, THUMB_W, THUMB_H);
    let stacked = burst >= BURST_MIN;
    if stacked {
        // A two-layer pile peeking above the thumbnail: offset fills, no borders.
        for (k, fill) in [(2.0, p.pill_hover), (1.0, p.pill_bg)] {
            let inset = 8.0 * k;
            let pile = Rect::new(slot.x + inset, slot.y - 4.0 * k, slot.w - 2.0 * inset, slot.h);
            c.fill(pile, THUMB_R, fill);
        }
    }
    c.fill(slot, THUMB_R, p.pill_bg);
    match card.valid_thumb() {
        Some(bmp) => {
            c.bitmap_rounded(fit(slot, bmp.width, bmp.height), THUMB_R, bmp.clone());
        }
        None => c.text(slot, card.kind.glyph(), FontRole::Icon, p.muted, Align::Center),
    }
    c.hit(slot, CardHit::Thumb);

    let hovered = mouse.is_some_and(|m| root.contains(m));
    if hovered {
        let close = Rect::new(slot.right() - CLOSE - 6.0, slot.y + 6.0, CLOSE, CLOSE);
        let hot = c.hovered(&close);
        let bg = ThemePalette::with_alpha(c.tokens.surface_hi, if hot { 0xFF } else { 0xE0 });
        c.fill(close, 6.0, bg);
        c.text(close, "\u{E711}", FontRole::Icon, if hot { p.text } else { p.muted }, Align::Center);
        c.hit(close, CardHit::Action(CardAction::Dismiss));
    }

    let text_w = THUMB_W;
    let ty = slot.bottom() + GAP;
    let title = if stacked { format!("{burst} new {}", card.kind.plural()) } else { card.title.clone() };
    c.text(Rect::new(PAD, ty, text_w, title_h(tokens)), title, FontRole::Body, p.text, Align::Left);
    let meta = if stacked { "Latest shown · Open in Hub for all".to_string() } else { card.meta.clone() };
    if !meta.is_empty() {
        c.text(Rect::new(PAD, ty + title_h(tokens), text_w, meta_h(tokens)), meta, FontRole::Small, p.muted, Align::Left);
    }

    let by = ty + title_h(tokens) + meta_h(tokens) + GAP;
    let bw = (THUMB_W - BUTTON_GAP * (ROW.len() as f32 - 1.0)) / ROW.len() as f32;
    for (i, (action, label)) in ROW.iter().enumerate() {
        let r = Rect::new(PAD + i as f32 * (bw + BUTTON_GAP), by, bw, BUTTON_H);
        let down = pressed == Some(CardHit::Action(*action)) && c.hovered(&r);
        Button::new(label, ButtonStyle::Secondary)
            .press(f32::from(u8::from(down)))
            .draw(&mut c, r, Some(CardHit::Action(*action)));
    }
    c
}

/// Where the card goes, in physical pixels, and whether it rises into place (it sits above its
/// anchor) or drops into place (below it).
pub fn place_card(anchor: Anchor, anchor_rect: Rect, work: Rect, size_px: (f32, f32), dpi: u32) -> (Rect, bool) {
    let s = scale_of(dpi);
    let (w, h) = size_px;
    let gap = (ANCHOR_GAP * s).round();
    let cx = anchor_rect.x + anchor_rect.w * 0.5 - w * 0.5;
    let (r, rises) = match anchor {
        Anchor::DockTile(_) => {
            let above = anchor_rect.y - gap - h;
            if above >= work.y {
                (Rect::new(cx, above, w, h), true)
            } else {
                (Rect::new(cx, anchor_rect.bottom() + gap, w, h), false)
            }
        }
        Anchor::BarPill(_) => {
            let pill_low = anchor_rect.y + anchor_rect.h * 0.5 > work.y + work.h * 0.5;
            if pill_low {
                (Rect::new(cx, anchor_rect.y - gap - h, w, h), true)
            } else {
                (Rect::new(cx, anchor_rect.bottom() + gap, w, h), false)
            }
        }
        Anchor::Corner(_) => {
            let m = (MARGIN * s).round();
            (Rect::new(work.right() - m - w, work.bottom() - m - h, w, h), true)
        }
    };
    (clamp_into(r, work), rises)
}

/// Work area and DPI of the monitor an anchor lives on, plus the anchor rect.
fn resolve(anchor: Anchor) -> (Rect, Rect, u32) {
    let to_rect = |r: RECT| Rect::new(r.left as f32, r.top as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let (mon, anchor_rect) = match anchor {
        // SAFETY: plain monitor lookup from a rect value.
        Anchor::DockTile(r) | Anchor::BarPill(r) => (unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) }, to_rect(r)),
        Anchor::Corner(m) => (m, Rect::default()),
    };
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let (mut dx, mut dy) = (96u32, 96u32);
    // SAFETY: monitor queries writing into sized locals; failures keep the defaults.
    unsafe {
        let _ = GetMonitorInfoW(mon, &mut mi);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
    }
    (to_rect(mi.rcWork), anchor_rect, dx.max(96))
}

/// Records a capture at `now` and returns how many landed within [`BURST_WINDOW`].
fn note_burst(times: &mut VecDeque<Instant>, now: Instant) -> usize {
    times.push_back(now);
    while times.front().is_some_and(|t| now.saturating_duration_since(*t) > BURST_WINDOW) {
        times.pop_front();
    }
    times.len()
}

/// Physical rect, DPI and travel direction of the shown card.
#[derive(Debug, Clone, Copy)]
struct Placement {
    rect: RECT,
    dpi: u32,
    rises: bool,
}

/// Never-activating host of one [`CaptureCard`] with a companion shadow.
pub struct CaptureCardHost {
    window: OverlayWindow,
    surface: LayeredSurface,
    shadow: ShadowHost,
    item: Option<CaptureCard>,
    burst: VecDeque<Instant>,
    burst_n: usize,
    deadline: Option<Instant>,
    hover_since: Option<Instant>,
    mouse: Option<(f32, f32)>,
    /// Region under the pointer, to repaint only when it changes.
    hot: Option<CardHit>,
    pressed: Option<CardHit>,
    drag_from: Option<(i32, i32)>,
    placement: Option<Placement>,
    closing: bool,
}

impl Default for CaptureCardHost {
    fn default() -> Self {
        Self {
            window: OverlayWindow::new(OverlayKind::NoActivate),
            surface: LayeredSurface::default(),
            shadow: ShadowHost::default(),
            item: None,
            burst: VecDeque::new(),
            burst_n: 1,
            deadline: None,
            hover_since: None,
            mouse: None,
            hot: None,
            pressed: None,
            drag_from: None,
            placement: None,
            closing: false,
        }
    }
}

impl CaptureCardHost {
    pub fn hwnd(&self) -> Option<HWND> {
        self.window.hwnd()
    }

    /// Post `msg` to `owner` when input is waiting; the owner then calls [`Self::pump`].
    pub fn set_notify(&self, owner: HWND, msg: u32) {
        self.window.set_notify(owner, msg);
    }

    /// The card the last [`CardAction`] refers to (the latest capture of a burst).
    pub fn current(&self) -> Option<&CaptureCard> {
        self.item.as_ref()
    }

    /// Showing and not on its way out.
    pub fn is_visible(&self) -> bool {
        self.item.is_some() && !self.closing
    }

    /// Captures in the current burst (1 when not bursting).
    pub fn burst(&self) -> usize {
        self.burst_n
    }

    /// Caps the card's motion at 60 Hz while it floats over a focused game (the game keeps the
    /// CPU and the display's cadence); `false` restores the monitor rate.
    pub fn set_over_game(&self, over_game: bool) {
        self.window.set_rate_cap(if over_game { GAME_RATE_CAP } else { RateCap::Monitor });
    }

    /// Show `card`, replacing any visible one with a small re-pop. Never takes focus.
    pub fn show(&mut self, gfx: &Gfx, tokens: &DesignTokens, card: CaptureCard, anchor: Anchor) -> Result<()> {
        let now = Instant::now();
        let n = note_burst(&mut self.burst, now);
        self.burst_n = if n >= BURST_MIN { n } else { 1 };
        let repop = self.is_visible();
        self.item = Some(card);
        self.closing = false;
        self.deadline = Some(now + TTL);
        let (work, anchor_rect, dpi) = resolve(anchor);
        let (placed, rises) = place_card(anchor, anchor_rect, work, phys_size(card_size(tokens), dpi), dpi);
        let rect = to_win_rect(placed);
        self.placement = Some(Placement { rect, dpi, rises });
        self.window.ensure_created()?;
        let s = scale_of(dpi);
        let dir = if rises { 1.0 } else { -1.0 };
        let from = if repop {
            let cur = self.window.pose();
            Pose::new(0.0, cur.dy + dir * REPOP_DY * s, cur.alpha)
        } else {
            Pose::new(0.0, dir * ENTER_DY * s, 0.0)
        };
        self.window.begin_transit(Transit::new((rect.left, rect.top), from, Pose::REST, Curve::Spring(preset::POP)));
        if let Err(e) = self.paint(gfx, tokens) {
            self.surface.reset();
            self.hide_now();
            return Err(e);
        }
        self.window.attach_shadow(&self.shadow);
        Ok(())
    }

    /// Expire the card; returns the delay until the next tick is needed (`None` when idle).
    /// Expiry waits while the pointer rests on the card.
    pub fn tick(&mut self, now: Instant) -> Option<Duration> {
        let deadline = self.deadline.filter(|_| self.is_visible())?;
        if self.hover_since.is_some() {
            return Some(HOVER_POLL);
        }
        if now >= deadline {
            self.dismiss();
            return None;
        }
        Some(deadline - now)
    }

    /// Fade the card out (160 ms ease-out, 6 DIP), keeping [`Self::current`] until it is gone.
    pub fn dismiss(&mut self) {
        if !self.is_visible() {
            return;
        }
        self.closing = true;
        self.deadline = None;
        self.hover_since = None;
        self.mouse = None;
        self.pressed = None;
        self.drag_from = None;
        let Some(pl) = self.placement.filter(|_| self.window.hwnd().is_some()) else {
            self.hide_now();
            return;
        };
        let s = scale_of(pl.dpi);
        let from = self.window.pose();
        let dir = if pl.rises { -1.0 } else { 1.0 };
        let to = Pose::new(0.0, from.dy + dir * EXIT_DY * s, 0.0);
        let curve = Curve::EaseOut(Duration::from_millis(EXIT_MS));
        self.window.begin_transit(Transit::new((pl.rect.left, pl.rect.top), from, to, curve).hiding());
        self.window.attach_shadow(&self.shadow);
        if !self.window.transit_active() {
            self.hide_now();
        }
    }

    /// Hide at once and forget the card.
    pub fn hide_now(&mut self) {
        self.window.hide();
        self.shadow.hide();
        self.item = None;
        self.closing = false;
        self.deadline = None;
        self.hover_since = None;
        self.mouse = None;
        self.pressed = None;
        self.drag_from = None;
    }

    /// Process queued input; returns the action the user took, if any.
    pub fn pump(&mut self, gfx: &Gfx, tokens: &DesignTokens) -> Option<CardAction> {
        let events = self.window.drain();
        let mut out = None;
        let mut dirty = false;
        for ev in events {
            if let Some(a) = self.apply(tokens, ev, Instant::now(), &mut dirty) {
                out = Some(a);
                break;
            }
        }
        match out {
            Some(CardAction::Drag | CardAction::Copy) | None if dirty && self.is_visible() => {
                if self.paint(gfx, tokens).is_err() {
                    self.surface.reset();
                }
            }
            Some(CardAction::Drag | CardAction::Copy) | None => {}
            Some(_) => self.dismiss(),
        }
        out
    }

    fn hit_at(&self, tokens: &DesignTokens, px: (i32, i32)) -> Option<CardHit> {
        let item = self.item.as_ref()?;
        let pt = to_dip(px, self.placement.map_or(96, |p| p.dpi));
        hit_test(&build_capture_card_scene(tokens, item, self.burst_n, Some(pt), None).hits, pt)
    }

    /// Ends a hover pause, pushing the deadline back by the time spent hovering.
    fn resume(&mut self, now: Instant) {
        if let (Some(t0), Some(d)) = (self.hover_since.take(), self.deadline.as_mut()) {
            *d += now.saturating_duration_since(t0);
        }
    }

    fn apply(&mut self, tokens: &DesignTokens, ev: OverlayEvent, now: Instant, dirty: &mut bool) -> Option<CardAction> {
        if !self.is_visible() {
            if ev == OverlayEvent::TransitDone && self.closing {
                self.hide_now();
            }
            return None;
        }
        match ev {
            OverlayEvent::MouseMove(x, y) => {
                if self.hover_since.is_none() {
                    self.hover_since = Some(now);
                }
                let hot = self.hit_at(tokens, (x, y));
                *dirty |= self.mouse.is_none() || hot != self.hot;
                self.hot = hot;
                self.mouse = Some(to_dip((x, y), self.placement.map_or(96, |p| p.dpi)));
                if let Some((x0, y0)) = self.drag_from {
                    // SAFETY: plain metric queries.
                    let (tx, ty) = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
                    if (x - x0).abs() > tx.max(1) || (y - y0).abs() > ty.max(1) {
                        self.drag_from = None;
                        self.pressed = None;
                        *dirty = true;
                        return Some(CardAction::Drag);
                    }
                }
            }
            OverlayEvent::MouseLeave => {
                self.mouse = None;
                self.hot = None;
                self.pressed = None;
                self.drag_from = None;
                self.resume(now);
                *dirty = true;
            }
            OverlayEvent::LeftDown(x, y) => {
                self.pressed = self.hit_at(tokens, (x, y));
                self.drag_from = (self.pressed == Some(CardHit::Thumb)).then_some((x, y));
                *dirty = true;
            }
            OverlayEvent::LeftUp(x, y) => {
                self.drag_from = None;
                let pressed = self.pressed.take();
                *dirty = true;
                if pressed.is_some() && self.hit_at(tokens, (x, y)) == pressed {
                    return match pressed? {
                        CardHit::Thumb => Some(CardAction::Open),
                        CardHit::Action(a) => Some(a),
                    };
                }
            }
            OverlayEvent::RightDown(_, _)
            | OverlayEvent::RightUp(_, _)
            | OverlayEvent::Key(_)
            | OverlayEvent::Char(_)
            | OverlayEvent::Wheel(_)
            | OverlayEvent::Frame
            | OverlayEvent::TransitDone => {}
            OverlayEvent::Dismiss => return Some(CardAction::Dismiss),
        }
        None
    }

    fn paint(&mut self, gfx: &Gfx, tokens: &DesignTokens) -> Result<()> {
        let (Some(item), Some(pl)) = (self.item.as_ref(), self.placement) else {
            return Ok(());
        };
        let canvas = build_capture_card_scene(tokens, item, self.burst_n, self.mouse, self.pressed);
        present_popup(&mut self.surface, gfx, &self.window, pl.rect, pl.dpi, &canvas)?;
        let (w, h) = card_size(tokens);
        let radius = card_radius_px(tokens, Rect::new(0.0, 0.0, w, h), pl.dpi);
        sync_shadow(&mut self.shadow, &self.window, pl.rect, radius, tokens.shadow_strength);
        self.window.show_raised();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;
    use crate::scene::Cmd;

    fn bmp(w: u32, h: u32) -> BitmapData {
        BitmapData { key: 9, width: w, height: h, bgra: vec![0xFF; (w * h * 4) as usize].into() }
    }

    fn card(thumb: Option<BitmapData>) -> CaptureCard {
        CaptureCard {
            kind: CaptureKind::Screenshot,
            path: r"C:\Shots\a.png".into(),
            title: "Screenshot 2026-12-02 101500.png".into(),
            meta: "Just now · 2560×1440".into(),
            thumb,
        }
    }

    #[test]
    fn no_circles_in_any_card_variant() {
        let t = tokens();
        let (w, h) = card_size(&t);
        assert_eq!(w, CARD_W);
        for (thumb, burst, mouse) in [
            (Some(bmp(320, 180)), 1, None),
            (Some(bmp(90, 160)), 1, Some((w - 30.0, 30.0))),
            (None, 1, Some((40.0, h - 30.0))),
            (Some(bmp(320, 180)), 4, Some((150.0, 80.0))),
        ] {
            let c = build_capture_card_scene(&t, &card(thumb), burst, mouse, Some(CardHit::Action(CardAction::Copy)));
            assert_circle_free(&c.cmds);
            for (r, _) in &c.hits {
                assert!(inside(*r, Rect::new(0.0, 0.0, w, h)), "{r:?}");
            }
            for want in [CardAction::Copy, CardAction::Open, CardAction::Reveal, CardAction::Search] {
                assert!(c.hits.iter().any(|h| h.1 == CardHit::Action(want)));
            }
            assert!(c.hits.iter().any(|h| h.1 == CardHit::Thumb));
            assert_eq!(
                c.hits.iter().any(|h| h.1 == CardHit::Action(CardAction::Dismiss)),
                mouse.is_some(),
                "close shows only on hover"
            );
        }
    }

    #[test]
    fn thumbnail_is_256x144_rounded_8_and_letterboxed_not_stretched() {
        let t = tokens();
        let c = build_capture_card_scene(&t, &card(Some(bmp(1920, 1080))), 1, None, None);
        let thumb = c.cmds.iter().find_map(|x| match x {
            Cmd::BitmapRounded { rect, radius, .. } => Some((*rect, *radius)),
            _ => None,
        });
        assert_eq!(thumb, Some((Rect::new(PAD, PAD, THUMB_W, THUMB_H), THUMB_R)));
        let c = build_capture_card_scene(&t, &card(Some(bmp(90, 160))), 1, None, None);
        let r = c.cmds.iter().find_map(|x| match x {
            Cmd::BitmapRounded { rect, .. } => Some(*rect),
            _ => None,
        });
        let r = r.unwrap();
        assert!((r.w / r.h - 90.0 / 160.0).abs() < 1e-3 && r.h == THUMB_H);
        let c = build_capture_card_scene(&t, &card(Some(BitmapData { bgra: vec![0; 4].into(), ..bmp(320, 180) })), 1, None, None);
        assert!(!c.cmds.iter().any(|x| matches!(x, Cmd::BitmapRounded { .. })), "bad pixels are ignored");
    }

    #[test]
    fn burst_collapses_three_in_two_seconds() {
        let t0 = Instant::now();
        let mut q = VecDeque::new();
        assert_eq!(note_burst(&mut q, t0), 1);
        assert_eq!(note_burst(&mut q, t0 + Duration::from_millis(900)), 2);
        assert_eq!(note_burst(&mut q, t0 + Duration::from_millis(1800)), 3);
        assert_eq!(note_burst(&mut q, t0 + Duration::from_millis(4500)), 1, "old captures age out");
        let c = build_capture_card_scene(&tokens(), &card(None), 3, None, None);
        assert!(c.cmds.iter().any(|x| matches!(x, Cmd::Text { text, .. } if &**text == "3 new screenshots")));
    }

    #[test]
    fn placement_above_tiles_below_top_bar_and_in_the_corner() {
        let work = Rect::new(-1920.0, 0.0, 1920.0, 1040.0);
        let size = (288.0, 270.0);
        let tile = Rect::new(-1000.0, 980.0, 48.0, 48.0);
        let (r, rises) = place_card(Anchor::DockTile(RECT::default()), tile, work, size, 96);
        assert!(rises && r.bottom() <= tile.y && inside(r, work));
        assert!((r.x + r.w * 0.5 - (tile.x + 24.0)).abs() < 0.5, "centred on the tile");
        let pill = Rect::new(-1900.0, 4.0, 80.0, 28.0);
        let (r, rises) = place_card(Anchor::BarPill(RECT::default()), pill, work, size, 96);
        assert!(!rises && r.y >= pill.bottom() && inside(r, work), "clamped inside on the left edge");
        let (r, rises) = place_card(Anchor::Corner(HMONITOR::default()), Rect::default(), work, (432.0, 405.0), 144);
        assert!(rises && inside(r, work));
        assert_eq!((r.right(), r.bottom()), (work.right() - 24.0, work.bottom() - 24.0));
    }

    #[test]
    fn ttl_pauses_while_hovered_and_never_activates() {
        let mut h = CaptureCardHost::default();
        assert_eq!(h.window.shared.kind, OverlayKind::NoActivate);
        let t0 = Instant::now();
        assert_eq!(h.tick(t0), None, "idle host needs no timer");
        h.item = Some(card(None));
        h.deadline = Some(t0 + TTL);
        assert_eq!(h.tick(t0), Some(TTL));
        let mut dirty = false;
        h.apply(&tokens(), OverlayEvent::MouseMove(10, 10), t0 + Duration::from_secs(1), &mut dirty);
        assert_eq!(h.tick(t0 + Duration::from_secs(10)), Some(HOVER_POLL), "hover pauses expiry");
        h.apply(&tokens(), OverlayEvent::MouseLeave, t0 + Duration::from_secs(4), &mut dirty);
        assert_eq!(h.deadline, Some(t0 + TTL + Duration::from_secs(3)));
        assert!(h.tick(t0 + Duration::from_secs(8)).is_some());
        assert_eq!(h.tick(t0 + Duration::from_secs(9)), None, "expired");
        assert!(!h.is_visible());
    }

    #[test]
    fn clicks_need_press_and_release_and_thumb_drags() {
        let t = tokens();
        let mut h = CaptureCardHost::default();
        h.item = Some(card(Some(bmp(320, 180))));
        h.deadline = Some(Instant::now() + TTL);
        let hits = build_capture_card_scene(&t, h.item.as_ref().unwrap(), 1, None, None).hits;
        let center = |want: CardHit| {
            let r = hits.iter().find(|x| x.1 == want).unwrap().0;
            ((r.x + r.w * 0.5) as i32, (r.y + r.h * 0.5) as i32)
        };
        let (rx, ry) = center(CardHit::Action(CardAction::Reveal));
        let now = Instant::now();
        let mut d = false;
        assert_eq!(h.apply(&t, OverlayEvent::LeftUp(rx, ry), now, &mut d), None);
        h.apply(&t, OverlayEvent::LeftDown(rx, ry), now, &mut d);
        assert_eq!(h.apply(&t, OverlayEvent::LeftUp(rx, ry), now, &mut d), Some(CardAction::Reveal));
        let (tx, ty) = center(CardHit::Thumb);
        h.apply(&t, OverlayEvent::LeftDown(tx, ty), now, &mut d);
        assert_eq!(h.apply(&t, OverlayEvent::MouseMove(tx + 40, ty), now, &mut d), Some(CardAction::Drag));
        h.apply(&t, OverlayEvent::LeftDown(tx, ty), now, &mut d);
        assert_eq!(h.apply(&t, OverlayEvent::LeftUp(tx, ty), now, &mut d), Some(CardAction::Open));
    }

    #[test]
    fn over_a_game_motion_is_capped_at_60_hz() {
        let h = CaptureCardHost::default();
        assert_eq!(h.window.rate_cap(), RateCap::Monitor);
        h.set_over_game(true);
        assert_eq!(h.window.rate_cap(), RateCap::Max(60));
        h.set_over_game(false);
        assert_eq!(h.window.rate_cap(), RateCap::Monitor);
    }
}
