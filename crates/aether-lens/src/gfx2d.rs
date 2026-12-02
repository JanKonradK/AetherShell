//! Zero-GPU-driver GDI 32bpp drawing primitives for AetherLens: a precomputed dimmed/clear
//! backdrop, memcpy-only dirty-rect composition, clipped blending, anti-aliased squircles
//! (superellipse corners, never arcs or circles) and a cached font set.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HWND, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateRectRgn, DeleteDC,
    DeleteObject, DrawTextW, GetDC, GetRegionData, GetTextExtentPoint32W, GetTextFaceW,
    GetUpdateRgn, ReleaseDC, SelectClipRgn, SelectObject, SetBkMode, SetTextColor, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FF_SWISS, FW_NORMAL, FW_SEMIBOLD, HBITMAP, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, RGNDATA, RGNDATAHEADER, SRCCOPY, TRANSPARENT,
};

use crate::gesture::SelRect;

/// Maps an 8-bit alpha onto `0..=256` so that 255 is fully opaque in `>> 8` blends.
#[inline(always)]
fn alpha256(a: u8) -> u32 {
    a as u32 + (a as u32 >> 7)
}

/// Branch-free packed blend of `p` towards the pre-split source (`src & 0xFF00FF`,
/// `src & 0xFF00`) by `a/256`: two multiplies per pixel, auto-vectorises.
#[inline(always)]
fn blend_packed(p: u32, src_rb: u32, src_g: u32, a: u32) -> u32 {
    let ia = 256 - a;
    let rb = (((p & 0x00FF_00FF) * ia + src_rb * a) >> 8) & 0x00FF_00FF;
    let g = (((p & 0x0000_FF00) * ia + src_g * a) >> 8) & 0x0000_FF00;
    0xFF00_0000 | rb | g
}

/// Frozen screen pixels precomposed once: `clear` (the capture) and `dim` (capture under the
/// scrim). Every frame afterwards is pure `memcpy` from these two planes.
pub struct Backdrop {
    pub clear: Vec<u32>,
    pub dim: Vec<u32>,
    pub w: i32,
    pub h: i32,
}

impl Backdrop {
    /// Takes ownership of the `0xFFRRGGBB` capture (no copy) and builds the dimmed plane:
    /// `dim = blend(src, scrim_rgb, scrim_alpha)`.
    pub fn new(px: Vec<u32>, w: i32, h: i32, scrim_rgb: u32, scrim_alpha: u8) -> Self {
        let a = alpha256(scrim_alpha);
        let (srb, sg) = (scrim_rgb & 0x00FF_00FF, scrim_rgb & 0x0000_FF00);
        let dim = px.iter().map(|&p| blend_packed(p, srb, sg, a)).collect();
        Self { clear: px, dim, w, h }
    }

    /// The clear capture as top-down BGRA bytes (crop, OCR, clipboard).
    pub fn bgra_bytes(&self) -> &[u8] {
        crate::capture::as_bgra_bytes(&self.clear)
    }
}

/// Clamp a corner radius to the AetherShell invariant `radius <= 0.4 * min(w, h)`.
pub fn clamp_radius(radius: f32, w: i32, h: i32) -> f32 {
    radius.max(0.0).min(0.4 * w.min(h).max(0) as f32)
}

thread_local! {
    static CORNER_LUTS: RefCell<HashMap<u32, Rc<Vec<u8>>>> = RefCell::new(HashMap::new());
}

/// Coverage (0..=255) of the top-left `n×n` corner box of a superellipse corner
/// `|u|^4 + |v|^4 <= r^4` centred at `(r, r)`, sampled 4×4 per pixel. Cached per radius.
fn corner_lut(rad: f32) -> Rc<Vec<u8>> {
    CORNER_LUTS.with(|cell| {
        cell.borrow_mut()
            .entry(rad.to_bits())
            .or_insert_with(|| {
                let n = rad.ceil() as i32;
                let r4 = rad.powi(4);
                let mut lut = Vec::with_capacity((n * n) as usize);
                for j in 0..n {
                    for i in 0..n {
                        let mut hits = 0u32;
                        for sy in 0..4 {
                            for sx in 0..4 {
                                let u = (rad - (i as f32 + (sx as f32 + 0.5) / 4.0)).max(0.0);
                                let v = (rad - (j as f32 + (sy as f32 + 0.5) / 4.0)).max(0.0);
                                hits += u32::from(u.powi(4) + v.powi(4) <= r4);
                            }
                        }
                        lut.push(((hits * 255 + 8) / 16) as u8);
                    }
                }
                Rc::new(lut)
            })
            .clone()
    })
}

/// A rectangle with superellipse (n=4) corners; coverage lookups are table driven.
pub struct Squircle {
    r: SelRect,
    n: i32,
    lut: Rc<Vec<u8>>,
}

impl Squircle {
    pub fn new(r: SelRect, radius: f32) -> Self {
        let rad = clamp_radius(radius, r.w, r.h);
        if rad < 0.5 || r.is_empty() {
            return Self { r, n: 0, lut: Rc::new(Vec::new()) };
        }
        let lut = corner_lut(rad);
        Self { r, n: rad.ceil() as i32, lut }
    }

    /// Pixel coverage `0..=255`.
    #[inline]
    pub fn cov(&self, x: i32, y: i32) -> u32 {
        let r = self.r;
        if !r.contains(x, y) {
            return 0;
        }
        let n = self.n;
        let i = if x < r.x + n {
            x - r.x
        } else if x >= r.right() - n {
            r.right() - 1 - x
        } else {
            return 255;
        };
        let j = if y < r.y + n {
            y - r.y
        } else if y >= r.bottom() - n {
            r.bottom() - 1 - y
        } else {
            return 255;
        };
        self.lut[(j * n + i) as usize] as u32
    }

    /// Whether row `y` passes through a corner box.
    #[inline]
    fn corner_row(&self, y: i32) -> bool {
        y < self.r.y + self.n || y >= self.r.bottom() - self.n
    }
}

/// Offscreen 32-bit back-buffer (`0xAARRGGBB` u32 pixels, top-down DIB section).
pub struct FrameBuf {
    pub hdc: HDC,
    hbmp: HBITMAP,
    prev: HGDIOBJ,
    pub w: i32,
    pub h: i32,
    pixels: *mut u32,
    /// Every fill, blend and text call is intersected with this rectangle.
    pub clip: SelRect,
}

impl FrameBuf {
    pub fn new(w: i32, h: i32) -> Result<Self, String> {
        let w = w.max(1);
        let h = h.max(1);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: the DC and DIB section are owned by the returned value and freed in Drop.
        unsafe {
            let screen = GetDC(None);
            let hdc = CreateCompatibleDC(Some(screen));
            let _ = ReleaseDC(None, screen);
            if hdc.is_invalid() {
                return Err("CreateCompatibleDC failed".into());
            }
            let mut bits = std::ptr::null_mut();
            let hbmp = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).map_err(|e| {
                let _ = DeleteDC(hdc);
                format!("CreateDIBSection: {e}")
            })?;
            let prev = SelectObject(hdc, hbmp.into());
            let _ = SetBkMode(hdc, TRANSPARENT);
            Ok(Self { hdc, hbmp, prev, w, h, pixels: bits as *mut u32, clip: SelRect { x: 0, y: 0, w, h } })
        }
    }

    pub fn bounds(&self) -> SelRect {
        SelRect { x: 0, y: 0, w: self.w, h: self.h }
    }

    #[inline]
    fn buf_mut(&mut self) -> &mut [u32] {
        // SAFETY: `pixels` stays valid for `w * h` u32s until Drop releases `hbmp`.
        unsafe { std::slice::from_raw_parts_mut(self.pixels, (self.w as usize) * (self.h as usize)) }
    }

    /// Read-only pixel view (tests and benches).
    #[cfg(test)]
    pub fn pixels(&self) -> &[u32] {
        // SAFETY: as in `buf_mut`.
        unsafe { std::slice::from_raw_parts(self.pixels, (self.w as usize) * (self.h as usize)) }
    }

    /// Restrict all drawing (including GDI text) to `r ∩ bounds`.
    pub fn set_clip(&mut self, r: SelRect) {
        self.clip = r.intersect(self.bounds()).unwrap_or(SelRect::EMPTY);
        let c = self.clip;
        // SAFETY: the region is copied by SelectClipRgn and deleted right after.
        unsafe {
            let rgn = CreateRectRgn(c.x, c.y, c.right(), c.bottom());
            let _ = SelectClipRgn(self.hdc, Some(rgn));
            let _ = DeleteObject(rgn.into());
        }
    }

    /// Paint `dirty` from the backdrop: `dim` outside `cut`, `clear` inside. memcpy only.
    pub fn compose(&mut self, bd: &Backdrop, dirty: SelRect, cut: Option<SelRect>) {
        if bd.w != self.w || bd.h != self.h {
            return;
        }
        let Some(d) = dirty.intersect(self.bounds()) else { return };
        let c = cut.and_then(|c| c.intersect(d));
        let stride = self.w as usize;
        let buf = self.buf_mut();
        for y in d.y..d.bottom() {
            let row = y as usize * stride;
            let (a, b) = (row + d.x as usize, row + d.right() as usize);
            match c.filter(|c| y >= c.y && y < c.bottom()) {
                Some(c) => {
                    let (ca, cb) = (row + c.x as usize, row + c.right() as usize);
                    buf[a..ca].copy_from_slice(&bd.dim[a..ca]);
                    buf[ca..cb].copy_from_slice(&bd.clear[ca..cb]);
                    buf[cb..b].copy_from_slice(&bd.dim[cb..b]);
                }
                None => buf[a..b].copy_from_slice(&bd.dim[a..b]),
            }
        }
    }

    /// Soften the cut-out's corners into a squircle: pixels outside the curve fade back to `dim`.
    pub fn round_cut(&mut self, bd: &Backdrop, cut: SelRect, radius: f32) {
        let sq = Squircle::new(cut, radius);
        if sq.n == 0 || bd.w != self.w || bd.h != self.h {
            return;
        }
        let n = sq.n;
        let clip = self.clip;
        let stride = self.w as usize;
        let corners = [
            SelRect { x: cut.x, y: cut.y, w: n, h: n },
            SelRect { x: cut.right() - n, y: cut.y, w: n, h: n },
            SelRect { x: cut.x, y: cut.bottom() - n, w: n, h: n },
            SelRect { x: cut.right() - n, y: cut.bottom() - n, w: n, h: n },
        ];
        let buf = self.buf_mut();
        for box_ in corners {
            let Some(area) = box_.intersect(clip) else { continue };
            for y in area.y..area.bottom() {
                for x in area.x..area.right() {
                    let cov = sq.cov(x, y);
                    if cov < 255 {
                        let i = y as usize * stride + x as usize;
                        let clr = bd.clear[i];
                        buf[i] = blend_packed(bd.dim[i], clr & 0x00FF_00FF, clr & 0x0000_FF00, cov + (cov >> 7));
                    }
                }
            }
        }
    }

    /// Lift brightness inside `r` by `amount/256` towards white (confirm pulse).
    pub fn lift_rect(&mut self, r: SelRect, amount: u8) {
        let Some(area) = r.intersect(self.clip) else { return };
        let a = amount as u32;
        let stride = self.w as usize;
        let buf = self.buf_mut();
        for y in area.y..area.bottom() {
            let row = y as usize * stride;
            for p in &mut buf[row + area.x as usize..row + area.right() as usize] {
                let inv = !*p;
                let rb = (((inv & 0x00FF_00FF) * a) >> 8) & 0x00FF_00FF;
                let g = (((inv & 0x0000_FF00) * a) >> 8) & 0x0000_FF00;
                *p = 0xFF00_0000 | ((*p & 0x00FF_FFFF) + rb + g);
            }
        }
    }

    /// memcpy `r` from a same-sized pixel plane (picker backdrop).
    pub fn blit_pixels(&mut self, src: &[u32], r: SelRect) {
        let Some(d) = r.intersect(self.bounds()) else { return };
        let stride = self.w as usize;
        if src.len() < stride * self.h as usize {
            return;
        }
        let buf = self.buf_mut();
        for y in d.y..d.bottom() {
            let (a, b) = (y as usize * stride + d.x as usize, y as usize * stride + d.right() as usize);
            buf[a..b].copy_from_slice(&src[a..b]);
        }
    }

    pub fn blend_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32, alpha: u8) {
        let Some(area) = (SelRect { x, y, w, h }).intersect(self.clip) else { return };
        let stride = self.w as usize;
        let buf = self.buf_mut();
        if alpha == 255 {
            for yy in area.y..area.bottom() {
                let row = yy as usize * stride;
                buf[row + area.x as usize..row + area.right() as usize].fill(0xFF00_0000 | rgb);
            }
            return;
        }
        let (srb, sg, a) = (rgb & 0x00FF_00FF, rgb & 0x0000_FF00, alpha256(alpha));
        for yy in area.y..area.bottom() {
            let row = yy as usize * stride;
            for p in &mut buf[row + area.x as usize..row + area.right() as usize] {
                *p = blend_packed(*p, srb, sg, a);
            }
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, rgb: u32) {
        self.blend_rect(x, y, w, h, rgb, 255);
    }

    pub fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, thick: i32, rgb: u32) {
        if w <= 0 || h <= 0 || thick <= 0 {
            return;
        }
        self.fill_rect(x, y, w, thick, rgb);
        self.fill_rect(x, y + h - thick, w, thick, rgb);
        self.fill_rect(x, y, thick, h, rgb);
        self.fill_rect(x + w - thick, y, thick, h, rgb);
    }

    /// Anti-aliased squircle fill; `radius` is clamped to `0.4 * min(w, h)`.
    pub fn fill_squircle(&mut self, r: SelRect, radius: f32, rgb: u32, alpha: u8) {
        let Some(area) = r.intersect(self.clip) else { return };
        let sq = Squircle::new(r, radius);
        let (srb, sg) = (rgb & 0x00FF_00FF, rgb & 0x0000_FF00);
        let stride = self.w as usize;
        let al = alpha as u32;
        let full = alpha256(alpha);
        let buf = self.buf_mut();
        for y in area.y..area.bottom() {
            let row = y as usize * stride;
            if !sq.corner_row(y) {
                for p in &mut buf[row + area.x as usize..row + area.right() as usize] {
                    *p = blend_packed(*p, srb, sg, full);
                }
                continue;
            }
            for x in area.x..area.right() {
                let a = (al * sq.cov(x, y) + 127) / 255;
                if a > 0 {
                    let p = &mut buf[row + x as usize];
                    *p = blend_packed(*p, srb, sg, a + (a >> 7));
                }
            }
        }
    }

    /// Anti-aliased squircle outline of `thick` px drawn inside `r`.
    pub fn stroke_squircle(&mut self, r: SelRect, radius: f32, thick: i32, rgb: u32, alpha: u8) {
        let Some(area) = r.intersect(self.clip) else { return };
        let rad = clamp_radius(radius, r.w, r.h);
        let outer = Squircle::new(r, rad);
        let inner = Squircle::new(r.inflate(-thick), rad - thick as f32);
        let band = thick + outer.n;
        let (srb, sg) = (rgb & 0x00FF_00FF, rgb & 0x0000_FF00);
        let al = alpha as u32;
        let stride = self.w as usize;
        let buf = self.buf_mut();
        let mut span = |y: i32, x0: i32, x1: i32| {
            let row = y as usize * stride;
            for x in x0.max(area.x)..x1.min(area.right()) {
                let cov = outer.cov(x, y).saturating_sub(inner.cov(x, y));
                let a = (al * cov + 127) / 255;
                if a > 0 {
                    let p = &mut buf[row + x as usize];
                    *p = blend_packed(*p, srb, sg, a + (a >> 7));
                }
            }
        };
        for y in area.y..area.bottom() {
            if y < r.y + band || y >= r.bottom() - band {
                span(y, r.x, r.right());
            } else {
                span(y, r.x, r.x + band);
                span(y, (r.right() - band).max(r.x + band), r.right());
            }
        }
    }

    /// Single-line text in the cached font; skipped entirely outside the clip.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(&mut self, fonts: &FontCache, r: SelRect, text: &str, rgb: u32, bold: bool, center: bool, size: i32) {
        if text.is_empty() || r.intersect(self.clip).is_none() {
            return;
        }
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let bgr = ((rgb & 0xFF) << 16) | (rgb & 0x0000_FF00) | ((rgb >> 16) & 0xFF);
        let mut rc = RECT { left: r.x, top: r.y, right: r.right(), bottom: r.bottom() };
        // SAFETY: the cached font outlives this call; the previous font is reselected.
        unsafe {
            let old = SelectObject(self.hdc, fonts.get(size, bold).into());
            let _ = SetTextColor(self.hdc, COLORREF(bgr));
            let fmt = DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS | if center { DT_CENTER } else { DT_LEFT };
            let _ = DrawTextW(self.hdc, &mut wide, &mut rc, fmt);
            let _ = SelectObject(self.hdc, old);
        }
    }

    /// Advance width of `text` in the cached font.
    pub fn text_width(&self, fonts: &FontCache, text: &str, size: i32, bold: bool) -> i32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE::default();
        // SAFETY: as in `draw_text`.
        unsafe {
            let old = SelectObject(self.hdc, fonts.get(size, bold).into());
            let _ = GetTextExtentPoint32W(self.hdc, &wide, &mut sz);
            let _ = SelectObject(self.hdc, old);
        }
        sz.cx
    }

    /// BitBlt only `r` to the window DC.
    pub fn present_rect(&self, dst_hdc: HDC, r: SelRect) {
        let Some(r) = r.intersect(self.bounds()) else { return };
        // SAFETY: both DCs are valid for the duration of the paint.
        unsafe {
            let _ = BitBlt(dst_hdc, r.x, r.y, r.w, r.h, Some(self.hdc), r.x, r.y, SRCCOPY);
        }
    }
}

impl Drop for FrameBuf {
    fn drop(&mut self) {
        // SAFETY: releases the objects created in `new`.
        unsafe {
            let _ = SelectObject(self.hdc, self.prev);
            let _ = DeleteObject(self.hbmp.into());
            let _ = DeleteDC(self.hdc);
        }
    }
}

/// Rectangles of the window's pending update region. Call before `BeginPaint` (which
/// validates the region); empty when unavailable, so callers fall back to `rcPaint`. More
/// than 24 rectangles collapse into their bounding box.
pub fn update_rects(hwnd: HWND) -> Vec<SelRect> {
    // SAFETY: the region is created and deleted here; the buffer is u32-aligned and sized by
    // the first GetRegionData call.
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        let mut out = Vec::new();
        if GetUpdateRgn(hwnd, rgn, false).0 > 1 {
            let size = GetRegionData(rgn, 0, None);
            if size as usize >= std::mem::size_of::<RGNDATAHEADER>() {
                let mut buf = vec![0u32; (size as usize).div_ceil(4)];
                if GetRegionData(rgn, size, Some(buf.as_mut_ptr().cast::<RGNDATA>())) == size {
                    let hdr = &*(buf.as_ptr().cast::<RGNDATAHEADER>());
                    let base = buf.as_ptr().cast::<u8>().add(hdr.dwSize as usize).cast::<RECT>();
                    let n = hdr.nCount as usize;
                    let fits = hdr.dwSize as usize + n * std::mem::size_of::<RECT>() <= size as usize;
                    let rects = if fits && n <= 24 { std::slice::from_raw_parts(base, n) } else { std::slice::from_ref(&hdr.rcBound) };
                    out.extend(rects.iter().map(rect_to_sel).filter(|r| !r.is_empty()));
                }
            }
        }
        let _ = DeleteObject(rgn.into());
        out
    }
}

pub fn rect_to_sel(r: &RECT) -> SelRect {
    SelRect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
}

/// `(px, bold) → HFONT` cache ("Segoe UI Variable Text", falling back to "Segoe UI").
pub struct FontCache {
    face: Vec<u16>,
    fonts: RefCell<HashMap<(i32, bool), HFONT>>,
}

impl Default for FontCache {
    fn default() -> Self {
        Self::new()
    }
}

impl FontCache {
    pub fn new() -> Self {
        const PREFERRED: &str = "Segoe UI Variable Text";
        let mut face = wide_z(PREFERRED);
        // SAFETY: temporary font and DC, both released before returning.
        unsafe {
            let font = create_font(&face, 12, false);
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let _ = ReleaseDC(None, screen);
            let old = SelectObject(dc, font.into());
            let mut got = [0u16; 64];
            let len = GetTextFaceW(dc, Some(&mut got)).max(0) as usize;
            let actual = String::from_utf16_lossy(&got[..len.min(got.len())]);
            let _ = SelectObject(dc, old);
            let _ = DeleteDC(dc);
            let _ = DeleteObject(font.into());
            if !actual.trim_end_matches('\0').eq_ignore_ascii_case(PREFERRED) {
                face = wide_z("Segoe UI");
            }
        }
        Self { face, fonts: RefCell::new(HashMap::new()) }
    }

    /// Font for `px` pixel height; created once, reused for the cache's lifetime.
    pub fn get(&self, px: i32, bold: bool) -> HFONT {
        let px = px.clamp(6, 200);
        *self.fonts.borrow_mut().entry((px, bold)).or_insert_with(|| create_font(&self.face, px, bold))
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.fonts.borrow().len()
    }
}

impl Drop for FontCache {
    fn drop(&mut self) {
        for (_, font) in self.fonts.borrow_mut().drain() {
            // SAFETY: fonts are owned by the cache and no longer selected anywhere.
            unsafe {
                let _ = DeleteObject(font.into());
            }
        }
    }
}

fn wide_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn create_font(face: &[u16], px: i32, bold: bool) -> HFONT {
    let weight = if bold { FW_SEMIBOLD.0 as i32 } else { FW_NORMAL.0 as i32 };
    // SAFETY: `face` is NUL-terminated and outlives the call.
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            PCWSTR(face.as_ptr()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rng(seed: &mut u32) -> u32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed
    }

    fn backdrop(w: i32, h: i32) -> Backdrop {
        let px = (0..w * h).map(|i| 0xFF00_0000 | (i as u32).wrapping_mul(2_654_435_761) & 0x00FF_FFFF).collect();
        Backdrop::new(px, w, h, 0x1A1B26, 0x8C)
    }

    #[test]
    fn packed_blend_matches_reference() {
        for (p, s, a) in [(0xFF10_2030u32, 0x00F0_E0D0u32, 0x8Cu8), (0xFFFF_FFFF, 0, 255), (0xFF00_0000, 0xFFFFFF, 0)] {
            let out = blend_packed(p, s & 0xFF00FF, s & 0xFF00, alpha256(a));
            for sh in [0, 8, 16] {
                let (d, sc) = (((p >> sh) & 0xFF) as i32, ((s >> sh) & 0xFF) as i32);
                let want = (d * (255 - a as i32) + sc * a as i32) / 255;
                assert!((((out >> sh) & 0xFF) as i32 - want).abs() <= 1, "{p:08X} {s:06X} {a}");
            }
            assert_eq!(out >> 24, 0xFF);
        }
    }

    #[test]
    fn compose_region_equals_full_compose() {
        let (w, h) = (64, 48);
        let bd = backdrop(w, h);
        let mut full = FrameBuf::new(w, h).unwrap();
        let mut part = FrameBuf::new(w, h).unwrap();
        let mut seed = 0xC0FF_EE11;
        for _ in 0..200 {
            let mut r = || (rng(&mut seed) % 80) as i32 - 8;
            let cut = SelRect { x: r(), y: r() % 48, w: r().abs(), h: r().abs() % 40 };
            full.compose(&bd, full.bounds(), Some(cut));
            part.blend_rect(0, 0, w, h, 0x123456, 255);
            // Random overlapping dirty rects (some off-screen) that together cover the frame.
            for _ in 0..6 {
                let d = SelRect { x: r(), y: r() % 48, w: r().abs(), h: r().abs() };
                part.compose(&bd, d, Some(cut));
                for y in 0..h {
                    for x in 0..w {
                        if d.contains(x, y) {
                            let i = (y * w + x) as usize;
                            assert_eq!(part.pixels()[i], full.pixels()[i], "dirty {d:?} cut {cut:?} at ({x},{y})");
                        }
                    }
                }
            }
            for band in 0..4 {
                part.compose(&bd, SelRect { x: 0, y: band * 12, w, h: 12 }, Some(cut));
            }
            assert!(part.pixels() == full.pixels(), "cut {cut:?}");
        }
        // Outside the cut is the dimmed plane, inside is the clear capture.
        full.compose(&bd, full.bounds(), Some(SelRect { x: 10, y: 10, w: 5, h: 5 }));
        assert_eq!(full.pixels()[0], bd.dim[0]);
        assert_eq!(full.pixels()[(12 * w + 12) as usize], bd.clear[(12 * w + 12) as usize]);
        assert_ne!(bd.dim[0], bd.clear[0]);
    }

    #[test]
    fn squircle_radius_clamped_and_no_full_round() {
        assert_eq!(clamp_radius(100.0, 20, 50), 8.0);
        assert_eq!(clamp_radius(6.0, 100, 100), 6.0);
        assert_eq!(clamp_radius(-3.0, 10, 10), 0.0);
        for (w, h, rad) in [(20, 20, 100.0f32), (60, 24, 8.0), (300, 200, 12.0), (5, 40, 9.0)] {
            let r = SelRect { x: 0, y: 0, w, h };
            let sq = Squircle::new(r, rad);
            assert!(sq.n as f32 <= (0.4 * w.min(h) as f32).ceil());
            // Straight runs exist on every side (never a full circle/ellipse), corners are cut.
            assert_eq!(sq.cov(w / 2, 0), 255);
            assert_eq!(sq.cov(0, h / 2), 255);
            assert_eq!(sq.cov(w - 1, h / 2), 255);
            assert_eq!(sq.cov(w / 2, h - 1), 255);
            if sq.n >= 6 {
                assert!(sq.cov(0, 0) < 128 && sq.cov(w - 1, h - 1) < 128, "{w}x{h}");
            }
            assert_eq!(sq.cov(w, 0), 0);
        }
        // Superellipse, not a circle: n=4 keeps more of the corner than a radius-r arc would.
        let sq = Squircle::new(SelRect { x: 0, y: 0, w: 100, h: 100 }, 20.0);
        let circle_cov = |x: f32, y: f32| ((20.0 - x).powi(2) + (20.0 - y).powi(2) <= 400.0) as u32 * 255;
        assert!(sq.cov(4, 4) > circle_cov(4.5, 4.5));

        let mut fb = FrameBuf::new(40, 30).unwrap();
        fb.fill_rect(0, 0, 40, 30, 0);
        fb.fill_squircle(SelRect { x: 5, y: 5, w: 30, h: 20 }, 50.0, 0xFFFFFF, 255);
        let px = |fb: &FrameBuf, x: i32, y: i32| fb.pixels()[(y * 40 + x) as usize] & 0xFF;
        assert_eq!((px(&fb, 20, 5), px(&fb, 20, 15), px(&fb, 4, 15)), (255, 255, 0));
        assert!(px(&fb, 5, 5) < 128);
        fb.fill_rect(0, 0, 40, 30, 0);
        fb.stroke_squircle(SelRect { x: 5, y: 5, w: 30, h: 20 }, 8.0, 2, 0xFFFFFF, 255);
        assert_eq!((px(&fb, 20, 5), px(&fb, 20, 6), px(&fb, 20, 7), px(&fb, 20, 15)), (255, 255, 0, 0));
        fb.set_clip(SelRect { x: 0, y: 0, w: 10, h: 30 });
        fb.fill_rect(0, 0, 40, 30, 0x0000FF);
        assert_eq!((px(&fb, 9, 1), px(&fb, 10, 1)), (255, 0));
    }

    #[test]
    fn font_cache_reuses_handles() {
        let fonts = FontCache::new();
        let a = fonts.get(13, false);
        assert!(!a.is_invalid());
        assert_eq!(fonts.get(13, false), a);
        assert_ne!(fonts.get(13, true), a);
        assert_ne!(fonts.get(11, false), a);
        assert_eq!(fonts.len(), 3);
        let fb = FrameBuf::new(8, 8).unwrap();
        let w1 = fb.text_width(&fonts, "Drag", 13, false);
        assert!(w1 > 0 && fb.text_width(&fonts, "Drag to search", 13, false) > w1);
        assert_eq!(fonts.len(), 3);
    }
}
