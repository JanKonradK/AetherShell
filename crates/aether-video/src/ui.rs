//! Aether Video window scene (W1B). Pure: no window or device, so the zero-circles / radius
//! invariants are unit-tested over every state (`tests`), and the release present bench
//! (`tests/ui_bench.rs`) renders exactly what the window renders.
//!
//! Layers, back to front: the video stage (`Cmd::BitmapLive { slot: VIDEO_SLOT, gen }`, centred
//! and aspect-fitted; letterbox is the cleared background), the open-error card, subtitles, the
//! caption band (windowed only), the playlist drawer, the floating HUD, the scrub tooltip and a
//! toast. Every shape is a rect with radius `<= 0.4 * min(w, h)`.

use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;

use aether_types::DesignTokens;
use aether_ui::chrome::{self, ChromeState};
use aether_ui::scene::{Align, BitmapData, Canvas, Cmd, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, Segmented};

use crate::hud::{self, fmt_time, Hud, HudFeatures, HudLayout, SPEED_LABELS};
use crate::player::{FrameRef, OpenError, PlayerState};
use crate::playlist::Playlist;
use crate::srt::SrtCue;

/// `Cmd::BitmapLive` slot of the video frame.
pub const VIDEO_SLOT: u64 = 0x7A1D_E000_0001;
/// Caption band height (windowed mode).
pub const CAPTION_H: f32 = chrome::CAPTION_DIP;
/// Playlist drawer width and row height.
pub const DRAWER_W: f32 = 320.0;
pub const ROW_H: f32 = 44.0;

pub const GLYPH_PLAY: &str = "\u{E768}";
pub const GLYPH_PAUSE: &str = "\u{E769}";
pub const GLYPH_BACK: &str = "\u{EB9E}";
pub const GLYPH_FWD: &str = "\u{EB9D}";
pub const GLYPH_PREV: &str = "\u{E892}";
pub const GLYPH_NEXT: &str = "\u{E893}";
pub const GLYPH_VOLUME: &str = "\u{E767}";
pub const GLYPH_MUTE: &str = "\u{E74F}";
pub const GLYPH_LOOP: &str = "\u{E8EE}";
pub const GLYPH_CC: &str = "\u{E7F0}";
pub const GLYPH_CAPTURE: &str = "\u{E722}";
pub const GLYPH_LIST: &str = "\u{E8FD}";
pub const GLYPH_FULLSCREEN: &str = "\u{E740}";
pub const GLYPH_WINDOWED: &str = "\u{E73F}";
pub const GLYPH_ERROR: &str = "\u{E783}";
pub const GLYPH_STORE: &str = "\u{E719}";

/// Hit targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Act {
    /// The video area: click play / pause, double-click fullscreen.
    Stage,
    /// The HUD panel background (absorbs clicks).
    Panel,
    PlayPause,
    Back10,
    Fwd10,
    Prev,
    Next,
    Mute,
    Volume,
    Speed(u8),
    Loop,
    Captions,
    Capture,
    Playlist,
    Fullscreen,
    Scrub,
    /// The drawer background (absorbs clicks, wheel scrolls).
    Drawer,
    Item(usize),
    /// Opens the Store page of the missing codec extension.
    Store,
}

/// Dirty-tracking regions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Region {
    Stage,
    Error,
    Subtitles,
    Caption,
    Drawer,
    Hud,
    Tooltip,
    Toast,
}

/// The frame to show: `gen` changes with every new picture.
#[derive(Debug, Clone)]
pub struct StageFrame {
    pub gen: u64,
    pub bitmap: Arc<BitmapData>,
}

impl StageFrame {
    /// Wraps a player frame (repacked only when rows are padded).
    pub fn from_frame(f: &FrameRef) -> Option<Self> {
        let (w, h, stride) = (f.width as usize, f.height as usize, f.stride as usize);
        if w == 0 || h == 0 || stride < w * 4 || f.bgra.len() < stride * (h - 1) + w * 4 {
            return None;
        }
        let bgra: Arc<[u8]> = if stride == w * 4 {
            f.bgra.clone()
        } else {
            let mut v = Vec::with_capacity(w * h * 4);
            for row in f.bgra.chunks(stride).take(h) {
                v.extend_from_slice(&row[..w * 4]);
            }
            v.into()
        };
        Some(Self { gen: f.gen, bitmap: Arc::new(BitmapData { key: f.gen, width: f.width, height: f.height, bgra }) })
    }
}

/// Everything a frame of the window shows.
pub struct View<'a> {
    /// Client size in DIPs.
    pub size: (f32, f32),
    pub title: &'a str,
    pub frame: Option<&'a StageFrame>,
    /// Native picture aspect source (`(0, 0)` = use the frame).
    pub video_size: (u32, u32),
    pub error: Option<&'a OpenError>,
    pub loading: bool,
    pub state: PlayerState,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub rate: f32,
    pub muted: bool,
    pub has_audio: bool,
    pub hud: &'a Hud,
    pub cue: Option<&'a SrtCue>,
    pub has_subs: bool,
    pub subs_on: bool,
    pub playlist: &'a Playlist,
    pub fullscreen: bool,
    pub chrome: &'a ChromeState,
    pub active: bool,
    pub mouse: Option<(f32, f32)>,
    pub toast: Option<&'a str>,
    /// Text width in DIPs.
    pub measure: &'a dyn Fn(&str, FontRole) -> f32,
}

/// Geometry the host needs for pointer mapping.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub video: Option<Rect>,
    /// The HUD as drawn (offset by the reveal); `None` while hidden.
    pub hud: Option<HudLayout>,
    pub drawer: Option<Rect>,
    /// Drawer list viewport (rows scroll inside it).
    pub list: Option<Rect>,
}

/// A built frame.
pub struct SceneOut {
    pub canvas: Canvas<Act>,
    pub regions: Vec<(Region, Range<usize>, Rect)>,
    /// Caption rects that are buttons, not drag areas.
    pub interactive: Vec<Rect>,
    pub layout: Layout,
}

fn alpha(c: u32, a: u8) -> u32 {
    (c & 0xFFFF_FF00) | u32::from(a)
}

fn scale_alpha(c: u32, t: f32) -> u32 {
    alpha(c, ((c & 0xFF) as f32 * t.clamp(0.0, 1.0)).round() as u8)
}

/// Aspect-fits `w x h` centred in `bounds` (upscales; letterbox / pillarbox around it).
pub fn fit_rect((w, h): (u32, u32), bounds: Rect) -> Option<Rect> {
    if w == 0 || h == 0 || bounds.w <= 0.0 || bounds.h <= 0.0 {
        return None;
    }
    let k = (bounds.w / w as f32).min(bounds.h / h as f32);
    let (dw, dh) = (w as f32 * k, h as f32 * k);
    Some(Rect::new(bounds.x + (bounds.w - dw) * 0.5, bounds.y + (bounds.h - dh) * 0.5, dw, dh))
}

/// HUD features for a view.
pub fn features(v: &View<'_>) -> HudFeatures {
    HudFeatures { playlist: v.playlist.len() > 1, captions: v.has_subs, fullscreen: v.fullscreen, audio: v.has_audio }
}

struct B<'a> {
    c: Canvas<Act>,
    regions: Vec<(Region, Range<usize>, Rect)>,
    interactive: Vec<Rect>,
    v: &'a View<'a>,
}

impl B<'_> {
    fn region(&mut self, key: Region, bounds: Rect, f: impl FnOnce(&mut Self)) {
        let start = self.c.cmds.len();
        f(self);
        let end = self.c.cmds.len();
        self.regions.push((key, start..end, bounds));
    }

    /// Level-2 popover: `surface_hi` + 1 px border (the HUD, drawer and tooltip float over video).
    fn popover(&mut self, r: Rect, radius: f32) {
        let (hi, border) = (self.c.tokens.surface_hi, self.c.pal.border);
        self.c.fill(r, radius, alpha(hi, 0xF2));
        self.c.stroke(r, radius, alpha(border, 0x80), 1.0);
    }

    fn line_h(&self, role: FontRole) -> f32 {
        let t = &self.c.tokens;
        match role {
            FontRole::Small | FontRole::Mono => t.small_size * 1.5,
            FontRole::Title => t.title_size * 1.4,
            _ => t.body_size * 1.5,
        }
    }
}

/// Builds the window's scene.
pub fn build(v: &View<'_>, tokens: &DesignTokens) -> SceneOut {
    let mut b = B { c: Canvas::new(tokens.clone(), v.mouse), regions: Vec::new(), interactive: Vec::new(), v };
    let (w, h) = v.size;
    let full = Rect::new(0.0, 0.0, w.max(0.0), h.max(0.0));
    let reveal = v.hud.reveal();

    // Stage: the hit target under everything, then the picture.
    let aspect = if v.video_size.0 > 0 && v.video_size.1 > 0 {
        v.video_size
    } else {
        v.frame.map_or((0, 0), |f| (f.bitmap.width, f.bitmap.height))
    };
    let video = v.frame.and_then(|_| fit_rect(aspect, full));
    b.region(Region::Stage, video.unwrap_or(full), |b| {
        b.c.hit(full, Act::Stage);
        if let (Some(f), Some(r)) = (v.frame, video) {
            b.c.bitmap_live(r, None, VIDEO_SLOT, f.gen, f.bitmap.clone());
        } else if v.error.is_none() && v.loading {
            let lh = b.line_h(FontRole::Body);
            let pal = b.c.pal;
            b.c.text(Rect::new(0.0, (h - lh) * 0.5, w, lh), "Opening\u{2026}", FontRole::Body, pal.muted, Align::Center);
        }
    });

    if let Some(e) = v.error {
        error_card(&mut b, e);
    }

    // HUD geometry (at rest) and its glide offset.
    let rest = HudLayout::compute(tokens, v.size, features(v), v.measure);
    let hud_drawn = (reveal > 1e-3 && v.error.is_none()).then(|| rest.offset((1.0 - reveal) * (hud::PANEL_H + hud::PANEL_MARGIN)));

    if v.subs_on {
        if let Some(cue) = v.cue {
            subtitles(&mut b, cue, video.unwrap_or(full), hud_drawn.as_ref().map(|l| l.panel.y));
        }
    }

    if !v.fullscreen && (reveal > 1e-3 || v.frame.is_none()) {
        let band = Rect::new(0.0, 0.0, w, CAPTION_H);
        let t = if v.frame.is_none() { 1.0 } else { reveal };
        b.region(Region::Caption, band, |b| {
            let pal = b.c.pal;
            if v.frame.is_some() {
                b.c.fill(band, 0.0, scale_alpha(alpha(pal.panel_bg, 0xD0), t));
            }
            let ink = if v.active { pal.text } else { pal.muted };
            let lh = b.line_h(FontRole::Body);
            let right = chrome::button_rects(w, CAPTION_H)[0].x;
            b.c.text(Rect::new(16.0, (CAPTION_H - lh) * 0.5, (right - 24.0).max(0.0), lh), v.title, FontRole::Body, scale_alpha(ink, t), Align::Left);
            b.c.with_opacity(t, |c| chrome::draw_caption(c, w, v.chrome, v.active));
        });
    }

    let drawer_t = v.hud.drawer_t();
    let mut drawer_rect = None;
    let mut list_rect = None;
    if drawer_t > 1e-3 && v.error.is_none() {
        let top = if v.fullscreen { 16.0 } else { CAPTION_H + 8.0 };
        let bottom = rest.panel.y - 12.0;
        let dw = DRAWER_W.min(w - 32.0).max(0.0);
        let x = w - 16.0 - dw + (1.0 - drawer_t) * (dw + 16.0);
        let r = Rect::new(x, top, dw, (bottom - top).max(0.0));
        if r.h > ROW_H && r.w > 0.0 {
            let lr = drawer(&mut b, r, drawer_t);
            drawer_rect = Some(r);
            list_rect = Some(lr);
        }
    }

    if let Some(l) = &hud_drawn {
        hud_panel(&mut b, l, reveal);
    }
    if let (Some(l), Some(x)) = (&hud_drawn, scrub_tooltip_x(v)) {
        tooltip(&mut b, l, x);
    }
    if let Some(t) = v.toast {
        toast(&mut b, t);
    }
    let layout = Layout { video, hud: hud_drawn, drawer: drawer_rect, list: list_rect };
    SceneOut { canvas: b.c, regions: b.regions, interactive: b.interactive, layout }
}

fn scrub_tooltip_x(v: &View<'_>) -> Option<f32> {
    if v.duration_ms == 0 {
        return None;
    }
    v.hud.hover_track.or_else(|| v.hud.scrub.map(|_| f32::NAN))
}

fn error_card(b: &mut B<'_>, e: &OpenError) {
    let (w, h) = b.v.size;
    let cw = 460.0f32.min(w - 32.0).max(0.0);
    let with_store = e.store_pid.is_some();
    let ch = if with_store { 176.0 } else { 124.0 };
    let r = Rect::new((w - cw) * 0.5, ((h - ch) * 0.5).max(CAPTION_H + 8.0), cw, ch);
    b.region(Region::Error, r, |b| {
        b.c.surface_card(r);
        let pal = b.c.pal;
        let inner = r.inset(20.0, 20.0);
        let th = b.line_h(FontRole::Title);
        b.c.text(Rect::new(inner.x, inner.y, 28.0, th), GLYPH_ERROR, FontRole::Icon, pal.muted, Align::Left);
        b.c.text(Rect::new(inner.x + 32.0, inner.y, (inner.w - 32.0).max(0.0), th), "Can\u{2019}t play this video", FontRole::Title, pal.text, Align::Left);
        let bh = b.line_h(FontRole::Body);
        b.c.text(Rect::new(inner.x, inner.y + th + 12.0, inner.w, bh), e.message.as_str(), FontRole::Body, pal.muted, Align::Left);
        if with_store {
            let bw = 240.0f32.min(inner.w);
            let br = Rect::new(inner.x, r.bottom() - 20.0 - 36.0, bw, 36.0);
            Button::new("Get it from Microsoft Store", ButtonStyle::Primary).icon(GLYPH_STORE).draw(&mut b.c, br, Some(Act::Store));
        }
    });
}

/// High-contrast rounded panels at the bottom of the picture, above the HUD when it is up.
fn subtitles(b: &mut B<'_>, cue: &SrtCue, video: Rect, hud_top: Option<f32>) {
    let lines: Vec<&str> = cue.lines().take(4).collect();
    if lines.is_empty() {
        return;
    }
    let pal = b.c.pal;
    let lh = b.line_h(FontRole::Body).max(1.0) + 4.0;
    let widest = lines.iter().map(|l| (b.v.measure)(l, FontRole::Body)).fold(0.0, f32::max);
    let pw = (widest + 32.0).min(video.w - 16.0).max(0.0);
    let ph = lines.len() as f32 * lh + 12.0;
    let floor = hud_top.map_or(video.bottom() - 24.0, |t| t.min(video.bottom()) - 16.0);
    let r = Rect::new(video.x + (video.w - pw) * 0.5, (floor - ph).max(video.y), pw, ph);
    b.region(Region::Subtitles, r, |b| {
        b.c.fill(r, 8.0, alpha(pal.panel_bg, 0xD8));
        for (i, l) in lines.iter().enumerate() {
            let lr = Rect::new(r.x + 16.0, r.y + 6.0 + i as f32 * lh, (r.w - 32.0).max(0.0), lh);
            b.c.text(lr, *l, FontRole::Body, alpha(pal.text, 0xFF), Align::Center);
        }
    });
}

fn drawer(b: &mut B<'_>, r: Rect, t: f32) -> Rect {
    let pl = b.v.playlist;
    let header = Rect::new(r.x + 16.0, r.y + 12.0, (r.w - 32.0).max(0.0), b.line_h(FontRole::BodyBold));
    let list = Rect::new(r.x + 8.0, header.bottom() + 8.0, (r.w - 16.0).max(0.0), (r.bottom() - header.bottom() - 16.0).max(0.0));
    b.region(Region::Drawer, r, |b| {
        b.c.with_opacity(t, |c| {
            let (hi, border) = (c.tokens.surface_hi, c.pal.border);
            c.fill(r, 12.0, alpha(hi, 0xF2));
            c.stroke(r, 12.0, alpha(border, 0x80), 1.0);
        });
        b.c.hit(r, Act::Drawer);
        let pal = b.c.pal;
        let label = match pl.len() {
            1 => "1 video in this folder".to_string(),
            n => format!("{n} videos in this folder"),
        };
        b.c.text(header, label, FontRole::BodyBold, scale_alpha(pal.text, t), Align::Left);
        b.c.begin_clip(list);
        let first = (pl.scroll / ROW_H).floor().max(0.0) as usize;
        let last = (((pl.scroll + list.h) / ROW_H).ceil() as usize + 1).min(pl.len());
        for i in first..last {
            let Some(item) = pl.get(i) else { break };
            let row = Rect::new(list.x, list.y + i as f32 * ROW_H - pl.scroll, list.w, ROW_H - 4.0);
            let current = pl.current() == Some(i);
            if current {
                b.c.fill(row, 8.0, scale_alpha(pal.pill_hover, t));
            } else if b.c.hovered(&row) {
                b.c.fill(row, 8.0, scale_alpha(pal.pill_bg, t));
            }
            let ink = if current { pal.text } else { pal.muted };
            let lh = b.line_h(FontRole::Body);
            let glyph = if current { GLYPH_PLAY } else { "" };
            b.c.text(Rect::new(row.x + 8.0, row.y + (row.h - lh) * 0.5, 20.0, lh), glyph, FontRole::Icon, scale_alpha(pal.accent, t), Align::Left);
            let role = if current { FontRole::BodyBold } else { FontRole::Body };
            b.c.text(Rect::new(row.x + 32.0, row.y + (row.h - lh) * 0.5, (row.w - 40.0).max(0.0), lh), item.name.as_str(), role, scale_alpha(ink, t), Align::Left);
            b.c.hit(row, Act::Item(i));
        }
        b.c.end_clip();
    });
    list
}

fn hud_panel(b: &mut B<'_>, l: &HudLayout, reveal: f32) {
    let v = b.v;
    b.region(Region::Hud, l.panel, |b| {
        b.c.with_opacity(reveal, |c| {
            let (hi, border) = (c.tokens.surface_hi, c.pal.border);
            c.fill(l.panel, hud::PANEL_RADIUS, alpha(hi, 0xF2));
            c.stroke(l.panel, hud::PANEL_RADIUS, alpha(border, 0x80), 1.0);
        });
        b.c.hit(l.panel, Act::Panel);
        b.c.with_opacity(reveal, |c| hud_contents(c, v, l));
    });
}

fn hud_contents(c: &mut Canvas<Act>, v: &View<'_>, l: &HudLayout) {
    let pal = c.pal;
    let long = v.duration_ms >= 3_600_000;
    let pos = v.hud.scrub.map_or(v.position_ms, |s| s.ms);
    c.text(l.elapsed, fmt_time(pos, long), FontRole::Mono, pal.text, Align::Left);
    let rem = if v.duration_ms > 0 { format!("-{}", fmt_time(v.duration_ms.saturating_sub(pos), long)) } else { String::new() };
    c.text(l.remaining, rem, FontRole::Mono, pal.muted, Align::Right);

    // Timeline: rect track, played fill, A-B span, rect thumb.
    let t = l.track;
    let hot = v.hud.scrub.is_some() || v.hud.hover_track.is_some();
    c.fill(t, 2.0, pal.pill_hover);
    let f = v.hud.thumb.drawn().clamp(0.0, 1.0);
    if v.duration_ms > 0 {
        if let Some(a) = v.hud.ab.a {
            let x0 = t.x + t.w * (a as f32 / v.duration_ms as f32).min(1.0);
            let x1 = v.hud.ab.b.map_or(x0 + 2.0, |b| t.x + t.w * (b as f32 / v.duration_ms as f32).min(1.0));
            c.fill(Rect::new(x0, t.y - 4.0, (x1 - x0).max(2.0), t.h + 8.0), 2.0, alpha(pal.accent, 0x40));
            for x in [Some(x0), v.hud.ab.b.map(|_| x1)].into_iter().flatten() {
                c.fill(Rect::new(x - 1.0, t.y - 6.0, 2.0, t.h + 12.0), 0.0, pal.accent);
            }
        }
        if t.w * f > 0.5 {
            c.fill(Rect::new(t.x, t.y, t.w * f, t.h), 2.0, pal.accent);
        }
        let (tw, th) = if hot { (8.0, 20.0) } else { (6.0, 16.0) };
        let thumb = Rect::new(t.x + t.w * f - tw * 0.5, t.y + t.h * 0.5 - th * 0.5, tw, th);
        c.fill(thumb, 2.0, pal.text);
        c.hit(l.track_hit, Act::Scrub);
    }

    let playing = v.state == PlayerState::Playing;
    for (a, r) in &l.buttons {
        let (glyph, on) = match a {
            Act::PlayPause => (if playing { GLYPH_PAUSE } else { GLYPH_PLAY }, false),
            Act::Back10 => (GLYPH_BACK, false),
            Act::Fwd10 => (GLYPH_FWD, false),
            Act::Prev => (GLYPH_PREV, false),
            Act::Next => (GLYPH_NEXT, false),
            Act::Mute => (if v.muted { GLYPH_MUTE } else { GLYPH_VOLUME }, v.muted),
            Act::Loop => (GLYPH_LOOP, v.hud.ab.a.is_some()),
            Act::Captions => (GLYPH_CC, v.subs_on),
            Act::Capture => (GLYPH_CAPTURE, false),
            Act::Playlist => (GLYPH_LIST, v.hud.drawer_open()),
            Act::Fullscreen => (if v.fullscreen { GLYPH_WINDOWED } else { GLYPH_FULLSCREEN }, false),
            _ => continue,
        };
        let enabled = match a {
            Act::Prev => v.playlist.has_prev(),
            Act::Next => v.playlist.has_next(),
            _ => true,
        };
        Button::new("", ButtonStyle::Ghost).icon(glyph).active(on).draw(c, *r, enabled.then_some(*a));
    }
    if let Some(s) = l.speed {
        let seg = Segmented { items: &SPEED_LABELS, selected: Some(hud::speed_index(v.rate)) };
        seg.draw(c, s, |i| Act::Speed(i as u8));
    }
    if let Some(vr) = l.volume {
        // Rect volume bar: track, fill, rect handle (no circles).
        let track = Rect::new(vr.x + 5.0, vr.y + vr.h * 0.5 - 2.0, (vr.w - 10.0).max(0.0), 4.0);
        let vol = if v.muted { 0.0 } else { v.hud.volume.drawn().clamp(0.0, 1.0) };
        c.fill(track, 2.0, pal.pill_hover);
        if track.w * vol > 0.5 {
            c.fill(Rect { w: track.w * vol, ..track }, 2.0, if v.muted { pal.muted } else { pal.accent });
        }
        let handle = Rect::new(track.x + track.w * vol - 4.0, vr.y + vr.h * 0.5 - 8.0, 8.0, 16.0);
        c.fill(handle, 2.0, pal.text);
        c.hit(vr, Act::Volume);
    }
}

fn tooltip(b: &mut B<'_>, l: &HudLayout, x: f32) {
    let v = b.v;
    let (ms, x) = if x.is_nan() {
        let ms = v.hud.scrub.map_or(0, |s| s.ms);
        (ms, l.track.x + l.track.w * (ms as f32 / v.duration_ms.max(1) as f32).min(1.0))
    } else {
        (l.ms_at(x, v.duration_ms), x.clamp(l.track.x, l.track.right()))
    };
    let text = fmt_time(ms, v.duration_ms >= 3_600_000);
    let tw = (v.measure)(&text, FontRole::Mono) + 20.0;
    let r = Rect::new((x - tw * 0.5).clamp(0.0, (v.size.0 - tw).max(0.0)), l.track.y - 44.0, tw, 30.0);
    b.region(Region::Tooltip, r, |b| {
        b.popover(r, 8.0);
        let pal = b.c.pal;
        b.c.text(r, text, FontRole::Mono, pal.text, Align::Center);
    });
}

fn toast(b: &mut B<'_>, text: &str) {
    let (w, _) = b.v.size;
    let tw = ((b.v.measure)(text, FontRole::Body) + 32.0).min(w - 32.0).max(0.0);
    let top = if b.v.fullscreen { 16.0 } else { CAPTION_H + 12.0 };
    let r = Rect::new((w - tw) * 0.5, top, tw, 36.0);
    b.region(Region::Toast, r, |b| {
        b.popover(r, 8.0);
        let pal = b.c.pal;
        b.c.text(r.inset(16.0, 0.0), text, FontRole::Body, pal.text, Align::Center);
    });
}

/// Order-sensitive signature of `cmds` (dirty tracking). `BitmapLive` hashes `slot` + `gen`, so a
/// new video frame dirties exactly the picture rect.
pub fn signature(cmds: &[Cmd]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let f = |h: &mut std::collections::hash_map::DefaultHasher, v: f32| v.to_bits().hash(h);
    let r = |h: &mut std::collections::hash_map::DefaultHasher, r: &Rect| {
        for v in [r.x, r.y, r.w, r.h] {
            f(h, v);
        }
    };
    for c in cmds {
        std::mem::discriminant(c).hash(&mut h);
        match c {
            Cmd::FillRect { rect, radius, color } | Cmd::FillRectLive { rect, radius, color } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                color.hash(&mut h);
            }
            Cmd::StrokeRect { rect, radius, color, width } | Cmd::StrokeRectLive { rect, radius, color, width } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                f(&mut h, *width);
                color.hash(&mut h);
            }
            Cmd::GradRect { rect, radius, c0, c1, vertical } | Cmd::GradRectLive { rect, radius, c0, c1, vertical } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                (c0, c1, vertical).hash(&mut h);
            }
            Cmd::GradStrokeRect { rect, radius, width, angle_deg, stops, live } => {
                r(&mut h, rect);
                for v in [*radius, *width, *angle_deg] {
                    f(&mut h, v);
                }
                for (p, col) in stops {
                    f(&mut h, *p);
                    col.hash(&mut h);
                }
                live.hash(&mut h);
            }
            Cmd::Line { a, b, color, width } => {
                for v in [a.0, a.1, b.0, b.1, *width] {
                    f(&mut h, v);
                }
                color.hash(&mut h);
            }
            Cmd::Text { rect, text, role, color, align } | Cmd::TextWrap { rect, text, role, color, align } => {
                r(&mut h, rect);
                text.hash(&mut h);
                (role, color, align).hash(&mut h);
            }
            Cmd::Spark { points, color, fill, base_y } => {
                for p in points {
                    f(&mut h, p.0);
                    f(&mut h, p.1);
                }
                f(&mut h, *base_y);
                (color, fill).hash(&mut h);
            }
            Cmd::Bitmap { rect, bitmap } => {
                r(&mut h, rect);
                bitmap.key.hash(&mut h);
            }
            Cmd::BitmapRounded { rect, radius, bitmap } | Cmd::BitmapCover { rect, radius, bitmap } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                bitmap.key.hash(&mut h);
            }
            Cmd::BitmapLive { rect, src, slot, gen, .. } => {
                r(&mut h, rect);
                if let Some(s) = src {
                    r(&mut h, s);
                }
                (slot, gen).hash(&mut h);
            }
            Cmd::PushClip(rc) => r(&mut h, rc),
            Cmd::PushTransform { cx, cy, scale, dx, dy } => {
                for v in [*cx, *cy, *scale, *dx, *dy] {
                    f(&mut h, v);
                }
            }
            Cmd::PopClip | Cmd::PopTransform => {}
        }
    }
    h.finish()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use aether_types::Config;

    use super::*;
    use crate::player::Player;
    use crate::playlist::PlaylistItem;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    struct Fixture {
        frame: StageFrame,
        hud: Hud,
        playlist: Playlist,
        chrome: ChromeState,
        cue: SrtCue,
        error: OpenError,
    }

    fn fixture() -> Fixture {
        let p = Player::test_pattern((640, 360));
        let frame = StageFrame::from_frame(&p.poll_frame().unwrap()).unwrap();
        let mut hud = Hud::new(Instant::now());
        hud.set_animate(false);
        let mut playlist = Playlist::default();
        let items = (0..30).map(|i| PlaylistItem { path: PathBuf::from(format!(r"C:\v\clip {i}.mp4")), name: format!("clip {i}.mp4") }).collect();
        playlist.set_items(PathBuf::from(r"C:\v"), items, std::path::Path::new(r"C:\v\clip 3.mp4"));
        Fixture {
            frame,
            hud,
            playlist,
            chrome: ChromeState::default(),
            cue: SrtCue { start_ms: 0, end_ms: 9_000, text: "First line of dialogue\n<second>".into() },
            error: OpenError::missing_codec("hvc1"),
        }
    }

    fn view<'a>(fx: &'a Fixture, size: (f32, f32), measure: &'a dyn Fn(&str, FontRole) -> f32) -> View<'a> {
        View {
            size,
            title: "clip 3.mp4",
            frame: Some(&fx.frame),
            video_size: (1280, 720),
            error: None,
            loading: false,
            state: PlayerState::Playing,
            position_ms: 12_345,
            duration_ms: 30_000,
            rate: 1.0,
            muted: false,
            has_audio: true,
            hud: &fx.hud,
            cue: Some(&fx.cue),
            has_subs: true,
            subs_on: true,
            playlist: &fx.playlist,
            fullscreen: false,
            chrome: &fx.chrome,
            active: true,
            mouse: Some((300.0, 300.0)),
            toast: None,
            measure,
        }
    }

    /// Zero circles: every rounded primitive keeps `radius <= 0.4 * min(w, h)`; nothing draws an
    /// ellipse (the `Cmd` enum has no such variant); regions stay in range.
    fn assert_invariants(out: &SceneOut, what: &str) {
        for c in &out.canvas.cmds {
            if let Some((r, radius)) = c.rounded_shape() {
                let cap = 0.4 * r.w.min(r.h).max(0.0);
                assert!(radius.is_finite() && radius >= 0.0, "{what}: bad radius {radius}");
                assert!(radius <= cap + 1e-3, "{what}: radius {radius} > 0.4 * min({}, {})", r.w, r.h);
            }
            if let Cmd::Text { text, .. } = c {
                assert!(!text.contains("0x8") && !text.contains("HRESULT"), "{what}: raw error code shown: {text}");
            }
        }
        for (k, range, _) in &out.regions {
            assert!(range.end <= out.canvas.cmds.len(), "{what}: region {k:?} out of range");
        }
    }

    fn has_hit(out: &SceneOut, a: Act) -> bool {
        out.canvas.hits.iter().any(|(_, x)| *x == a)
    }

    #[test]
    fn every_scene_state_keeps_the_radius_cap() {
        let measure = |t: &str, _: FontRole| t.chars().count() as f32 * 7.0;
        let mut fx = fixture();
        let sizes = [(1920.0, 1080.0), (1280.0, 720.0), (800.0, 600.0), (480.0, 360.0), (240.0, 160.0), (0.0, 0.0)];
        let now = Instant::now();
        for (si, size) in sizes.into_iter().enumerate() {
            for state in 0..12u8 {
                fx.hud = Hud::new(now);
                fx.hud.set_animate(false);
                if state & 1 != 0 {
                    fx.hud.update(now + Duration::from_secs(5), false);
                }
                if state & 2 != 0 {
                    fx.hud.set_drawer(true);
                    fx.hud.poke(now);
                }
                if state == 4 {
                    fx.hud.hover_track = Some(size.0 * 0.5);
                }
                if state == 6 {
                    let _ = fx.hud.begin_scrub(20_000, 30_000, now, true);
                }
                if state == 8 {
                    fx.hud.ab.press_a(5_000);
                    fx.hud.ab.press_b(9_000);
                }
                let mut v = view(&fx, size, &measure);
                v.fullscreen = state & 4 != 0;
                v.muted = state == 10;
                v.state = if state & 1 != 0 { PlayerState::Paused } else { PlayerState::Playing };
                v.toast = (state == 9).then_some("Saved to Screenshots");
                v.subs_on = state != 5;
                let what = format!("size {si} state {state}");
                let out = build(&v, &tokens());
                assert_invariants(&out, &what);
                // Loading, error with and without a Store action.
                v.frame = None;
                v.loading = true;
                assert_invariants(&build(&v, &tokens()), &format!("{what} loading"));
                v.loading = false;
                v.error = Some(&fx.error);
                let out = build(&v, &tokens());
                assert_invariants(&out, &format!("{what} error"));
                let unknown = OpenError::unsupported_format();
                v.error = Some(&unknown);
                assert_invariants(&build(&v, &tokens()), &format!("{what} error w/o store"));
            }
        }
    }

    #[test]
    fn stage_hud_subtitles_and_drawer_content() {
        let measure = |t: &str, _: FontRole| t.chars().count() as f32 * 7.0;
        let mut fx = fixture();
        let v = view(&fx, (1280.0, 720.0), &measure);
        let out = build(&v, &tokens());
        let live: Vec<_> = out.canvas.cmds.iter().filter_map(|c| if let Cmd::BitmapLive { rect, slot, gen, .. } = c { Some((*rect, *slot, *gen)) } else { None }).collect();
        assert_eq!(live.len(), 1, "one live video slot");
        let (r, slot, gen) = live[0];
        assert_eq!((slot, gen), (VIDEO_SLOT, fx.frame.gen));
        assert_eq!((r.x, r.y, r.w, r.h), (0.0, 0.0, 1280.0, 720.0), "16:9 fills a 16:9 client");
        assert_eq!(out.layout.video, Some(r));
        for a in [Act::PlayPause, Act::Back10, Act::Fwd10, Act::Prev, Act::Next, Act::Mute, Act::Volume, Act::Loop, Act::Captions, Act::Capture, Act::Playlist, Act::Fullscreen, Act::Scrub, Act::Speed(0), Act::Speed(4)] {
            assert!(has_hit(&out, a), "{a:?}");
        }
        let texts: Vec<&str> = out.canvas.cmds.iter().filter_map(|c| if let Cmd::Text { text, .. } = c { Some(&**text) } else { None }).collect();
        assert!(texts.contains(&"0:12") && texts.contains(&"-0:17"), "timecodes: {texts:?}");
        assert!(texts.contains(&"First line of dialogue") && texts.contains(&"<second>"), "subtitle lines");
        assert!(out.regions.iter().any(|(k, ..)| *k == Region::Subtitles));
        // Subtitles sit above the HUD panel.
        let sub = out.regions.iter().find(|(k, ..)| *k == Region::Subtitles).unwrap().2;
        assert!(sub.bottom() <= out.layout.hud.as_ref().unwrap().panel.y);

        // Hidden HUD: no transport hits, the stage still answers.
        fx.hud.update(Instant::now() + Duration::from_secs(5), false);
        let v = view(&fx, (1280.0, 720.0), &measure);
        let out = build(&v, &tokens());
        assert!(!has_hit(&out, Act::PlayPause) && has_hit(&out, Act::Stage));
        assert!(out.layout.hud.is_none());
        assert!(!out.regions.iter().any(|(k, ..)| *k == Region::Caption), "caption hides with the HUD");

        // Drawer: virtualised rows, current one marked.
        fx.hud.set_drawer(true);
        fx.hud.poke(Instant::now());
        let v = view(&fx, (1280.0, 720.0), &measure);
        let out = build(&v, &tokens());
        let rows = out.canvas.hits.iter().filter(|(_, a)| matches!(a, Act::Item(_))).count();
        assert!(rows > 3 && rows < 30, "only visible rows: {rows}");
        assert!(has_hit(&out, Act::Item(3)));
        assert!(out.layout.drawer.unwrap().bottom() <= out.layout.hud.as_ref().unwrap().panel.y);

        // Pillarbox: a 4:3 picture in a 16:9 client is centred.
        let mut v = view(&fx, (1280.0, 720.0), &measure);
        v.video_size = (640, 480);
        let r = build(&v, &tokens()).layout.video.unwrap();
        assert_eq!((r.x, r.y, r.w, r.h), (160.0, 0.0, 960.0, 720.0));
    }

    #[test]
    fn error_view_is_plain_and_offers_the_store_only_when_known() {
        let measure = |t: &str, _: FontRole| t.chars().count() as f32 * 7.0;
        let fx = fixture();
        let mut v = view(&fx, (1280.0, 720.0), &measure);
        v.frame = None;
        v.error = Some(&fx.error);
        let out = build(&v, &tokens());
        let texts: Vec<&str> = out.canvas.cmds.iter().filter_map(|c| if let Cmd::Text { text, .. } = c { Some(&**text) } else { None }).collect();
        assert!(texts.contains(&"Windows can\u{2019}t decode HEVC. Get HEVC Video Extensions.") || texts.contains(&fx.error.message.as_str()));
        assert!(has_hit(&out, Act::Store));
        assert!(!has_hit(&out, Act::PlayPause), "no transport over an error");
        let other = OpenError::not_found();
        v.error = Some(&other);
        let out = build(&v, &tokens());
        assert!(!has_hit(&out, Act::Store));
        assert!(out.canvas.cmds.iter().any(|c| matches!(c, Cmd::Text { text, .. } if **text == *other.message)));
    }

    #[test]
    fn new_frames_dirty_only_the_picture() {
        let measure = |t: &str, _: FontRole| t.chars().count() as f32 * 7.0;
        let fx = fixture();
        let v = view(&fx, (1280.0, 720.0), &measure);
        let a = build(&v, &tokens());
        let b = build(&v, &tokens());
        assert_eq!(signature(&a.canvas.cmds), signature(&b.canvas.cmds));
        let mut next = fx.frame.clone();
        next.gen += 1;
        let v2 = View { frame: Some(&next), ..view(&fx, (1280.0, 720.0), &measure) };
        let c = build(&v2, &tokens());
        let sig = |o: &SceneOut, k: Region| {
            let (_, range, _) = o.regions.iter().find(|(r, ..)| *r == k).unwrap();
            signature(&o.canvas.cmds[range.clone()])
        };
        assert_ne!(sig(&a, Region::Stage), sig(&c, Region::Stage));
        assert_eq!(sig(&a, Region::Hud), sig(&c, Region::Hud));
        assert_eq!(sig(&a, Region::Caption), sig(&c, Region::Caption));
    }

    #[test]
    fn stage_frame_repacks_padded_rows() {
        let f = FrameRef { gen: 7, width: 2, height: 2, stride: 12, pts_ms: 0, bgra: Arc::from(vec![1u8; 12 * 2]) };
        let s = StageFrame::from_frame(&f).unwrap();
        assert_eq!((s.gen, s.bitmap.width, s.bitmap.bgra.len()), (7, 2, 16));
        let bad = FrameRef { gen: 1, width: 4, height: 4, stride: 8, pts_ms: 0, bgra: Arc::from(vec![0u8; 8]) };
        assert!(StageFrame::from_frame(&bad).is_none());
        assert_eq!(fit_rect((0, 0), Rect::new(0.0, 0.0, 10.0, 10.0)), None);
    }
}
