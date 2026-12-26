//! Anchored popover (Control Center, Today, power menu): a level-2 surface that hangs off a bar
//! pill or dock tile, flips to stay on screen, and hides on blur.
//!
//! [`PopoverHost`] owns an activating [`OverlayWindow`], a [`LayeredSurface`], a [`SurfaceReveal`]
//! (position + alpha only, played with zero-copy ULW transforms on paced frames) and a baked
//! 9-slice shadow in its own padding. Owners build content in card-local DIPs and call
//! [`PopoverHost::present`]; input arrives through [`PopoverHost::pump`] in card-local pixels.
//! Blur (deactivation), Esc and a click on the shadow padding dismiss it; the lock keeps it open
//! on blur and padding clicks, never on Esc.
//!
//! Content motion: [`PopoverHost::request_content_frames`] makes [`PopoverHost::pump`] forward
//! [`OverlayEvent::Frame`] (step with [`PopoverHost::frame_dt`]) until released, and
//! [`PopoverHost::present_dirty`] re-renders only the changed card rect (the shadow and card are
//! static). Hosts on one UI thread share [`super::thread_gfx`].

use aether_types::DesignTokens;
use windows::core::Result;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use super::joint::{self, Joint, Sheet, Side};
use super::unfold::{self, Morph, Shape};
use super::{popup_card, scale_of, OverlayEvent, OverlayKind, OverlayWindow};
use crate::gfx::Gfx;
use crate::motion::{self, SurfaceReveal};
use crate::present::{translate_cmds, Frame, LayeredSurface, Presented, RectPx};
use crate::scene::{Canvas, Cmd, Rect};
use crate::shadow::BakedShadow;

/// Gap between the anchor and the popover, in physical pixels at 100% scale.
const GAP_PX: i32 = 6;
/// Reveal travel towards the resting position, in DIPs (`DESIGN.md` §8: at most 4 units).
const TRAVEL_DIP: f32 = 4.0;
const VK_ESCAPE: u16 = 0x1B;

/// What a popover hangs from (physical virtual-screen pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Anchor {
    /// Below a bar pill, flipping above when there is no room.
    Below(RECT),
    /// Above a dock tile, flipping below when there is no room.
    Above(RECT),
    /// At a point (keyboard / tray invocation).
    Point(i32, i32),
    /// Part of the frame: grows out of the bar or a side Dock (see [`super::joint`]).
    Frame(Joint),
}

impl Anchor {
    /// What the popover belongs to on screen, `None` for a point.
    pub fn rect(self) -> Option<RECT> {
        match self {
            Self::Below(r) | Self::Above(r) => Some(r),
            // A flat edge still finds its display.
            Self::Frame(j) => Some(RECT { right: j.from.right.max(j.from.left + 1), bottom: j.from.bottom.max(j.from.top + 1), ..j.from }),
            Self::Point(..) => None,
        }
    }
}

/// Placement of a `w × h` popover for `anchor`, kept inside `work`. Pure.
pub fn place_popover(anchor: Anchor, (w, h): (i32, i32), work: RECT, dpi: u32) -> RECT {
    let gap = GAP_PX * dpi.max(96) as i32 / 96;
    let (w, h) = (w.min(work.right - work.left).max(1), h.min(work.bottom - work.top).max(1));
    let (cx, top) = match anchor {
        Anchor::Below(a) => {
            let below = a.bottom + gap;
            let top = if below + h <= work.bottom { below } else { a.top - gap - h };
            ((a.left + a.right) / 2, top)
        }
        Anchor::Above(a) => {
            let above = a.top - gap - h;
            let top = if above >= work.top { above } else { a.bottom + gap };
            ((a.left + a.right) / 2, top)
        }
        Anchor::Point(x, y) => (x + w / 2, y),
        Anchor::Frame(j) => return j.place((w, h), work, dpi),
    };
    let left = (cx - w / 2).clamp(work.left, work.right - w);
    let top = top.clamp(work.top, work.bottom - h);
    RECT { left, top, right: left + w, bottom: top + h }
}

/// Where a presented popover sits (physical pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Placed {
    /// Window rect: the card plus its shadow margin.
    window: RECT,
    /// Card rect in window-client pixels.
    card: RECT,
    dpi: u32,
    /// Reveal travel in pixels (negative: slides down into place, i.e. it hangs below).
    travel_px: f32,
}

/// Work area and effective DPI of the monitor an anchor is on.
fn monitor_of(anchor: Anchor) -> (RECT, u32) {
    // SAFETY: monitor queries into sized locals.
    unsafe {
        let mon: HMONITOR = match (anchor, anchor.rect()) {
            (Anchor::Point(x, y), _) => MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST),
            (_, r) => MonitorFromRect(&r.unwrap_or_default(), MONITOR_DEFAULTTONEAREST),
        };
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let work = if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1920, bottom: 1080 }
        };
        let (mut dx, mut dy) = (96u32, 96u32);
        let dpi = if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() { dx.max(96) } else { 96 };
        (work, dpi)
    }
}

/// Window + card placement for a `size_dip` card. Pure.
fn layout(anchor: Anchor, size_dip: (f32, f32), work: RECT, dpi: u32, margin_px: i32) -> Placed {
    let s = scale_of(dpi);
    let size = ((size_dip.0 * s).ceil() as i32, (size_dip.1 * s).ceil() as i32);
    let card = place_popover(anchor, size, work, dpi);
    let window = RECT {
        left: card.left - margin_px,
        top: card.top - margin_px,
        right: card.right + margin_px,
        bottom: card.bottom + margin_px,
    };
    let below = match anchor {
        Anchor::Below(a) | Anchor::Above(a) => card.top >= a.bottom,
        Anchor::Point(_, y) => card.top >= y,
        Anchor::Frame(j) => j.side != Side::Bottom,
    };
    let travel_px = TRAVEL_DIP * s * if below { -1.0 } else { 1.0 };
    let w = card.right - card.left;
    let h = card.bottom - card.top;
    Placed { window, card: RECT { left: margin_px, top: margin_px, right: margin_px + w, bottom: margin_px + h }, dpi, travel_px }
}

fn contains(r: &RECT, (x, y): (i32, i32)) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// One popover window per owner thread.
pub struct PopoverHost {
    anchor: Option<Anchor>,
    notify: Option<(isize, u32)>,
    locked: bool,
    window: OverlayWindow,
    surface: LayeredSurface,
    reveal: SurfaceReveal,
    shadow: Option<BakedShadow>,
    placed: Option<Placed>,
    /// Exit animation running; the window hides when it lands.
    closing: bool,
    /// The owner animates content: forward paced frames from [`Self::pump`].
    content_frames: bool,
    /// When `false`, Esc is forwarded to the owner (e.g. to pop a drill-down page) instead of closing.
    esc_closes: bool,
    /// See [`Self::set_passive`].
    passive: bool,
    /// Panel of the frame being shown or folding back ([`Anchor::Frame`]).
    sheet: Option<Pulled>,
}

/// A panel pulled out of the frame: where from, its latest content, and its motion (`None` at rest).
/// The content is laid out once at its final size and uncovered, so nothing reflows and hit
/// targets stay where they will be.
struct Pulled {
    joint: Joint,
    /// The part of the display it may cover: up to the frame, never over it.
    room: RECT,
    /// Card on screen at rest.
    card: RECT,
    /// Window rect: constant while shown, so no frame reallocates the surface.
    window: RECT,
    morph: Option<Morph>,
    /// Outline of the last drawn frame (window DIPs).
    drawn: Rect,
    content: Vec<Cmd>,
    tokens: DesignTokens,
}

/// `r` in the DIPs of a window at `window`.
fn dip_in(r: RECT, window: RECT, s: f32) -> Rect {
    let at = |v: i32| v as f32 / s;
    Rect::new(at(r.left - window.left), at(r.top - window.top), at(r.right - r.left), at(r.bottom - r.top))
}

/// One frame of a frame panel in window DIPs, with its outline. Pure.
#[allow(clippy::too_many_arguments)]
fn compose(
    morph: Option<&Morph>,
    content: &[Cmd],
    tokens: &DesignTokens,
    shadow: &BakedShadow,
    joint: &Joint,
    (card, room): (Rect, Rect),
    (ox, oy): (i32, i32),
    s: f32,
) -> (Vec<Cmd>, Rect) {
    let (outline, open) = morph.map_or((card, 1.0), |m| {
        let Shape { outline: (x, y, w, h), open } = m.shape(s);
        (Rect::new((x - ox as f32) / s, (y - oy as f32) / s, w / s, h / s), open)
    });
    let mut canvas: Canvas<()> = Canvas::new(tokens.clone(), None);
    let look = Sheet {
        fill: tokens.palette.bar_bg | 0xFF,
        border: tokens.palette.border,
        radius: tokens.corner_radius,
        open,
        live: morph.is_some(),
    };
    joint::sheet(&mut canvas, shadow, outline, room, joint.touches(outline, room), &look);
    canvas.begin_clip(room);
    canvas.begin_clip(outline);
    match morph {
        Some(m) => {
            let body = m.content(content, card.h, joint.side);
            canvas.cmds.extend(translate_cmds(&body, card.x, card.y));
        }
        None => canvas.cmds.extend(translate_cmds(content, card.x, card.y)),
    }
    canvas.end_clip();
    canvas.end_clip();
    (canvas.cmds, outline)
}

/// Off-screen run of a frame panel's motion, for render proofs and timing.
#[doc(hidden)]
pub struct PanelPreview {
    pub tokens: DesignTokens,
    pub content: Vec<Cmd>,
    morph: Morph,
    shadow: BakedShadow,
    joint: Joint,
    card: RECT,
    room: RECT,
}

#[doc(hidden)]
impl PanelPreview {
    pub fn new(joint: Joint, size: (i32, i32), work: RECT, tokens: DesignTokens, content: Vec<Cmd>) -> Self {
        let card = joint.place(size, work, 96);
        let shadow = BakedShadow::new(tokens.corner_radius.round() as i32, 96, tokens.shadow_strength);
        let morph = Morph::open(joint.from, card, joint.side.vertical());
        Self { tokens, content, morph, shadow, joint, card, room: joint.room(work) }
    }

    pub fn step(&mut self, dt: f32) -> bool {
        self.morph.step(dt)
    }

    pub fn fold(&mut self) {
        self.morph.fold();
    }

    /// The panel over a screen at `(0, 0)`, at 100%.
    pub fn cmds(&self) -> Vec<Cmd> {
        let at = |r: RECT| dip_in(r, RECT::default(), 1.0);
        let (cmds, _) = compose(Some(&self.morph), &self.content, &self.tokens, &self.shadow, &self.joint, (at(self.card), at(self.room)), (0, 0), 1.0);
        crate::frost::resolve(&cmds, (0, 0), 96).unwrap_or(cmds)
    }
}

impl Default for PopoverHost {
    fn default() -> Self {
        Self {
            anchor: None,
            notify: None,
            locked: false,
            window: OverlayWindow::new(OverlayKind::Activating),
            surface: LayeredSurface::default(),
            reveal: SurfaceReveal::default(),
            shadow: None,
            placed: None,
            closing: false,
            content_frames: false,
            esc_closes: true,
            passive: false,
            sheet: None,
        }
    }
}

impl std::fmt::Debug for PopoverHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PopoverHost")
            .field("anchor", &self.anchor)
            .field("locked", &self.locked)
            .field("closing", &self.closing)
            .field("placed", &self.placed)
            .finish_non_exhaustive()
    }
}

impl PopoverHost {
    /// Posts `msg` to `owner` when the popover needs the owner (input, dismissal).
    pub fn set_notify(&mut self, owner: HWND, msg: u32) {
        self.notify = Some((owner.0 as isize, msg));
        self.window.set_notify(owner, msg);
    }

    /// Opens at `anchor` (or re-anchors an open popover); call [`Self::present`] to draw it.
    /// Re-opening during the exit animation continues from where it is.
    pub fn show(&mut self, anchor: Anchor) {
        self.anchor = Some(anchor);
        self.closing = false;
        self.reveal.set_animate(motion::enabled());
        self.reveal.show();
        self.window.set_click_through(false);
    }

    /// Closes (animated when motion is on). Clears the lock.
    pub fn hide(&mut self) {
        self.anchor = None;
        self.locked = false;
        if !self.window.is_shown() {
            self.reveal.snap(false);
            return;
        }
        if let Some(m) = self.sheet.as_mut().filter(|_| motion::enabled()) {
            m.morph.get_or_insert_with(|| Morph::resize(m.joint.from, m.card, m.card, m.joint.side.vertical())).fold();
            self.closing = true;
            self.window.set_click_through(true);
            self.window.start_frames();
            return;
        }
        self.reveal.set_animate(motion::enabled() && self.sheet.is_none());
        self.reveal.hide();
        if self.reveal.is_moving() {
            self.closing = true;
            self.window.set_click_through(true);
            self.window.start_frames();
        } else {
            self.finish_hide();
        }
    }

    fn reveal_window(&self) {
        if self.passive {
            self.window.show_passive();
        } else {
            self.window.show_activated();
            self.window.watch_presses(true);
        }
    }

    /// Shows without taking the foreground and without closing on presses elsewhere: the owner
    /// decides when it goes (a drop target during someone else's drag).
    pub fn set_passive(&mut self, on: bool) {
        self.passive = on;
    }

    fn finish_hide(&mut self) {
        self.closing = false;
        self.content_frames = false;
        self.sheet = None;
        self.window.hide();
        self.surface.reset();
        self.shadow = None;
    }

    pub fn is_visible(&self) -> bool {
        self.anchor.is_some()
    }

    pub fn anchor(&self) -> Option<Anchor> {
        self.anchor
    }

    /// The popover window, once presented.
    pub fn hwnd(&self) -> Option<HWND> {
        self.window.hwnd()
    }

    /// Lock keeps the popover open on blur; Esc and the hotkey still close it.
    pub fn set_locked(&mut self, locked: bool) {
        self.locked = locked;
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    /// Controls whether Esc dismisses the popover (`true`, default) or forwards `OverlayEvent::Key(VK_ESCAPE)`
    /// to the owner (for drill-down back navigation without raw `GWLP_WNDPROC` subclassing).
    pub fn set_esc_closes(&mut self, closes: bool) {
        self.esc_closes = closes;
    }

    /// Effective monitor DPI of the placed popover (`96` before first present).
    pub fn dpi(&self) -> u32 {
        self.placed.map_or(96, |p| p.dpi)
    }

    /// Monitor scale factor (`dpi / 96.0`) matching rendered DIPs.
    pub fn scale(&self) -> f32 {
        scale_of(self.dpi())
    }

    /// Clamped card dimensions in DIPs (may be smaller than requested on short screens).
    pub fn card_size_dip(&self) -> Option<(f32, f32)> {
        self.placed.map(|p| {
            let s = scale_of(p.dpi);
            ((p.card.right - p.card.left) as f32 / s, (p.card.bottom - p.card.top) as f32 / s)
        })
    }

    /// Maximum card height (in DIPs) that fits inside the anchor's monitor work area.
    pub fn max_height_dip(&self) -> Option<f32> {
        let anchor = self.anchor?;
        let (work, dpi) = monitor_of(anchor);
        let s = scale_of(dpi);
        let margin_dip = (crate::shadow::baked_margin_px(dpi) as f32 / s) * 2.0 + 16.0;
        Some((((work.bottom - work.top) as f32 / s) - margin_dip).max(160.0))
    }

    /// Shows the elements of the presented `content` to assistive tools ([`crate::uia`]).
    pub fn publish<A: std::fmt::Debug + PartialEq>(&self, content: &Canvas<A>, describe: impl Fn(&A) -> Option<crate::uia::Info>) {
        if let (Some(hwnd), Some(p)) = (self.hwnd(), self.placed) {
            crate::uia::publish(hwnd, || crate::uia::canvas_tree("", content, ((p.card.left, p.card.top), scale_of(p.dpi)), describe));
        }
    }

    /// Card rect on screen (physical pixels), once presented.
    pub fn card_rect(&self) -> Option<RECT> {
        self.placed.map(|p| RECT {
            left: p.window.left + p.card.left,
            top: p.window.top + p.card.top,
            right: p.window.left + p.card.right,
            bottom: p.window.top + p.card.bottom,
        })
    }

    /// Feeds a raw overlay event (window-client pixels); returns whether the popover consumed it.
    /// Blur and a press on the shadow padding close it unless locked; Esc always does.
    pub fn handle(&mut self, ev: OverlayEvent) -> bool {
        let close = match ev {
            OverlayEvent::Dismiss => !self.locked,
            OverlayEvent::Key(VK_ESCAPE) => self.esc_closes,
            OverlayEvent::LeftDown(x, y) | OverlayEvent::RightDown(x, y) => {
                let padding = self.placed.is_some_and(|p| !contains(&p.card, (x, y)));
                if padding && self.locked {
                    return true;
                }
                padding
            }
            _ => false,
        };
        if close {
            let was = self.is_visible();
            self.hide();
            return was;
        }
        false
    }

    /// Draws `content` (card-local DIPs, `size_dip` large) on a level-2 card with a baked shadow
    /// and commits it, opening the window on the first frame. No-op while hidden.
    pub fn present<A>(&mut self, gfx: &Gfx, tokens: &DesignTokens, content: &Canvas<A>, size_dip: (f32, f32)) -> Result<()> {
        self.present_inner(gfx, tokens, content, size_dip, None).map(drop)
    }

    /// Like [`Self::present`], but re-renders only `dirty_card` (card-local DIPs; `None` = whole
    /// card) when the placement is unchanged. A full frame is committed on the first frame, a
    /// placement / DPI change and whenever the surface requires one.
    pub fn present_dirty<A>(
        &mut self,
        gfx: &Gfx,
        tokens: &DesignTokens,
        content: &Canvas<A>,
        size_dip: (f32, f32),
        dirty_card: Option<Rect>,
    ) -> Result<()> {
        self.present_inner(gfx, tokens, content, size_dip, Some(dirty_card)).map(drop)
    }

    /// Forwards [`OverlayEvent::Frame`] from [`Self::pump`] on every paced frame while `on`
    /// (content springs running); release it as soon as they settle (0 Hz at rest).
    pub fn request_content_frames(&mut self, on: bool) {
        self.content_frames = on;
        if on {
            if self.window.hwnd().is_some() && self.is_visible() {
                self.window.start_frames();
            }
        } else if !self.reveal.is_moving() && !self.morphing() {
            self.window.stop_frames();
        }
    }

    pub fn content_frames(&self) -> bool {
        self.content_frames
    }

    /// Seconds covered by the latest paced frame (step content motion by this on `Frame`).
    pub fn frame_dt(&self) -> f32 {
        self.window.frame_dt()
    }

    fn present_inner<A>(
        &mut self,
        gfx: &Gfx,
        tokens: &DesignTokens,
        content: &Canvas<A>,
        size_dip: (f32, f32),
        dirty_card: Option<Option<Rect>>,
    ) -> Result<Presented> {
        let Some(anchor) = self.anchor else { return Ok(Presented::Full) };
        if let Anchor::Frame(joint) = anchor {
            return self.present_sheet(gfx, tokens, &content.cmds, size_dip, dirty_card, joint);
        }
        self.sheet = None;
        let hwnd = self.window.ensure_created()?;
        let (work, dpi) = monitor_of(anchor);
        let s = scale_of(dpi);
        let card_dip = Rect::new(0.0, 0.0, size_dip.0, size_dip.1);
        let radius_px = (card_dip.clamped_radius(tokens.corner_radius) * s).round() as i32;
        let strength = tokens.shadow_strength;
        if self.shadow.as_ref().is_none_or(|sh| sh.margin_px() != crate::shadow::baked_margin_px(dpi)) {
            self.shadow = None;
        }
        let shadow = self.shadow.get_or_insert_with(|| BakedShadow::new(radius_px, dpi, strength));
        let placed = layout(anchor, size_dip, work, dpi, shadow.margin_px());
        let m = shadow.margin_px() as f32 / s;
        // Card size as placed (it may have been clamped to the work area).
        let card = Rect::new(m, m, (placed.card.right - placed.card.left) as f32 / s, (placed.card.bottom - placed.card.top) as f32 / s);
        let mut canvas: Canvas<()> = Canvas::new(tokens.clone(), None);
        canvas.cmds.extend(shadow.cmds(card));
        popup_card(&mut canvas, card, tokens.palette.border);
        canvas.begin_clip(card);
        canvas.cmds.extend(translate_cmds(&content.cmds, m, m));
        canvas.end_clip();
        let first = !self.window.is_shown();
        let same_place = self.placed == Some(placed);
        self.placed = Some(placed);
        let (pos, alpha) = self.pose();
        // Card-local DIPs to window pixels; the whole card when no rect was given.
        let dirty = match dirty_card {
            Some(d) if same_place && !first => {
                let r = d.unwrap_or(Rect::new(0.0, 0.0, card.w, card.h));
                let r = r.intersect(&Rect::new(0.0, 0.0, card.w, card.h)).map(|r| Rect::new(r.x + m, r.y + m, r.w, r.h));
                Some(r.map_or(RectPx::default(), |r| RectPx::from_dip(r, dpi)))
            }
            _ => None,
        };
        let frame = Frame {
            pos: Some(pos),
            alpha,
            dirty,
            ..Frame::new(placed.window.right - placed.window.left, placed.window.bottom - placed.window.top, dpi, tokens, &canvas.cmds)
        };
        let out = match self.surface.present(gfx, hwnd, &frame) {
            Ok(p) => p,
            Err(e) => {
                self.surface.reset();
                return Err(e);
            }
        };
        if first {
            self.reveal_window();
        }
        if self.reveal.is_moving() || self.content_frames {
            self.window.start_frames();
        }
        Ok(out)
    }

    fn morphing(&self) -> bool {
        self.sheet.as_ref().is_some_and(|i| i.morph.is_some())
    }

    /// Lays a frame panel out, starts or retargets its motion, and draws it unless a paced frame
    /// is about to.
    fn present_sheet(
        &mut self,
        gfx: &Gfx,
        tokens: &DesignTokens,
        content: &[Cmd],
        size_dip: (f32, f32),
        dirty_card: Option<Option<Rect>>,
        joint: Joint,
    ) -> Result<Presented> {
        let (work, dpi) = monitor_of(Anchor::Frame(joint));
        let s = scale_of(dpi);
        let margin = crate::shadow::baked_margin_px(dpi);
        let card = joint.place(((size_dip.0 * s).ceil() as i32, (size_dip.1 * s).ceil() as i32), work, dpi);
        let (from, sideways) = (joint.from, joint.side.vertical());
        let first = !self.window.is_shown();
        let pad = margin + (unfold::SLACK_DIP * s).ceil() as i32;
        let around = |r: RECT| RECT { left: r.left - pad, top: r.top - pad, right: r.right + pad, bottom: r.bottom + pad };
        let mut window = around(unfold::union(from, card));
        let mut same_place = false;
        let animate = motion::enabled();
        let morph = match self.sheet.take().filter(|i| !first && self.placed.is_some_and(|p| p.dpi == dpi) && i.window.left < i.window.right) {
            Some(mut old) => {
                window = unfold::union(old.window, window);
                same_place = old.card == card && old.window == window && old.morph.is_none();
                match old.morph.as_mut() {
                    Some(m) => {
                        m.retarget(from, card);
                        old.morph
                    }
                    None if old.card != card => Some(Morph::resize(from, old.card, card, sideways)),
                    None => None,
                }
            }
            None => Some(Morph::open(from, card, sideways)),
        }
        .filter(|_| animate);
        let drawn = Rect::new(0.0, 0.0, (window.right - window.left) as f32 / s, (window.bottom - window.top) as f32 / s);
        self.placed = Some(Placed {
            window,
            card: RECT { left: card.left - window.left, top: card.top - window.top, right: card.right - window.left, bottom: card.bottom - window.top },
            dpi,
            travel_px: 0.0,
        });
        self.reveal.snap(true);
        let moving = morph.is_some();
        self.sheet = Some(Pulled { joint, room: joint.room(work), card, window, morph, drawn, content: content.to_vec(), tokens: tokens.clone() });
        let out = if moving && !first {
            // The next paced frame draws it.
            Ok(Presented::Full)
        } else {
            self.draw_sheet(gfx, dirty_card.filter(|_| same_place && !first))
        };
        if first {
            self.reveal_window();
        }
        if moving || self.content_frames {
            self.window.start_frames();
        }
        out
    }

    /// Draws the current shape of the frame panel.
    fn draw_sheet(&mut self, gfx: &Gfx, dirty_card: Option<Option<Rect>>) -> Result<Presented> {
        let hwnd = self.window.ensure_created()?;
        let (Some(i), Some(placed)) = (self.sheet.as_mut(), self.placed) else { return Ok(Presented::Full) };
        let (s, dpi, tokens) = (placed.dpi as f32 / 96.0, placed.dpi, &i.tokens);
        let (card, room) = (dip_in(i.card, i.window, s), dip_in(i.room, i.window, s));
        let radius_px = (card.clamped_radius(tokens.corner_radius) * s).round() as i32;
        if self.shadow.as_ref().is_some_and(|sh| sh.margin_px() != crate::shadow::baked_margin_px(dpi)) {
            self.shadow = None;
        }
        let shadow = self.shadow.get_or_insert_with(|| BakedShadow::new(radius_px, dpi, tokens.shadow_strength));
        let margin = shadow.margin_px() as f32 / s;
        let (cmds, outline) = compose(i.morph.as_ref(), &i.content, tokens, shadow, &i.joint, (card, room), (i.window.left, i.window.top), s);
        let dirty = match dirty_card {
            Some(d) => {
                let whole = Rect::new(0.0, 0.0, card.w, card.h);
                let r = d.unwrap_or(whole).intersect(&whole).map(|r| Rect::new(r.x + card.x, r.y + card.y, r.w, r.h));
                r.map_or(RectPx::default(), |r| RectPx::from_dip(r, dpi))
            }
            None => unfold::swept(i.drawn, outline, margin, dpi),
        };
        i.drawn = outline;
        let (w, h) = (i.window.right - i.window.left, i.window.bottom - i.window.top);
        let frame = Frame { pos: Some((i.window.left, i.window.top)), dirty: Some(dirty), ..Frame::new(w, h, dpi, tokens, &cmds) };
        self.surface.present(gfx, hwnd, &frame).inspect_err(|_| self.surface.reset())
    }

    /// One paced frame of a frame panel.
    fn step_sheet(&mut self) {
        let dt = self.window.frame_dt();
        let Some(i) = self.sheet.as_mut() else { return };
        if let Some(m) = i.morph.as_mut() {
            let moving = m.step(dt);
            if !moving {
                if self.closing {
                    return self.finish_hide();
                }
                // The settled frame has the exact squircle outline and the plain content.
                i.morph = None;
            }
            if let Ok(gfx) = super::thread_gfx() {
                let _ = self.draw_sheet(&gfx, None);
            }
        }
        if !self.morphing() && !self.content_frames {
            self.window.stop_frames();
        }
    }

    /// Window position and alpha for the current reveal state.
    fn pose(&self) -> ((i32, i32), u8) {
        let Some(p) = self.placed else { return ((0, 0), 0) };
        let dy = self.reveal.offset(p.travel_px);
        ((p.window.left, p.window.top + dy.round() as i32), self.reveal.alpha())
    }

    /// Advances the reveal by one paced frame, moving the cached frame without redrawing.
    fn step(&mut self) {
        if self.sheet.is_some() {
            return self.step_sheet();
        }
        let moving = self.reveal.step(self.window.frame_dt());
        let (pos, alpha) = self.pose();
        if let Some(hwnd) = self.window.hwnd() {
            self.surface.transform(hwnd, Some(pos), alpha);
        }
        if !moving {
            if self.closing {
                self.finish_hide();
            } else if !self.content_frames {
                self.window.stop_frames();
            }
        }
    }

    /// Drains queued input: plays motion frames, applies dismissal, and returns the rest in
    /// card-local physical pixels. A dismissal is reported as [`OverlayEvent::Dismiss`].
    pub fn pump(&mut self) -> Vec<OverlayEvent> {
        let mut out = Vec::new();
        for ev in self.window.drain() {
            match ev {
                OverlayEvent::Frame => {
                    self.step();
                    if self.content_frames && self.is_visible() && !self.closing {
                        out.push(OverlayEvent::Frame);
                    }
                }
                OverlayEvent::TransitDone => {}
                _ if self.closing => {}
                OverlayEvent::LeftDown(..) | OverlayEvent::LeftUp(..)
                    if self.sheet.as_ref().and_then(|i| i.morph.as_ref()).is_some_and(Morph::guarded) => {}
                _ if self.handle(ev) => {
                    if !self.is_visible() {
                        out.push(OverlayEvent::Dismiss);
                    }
                }
                OverlayEvent::Dismiss => {}
                ev => out.push(self.to_card(ev)),
            }
        }
        out
    }

    fn to_card(&self, ev: OverlayEvent) -> OverlayEvent {
        let (ox, oy) = self.placed.map_or((0, 0), |p| (p.card.left, p.card.top));
        match ev {
            OverlayEvent::MouseMove(x, y) => OverlayEvent::MouseMove(x - ox, y - oy),
            OverlayEvent::LeftDown(x, y) => OverlayEvent::LeftDown(x - ox, y - oy),
            OverlayEvent::LeftUp(x, y) => OverlayEvent::LeftUp(x - ox, y - oy),
            OverlayEvent::RightDown(x, y) => OverlayEvent::RightDown(x - ox, y - oy),
            OverlayEvent::RightUp(x, y) => OverlayEvent::RightUp(x - ox, y - oy),
            other => other,
        }
    }

    /// Whether the last commit was a full frame (diagnostics / tests).
    pub fn has_frame(&self) -> bool {
        self.surface.has_frame()
    }

    #[cfg(test)]
    fn place_for_test(&mut self, anchor: Anchor, size_dip: (f32, f32), work: RECT, dpi: u32) {
        let m = crate::shadow::baked_margin_px(dpi);
        self.placed = Some(layout(anchor, size_dip, work, dpi, m));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pacer::{FrameInfo, WM_AETHER_FRAME};
    use crate::scene::{Align, FontRole};
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;

    const WORK: RECT = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };

    #[test]
    fn placement_flips_and_stays_on_screen() {
        let pill = RECT { left: 1800, top: 0, right: 1900, bottom: 32 };
        let r = place_popover(Anchor::Below(pill), (360, 480), WORK, 96);
        assert_eq!((r.top, r.right), (38, 1920));
        let tile = RECT { left: 10, top: 990, right: 60, bottom: 1040 };
        let r = place_popover(Anchor::Above(tile), (300, 200), WORK, 144);
        assert_eq!((r.left, r.bottom), (0, 990 - 9));
        let low = RECT { left: 500, top: 1000, right: 600, bottom: 1030 };
        let r = place_popover(Anchor::Below(low), (300, 200), WORK, 96);
        assert!(r.bottom <= low.top);
        let r = place_popover(Anchor::Point(5000, 5000), (4000, 4000), WORK, 96);
        assert_eq!(r, WORK);
    }

    #[test]
    fn lock_ignores_blur_but_not_escape() {
        let mut p = PopoverHost::default();
        p.show(Anchor::Point(0, 0));
        p.set_locked(true);
        assert!(!p.handle(OverlayEvent::Dismiss) && p.is_visible());
        assert!(p.handle(OverlayEvent::Key(0x1B)) && !p.is_visible());
        p.show(Anchor::Point(0, 0));
        assert!(p.handle(OverlayEvent::Dismiss));
    }

    #[test]
    fn layout_wraps_the_card_in_shadow_padding_and_slides_from_the_anchor() {
        let pill = RECT { left: 900, top: 0, right: 980, bottom: 32 };
        let pl = layout(Anchor::Below(pill), (320.0, 240.0), WORK, 192, 24);
        assert_eq!((pl.card.left, pl.card.top), (24, 24));
        assert_eq!((pl.card.right - pl.card.left, pl.card.bottom - pl.card.top), (640, 480));
        assert_eq!(pl.window.right - pl.window.left, 640 + 48);
        assert!(pl.travel_px < 0.0, "hangs below: slides down into place");
        let tile = RECT { left: 900, top: 990, right: 960, bottom: 1040 };
        let pl = layout(Anchor::Above(tile), (320.0, 240.0), WORK, 96, 12);
        assert!(pl.travel_px > 0.0 && pl.window.bottom - 12 <= tile.top);
    }

    #[test]
    fn padding_clicks_dismiss_unless_locked_and_card_clicks_pass_through() {
        let mut p = PopoverHost::default();
        let a = Anchor::Below(RECT { left: 900, top: 0, right: 980, bottom: 32 });
        p.show(a);
        p.place_for_test(a, (200.0, 100.0), WORK, 96);
        assert!(!p.handle(OverlayEvent::LeftDown(50, 50)), "card click is the owner's");
        p.set_locked(true);
        assert!(p.handle(OverlayEvent::LeftDown(2, 2)) && p.is_visible(), "locked: padding click swallowed");
        p.set_locked(false);
        assert!(p.handle(OverlayEvent::LeftDown(2, 2)) && !p.is_visible());
        assert_eq!(p.to_card(OverlayEvent::MouseMove(30, 40)), OverlayEvent::MouseMove(18, 28));
    }

    #[test]
    fn content_frames_are_forwarded_and_dirty_presents_touch_only_the_card_rect() {
        let _g = crate::pacer::test_guard();
        let gfx = super::super::thread_gfx().unwrap();
        assert!(std::rc::Rc::ptr_eq(&gfx, &super::super::thread_gfx().unwrap()), "one Gfx per UI thread");
        let tokens = DesignTokens::from_config(&aether_types::Config::default());
        let mut content: Canvas<()> = Canvas::new(tokens.clone(), None);
        content.text(Rect::new(16.0, 16.0, 200.0, 20.0), "Wi-Fi", FontRole::Body, tokens.palette.text, Align::Left);
        let mut p = PopoverHost::default();
        p.show(Anchor::Point(300, 300));
        let first = p.present_inner(&gfx, &tokens, &content, (260.0, 180.0), Some(Some(Rect::new(0.0, 0.0, 10.0, 10.0)))).unwrap();
        assert_eq!(first, Presented::Full, "first frame is full");
        let d = p.present_inner(&gfx, &tokens, &content, (260.0, 180.0), Some(Some(Rect::new(16.0, 16.0, 40.0, 20.0)))).unwrap();
        let s = scale_of(p.placed.unwrap().dpi);
        assert!(matches!(d, Presented::Dirty(r) if r.width() <= (44.0 * s).ceil() as i32 + 2), "{d:?}");
        let hwnd = p.hwnd().unwrap();
        let frame = |p: &mut PopoverHost| {
            let (wp, lp) = FrameInfo { dt: 1.0 / 60.0, hz: 60.0, frame: 1 }.pack();
            // SAFETY: same-thread message to our own window.
            unsafe {
                SendMessageW(hwnd, WM_AETHER_FRAME, Some(WPARAM(wp)), Some(LPARAM(lp)));
            }
            p.pump()
        };
        for _ in 0..90 {
            assert!(!frame(&mut p).contains(&OverlayEvent::Frame), "no content frames unless requested");
        }
        assert!(!p.window.subscribed(), "settled reveal: 0 Hz");
        p.request_content_frames(true);
        assert!(p.window.subscribed());
        assert_eq!(frame(&mut p), [OverlayEvent::Frame]);
        assert!(p.frame_dt() > 0.0);
        p.request_content_frames(false);
        assert!(!p.window.subscribed(), "released: 0 Hz");
        p.request_content_frames(true);
        p.hide();
        for _ in 0..90 {
            frame(&mut p);
        }
        assert!(!p.content_frames() && !p.window.subscribed() && !p.window.is_shown());
    }

    #[test]
    fn frame_panels_morph_on_paced_frames_and_fold_back() {
        let _g = crate::pacer::test_guard();
        if !motion::enabled() {
            return;
        }
        let gfx = super::super::thread_gfx().unwrap();
        let mut cfg = aether_types::Config::default();
        cfg.appearance.surface_style = aether_types::SurfaceStyle::Glass;
        let tokens = DesignTokens::from_config(&cfg);
        for dpi_size in [(340.0, 260.0), (344.0, 620.0)] {
            let mut content: Canvas<()> = Canvas::new(tokens.clone(), None);
            for i in 0..12 {
                let y = 16.0 + i as f32 * dpi_size.1 / 13.0;
                content.fill(Rect::new(16.0, y, 308.0, 28.0), 8.0, tokens.palette.pill_bg);
                content.text(Rect::new(24.0, y, 280.0, 28.0), "Now playing", FontRole::Body, tokens.palette.text, Align::Left);
            }
            let from = RECT { left: 500, top: 32, right: 800, bottom: 32 };
            let anchor = Anchor::Frame(Joint { from, side: Side::Top, beside: None });
            let mut p = PopoverHost::default();
            p.show(anchor);
            p.present(&gfx, &tokens, &content, dpi_size).unwrap();
            let hwnd = p.hwnd().unwrap();
            let mut ms = Vec::new();
            let mut run = |p: &mut PopoverHost| {
                for _ in 0..240 {
                    let (wp, lp) = FrameInfo { dt: 1.0 / 120.0, hz: 120.0, frame: 1 }.pack();
                    // SAFETY: same-thread message to our own window.
                    unsafe {
                        SendMessageW(hwnd, WM_AETHER_FRAME, Some(WPARAM(wp)), Some(LPARAM(lp)));
                    }
                    let t = std::time::Instant::now();
                    p.pump();
                    if p.morphing() {
                        ms.push(t.elapsed().as_secs_f64() * 1000.0);
                    }
                }
            };
            assert!(p.morphing());
            run(&mut p);
            assert!(!p.morphing() && !p.window.subscribed(), "settled: 0 Hz");
            let card = p.card_rect().unwrap();
            assert_eq!(card.top, 32, "sits on the bar's edge");
            let window = p.placed.unwrap().window;
            // Same place, new hover: only that part is redrawn.
            let hover = Some(Some(Rect::new(16.0, 16.0, 40.0, 20.0)));
            assert!(matches!(p.present_inner(&gfx, &tokens, &content, dpi_size, hover).unwrap(), Presented::Dirty(_)));
            // A taller page glides; then it folds away.
            p.present(&gfx, &tokens, &content, (dpi_size.0, dpi_size.1 + 60.0)).unwrap();
            assert!(p.morphing());
            run(&mut p);
            assert!(p.placed.unwrap().window.bottom >= window.bottom);
            p.hide();
            assert!(p.window.is_shown(), "folds before it hides");
            run(&mut p);
            assert!(!p.window.is_shown() && p.sheet.is_none() && !p.window.subscribed());
            ms.sort_by(f64::total_cmp);
            let (mid, p99) = (ms[ms.len() / 2], ms[ms.len() * 99 / 100]);
            eprintln!("panel morph {dpi_size:?} at {} dpi: p50={mid:.2}ms p99={p99:.2}ms n={}", p.dpi(), ms.len());
            assert!(cfg!(debug_assertions) || mid <= 4.0, "panel morph p50={mid:.2}ms");
        }
    }

    #[test]
    fn panel_morph_stays_in_budget_at_200_percent() {
        let gfx = super::super::thread_gfx().unwrap();
        let mut cfg = aether_types::Config::default();
        cfg.appearance.surface_style = aether_types::SurfaceStyle::Glass;
        let tokens = DesignTokens::from_config(&cfg);
        let mut content: Canvas<()> = Canvas::new(tokens.clone(), None);
        for i in 0..12 {
            let y = 16.0 + i as f32 * 46.0;
            content.fill(Rect::new(16.0, y, 308.0, 28.0), 8.0, tokens.palette.pill_bg);
            content.text(Rect::new(24.0, y, 280.0, 28.0), "Now playing", FontRole::Body, tokens.palette.text, Align::Left);
        }
        let joint = Joint { from: RECT { left: 40, top: 40, right: 340, bottom: 40 }, side: Side::Top, beside: None };
        let work = RECT { left: 0, top: 0, right: 384, bottom: 660 };
        let mut surface = crate::present::RetainedSurface::default();
        let mut ms = Vec::new();
        for _ in 0..5 {
            let mut p = PanelPreview::new(joint, (344, 600), work, tokens.clone(), content.cmds.clone());
            while p.step(1.0 / 120.0) {
                let t = std::time::Instant::now();
                surface.render(&gfx, (768, 1320), 192, &tokens, 0, &p.cmds(), None).unwrap();
                ms.push(t.elapsed().as_secs_f64() * 1000.0);
            }
        }
        ms.sort_by(f64::total_cmp);
        let (mid, p99) = (ms[ms.len() / 2], ms[ms.len() * 99 / 100]);
        eprintln!("panel morph 344x600 at 200%: p50={mid:.2}ms p99={p99:.2}ms n={}", ms.len());
        assert!(cfg!(debug_assertions) || mid <= 4.0, "panel morph p50={mid:.2}ms");
    }

    #[test]
    fn presents_reveals_on_paced_frames_and_hides() {
        let _g = crate::pacer::test_guard();
        let gfx = Gfx::new().unwrap();
        let tokens = DesignTokens::from_config(&aether_types::Config::default());
        let mut content: Canvas<()> = Canvas::new(tokens.clone(), None);
        content.text(Rect::new(16.0, 16.0, 200.0, 20.0), "Wi-Fi", FontRole::Body, tokens.palette.text, Align::Left);
        let mut p = PopoverHost::default();
        p.present(&gfx, &tokens, &content, (260.0, 180.0)).unwrap();
        assert!(p.hwnd().is_none(), "hidden: nothing is created");
        p.show(Anchor::Point(200, 200));
        p.present(&gfx, &tokens, &content, (260.0, 180.0)).unwrap();
        let hwnd = p.hwnd().unwrap();
        assert!(p.has_frame() && p.window.is_shown());
        let card = p.card_rect().unwrap();
        assert!(card.right - card.left >= 260 && card.left >= 0);
        let frame = |p: &mut PopoverHost| {
            let (wp, lp) = FrameInfo { dt: 1.0 / 60.0, hz: 60.0, frame: 1 }.pack();
            // SAFETY: same-thread message to our own window.
            unsafe {
                SendMessageW(hwnd, WM_AETHER_FRAME, Some(WPARAM(wp)), Some(LPARAM(lp)));
            }
            p.pump()
        };
        for _ in 0..90 {
            frame(&mut p);
        }
        assert_eq!(p.reveal.alpha(), 255, "revealed");
        p.hide();
        for _ in 0..90 {
            frame(&mut p);
        }
        assert!(!p.window.is_shown() && !p.is_visible() && !p.closing);
    }
}
