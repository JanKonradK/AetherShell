//! Custom ULW toast stack: game-aware monitor choice, expiry, card scene and Win32 host.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use aether_types::{ActionId, DesignTokens, ThemePalette};
use windows::core::{Result, BOOL};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

use crate::pacer::RateCap;

use super::{
    GAME_RATE_CAP, card_radius_px, clamp_into, estimate_text_width, phys_size, popup_card, present_popup, scale_of, to_dip,
    to_win_rect, OverlayEvent, OverlayKind, OverlayWindow, EXIT_MS,
};
use crate::gfx::Gfx;
use crate::motion::{self, ease_out_cubic, lerp, preset, Clock, Spring};
use crate::present::LayeredSurface;
use crate::scene::{fade, hit_test, mix, Align, BitmapData, Canvas, FontRole, Rect};
use crate::shadow::ShadowHost;
use crate::widgets::lift_press;

pub const MAX_TOASTS: usize = 3;
pub const THUMB_W: f32 = 72.0;
pub const THUMB_H: f32 = 42.0;
const EDGE_MARGIN: f32 = 16.0;
const STACK_GAP: f32 = 10.0;
const PAD: f32 = 12.0;
const CLOSE_SIZE: f32 = 24.0;
const ACTION_H: f32 = 28.0;
const ACTION_GAP: f32 = 8.0;
const ACTION_TOP: f32 = 10.0;

/// Monitor area toasts may occupy, in physical virtual-screen pixels. [`enum_monitors`]
/// reports the work area, so anchoring to it keeps clear of the taskbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub dpi: u32,
    pub is_primary: bool,
}

impl MonitorRect {
    pub fn rect(&self) -> Rect {
        Rect::new(
            self.left as f32,
            self.top as f32,
            (self.right - self.left).max(0) as f32,
            (self.bottom - self.top).max(0) as f32,
        )
    }
}

/// Choose the toast monitor. While a game occupies one of several monitors, returns another
/// one (first non-primary, else first). Otherwise the primary, falling back to `0`.
pub fn pick_toast_monitor(monitors: &[MonitorRect], active_game_monitor: Option<usize>) -> usize {
    match active_game_monitor {
        Some(game) if monitors.len() > 1 && game < monitors.len() => {
            let others = || monitors.iter().enumerate().filter(move |(i, _)| *i != game);
            others()
                .find(|(_, m)| !m.is_primary)
                .or_else(|| others().next())
                .map_or(0, |(i, _)| i)
        }
        _ => monitors.iter().position(|m| m.is_primary).unwrap_or(0),
    }
}

/// Monitor containing `pt`, or the nearest one (e.g. for a point on the taskbar).
pub fn monitor_index_at(monitors: &[MonitorRect], pt: (i32, i32)) -> Option<usize> {
    let axis = |v: i32, lo: i32, hi: i32| i64::from((lo - v).max(v - (hi - 1)).max(0));
    monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| axis(pt.0, m.left, m.right).pow(2) + axis(pt.1, m.top, m.bottom).pow(2))
        .map(|(i, _)| i)
}

/// Enumerate attached monitors' work areas, ordered left-to-right then top-to-bottom.
pub fn enum_monitors() -> Vec<MonitorRect> {
    unsafe extern "system" fn collect(mon: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        // SAFETY: `lp` is the `Vec` passed below, alive for the synchronous enumeration.
        unsafe {
            let out = &mut *(lp.0 as *mut Vec<MonitorRect>);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                let (mut dx, mut dy) = (96u32, 96u32);
                let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
                out.push(MonitorRect {
                    left: mi.rcWork.left,
                    top: mi.rcWork.top,
                    right: mi.rcWork.right,
                    bottom: mi.rcWork.bottom,
                    dpi: dx.max(96),
                    is_primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0,
                });
            }
            BOOL(1)
        }
    }
    let mut out: Vec<MonitorRect> = Vec::new();
    // SAFETY: `collect` runs synchronously and only touches `out`.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&raw mut out as isize));
    }
    out.sort_by_key(|m| (m.left, m.top));
    out
}

/// One notification card.
#[derive(Debug, Clone)]
pub struct ToastItem {
    pub id: u64,
    pub title: String,
    pub subtitle: String,
    /// `BitmapData::key` must be unique per image: rendered bitmaps are cached by key.
    pub thumbnail: Option<BitmapData>,
    pub actions: Vec<(ActionId, String)>,
    pub ok: bool,
    pub created_at: Instant,
    pub ttl_ms: u64,
}

impl ToastItem {
    /// Time left on screen.
    pub fn remaining(&self, now: Instant) -> Duration {
        Duration::from_millis(self.ttl_ms).saturating_sub(now.saturating_duration_since(self.created_at))
    }

    pub fn is_expired(&self, now: Instant) -> bool {
        self.remaining(now).is_zero()
    }

    fn valid_thumbnail(&self) -> Option<&BitmapData> {
        self.thumbnail.as_ref().filter(|b| {
            b.width > 0 && b.height > 0 && b.bgra.len() >= b.width as usize * b.height as usize * 4
        })
    }

    fn text_height(&self, tokens: &DesignTokens) -> f32 {
        if self.subtitle.is_empty() {
            title_h(tokens)
        } else {
            title_h(tokens) + subtitle_h(tokens)
        }
    }

    fn height(&self, tokens: &DesignTokens) -> f32 {
        let actions = if self.actions.is_empty() { 0.0 } else { ACTION_TOP + ACTION_H };
        2.0 * PAD + self.text_height(tokens).max(THUMB_H) + actions
    }
}

fn title_h(tokens: &DesignTokens) -> f32 {
    (tokens.body_size * 1.5).ceil()
}

fn subtitle_h(tokens: &DesignTokens) -> f32 {
    (tokens.small_size * 1.5).ceil()
}

/// Interactive region of a toast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastHit {
    Body(u64),
    Action(u64, ActionId),
    Close(u64),
}

/// Up to [`MAX_TOASTS`] toasts, oldest first; the newest sits nearest the screen corner.
#[derive(Debug, Clone, Default)]
pub struct ToastStack {
    items: Vec<ToastItem>,
}

impl ToastStack {
    pub fn items(&self) -> &[ToastItem] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Add as newest, replacing any toast with the same id and evicting the oldest over the cap.
    pub fn push(&mut self, item: ToastItem) {
        self.remove(item.id);
        self.items.push(item);
        let excess = self.items.len().saturating_sub(MAX_TOASTS);
        self.items.drain(..excess);
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|t| t.id != id);
        self.items.len() != before
    }

    /// Drop expired toasts; returns whether anything changed.
    pub fn expire(&mut self, now: Instant) -> bool {
        let before = self.items.len();
        self.items.retain(|t| !t.is_expired(now));
        self.items.len() != before
    }

    /// Time until the next toast expires, for arming a timer.
    pub fn next_expiry(&self, now: Instant) -> Option<Duration> {
        self.items.iter().map(|t| t.remaining(now)).min()
    }

    /// Window size and per-toast card rects in DIPs.
    pub fn layout(&self, tokens: &DesignTokens) -> ((f32, f32), Vec<Rect>) {
        let w = (340.0 * tokens.ui_scale).round().clamp(320.0, 360.0);
        let mut y = 0.0;
        let cards: Vec<Rect> = self
            .items
            .iter()
            .map(|t| {
                let r = Rect::new(0.0, y, w, t.height(tokens));
                y = r.bottom() + STACK_GAP;
                r
            })
            .collect();
        let h = cards.last().map_or(0.0, |r| r.bottom());
        ((w, h), cards)
    }
}

/// Bottom-right window rect for a stack of `size` DIPs, in physical pixels.
pub fn place_stack(monitor: &MonitorRect, size: (f32, f32)) -> Rect {
    let area = monitor.rect();
    let margin = (EDGE_MARGIN * scale_of(monitor.dpi)).round();
    let (w, h) = phys_size(size, monitor.dpi);
    clamp_into(
        Rect::new(area.right() - margin - w, area.bottom() - margin - h, w, h),
        area,
    )
}

/// Build the stack scene at rest; `mouse` is in window-local DIPs.
pub fn build_toast_scene(tokens: &DesignTokens, stack: &ToastStack, mouse: Option<(f32, f32)>) -> Canvas<ToastHit> {
    let (_, cards) = stack.layout(tokens);
    let placed: Vec<Placed> = stack.items.iter().zip(cards).map(|(item, rect)| Placed::rest(item, rect)).collect();
    build_frame(tokens, &placed, mouse, None)
}

/// One card as drawn in a frame: its rest rect (also its hit geometry) plus a motion pose.
#[derive(Debug, Clone, Copy)]
struct Placed<'a> {
    item: &'a ToastItem,
    rect: Rect,
    dy: f32,
    scale: f32,
    alpha: f32,
    leaving: bool,
}

impl<'a> Placed<'a> {
    fn rest(item: &'a ToastItem, rect: Rect) -> Self {
        Self { item, rect, dy: 0.0, scale: 1.0, alpha: 1.0, leaving: false }
    }
}

/// Draws posed cards. Leaving cards are faded and register no hits; `pressed` draws a squish.
fn build_frame(
    tokens: &DesignTokens,
    placed: &[Placed],
    mouse: Option<(f32, f32)>,
    pressed: Option<ToastHit>,
) -> Canvas<ToastHit> {
    let mut c = Canvas::new(tokens.clone(), mouse);
    for p in placed {
        let (cmds0, hits0) = (c.cmds.len(), c.hits.len());
        c.with_transform(p.rect, p.scale, (0.0, p.dy), |c| draw_card(c, tokens, p.item, p.rect, pressed));
        if p.alpha < 1.0 {
            let mut tail = c.cmds.split_off(cmds0);
            fade(&mut tail, p.alpha);
            c.cmds.extend(tail);
        }
        if p.leaving {
            c.hits.truncate(hits0);
        }
    }
    c
}

fn draw_card(c: &mut Canvas<ToastHit>, tokens: &DesignTokens, item: &ToastItem, card: Rect, pressed: Option<ToastHit>) {
    let pal = c.pal;
    let status = if item.ok { pal.ok } else { pal.crit };
    let border = if item.ok {
        pal.border
    } else {
        ThemePalette::with_alpha(status, 0xB0)
    };
    popup_card(c, card, border);
    c.hit(card, ToastHit::Body(item.id));

    let text_h = item.text_height(tokens);
    let body_h = text_h.max(THUMB_H);
    let (x, y) = (card.x + PAD, card.y + PAD);

    let text_x = if let Some(bmp) = item.valid_thumbnail() {
        let slot = Rect::new(x, y + ((body_h - THUMB_H) * 0.5).floor(), THUMB_W, THUMB_H);
        // Cover the slot at the source aspect ratio, cropping the overflow instead of distorting.
        let (bw, bh) = (bmp.width as f32, bmp.height as f32);
        let k = (slot.w / bw).max(slot.h / bh);
        let (w, h) = (bw * k, bh * k);
        c.begin_clip(slot);
        c.bitmap(
            Rect::new(slot.x + (slot.w - w) * 0.5, slot.y + (slot.h - h) * 0.5, w, h),
            bmp.key,
            bmp.width,
            bmp.height,
            bmp.bgra.clone(),
        );
        c.end_clip();
        c.stroke(slot, 0.0, pal.border, 1.0);
        slot.right() + PAD
    } else {
        let glyph = if item.ok { "\u{E73E}" } else { "\u{E783}" };
        c.text(
            Rect::new(x, y, 24.0, body_h),
            glyph,
            FontRole::Icon,
            status,
            Align::Center,
        );
        x + 24.0 + 10.0
    };

    let close = Rect::new(card.right() - CLOSE_SIZE - 6.0, card.y + 6.0, CLOSE_SIZE, CLOSE_SIZE);
    let text_w = (close.x - 6.0 - text_x).max(0.0);
    let title_y = y + ((body_h - text_h) * 0.5).floor();
    c.text(
        Rect::new(text_x, title_y, text_w, title_h(tokens)),
        item.title.as_str(),
        FontRole::BodyBold,
        if item.ok { pal.text } else { status },
        Align::Left,
    );
    if !item.subtitle.is_empty() {
        c.text(
            Rect::new(text_x, title_y + title_h(tokens), text_w, subtitle_h(tokens)),
            item.subtitle.as_str(),
            FontRole::Small,
            pal.muted,
            Align::Left,
        );
    }

    let close_hot = c.hovered(&close);
    let close_down = close_hot && pressed == Some(ToastHit::Close(item.id));
    lift_press(c, close, 0.0, f32::from(u8::from(close_down)), |c| {
        if close_hot {
            let bg = if close_down { mix(pal.pill_hover, pal.border, 0.5) } else { pal.pill_hover };
            c.fill(close, tokens.pill_radius, bg);
        }
        let close_fg = if close_hot { pal.text } else { pal.muted };
        c.text(close, "\u{E711}", FontRole::Icon, close_fg, Align::Center);
    });
    c.hit(close, ToastHit::Close(item.id));

    if item.actions.is_empty() {
        return;
    }
    let avail = card.w - 2.0 * PAD;
    let n = item.actions.len() as f32;
    let widths: Vec<f32> = item
        .actions
        .iter()
        .map(|(_, label)| (estimate_text_width(label, tokens.small_size) + 24.0).max(56.0))
        .collect();
    let natural = widths.iter().sum::<f32>() + ACTION_GAP * (n - 1.0);
    let shared = ((avail - ACTION_GAP * (n - 1.0)) / n).max(0.0);
    let mut ax = x;
    for (i, (action, label)) in item.actions.iter().enumerate() {
        // Too many or too long labels: split the row evenly and let the text ellipsize.
        let w = if natural <= avail { widths[i] } else { shared };
        let r = Rect::new(ax, y + body_h + ACTION_TOP, w, ACTION_H);
        let hot = c.hovered(&r);
        let down = hot && pressed == Some(ToastHit::Action(item.id, *action));
        let hover = f32::from(u8::from(hot));
        lift_press(c, r, hover, f32::from(u8::from(down)), |c| {
            c.pill(r, hover, pal.accent);
            let label_fg = if i == 0 || hot { pal.accent } else { pal.text };
            c.text(
                r.inset(6.0, 0.0),
                label.as_str(),
                FontRole::Small,
                label_fg,
                Align::Center,
            );
        });
        c.hit(r, ToastHit::Action(item.id, *action));
        ax += w + ACTION_GAP;
    }
}

/// Rise of an entering toast, in DIPs; the window keeps this much transparent room at the bottom.
const ENTER_DY: f32 = EDGE_MARGIN;
/// Scale a leaving toast shrinks to while it fades.
const EXIT_SCALE: f32 = 0.96;
/// Re-check delay while the pointer pauses expiry.
const HOVER_POLL: Duration = Duration::from_millis(500);

/// Springs of one live toast: `slot` = offset of its bottom edge above the stack bottom (`GLIDE`),
/// `pop` = enter rise (`POP`), `alpha` = enter fade (`HOVER`).
#[derive(Debug, Clone, Copy)]
struct CardMotion {
    slot: Spring,
    pop: Spring,
    alpha: Spring,
    h: f32,
}

impl CardMotion {
    fn settled(&self) -> bool {
        self.slot.settled() && self.pop.settled() && self.alpha.settled()
    }
}

/// A closed or expired toast playing its exit.
#[derive(Debug, Clone)]
struct Leaving {
    item: ToastItem,
    slot: f32,
    dy: f32,
    h: f32,
    /// Seconds into the exit.
    t: f32,
}

fn exit_secs() -> f32 {
    EXIT_MS as f32 / 1000.0
}

/// Posed cards for one frame and the content height they need. `held` keeps a taller window while
/// cards move so it is not resized every frame.
fn frame<'a>(
    tokens: &DesignTokens,
    stack: &'a ToastStack,
    motion: &HashMap<u64, CardMotion>,
    leaving: &'a [Leaving],
    held: f32,
) -> (f32, Vec<Placed<'a>>) {
    let ((w, h), cards) = stack.layout(tokens);
    let mut posed: Vec<(&ToastItem, f32, f32, f32, f32, f32, bool)> = Vec::new();
    let mut need = h;
    for (item, card) in stack.items.iter().zip(&cards) {
        let rest = h - card.bottom();
        let m = motion.get(&item.id);
        let slot = m.map_or(rest, |m| m.slot.x);
        let dy = m.map_or(0.0, |m| m.pop.x);
        let a = m.map_or(1.0, |m| m.alpha.x.clamp(0.0, 1.0));
        need = need.max(slot + card.h);
        posed.push((item, slot, card.h, dy, a, 1.0, false));
    }
    for l in leaving {
        let e = ease_out_cubic(l.t / exit_secs());
        need = need.max(l.slot + l.h);
        posed.push((&l.item, l.slot, l.h, l.dy, 1.0 - e, lerp(1.0, EXIT_SCALE, e), true));
    }
    let win_h = need.max(held);
    let placed = posed
        .into_iter()
        .map(|(item, slot, ch, dy, alpha, scale, leaving)| Placed {
            item,
            rect: Rect::new(0.0, win_h - slot - ch, w, ch),
            dy,
            scale,
            alpha,
            leaving,
        })
        .collect();
    (need, placed)
}

/// Never-activating popup presenting a [`ToastStack`], with one companion shadow per card.
///
/// New toasts rise in with a `POP` spring, the rest of the stack glides (`GLIDE`) into place, and
/// closed or expired toasts fade out over 160 ms. Hovering pauses expiry. Motion frames come from
/// the overlay's own timer (via [`Self::pump`]) and stop as soon as everything is settled.
pub struct ToastHost {
    pub stack: ToastStack,
    window: OverlayWindow,
    surface: LayeredSurface,
    shadows: Vec<ShadowHost>,
    monitor: Option<MonitorRect>,
    mouse: Option<(f32, f32)>,
    pressed: Option<ToastHit>,
    motion: HashMap<u64, CardMotion>,
    leaving: Vec<Leaving>,
    clock: Clock,
    hover_since: Option<Instant>,
    held_h: f32,
}

impl Default for ToastHost {
    fn default() -> Self {
        Self {
            stack: ToastStack::default(),
            window: OverlayWindow::new(OverlayKind::NoActivate),
            surface: LayeredSurface::default(),
            shadows: Vec::new(),
            monitor: None,
            mouse: None,
            pressed: None,
            motion: HashMap::new(),
            leaving: Vec::new(),
            clock: Clock::default(),
            hover_since: None,
            held_h: 0.0,
        }
    }
}

impl ToastHost {
    pub fn hwnd(&self) -> Option<HWND> {
        self.window.hwnd()
    }

    /// Post `msg` to `owner` when input is waiting; the owner then calls [`Self::pump`].
    pub fn set_notify(&self, owner: HWND, msg: u32) {
        self.window.set_notify(owner, msg);
    }

    /// Add a toast, moving the whole stack to the monitor chosen by [`pick_toast_monitor`].
    pub fn push(
        &mut self,
        gfx: &Gfx,
        tokens: &DesignTokens,
        item: ToastItem,
        monitors: &[MonitorRect],
        active_game_monitor: Option<usize>,
    ) -> Result<()> {
        let id = item.id;
        let before = self.stack.items.clone();
        self.stack.push(item);
        for old in before {
            if old.id != id && !self.stack.items.iter().any(|t| t.id == old.id) {
                self.retire(old);
            }
        }
        self.reflow(tokens);
        self.retarget(gfx, tokens, monitors, active_game_monitor)
    }

    /// Re-evaluate the target monitor, e.g. on display changes or when a game starts.
    pub fn retarget(
        &mut self,
        gfx: &Gfx,
        tokens: &DesignTokens,
        monitors: &[MonitorRect],
        active_game_monitor: Option<usize>,
    ) -> Result<()> {
        let pick = pick_toast_monitor(monitors, active_game_monitor);
        self.monitor = monitors.get(pick).copied();
        // Only one monitor and a game on it: keep motion at 60 Hz over the game.
        let over_game = active_game_monitor == Some(pick);
        self.window.set_rate_cap(if over_game { GAME_RATE_CAP } else { RateCap::Monitor });
        self.paint(gfx, tokens)
    }

    /// Expire stale toasts; returns the delay until the next tick is needed. Expiry waits while
    /// the pointer rests on the stack.
    pub fn tick(&mut self, gfx: &Gfx, tokens: &DesignTokens, now: Instant) -> Result<Option<Duration>> {
        if self.hover_since.is_some() && !self.stack.is_empty() {
            return Ok(Some(HOVER_POLL));
        }
        let expired: Vec<ToastItem> = self.stack.items.iter().filter(|t| t.is_expired(now)).cloned().collect();
        if self.stack.expire(now) {
            expired.into_iter().for_each(|t| self.retire(t));
            self.reflow(tokens);
            self.paint(gfx, tokens)?;
        }
        Ok(self.stack.next_expiry(now))
    }

    /// Process queued input and motion frames. Closed and actioned toasts are already removed
    /// from the stack.
    pub fn pump(&mut self, gfx: &Gfx, tokens: &DesignTokens) -> Result<Vec<ToastHit>> {
        let events = self.window.drain();
        if events.is_empty() || (self.stack.is_empty() && self.leaving.is_empty()) {
            return Ok(Vec::new());
        }
        let clicks: Vec<ToastHit> = events
            .into_iter()
            .filter_map(|ev| self.apply(tokens, ev))
            .collect();
        self.advance();
        // A paint failure must not swallow clicks the user already made.
        match self.paint(gfx, tokens) {
            Err(e) if clicks.is_empty() => Err(e),
            _ => Ok(clicks),
        }
    }

    /// Moves a removed toast into the exit animation.
    fn retire(&mut self, item: ToastItem) {
        let Some(m) = self.motion.remove(&item.id) else { return };
        if motion::enabled() {
            self.leaving.push(Leaving { item, slot: m.slot.x, dy: m.pop.x, h: m.h, t: 0.0 });
        }
    }

    /// Retargets every live toast's springs after the stack changed; new toasts start popping in.
    fn reflow(&mut self, tokens: &DesignTokens) {
        let enabled = motion::enabled();
        let ((_, h), cards) = self.stack.layout(tokens);
        self.motion.retain(|id, _| self.stack.items.iter().any(|t| t.id == *id));
        for (item, card) in self.stack.items.iter().zip(cards) {
            let rest = h - card.bottom();
            let m = self.motion.entry(item.id).or_insert_with(|| {
                let mut pop = preset::POP.spring(ENTER_DY);
                let mut alpha = preset::HOVER.spring(0.0);
                pop.set(0.0);
                alpha.set(1.0);
                CardMotion { slot: preset::GLIDE.spring(rest), pop, alpha, h: card.h }
            });
            m.h = card.h;
            m.slot.set(rest);
            if !enabled {
                for s in [&mut m.slot, &mut m.pop, &mut m.alpha] {
                    let t = s.target;
                    s.snap(t);
                }
            }
        }
        if !enabled {
            self.leaving.clear();
        }
    }

    fn animating(&self) -> bool {
        !self.leaving.is_empty() || self.motion.values().any(|m| !m.settled())
    }

    /// Advances every spring and exit by wall-clock time; `true` while anything moves.
    fn advance(&mut self) -> bool {
        if !self.animating() {
            self.clock.stop();
            return false;
        }
        let dt = self.clock.tick();
        self.advance_by(dt)
    }

    fn advance_by(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for m in self.motion.values_mut() {
            moving |= m.slot.step(dt) | m.pop.step(dt) | m.alpha.step(dt);
        }
        for l in &mut self.leaving {
            l.t += dt;
        }
        self.leaving.retain(|l| l.t < exit_secs());
        moving |= !self.leaving.is_empty();
        if !moving {
            self.clock.stop();
        }
        moving
    }

    fn frame_canvas(&self, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> Canvas<ToastHit> {
        let (_, placed) = frame(tokens, &self.stack, &self.motion, &self.leaving, self.held_h);
        build_frame(tokens, &placed, mouse, self.pressed)
    }

    fn hit_at(&self, tokens: &DesignTokens, px: (i32, i32)) -> Option<ToastHit> {
        let pt = to_dip(px, self.monitor.map_or(96, |m| m.dpi));
        hit_test(&self.frame_canvas(tokens, None).hits, pt)
    }

    /// Ends a hover pause, pushing every deadline back by the time spent hovering.
    fn resume(&mut self, now: Instant) {
        if let Some(t0) = self.hover_since.take() {
            let paused = now.saturating_duration_since(t0);
            for t in &mut self.stack.items {
                t.created_at += paused;
            }
        }
    }

    fn remove_animated(&mut self, id: u64) {
        if let Some(item) = self.stack.items.iter().find(|t| t.id == id).cloned() {
            self.stack.remove(id);
            self.retire(item);
        }
    }

    fn apply(&mut self, tokens: &DesignTokens, ev: OverlayEvent) -> Option<ToastHit> {
        match ev {
            OverlayEvent::MouseMove(x, y) => {
                if self.hover_since.is_none() {
                    self.hover_since = Some(Instant::now());
                }
                self.mouse = Some(to_dip((x, y), self.monitor.map_or(96, |m| m.dpi)));
            }
            OverlayEvent::MouseLeave => {
                self.mouse = None;
                self.pressed = None;
                self.resume(Instant::now());
            }
            OverlayEvent::LeftDown(x, y) => self.pressed = self.hit_at(tokens, (x, y)),
            OverlayEvent::LeftUp(x, y) => {
                let pressed = self.pressed.take()?;
                if self.hit_at(tokens, (x, y)) == Some(pressed) {
                    if let ToastHit::Close(id) | ToastHit::Action(id, _) = pressed {
                        self.remove_animated(id);
                        self.reflow(tokens);
                    }
                    return Some(pressed);
                }
            }
            OverlayEvent::RightDown(_, _)
            | OverlayEvent::RightUp(_, _)
            | OverlayEvent::Wheel(_)
            | OverlayEvent::Key(_)
            | OverlayEvent::Char(_)
            | OverlayEvent::Dismiss
            | OverlayEvent::Frame
            | OverlayEvent::TransitDone => {}
        }
        None
    }

    /// Hide and drop every toast.
    pub fn clear(&mut self) {
        self.stack = ToastStack::default();
        self.motion.clear();
        self.leaving.clear();
        self.hide();
    }

    fn hide(&mut self) {
        self.mouse = None;
        self.pressed = None;
        self.hover_since = None;
        self.held_h = 0.0;
        self.clock.stop();
        self.shadows.iter_mut().for_each(ShadowHost::hide);
        self.window.hide();
    }

    /// Repaint, e.g. after a theme change. Hides the window when there is nothing to show.
    pub fn paint(&mut self, gfx: &Gfx, tokens: &DesignTokens) -> Result<()> {
        let visible = !(self.stack.is_empty() && self.leaving.is_empty());
        let Some(monitor) = self.monitor.filter(|_| visible) else {
            self.hide();
            return Ok(());
        };
        self.window.ensure_created()?;
        let animating = self.animating();
        let (need, _) = frame(tokens, &self.stack, &self.motion, &self.leaving, 0.0);
        self.held_h = if animating { self.held_h.max(need) } else { need };
        let (_, placed) = frame(tokens, &self.stack, &self.motion, &self.leaving, self.held_h);
        let ((w, _), _) = self.stack.layout(tokens);
        let s = scale_of(monitor.dpi);
        // Transparent room below the cards for the enter rise, inside the screen-edge margin.
        let pad = (ENTER_DY * s).round();
        let mut rect = place_stack(&monitor, (w, self.held_h + ENTER_DY));
        rect.y += pad;
        let rect = clamp_into(rect, monitor.rect());
        let canvas = build_frame(tokens, &placed, self.mouse, self.pressed);
        if let Err(e) = present_popup(&mut self.surface, gfx, &self.window, to_win_rect(rect), monitor.dpi, &canvas) {
            self.surface.reset();
            return Err(e);
        }
        self.shadows.resize_with(self.shadows.len().max(placed.len()), ShadowHost::default);
        for (i, shadow) in self.shadows.iter_mut().enumerate() {
            match placed.get(i) {
                Some(p) => {
                    let card = p.rect;
                    let (cw, ch) = (card.w * p.scale, card.h * p.scale);
                    let (cx, cy) = (card.x + (card.w - cw) * 0.5, card.y + (card.h - ch) * 0.5 + p.dy);
                    let px = Rect::new(rect.x + cx * s, rect.y + cy * s, cw * s, ch * s);
                    let radius = card_radius_px(tokens, card, monitor.dpi);
                    let alpha = (p.alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
                    shadow.sync_behind(to_win_rect(px), radius, tokens.shadow_strength, alpha);
                }
                None => shadow.hide(),
            }
        }
        self.window.show_raised();
        if animating {
            self.window.start_frames();
        } else {
            self.window.stop_frames();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;
    use crate::scene::Cmd;

    fn mon(left: i32, is_primary: bool) -> MonitorRect {
        MonitorRect {
            left,
            top: 0,
            right: left + 1920,
            bottom: 1040,
            dpi: 96,
            is_primary,
        }
    }

    fn toast(id: u64, t0: Instant, ttl_ms: u64) -> ToastItem {
        ToastItem {
            id,
            title: "Replay ready".into(),
            subtitle: "clip.mp4".into(),
            thumbnail: None,
            actions: Vec::new(),
            ok: true,
            created_at: t0,
            ttl_ms,
        }
    }

    fn thumb(w: u32, h: u32) -> BitmapData {
        BitmapData {
            key: 1,
            width: w,
            height: h,
            bgra: vec![0xFF; (w * h * 4) as usize].into(),
        }
    }

    fn ids(s: &ToastStack) -> Vec<u64> {
        s.items().iter().map(|t| t.id).collect()
    }

    #[test]
    fn toast_monitor_always_avoids_game() {
        let layouts = [
            vec![mon(0, true), mon(1920, false)],
            vec![mon(0, false), mon(1920, true)],
            vec![mon(0, false), mon(1920, true), mon(3840, false)],
        ];
        for ms in &layouts {
            for game in 0..ms.len() {
                assert_ne!(pick_toast_monitor(ms, Some(game)), game);
            }
        }
        // Game on the primary -> secondary; game on a secondary -> another secondary first.
        assert_eq!(pick_toast_monitor(&layouts[0], Some(0)), 1);
        assert_eq!(pick_toast_monitor(&layouts[0], Some(1)), 0);
        assert_eq!(pick_toast_monitor(&layouts[2], Some(0)), 2);
        assert_eq!(pick_toast_monitor(&layouts[2], Some(1)), 0);
    }

    #[test]
    fn toast_monitor_fallbacks() {
        assert_eq!(pick_toast_monitor(&[mon(0, true)], Some(0)), 0);
        assert_eq!(pick_toast_monitor(&[mon(0, true)], None), 0);
        assert_eq!(pick_toast_monitor(&[], Some(3)), 0);
        let two = [mon(0, false), mon(1920, true)];
        assert_eq!(pick_toast_monitor(&two, None), 1);
        assert_eq!(pick_toast_monitor(&two, Some(99)), 1);
    }

    #[test]
    fn monitor_lookup_contains_or_nearest() {
        let ms = [mon(-1920, false), mon(0, true)];
        assert_eq!(monitor_index_at(&ms, (-1, 500)), Some(0));
        assert_eq!(monitor_index_at(&ms, (0, 500)), Some(1));
        assert_eq!(monitor_index_at(&ms, (900, 1070)), Some(1));
        assert_eq!(monitor_index_at(&[], (0, 0)), None);
    }

    #[test]
    fn stack_caps_at_three_dropping_oldest_and_replaces_same_id() {
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        for id in 1..=5 {
            s.push(toast(id, t0, 1000));
        }
        assert_eq!(ids(&s), [3, 4, 5]);
        s.push(toast(3, t0, 1000));
        assert_eq!(ids(&s), [4, 5, 3]);
    }

    #[test]
    fn expiry_removes_only_stale_toasts() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut s = ToastStack::default();
        s.push(toast(1, t0, 1000));
        s.push(toast(2, t0, 3000));
        assert_eq!(s.next_expiry(t0), Some(Duration::from_millis(1000)));
        assert!(!s.expire(at(999)));
        assert!(s.expire(at(1000)));
        assert_eq!(ids(&s), [2]);
        assert!(s.expire(at(5000)));
        assert!(s.is_empty());
        assert_eq!(s.next_expiry(at(5000)), None);
    }

    #[test]
    fn stack_anchors_bottom_right_with_dpi_scaled_margin() {
        let mut m = mon(1920, false);
        assert_eq!(
            place_stack(&m, (340.0, 100.0)),
            Rect::new(3484.0, 924.0, 340.0, 100.0)
        );
        m.dpi = 144;
        let r = place_stack(&m, (340.0, 100.0));
        assert_eq!((r.right(), r.bottom(), r.w), (3816.0, 1016.0, 510.0));
        m.bottom = 80;
        assert!(inside(place_stack(&m, (340.0, 400.0)), m.rect()));
    }

    #[test]
    fn scene_is_circle_free_with_thumbnail_actions_and_close() {
        let t = tokens();
        let t0 = Instant::now();
        let mut s = ToastStack::default();
        let mut item = toast(7, t0, 1000);
        item.thumbnail = Some(thumb(160, 90));
        item.actions = vec![(ActionId(1), "Open".into()), (ActionId(2), "Copy path".into())];
        s.push(item);
        let mut failed = toast(8, t0, 1000);
        failed.ok = false;
        s.push(failed);

        let ((w, h), cards) = s.layout(&t);
        assert!((320.0..=360.0).contains(&w));
        assert!(cards[0].intersect(&cards[1]).is_none());
        assert_eq!(h, cards[1].bottom());

        let c = build_toast_scene(&t, &s, Some((w / 2.0, 20.0)));
        assert_circle_free(&c.cmds);
        let clip = c.cmds.iter().find_map(|x| match x {
            Cmd::PushClip(r) => Some((r.w, r.h)),
            _ => None,
        });
        assert_eq!(clip, Some((72.0, 42.0)));
        let bmp = c.cmds.iter().find_map(|x| match x {
            Cmd::Bitmap { rect, .. } => Some(*rect),
            _ => None,
        });
        let bmp = bmp.expect("thumbnail drawn");
        assert!((bmp.w / bmp.h - 16.0 / 9.0).abs() < 0.01 && bmp.w >= 72.0 && bmp.h >= 42.0);
        for (r, a) in &c.hits {
            if !matches!(a, ToastHit::Body(_)) {
                assert_eq!(hit_test(&c.hits, (r.x + r.w / 2.0, r.y + r.h / 2.0)), Some(*a));
            }
        }
        for want in [
            ToastHit::Action(7, ActionId(1)),
            ToastHit::Action(7, ActionId(2)),
            ToastHit::Close(7),
            ToastHit::Close(8),
        ] {
            assert!(c.hits.iter().any(|h| h.1 == want));
        }
    }

    #[test]
    fn crowded_actions_stay_inside_card_and_bad_thumbnail_is_ignored() {
        let t = tokens();
        let mut s = ToastStack::default();
        let mut item = toast(1, Instant::now(), 1000);
        item.actions = (0..6)
            .map(|i| (ActionId(i), "A rather long action label".into()))
            .collect();
        item.thumbnail = Some(BitmapData {
            bgra: vec![0; 4].into(),
            ..thumb(160, 90)
        });
        s.push(item);
        let (_, cards) = s.layout(&t);
        let c = build_toast_scene(&t, &s, None);
        assert!(c.hits.iter().all(|(r, _)| inside(*r, cards[0])));
        assert!(!c.cmds.iter().any(|x| matches!(x, Cmd::Bitmap { .. })));
        assert_circle_free(&c.cmds);
    }

    #[test]
    fn click_needs_press_and_release_and_close_removes() {
        let t = tokens();
        let mut h = ToastHost::default();
        h.stack.push(toast(1, Instant::now(), 1000));
        let hits = build_toast_scene(&t, &h.stack, None).hits;
        let r = hits.iter().find(|x| x.1 == ToastHit::Close(1)).unwrap().0;
        let (x, y) = (r.x as i32 + 8, r.y as i32 + 8);
        assert_eq!(h.apply(&t, OverlayEvent::LeftUp(x, y)), None);
        h.apply(&t, OverlayEvent::LeftDown(x, y));
        assert_eq!(h.apply(&t, OverlayEvent::LeftUp(x, y)), Some(ToastHit::Close(1)));
        assert!(h.stack.is_empty());
    }

    #[test]
    fn enumerated_monitors_have_sane_bounds() {
        for m in enum_monitors() {
            assert!(m.right > m.left && m.bottom > m.top && m.dpi >= 96);
        }
    }

    #[test]
    fn toasts_over_a_single_game_monitor_cap_motion_at_60_hz() {
        let _g = crate::pacer::test_guard();
        let gfx = Gfx::new().unwrap();
        let t = tokens();
        let mut host = ToastHost::default();
        let ms = [mon(0, true)];
        host.push(&gfx, &t, toast(1, Instant::now(), 4000), &ms, Some(0)).unwrap();
        assert_eq!(host.window.rate_cap(), RateCap::Max(60));
        host.retarget(&gfx, &t, &ms, None).unwrap();
        assert_eq!(host.window.rate_cap(), RateCap::Monitor);
        // With two monitors the stack leaves the game's monitor and runs at full rate.
        let two = [mon(0, true), mon(1920, false)];
        host.retarget(&gfx, &t, &two, Some(0)).unwrap();
        assert_eq!(host.window.rate_cap(), RateCap::Monitor);
        host.clear();
    }
}
