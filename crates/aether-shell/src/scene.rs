//! Display list shared by the bar, hub and launcher. Pure data: no Win32 or D2D types,
//! so every layout can be unit-tested without a window.

use std::sync::Arc;

use aether_types::{ThemeName, ThemePalette};

/// Rectangle in device-independent pixels.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
    pub fn contains(&self, p: (f32, f32)) -> bool {
        p.0 >= self.x && p.0 < self.right() && p.1 >= self.y && p.1 < self.bottom()
    }
    /// Overlap of both rectangles, `None` when empty.
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let (x, y) = (self.x.max(o.x), self.y.max(o.y));
        let (w, h) = (self.right().min(o.right()) - x, self.bottom().min(o.bottom()) - y);
        (w > 0.0 && h > 0.0).then_some(Rect { x, y, w, h })
    }
    pub fn inset(&self, dx: f32, dy: f32) -> Self {
        Self::new(self.x + dx, self.y + dy, (self.w - 2.0 * dx).max(0.0), (self.h - 2.0 * dy).max(0.0))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Font {
    Tiny,
    Small,
    Ui,
    UiBold,
    Title,
    Input,
    Mono,
    MonoBig,
    MonoHuge,
    /// Segoe icon glyphs, see [`icon`].
    Icon,
}

/// Code points shared by Segoe Fluent Icons and Segoe MDL2 Assets.
pub mod icon {
    pub const SPEAKER: &str = "\u{E767}";
    pub const MUTED: &str = "\u{E74F}";
    #[allow(dead_code)]
    pub const MIC: &str = "\u{E720}";
    #[allow(dead_code)]
    pub const CLOSE: &str = "\u{E711}";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// Meter gradient stops: flat green, amber, red (Carbon Slate).
pub const VU_STOPS: [u32; 3] = [0x4ADE80FF, 0xFBBF24FF, 0xF87171FF];

/// Drawing command. Colors are `0xRRGGBBAA`.
#[derive(Debug, Clone, PartialEq)]
pub enum Cmd {
    Fill { rect: Rect, radius: f32, color: u32 },
    Stroke { rect: Rect, radius: f32, color: u32, width: f32 },
    Text { rect: Rect, text: Arc<str>, font: Font, color: u32, align: Align },
    Line { a: (f32, f32), b: (f32, f32), color: u32, width: f32 },
    /// Polyline with a gradient fill fading out towards `base_y`.
    Spark { points: Vec<(f32, f32)>, color: u32, fill: u32, base_y: f32 },
    /// Horizontal peak meter, `level` in `0..=1`.
    VuMeter { rect: Rect, level: f32, radius: f32 },
    /// Thumbnail of the screenshot with this path.
    Bitmap { rect: Rect, path: String },
    /// Thumbnail clipped into a continuous G2 squircle without `PushLayer`.
    BitmapRounded { rect: Rect, radius: f32, path: String },
    /// Premultiplied BGRA pixels (`px` square) stretched over `rect` with rounded corners.
    Image { rect: Rect, radius: f32, key: u64, px: u32, bgra: Arc<[u8]> },
    /// Wallpaper glass (see [`aether_ui::frost`]).
    Frost { rect: Rect, radius: f32, fallback: u32 },
    PushClip(Rect),
    PopClip,
    /// Scale about `(cx, cy)`, then translate by `(dx, dy)`, until the matching `PopTransform`
    /// (mirrors [`aether_ui::scene::Cmd::PushTransform`]). Hit regions stay at rest geometry.
    PushTransform { cx: f32, cy: f32, scale: f32, dx: f32, dy: f32 },
    PopTransform,
}

impl Cmd {
    /// Painted area, for culling; `None` is never culled.
    fn bounds(&self) -> Option<Rect> {
        match self {
            Cmd::Fill { rect, .. }
            | Cmd::Stroke { rect, .. }
            | Cmd::Text { rect, .. }
            | Cmd::VuMeter { rect, .. }
            | Cmd::Bitmap { rect, .. }
            | Cmd::BitmapRounded { rect, .. }
            | Cmd::Image { rect, .. }
            | Cmd::Frost { rect, .. } => Some(*rect),
            Cmd::Line { a, b, width, .. } => {
                let (x, y) = (a.0.min(b.0) - width, a.1.min(b.1) - width);
                Some(Rect::new(x, y, (a.0 - b.0).abs() + 2.0 * width, (a.1 - b.1).abs() + 2.0 * width))
            }
            Cmd::Spark { .. }
            | Cmd::PushClip(_)
            | Cmd::PopClip
            | Cmd::PushTransform { .. }
            | Cmd::PopTransform => None,
        }
    }
}

/// Immediate-mode builder collecting draw commands and hit regions carrying action `A`.
pub struct Canvas<A> {
    pub pal: ThemePalette,
    /// Elevated glass surface.
    pub hi: u32,
    /// Emphasis ink; v5 maps it to the palette accent (no decorative second accent).
    pub lux: u32,
    pub mouse: Option<(f32, f32)>,
    pub cmds: Vec<Cmd>,
    pub hits: Vec<(Rect, A)>,
    clip: Option<Rect>,
    /// Open transforms; rest-geometry culling is skipped inside them.
    xf_depth: u32,
}

impl<A> Canvas<A> {
    pub fn new(theme: ThemeName, mouse: Option<(f32, f32)>) -> Self {
        Self {
            pal: theme.palette(),
            hi: theme.surface_hi(),
            lux: theme.palette().accent,
            mouse,
            cmds: Vec::new(),
            hits: Vec::new(),
            clip: None,
            xf_depth: 0,
        }
    }

    /// Draws `f` scaled by `scale` about the centre of `rect` and moved by `(dx, dy)`; identity
    /// transforms emit nothing.
    pub fn with_transform<R>(&mut self, rect: Rect, scale: f32, (dx, dy): (f32, f32), f: impl FnOnce(&mut Self) -> R) -> R {
        if aether_ui::scene::is_identity(scale, dx, dy) {
            return f(self);
        }
        let (lo, hi) = aether_ui::scene::SCALE_RANGE;
        self.cmds.push(Cmd::PushTransform {
            cx: rect.x + rect.w * 0.5,
            cy: rect.y + rect.h * 0.5,
            scale: scale.clamp(lo, hi),
            dx,
            dy,
        });
        self.xf_depth += 1;
        let out = f(self);
        self.xf_depth -= 1;
        self.cmds.push(Cmd::PopTransform);
        out
    }

    /// Restricts drawing, hovering and hit regions to `r` until [`end_clip`](Self::end_clip).
    pub fn begin_clip(&mut self, r: Rect) {
        self.cmds.push(Cmd::PushClip(r));
        self.clip = Some(r);
    }

    pub fn end_clip(&mut self) {
        if self.clip.take().is_some() {
            self.cmds.push(Cmd::PopClip);
        }
    }

    pub fn push(&mut self, cmd: Cmd) {
        if let (Some(clip), Some(b), 0) = (self.clip, cmd.bounds(), self.xf_depth) {
            if clip.intersect(&b).is_none() {
                return;
            }
        }
        self.cmds.push(cmd);
    }

    pub fn hit(&mut self, rect: Rect, action: A) {
        let visible = match self.clip {
            Some(c) => c.intersect(&rect),
            None => Some(rect),
        };
        if let Some(r) = visible {
            self.hits.push((r, action));
        }
    }

    pub fn hovered(&self, r: &Rect) -> bool {
        self.mouse.is_some_and(|p| r.contains(p) && self.clip.is_none_or(|c| c.contains(p)))
    }

    pub fn fill(&mut self, rect: Rect, radius: f32, color: u32) {
        self.push(Cmd::Fill { rect, radius, color });
    }

    pub fn stroke(&mut self, rect: Rect, radius: f32, color: u32) {
        self.push(Cmd::Stroke { rect, radius, color, width: 1.0 });
    }

    pub fn text(&mut self, rect: Rect, text: impl Into<Arc<str>>, font: Font, color: u32, align: Align) {
        self.push(Cmd::Text { rect, text: text.into(), font, color, align });
    }

    /// Borderless level-1 group surface: `pill_bg` squircle, r12 (clamped), no stroke.
    pub fn card(&mut self, rect: Rect) {
        self.fill(rect, CARD_R.min(0.4 * rect.w.min(rect.h)), self.pal.pill_bg);
    }

    pub fn progress(&mut self, rect: Rect, pct: f32, color: u32) {
        let pct = if pct.is_finite() { pct.clamp(0.0, 100.0) } else { 0.0 };
        self.fill(rect, 2.0, self.pal.pill_hover);
        let w = rect.w * pct / 100.0;
        if w > 0.5 {
            self.fill(Rect::new(rect.x, rect.y, w, rect.h), 2.0, color);
        }
    }

    /// Flat rectangular surface whose hover/active highlight has intensity `glow` in `0..=1`.
    pub fn pill(&mut self, rect: Rect, glow: f32, tint: u32) {
        let _ = tint;
        let radius = 8.0_f32.min(0.4 * rect.w.min(rect.h));
        self.fill(rect, radius, mix(self.pal.pill_bg, self.pal.pill_hover, glow));
    }

    /// Clean flat clickable control; `tint` colors the label.
    pub fn button(&mut self, rect: Rect, label: &str, font: Font, tint: u32, on: bool, action: A) {
        let glow = if self.hovered(&rect) || on { 1.0 } else { 0.0 };
        self.pill(rect, glow, if on { self.pal.accent } else { tint });
        self.text(rect, label, font, tint, Align::Center);
        self.hit(rect, action);
    }

    /// Borderless icon button with subtle squircle hover/active halo.
    pub fn icon_button(&mut self, rect: Rect, glyph: &str, tint: u32, on: bool, action: A) {
        let hov = self.hovered(&rect);
        if on {
            self.fill(rect, 8.0, ThemePalette::with_alpha(self.pal.accent, 0x26));
        } else if hov {
            self.fill(rect, 8.0, self.pal.pill_hover);
        }
        let ink = if on {
            self.pal.accent
        } else if hov {
            self.pal.text
        } else {
            tint
        };
        self.text(rect, glyph, Font::Icon, ink, Align::Center);
        self.hit(rect, action);
    }

    /// Apple-style segmented control: single track with an inset active thumb.
    pub fn segmented(&mut self, rect: Rect, items: &[(&str, bool, A)])
    where
        A: Clone,
    {
        if items.is_empty() {
            return;
        }
        self.fill(rect, 8.0, self.pal.pill_bg);
        let inset = 2.0;
        let inner = rect.inset(inset, inset);
        let seg_w = inner.w / items.len() as f32;
        let thumb_r = aether_ui::scene::inner_radius(8.0, inset);
        for (i, (label, on, action)) in items.iter().enumerate() {
            let r = Rect::new(inner.x + i as f32 * seg_w, inner.y, seg_w, inner.h);
            let hov = self.hovered(&r);
            if *on {
                self.fill(r, thumb_r, self.hi);
            } else if hov {
                self.fill(r, thumb_r, ThemePalette::with_alpha(self.pal.pill_hover, 0x80));
            }
            // Selection is the thumb alone: no weight shift.
            let ink = if *on || hov { self.pal.text } else { self.pal.muted };
            self.text(r, *label, Font::Small, ink, Align::Center);
            self.hit(r, action.clone());
        }
    }

    pub fn badge(&mut self, rect: Rect, label: &str, color: u32) {
        self.fill(rect, 4.0_f32.min(0.4 * rect.w.min(rect.h)), ThemePalette::with_alpha(color, 0x26));
        self.text(rect, label, Font::Small, color, Align::Center);
    }

    /// Vector Aether mark (nested squircles) mapped from [`aether_ui::draw_aether_mark`].
    pub fn aether_mark(&mut self, rect: Rect, color: u32) {
        let mut ui: aether_ui::scene::Canvas<()> = aether_ui::scene::Canvas::new(mark_tokens(), None);
        aether_ui::draw_aether_mark(&mut ui, aether_ui::scene::Rect::new(rect.x, rect.y, rect.w, rect.h), color);
        for cmd in ui.cmds {
            match cmd {
                aether_ui::scene::Cmd::FillRect { rect: r, radius, color } => {
                    self.fill(Rect::new(r.x, r.y, r.w, r.h), radius, color)
                }
                aether_ui::scene::Cmd::StrokeRect { rect: r, radius, color, width } => {
                    self.push(Cmd::Stroke { rect: Rect::new(r.x, r.y, r.w, r.h), radius, color, width })
                }
                _ => {}
            }
        }
    }

    pub fn dot(&mut self, cx: f32, cy: f32, r: f32, color: u32) {
        let s = (r * 1.8).max(4.0);
        self.fill(Rect::new(cx - s * 0.5, cy - s * 0.5, s, s), 2.0, color);
    }
}

/// Corner radius of a level-1 group (`aether_ui::widgets::CARD_RADIUS_DIP`).
pub const CARD_R: f32 = 12.0;

/// Tokens for drawing pure geometry (the mark ignores typography).
fn mark_tokens() -> aether_types::DesignTokens {
    aether_types::DesignTokens::from_config(&aether_types::Config::default())
}

/// Blends two `0xRRGGBBAA` colors.
pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    (0..4).fold(0, |out, i| {
        let (x, y) = (((a >> (8 * i)) & 0xFF) as f32, ((b >> (8 * i)) & 0xFF) as f32);
        out | (((x + (y - x) * t).round() as u32) << (8 * i))
    })
}

/// Topmost action under `p`.
pub fn hit_test<A: Clone>(hits: &[(Rect, A)], p: (f32, f32)) -> Option<A> {
    hit_region(hits, p).map(|(_, a)| a.clone())
}

/// Topmost hit region under `p`.
pub fn hit_region<A>(hits: &[(Rect, A)], p: (f32, f32)) -> Option<&(Rect, A)> {
    hits.iter().rev().find(|(r, _)| r.contains(p))
}

/// Elements of a frame for assistive tools (see [`aether_ui::uia::tree`]).
pub fn uia_tree<A: std::fmt::Debug>(
    name: &str,
    cmds: &[Cmd],
    hits: &[(Rect, A)],
    place: ((i32, i32), f32),
    describe: impl Fn(&A) -> Option<aether_ui::uia::Info>,
) -> aether_ui::uia::Tree {
    let ui = |r: &Rect| aether_ui::scene::Rect::new(r.x, r.y, r.w, r.h);
    let texts = cmds.iter().filter_map(|c| match c {
        Cmd::Text { rect, text, .. } => Some((ui(rect), &**text)),
        _ => None,
    });
    let hits: Vec<_> = hits.iter().map(|(r, a)| (ui(r), a)).collect();
    aether_ui::uia::tree(name, texts, &hits, place, |a| describe(a))
}

/// Slider position of `x` inside `r` as `0..=100`.
#[cfg(test)]
pub fn slider_pct(r: Rect, x: f32) -> u8 {
    if r.w <= 0.0 {
        return 0;
    }
    ((x - r.x) / r.w * 100.0).round().clamp(0.0, 100.0) as u8
}

/// Maps 0..=100 samples to points across `r`; newest sample sits on the right edge.
#[cfg(test)]
pub fn spark_points(samples: &[f32], capacity: usize, r: Rect) -> Vec<(f32, f32)> {
    if samples.len() < 2 || capacity < 2 {
        return Vec::new();
    }
    let samples = &samples[samples.len().saturating_sub(capacity)..];
    let step = r.w / (capacity - 1) as f32;
    let start = r.right() - step * (samples.len() - 1) as f32;
    samples
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let v = if v.is_finite() { v.clamp(0.0, 100.0) } else { 0.0 };
            (start + step * i as f32, r.bottom() - r.h * v / 100.0)
        })
        .collect()
}

/// Tint for a remaining-capacity percentage: `< 10` crit, `< 25` warn, else ok.
pub fn left_color(pal: &ThemePalette, left: f32) -> u32 {
    if left < 10.0 {
        pal.crit
    } else if left < 25.0 {
        pal.warn
    } else {
        pal.ok
    }
}

pub fn load_color(pal: &ThemePalette, pct: f32) -> u32 {
    if pct >= 90.0 {
        pal.crit
    } else if pct >= 70.0 {
        pal.warn
    } else {
        pal.ok
    }
}

pub fn fmt_bytes(b: u64) -> String {
    const K: f64 = 1024.0;
    let f = b as f64;
    if f >= K * K * K * K {
        format!("{:.1}T", f / (K * K * K * K))
    } else if f >= K * K * K {
        format!("{:.1}G", f / (K * K * K))
    } else if f >= K * K {
        format!("{:.0}M", f / (K * K))
    } else {
        format!("{:.0}K", f / K)
    }
}

#[cfg(test)]
pub fn fmt_rate(b: u64) -> String {
    let f = b as f64;
    if f >= 1024.0 * 1024.0 {
        format!("{:.1}M", f / (1024.0 * 1024.0))
    } else {
        format!("{:.0}K", f / 1024.0)
    }
}

/// Countdown with seconds below one day: `3d 4h 00m`, `2:14:05`, `04:09`.
#[cfg(test)]
pub fn fmt_countdown(secs: i64) -> String {
    let s = secs.max(0);
    let (d, h, m, s) = (s / 86_400, s / 3600 % 24, s / 60 % 60, s % 60);
    match (d, h) {
        (0, 0) => format!("{m:02}:{s:02}"),
        (0, h) => format!("{h}:{m:02}:{s:02}"),
        (d, h) => format!("{d}d {h}h {m:02}m"),
    }
}

pub fn fmt_mmss(secs: u32) -> String {
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

#[cfg(test)]
pub fn fmt_uptime(secs: u64) -> String {
    let (d, h, m) = (secs / 86_400, secs / 3600 % 24, secs / 60 % 60);
    if d > 0 {
        format!("{d}d {h}h {m}m")
    } else {
        format!("{h}h {m}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transforms_are_balanced_and_skip_identity() {
        let mut c: Canvas<u8> = Canvas::new(ThemeName::default(), None);
        let r = Rect::new(0.0, 0.0, 40.0, 20.0);
        c.with_transform(r, 1.0, (0.0, 0.0), |c| c.fill(r, 4.0, 0xFFFF_FFFF));
        assert_eq!(c.cmds.len(), 1, "identity emits no transform");
        c.begin_clip(Rect::new(0.0, 0.0, 10.0, 10.0));
        c.with_transform(r, 0.96, (0.0, -1.0), |c| c.fill(Rect::new(30.0, 0.0, 5.0, 5.0), 2.0, 0xFFFF_FFFF));
        c.end_clip();
        assert!(matches!(c.cmds[2], Cmd::PushTransform { cx: 20.0, cy: 10.0, scale: 0.96, dx: 0.0, dy: -1.0 }));
        assert!(matches!(c.cmds[3], Cmd::Fill { .. }), "no rest-geometry culling inside transforms");
        assert!(matches!(c.cmds[4], Cmd::PopTransform));
    }

    #[test]
    fn rect_is_half_open() {
        let r = Rect::new(10.0, 10.0, 5.0, 5.0);
        assert!(r.contains((10.0, 10.0)));
        assert!(!r.contains((15.0, 12.0)));
        assert!(!r.contains((12.0, 15.0)));
    }

    #[test]
    fn hit_test_prefers_topmost() {
        let hits = vec![(Rect::new(0.0, 0.0, 10.0, 10.0), 1), (Rect::new(5.0, 5.0, 5.0, 5.0), 2)];
        assert_eq!(hit_test(&hits, (6.0, 6.0)), Some(2));
        assert_eq!(hit_test(&hits, (1.0, 1.0)), Some(1));
        assert_eq!(hit_test(&hits, (50.0, 1.0)), None);
    }

    #[test]
    fn sparkline_is_right_aligned_clamped_and_finite() {
        let r = Rect::new(0.0, 0.0, 59.0, 100.0);
        let p = spark_points(&[0.0, 50.0, 500.0, f32::NAN], 60, r);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0], (56.0, 100.0));
        assert_eq!(p[2].1, 0.0);
        assert_eq!(p[3], (59.0, 100.0));
        assert!(spark_points(&[1.0], 60, r).is_empty());
        assert_eq!(spark_points(&[1.0; 100], 60, r).len(), 60);
    }

    #[test]
    fn clip_culls_commands_hits_and_hover() {
        let mut c: Canvas<u8> = Canvas::new(ThemeName::Tourbillon, Some((5.0, 5.0)));
        c.begin_clip(Rect::new(0.0, 10.0, 100.0, 50.0));
        c.fill(Rect::new(0.0, 0.0, 10.0, 10.0), 0.0, 0);
        assert!(!c.hovered(&Rect::new(0.0, 0.0, 100.0, 100.0)));
        c.hit(Rect::new(0.0, 0.0, 10.0, 10.0), 1);
        c.hit(Rect::new(0.0, 0.0, 10.0, 30.0), 2);
        c.fill(Rect::new(0.0, 20.0, 10.0, 10.0), 0.0, 0);
        c.end_clip();
        c.end_clip();
        assert_eq!(c.hits, vec![(Rect::new(0.0, 10.0, 10.0, 20.0), 2)]);
        assert_eq!(c.cmds.len(), 3);
        assert!(matches!(c.cmds.last(), Some(Cmd::PopClip)));
    }

    #[test]
    fn color_mix_and_sliders() {
        assert_eq!(mix(0x00000000, 0xFFFFFFFF, 0.0), 0);
        assert_eq!(mix(0x00000000, 0xFFFFFFFF, 1.0), 0xFFFF_FFFF);
        assert_eq!(mix(0x10203040, 0x30405060, 0.5), 0x20304050);
        let r = Rect::new(10.0, 0.0, 200.0, 10.0);
        assert_eq!((slider_pct(r, 0.0), slider_pct(r, 110.0), slider_pct(r, 999.0)), (0, 50, 100));
        assert_eq!(slider_pct(Rect::default(), 5.0), 0);
    }

    #[test]
    fn cards_are_borderless_level_one_groups() {
        let mut c: Canvas<()> = Canvas::new(ThemeName::Slate, None);
        c.card(Rect::new(0.0, 0.0, 100.0, 40.0));
        c.pill(Rect::new(0.0, 50.0, 60.0, 24.0), 1.0, c.pal.accent);
        c.segmented(Rect::new(0.0, 80.0, 120.0, 28.0), &[("One", true, ()), ("Two", false, ())]);
        c.badge(Rect::new(0.0, 120.0, 40.0, 16.0), "Default", c.pal.accent);
        let pal = c.pal;
        assert!(matches!(c.cmds[0], Cmd::Fill { radius, color, .. } if (radius - CARD_R).abs() < 0.01 && color == pal.pill_bg));
        assert!(!c.cmds.iter().any(|c| matches!(c, Cmd::Stroke { .. })), "zero strokes at rest");
        assert!(!c.cmds.iter().any(|c| matches!(c, Cmd::Text { font: Font::UiBold | Font::Tiny, .. })), "no bold selection, no tiny badges");
        assert_eq!(c.lux, pal.accent, "no decorative second accent");
    }

    #[test]
    fn aether_mark_maps_to_rounded_rects_only() {
        let mut c: Canvas<()> = Canvas::new(ThemeName::Slate, None);
        let r = Rect::new(4.0, 4.0, 16.0, 16.0);
        c.aether_mark(r, c.pal.accent);
        assert!(c.cmds.len() >= 3);
        for cmd in &c.cmds {
            match cmd {
                Cmd::Fill { rect, radius, .. } | Cmd::Stroke { rect, radius, .. } => {
                    assert!(*radius <= 0.4 * rect.w.min(rect.h) + 0.001, "{cmd:?}");
                    assert!(rect.x >= r.x - 0.01 && rect.right() <= r.right() + 0.01);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn formatting() {
        assert_eq!(fmt_countdown(249), "04:09");
        assert_eq!(fmt_countdown(8045), "2:14:05");
        assert_eq!(fmt_countdown(3 * 86_400 + 4 * 3600), "3d 4h 00m");
        assert_eq!(fmt_countdown(-5), "00:00");
        assert_eq!(fmt_bytes(3 * 1024 * 1024 * 1024 / 2), "1.5G");
        assert_eq!(fmt_bytes(5 * 1024 * 1024), "5M");
        assert_eq!(fmt_rate(2048), "2K");
        assert_eq!(fmt_rate(3 * 1024 * 1024), "3.0M");
        assert_eq!(fmt_mmss(1500), "25:00");
        assert_eq!(fmt_uptime(90_061), "1d 1h 1m");
        assert_eq!(fmt_uptime(3_660), "1h 1m");
    }
}
