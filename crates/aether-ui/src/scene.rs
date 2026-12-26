//! Circle-free retained scene graph with hit regions and token-aware primitives.

use std::sync::Arc;

use aether_types::{DesignTokens, ThemePalette};

/// Largest corner radius of any surface, in DIPs.
pub const MAX_RADIUS: f32 = 22.0;

/// Radius of a shape nested `inset` DIPs inside one with radius `outer`; square corners stay square.
pub fn inner_radius(outer: f32, inset: f32) -> f32 {
    if outer > 0.0 {
        (outer - inset).max(2.0)
    } else {
        0.0
    }
}

/// Logical pixel rectangle in DIPs.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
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

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn inset(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            w: (self.w - 2.0 * dx).max(0.0),
            h: (self.h - 2.0 * dy).max(0.0),
        }
    }

    pub fn contains(self, (px, py): (f32, f32)) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    pub fn intersect(self, other: &Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        (x1 > x0 && y1 > y0).then(|| Self::new(x0, y0, x1 - x0, y1 - y0))
    }

    /// Structurally prevents circular pills/shapes by capping radius to `0.4 * min(w, h)`.
    pub fn clamped_radius(self, r: f32) -> f32 {
        if !r.is_finite() || r <= 0.0 {
            return 0.0;
        }
        let max_r = self.w.min(self.h).max(0.0) * 0.4;
        r.min(max_r).min(MAX_RADIUS)
    }
}

/// Horizontal text alignment inside a rect.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// Logical font semantic role resolved from [`DesignTokens`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FontRole {
    Title,
    #[default]
    Body,
    BodyBold,
    Small,
    Tiny,
    Bar,
    Input,
    Mono,
    MonoBig,
    Icon,
}

/// Shared bitmap payload backed by reference-counted premultiplied BGRA pixels.
#[derive(Debug, Clone)]
pub struct BitmapData {
    pub key: u64,
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<[u8]>,
}

/// A corner of a rect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomRight,
    BottomLeft,
}

impl Corner {
    /// Unit steps from the middle of the rect out through this corner.
    pub fn out(self) -> (f32, f32) {
        match self {
            Self::TopLeft => (-1.0, -1.0),
            Self::TopRight => (1.0, -1.0),
            Self::BottomRight => (1.0, 1.0),
            Self::BottomLeft => (-1.0, 1.0),
        }
    }
}

/// Draw command emitted into a [`Canvas`] scene. Circles/arcs are intentionally excluded.
#[derive(Debug, Clone)]
pub enum Cmd {
    FillRect {
        rect: Rect,
        radius: f32,
        color: u32,
    },
    StrokeRect {
        rect: Rect,
        radius: f32,
        color: u32,
        width: f32,
    },
    GradRect {
        rect: Rect,
        radius: f32,
        c0: u32,
        c1: u32,
        vertical: bool,
    },
    /// A [`Cmd::FillRect`] whose size is animating. Drawn as a plain rounded rectangle with the
    /// clamped radius, so no squircle path is built (or evicts the cache) on every frame; emit the
    /// regular variant once the size settles to get the exact G2 squircle back.
    FillRectLive {
        rect: Rect,
        radius: f32,
        color: u32,
    },
    /// Size-animating [`Cmd::StrokeRect`] (see [`Cmd::FillRectLive`]).
    StrokeRectLive {
        rect: Rect,
        radius: f32,
        color: u32,
        width: f32,
    },
    /// Size-animating [`Cmd::GradRect`] (see [`Cmd::FillRectLive`]).
    GradRectLive {
        rect: Rect,
        radius: f32,
        c0: u32,
        c1: u32,
        vertical: bool,
    },
    /// v6.0: 4-stop rotated linear-gradient rounded-rect / squircle perimeter stroke (used by the
    /// Apple-Intelligence / Circle-to-Search luminous aura with zero circles and zero allocations).
    GradStrokeRect {
        rect: Rect,
        radius: f32,
        width: f32,
        angle_deg: f32,
        stops: [(f32, u32); 4],
        live: bool,
    },
    Line {
        a: (f32, f32),
        b: (f32, f32),
        color: u32,
        width: f32,
    },
    Text {
        rect: Rect,
        text: Arc<str>,
        role: FontRole,
        color: u32,
        align: Align,
    },
    /// Multi-line wrapped text (top-aligned, clipped to `rect`, with word wrapping).
    TextWrap {
        rect: Rect,
        text: Arc<str>,
        role: FontRole,
        color: u32,
        align: Align,
    },
    Spark {
        points: Vec<(f32, f32)>,
        color: u32,
        fill: u32,
        base_y: f32,
    },
    Bitmap {
        rect: Rect,
        bitmap: BitmapData,
    },
    /// Bitmap stretched over `rect` and cut to its rounded outline, without a layer.
    BitmapRounded {
        rect: Rect,
        radius: f32,
        bitmap: BitmapData,
    },
    /// Bitmap aspect-preserved center-cropped ("cover") into `rect` and cut to its rounded outline.
    BitmapCover {
        rect: Rect,
        radius: f32,
        bitmap: BitmapData,
    },
    /// v6.0: a persistent per-`slot` bitmap (video frames, editor previews) re-uploaded only when
    /// `gen` changes; `src` draws a sub-rectangle in bitmap pixels (zoom and pan).
    BitmapLive {
        rect: Rect,
        src: Option<Rect>,
        slot: u64,
        gen: u64,
        bitmap: Arc<BitmapData>,
    },
    /// Wallpaper glass (see [`crate::frost`]): the blurred wallpaper behind this spot of the screen.
    /// [`crate::frost::resolve`] fills in `pane`; until then, and without a wallpaper, the shape is
    /// a plain `fallback` fill. With `fillet` the shape is not a rounded rect but the inside curve
    /// between two edges that meet in that corner of `rect`. `live` marks a size-animating shape
    /// (see [`Cmd::FillRectLive`]).
    Frost {
        rect: Rect,
        radius: f32,
        fallback: u32,
        fillet: Option<Corner>,
        live: bool,
        pane: Option<crate::frost::Pane>,
    },
    PushClip(Rect),
    PopClip,
    /// Scale about `(cx, cy)`, then translate by `(dx, dy)`, composed onto the active transform
    /// until the matching [`Cmd::PopTransform`]. Hit regions are unaffected (rest geometry).
    PushTransform {
        cx: f32,
        cy: f32,
        scale: f32,
        dx: f32,
        dy: f32,
    },
    PopTransform,
}

/// Largest press/pop scale change a transform may apply.
pub const SCALE_RANGE: (f32, f32) = (0.5, 2.0);

/// Whether a transform would leave every pixel where it is.
pub fn is_identity(scale: f32, dx: f32, dy: f32) -> bool {
    !(scale.is_finite() && dx.is_finite() && dy.is_finite())
        || ((scale - 1.0).abs() < 1e-4 && dx.abs() < 1e-3 && dy.abs() < 1e-3)
}

/// Maps a local point through a [`Cmd::PushTransform`].
pub fn transform_point((x, y): (f32, f32), (cx, cy, scale, dx, dy): (f32, f32, f32, f32, f32)) -> (f32, f32) {
    (cx + (x - cx) * scale + dx, cy + (y - cy) * scale + dy)
}

/// Multiplies the alpha of every color in `cmds` by `t` (whole-group fades without layers).
/// Bitmaps have no opacity and are dropped below half opacity.
pub fn fade(cmds: &mut Vec<Cmd>, t: f32) {
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    if t >= 1.0 {
        return;
    }
    let a = |c: &mut u32| {
        let alpha = ((*c & 0xFF) as f32 * t).round() as u32;
        *c = (*c & 0xFFFF_FF00) | alpha.min(0xFF);
    };
    cmds.retain(|c| {
        t >= 0.5
            || !matches!(
                c,
                Cmd::Bitmap { .. } | Cmd::BitmapRounded { .. } | Cmd::BitmapCover { .. } | Cmd::BitmapLive { .. }
            )
    });
    for c in cmds.iter_mut() {
        match c {
            Cmd::FillRect { color, .. }
            | Cmd::StrokeRect { color, .. }
            | Cmd::FillRectLive { color, .. }
            | Cmd::StrokeRectLive { color, .. }
            | Cmd::Line { color, .. }
            | Cmd::Text { color, .. }
            | Cmd::TextWrap { color, .. } => a(color),
            Cmd::GradRect { c0, c1, .. } | Cmd::GradRectLive { c0, c1, .. } => {
                a(c0);
                a(c1);
            }
            Cmd::GradStrokeRect { stops, .. } => {
                for (_, col) in stops.iter_mut() {
                    a(col);
                }
            }
            Cmd::Spark { color, fill, .. } => {
                a(color);
                a(fill);
            }
            _ => {}
        }
    }
}

impl Cmd {
    /// `(rect, radius)` of every rounded primitive (the shapes the zero-circles cap applies to).
    pub fn rounded_shape(&self) -> Option<(Rect, f32)> {
        match self {
            Cmd::FillRect { rect, radius, .. }
            | Cmd::StrokeRect { rect, radius, .. }
            | Cmd::GradRect { rect, radius, .. }
            | Cmd::FillRectLive { rect, radius, .. }
            | Cmd::StrokeRectLive { rect, radius, .. }
            | Cmd::GradRectLive { rect, radius, .. }
            | Cmd::GradStrokeRect { rect, radius, .. }
            | Cmd::BitmapRounded { rect, radius, .. }
            | Cmd::BitmapCover { rect, radius, .. }
            | Cmd::Frost { rect, radius, .. } => Some((*rect, *radius)),
            _ => None,
        }
    }

    pub fn bounds(&self) -> Option<Rect> {
        match self {
            Cmd::FillRect { rect, .. }
            | Cmd::StrokeRect { rect, .. }
            | Cmd::GradRect { rect, .. }
            | Cmd::FillRectLive { rect, .. }
            | Cmd::StrokeRectLive { rect, .. }
            | Cmd::GradRectLive { rect, .. }
            | Cmd::GradStrokeRect { rect, .. }
            | Cmd::Text { rect, .. }
            | Cmd::TextWrap { rect, .. }
            | Cmd::Bitmap { rect, .. }
            | Cmd::BitmapRounded { rect, .. }
            | Cmd::BitmapCover { rect, .. }
            | Cmd::BitmapLive { rect, .. }
            | Cmd::Frost { rect, .. } => Some(*rect),
            Cmd::Line { a, b, width, .. } => {
                let x = a.0.min(b.0) - width;
                let y = a.1.min(b.1) - width;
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

/// Immediate-mode builder collecting clipped draw commands and hit targets `A`.
pub struct Canvas<A> {
    pub tokens: DesignTokens,
    pub pal: ThemePalette,
    pub mouse: Option<(f32, f32)>,
    pub cmds: Vec<Cmd>,
    pub hits: Vec<(Rect, A)>,
    clip: Option<Rect>,
    /// Open [`Canvas::with_transform`] scopes; culling is skipped inside them.
    xf_depth: u32,
}

impl<A> Canvas<A> {
    pub fn new(tokens: DesignTokens, mouse: Option<(f32, f32)>) -> Self {
        let pal = tokens.palette;
        Self {
            tokens,
            pal,
            mouse,
            cmds: Vec::new(),
            hits: Vec::new(),
            clip: None,
            xf_depth: 0,
        }
    }

    /// Draws `f` scaled by `scale` about the centre of `rect` and moved by `(dx, dy)`. Identity
    /// transforms emit nothing; hit regions registered inside stay at rest geometry.
    pub fn with_transform<R>(
        &mut self,
        rect: Rect,
        scale: f32,
        (dx, dy): (f32, f32),
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        if is_identity(scale, dx, dy) {
            return f(self);
        }
        self.cmds.push(Cmd::PushTransform {
            cx: rect.x + rect.w * 0.5,
            cy: rect.y + rect.h * 0.5,
            scale: scale.clamp(SCALE_RANGE.0, SCALE_RANGE.1),
            dx,
            dy,
        });
        self.xf_depth += 1;
        let out = f(self);
        self.xf_depth -= 1;
        self.cmds.push(Cmd::PopTransform);
        out
    }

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
        self.mouse
            .is_some_and(|p| r.contains(p) && self.clip.is_none_or(|c| c.contains(p)))
    }

    pub fn fill(&mut self, rect: Rect, radius: f32, color: u32) {
        self.push(Cmd::FillRect {
            rect,
            radius: rect.clamped_radius(radius),
            color,
        });
    }

    pub fn stroke(&mut self, rect: Rect, radius: f32, color: u32, width: f32) {
        if width <= 0.0 {
            return;
        }
        self.push(Cmd::StrokeRect {
            rect,
            radius: rect.clamped_radius(radius),
            color,
            width,
        });
    }

    pub fn grad(&mut self, rect: Rect, radius: f32, c0: u32, c1: u32, vertical: bool) {
        self.push(Cmd::GradRect {
            rect,
            radius: rect.clamped_radius(radius),
            c0,
            c1,
            vertical,
        });
    }

    /// [`Self::fill`] for a rect whose size is animating: while `live`, a clamped rounded rectangle
    /// ([`Cmd::FillRectLive`]); once settled, the exact squircle.
    pub fn fill_live(&mut self, rect: Rect, radius: f32, color: u32, live: bool) {
        if !live {
            return self.fill(rect, radius, color);
        }
        self.push(Cmd::FillRectLive { rect, radius: rect.clamped_radius(radius), color });
    }

    /// [`Self::stroke`] for a size-animating rect (see [`Self::fill_live`]).
    pub fn stroke_live(&mut self, rect: Rect, radius: f32, color: u32, width: f32, live: bool) {
        if !live {
            return self.stroke(rect, radius, color, width);
        }
        if width > 0.0 {
            self.push(Cmd::StrokeRectLive { rect, radius: rect.clamped_radius(radius), color, width });
        }
    }

    /// [`Self::grad`] for a size-animating rect (see [`Self::fill_live`]).
    #[allow(clippy::too_many_arguments)]
    pub fn grad_live(&mut self, rect: Rect, radius: f32, c0: u32, c1: u32, vertical: bool, live: bool) {
        if !live {
            return self.grad(rect, radius, c0, c1, vertical);
        }
        self.push(Cmd::GradRectLive { rect, radius: rect.clamped_radius(radius), c0, c1, vertical });
    }

    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), color: u32, width: f32) {
        self.push(Cmd::Line { a, b, color, width });
    }

    pub fn text(
        &mut self,
        rect: Rect,
        text: impl Into<Arc<str>>,
        role: FontRole,
        color: u32,
        align: Align,
    ) {
        self.push(Cmd::Text {
            rect,
            text: text.into(),
            role,
            color,
            align,
        });
    }

    /// Multi-line word-wrapped text clipped to `rect` (top-aligned).
    pub fn text_wrap(
        &mut self,
        rect: Rect,
        text: impl Into<Arc<str>>,
        role: FontRole,
        color: u32,
        align: Align,
    ) {
        self.push(Cmd::TextWrap {
            rect,
            text: text.into(),
            role,
            color,
            align,
        });
    }

    pub fn spark(&mut self, points: Vec<(f32, f32)>, color: u32, fill: u32, base_y: f32) {
        self.push(Cmd::Spark {
            points,
            color,
            fill,
            base_y,
        });
    }

    /// Draws a 4-stop rotated linear-gradient rounded-rect / squircle stroke (clamped radius,
    /// zero circles).
    pub fn grad_stroke(
        &mut self,
        rect: Rect,
        radius: f32,
        width: f32,
        angle_deg: f32,
        stops: [(f32, u32); 4],
        live: bool,
    ) {
        if width <= 0.0 || rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        self.push(Cmd::GradStrokeRect {
            rect,
            radius: rect.clamped_radius(radius),
            width,
            angle_deg,
            stops,
            live,
        });
    }

    pub fn bitmap(&mut self, rect: Rect, key: u64, width: u32, height: u32, bgra: Arc<[u8]>) {
        if width == 0 || height == 0 || bgra.len() < (width as usize * height as usize * 4) {
            return;
        }
        self.push(Cmd::Bitmap {
            rect,
            bitmap: BitmapData {
                key,
                width,
                height,
                bgra,
            },
        });
    }

    /// Draws `bitmap` (or its `src` sub-rectangle) over `rect` as live slot `slot`; bump `gen`
    /// whenever the pixels change.
    pub fn bitmap_live(&mut self, rect: Rect, src: Option<Rect>, slot: u64, gen: u64, bitmap: Arc<BitmapData>) {
        if bitmap.width == 0
            || bitmap.height == 0
            || bitmap.bgra.len() < (bitmap.width as usize * bitmap.height as usize * 4)
        {
            return;
        }
        self.push(Cmd::BitmapLive { rect, src, slot, gen, bitmap });
    }

    /// Wallpaper glass over `rect`; a plain `fallback` fill until a wallpaper is loaded.
    pub fn frost(&mut self, rect: Rect, radius: f32, fallback: u32) {
        self.push(Cmd::Frost { rect, radius: rect.clamped_radius(radius), fallback, fillet: None, live: false, pane: None });
    }

    /// The inside curve between two edges of a sheet that meet in `corner` of the square `rect`.
    pub fn fillet(&mut self, rect: Rect, corner: Corner, color: u32) {
        self.push(Cmd::Frost { rect, radius: 0.0, fallback: color, fillet: Some(corner), live: true, pane: None });
    }

    pub fn bitmap_rounded(&mut self, rect: Rect, radius: f32, bitmap: BitmapData) {
        if bitmap.width == 0
            || bitmap.height == 0
            || bitmap.bgra.len() < (bitmap.width as usize * bitmap.height as usize * 4)
        {
            return;
        }
        self.push(Cmd::BitmapRounded {
            rect,
            radius: rect.clamped_radius(radius),
            bitmap,
        });
    }

    /// Draws `bitmap` aspect-preserved and center-cropped ("cover") into `rect` with rounded corners.
    pub fn bitmap_cover(&mut self, rect: Rect, radius: f32, bitmap: BitmapData) {
        if bitmap.width == 0
            || bitmap.height == 0
            || bitmap.bgra.len() < (bitmap.width as usize * bitmap.height as usize * 4)
        {
            return;
        }
        self.push(Cmd::BitmapCover {
            rect,
            radius: rect.clamped_radius(radius),
            bitmap,
        });
    }

    /// Draws `f` with every color it emits multiplied by `opacity` (e.g. [`crate::motion::FadeThrough`]
    /// `out_alpha` / `in_alpha`), without a layer. Hit regions are untouched; bitmaps drop out
    /// below half opacity (see [`fade`]).
    pub fn with_opacity<R>(&mut self, opacity: f32, f: impl FnOnce(&mut Self) -> R) -> R {
        let start = self.cmds.len();
        let out = f(self);
        let t = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 0.0 };
        if t < 1.0 && self.cmds.len() > start {
            let mut tail = self.cmds.split_off(start);
            fade(&mut tail, t);
            self.cmds.append(&mut tail);
        }
        out
    }

    /// Level-1 group: `pill_bg` fill, no stroke.
    pub fn surface_card(&mut self, rect: Rect) {
        let r = self.tokens.corner_radius;
        self.fill(rect, r, self.pal.pill_bg);
    }

    /// Level-1 pill: `pill_bg` fill stepping to `pill_hover` with `glow`; never stroked. `_tint` is
    /// kept for call-site compatibility (it used to color a hover border).
    pub fn pill(&mut self, rect: Rect, glow: f32, _tint: u32) {
        let r = self.tokens.pill_radius;
        self.fill(rect, r, mix(self.pal.pill_bg, self.pal.pill_hover, glow));
    }

    pub fn progress(&mut self, rect: Rect, pct: f32, color: u32) {
        let pct = if pct.is_finite() { pct.clamp(0.0, 100.0) } else { 0.0 };
        let r = rect.clamped_radius(3.0);
        self.fill(rect, r, self.pal.pill_hover);
        let fill_w = rect.w * pct / 100.0;
        if fill_w > 0.5 {
            self.fill(Rect::new(rect.x, rect.y, fill_w, rect.h), r, color);
        }
    }
}

/// Top-most matching hit target (last pushed wins).
pub fn hit_test<A: Copy>(hits: &[(Rect, A)], pt: (f32, f32)) -> Option<A> {
    hits.iter().rev().find(|(r, _)| r.contains(pt)).map(|(_, a)| *a)
}

/// Hashes `cmds` with coordinates relative to `(ox, oy)` for dirty-tracker row/frame keys.
pub fn hash_cmds(cmds: &[Cmd], ox: f32, oy: f32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    let f = |h: &mut std::hash::DefaultHasher, v: f32| v.to_bits().hash(h);
    let r = |h: &mut std::hash::DefaultHasher, r: &Rect| {
        for v in [r.x - ox, r.y - oy, r.w, r.h] {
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
                color.hash(&mut h);
                f(&mut h, *width);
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
                for (t, c) in stops {
                    f(&mut h, *t);
                    c.hash(&mut h);
                }
                live.hash(&mut h);
            }
            Cmd::Line { a, b, color, width } => {
                for v in [a.0 - ox, a.1 - oy, b.0 - ox, b.1 - oy, *width] {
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
                    f(&mut h, p.0 - ox);
                    f(&mut h, p.1 - oy);
                }
                (color, fill).hash(&mut h);
                f(&mut h, *base_y - oy);
            }
            Cmd::Bitmap { rect, bitmap } => {
                r(&mut h, rect);
                (bitmap.key, bitmap.width, bitmap.height).hash(&mut h);
            }
            Cmd::BitmapRounded { rect, radius, bitmap } | Cmd::BitmapCover { rect, radius, bitmap } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                (bitmap.key, bitmap.width, bitmap.height).hash(&mut h);
            }
            Cmd::BitmapLive { rect, src, slot, gen, bitmap } => {
                r(&mut h, rect);
                if let Some(s) = src {
                    r(&mut h, s);
                }
                (slot, gen, Arc::as_ptr(bitmap) as usize).hash(&mut h);
            }
            Cmd::Frost { rect, radius, fallback, fillet, live, .. } => {
                r(&mut h, rect);
                f(&mut h, *radius);
                (fallback, fillet, live, crate::frost::generation()).hash(&mut h);
            }
            Cmd::PushClip(rect) => r(&mut h, rect),
            Cmd::PushTransform { cx, cy, scale, dx, dy } => {
                for v in [*cx - ox, *cy - oy, *scale, *dx, *dy] {
                    f(&mut h, v);
                }
            }
            Cmd::PopClip | Cmd::PopTransform => {}
        }
    }
    h.finish()
}

/// Linear blend in `0xRRGGBBAA` color space (`t` clamped to `[0.0, 1.0]`).
pub fn mix(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 0xFF) as f32;
        let cb = ((b >> shift) & 0xFF) as f32;
        ((ca + (cb - ca) * t).round().clamp(0.0, 255.0) as u32) << shift
    };
    ch(24) | ch(16) | ch(8) | ch(0)
}

/// Push/pop pairs never cross and never go negative.
#[cfg(test)]
pub(crate) fn assert_transforms_balanced(cmds: &[Cmd]) {
    let mut depth = 0i32;
    for cmd in cmds {
        match cmd {
            Cmd::PushTransform { scale, .. } => {
                assert!((SCALE_RANGE.0..=SCALE_RANGE.1).contains(scale));
                depth += 1;
            }
            Cmd::PopTransform => depth -= 1,
            _ => {}
        }
        assert!(depth >= 0, "pop without push");
    }
    assert_eq!(depth, 0, "unbalanced transforms");
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::Config;

    #[test]
    fn clamped_radius_prevents_circles() {
        let square = Rect::new(0.0, 0.0, 32.0, 32.0);
        assert!(square.clamped_radius(16.0) <= 32.0 * 0.4 + 0.001);
        assert!(square.clamped_radius(999.0) <= 12.81);
        assert_eq!(square.clamped_radius(f32::NAN), 0.0);
        let window = Rect::new(0.0, 0.0, 880.0, 640.0);
        assert_eq!(window.clamped_radius(MAX_RADIUS), MAX_RADIUS);
        assert_eq!(window.clamped_radius(999.0), MAX_RADIUS);
    }

    #[test]
    fn nested_radii_stay_concentric_and_visible() {
        assert_eq!(inner_radius(12.0, 5.0), 7.0);
        assert_eq!(inner_radius(4.0, 5.0), 2.0);
        assert_eq!(inner_radius(0.0, 5.0), 0.0);
    }

    #[test]
    fn rounded_bitmaps_are_validated_clamped_and_clipped() {
        let tokens = DesignTokens::from_config(&Config::default());
        let mut c: Canvas<u32> = Canvas::new(tokens, None);
        let bmp = |w, h| BitmapData { key: 1, width: w, height: h, bgra: Arc::from(vec![0u8; 16]) };
        c.bitmap_rounded(Rect::new(0.0, 0.0, 20.0, 20.0), 99.0, bmp(2, 2));
        c.bitmap_rounded(Rect::new(0.0, 0.0, 20.0, 20.0), 4.0, bmp(0, 2));
        c.bitmap_rounded(Rect::new(0.0, 0.0, 20.0, 20.0), 4.0, bmp(9, 9));
        c.begin_clip(Rect::new(0.0, 0.0, 10.0, 10.0));
        c.bitmap_rounded(Rect::new(50.0, 0.0, 20.0, 20.0), 4.0, bmp(2, 2));
        c.end_clip();
        assert_eq!(c.cmds.len(), 3);
        assert!(matches!(c.cmds[0], Cmd::BitmapRounded { radius, .. } if radius == 8.0));
    }

    #[test]
    fn hit_test_uses_topmost_drawn_region() {
        let hits = vec![
            (Rect::new(0.0, 0.0, 100.0, 40.0), 1u32),
            (Rect::new(10.0, 5.0, 30.0, 20.0), 2u32),
        ];
        assert_eq!(hit_test(&hits, (20.0, 10.0)), Some(2));
        assert_eq!(hit_test(&hits, (80.0, 10.0)), Some(1));
        assert_eq!(hit_test(&hits, (120.0, 10.0)), None);
    }

    #[test]
    fn transform_push_pop_balanced() {
        let tokens = DesignTokens::from_config(&Config::default());
        let mut c: Canvas<u32> = Canvas::new(tokens, None);
        let r = Rect::new(10.0, 10.0, 100.0, 40.0);
        c.with_transform(r, 1.0, (0.0, 0.0), |c| c.fill(r, 4.0, 1));
        assert_eq!(c.cmds.len(), 1, "identity transforms are culled");
        c.with_transform(r, f32::NAN, (0.0, 0.0), |c| c.fill(r, 4.0, 1));
        assert_eq!(c.cmds.len(), 2);
        c.begin_clip(Rect::new(0.0, 0.0, 50.0, 50.0));
        c.with_transform(r, 0.96, (0.0, -1.0), |c| {
            c.with_transform(r, 9.0, (2.0, 0.0), |c| c.fill(Rect::new(200.0, 0.0, 10.0, 10.0), 4.0, 1));
            c.hit(r, 7);
        });
        c.end_clip();
        assert_transforms_balanced(&c.cmds);
        assert!(c.cmds.iter().any(|x| matches!(x, Cmd::FillRect { rect, .. } if rect.x == 200.0)),
            "content may move into view, so it is not culled inside transforms");
        assert_eq!(c.hits, vec![(Rect::new(10.0, 10.0, 40.0, 40.0), 7)], "hits keep rest geometry");
        assert!(matches!(c.cmds[3], Cmd::PushTransform { cx, cy, scale, dy, .. }
            if cx == 60.0 && cy == 30.0 && scale == 0.96 && dy == -1.0));
        assert!(matches!(c.cmds[4], Cmd::PushTransform { scale, .. } if scale == SCALE_RANGE.1));
        assert_eq!(transform_point((10.0, 10.0), (60.0, 30.0, 0.5, 0.0, -1.0)), (35.0, 19.0));
    }

    #[test]
    fn fade_scales_alpha_and_drops_faint_bitmaps() {
        let tokens = DesignTokens::from_config(&Config::default());
        let mut c: Canvas<u32> = Canvas::new(tokens, None);
        c.fill(Rect::new(0.0, 0.0, 10.0, 10.0), 0.0, 0x1122_33FF);
        c.grad(Rect::new(0.0, 0.0, 10.0, 10.0), 0.0, 0x0000_0080, 0xFFFF_FF00, true);
        c.bitmap(Rect::new(0.0, 0.0, 1.0, 1.0), 1, 1, 1, Arc::from(vec![0u8; 4]));
        let mut half = c.cmds.clone();
        fade(&mut half, 0.5);
        assert!(matches!(half[0], Cmd::FillRect { color: 0x1122_3380, .. }));
        assert!(matches!(half[1], Cmd::GradRect { c0: 0x0000_0040, c1: 0xFFFF_FF00, .. }));
        assert_eq!(half.len(), 3);
        fade(&mut c.cmds, 0.2);
        assert_eq!(c.cmds.len(), 2);
    }

    #[test]
    fn with_opacity_fades_only_the_scoped_content() {
        let tokens = DesignTokens::from_config(&Config::default());
        let mut c: Canvas<u32> = Canvas::new(tokens, None);
        c.fill(Rect::new(0.0, 0.0, 10.0, 10.0), 0.0, 0x1122_33FF);
        let r = c.with_opacity(0.5, |c| {
            c.fill(Rect::new(0.0, 0.0, 10.0, 10.0), 0.0, 0x4455_66FF);
            c.text(Rect::new(0.0, 0.0, 10.0, 10.0), "a", FontRole::Body, 0xFFFF_FF80, Align::Left);
            c.hit(Rect::new(0.0, 0.0, 10.0, 10.0), 3);
            7
        });
        assert_eq!(r, 7);
        assert!(matches!(c.cmds[0], Cmd::FillRect { color: 0x1122_33FF, .. }));
        assert!(matches!(c.cmds[1], Cmd::FillRect { color: 0x4455_6680, .. }));
        assert!(matches!(c.cmds[2], Cmd::Text { color: 0xFFFF_FF40, .. }));
        assert_eq!(c.hits.len(), 1);
        c.with_opacity(1.0, |c| c.fill(Rect::new(0.0, 0.0, 1.0, 1.0), 0.0, 0x0000_00FF));
        assert!(matches!(c.cmds[3], Cmd::FillRect { color: 0x0000_00FF, .. }));
    }

    #[test]
    fn level_one_helpers_are_borderless() {
        let tokens = DesignTokens::from_config(&Config::default());
        let mut c: Canvas<u32> = Canvas::new(tokens, None);
        c.surface_card(Rect::new(0.0, 0.0, 100.0, 60.0));
        c.pill(Rect::new(0.0, 0.0, 100.0, 30.0), 1.0, c.pal.accent);
        assert_eq!(c.cmds.len(), 2);
        assert!(c.cmds.iter().all(|k| matches!(k, Cmd::FillRect { .. })));
        assert!(matches!(c.cmds[1], Cmd::FillRect { color, .. } if color == c.pal.pill_hover));
    }

    #[test]
    fn live_shapes_are_clamped_and_settle_to_squircles() {
        let tokens = DesignTokens::from_config(&Config::default());
        let mut c: Canvas<u32> = Canvas::new(tokens, None);
        let r = Rect::new(0.0, 0.0, 30.0, 10.0);
        c.fill_live(r, 99.0, 0x1122_33FF, true);
        c.stroke_live(r, 99.0, 1, 1.0, true);
        c.stroke_live(r, 99.0, 1, 0.0, true);
        c.grad_live(r, 99.0, 1, 2, true, true);
        c.fill_live(r, 99.0, 1, false);
        assert_eq!(c.cmds.len(), 4);
        assert!(matches!(c.cmds[0], Cmd::FillRectLive { radius, .. } if radius == 4.0));
        assert!(matches!(c.cmds[1], Cmd::StrokeRectLive { .. }));
        assert!(matches!(c.cmds[2], Cmd::GradRectLive { .. }));
        assert!(matches!(c.cmds[3], Cmd::FillRect { radius, .. } if radius == 4.0), "settled: exact squircle");
        assert!(c.cmds.iter().all(|k| k.rounded_shape().is_some_and(|(r, rad)| rad <= 0.4 * r.w.min(r.h))));
        fade(&mut c.cmds, 0.5);
        assert!(matches!(c.cmds[0], Cmd::FillRectLive { color: 0x1122_3380, .. }));
    }

    #[test]
    fn canvas_clips_out_of_bounds_cmds() {
        let tokens = DesignTokens::from_config(&Config::default());
        let mut c: Canvas<u32> = Canvas::new(tokens, None);
        c.begin_clip(Rect::new(0.0, 0.0, 50.0, 50.0));
        c.fill(Rect::new(100.0, 100.0, 20.0, 20.0), 4.0, 0xFFFF_FFFF);
        c.fill(Rect::new(10.0, 10.0, 20.0, 20.0), 4.0, 0xFFFF_FFFF);
        c.end_clip();
        assert_eq!(c.cmds.len(), 3);
    }
}
