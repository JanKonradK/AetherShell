//! Unified Direct2D / DirectWrite software rendering core and DWM helpers.
//!
//! Uses `D2D1_RENDER_TARGET_TYPE_SOFTWARE` exclusively: zero GPU driver stacks (`amd*`/`ati*`)
//! are ever loaded into the process, ensuring predictable memory and zero game contention.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use aether_types::{DesignTokens, ThemePalette};
use windows::core::{w, Interface, Result, BOOL, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows_numerics::{Matrix3x2, Vector2};

use crate::scene::{Align, BitmapData, Cmd, Corner, FontRole, Rect};

const MAX_FORMATS: usize = 32;
const MAX_GRADIENTS: usize = 32;
const MAX_BITMAPS: usize = 48;
/// Live (`Cmd::BitmapLive`) slots kept per target before unreferenced ones are dropped.
const MAX_LIVE_SLOTS: usize = 32;

/// Below this radius a squircle deviates from a rounded rectangle by less than 0.08 px.
pub const SQUIRCLE_MIN_R: f32 = 8.0;
/// Strongest corner smoothing; larger values would need more than the `0.4 * min(w, h)` budget.
const MAX_SMOOTHING: f32 = 0.6;
/// Below this smoothing the transition curves degenerate (`0 / 0`).
const MIN_SMOOTHING: f32 = 0.02;
/// Entries per squircle cache generation (two generations are kept).
const SQUIRCLE_GENERATION: usize = 128;
/// Squircle geometry is quantized to this fraction of a DIP.
const SQUIRCLE_QUANT: f32 = 16.0;
/// Flattening tolerance of cached stroke outlines, in DIPs (fine enough for 4x device scales).
const OUTLINE_TOLERANCE: f32 = 0.02;

/// Interned family names in the set; equal keys share one `Arc<str>`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FormatKey {
    family: Arc<str>,
    size_tenths: u32,
    weight: u16,
    role: FontRole,
    wrap: bool,
}

/// Device-independent Direct2D & DirectWrite factories plus dynamic token-keyed text formats.
pub struct Gfx {
    pub factory: ID2D1Factory,
    pub dwrite: IDWriteFactory,
    round_caps: ID2D1StrokeStyle,
    /// OpenType tabular figures (`tnum`) applied to body/small/bar text so live numbers stay aligned.
    tabular: Option<IDWriteTypography>,
    ui_fallback: &'static str,
    mono_fallback: &'static str,
    icon_fallback: &'static str,
    formats: parking_lot::Mutex<HashMap<FormatKey, IDWriteTextFormat>>,
    /// Device-independent, so it survives render target loss.
    squircles: parking_lot::Mutex<SquircleCache>,
    /// Widened squircle strokes, filled per frame instead of re-widened (strokes dominate software
    /// raster cost under non-integer transforms).
    outlines: parking_lot::Mutex<GenCache<OutlineKey>>,
    /// Shaped text, so repeated frames skip DirectWrite shaping.
    layouts: parking_lot::Mutex<LayoutCache>,
    /// Interned font family names, so format keys never allocate on a cache hit.
    families: parking_lot::Mutex<HashSet<Arc<str>>>,
}

impl Gfx {
    pub fn new() -> Result<Self> {
        // SAFETY: creating process-local COM factories with checked HRESULT results.
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let round_caps = factory.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 10.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            let ui_fallback = pick_family_static(&dwrite, &["Segoe UI Variable Text", "Segoe UI"]);
            let mono_fallback = pick_family_static(&dwrite, &["Cascadia Mono", "Consolas"]);
            let icon_fallback = pick_family_static(&dwrite, &["Segoe Fluent Icons", "Segoe MDL2 Assets"]);
            let tabular = dwrite.CreateTypography().ok().filter(|typo| {
                typo.AddFontFeature(DWRITE_FONT_FEATURE {
                    nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                    parameter: 1,
                })
                .is_ok()
            });
            Ok(Self {
                factory,
                dwrite,
                round_caps,
                tabular,
                ui_fallback,
                mono_fallback,
                icon_fallback,
                formats: parking_lot::Mutex::new(HashMap::new()),
                squircles: parking_lot::Mutex::new(SquircleCache::default()),
                outlines: parking_lot::Mutex::new(GenCache::default()),
                layouts: parking_lot::Mutex::new(LayoutCache::default()),
                families: parking_lot::Mutex::new(HashSet::new()),
            })
        }
    }

    /// Shared `Arc<str>` for `name`; allocates only the first time a family is seen.
    fn intern(&self, name: &str) -> Arc<str> {
        let mut set = self.families.lock();
        if let Some(a) = set.get(name) {
            return a.clone();
        }
        if set.len() >= MAX_FORMATS {
            set.clear();
        }
        let a: Arc<str> = Arc::from(name);
        set.insert(a.clone());
        a
    }

    fn resolve_spec(&self, tokens: &DesignTokens, role: FontRole, text_hint: &str) -> (Arc<str>, f32, u16) {
        let has_pua = text_hint
            .chars()
            .any(|c| matches!(c as u32, 0xE000..=0xF8FF));
        if role == FontRole::Icon || (has_pua && text_hint.chars().nth(3).is_none()) {
            return (self.intern(self.icon_fallback), tokens.body_size, 400);
        }
        let base_w = tokens.weight;
        let bold_w = DesignTokens::snap_weight(base_w.saturating_add(200));
        let ui = || self.intern(&tokens.font_family);
        match role {
            FontRole::Title => (ui(), tokens.title_size, bold_w),
            FontRole::Body => (ui(), tokens.body_size, base_w),
            FontRole::BodyBold => (ui(), tokens.body_size, bold_w),
            FontRole::Small => (ui(), tokens.small_size, base_w),
            FontRole::Tiny => (ui(), tokens.tiny_size, bold_w),
            FontRole::Bar => (ui(), tokens.bar_size, base_w),
            FontRole::Input => (ui(), (tokens.body_size * 1.45).round(), base_w),
            FontRole::Mono => (self.intern(&tokens.mono_font), tokens.small_size, base_w),
            FontRole::MonoBig => (self.intern(&tokens.mono_font), (tokens.body_size * 1.5).round(), bold_w),
            FontRole::Icon => (self.intern(self.icon_fallback), tokens.body_size, 400),
        }
    }

    fn format_key(&self, tokens: &DesignTokens, role: FontRole, text_hint: &str, wrap: bool) -> (FormatKey, f32) {
        let (family, size, weight) = self.resolve_spec(tokens, role, text_hint);
        let key = FormatKey { family, size_tenths: (size * 10.0).round().max(80.0) as u32, weight, role, wrap };
        (key, size)
    }

    pub fn text_format(&self, tokens: &DesignTokens, role: FontRole, text_hint: &str) -> Option<IDWriteTextFormat> {
        self.text_format_wrapped(tokens, role, text_hint, false)
    }

    fn text_format_wrapped(
        &self,
        tokens: &DesignTokens,
        role: FontRole,
        text_hint: &str,
        wrap: bool,
    ) -> Option<IDWriteTextFormat> {
        let (key, size) = self.format_key(tokens, role, text_hint, wrap);
        let (raw_family, weight) = (key.family.clone(), key.weight);
        let fallback = match role {
            FontRole::Mono | FontRole::MonoBig => self.mono_fallback,
            FontRole::Icon => self.icon_fallback,
            _ => self.ui_fallback,
        };
        let mut cache = self.formats.lock();
        if let Some(fmt) = cache.get(&key) {
            return Some(fmt.clone());
        }
        if cache.len() >= MAX_FORMATS {
            cache.clear();
        }
        // SAFETY: `dwrite` factory is live on self and inputs are valid NUL-terminated UTF-16.
        let created = unsafe {
            let wide_req: Vec<u16> = raw_family.encode_utf16().chain(Some(0)).collect();
            let fam = if family_exists(&self.dwrite, PCWSTR(wide_req.as_ptr())) {
                wide_req
            } else {
                fallback.encode_utf16().chain(Some(0)).collect()
            };
            let fmt = self.dwrite.CreateTextFormat(
                PCWSTR(fam.as_ptr()),
                None,
                DWRITE_FONT_WEIGHT(weight as i32),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("en-us"),
            ).ok()?;
            if wrap {
                let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
                let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            } else {
                let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            }
            if let Ok(sign) = self.dwrite.CreateEllipsisTrimmingSign(&fmt) {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                };
                let _ = fmt.SetTrimming(&trim, &sign);
            }
            fmt
        };
        cache.insert(key, created.clone());
        Some(created)
    }

    /// Cached squircle outline at the origin, or `None` when a plain rounded rectangle is exact enough.
    fn squircle(&self, w: f32, h: f32, r: f32, smoothing: f32) -> Option<ID2D1PathGeometry> {
        let key = SquircleKey::new(w, h, r, smoothing)?;
        // SAFETY: `factory` is live on self; the builder checks every HRESULT.
        self.squircles
            .lock()
            .get_or_build(key, || unsafe { squircle_geometry(&self.factory, key).ok() })
    }

    /// Cached layout of `text` in a `w x h` box (`wrap = true` enables multi-line word wrapping).
    fn text_layout(
        &self,
        tokens: &DesignTokens,
        role: FontRole,
        text: &str,
        align: Align,
        (w, h): (f32, f32),
        wrap: bool,
    ) -> Option<IDWriteTextLayout> {
        if !(w.is_finite() && h.is_finite()) {
            return None;
        }
        let q = |v: f32| (v.max(0.0) * SQUIRCLE_QUANT).round().min((MEASURE_BOX - 1) as f32) as u32;
        self.layout_entry(tokens, role, text, align, (q(w), q(h)), wrap).map(|(l, _)| l)
    }

    /// Cached layout (and, for measure boxes, its width). A hit hashes and compares in place:
    /// no allocation, no DirectWrite call.
    fn layout_entry(
        &self,
        tokens: &DesignTokens,
        role: FontRole,
        text: &str,
        align: Align,
        (w, h): (u32, u32),
        wrap: bool,
    ) -> Option<(IDWriteTextLayout, f32)> {
        let format = self.format_key(tokens, role, text, wrap).0;
        let hash = LayoutCache::hash(&format, text, align, w, h);
        if let Some(hit) = self.layouts.lock().get(hash, &format, text, align, (w, h)) {
            crate::diag::bump(&crate::diag::LAYOUT_HITS);
            return Some(hit);
        }
        crate::diag::bump(&crate::diag::LAYOUT_MISSES);
        let fmt = self.text_format_wrapped(tokens, role, text, wrap)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let measure = w == MEASURE_BOX;
        let (bw, bh) = if measure { (10_000.0, 100.0) } else { (w as f32 / SQUIRCLE_QUANT, h as f32 / SQUIRCLE_QUANT) };
        // SAFETY: `dwrite` and `fmt` are live; `wide` outlives the call; `m` is a sized local.
        let (layout, width) = unsafe {
            let l = self.dwrite.CreateTextLayout(&wide, &fmt, bw, bh).ok()?;
            let _ = l.SetTextAlignment(match align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            if matches!(role, FontRole::Body | FontRole::BodyBold | FontRole::Small | FontRole::Bar) {
                if let Some(typo) = &self.tabular {
                    let range = DWRITE_TEXT_RANGE { startPosition: 0, length: wide.len() as u32 };
                    let _ = l.SetTypography(typo, range);
                }
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            let width = if measure && l.GetMetrics(&mut m).is_ok() { m.widthIncludingTrailingWhitespace } else { 0.0 };
            (l, width)
        };
        let entry = LayoutEntry { format, text: text.into(), align, w, h, layout: layout.clone(), width };
        self.layouts.lock().insert(hash, entry);
        Some((layout, width))
    }

    /// Cached fillable outline of a `width`-wide stroke centred on the squircle at the origin.
    fn squircle_outline(&self, w: f32, h: f32, r: f32, smoothing: f32, width: f32) -> Option<ID2D1PathGeometry> {
        let shape = SquircleKey::new(w, h, r, smoothing)?;
        if !(width.is_finite() && width > 0.0) {
            return None;
        }
        let key = OutlineKey { shape, width: (width * SQUIRCLE_QUANT).round() as u32 };
        let mut cache = self.outlines.lock();
        if let Some(g) = cache.get(&key) {
            return Some(g);
        }
        let g = self.squircle(w, h, r, smoothing)?;
        // SAFETY: `factory` and `g` are live; the sink is closed before the geometry is used.
        cache.get_or_build(key, || unsafe {
            let out = self.factory.CreatePathGeometry().ok()?;
            let sink = out.Open().ok()?;
            g.Widen(width, None, None, OUTLINE_TOLERANCE, &sink).ok()?;
            sink.Close().ok()?;
            Some(out)
        })
    }

    /// Single-line advance width of `text` in DIPs (trailing whitespace included). Backed by the
    /// layout cache: a repeated measure is a hash lookup with zero heap allocations.
    pub fn measure(&self, tokens: &DesignTokens, text: &str, role: FontRole) -> f32 {
        self.layout_entry(tokens, role, text, Align::Left, (MEASURE_BOX, MEASURE_BOX), false).map_or(0.0, |(_, w)| w)
    }

    pub fn measure_prefix(&self, tokens: &DesignTokens, text: &str, char_idx: usize, role: FontRole) -> f32 {
        let byte_end = text.char_indices().nth(char_idx).map_or(text.len(), |(b, _)| b);
        self.measure(tokens, &text[..byte_end], role)
    }

    pub fn hit_test_x(&self, tokens: &DesignTokens, text: &str, role: FontRole, x_dip: f32) -> usize {
        if text.is_empty() || x_dip <= 0.0 {
            return 0;
        }
        let Some(format) = self.text_format(tokens, role, text) else {
            return 0;
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: valid slice and local output variables.
        unsafe {
            let Ok(layout) = self.dwrite.CreateTextLayout(&wide, &format, 10_000.0, 100.0) else {
                return 0;
            };
            let (mut trailing, mut inside, mut metrics) = (BOOL(0), BOOL(0), DWRITE_HIT_TEST_METRICS::default());
            if layout.HitTestPoint(x_dip, 10.0, &mut trailing, &mut inside, &mut metrics).is_err() {
                return 0;
            }
            let u16_pos = metrics.textPosition as usize + if trailing.as_bool() { metrics.length as usize } else { 0 };
            utf16_offset_to_char_idx(text, u16_pos)
        }
    }
}

/// A persistent [`Cmd::BitmapLive`] slot: one bitmap re-uploaded in place when `gen` changes.
struct LiveBitmap {
    bmp: ID2D1Bitmap,
    gen: u64,
    width: u32,
    height: u32,
}

/// Cache key of a 4-stop gradient: stop positions (`f32` bits) then alpha-normalized colors.
type Grad4Key = [u32; 8];

/// Per-render-target cached GPU-free D2D resources (bitmaps and gradient brushes).
#[derive(Default)]
pub struct TargetResources {
    pub brush: Option<ID2D1SolidColorBrush>,
    pub bitmaps: HashMap<u64, ID2D1Bitmap>,
    bitmap_brushes: HashMap<u64, ID2D1BitmapBrush>,
    pub gradients: HashMap<Vec<u32>, ID2D1LinearGradientBrush>,
    /// `Cmd::BitmapLive` slots, keyed by `slot`.
    live: HashMap<u64, LiveBitmap>,
    /// `Cmd::GradStrokeRect` brushes; uniform alpha is applied as brush opacity, so fades and
    /// angle sweeps reuse one brush.
    grad4: HashMap<Grad4Key, ID2D1LinearGradientBrush>,
    #[cfg(test)]
    pub(crate) live_creates: usize,
    #[cfg(test)]
    pub(crate) live_uploads: usize,
    #[cfg(test)]
    pub(crate) grad4_builds: usize,
}

impl TargetResources {
    pub fn reset(&mut self) {
        self.brush = None;
        self.bitmaps.clear();
        self.bitmap_brushes.clear();
        self.gradients.clear();
        self.live.clear();
        self.grad4.clear();
    }

    /// Cached 4-stop brush for `stops` (colors `0xRRGGBBAA`) along `a -> b`, with the stops' common
    /// alpha applied as brush opacity. `None` when every stop is transparent.
    unsafe fn gradient4(
        &mut self,
        rt: &ID2D1RenderTarget,
        stops: &[(f32, u32); 4],
        a: (f32, f32),
        b: (f32, f32),
    ) -> Option<ID2D1LinearGradientBrush> {
        let (key, opacity) = grad4_key(stops)?;
        if !self.grad4.contains_key(&key) {
            if self.grad4.len() >= MAX_GRADIENTS {
                self.grad4.clear();
            }
            let list: [D2D1_GRADIENT_STOP; 4] = std::array::from_fn(|i| D2D1_GRADIENT_STOP {
                position: f32::from_bits(key[i]),
                color: color(key[4 + i]),
            });
            let col = rt.CreateGradientStopCollection(&list, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: vec2(a), endPoint: vec2(b) };
            let brush = rt.CreateLinearGradientBrush(&props, None, &col).ok()?;
            #[cfg(test)]
            {
                self.grad4_builds += 1;
            }
            self.grad4.insert(key, brush);
        }
        let brush = self.grad4.get(&key)?;
        brush.SetStartPoint(vec2(a));
        brush.SetEndPoint(vec2(b));
        brush.SetOpacity(opacity);
        Some(brush.clone())
    }

    /// Creates or re-uploads the live slot of a [`Cmd::BitmapLive`]: a new bitmap only on first use
    /// or a size change, `CopyFromMemory` only when `gen` changed, nothing otherwise.
    unsafe fn sync_live(&mut self, rt: &ID2D1RenderTarget, slot: u64, gen: u64, bitmap: &BitmapData) {
        let (w, h) = (bitmap.width, bitmap.height);
        if w == 0 || h == 0 || bitmap.bgra.len() < w as usize * h as usize * 4 {
            return;
        }
        if let Some(lb) = self.live.get_mut(&slot) {
            if lb.width == w && lb.height == h {
                if lb.gen != gen {
                    if lb.bmp.CopyFromMemory(None, bitmap.bgra.as_ptr().cast(), w * 4).is_ok() {
                        lb.gen = gen;
                    }
                    #[cfg(test)]
                    {
                        self.live_uploads += 1;
                    }
                }
                return;
            }
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        if let Ok(bmp) = rt.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(bitmap.bgra.as_ptr().cast()), w * 4, &props) {
            #[cfg(test)]
            {
                self.live_creates += 1;
            }
            self.live.insert(slot, LiveBitmap { bmp, gen, width: w, height: h });
        }
    }

    unsafe fn ensure_brush(&mut self, rt: &ID2D1RenderTarget) -> Result<ID2D1SolidColorBrush> {
        if let Some(b) = &self.brush {
            return Ok(b.clone());
        }
        let b = rt.CreateSolidColorBrush(&color(0xFFFF_FFFF), None)?;
        self.brush = Some(b.clone());
        Ok(b)
    }

    unsafe fn gradient(
        &mut self,
        rt: &ID2D1RenderTarget,
        stops: &[u32],
        a: (f32, f32),
        b: (f32, f32),
    ) -> Option<ID2D1LinearGradientBrush> {
        if !self.gradients.contains_key(stops) {
            if self.gradients.len() >= MAX_GRADIENTS {
                self.gradients.clear();
            }
            let last = stops.len().saturating_sub(1).max(1) as f32;
            let list: Vec<D2D1_GRADIENT_STOP> = stops
                .iter()
                .enumerate()
                .map(|(i, c)| D2D1_GRADIENT_STOP {
                    position: i as f32 / last,
                    color: color(*c),
                })
                .collect();
            let col = rt.CreateGradientStopCollection(&list, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok()?;
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: vec2(a),
                endPoint: vec2(b),
            };
            let brush = rt.CreateLinearGradientBrush(&props, None, &col).ok()?;
            self.gradients.insert(stops.to_vec(), brush);
        }
        let brush = self.gradients.get(stops)?;
        brush.SetStartPoint(vec2(a));
        brush.SetEndPoint(vec2(b));
        Some(brush.clone())
    }

    /// Clamped brush stretching a bitmap over local `(0, 0)-(w, h)`.
    unsafe fn bitmap_brush(&mut self, rt: &ID2D1RenderTarget, key: u64, w: f32, h: f32) -> Option<ID2D1BitmapBrush> {
        let bmp = self.bitmaps.get(&key)?;
        let size = bmp.GetSize();
        if size.width <= 0.0 || size.height <= 0.0 {
            return None;
        }
        if !self.bitmap_brushes.contains_key(&key) {
            let props = D2D1_BITMAP_BRUSH_PROPERTIES {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            };
            let brush = rt.CreateBitmapBrush(bmp, Some(&props), None).ok()?;
            self.bitmap_brushes.insert(key, brush);
        }
        let brush = self.bitmap_brushes.get(&key)?;
        brush.SetTransform(&Matrix3x2::scale(w / size.width, h / size.height));
        brush.SetOpacity(1.0);
        Some(brush.clone())
    }

    /// Clamped brush aspect-preserving center-cropped ("cover") into local `(0, 0)-(w, h)`.
    unsafe fn bitmap_brush_cover(&mut self, rt: &ID2D1RenderTarget, key: u64, w: f32, h: f32) -> Option<ID2D1BitmapBrush> {
        let bmp = self.bitmaps.get(&key)?;
        let size = bmp.GetSize();
        if size.width <= 0.0 || size.height <= 0.0 || w <= 0.0 || h <= 0.0 {
            return None;
        }
        if !self.bitmap_brushes.contains_key(&key) {
            let props = D2D1_BITMAP_BRUSH_PROPERTIES {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            };
            let brush = rt.CreateBitmapBrush(bmp, Some(&props), None).ok()?;
            self.bitmap_brushes.insert(key, brush);
        }
        let brush = self.bitmap_brushes.get(&key)?;
        let s = (w / size.width).max(h / size.height);
        let dx = (w - size.width * s) * 0.5;
        let dy = (h - size.height * s) * 0.5;
        brush.SetTransform(&(Matrix3x2::scale(s, s) * Matrix3x2::translation(dx, dy)));
        brush.SetOpacity(1.0);
        Some(brush.clone())
    }

    /// Clamped brush showing the `src` part of a bitmap (bitmap pixels) over local `(0, 0)-(w, h)`.
    unsafe fn bitmap_brush_src(&mut self, rt: &ID2D1RenderTarget, key: u64, src: &Rect, w: f32, h: f32) -> Option<ID2D1BitmapBrush> {
        if src.w <= 0.0 || src.h <= 0.0 {
            return None;
        }
        let brush = self.bitmap_brush(rt, key, w, h)?;
        let (sx, sy) = (w / src.w, h / src.h);
        brush.SetTransform(&(Matrix3x2::translation(-src.x, -src.y) * Matrix3x2::scale(sx, sy)));
        Some(brush)
    }

    unsafe fn sync_bitmaps(&mut self, rt: &ID2D1RenderTarget, cmds: &[Cmd]) {
        if self.bitmaps.len() > MAX_BITMAPS {
            let wanted: HashSet<u64> = cmds
                .iter()
                .filter_map(|c| match c {
                    Cmd::Bitmap { bitmap, .. } | Cmd::BitmapRounded { bitmap, .. } | Cmd::BitmapCover { bitmap, .. } => {
                        Some(bitmap.key)
                    }
                    Cmd::Frost { pane: Some(p), .. } => Some(p.bitmap.key),
                    _ => None,
                })
                .collect();
            self.bitmaps.retain(|k, _| wanted.contains(k));
            self.bitmap_brushes.retain(|k, _| wanted.contains(k));
        }
        if self.live.len() > MAX_LIVE_SLOTS {
            let wanted: HashSet<u64> = cmds
                .iter()
                .filter_map(|c| match c {
                    Cmd::BitmapLive { slot, .. } => Some(*slot),
                    _ => None,
                })
                .collect();
            self.live.retain(|k, _| wanted.contains(k));
        }
        for c in cmds {
            let bitmap = match c {
                Cmd::Bitmap { bitmap, .. } | Cmd::BitmapRounded { bitmap, .. } | Cmd::BitmapCover { bitmap, .. } => {
                    Some(bitmap)
                }
                Cmd::BitmapLive { slot, gen, bitmap, .. } => {
                    self.sync_live(rt, *slot, *gen, bitmap);
                    None
                }
                Cmd::Frost { pane: Some(p), .. } => Some(&*p.bitmap),
                _ => None,
            };
            if let Some(bitmap) = bitmap {
                if self.bitmaps.contains_key(&bitmap.key) || bitmap.width == 0 || bitmap.height == 0 {
                    continue;
                }
                let need = bitmap.width as usize * bitmap.height as usize * 4;
                if bitmap.bgra.len() < need {
                    continue;
                }
                let props = D2D1_BITMAP_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                    },
                    dpiX: 96.0,
                    dpiY: 96.0,
                };
                let size = D2D_SIZE_U {
                    width: bitmap.width,
                    height: bitmap.height,
                };
                if let Ok(bmp) = rt.CreateBitmap(size, Some(bitmap.bgra.as_ptr().cast()), bitmap.width * 4, &props) {
                    self.bitmaps.insert(bitmap.key, bmp);
                }
            }
        }
    }
}

/// Shared Direct2D draw core operating on any `ID2D1RenderTarget` (`HwndRenderTarget` or `DCRenderTarget`).
pub fn render_cmds(
    gfx: &Gfx,
    rt: &ID2D1RenderTarget,
    res: &mut TargetResources,
    tokens: &DesignTokens,
    clear_rgba: u32,
    cmds: &[Cmd],
) -> Result<()> {
    // SAFETY: `rt` and `gfx` live for the duration of the draw pass; clips are strictly balanced.
    unsafe {
        res.sync_bitmaps(rt, cmds);
        let brush = res.ensure_brush(rt)?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        rt.BeginDraw();
        rt.Clear(Some(&color(clear_rgba)));

        let smoothing = tokens.corner_smoothing;
        let (mut dpi, mut dpi_y) = (96.0, 96.0);
        rt.GetDpi(&mut dpi, &mut dpi_y);
        let mut base = Matrix3x2::identity();
        rt.GetTransform(&mut base);
        // Local transforms composed so far (outermost first); the target sees `local * base`.
        let mut stack: Vec<Matrix3x2> = Vec::new();
        let mut clips = 0u32;
        for c in cmds {
            match c {
                Cmd::PushTransform { cx, cy, scale, dx, dy } => {
                    let local = local_transform(*cx, *cy, *scale, *dx, *dy) * stack.last().copied().unwrap_or_else(Matrix3x2::identity);
                    stack.push(local);
                    rt.SetTransform(&(local * base));
                }
                Cmd::PopTransform => {
                    if stack.pop().is_some() {
                        let local = stack.last().copied().unwrap_or_else(Matrix3x2::identity);
                        rt.SetTransform(&(local * base));
                    }
                }
                Cmd::PushClip(r) => {
                    match stack.last() {
                        // Map the clip through the local transform and push it axis-aligned under the
                        // outer transform only: no `PushLayer`, identical pixels.
                        Some(local) => {
                            rt.SetTransform(&base);
                            rt.PushAxisAlignedClip(&rectf(&map_rect(r, local)), D2D1_ANTIALIAS_MODE_ALIASED);
                            rt.SetTransform(&(*local * base));
                        }
                        None => rt.PushAxisAlignedClip(&rectf(r), D2D1_ANTIALIAS_MODE_ALIASED),
                    }
                    clips += 1;
                }
                Cmd::PopClip if clips > 0 => {
                    rt.PopAxisAlignedClip();
                    clips -= 1;
                }
                Cmd::PopClip => {}
                Cmd::FillRect { rect, radius, color: col } => {
                    brush.SetColor(&color(*col));
                    fill_shape(gfx, rt, rect, *radius, smoothing, &brush);
                }
                Cmd::StrokeRect { rect, radius, color: col, width } if *width > 0.0 => {
                    brush.SetColor(&color(*col));
                    stroke_shape(gfx, rt, rect, *radius, smoothing, *width, &brush);
                }
                Cmd::StrokeRect { .. } => {}
                // Size-animating shapes: smoothing 0 resolves to a clamped rounded rectangle, so no
                // squircle path is built or cached for a size that only exists for one frame.
                Cmd::FillRectLive { rect, radius, color: col } => {
                    brush.SetColor(&color(*col));
                    fill_shape(gfx, rt, rect, *radius, 0.0, &brush);
                }
                Cmd::StrokeRectLive { rect, radius, color: col, width } if *width > 0.0 => {
                    brush.SetColor(&color(*col));
                    stroke_shape(gfx, rt, rect, *radius, 0.0, *width, &brush);
                }
                Cmd::StrokeRectLive { .. } => {}
                Cmd::GradRectLive { rect, radius, c0, c1, vertical } => {
                    let end = if *vertical { (0.0, rect.h) } else { (rect.w, 0.0) };
                    if let Some(gb) = res.gradient(rt, &[*c0, *c1], (0.0, 0.0), end) {
                        fill_local(gfx, rt, rect, *radius, 0.0, &gb.into());
                    }
                }
                Cmd::GradRect { rect, radius, c0, c1, vertical } => {
                    // The shape is drawn under a translation, so the brush lives in local space.
                    let end = if *vertical { (0.0, rect.h) } else { (rect.w, 0.0) };
                    if let Some(gb) = res.gradient(rt, &[*c0, *c1], (0.0, 0.0), end) {
                        fill_local(gfx, rt, rect, *radius, smoothing, &gb.into());
                    }
                }
                Cmd::GradStrokeRect { rect, radius, width, angle_deg, stops, live } if *width > 0.0 => {
                    // Settled: exact G2 squircle outline (cached); live: clamped rounded rectangle.
                    let sm = if *live { 0.0 } else { smoothing };
                    let (wd, line, r) = stroke_layout(rect, *radius, *width, dpi);
                    let (a, b) = grad_axis(line.w, line.h, *angle_deg);
                    if let Some(gb) = res.gradient4(rt, stops, a, b) {
                        stroke_line_local(gfx, rt, &line, r, sm, wd, &gb.into());
                    }
                }
                Cmd::GradStrokeRect { .. } => {}
                Cmd::Line { a, b, color: col, width } => {
                    brush.SetColor(&color(*col));
                    rt.DrawLine(vec2(*a), vec2(*b), &brush, *width, None);
                }
                Cmd::Spark { points, color: col, fill, base_y } => {
                    if let (Some(first), Some(last)) = (points.first(), points.last()) {
                        let mut area = points.clone();
                        area.push((last.0, *base_y));
                        area.push((first.0, *base_y));
                        let top = points.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
                        if let (Ok(g), Some(gb)) = (
                            path_geometry(&gfx.factory, &area, true),
                            res.gradient(rt, &[*fill, *fill & 0xFFFF_FF00], (0.0, top), (0.0, *base_y)),
                        ) {
                            rt.FillGeometry(&g, &gb, None);
                        }
                        if let Ok(g) = path_geometry(&gfx.factory, points, false) {
                            brush.SetColor(&color(*col));
                            rt.DrawGeometry(&g, &brush, 1.5, &gfx.round_caps);
                        }
                    }
                }
                Cmd::Text { rect, text, role, color: col, align }
                | Cmd::TextWrap { rect, text, role, color: col, align } => {
                    let wrap = matches!(c, Cmd::TextWrap { .. });
                    // Glyphs at fractional scales miss DirectWrite's glyph cache (~2.5x the cost), so
                    // during brief scale motions text keeps its size and rides its box's anchor.
                    let scaled = stack.last().filter(|m| (m.M11 - 1.0).abs() > 1e-4).copied();
                    let (rect, m) = match scaled {
                        Some(local) => {
                            rt.SetTransform(&base);
                            (unscaled_text_box(rect, &local, *align), base)
                        }
                        None => {
                            let mut m = Matrix3x2::identity();
                            rt.GetTransform(&mut m);
                            (*rect, m)
                        }
                    };
                    let rect = &if *role == FontRole::Icon { snap_origin(rect, &m, dpi) } else { rect };
                    if let Some(layout) = gfx.text_layout(tokens, *role, text, *align, (rect.w, rect.h), wrap) {
                        brush.SetColor(&color(*col));
                        rt.DrawTextLayout(
                            vec2((rect.x, rect.y)),
                            &layout,
                            &brush,
                            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP,
                        );
                    }
                    if let Some(local) = scaled {
                        rt.SetTransform(&(local * base));
                    }
                }
                Cmd::Bitmap { rect, bitmap } => {
                    if let Some(bmp) = res.bitmaps.get(&bitmap.key) {
                        rt.DrawBitmap(
                            bmp,
                            Some(&rectf(rect)),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    }
                }
                Cmd::BitmapRounded { rect, radius, bitmap } => {
                    if let Some(bb) = res.bitmap_brush(rt, bitmap.key, rect.w, rect.h) {
                        fill_local(gfx, rt, rect, *radius, smoothing, &bb.into());
                    }
                }
                Cmd::BitmapCover { rect, radius, bitmap } => {
                    if let Some(bb) = res.bitmap_brush_cover(rt, bitmap.key, rect.w, rect.h) {
                        fill_local(gfx, rt, rect, *radius, smoothing, &bb.into());
                    }
                }
                Cmd::Frost { rect, radius, fallback, fillet, live, pane } => {
                    let bb = pane.as_ref().and_then(|p| res.bitmap_brush_src(rt, p.bitmap.key, &p.src, rect.w, rect.h).inspect(|b| b.SetOpacity(p.alpha)));
                    let paint: ID2D1Brush = match bb {
                        Some(bb) => bb.into(),
                        None => {
                            brush.SetColor(&color(*fallback));
                            brush.cast()?
                        }
                    };
                    if let Some(corner) = fillet {
                        if let Ok(g) = fillet_geometry(&gfx.factory, rect.w, *corner) {
                            with_origin(rt, rect.x, rect.y, || rt.FillGeometry(&g, &paint, None));
                        }
                        continue;
                    }
                    // A live shape skips the per-size squircle path.
                    fill_local(gfx, rt, rect, *radius, if *live { 0.0 } else { smoothing }, &paint);
                }
                Cmd::BitmapLive { rect, src, slot, .. } => {
                    if let Some(lb) = res.live.get(slot) {
                        let src = match src {
                            Some(s) => match live_src(s, lb.width, lb.height) {
                                Some(s) => Some(rectf(&s)),
                                None => continue,
                            },
                            None => None,
                        };
                        rt.DrawBitmap(
                            &lb.bmp,
                            Some(&rectf(rect)),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            src.as_ref().map(|r| r as *const D2D_RECT_F),
                        );
                    }
                }
            }
        }
        for _ in 0..clips {
            rt.PopAxisAlignedClip();
        }
        rt.SetTransform(&base);
        rt.EndDraw(None, None)
    }
}

/// Apply Win11 dark frame and optional corner preference cleanly.
///
/// For frameless layered popups (`round == false`), also disables DWM show/hide transitions and
/// non-client border painting so `SW_HIDE` never leaves a phantom DWM fade or border behind.
pub fn apply_dwm_style(hwnd: HWND, round: bool) {
    let dark = BOOL(1);
    let pref = if round { DWMWCP_ROUND } else { DWMWCP_DONOTROUND };
    // SAFETY: attribute pointers reference locals of exact fixed size.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const pref).cast(),
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        if !round {
            let disable = BOOL(1);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED,
                (&raw const disable).cast(),
                std::mem::size_of::<BOOL>() as u32,
            );
            let none_border = DWMWA_COLOR_NONE;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&raw const none_border).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

unsafe fn family_exists(dwrite: &IDWriteFactory, name: PCWSTR) -> bool {
    let mut col: Option<IDWriteFontCollection> = None;
    if dwrite.GetSystemFontCollection(&mut col, false).is_ok() {
        if let Some(col) = col {
            let (mut idx, mut exists) = (0u32, BOOL(0));
            return col.FindFamilyName(name, &mut idx, &mut exists).is_ok() && exists.as_bool();
        }
    }
    false
}

unsafe fn pick_family_static(dwrite: &IDWriteFactory, names: &[&'static str]) -> &'static str {
    for &name in names {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        if family_exists(dwrite, PCWSTR(wide.as_ptr())) {
            return name;
        }
    }
    names.last().copied().unwrap_or("Segoe UI")
}

fn utf16_offset_to_char_idx(text: &str, u16_pos: usize) -> usize {
    let mut u16_count = 0usize;
    let mut chars = 0usize;
    for ch in text.chars() {
        let step = ch.len_utf16();
        if u16_count + step > u16_pos {
            break;
        }
        u16_count += step;
        chars += 1;
    }
    chars
}

/// Scale by `scale` about `(cx, cy)`, then translate by `(dx, dy)` (row-vector convention).
fn local_transform(cx: f32, cy: f32, scale: f32, dx: f32, dy: f32) -> Matrix3x2 {
    let s = if scale.is_finite() { scale } else { 1.0 };
    let (dx, dy) = (if dx.is_finite() { dx } else { 0.0 }, if dy.is_finite() { dy } else { 0.0 });
    Matrix3x2::translation(-cx, -cy) * Matrix3x2::scale(s, s) * Matrix3x2::translation(cx + dx, cy + dy)
}

fn apply(m: &Matrix3x2, (x, y): (f32, f32)) -> (f32, f32) {
    (x * m.M11 + y * m.M21 + m.M31, x * m.M12 + y * m.M22 + m.M32)
}

/// Axis-aligned bounds of `r` mapped through `m`.
fn map_rect(r: &Rect, m: &Matrix3x2) -> Rect {
    let pts = [(r.x, r.y), (r.right(), r.y), (r.x, r.bottom()), (r.right(), r.bottom())].map(|p| apply(m, p));
    let (x0, y0) = pts.iter().fold((f32::INFINITY, f32::INFINITY), |a, p| (a.0.min(p.0), a.1.min(p.1)));
    let (x1, y1) = pts.iter().fold((f32::NEG_INFINITY, f32::NEG_INFINITY), |a, p| (a.0.max(p.0), a.1.max(p.1)));
    Rect::new(x0, y0, x1 - x0, y1 - y0)
}

/// `r` at its own size, placed where `m` maps its alignment anchor (left / centre / right edge,
/// vertical centre).
fn unscaled_text_box(r: &Rect, m: &Matrix3x2, align: Align) -> Rect {
    let mapped = map_rect(r, m);
    let x = match align {
        Align::Left => mapped.x,
        Align::Center => mapped.x + (mapped.w - r.w) * 0.5,
        Align::Right => mapped.right() - r.w,
    };
    Rect::new(x, mapped.y + (mapped.h - r.h) * 0.5, r.w, r.h)
}

/// Moves `r` so its origin lands on a whole device pixel under `m` at `dpi`, and rounds its size
/// to whole device pixels, keeping icon-font glyphs crisp wherever they are drawn.
fn snap_origin(r: Rect, m: &Matrix3x2, dpi: f32) -> Rect {
    let k = dpi.max(1.0) / 96.0;
    let (sx, sy) = (m.M11 * k, m.M22 * k);
    if sx.abs() < 1e-3 || sy.abs() < 1e-3 || m.M12 != 0.0 || m.M21 != 0.0 {
        return r;
    }
    let (ox, oy) = apply(m, (r.x, r.y));
    let (ox, oy) = (ox * k, oy * k);
    let snap = |v: f32, s: f32| (v * s).round() / s;
    Rect::new(r.x + (ox.round() - ox) / sx, r.y + (oy.round() - oy) / sy, snap(r.w, sx.abs()), snap(r.h, sy.abs()))
}

/// Runs `draw` with `(x, y)` as the local origin, on top of whatever transform is active.
unsafe fn with_origin(rt: &ID2D1RenderTarget, x: f32, y: f32, draw: impl FnOnce()) {
    let mut prev = Matrix3x2::identity();
    rt.GetTransform(&mut prev);
    rt.SetTransform(&(Matrix3x2::translation(x, y) * prev));
    draw();
    rt.SetTransform(&prev);
}

/// Fills a rect, rounded rect or squircle with a brush in target coordinates.
unsafe fn fill_shape(
    gfx: &Gfx,
    rt: &ID2D1RenderTarget,
    rect: &Rect,
    radius: f32,
    smoothing: f32,
    brush: &ID2D1SolidColorBrush,
) {
    let r = rect.clamped_radius(radius);
    if r <= 0.0 {
        rt.FillRectangle(&rectf(rect), brush);
    } else if let Some(g) = gfx.squircle(rect.w, rect.h, r, smoothing) {
        with_origin(rt, rect.x, rect.y, || rt.FillGeometry(&g, brush, None));
    } else {
        rt.FillRoundedRectangle(&rounded(rect, r), brush);
    }
}

/// Like [`fill_shape`], for brushes defined in the shape's local space.
unsafe fn fill_local(
    gfx: &Gfx,
    rt: &ID2D1RenderTarget,
    rect: &Rect,
    radius: f32,
    smoothing: f32,
    brush: &ID2D1Brush,
) {
    let local = Rect::new(0.0, 0.0, rect.w, rect.h);
    let r = local.clamped_radius(radius);
    with_origin(rt, rect.x, rect.y, || {
        if r <= 0.0 {
            rt.FillRectangle(&rectf(&local), brush);
        } else if let Some(g) = gfx.squircle(rect.w, rect.h, r, smoothing) {
            rt.FillGeometry(&g, brush, None);
        } else {
            rt.FillRoundedRectangle(&rounded(&local, r), brush);
        }
    });
}

/// Strokes just inside `rect` with a whole number of device pixels, concentric with its fill.
unsafe fn stroke_shape(
    gfx: &Gfx,
    rt: &ID2D1RenderTarget,
    rect: &Rect,
    radius: f32,
    smoothing: f32,
    width: f32,
    brush: &ID2D1SolidColorBrush,
) {
    let (mut dpi, mut dpi_y) = (96.0, 96.0);
    rt.GetDpi(&mut dpi, &mut dpi_y);
    let (wd, line, r) = stroke_layout(rect, radius, width, dpi);
    if r <= 0.0 {
        rt.DrawRectangle(&rectf(&line), brush, wd, None);
    } else if let Some(g) = gfx.squircle_outline(line.w, line.h, r, smoothing, wd) {
        with_origin(rt, line.x, line.y, || rt.FillGeometry(&g, brush, None));
    } else if let Some(g) = gfx.squircle(line.w, line.h, r, smoothing) {
        with_origin(rt, line.x, line.y, || rt.DrawGeometry(&g, brush, wd, None));
    } else {
        rt.DrawRoundedRectangle(&rounded(&line, r), brush, wd, None);
    }
}

/// Strokes the centre line `line` (from [`stroke_layout`]) with a brush defined in `line`'s local
/// space (origin at its top-left), concentric with the fill like [`stroke_shape`].
unsafe fn stroke_line_local(
    gfx: &Gfx,
    rt: &ID2D1RenderTarget,
    line: &Rect,
    r: f32,
    smoothing: f32,
    wd: f32,
    brush: &ID2D1Brush,
) {
    let local = Rect::new(0.0, 0.0, line.w, line.h);
    with_origin(rt, line.x, line.y, || {
        if r <= 0.0 {
            rt.DrawRectangle(&rectf(&local), brush, wd, None);
        } else if let Some(g) = gfx.squircle_outline(line.w, line.h, r, smoothing, wd) {
            rt.FillGeometry(&g, brush, None);
        } else if let Some(g) = gfx.squircle(line.w, line.h, r, smoothing) {
            rt.DrawGeometry(&g, brush, wd, None);
        } else {
            rt.DrawRoundedRectangle(&rounded(&local, r), brush, wd, None);
        }
    });
}

/// Gradient axis `(start, end)` of a `w x h` box rotated by `angle_deg` (0 = left to right,
/// 90 = top to bottom) about its centre, long enough that the first and last stops land on the
/// box's extreme corners.
pub(crate) fn grad_axis(w: f32, h: f32, angle_deg: f32) -> ((f32, f32), (f32, f32)) {
    let t = if angle_deg.is_finite() { angle_deg.to_radians() } else { 0.0 };
    let (sin, cos) = t.sin_cos();
    let (cx, cy) = (w * 0.5, h * 0.5);
    let half = (cx * cos.abs() + cy * sin.abs()).max(0.5);
    ((cx - cos * half, cy - sin * half), (cx + cos * half, cy + sin * half))
}

/// [`Grad4Key`] and brush opacity of 4 stops: positions clamped to `[0, 1]` (non-finite ones
/// spread evenly), colors with alpha re-scaled so the strongest stop is opaque. `None` when
/// every stop is transparent.
fn grad4_key(stops: &[(f32, u32); 4]) -> Option<(Grad4Key, f32)> {
    let max_a = stops.iter().map(|(_, c)| c & 0xFF).max().unwrap_or(0);
    if max_a == 0 {
        return None;
    }
    let mut key = [0u32; 8];
    for (i, (pos, col)) in stops.iter().enumerate() {
        let p = if pos.is_finite() { pos.clamp(0.0, 1.0) } else { i as f32 / 3.0 };
        key[i] = p.to_bits();
        let a = ((col & 0xFF) * 255 + max_a / 2) / max_a;
        key[4 + i] = (col & 0xFFFF_FF00) | a.min(255);
    }
    Some((key, max_a as f32 / 255.0))
}

/// `src` (bitmap pixels) clamped to a `w x h` bitmap; `None` when nothing is left.
fn live_src(src: &Rect, w: u32, h: u32) -> Option<Rect> {
    if !(src.x.is_finite() && src.y.is_finite() && src.w.is_finite() && src.h.is_finite()) {
        return None;
    }
    src.intersect(&Rect::new(0.0, 0.0, w as f32, h as f32))
}

/// Device-pixel snapped stroke width, its centre-line rect and concentric radius.
fn stroke_layout(rect: &Rect, radius: f32, width: f32, dpi: f32) -> (f32, Rect, f32) {
    let px = 96.0 / dpi.max(1.0);
    let wd = (width / px).round().max(1.0) * px;
    let r = (rect.clamped_radius(radius) - wd * 0.5).max(0.0);
    (wd, rect.inset(wd * 0.5, wd * 0.5), r)
}

/// Quantized squircle parameters. Geometry is built from the key, never from the raw inputs, so
/// equal keys always mean equal outlines.
#[derive(Debug, Hash, Eq, PartialEq, Clone, Copy)]
struct SquircleKey {
    w: u32,
    h: u32,
    r: u32,
    /// Smoothing in percent.
    s: u8,
}

impl SquircleKey {
    fn new(w: f32, h: f32, r: f32, smoothing: f32) -> Option<Self> {
        if !(r >= SQUIRCLE_MIN_R && w.is_finite() && h.is_finite() && smoothing.is_finite()) {
            return None;
        }
        let xi = smoothing.min(0.5 * w.min(h) / r - 1.0).clamp(0.0, MAX_SMOOTHING);
        if xi < MIN_SMOOTHING {
            return None;
        }
        let q = |v: f32| (v * SQUIRCLE_QUANT).round() as u32;
        Some(Self { w: q(w), h: q(h), r: q(r), s: (xi * 100.0).round() as u8 })
    }

    /// `(w, h, r, smoothing)`, with the smoothing budget re-applied after rounding.
    fn dequantize(self) -> (f32, f32, f32, f32) {
        let [w, h, r] = [self.w, self.h, self.r].map(|v| v as f32 / SQUIRCLE_QUANT);
        let xi = (f32::from(self.s) / 100.0).min(0.5 * w.min(h) / r - 1.0);
        (w, h, r, xi.max(MIN_SMOOTHING))
    }
}

/// A squircle stroke outline: shape plus stroke width in `1 / SQUIRCLE_QUANT` DIPs.
#[derive(Debug, Hash, Eq, PartialEq, Clone, Copy)]
struct OutlineKey {
    shape: SquircleKey,
    width: u32,
}

type SquircleCache = GenCache<SquircleKey>;

/// Entries per text layout cache generation (two generations are kept).
const LAYOUT_GENERATION: usize = 256;
/// Box size marking a measure entry (unbounded single line).
const MEASURE_BOX: u32 = u32::MAX;

/// One shaped layout; the key fields are kept to reject hash collisions.
struct LayoutEntry {
    format: FormatKey,
    text: Box<str>,
    align: Align,
    /// Box size in `1 / SQUIRCLE_QUANT` DIPs ([`MEASURE_BOX`] for measure entries).
    w: u32,
    h: u32,
    layout: IDWriteTextLayout,
    /// Advance width of measure entries.
    width: f32,
}

/// Two-generation text layout cache (same scheme as [`GenCache`]), keyed by a `u64` hash of
/// `(format, text, align, w, h)` so lookups never build an owned key.
#[derive(Default)]
struct LayoutCache {
    hot: HashMap<u64, LayoutEntry>,
    cold: HashMap<u64, LayoutEntry>,
}

impl LayoutCache {
    fn hash(format: &FormatKey, text: &str, align: Align, w: u32, h: u32) -> u64 {
        let mut st = DefaultHasher::new();
        format.hash(&mut st);
        text.hash(&mut st);
        align.hash(&mut st);
        w.hash(&mut st);
        h.hash(&mut st);
        st.finish()
    }

    fn get(&mut self, hash: u64, format: &FormatKey, text: &str, align: Align, (w, h): (u32, u32)) -> Option<(IDWriteTextLayout, f32)> {
        let same = |e: &LayoutEntry| e.w == w && e.h == h && e.align == align && *e.text == *text && e.format == *format;
        if let Some(e) = self.hot.get(&hash).filter(|e| same(e)) {
            return Some((e.layout.clone(), e.width));
        }
        if !self.cold.get(&hash).is_some_and(same) {
            return None;
        }
        let e = self.cold.remove(&hash)?;
        let hit = (e.layout.clone(), e.width);
        self.insert(hash, e);
        Some(hit)
    }

    fn insert(&mut self, hash: u64, entry: LayoutEntry) {
        if self.hot.len() >= LAYOUT_GENERATION && !self.hot.contains_key(&hash) {
            self.cold = std::mem::take(&mut self.hot);
        }
        self.hot.insert(hash, entry);
    }
}

/// Two-generation cache: a full hot set becomes the cold one, so nothing drawn recently is ever
/// rebuilt mid-frame and at most two generations are alive.
struct GenCache<K> {
    hot: HashMap<K, ID2D1PathGeometry>,
    cold: HashMap<K, ID2D1PathGeometry>,
    #[cfg(test)]
    builds: usize,
}

impl<K> Default for GenCache<K> {
    fn default() -> Self {
        Self {
            hot: HashMap::new(),
            cold: HashMap::new(),
            #[cfg(test)]
            builds: 0,
        }
    }
}

impl<K: std::hash::Hash + Eq + Copy> GenCache<K> {
    fn get(&self, key: &K) -> Option<ID2D1PathGeometry> {
        self.hot.get(key).cloned()
    }

    fn get_or_build(&mut self, key: K, build: impl FnOnce() -> Option<ID2D1PathGeometry>) -> Option<ID2D1PathGeometry> {
        if let Some(g) = self.hot.get(&key) {
            return Some(g.clone());
        }
        let g = match self.cold.remove(&key) {
            Some(g) => g,
            None => {
                #[cfg(test)]
                {
                    self.builds += 1;
                }
                build()?
            }
        };
        if self.hot.len() >= SQUIRCLE_GENERATION {
            self.cold = std::mem::take(&mut self.hot);
        }
        self.hot.insert(key, g.clone());
        Some(g)
    }
}

type Pt = (f32, f32);

/// One corner in unit-radius deltas from its start point, entering along +x and leaving along +y.
/// Curvature is 0 where it meets the edges and exactly `1 / r` at both inner joints (G2).
fn squircle_corner(xi: f32) -> [[Pt; 3]; 3] {
    let alpha = std::f32::consts::FRAC_PI_4 * xi;
    let t = (alpha * 0.5).tan();
    let theta = std::f32::consts::FRAC_PI_2 - 2.0 * alpha;
    let (c, d) = (t * alpha.cos(), t * alpha.sin());
    let s = std::f32::consts::SQRT_2 * (std::f32::consts::FRAC_PI_4 - alpha).sin();
    let b = 1.5 * t * t / alpha.sin();
    let a = 1.0 + xi - s - c - d - b;
    let h = 4.0 / 3.0 * (theta * 0.25).tan();
    let (hc, hs) = (h * alpha.cos(), h * alpha.sin());
    let e1 = (a + b + c, d);
    let e2 = (e1.0 + s, e1.1 + s);
    [
        [(a, 0.0), (a + b, 0.0), e1],
        [(e1.0 + hc, e1.1 + hs), (e2.0 - hs, e2.1 - hc), e2],
        [(e2.0 + d, e2.1 + c), (e2.0 + d, e2.1 + b + c), (e2.0 + d, e2.1 + a + b + c)],
    ]
}

/// Closed clockwise outline: per corner the end of the straight edge leading into it and 3 cubics.
fn squircle_outline(w: f32, h: f32, r: f32, xi: f32) -> [(Pt, [[Pt; 3]; 3]); 4] {
    let p = (1.0 + xi) * r;
    let corner = squircle_corner(xi);
    let turns: [(Pt, fn(Pt) -> Pt); 4] = [
        ((w - p, 0.0), |(x, y)| (x, y)),
        ((w, h - p), |(x, y)| (-y, x)),
        ((p, h), |(x, y)| (-x, -y)),
        ((0.0, p), |(x, y)| (y, -x)),
    ];
    turns.map(|(start, turn)| {
        let place = |q: Pt| {
            let (x, y) = turn(q);
            (start.0 + x * r, start.1 + y * r)
        };
        (start, corner.map(|cubic| cubic.map(place)))
    })
}

/// The area between two edges meeting in `corner` of a square of side `r` and the smooth curve that
/// joins their far ends.
unsafe fn fillet_geometry(factory: &ID2D1Factory, r: f32, corner: Corner) -> Result<ID2D1PathGeometry> {
    // Tight curvature starts softly: a little fuller than a plain quarter turn.
    const PULL: f32 = 0.60;
    let place = |(x, y): Pt| {
        let (dx, dy) = corner.out();
        vec2((if dx > 0.0 { r - x } else { x }, if dy > 0.0 { r - y } else { y }))
    };
    let g = factory.CreatePathGeometry()?;
    let sink = g.Open()?;
    sink.BeginFigure(place((0.0, 0.0)), D2D1_FIGURE_BEGIN_FILLED);
    sink.AddLines(&[place((r, 0.0))]);
    let near = r * (1.0 - PULL);
    sink.AddBeziers(&[D2D1_BEZIER_SEGMENT { point1: place((near, 0.0)), point2: place((0.0, near)), point3: place((0.0, r)) }]);
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    Ok(g)
}

unsafe fn squircle_geometry(factory: &ID2D1Factory, key: SquircleKey) -> Result<ID2D1PathGeometry> {
    let (w, h, r, xi) = key.dequantize();
    let outline = squircle_outline(w, h, r, xi);
    let g = factory.CreatePathGeometry()?;
    let sink = g.Open()?;
    sink.BeginFigure(vec2(outline[3].1[2][2]), D2D1_FIGURE_BEGIN_FILLED);
    for (start, cubics) in outline {
        sink.AddLines(&[vec2(start)]);
        sink.AddBeziers(&cubics.map(|c| D2D1_BEZIER_SEGMENT {
            point1: vec2(c[0]),
            point2: vec2(c[1]),
            point3: vec2(c[2]),
        }));
    }
    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
    sink.Close()?;
    Ok(g)
}

unsafe fn path_geometry(factory: &ID2D1Factory, pts: &[(f32, f32)], closed: bool) -> Result<ID2D1Geometry> {
    let g = factory.CreatePathGeometry()?;
    let sink = g.Open()?;
    let (begin, end) = if closed {
        (D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED)
    } else {
        (D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN)
    };
    sink.BeginFigure(vec2(pts[0]), begin);
    let rest: Vec<Vector2> = pts[1..].iter().map(|p| vec2(*p)).collect();
    sink.AddLines(&rest);
    sink.EndFigure(end);
    sink.Close()?;
    g.cast()
}

fn vec2(p: (f32, f32)) -> Vector2 {
    Vector2 { X: p.0, Y: p.1 }
}

fn rectf(r: &Rect) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}

fn rounded(r: &Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    let rad = r.clamped_radius(radius);
    D2D1_ROUNDED_RECT {
        rect: rectf(r),
        radiusX: rad,
        radiusY: rad,
    }
}

pub fn color(rgba: u32) -> D2D1_COLOR_F {
    let (r, g, b, a) = ThemePalette::to_rgba_f32(rgba);
    D2D1_COLOR_F { r, g, b, a }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f32, b: f32, eps: f32) {
        assert!((a - b).abs() <= eps, "{a} != {b}");
    }

    /// Curvature of a cubic at its start or end.
    fn curvature(p: [Pt; 4], at_start: bool) -> f64 {
        let q = p.map(|(x, y)| (f64::from(x), f64::from(y)));
        let [a, b, c] = if at_start { [q[0], q[1], q[2]] } else { [q[3], q[2], q[1]] };
        let (u, v) = ((b.0 - a.0, b.1 - a.1), (c.0 - b.0, c.1 - b.1));
        (u.0 * v.1 - u.1 * v.0).abs() * 2.0 / 3.0 / u.0.hypot(u.1).powi(3)
    }

    #[test]
    fn corner_constants_match_the_g2_solution() {
        for (xi, a, b, c, d, s) in [
            (0.6, 0.649641, 0.190437, 0.213912, 0.108993, 0.437016),
            (0.25, 0.273906, 0.074585, 0.096599, 0.019215, 0.785695),
        ] {
            let k = squircle_corner(xi);
            near(k[0][0].0, a, 1e-5);
            near(k[0][1].0 - k[0][0].0, b, 1e-5);
            near(k[0][2].0 - k[0][1].0, c, 1e-5);
            near(k[0][2].1, d, 1e-5);
            near(k[1][2].0 - k[0][2].0, s, 1e-5);
            near(k[2][2].0, 1.0 + xi, 1e-5);
            near(k[2][2].1, 1.0 + xi, 1e-5);
        }
        let k = squircle_corner(0.6);
        near((k[1][0].0 - k[0][2].0).hypot(k[1][0].1 - k[0][2].1), 0.211179, 1e-5);
    }

    #[test]
    fn corners_are_g2_at_every_joint() {
        for xi in [0.25, 0.4, 0.6] {
            let [c1, c2, c3] = squircle_corner(xi);
            let first = [(0.0, 0.0), c1[0], c1[1], c1[2]];
            let mid = [c1[2], c2[0], c2[1], c2[2]];
            let last = [c2[2], c3[0], c3[1], c3[2]];
            assert!(curvature(first, true) < 1e-5 && curvature(last, false) < 1e-5);
            for k in [curvature(first, false), curvature(mid, true), curvature(mid, false), curvature(last, true)] {
                assert!((k - 1.0).abs() <= 0.01, "curvature {k} at xi {xi}");
            }
            // Tangents agree across both joints.
            let dir = |a: Pt, b: Pt| (b.1 - a.1).atan2(b.0 - a.0);
            near(dir(c1[1], c1[2]), dir(c1[2], c2[0]), 1e-4);
            near(dir(c2[1], c2[2]), dir(c2[2], c3[0]), 1e-4);
        }
    }

    #[test]
    fn outline_is_closed_and_fills_its_rect() {
        let gfx = Gfx::new().unwrap();
        for (w, h, r) in [(880.0, 640.0, 22.0), (648.0, 220.0, 12.0), (40.0, 40.0, 16.0), (20.0, 90.0, 8.0)] {
            let g = gfx.squircle(w, h, r, 0.6).unwrap();
            // SAFETY: live geometry.
            let (b, figures) = unsafe { (g.GetBounds(None).unwrap(), g.GetFigureCount().unwrap()) };
            for (got, want) in [(b.left, 0.0), (b.top, 0.0), (b.right, w), (b.bottom, h)] {
                near(got, want, 0.01);
            }
            assert_eq!(figures, 1);
            let (w, h, r, xi) = SquircleKey::new(w, h, r, 0.6).unwrap().dequantize();
            assert!((1.0 + xi) * r <= 0.5 * w.min(h) + 1e-3, "edges may not overlap");
        }
    }

    #[test]
    fn small_flat_or_invalid_corners_stay_rounded_rects() {
        assert!(SquircleKey::new(100.0, 100.0, SQUIRCLE_MIN_R - 0.1, 0.6).is_none());
        assert!(SquircleKey::new(100.0, 100.0, 12.0, 0.0).is_none());
        assert!(SquircleKey::new(24.0, 24.0, 12.0, 0.6).is_none(), "no room to smooth");
        assert!(SquircleKey::new(f32::NAN, 100.0, 12.0, 0.6).is_none());
        // The circle-free clamp always leaves room for some smoothing.
        let r = Rect::new(0.0, 0.0, 30.0, 30.0);
        assert!(SquircleKey::new(30.0, 30.0, r.clamped_radius(99.0), 0.6).is_some_and(|k| k.s >= 25));
    }

    #[test]
    fn scaled_text_keeps_its_size_at_the_mapped_anchor() {
        let m = local_transform(100.0, 50.0, 0.5, 4.0, 2.0);
        let r = Rect::new(20.0, 40.0, 60.0, 20.0);
        let mapped = map_rect(&r, &m);
        let left = unscaled_text_box(&r, &m, Align::Left);
        assert_eq!((left.w, left.h), (r.w, r.h));
        assert_eq!(left.x, mapped.x);
        assert!((left.y + left.h * 0.5 - (mapped.y + mapped.h * 0.5)).abs() < 1e-4);
        assert!((unscaled_text_box(&r, &m, Align::Right).right() - mapped.right()).abs() < 1e-4);
        let c = unscaled_text_box(&r, &m, Align::Center);
        assert!((c.x + c.w * 0.5 - (mapped.x + mapped.w * 0.5)).abs() < 1e-4);
    }

    #[test]
    fn local_transforms_scale_about_centre_then_move() {
        let m = local_transform(50.0, 20.0, 0.5, 3.0, -1.0);
        let (x, y) = apply(&m, (10.0, 10.0));
        near(x, 33.0, 1e-4);
        near(y, 14.0, 1e-4);
        let (x, y) = apply(&m, (50.0, 20.0));
        near(x, 53.0, 1e-4);
        near(y, 19.0, 1e-4);
        assert_eq!(local_transform(0.0, 0.0, f32::NAN, f32::NAN, 0.0), Matrix3x2::identity());
        let r = map_rect(&Rect::new(0.0, 0.0, 100.0, 40.0), &m);
        for (got, want) in [(r.x, 28.0), (r.y, 9.0), (r.w, 50.0), (r.h, 20.0)] {
            near(got, want, 1e-4);
        }
    }

    #[test]
    fn icon_origins_snap_to_device_pixels() {
        for (dpi, m) in [
            (96.0, Matrix3x2::identity()),
            (144.0, Matrix3x2::translation(0.3, 0.7)),
            (120.0, local_transform(40.0, 40.0, 0.975, 0.0, -1.0)),
        ] {
            let r = snap_origin(Rect::new(10.37, 4.61, 23.3, 17.9), &m, dpi);
            let k = dpi / 96.0;
            let (ox, oy) = apply(&m, (r.x, r.y));
            near((ox * k).fract().abs().min(1.0 - (ox * k).fract().abs()), 0.0, 1e-3);
            near((oy * k).fract().abs().min(1.0 - (oy * k).fract().abs()), 0.0, 1e-3);
            assert!((r.x - 10.37).abs() < 1.0 && (r.w - 23.3).abs() < 1.0);
        }
    }

    #[test]
    fn strokes_are_pixel_snapped_and_concentric() {
        let rect = Rect::new(10.0, 20.0, 200.0, 100.0);
        for (width, dpi, want) in [(1.0, 96.0, 1.0), (0.3, 96.0, 1.0), (1.0, 144.0, 4.0 / 3.0), (1.5, 192.0, 1.5)] {
            let (wd, line, r) = stroke_layout(&rect, 12.0, width, dpi);
            near(wd, want, 1e-4);
            near(line.x, rect.x + wd * 0.5, 1e-4);
            near(line.right(), rect.right() - wd * 0.5, 1e-4);
            near(r, 12.0 - wd * 0.5, 1e-4);
        }
        assert_eq!(stroke_layout(&rect, 0.0, 2.0, 96.0).2, 0.0);
    }

    #[test]
    fn measure_is_cached_interned_and_matches_a_fresh_layout() {
        let gfx = Gfx::new().unwrap();
        let tokens = DesignTokens::from_config(&aether_types::Config::default());
        let w = gfx.measure(&tokens, "Wi-Fi 42%", FontRole::Body);
        assert!(w > 10.0);
        assert_eq!(gfx.measure(&tokens, "Wi-Fi 42%", FontRole::Body), w);
        assert!(gfx.measure(&tokens, "Wi-Fi 42% ", FontRole::Body) > w, "trailing whitespace counts");
        assert!(gfx.measure(&tokens, "Wi-Fi 42%", FontRole::Title) > w);
        assert_eq!(gfx.measure(&tokens, "", FontRole::Body), 0.0);
        // Equal families share one interned string across roles.
        let (a, b) = (
            gfx.format_key(&tokens, FontRole::Body, "x", false).0,
            gfx.format_key(&tokens, FontRole::Small, "x", false).0,
        );
        assert!(Arc::ptr_eq(&a.family, &b.family));
        // Draw layouts and measures of the same text are separate entries.
        assert!(gfx.text_layout(&tokens, FontRole::Body, "Wi-Fi 42%", Align::Left, (100.0, 20.0), false).is_some());
        assert_eq!(gfx.layouts.lock().hot.len(), 5);
        // Bounded like the other caches.
        for i in 0..(3 * LAYOUT_GENERATION) {
            gfx.measure(&tokens, &format!("{i}"), FontRole::Body);
        }
        let c = gfx.layouts.lock();
        assert!(c.hot.len() + c.cold.len() <= 2 * LAYOUT_GENERATION);
    }

    #[test]
    fn squircle_cache_is_bounded_and_repeated_frames_build_nothing() {
        let gfx = Gfx::new().unwrap();
        for i in 0..10_000 {
            assert!(gfx.squircle(100.0 + i as f32, 60.0, 12.0, 0.6).is_some());
            let c = gfx.squircles.lock();
            assert!(c.hot.len() + c.cold.len() <= 2 * SQUIRCLE_GENERATION);
        }
        let frame = || {
            for i in 0..100 {
                gfx.squircle(50.0 + i as f32, 60.0, 12.0, 0.6);
            }
        };
        frame();
        let before = gfx.squircles.lock().builds;
        for _ in 0..5 {
            frame();
        }
        // Equal-sized shapes share one entry wherever they are drawn.
        gfx.squircle(51.0, 60.0, 12.0, 0.6);
        assert_eq!(gfx.squircles.lock().builds, before);
    }
}
