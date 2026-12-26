//! Window surface presenters sharing one `ID2D1RenderTarget` draw core.
//!
//! - [`OpaqueSurface`]: `ID2D1HwndRenderTarget` (software) for the Bar and Settings windows.
//! - [`RetainedSurface`]: opaque DIB section + `ID2D1DCRenderTarget` (`ALPHA_MODE_IGNORE`) that
//!   keeps the last frame, re-renders only dirty rects and is committed with `BitBlt` inside
//!   `WM_PAINT` (for `WS_EX_LAYERED + LWA_ALPHA` windows: never `UpdateLayeredWindow*`).
//! - [`LayeredSurface`]: top-down PBGRA DIB section + `ID2D1DCRenderTarget` +
//!   `UpdateLayeredWindowIndirect`, with single-rect dirty commits ([`Frame::dirty`]) and
//!   `hdcSrc = NULL` zero-copy position/alpha reveal transforms ([`LayeredSurface::transform`]).

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use aether_types::DesignTokens;
use windows::core::{Interface, Result, HRESULT};
use windows::Win32::Foundation::{GetLastError, COLORREF, D2DERR_RECREATE_TARGET, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetWindowLongPtrW, SetWindowLongPtrW, UpdateLayeredWindowIndirect, GWL_EXSTYLE, ULW_ALPHA,
    ULW_EX_NORESIZE, UPDATELAYEREDWINDOWINFO, UPDATE_LAYERED_WINDOW_FLAGS, WS_EX_LAYERED,
};

use crate::gfx::{render_cmds, Gfx, TargetResources};
use crate::scene::{Cmd, Rect};

/// Software `ID2D1HwndRenderTarget` presenter for opaque or whole-window alpha windows.
#[derive(Default)]
pub struct OpaqueSurface {
    rt: Option<ID2D1HwndRenderTarget>,
    res: TargetResources,
    dpi: f32,
    failures: u8,
}

impl OpaqueSurface {
    pub fn reset(&mut self) {
        self.rt = None;
        self.res.reset();
    }

    pub fn paint(&mut self, gfx: &Gfx, hwnd: HWND, dpi: u32, tokens: &DesignTokens, bg: u32, cmds: &[Cmd]) {
        let dpi = dpi.max(96) as f32;
        match self.try_paint(gfx, hwnd, dpi, tokens, bg, cmds) {
            Ok(()) => self.failures = 0,
            Err(e) => {
                self.reset();
                self.failures = self.failures.saturating_add(1);
                let limit = if e.code() == D2DERR_RECREATE_TARGET { 10 } else { 3 };
                if self.failures < limit {
                    // SAFETY: invalidates our own window for clean retry.
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
        }
    }

    fn try_paint(
        &mut self,
        gfx: &Gfx,
        hwnd: HWND,
        dpi: f32,
        tokens: &DesignTokens,
        bg: u32,
        cmds: &[Cmd],
    ) -> Result<()> {
        // SAFETY: `hwnd` is a live owned window and COM interfaces belong to `self`.
        unsafe {
            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc)?;
            let size = D2D_SIZE_U {
                width: (rc.right - rc.left).max(0) as u32,
                height: (rc.bottom - rc.top).max(0) as u32,
            };
            if size.width == 0 || size.height == 0 {
                return Ok(());
            }
            if self.rt.is_none() {
                let props = D2D1_RENDER_TARGET_PROPERTIES {
                    r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                    pixelFormat: D2D1_PIXEL_FORMAT {
                        format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        alphaMode: D2D1_ALPHA_MODE_IGNORE,
                    },
                    dpiX: dpi,
                    dpiY: dpi,
                    usage: D2D1_RENDER_TARGET_USAGE_NONE,
                    minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
                };
                let hprops = D2D1_HWND_RENDER_TARGET_PROPERTIES {
                    hwnd,
                    pixelSize: size,
                    presentOptions: D2D1_PRESENT_OPTIONS_IMMEDIATELY,
                };
                self.rt = Some(gfx.factory.CreateHwndRenderTarget(&props, &hprops)?);
                self.dpi = dpi;
            }
            let Some(rt) = self.rt.as_ref() else {
                return Ok(());
            };
            let cur = rt.GetPixelSize();
            if cur.width != size.width || cur.height != size.height {
                rt.Resize(&size)?;
            }
            if (self.dpi - dpi).abs() > 0.1 {
                rt.SetDpi(dpi, dpi);
                self.dpi = dpi;
            }
            let base_rt: ID2D1RenderTarget = rt.cast()?;
            render_cmds(gfx, &base_rt, &mut self.res, tokens, bg | 0xFF, cmds)
        }
    }
}

struct DibBuffer {
    mem_dc: HDC,
    hbmp: HBITMAP,
    prev_obj: HGDIOBJ,
    /// Top-down 32 bpp pixels (`w * h * 4` bytes), owned by `hbmp`.
    bits: *mut u8,
    w: i32,
    h: i32,
}

impl DibBuffer {
    fn new(w: i32, h: i32) -> Result<Self> {
        let w = w.max(1);
        let h = h.max(1);
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down PBGRA
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: allocates a memory DC + top-down 32bpp DIB owned exclusively by `DibBuffer`.
        unsafe {
            let screen = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen));
            let _ = ReleaseDC(None, screen);
            if mem_dc.is_invalid() {
                return Err(windows::core::Error::from_win32());
            }
            let mut bits = std::ptr::null_mut();
            let hbmp = match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(h) => h,
                Err(e) => {
                    let _ = DeleteDC(mem_dc);
                    return Err(e);
                }
            };
            let prev_obj = SelectObject(mem_dc, hbmp.into());
            Ok(Self {
                mem_dc,
                hbmp,
                prev_obj,
                bits: bits.cast(),
                w,
                h,
            })
        }
    }
}

impl Drop for DibBuffer {
    fn drop(&mut self) {
        // SAFETY: restores previous GDI object and releases DIB + memory DC once.
        unsafe {
            if !self.mem_dc.is_invalid() {
                let _ = SelectObject(self.mem_dc, self.prev_obj);
                if !self.hbmp.is_invalid() {
                    let _ = DeleteObject(self.hbmp.into());
                }
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

#[derive(Default)]
struct DibTarget {
    dc_rt: Option<ID2D1DCRenderTarget>,
    dib: Option<DibBuffer>,
    res: TargetResources,
    dpi: f32,
}

impl DibTarget {
    fn reset(&mut self) {
        (self.dc_rt, self.dib) = (None, None);
        self.res.reset();
    }

    fn has_size(&self, w: i32, h: i32) -> bool {
        self.dib.as_ref().is_some_and(|d| d.w == w && d.h == h)
    }

    fn prepare(&mut self, gfx: &Gfx, w: i32, h: i32, dpi_f: f32, alpha: D2D1_ALPHA_MODE) -> Result<bool> {
        let mut recreated = false;
        if !self.has_size(w, h) {
            self.dib = None;
            self.dib = Some(DibBuffer::new(w, h)?);
            recreated = true;
        }
        if self.dc_rt.is_none() {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: alpha },
                dpiX: dpi_f,
                dpiY: dpi_f,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            // SAFETY: creating CPU-backed DC render target.
            self.dc_rt = Some(unsafe { gfx.factory.CreateDCRenderTarget(&props)? });
            self.res.reset();
            self.dpi = dpi_f;
            recreated = true;
        }
        Ok(recreated)
    }

    #[allow(clippy::too_many_arguments)]
    fn render(&mut self, gfx: &Gfx, (w, h): (i32, i32), dpi: u32, tokens: &DesignTokens, bg: u32, cmds: &[Cmd], region: Option<RectPx>) -> Result<HDC> {
        let (Some(rt), Some(dib)) = (self.dc_rt.as_ref(), self.dib.as_ref()) else {
            return Ok(HDC::default());
        };
        let dpi_f = dpi as f32;
        let b = region.unwrap_or(RectPx::new(0, 0, w, h));
        let bind_rc = RECT { left: b.l, top: b.t, right: b.r, bottom: b.b };
        let mem_dc = dib.mem_dc;
        // SAFETY: `mem_dc` owns a valid top-down 32bpp DIB containing `bind_rc`.
        let res = unsafe {
            if (self.dpi - dpi_f).abs() > 0.1 {
                rt.SetDpi(dpi_f, dpi_f);
                self.dpi = dpi_f;
            }
            rt.BindDC(mem_dc, &bind_rc)?;
            let shifted;
            let draw_cmds = match region {
                Some(r) => { shifted = shift_cmds(cmds, r, dpi); &shifted[..] }
                None => cmds,
            };
            let base_rt: ID2D1RenderTarget = rt.cast()?;
            render_cmds(gfx, &base_rt, &mut self.res, tokens, bg, draw_cmds)
        };
        if let Err(e) = res {
            if e.code() == D2DERR_RECREATE_TARGET {
                self.dc_rt = None;
                self.res.reset();
            }
            return Err(e);
        }
        Ok(mem_dc)
    }
}

fn resolve_dirty(full: bool, dirty: Option<RectPx>, w: i32, h: i32) -> Option<RectPx> {
    (!full)
        .then_some(dirty)
        .flatten()
        .map(|d| dirty_region(d, w, h))
        .filter(|r| i64::from(r.width()) * i64::from(r.height()) * 2 <= i64::from(w) * i64::from(h))
}

/// Total failed `UpdateLayeredWindowIndirect` commits in this process (diagnostics).
static ULW_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Failed `UpdateLayeredWindowIndirect` commits since start, across every surface.
pub fn ulw_failures() -> u64 {
    ULW_FAILURES.load(Ordering::Relaxed)
}

/// Top-down premultiplied BGRA DIB presenter using `ID2D1DCRenderTarget` + `UpdateLayeredWindowIndirect`.
///
/// Dirty frames re-render only their (padded) rect: the DC render target is bound to that
/// sub-rectangle of the DIB, which acts as an aliased clip whose `Clear` replaces the old pixels
/// (no double-blended AA seams), and `prcDirty` + `ULW_EX_NORESIZE` limit the copy into the window.
#[derive(Default)]
pub struct LayeredSurface {
    target: DibTarget,
    has_frame: bool,
    /// `(w, h, dpi)` of the last committed frame.
    last: Option<(i32, i32, u32)>,
    /// The next frame must be committed in full (target recreated, a commit failed).
    force_full: Cell<bool>,
    last_error: Option<u32>,
    failures: u32,
}

impl LayeredSurface {
    pub fn reset(&mut self) {
        self.target.reset();
        self.has_frame = false;
        self.last = None;
    }

    pub fn has_frame(&self) -> bool {
        self.has_frame
    }

    /// `GetLastError` of the most recent failed commit, if any.
    pub fn last_ulw_error(&self) -> Option<u32> {
        self.last_error
    }

    /// Failed commits of this surface.
    pub fn ulw_failures(&self) -> u32 {
        self.failures
    }

    /// Render `cmds` at physical pixel dimensions `(phys_w, phys_h)` and commit via `UpdateLayeredWindowIndirect`.
    /// Bridge for pre-v5 callers: always a full frame through [`Self::present`].
    #[allow(clippy::too_many_arguments)]
    pub fn present_cmds(
        &mut self,
        gfx: &Gfx,
        hwnd: HWND,
        phys_w: i32,
        phys_h: i32,
        dpi: u32,
        tokens: &DesignTokens,
        bg_clear: u32,
        cmds: &[Cmd],
        pos: Option<(i32, i32)>,
        alpha: u8,
    ) -> Result<()> {
        let frame = Frame { phys_w, phys_h, dpi, tokens, bg_clear, cmds, pos, alpha, dirty: None };
        self.present(gfx, hwnd, &frame).map(drop)
    }

    /// Zero-copy slide/fade update passing `hdcSrc = NULL` to Win32 without re-drawing the DIB.
    pub fn present_cached_transform(&self, hwnd: HWND, pos: Option<(i32, i32)>, alpha: u8) -> bool {
        self.transform(hwnd, pos, alpha)
    }

    /// Renders `frame` and commits it, re-rendering and copying only `frame.dirty` when that is
    /// safe. A full frame is forced on the first frame, a size / DPI change, a recreated target,
    /// after a failed commit, and when the dirty rect covers more than half the surface.
    pub fn present(&mut self, gfx: &Gfx, hwnd: HWND, frame: &Frame<'_>) -> Result<Presented> {
        let (w, h) = (frame.phys_w.max(1), frame.phys_h.max(1));
        let dpi = frame.dpi.max(96);
        let mut full = !self.has_frame || self.force_full.get() || self.last != Some((w, h, dpi));
        if self.target.prepare(gfx, w, h, dpi as f32, D2D1_ALPHA_MODE_PREMULTIPLIED)? {
            full = true;
        }
        let region = resolve_dirty(full, frame.dirty, w, h);
        if let Some(r) = region.filter(RectPx::is_empty) {
            if self.transform(hwnd, frame.pos, frame.alpha) {
                return Ok(Presented::Dirty(r));
            }
            return self.present(gfx, hwnd, &Frame { dirty: None, ..*frame });
        }
        let glass = frame.pos.and_then(|pos| crate::frost::resolve(frame.cmds, pos, dpi));
        let cmds = glass.as_deref().unwrap_or(frame.cmds);
        let mem_dc = match self.target.render(gfx, (w, h), dpi, frame.tokens, frame.bg_clear, cmds, region) {
            Ok(dc) if !dc.is_invalid() => dc,
            Ok(_) => return Ok(Presented::Full),
            Err(e) => {
                self.force_full.set(true);
                return Err(e);
            }
        };
        let dirty = region.map(|r| RECT { left: r.l, top: r.t, right: r.r, bottom: r.b });
        if let Err(code) = ulw_commit(hwnd, mem_dc, (w, h), frame.pos, frame.alpha, dirty.as_ref()) {
            self.on_commit_failed(hwnd, code);
            // The DIB holds the complete frame: retry once in full on the re-layered window.
            if ulw_commit(hwnd, mem_dc, (w, h), frame.pos, frame.alpha, None).is_err() {
                self.force_full.set(true);
                return Err(windows::core::Error::from_hresult(HRESULT::from_win32(code)));
            }
            self.commit_ok(w, h, dpi);
            return Ok(Presented::Full);
        }
        self.commit_ok(w, h, dpi);
        crate::diag::bump(if region.is_some() { &crate::diag::LAYERED_DIRTY } else { &crate::diag::LAYERED_FULL });
        Ok(region.map_or(Presented::Full, Presented::Dirty))
    }

    fn commit_ok(&mut self, w: i32, h: i32, dpi: u32) {
        self.has_frame = true;
        self.last = Some((w, h, dpi));
        self.force_full.set(false);
    }

    /// Never freeze silently: record the error, reset the window's layered state (off / on) and
    /// require a full commit.
    fn on_commit_failed(&mut self, hwnd: HWND, code: u32) {
        self.last_error = Some(code);
        self.failures = self.failures.saturating_add(1);
        ULW_FAILURES.fetch_add(1, Ordering::Relaxed);
        self.has_frame = false;
        self.force_full.set(true);
        #[cfg(debug_assertions)]
        eprintln!("aether-ui: UpdateLayeredWindowIndirect failed (error {code}); re-layering {:?}", hwnd.0);
        relayer(hwnd);
    }

    /// Moves / re-fades the last committed frame without redrawing (`hdcSrc = NULL`); `false`
    /// before the first frame. A failed move forces the next [`Self::present`] to be full.
    pub fn transform(&self, hwnd: HWND, pos: Option<(i32, i32)>, alpha: u8) -> bool {
        if !self.has_frame {
            return false;
        }
        let ok = ulw_cached(hwnd, pos, alpha);
        if !ok {
            self.force_full.set(true);
        }
        ok
    }
}

/// The pixels under and over the only [`Cmd::BitmapLive`] of a committed frame. While nothing else
/// changes, [`LayeredSurface::patch`] swaps that bitmap without a draw call: an animation that
/// recolours a few hundred pixels costs a third of a dirty frame.
pub struct LivePatch {
    /// The visible part of the bitmap in the window, and where that part starts in the bitmap.
    at: RectPx,
    from: (usize, usize),
    /// Size of the whole bitmap.
    size: (u32, u32),
    /// Premultiplied BGRA, `at` in size.
    under: Vec<u8>,
    over: Vec<u8>,
}

impl LayeredSurface {
    /// Splits the frame committed last. `None` when it does not have exactly one live bitmap, or
    /// that one is scaled, transformed or not on whole pixels.
    pub fn split_live(&self, gfx: &Gfx, frame: &Frame<'_>) -> Option<LivePatch> {
        let dpi = frame.dpi.max(96);
        if !self.has_frame || self.force_full.get() || self.last != Some((frame.phys_w, frame.phys_h, dpi)) {
            return None;
        }
        let live = |c: &Cmd| matches!(c, Cmd::BitmapLive { .. });
        let i = frame.cmds.iter().position(live)?;
        let Cmd::BitmapLive { rect, src: None, bitmap, .. } = &frame.cmds[i] else { return None };
        let k = dpi as f32 / 96.0;
        let whole = |r: &Rect| {
            let v = [r.x * k, r.y * k, r.right() * k, r.bottom() * k];
            let [l, t, r, b] = v.map(|v| v.round() as i32);
            v.iter().all(|v| (v - v.round()).abs() < 0.02).then_some(RectPx::new(l, t, r, b))
        };
        // Clips and transforms still open where it is drawn.
        let mut clips: Vec<&Rect> = Vec::new();
        let mut moved = 0;
        for c in &frame.cmds[..i] {
            match c {
                Cmd::PushClip(r) => clips.push(r),
                Cmd::PopClip => drop(clips.pop()),
                Cmd::PushTransform { .. } => moved += 1,
                Cmd::PopTransform => moved -= 1,
                _ => {}
            }
        }
        let all = whole(rect)?;
        let mut at = all;
        for c in clips.into_iter().map(whole).chain([Some(RectPx::new(0, 0, frame.phys_w, frame.phys_h))]) {
            let c = c?;
            at = RectPx::new(at.l.max(c.l), at.t.max(c.t), at.r.min(c.r), at.b.min(c.b));
        }
        let fits = all.width() == bitmap.width as i32 && all.height() == bitmap.height as i32;
        if moved != 0 || !fits || at.is_empty() || frame.cmds[i + 1..].iter().any(live) {
            return None;
        }
        let glass = frame.pos.and_then(|pos| crate::frost::resolve(frame.cmds, pos, dpi));
        let cmds = glass.as_deref().unwrap_or(frame.cmds);
        let layer = |cmds: &[Cmd], clear: u32| -> Option<Vec<u8>> {
            let mut t = DibTarget::default();
            let size = (at.width(), at.height());
            t.prepare(gfx, size.0, size.1, dpi as f32, D2D1_ALPHA_MODE_PREMULTIPLIED).ok()?;
            t.render(gfx, size, dpi, frame.tokens, clear, &shift_cmds(cmds, at, dpi), None).ok()?;
            let dib = t.dib.as_ref()?;
            // SAFETY: a live top-down 32 bpp DIB of exactly this size; GDI has finished with it.
            Some(unsafe {
                let _ = GdiFlush();
                std::slice::from_raw_parts(dib.bits, size.0 as usize * size.1 as usize * 4).to_vec()
            })
        };
        let from = ((at.l - all.l) as usize, (at.t - all.t) as usize);
        Some(LivePatch { at, from, size: (bitmap.width, bitmap.height), under: layer(&cmds[..i], frame.bg_clear)?, over: layer(&cmds[i + 1..], 0)? })
    }

    /// Commits the last frame with `px` in place of its live bitmap; `false` when that is not
    /// possible and a normal frame is due.
    pub fn patch(&self, hwnd: HWND, p: &LivePatch, px: &crate::scene::BitmapData, pos: Option<(i32, i32)>, alpha: u8) -> bool {
        let Some(dib) = self.target.dib.as_ref().filter(|_| self.has_frame && !self.force_full.get()) else { return false };
        let (w, h) = (p.at.width() as usize, p.at.height() as usize);
        let stride = px.width as usize * 4;
        if (px.width, px.height) != p.size || px.bgra.len() < stride * px.height as usize || p.at.r > dib.w || p.at.b > dib.h {
            return false;
        }
        for y in 0..h {
            // SAFETY: `at` lies inside the DIB (checked above); rows are `dib.w * 4` bytes.
            let row = unsafe {
                let start = ((p.at.t as usize + y) * dib.w as usize + p.at.l as usize) * 4;
                std::slice::from_raw_parts_mut(dib.bits.add(start), w * 4)
            };
            let line = y * w * 4..(y + 1) * w * 4;
            let live = &px.bgra[(p.from.1 + y) * stride + p.from.0 * 4..][..w * 4];
            let layers = p.under[line.clone()].chunks_exact(4).zip(live.chunks_exact(4)).zip(p.over[line].chunks_exact(4));
            for (out, ((under, live), over)) in row.chunks_exact_mut(4).zip(layers) {
                let (la, oa) = (255 - u32::from(live[3]), 255 - u32::from(over[3]));
                for c in 0..4 {
                    let mid = u32::from(live[c]) + (u32::from(under[c]) * la + 127) / 255;
                    out[c] = (u32::from(over[c]) + (mid * oa + 127) / 255).min(255) as u8;
                }
            }
        }
        let dirty = RECT { left: p.at.l, top: p.at.t, right: p.at.r, bottom: p.at.b };
        if ulw_commit(hwnd, dib.mem_dc, (dib.w, dib.h), pos, alpha, Some(&dirty)).is_err() {
            self.force_full.set(true);
            return false;
        }
        crate::diag::bump(&crate::diag::LAYERED_DIRTY);
        true
    }
}

/// Retained opaque presenter for `WS_EX_LAYERED + LWA_ALPHA` (SLWA) and plain windows.
///
/// Paint contract (inside `WM_PAINT`, so `rcPaint` is the dirty rect and `EndPaint` always runs):
/// `hdc = BeginPaint` → [`Self::render`]`(.., Some(rcPaint))` → [`Self::blit`]`(hdc, rcPaint)` →
/// `EndPaint`. The DIB keeps the last good frame, so a failed render never blits black; the first
/// frame, a size / DPI change, a recreated target and a failed render force a full render.
/// Software D2D, `B8G8R8A8` + `ALPHA_MODE_IGNORE` on an opaque `bg | 0xFF` clear, grayscale text:
/// pixel-identical to [`OpaqueSurface`]. It never calls `UpdateLayeredWindow*` (SLWA and ULW are
/// mutually exclusive on one window).
#[derive(Default)]
pub struct RetainedSurface {
    target: DibTarget,
    /// `(w, h, dpi)` of the frame held in the DIB.
    last: Option<(i32, i32, u32)>,
    force_full: bool,
    failures: u8,
    /// Retry budget of the latest failure (as [`OpaqueSurface`]: 10 for a lost target, else 3).
    limit: u8,
}

impl RetainedSurface {
    /// Drops the target and the retained frame (`WM_SIZE`, `WM_DPICHANGED`, theme change).
    pub fn reset(&mut self) {
        self.target.reset();
        self.last = None;
        self.force_full = true;
    }

    /// Whether a complete frame is held (blits paint something).
    pub fn has_frame(&self) -> bool {
        self.last.is_some()
    }

    /// Consecutive failed renders.
    pub fn failures(&self) -> u8 {
        self.failures
    }

    /// After a failed [`Self::render`]: whether the window should invalidate itself and retry
    /// (same budget as [`OpaqueSurface`]).
    pub fn should_retry(&self) -> bool {
        self.failures > 0 && self.failures < self.limit
    }

    /// Renders `cmds` (surface DIPs) into the retained DIB at `size_px` / `dpi`, redrawing only
    /// `dirty` (physical pixels, padded by 1 px of AA) when that is safe. No window I/O.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        gfx: &Gfx,
        size_px: (i32, i32),
        dpi: u32,
        tokens: &DesignTokens,
        bg: u32,
        cmds: &[Cmd],
        dirty: Option<RectPx>,
    ) -> Result<Presented> {
        match self.try_render(gfx, size_px, dpi, tokens, bg, cmds, dirty) {
            Ok(p) => {
                self.failures = 0;
                crate::diag::bump(if matches!(p, Presented::Dirty(_)) { &crate::diag::RETAINED_DIRTY } else { &crate::diag::RETAINED_FULL });
                Ok(p)
            }
            Err(e) => {
                self.force_full = true;
                self.failures = self.failures.saturating_add(1);
                self.limit = if e.code() == D2DERR_RECREATE_TARGET { 10 } else { 3 };
                Err(e)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_render(
        &mut self,
        gfx: &Gfx,
        (w, h): (i32, i32),
        dpi: u32,
        tokens: &DesignTokens,
        bg: u32,
        cmds: &[Cmd],
        dirty: Option<RectPx>,
    ) -> Result<Presented> {
        let (w, h) = (w.max(1), h.max(1));
        let dpi = dpi.max(96);
        let mut full = self.force_full || self.last != Some((w, h, dpi));
        if !self.target.has_size(w, h) {
            self.last = None;
        }
        if self.target.prepare(gfx, w, h, dpi as f32, D2D1_ALPHA_MODE_IGNORE)? {
            full = true;
        }
        let region = resolve_dirty(full, dirty, w, h);
        if let Some(r) = region.filter(RectPx::is_empty) {
            return Ok(Presented::Dirty(r));
        }
        let _ = self.target.render(gfx, (w, h), dpi, tokens, bg | 0xFF, cmds, region)?;
        self.last = Some((w, h, dpi));
        self.force_full = false;
        Ok(region.map_or(Presented::Full, Presented::Dirty))
    }

    /// Scrolls the retained pixels inside `rect_px` by `dy_px` rows (positive moves content down,
    /// negative up) with an in-place `memmove` of the DIB rows, clears the strip that scrolled into
    /// view and returns it. Render that strip next ([`Self::render`] with `Some(strip)` and the
    /// scrolled scene), then blit `rect_px`: a list scroll then repaints a strip instead of the
    /// whole surface. `None` before the first frame or for a rect outside the surface (render in
    /// full); an empty rect for `dy_px == 0`.
    pub fn scroll(&mut self, rect_px: RectPx, dy_px: i32) -> Option<RectPx> {
        let (Some(dib), true) = (self.target.dib.as_ref(), self.has_frame()) else { return None };
        if dib.bits.is_null() {
            return None;
        }
        let r = RectPx::new(rect_px.l.max(0), rect_px.t.max(0), rect_px.r.min(dib.w), rect_px.b.min(dib.h));
        if r.is_empty() {
            return None;
        }
        if dy_px == 0 {
            return Some(RectPx::default());
        }
        let stride = dib.w as usize * 4;
        let (x0, row_bytes) = (r.l as usize * 4, r.width() as usize * 4);
        let full_rows = r.l == 0 && r.r == dib.w;
        let exposed = if dy_px.unsigned_abs() >= r.height() as u32 {
            r
        } else if dy_px > 0 {
            RectPx::new(r.l, r.t, r.r, r.t + dy_px)
        } else {
            RectPx::new(r.l, r.b + dy_px, r.r, r.b)
        };
        // SAFETY: every offset stays inside the `w * h * 4` byte DIB owned by `dib`; GDI and D2D
        // are flushed first, and `ptr::copy` allows the overlapping source / destination.
        unsafe {
            let _ = GdiFlush();
            let base = dib.bits;
            let row = |y: i32| base.add(y as usize * stride + x0);
            if exposed != r {
                let moved = r.height() - dy_px.abs();
                let (src_t, dst_t) = if dy_px > 0 { (r.t, r.t + dy_px) } else { (r.t - dy_px, r.t) };
                if full_rows {
                    std::ptr::copy(row(src_t), row(dst_t), moved as usize * stride);
                } else if dy_px > 0 {
                    for i in (0..moved).rev() {
                        std::ptr::copy(row(src_t + i), row(dst_t + i), row_bytes);
                    }
                } else {
                    for i in 0..moved {
                        std::ptr::copy(row(src_t + i), row(dst_t + i), row_bytes);
                    }
                }
            }
            for y in exposed.t..exposed.b {
                std::ptr::write_bytes(row(y), 0, row_bytes);
            }
        }
        Some(exposed)
    }

    /// Copies `rc_paint` of the retained frame to `hdc` (`BitBlt SRCCOPY`); `false` (painting
    /// nothing) before the first complete frame.
    pub fn blit(&self, hdc: HDC, rc_paint: RECT) -> bool {
        let (Some(dib), true) = (self.target.dib.as_ref(), self.has_frame()) else { return false };
        let l = rc_paint.left.clamp(0, dib.w);
        let t = rc_paint.top.clamp(0, dib.h);
        let r = rc_paint.right.clamp(l, dib.w);
        let b = rc_paint.bottom.clamp(t, dib.h);
        if r <= l || b <= t {
            return true;
        }
        crate::diag::bump(&crate::diag::RETAINED_BLITS);
        // SAFETY: `mem_dc` holds the live DIB; `hdc` is the caller's paint DC.
        unsafe { BitBlt(hdc, l, t, r - l, b - t, Some(dib.mem_dc), l, t, SRCCOPY).is_ok() }
    }

    /// One `WM_PAINT`: `BeginPaint` → render (`rcPaint` as the dirty rect) → blit → `EndPaint`.
    /// `EndPaint` always runs. A failed render keeps the old pixels and invalidates for a retry
    /// within the budget. Returns what was rendered, if anything.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &mut self,
        gfx: &Gfx,
        hwnd: HWND,
        size_px: (i32, i32),
        dpi: u32,
        tokens: &DesignTokens,
        bg: u32,
        cmds: &[Cmd],
    ) -> Option<Presented> {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: paints our own window inside its WM_PAINT; BeginPaint / EndPaint are paired.
        unsafe {
            let hdc = BeginPaint(hwnd, &mut ps);
            let rc = ps.rcPaint;
            let dirty = RectPx::new(rc.left, rc.top, rc.right, rc.bottom);
            let out = self.render(gfx, size_px, dpi, tokens, bg, cmds, Some(dirty)).ok();
            if !hdc.is_invalid() {
                self.blit(hdc, rc);
            }
            let _ = EndPaint(hwnd, &ps);
            if out.is_none() && self.should_retry() {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            out
        }
    }
}

/// `d` grown by 1 px of anti-aliasing on every side and clamped to a `w x h` surface.
fn dirty_region(d: RectPx, w: i32, h: i32) -> RectPx {
    if d.is_empty() {
        return RectPx::default();
    }
    let r = RectPx::new((d.l - 1).max(0), (d.t - 1).max(0), (d.r + 1).min(w), (d.b + 1).min(h));
    if r.is_empty() {
        RectPx::default()
    } else {
        r
    }
}

/// `cmds` moved by `-region.origin` (in DIPs) for a target bound to `region`, without the leaves
/// that cannot touch it. Leaves under a `PushTransform` are always kept; text is culled by its
/// vertical extent only (glyphs may run past their box horizontally).
fn shift_cmds(cmds: &[Cmd], region: RectPx, dpi: u32) -> Vec<Cmd> {
    let k = 96.0 / dpi.max(96) as f32;
    let (ox, oy) = (region.l as f32 * k, region.t as f32 * k);
    // Visible area in scene DIPs, with slack for anti-aliasing and glyph overhang.
    let visible = (ox - 4.0, oy - 4.0, region.r as f32 * k + 4.0, region.b as f32 * k + 4.0);
    offset_cmds(cmds, (ox, oy), Some(visible))
}

/// `cmds` moved by `(dx, dy)` DIPs (e.g. card-local content into a window with shadow padding).
/// Unlike a `PushTransform`, text keeps DirectWrite's vertical pixel snapping.
pub fn translate_cmds(cmds: &[Cmd], dx: f32, dy: f32) -> Vec<Cmd> {
    offset_cmds(cmds, (-dx, -dy), None)
}

/// `cmds` with every coordinate reduced by `(ox, oy)`; with `visible` (`x0, y0, x1, y1` before the
/// shift), leaves outside it are dropped.
fn offset_cmds(cmds: &[Cmd], (ox, oy): (f32, f32), visible: Option<(f32, f32, f32, f32)>) -> Vec<Cmd> {
    let (vx0, vy0, vx1, vy1) = visible.unwrap_or((f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY));
    let hits = |x0: f32, y0: f32, x1: f32, y1: f32| !(x1 < vx0 || y1 < vy0 || x0 > vx1 || y0 > vy1);
    let hits_rect = |r: &Rect| hits(r.x, r.y, r.right(), r.bottom());
    let mv = |r: &Rect| Rect::new(r.x - ox, r.y - oy, r.w, r.h);
    let pt = |(x, y): (f32, f32)| (x - ox, y - oy);
    let mut depth = 0u32;
    let mut out = Vec::with_capacity(cmds.len());
    for c in cmds {
        let keep = depth > 0
            || match c {
                Cmd::FillRect { rect, .. }
                | Cmd::GradRect { rect, .. }
                | Cmd::FillRectLive { rect, .. }
                | Cmd::GradRectLive { rect, .. }
                | Cmd::Bitmap { rect, .. }
                | Cmd::BitmapRounded { rect, .. }
                | Cmd::BitmapCover { rect, .. }
                | Cmd::BitmapLive { rect, .. }
                | Cmd::Frost { rect, .. } => hits_rect(rect),
                Cmd::StrokeRect { rect, width, .. }
                | Cmd::StrokeRectLive { rect, width, .. }
                | Cmd::GradStrokeRect { rect, width, .. } => {
                    let pad = width.max(0.0);
                    hits(rect.x - pad, rect.y - pad, rect.right() + pad, rect.bottom() + pad)
                }
                Cmd::Text { rect, .. } | Cmd::TextWrap { rect, .. } => {
                    hits(f32::NEG_INFINITY, rect.y, f32::INFINITY, rect.bottom())
                }
                Cmd::Line { a, b, width, .. } => {
                    let pad = width.abs();
                    hits(a.0.min(b.0) - pad, a.1.min(b.1) - pad, a.0.max(b.0) + pad, a.1.max(b.1) + pad)
                }
                Cmd::Spark { points, base_y, .. } => {
                    let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, *base_y, f32::NEG_INFINITY, *base_y);
                    for &(x, y) in points {
                        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x), y1.max(y));
                    }
                    hits(x0 - 2.0, y0 - 2.0, x1 + 2.0, y1 + 2.0)
                }
                Cmd::PushClip(_) | Cmd::PopClip | Cmd::PushTransform { .. } | Cmd::PopTransform => true,
            };
        if !keep {
            continue;
        }
        out.push(match c {
            Cmd::FillRect { rect, radius, color } => Cmd::FillRect { rect: mv(rect), radius: *radius, color: *color },
            Cmd::StrokeRect { rect, radius, color, width } => {
                Cmd::StrokeRect { rect: mv(rect), radius: *radius, color: *color, width: *width }
            }
            Cmd::GradRect { rect, radius, c0, c1, vertical } => {
                Cmd::GradRect { rect: mv(rect), radius: *radius, c0: *c0, c1: *c1, vertical: *vertical }
            }
            Cmd::FillRectLive { rect, radius, color } => {
                Cmd::FillRectLive { rect: mv(rect), radius: *radius, color: *color }
            }
            Cmd::StrokeRectLive { rect, radius, color, width } => {
                Cmd::StrokeRectLive { rect: mv(rect), radius: *radius, color: *color, width: *width }
            }
            Cmd::GradRectLive { rect, radius, c0, c1, vertical } => {
                Cmd::GradRectLive { rect: mv(rect), radius: *radius, c0: *c0, c1: *c1, vertical: *vertical }
            }
            Cmd::GradStrokeRect { rect, radius, width, angle_deg, stops, live } => Cmd::GradStrokeRect {
                rect: mv(rect),
                radius: *radius,
                width: *width,
                angle_deg: *angle_deg,
                stops: *stops,
                live: *live,
            },
            Cmd::Line { a, b, color, width } => Cmd::Line { a: pt(*a), b: pt(*b), color: *color, width: *width },
            Cmd::Text { rect, text, role, color, align } => {
                Cmd::Text { rect: mv(rect), text: text.clone(), role: *role, color: *color, align: *align }
            }
            Cmd::TextWrap { rect, text, role, color, align } => {
                Cmd::TextWrap { rect: mv(rect), text: text.clone(), role: *role, color: *color, align: *align }
            }
            Cmd::Spark { points, color, fill, base_y } => Cmd::Spark {
                points: points.iter().map(|p| pt(*p)).collect(),
                color: *color,
                fill: *fill,
                base_y: base_y - oy,
            },
            Cmd::Bitmap { rect, bitmap } => Cmd::Bitmap { rect: mv(rect), bitmap: bitmap.clone() },
            Cmd::BitmapRounded { rect, radius, bitmap } => {
                Cmd::BitmapRounded { rect: mv(rect), radius: *radius, bitmap: bitmap.clone() }
            }
            Cmd::BitmapCover { rect, radius, bitmap } => {
                Cmd::BitmapCover { rect: mv(rect), radius: *radius, bitmap: bitmap.clone() }
            }
            Cmd::Frost { rect, radius, fallback, fillet, live, pane } => Cmd::Frost {
                rect: mv(rect),
                radius: *radius,
                fallback: *fallback,
                fillet: *fillet,
                live: *live,
                pane: pane.clone(),
            },
            Cmd::BitmapLive { rect, src, slot, gen, bitmap } => {
                Cmd::BitmapLive { rect: mv(rect), src: *src, slot: *slot, gen: *gen, bitmap: bitmap.clone() }
            }
            Cmd::PushClip(r) => Cmd::PushClip(mv(r)),
            Cmd::PopClip => Cmd::PopClip,
            &Cmd::PushTransform { cx, cy, scale, dx, dy } => {
                depth += 1;
                Cmd::PushTransform { cx: cx - ox, cy: cy - oy, scale, dx, dy }
            }
            Cmd::PopTransform => {
                depth = depth.saturating_sub(1);
                Cmd::PopTransform
            }
        });
    }
    out
}

/// Flips `WS_EX_LAYERED` off and on, discarding the window's layered bitmap state.
fn relayer(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    // SAFETY: style bits of a window owned by the caller's thread; a dead handle only fails.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let layered = WS_EX_LAYERED.0 as isize;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !layered);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | layered);
    }
}

/// Copies the DIB (or its `dirty` rect) into the window; `Err(GetLastError)` on failure.
fn ulw_commit(
    hwnd: HWND,
    src: HDC,
    (w, h): (i32, i32),
    pos: Option<(i32, i32)>,
    alpha: u8,
    dirty: Option<&RECT>,
) -> std::result::Result<(), u32> {
    let src_pt = POINT { x: 0, y: 0 };
    let size = SIZE { cx: w, cy: h };
    let dst_pt = pos.map(|(x, y)| POINT { x, y });
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let flags = if dirty.is_some() { UPDATE_LAYERED_WINDOW_FLAGS(ULW_ALPHA.0 | ULW_EX_NORESIZE.0) } else { ULW_ALPHA };
    let info = UPDATELAYEREDWINDOWINFO {
        cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
        hdcDst: HDC::default(),
        pptDst: dst_pt.as_ref().map_or(std::ptr::null(), |p| p as *const POINT),
        psize: &size,
        hdcSrc: src,
        pptSrc: &src_pt,
        crKey: COLORREF(0),
        pblend: &blend,
        dwFlags: flags,
        prcDirty: dirty.map_or(std::ptr::null(), |r| r as *const RECT),
    };
    // SAFETY: plain struct pointers to locals; `src` is a live memory DC holding a `w x h` DIB.
    unsafe {
        if UpdateLayeredWindowIndirect(hwnd, &info).as_bool() {
            Ok(())
        } else {
            Err(GetLastError().0.max(1))
        }
    }
}

/// Physical-pixel rectangle (`right` / `bottom` exclusive).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct RectPx {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl RectPx {
    pub const fn new(l: i32, t: i32, r: i32, b: i32) -> Self {
        Self { l, t, r, b }
    }

    pub const fn width(&self) -> i32 {
        self.r - self.l
    }

    pub const fn height(&self) -> i32 {
        self.b - self.t
    }

    pub const fn is_empty(&self) -> bool {
        self.r <= self.l || self.b <= self.t
    }

    /// Physical pixels covering a DIP rect at `dpi`, rounded outwards (floor / ceil).
    pub fn from_dip(r: Rect, dpi: u32) -> RectPx {
        let s = dpi.max(96) as f32 / 96.0;
        let px = |v: f32, f: fn(f32) -> f32| if v.is_finite() { f(v * s) as i32 } else { 0 };
        RectPx::new(px(r.x, f32::floor), px(r.y, f32::floor), px(r.right(), f32::ceil), px(r.bottom(), f32::ceil))
    }

    pub fn area(&self) -> i64 {
        if self.is_empty() {
            0
        } else {
            i64::from(self.width()) * i64::from(self.height())
        }
    }

    /// Smallest rect covering both; an empty side is ignored.
    pub fn union(&self, o: &RectPx) -> RectPx {
        match (self.is_empty(), o.is_empty()) {
            (true, _) => *o,
            (_, true) => *self,
            _ => RectPx::new(self.l.min(o.l), self.t.min(o.t), self.r.max(o.r), self.b.max(o.b)),
        }
    }
}

/// What a [`LayeredSurface::present`] call actually committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presented {
    Full,
    Dirty(RectPx),
}

/// One frame for [`LayeredSurface::present`]; `dirty = None` means the whole surface changed.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub phys_w: i32,
    pub phys_h: i32,
    pub dpi: u32,
    pub tokens: &'a DesignTokens,
    pub bg_clear: u32,
    pub cmds: &'a [Cmd],
    pub pos: Option<(i32, i32)>,
    pub alpha: u8,
    pub dirty: Option<RectPx>,
}

impl<'a> Frame<'a> {
    /// A full, opaque-alpha frame at its current position.
    pub fn new(phys_w: i32, phys_h: i32, dpi: u32, tokens: &'a DesignTokens, cmds: &'a [Cmd]) -> Self {
        Self { phys_w, phys_h, dpi, tokens, bg_clear: 0, cmds, pos: None, alpha: 255, dirty: None }
    }
}

/// Moves and/or re-fades any layered window's last committed frame (`hdcSrc = NULL`), without
/// redrawing. Fails harmlessly on a window that never received a frame.
pub fn ulw_cached(hwnd: HWND, pos: Option<(i32, i32)>, alpha: u8) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    let dst_pt = pos.map(|(x, y)| POINT { x, y });
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let info = UPDATELAYEREDWINDOWINFO {
        cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
        hdcDst: HDC::default(),
        pptDst: dst_pt.as_ref().map_or(std::ptr::null(), |p| p as *const POINT),
        psize: std::ptr::null(),
        hdcSrc: HDC::default(),
        pptSrc: std::ptr::null(),
        crKey: COLORREF(0),
        pblend: &blend,
        dwFlags: ULW_ALPHA,
        prcDirty: std::ptr::null(),
    };
    // SAFETY: plain struct pointers to locals; an invalid or frameless window only fails.
    unsafe { UpdateLayeredWindowIndirect(hwnd, &info).as_bool() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Align, BitmapData, Canvas, FontRole, Rect};
    use crate::widgets::{Button, ButtonStyle, Toggle, VirtualList};
    use aether_types::Config;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::sync::Arc;
    use std::time::Instant;
    use windows::core::w;
    use windows::Win32::Foundation::{CloseHandle, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, MODULEENTRY32W, TH32CS_SNAPMODULE,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOZORDER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_POPUP,
    };
    use windows_numerics::Matrix3x2;

    unsafe extern "system" fn bench_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: forwards messages received by this window procedure to DefWindowProcW.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    struct BenchWindow(HWND);
    static BENCH_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    impl BenchWindow {
        fn new() -> Self { Self::sized(880, 640) }
        fn sized(width: i32, height: i32) -> Self {
            // SAFETY: idempotent window class + hidden window owned by caller.
            unsafe {
                let hinst = GetModuleHandleW(None).unwrap();
                let class = w!("AetherUiBenchLayered");
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(bench_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: class,
                    ..Default::default()
                };
                let _ = RegisterClassExW(&wc);
                Self(CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TOOLWINDOW, class, w!("AetherUiBench"), WS_POPUP,
                    0, 0, width, height, None, None, Some(hinst.into()), None,
                ).unwrap())
            }
        }
    }

    impl Drop for BenchWindow {
        fn drop(&mut self) {
            // SAFETY: owns this test window handle on the creating thread.
            unsafe { let _ = DestroyWindow(self.0); }
        }
    }

    fn test_ctx() -> (Gfx, DesignTokens) {
        (Gfx::new().unwrap(), DesignTokens::from_config(&Config::default()))
    }

    fn gpu_driver_dlls() -> Vec<String> {
        let mut found = Vec::new();
        // SAFETY: walks this process's loaded module snapshot.
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, std::process::id()) else { return found };
            let mut me = MODULEENTRY32W { dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32, ..Default::default() };
            let mut more = Module32FirstW(snap, &mut me).is_ok();
            while more {
                let len = me.szModule.iter().position(|&c| c == 0).unwrap_or(me.szModule.len());
                let name = OsString::from_wide(&me.szModule[..len]).to_string_lossy().to_ascii_lowercase();
                if ["amd", "ati", "nv", "ig"].iter().any(|p| name.starts_with(p)) {
                    found.push(name);
                }
                more = Module32NextW(snap, &mut me).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        found
    }

    #[test]
    fn a_patched_live_bitmap_equals_a_drawn_frame() {
        use crate::scene::{Align, BitmapData, Canvas, FontRole};
        use std::sync::Arc;
        let (gfx, tokens) = test_ctx();
        for dpi in [96u32, 144, 192] {
            let k = dpi as f32 / 96.0;
            let n = (40.0 * k) as u32;
            let ring = |shift: u32| {
                let px: Vec<u8> = (0..n * n).flat_map(|i| {
                    let (x, y) = (i % n, i / n);
                    let a = if x.min(y).min(n - 1 - x).min(n - 1 - y) < 6 { 200 } else { 60 };
                    let v = ((x * 5 + y * 3 + shift) % 256) * a / 255;
                    [v as u8, (a - v) as u8, (v / 2) as u8, a as u8]
                }).collect();
                Arc::new(BitmapData { key: 0, width: n, height: n, bgra: px.into() })
            };
            let scene = |gen: u64, px: &Arc<BitmapData>, x: f32| {
                let mut c: Canvas<()> = Canvas::new(tokens.clone(), None);
                c.fill(Rect::new(0.0, 0.0, 120.0, 90.0), 12.0, 0x203040E0);
                // Cut off on two sides, as a glow is at the Dock's edge.
                c.begin_clip(Rect::new(34.0, 0.0, 60.0, 56.0));
                c.bitmap_live(Rect::new(x, 20.0, 40.0, 40.0), None, 9, gen, px.clone());
                c.end_clip();
                c.fill(Rect::new(x + 8.0, 28.0, 24.0, 24.0), 7.0, 0xE0A060C0);
                c.text(Rect::new(x, 24.0, 40.0, 20.0), "Ag", FontRole::BodyBold, 0xFFFFFFFF, Align::Center);
                c.cmds
            };
            let size = ((120.0 * k) as i32, (90.0 * k) as i32);
            let pixels = |s: &LayeredSurface| {
                let d = s.target.dib.as_ref().unwrap();
                // SAFETY: the surface's own DIB, idle now.
                unsafe { std::slice::from_raw_parts(d.bits, (d.w * d.h * 4) as usize) }.to_vec()
            };
            let (win, other) = (BenchWindow::sized(size.0, size.1), BenchWindow::sized(size.0, size.1));
            let (first, second) = (ring(0), ring(90));
            let (mut a, mut b) = (LayeredSurface::default(), LayeredSurface::default());
            let cmds = scene(1, &first, 30.0);
            let frame = Frame::new(size.0, size.1, dpi, &tokens, &cmds);
            assert!(a.split_live(&gfx, &frame).is_none(), "nothing was committed yet");
            a.present(&gfx, win.0, &frame).unwrap();
            let p = a.split_live(&gfx, &frame).expect("one live bitmap on whole pixels");
            assert!(a.patch(win.0, &p, &second, None, 255));
            let cmds = scene(2, &second, 30.0);
            b.present(&gfx, other.0, &Frame::new(size.0, size.1, dpi, &tokens, &cmds)).unwrap();
            let off = pixels(&a).iter().zip(pixels(&b)).map(|(a, b)| a.abs_diff(b)).max().unwrap();
            assert!(off <= 2, "{dpi} dpi: off by {off}");
            // Between two pixels a patch would shift the picture: that frame has to be drawn.
            let cmds = scene(3, &second, 30.3);
            let frame = Frame::new(size.0, size.1, dpi, &tokens, &cmds);
            a.present(&gfx, win.0, &frame).unwrap();
            assert!(a.split_live(&gfx, &frame).is_none());
        }
    }

    fn check_p99(name: &str, gate: f64, check_gpu: bool, enforce_in_debug: bool, mut round: impl FnMut() -> Vec<f64>) {
        let _guard = (BENCH_LOCK.lock(), crate::pacer::test_guard());
        let rounds = if !enforce_in_debug && cfg!(debug_assertions) { 1 } else { 3 };
        let mut best = f64::INFINITY;
        for _ in 0..rounds {
            let mut ms = round();
            ms.sort_by(f64::total_cmp);
            let (p50, p99) = (ms[ms.len() / 2], ms[ms.len() * 99 / 100]);
            eprintln!("{name}: p50={p50:.3}ms p99={p99:.3}ms");
            best = best.min(p99);
            if best <= gate { break; }
        }
        if check_gpu {
            let dlls = gpu_driver_dlls();
            assert!(dlls.is_empty(), "GPU driver DLLs loaded unexpectedly: {dlls:?}");
        }
        if enforce_in_debug || !cfg!(debug_assertions) {
            assert!(best <= gate, "{name}: p99={best:.3}ms exceeded {gate:.1}ms gate");
        }
    }

    fn assert_gate(name: &str, gfx: &Gfx, tokens: &DesignTokens, cmds: &[Cmd]) {
        check_p99(&format!("ULW 880x640 {name}"), 4.0, true, false, || {
            let window = BenchWindow::new();
            let mut surf = LayeredSurface::default();
            let mut present = |i: i32| surf.present_cmds(gfx, window.0, 880, 640, 96, tokens, 0, cmds, Some((i % 3, 0)), 255).unwrap();
            present(0);
            (0..300i32).map(|i| { let t0 = Instant::now(); present(i); t0.elapsed().as_secs_f64() * 1000.0 }).collect()
        });
    }

    fn read_dib(dib: &DibBuffer, mask: u32) -> Vec<u32> {
        // SAFETY: `dib.bits` points to `w * h` top-down 32bpp pixels valid until `dib` drops.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts(dib.bits.cast::<u32>(), (dib.w * dib.h) as usize).iter().map(|&p| p & mask).collect()
        }
    }

    fn worst_channel_diff(a: &[u32], b: &[u32], channels: usize) -> u32 {
        a.iter().zip(b)
            .map(|(g, w)| (0..channels).map(|k| ((g >> (k * 8)) & 0xFF).abs_diff((w >> (k * 8)) & 0xFF)).max().unwrap_or(0))
            .max().unwrap_or(0)
    }

    fn squircle_scene(tokens: &DesignTokens) -> Canvas<u32> {
        let mut c: Canvas<u32> = Canvas::new(tokens.clone(), None);
        let p = tokens.palette;
        let root = Rect::new(0.0, 0.0, 880.0, 640.0);
        c.fill(root, 22.0, p.panel_bg);
        c.stroke(root, 22.0, p.border, 1.0);
        for i in 0..3 { c.fill(Rect::new(216.0, 16.0 + i as f32 * 204.0, 648.0, 196.0), 12.0, p.pill_bg); }
        for row in 0..14 {
            let y = 24.0 + row as f32 * 42.0;
            c.pill(Rect::new(228.0, y, 420.0, 34.0), if row == 2 { 1.0 } else { 0.0 }, p.accent);
            c.text(Rect::new(240.0, y, 280.0, 34.0), format!("Row item {row} with ordinary settings text"), FontRole::Body, p.text, Align::Left);
            c.progress(Rect::new(660.0, y + 12.0, 190.0, 8.0), (row as f32 * 7.0) % 100.0, p.ok);
        }
        c
    }

    fn hub_scene(tokens: &DesignTokens, hover: usize) -> Canvas<u32> {
        let mut c: Canvas<u32> = Canvas::new(tokens.clone(), None);
        let p = tokens.palette;
        let root = Rect::new(0.0, 0.0, 780.0, 620.0);
        c.fill(root, 22.0, p.panel_bg);
        c.stroke(root, 22.0, p.border, 1.0);
        for i in 0..8 {
            let r = Rect::new(12.0, 16.0 + i as f32 * 44.0, 176.0, 36.0);
            if i == 1 { c.fill(r, 8.0, p.pill_bg); }
            c.text(r.inset(12.0, 0.0), format!("Section {i}"), FontRole::Body, p.text, Align::Left);
        }
        for card in 0..2 { c.fill(Rect::new(204.0, 16.0 + card as f32 * 300.0, 560.0, 288.0), 12.0, p.pill_bg); }
        for row in 0..10 {
            let y = 28.0 + row as f32 * 58.0;
            let r = Rect::new(216.0, y, 536.0, 54.0);
            if row == hover { c.with_transform(r, 1.0, (0.0, -1.0), |c| c.fill(r, 8.0, p.pill_hover)); }
            c.text(Rect::new(232.0, y + 6.0, 360.0, 22.0), format!("Row {row} title"), FontRole::BodyBold, p.text, Align::Left);
            c.text(Rect::new(232.0, y + 28.0, 360.0, 20.0), "Detail text", FontRole::Small, p.muted, Align::Left);
            c.progress(Rect::new(600.0, y + 23.0, 136.0, 8.0), (row as f32 * 9.0) % 100.0, p.ok);
        }
        c
    }

    fn hub_dirty(a: usize, b: usize, dpi: u32) -> RectPx {
        let row = |i: usize| RectPx::from_dip(Rect::new(216.0, 26.0 + i as f32 * 58.0, 536.0, 57.0), dpi);
        row(a).union(&row(b))
    }

    fn thumb(key: u64) -> BitmapData {
        let (width, height) = (320u32, 180u32);
        let bgra: Vec<u8> = (0..width * height).flat_map(|i| [(i % 255) as u8, (key * 20) as u8, (i / width) as u8, 0xFF]).collect();
        BitmapData { key, width, height, bgra: bgra.into() }
    }

    #[test]
    fn rect_px_union_and_frame_defaults() {
        let (a, b) = (RectPx::new(0, 0, 10, 10), RectPx::new(5, -2, 20, 4));
        assert_eq!((a.union(&b), RectPx::default().union(&b)), (RectPx::new(0, -2, 20, 10), b));
        assert!(RectPx::new(3, 3, 3, 9).is_empty() && (b.width(), b.height()) == (15, 6));
        let tokens = DesignTokens::from_config(&Config::default());
        let f = Frame::new(880, 640, 96, &tokens, &[]);
        assert_eq!((f.alpha, f.pos, f.dirty, LayeredSurface::default().has_frame()), (255, None, None, false));
    }

    #[test]
    fn ulw_squircle_redraw_p99_and_zero_amd_dlls() {
        let pacer_window = {
            let _g = crate::pacer::test_guard();
            let win = crate::pacer::test_util::TestWindow::new(64, 64);
            let token = crate::pacer::subscribe(win.0, crate::pacer::RateCap::Monitor);
            let (frames, _) = win.pump_frames(120, true);
            assert!(frames > 0, "pacer delivered frames");
            drop(token);
            win
        };
        let (gfx, tokens) = test_ctx();
        assert!(tokens.corner_smoothing >= 0.6);
        let c = squircle_scene(&tokens);
        assert!(c.cmds.iter().any(|x| matches!(x, Cmd::FillRect { radius, .. } if *radius == 22.0)));
        assert_gate("squircles", &gfx, &tokens, &c.cmds);
        drop(pacer_window);
    }

    #[test]
    fn ulw_transform_p99() {
        let (gfx, tokens) = test_ctx();
        let c = squircle_scene(&tokens);
        let window = BenchWindow::new();
        let mut surf = LayeredSurface::default();
        assert!(!surf.transform(window.0, Some((0, 0)), 255));
        surf.present(&gfx, window.0, &Frame::new(880, 640, 96, &tokens, &c.cmds)).unwrap();
        check_p99("ULW transform 880x640", 0.3, false, true, || {
            (0..300).map(|i| {
                let t0 = Instant::now();
                assert!(surf.transform(window.0, Some((i % 7, i % 5)), (128 + i % 128) as u8));
                t0.elapsed().as_secs_f64() * 1000.0
            }).collect()
        });
    }

    #[test]
    fn hub_1560x1240_dirty_p99() {
        const DPI: u32 = 192;
        let (gfx, tokens) = test_ctx();
        let scenes = [hub_scene(&tokens, 3), hub_scene(&tokens, 4)];
        let window = BenchWindow::sized(1560, 1240);
        let mut surf = LayeredSurface::default();
        assert_eq!(surf.present(&gfx, window.0, &Frame::new(1560, 1240, DPI, &tokens, &scenes[0].cmds)).unwrap(), Presented::Full);
        let dirty = hub_dirty(3, 4, DPI);
        check_p99("ULW 1560x1240 @200% dirty", 4.0, true, false, || {
            (0..300).map(|i| {
                let f = Frame { dirty: Some(dirty), ..Frame::new(1560, 1240, DPI, &tokens, &scenes[i % 2].cmds) };
                let t0 = Instant::now();
                let out = surf.present(&gfx, window.0, &f).unwrap();
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                assert!(matches!(out, Presented::Dirty(_)), "{out:?}");
                ms
            }).collect()
        });
    }

    #[test]
    fn dirty_presents_match_a_full_redraw_without_seams() {
        let _guard = (BENCH_LOCK.lock(), crate::pacer::test_guard());
        let (gfx, tokens) = test_ctx();
        for dpi in [96u32, 144, 192] {
            let s = dpi as f32 / 96.0;
            let (w, h) = ((780.0 * s).ceil() as i32, (620.0 * s).ceil() as i32);
            let (a, b, dirty) = (hub_scene(&tokens, 3), hub_scene(&tokens, 4), hub_dirty(3, 4, dpi));
            let (win, other) = (BenchWindow::sized(w, h), BenchWindow::sized(w, h));
            let (mut surf, mut reference) = (LayeredSurface::default(), LayeredSurface::default());
            surf.present(&gfx, win.0, &Frame::new(w, h, dpi, &tokens, &a.cmds)).unwrap();
            let out = surf.present(&gfx, win.0, &Frame { dirty: Some(dirty), ..Frame::new(w, h, dpi, &tokens, &b.cmds) }).unwrap();
            assert_eq!(out, Presented::Dirty(RectPx::new(dirty.l - 1, dirty.t - 1, dirty.r + 1, dirty.b + 1)));
            reference.present(&gfx, other.0, &Frame::new(w, h, dpi, &tokens, &b.cmds)).unwrap();
            let worst = worst_channel_diff(
                &read_dib(surf.target.dib.as_ref().unwrap(), 0xFFFF_FFFF),
                &read_dib(reference.target.dib.as_ref().unwrap(), 0xFFFF_FFFF),
                4,
            );
            assert!(worst <= 1, "{dpi} dpi: dirty frame differs from a full redraw by {worst}");
        }
    }

    fn retained_pixels(surf: &RetainedSurface) -> Vec<u32> {
        read_dib(surf.target.dib.as_ref().unwrap(), 0x00FF_FFFF)
    }

    const BAR_PILLS: [(f32, f32, &str); 9] = [
        (8.0, 36.0, "\u{E700}"), (52.0, 220.0, "Visual Studio Code"), (1100.0, 150.0, "Thu 3 Dec · 14:05"),
        (1256.0, 34.0, "\u{E722}"), (1296.0, 180.0, "Recording 00:12"), (2140.0, 96.0, "\u{E7E8} Game"),
        (2242.0, 34.0, "\u{E946}"), (2282.0, 120.0, "Wi-Fi  72%"), (2408.0, 144.0, "\u{E995}  42%  \u{E83F}"),
    ];

    fn bar_scene(tokens: &DesignTokens, hover: usize) -> Canvas<u32> {
        let mut c: Canvas<u32> = Canvas::new(tokens.clone(), None);
        let (p, h) = (tokens.palette, 64.0 / 1.5);
        c.fill(Rect::new(0.0, 0.0, 2560.0, h), 0.0, p.panel_bg);
        for (i, (x, w, label)) in BAR_PILLS.iter().enumerate() {
            let r = Rect::new(*x, 5.0, *w, h - 10.0);
            c.pill(r, if i == hover { 1.0 } else { 0.0 }, p.accent);
            c.text(r.inset(8.0, 0.0), *label, if label.chars().count() <= 2 { FontRole::Icon } else { FontRole::Bar }, p.text, Align::Center);
        }
        c
    }

    fn bar_dirty(a: usize, b: usize, dpi: u32) -> RectPx {
        let pill = |i: usize| RectPx::from_dip(Rect::new(BAR_PILLS[i].0 - 2.0, 5.0, BAR_PILLS[i].1 + 4.0, 64.0 / 1.5 - 10.0), dpi);
        pill(a).union(&pill(b))
    }

    fn settings_scene(tokens: &DesignTokens, hover: usize) -> Canvas<u32> {
        let mut c: Canvas<u32> = Canvas::new(tokens.clone(), None);
        let p = tokens.palette;
        c.fill(Rect::new(0.0, 0.0, 960.0, 680.0), 0.0, p.panel_bg);
        for i in 0..9 {
            let r = Rect::new(12.0, 16.0 + i as f32 * 40.0, 200.0, 36.0);
            if i == 2 { c.fill(r, 8.0, p.pill_bg); }
            c.text(r.inset(12.0, 0.0), format!("Section {i}"), FontRole::Body, p.text, Align::Left);
        }
        c.fill(Rect::new(236.0, 16.0, 680.0, 300.0), 12.0, p.pill_bg);
        c.fill(Rect::new(236.0, 336.0, 680.0, 330.0), 12.0, p.pill_bg);
        for row in 0..11 {
            let y = 24.0 + row as f32 * 56.0 + if row > 4 { 40.0 } else { 0.0 };
            let r = Rect::new(244.0, y, 664.0, 52.0);
            if row == hover { c.fill(r, 8.0, p.pill_hover); }
            c.text(Rect::new(260.0, y + 6.0, 400.0, 22.0), format!("Setting {row}"), FontRole::Body, p.text, Align::Left);
            c.text(Rect::new(260.0, y + 28.0, 400.0, 18.0), "What this changes", FontRole::Small, p.muted, Align::Left);
            let _ = Toggle::new(row % 2 == 0).draw(&mut c, Rect::new(852.0, y + 14.0, 40.0, 24.0), Some(row as u32));
        }
        c
    }

    fn retained_round(gfx: &Gfx, tokens: &DesignTokens, size: (i32, i32), dpi: u32, scenes: &[Vec<Cmd>; 2], dirty: RectPx) -> Vec<f64> {
        let (mut surf, dst, bg) = (RetainedSurface::default(), DibBuffer::new(size.0, size.1).unwrap(), tokens.palette.panel_bg);
        surf.render(gfx, size, dpi, tokens, bg, &scenes[0], None).unwrap();
        let rc = RECT { left: dirty.l - 1, top: dirty.t - 1, right: dirty.r + 1, bottom: dirty.b + 1 };
        (0..300).map(|i| {
            let t0 = Instant::now();
            let out = surf.render(gfx, size, dpi, tokens, bg, &scenes[i % 2], Some(dirty)).unwrap();
            assert!(surf.blit(dst.mem_dc, rc));
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            assert!(matches!(out, Presented::Dirty(_)), "{out:?}");
            ms
        }).collect()
    }

    #[test]
    fn retained_dirty_renders_match_a_full_render_without_seams() {
        let _guard = (BENCH_LOCK.lock(), crate::pacer::test_guard());
        let (gfx, tokens) = test_ctx();
        let bg = tokens.palette.panel_bg;
        for dpi in [96u32, 144, 192] {
            let s = dpi as f32 / 96.0;
            let (w, h) = ((780.0 * s).ceil() as i32, (620.0 * s).ceil() as i32);
            let (a, b, dirty) = (hub_scene(&tokens, 3), hub_scene(&tokens, 4), hub_dirty(3, 4, dpi));
            let (mut surf, mut reference) = (RetainedSurface::default(), RetainedSurface::default());
            assert!(!surf.blit(HDC::default(), RECT { left: 0, top: 0, right: 10, bottom: 10 }));
            assert_eq!(surf.render(&gfx, (w, h), dpi, &tokens, bg, &a.cmds, Some(dirty)).unwrap(), Presented::Full);
            assert_eq!(
                surf.render(&gfx, (w, h), dpi, &tokens, bg, &b.cmds, Some(dirty)).unwrap(),
                Presented::Dirty(RectPx::new(dirty.l - 1, dirty.t - 1, dirty.r + 1, dirty.b + 1))
            );
            reference.render(&gfx, (w, h), dpi, &tokens, bg, &b.cmds, None).unwrap();
            let got = retained_pixels(&surf);
            assert!(worst_channel_diff(&got, &retained_pixels(&reference), 3) <= 1);
            assert_eq!(got[0], (((bg >> 24) & 0xFF) << 16) | (((bg >> 16) & 0xFF) << 8) | ((bg >> 8) & 0xFF));
        }
        let (a, b) = (bar_scene(&tokens, 1), bar_scene(&tokens, 2));
        let (mut surf, mut reference) = (RetainedSurface::default(), RetainedSurface::default());
        surf.render(&gfx, (3840, 64), 144, &tokens, bg, &a.cmds, None).unwrap();
        surf.render(&gfx, (3840, 64), 144, &tokens, bg, &b.cmds, Some(bar_dirty(1, 2, 144))).unwrap();
        reference.render(&gfx, (3840, 64), 144, &tokens, bg, &b.cmds, None).unwrap();
        assert!(worst_channel_diff(&retained_pixels(&surf), &retained_pixels(&reference), 3) <= 1);
    }

    #[test]
    fn retained_surface_forces_full_renders_when_dirty_is_unsafe_and_blits() {
        let _guard = (BENCH_LOCK.lock(), crate::pacer::test_guard());
        let (gfx, tokens) = test_ctx();
        let (c, mut surf, small) = (squircle_scene(&tokens), RetainedSurface::default(), Some(RectPx::new(10, 10, 50, 50)));
        for (size, dpi, dirty, want) in [
            ((880, 640), 96, small, Presented::Full),
            ((880, 640), 96, small, Presented::Dirty(RectPx::new(9, 9, 51, 51))),
            ((880, 640), 96, None, Presented::Full),
            ((880, 640), 96, Some(RectPx::new(0, 0, 880, 400)), Presented::Full),
            ((880, 640), 120, small, Presented::Full),
            ((900, 640), 120, small, Presented::Full),
            ((900, 640), 120, Some(RectPx::new(5, 5, 5, 5)), Presented::Dirty(RectPx::default())),
        ] {
            assert_eq!(surf.render(&gfx, size, dpi, &tokens, 0x1020_30FF, &c.cmds, dirty).unwrap(), want);
        }
        assert!(surf.has_frame() && surf.failures() == 0 && !surf.should_retry());
        surf.reset();
        assert!(!surf.has_frame());
        assert_eq!(surf.render(&gfx, (900, 640), 120, &tokens, 0, &c.cmds, small).unwrap(), Presented::Full);
        let dst = DibBuffer::new(900, 640).unwrap();
        assert!(surf.blit(dst.mem_dc, RECT { left: 100, top: 100, right: 300, bottom: 200 }));
        assert!(surf.blit(dst.mem_dc, RECT { left: -50, top: 600, right: 2000, bottom: 9000 }));
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "1.0 ms gate is a release-build gate")]
    fn retained_bar_pill_dirty_p99() {
        let (gfx, tokens) = test_ctx();
        let scenes = [bar_scene(&tokens, 1).cmds, bar_scene(&tokens, 2).cmds];
        let dirty = bar_dirty(1, 2, 144);
        check_p99("Retained bar 3840x64 @150% pill dirty", 1.0, true, false, || {
            retained_round(&gfx, &tokens, (3840, 64), 144, &scenes, dirty)
        });
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "4.0 ms gate is a release-build gate")]
    fn settings_200_dirty_p99() {
        const DPI: u32 = 192;
        let (gfx, tokens) = test_ctx();
        let scenes = [settings_scene(&tokens, 3).cmds, settings_scene(&tokens, 4).cmds];
        let row = |i: usize| RectPx::from_dip(Rect::new(242.0, 24.0 + i as f32 * 56.0, 668.0, 52.0), DPI);
        let dirty = row(3).union(&row(4));
        check_p99("Retained settings 1920x1360 @200% row dirty", 4.0, true, false, || {
            retained_round(&gfx, &tokens, (1920, 1360), DPI, &scenes, dirty)
        });
    }

    #[test]
    fn full_present_is_forced_when_dirty_is_unsafe() {
        let _guard = (BENCH_LOCK.lock(), crate::pacer::test_guard());
        let (gfx, tokens) = test_ctx();
        let (c, window, mut surf, small) = (squircle_scene(&tokens), BenchWindow::new(), LayeredSurface::default(), Some(RectPx::new(10, 10, 50, 50)));
        for (w, h, dpi, dirty, want) in [
            (880, 640, 96, small, Presented::Full),
            (880, 640, 96, small, Presented::Dirty(RectPx::new(9, 9, 51, 51))),
            (880, 640, 96, None, Presented::Full),
            (880, 640, 96, Some(RectPx::new(0, 0, 880, 400)), Presented::Full),
            (880, 640, 120, small, Presented::Full),
            (900, 640, 120, small, Presented::Full),
            (900, 640, 120, Some(RectPx::new(-20, 600, 40, 700)), Presented::Dirty(RectPx::new(0, 599, 41, 640))),
            (900, 640, 120, Some(RectPx::new(5, 5, 5, 5)), Presented::Dirty(RectPx::default())),
        ] {
            assert_eq!(surf.present(&gfx, window.0, &Frame { dirty, ..Frame::new(w, h, dpi, &tokens, &c.cmds) }).unwrap(), want);
        }
        assert!(!surf.transform(HWND(std::ptr::null_mut()), None, 255));
        assert_eq!(surf.present(&gfx, window.0, &Frame { dirty: small, ..Frame::new(900, 640, 120, &tokens, &c.cmds) }).unwrap(), Presented::Full);
        assert_eq!(surf.ulw_failures(), 0);
    }

    #[test]
    fn failed_commits_are_reported_and_recover_in_full() {
        let _guard = (BENCH_LOCK.lock(), crate::pacer::test_guard());
        let (gfx, tokens) = test_ctx();
        let (c, window, mut surf) = (squircle_scene(&tokens), BenchWindow::new(), LayeredSurface::default());
        surf.present(&gfx, window.0, &Frame::new(880, 640, 96, &tokens, &c.cmds)).unwrap();
        // SAFETY: resizes our own hidden window so `ULW_EX_NORESIZE` rejects a dirty commit.
        unsafe { SetWindowPos(window.0, None, 0, 0, 400, 300, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE).unwrap(); }
        let dirty = Frame { dirty: Some(RectPx::new(10, 10, 60, 60)), ..Frame::new(880, 640, 96, &tokens, &c.cmds) };
        assert_eq!(surf.present(&gfx, window.0, &dirty).unwrap(), Presented::Full);
        assert!(surf.ulw_failures() == 1 && surf.last_ulw_error().is_some() && ulw_failures() >= 1 && surf.has_frame());
        assert!(matches!(surf.present(&gfx, window.0, &dirty).unwrap(), Presented::Dirty(_)));
        let dead = BenchWindow::new();
        let hwnd = dead.0;
        drop(dead);
        let mut s2 = LayeredSurface::default();
        assert!(s2.present(&gfx, hwnd, &Frame::new(880, 640, 96, &tokens, &c.cmds)).is_err());
        assert!(!s2.has_frame() && s2.last_ulw_error().is_some());
    }

    #[test]
    fn ulw_rounded_thumbnails_p99() {
        let (gfx, tokens) = test_ctx();
        let mut c = squircle_scene(&tokens);
        for i in 0..12u64 {
            let r = Rect::new(228.0 + (i % 4) as f32 * 156.0, 28.0 + (i / 4) as f32 * 204.0, 148.0, 84.0);
            c.bitmap_rounded(r, 10.0, thumb(i + 1));
        }
        assert_eq!(c.cmds.iter().filter(|x| matches!(x, Cmd::BitmapRounded { .. })).count(), 12);
        assert_gate("squircles + 12 rounded thumbnails", &gfx, &tokens, &c.cmds);
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "4.0 ms gate is a release-build gate; debug p50 is ~3.5 ms")]
    fn bench_transformed_880x640_p99() {
        let (gfx, tokens) = test_ctx();
        let mut c: Canvas<u32> = Canvas::new(tokens.clone(), None);
        c.with_transform(Rect::new(0.0, 0.0, 880.0, 640.0), 0.975, (0.0, 10.0), |c| {
            c.cmds.extend(squircle_scene(&tokens).cmds);
            for i in 0..30u32 {
                let r = Rect::new(228.0 + (i % 3) as f32 * 210.0, 24.0 + (i / 3) as f32 * 60.0, 196.0, 34.0);
                let style = [ButtonStyle::Primary, ButtonStyle::Secondary, ButtonStyle::Ghost][i as usize % 3];
                c.with_transform(r, if i % 4 == 0 { 0.985 } else { 1.0 }, (0.0, -1.0), |c| {
                    Button::new("Button item", style).icon("\u{E74E}").glow(1.0).press(if i % 4 == 0 { 0.6 } else { 0.0 }).draw(c, r, Some(i));
                });
            }
        });
        assert_eq!(c.cmds.iter().filter(|x| matches!(x, Cmd::PushTransform { .. })).count(), 31);
        crate::scene::assert_transforms_balanced(&c.cmds);
        assert_gate("transformed root + 30 transformed items", &gfx, &tokens, &c.cmds);
    }

    fn render_64(gfx: &Gfx, res: &mut TargetResources, transform: Matrix3x2, frames: &[&[Cmd]]) -> Vec<u32> {
        let mut tokens = DesignTokens::from_config(&Config::default());
        tokens.corner_smoothing = 0.6;
        let dib = DibBuffer::new(64, 64).unwrap();
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0, dpiY: 96.0, ..Default::default()
        };
        let rc = RECT { left: 0, top: 0, right: 64, bottom: 64 };
        // SAFETY: software target bound to a live 64x64 DIB.
        unsafe {
            let dc = gfx.factory.CreateDCRenderTarget(&props).unwrap();
            dc.BindDC(dib.mem_dc, &rc).unwrap();
            let rt: ID2D1RenderTarget = dc.cast().unwrap();
            rt.SetTransform(&transform);
            for cmds in frames {
                render_cmds(gfx, &rt, res, &tokens, 0, cmds).unwrap();
            }
            let mut after = Matrix3x2::identity();
            rt.GetTransform(&mut after);
            assert_eq!(after, transform, "active transform restored");
        }
        read_dib(&dib, 0xFFFF_FFFF)
    }

    fn render(cmds: &[Cmd], transform: Matrix3x2) -> Vec<u32> {
        let gfx = Gfx::new().unwrap();
        render_64(&gfx, &mut TargetResources::default(), transform, &[cmds])
    }

    fn every_shape(x: f32, y: f32, radius: f32) -> Vec<Vec<Cmd>> {
        let rect = Rect::new(x, y, 40.0, 40.0);
        let bitmap = BitmapData {
            key: 7, width: 2, height: 2,
            bgra: [[0, 0, 0xFF, 0xFF], [0, 0xFF, 0, 0xFF], [0xFF, 0, 0, 0xFF], [0xFF; 4]].concat().into(),
        };
        vec![
            vec![Cmd::FillRect { rect, radius, color: 0xFF80_40FF }],
            vec![Cmd::StrokeRect { rect, radius, color: 0xFF80_40FF, width: 2.0 }],
            vec![Cmd::GradRect { rect, radius, c0: 0xFF00_00FF, c1: 0x0000_FFFF, vertical: true }],
            vec![Cmd::GradRect { rect, radius, c0: 0xFF00_00FF, c1: 0x0000_FFFF, vertical: false }],
            vec![Cmd::BitmapRounded { rect, radius, bitmap }],
        ]
    }

    #[test]
    fn transforms_compose_with_origin_and_restore() {
        for shape in every_shape(0.0, 0.0, 14.0) {
            let wrap = |dx: f32, dy: f32| {
                let mut v = vec![Cmd::PushTransform { cx: 0.0, cy: 0.0, scale: 1.0, dx, dy }];
                v.extend(shape.iter().cloned());
                v.push(Cmd::PopTransform);
                v
            };
            let want = render(&shape, Matrix3x2::translation(12.0, 8.0));
            assert_eq!(render(&wrap(12.0, 8.0), Matrix3x2::identity()), want);
            assert_eq!(render(&wrap(6.0, 4.0), Matrix3x2::translation(6.0, 4.0)), want);
        }
        let px = render(&[
            Cmd::PushTransform { cx: 0.0, cy: 0.0, scale: 1.0, dx: 20.0, dy: 0.0 },
            Cmd::PushClip(Rect::new(0.0, 0.0, 10.0, 64.0)),
            Cmd::FillRect { rect: Rect::new(0.0, 0.0, 64.0, 64.0), radius: 0.0, color: 0xFFFF_FFFF },
            Cmd::PopClip,
        ], Matrix3x2::identity());
        assert_eq!((px[32 * 64 + 25] >> 24, px[32 * 64 + 5] >> 24, px[32 * 64 + 35] >> 24), (0xFF, 0, 0));
    }

    #[test]
    fn shapes_compose_with_an_outer_transform() {
        for radius in [0.0, 4.0, 14.0] {
            for (a, b) in every_shape(12.0, 8.0, radius).iter().zip(&every_shape(0.0, 0.0, radius)) {
                let want = render(a, Matrix3x2::identity());
                assert!(want.iter().any(|p| *p != 0) && want == render(b, Matrix3x2::translation(12.0, 8.0)));
            }
        }
    }

    #[test]
    fn rounded_bitmaps_fill_their_rect_and_lose_only_the_corners() {
        let px = render(&every_shape(12.0, 8.0, 14.0)[4], Matrix3x2::identity());
        let at = |x: usize, y: usize| px[y * 64 + x];
        for (x, y) in [(12, 8), (51, 8), (12, 47), (51, 47), (5, 30), (58, 30)] { assert_eq!(at(x, y) >> 24, 0); }
        assert_eq!((at(16, 16), at(47, 16), at(16, 39), at(47, 39)), (0xFFFF_0000, 0xFF00_FF00, 0xFF00_00FF, 0xFFFF_FFFF));
        for y in 26..30 { assert!(at(12, y) >> 24 == 0xFF && at(51, y) >> 24 == 0xFF); }
    }

    #[test]
    fn gradients_span_the_shape_wherever_it_is() {
        for (k, (ax, ay), (bx, by)) in [(2, (32, 10), (32, 45)), (3, (14, 28), (49, 28))] {
            let px = render(&every_shape(12.0, 8.0, 14.0)[k], Matrix3x2::identity());
            let (first, last) = (px[ay * 64 + ax], px[by * 64 + bx]);
            assert!((first >> 16) & 0xFF > 0xC0 && first & 0xFF < 0x40);
            assert!((last >> 16) & 0xFF < 0x40 && last & 0xFF > 0xC0);
        }
    }

    fn solid(key: u64, w: u32, h: u32, bgra: [u8; 4]) -> Arc<BitmapData> {
        Arc::new(BitmapData { key, width: w, height: h, bgra: bgra.repeat((w * h) as usize).into() })
    }

    #[test]
    fn bitmap_live_keeps_one_bitmap_per_slot_and_uploads_only_new_generations() {
        let (gfx, mut res, rect) = (Gfx::new().unwrap(), TargetResources::default(), Rect::new(0.0, 0.0, 64.0, 64.0));
        let live = |gen: u64, bmp: &Arc<BitmapData>, src: Option<Rect>| vec![Cmd::BitmapLive { rect, src, slot: 9, gen, bitmap: bmp.clone() }];
        let (red, blue) = (solid(1, 8, 8, [0, 0, 0xFF, 0xFF]), solid(2, 8, 8, [0xFF, 0, 0, 0xFF]));
        assert_eq!(render_64(&gfx, &mut res, Matrix3x2::identity(), &[&live(1, &red, None)])[32 * 64 + 32], 0xFFFF_0000);
        assert_eq!((res.live_creates, res.live_uploads), (1, 0));
        assert_eq!(render_64(&gfx, &mut res, Matrix3x2::identity(), &[&live(1, &red, None), &live(1, &red, None)])[32 * 64 + 32], 0xFFFF_0000);
        assert_eq!((res.live_creates, res.live_uploads), (1, 0));
        assert_eq!(render_64(&gfx, &mut res, Matrix3x2::identity(), &[&live(2, &blue, None)])[32 * 64 + 32], 0xFF00_00FF);
        assert!(res.live_creates == 1 && res.live_uploads == 1 && res.bitmaps.is_empty());

        let halves: Vec<u8> = (0..64).flat_map(|i| if i % 8 < 4 { [0, 0, 0xFF, 0xFF] } else { [0, 0xFF, 0, 0xFF] }).collect();
        let quads = Arc::new(BitmapData { key: 3, width: 8, height: 8, bgra: halves.into() });
        let px = render_64(&gfx, &mut res, Matrix3x2::identity(), &[&live(3, &quads, None)]);
        assert_eq!((res.live_creates, res.live_uploads, px[32 * 64 + 8], px[32 * 64 + 56]), (1, 2, 0xFFFF_0000, 0xFF00_FF00));
        let px = render_64(&gfx, &mut res, Matrix3x2::identity(), &[&live(3, &quads, Some(Rect::new(4.0, 0.0, 4.0, 8.0)))]);
        assert!(px[32 * 64 + 32] == 0xFF00_FF00 && px.iter().all(|p| (p >> 8) & 0xFF >= 0x80));
        render_64(&gfx, &mut res, Matrix3x2::identity(), &[&live(5, &solid(4, 2, 2, [0, 0xFF, 0, 0xFF]), None)]);
        assert_eq!((res.live_creates, res.live_uploads), (2, 2));
        assert!(render_64(&gfx, &mut res, Matrix3x2::identity(), &[&live(3, &quads, Some(Rect::new(20.0, 20.0, 2.0, 2.0)))]).iter().all(|p| *p == 0));
        let mut faded = live(4, &quads, None);
        crate::scene::fade(&mut faded, 0.3);
        assert!(faded.is_empty());
    }

    fn grad_stroke(angle_deg: f32, alpha: u8, live: bool) -> Vec<Cmd> {
        let a = |c: u32| (c & 0xFFFF_FF00) | u32::from(alpha);
        vec![Cmd::GradStrokeRect {
            rect: Rect::new(4.0, 4.0, 56.0, 56.0), radius: 12.0, width: 4.0, angle_deg,
            stops: [(0.0, a(0xFF00_00FF)), (0.33, a(0x00FF_00FF)), (0.66, a(0x0000_FFFF)), (1.0, a(0xFFFF_FFFF))],
            live,
        }]
    }

    #[test]
    fn grad_stroke_rect_paints_a_rotated_four_stop_perimeter_and_reuses_its_brush() {
        let (gfx, mut res) = (Gfx::new().unwrap(), TargetResources::default());
        let at = |px: &[u32], x: usize, y: usize| px[y * 64 + x];
        let px = render_64(&gfx, &mut res, Matrix3x2::identity(), &[&grad_stroke(0.0, 0xFF, false)]);
        let (left, right) = (at(&px, 5, 32), at(&px, 58, 32));
        assert!((left >> 16) & 0xFF > 0xC0 && left & 0xFF < 0x60 && right & 0xFF > 0xC0 && (right >> 8) & 0xFF > 0xC0);
        assert_eq!((at(&px, 32, 32), at(&px, 4, 4) >> 24, at(&px, 32, 4) >> 24), (0, 0, 0xFF));
        let px = render_64(&gfx, &mut res, Matrix3x2::identity(), &[&grad_stroke(180.0, 0xFF, false)]);
        assert!((at(&px, 58, 32) >> 16) & 0xFF > 0xC0 && at(&px, 58, 32) & 0xFF < 0x60);
        let px = render_64(&gfx, &mut res, Matrix3x2::identity(), &[&grad_stroke(90.0, 0xFF, true)]);
        assert!((at(&px, 32, 5) >> 16) & 0xFF > 0xC0 && at(&px, 32, 58) & 0xFF > 0xC0);
        let px = render_64(&gfx, &mut res, Matrix3x2::identity(), &[&grad_stroke(37.0, 0x80, false), &grad_stroke(211.0, 0x20, true)]);
        assert!(res.grad4_builds == 1 && (1..0x40).contains(&(at(&px, 32, 5) >> 24)));
        let px = render_64(&gfx, &mut res, Matrix3x2::identity(), &[&grad_stroke(0.0, 0, false)]);
        assert!(px.iter().all(|p| *p == 0) && res.grad4_builds == 1);
    }

    fn aura_scene(tokens: &DesignTokens, frame: crate::motion::AuraFrame, live: bool) -> Canvas<u32> {
        let mut c = squircle_scene(tokens);
        crate::widgets::draw_luminous_aura(&mut c, Rect::new(216.0, 16.0, 648.0, 196.0), 12.0, frame, live);
        c
    }

    #[test]
    fn ulw_luminous_aura_p99() {
        let (gfx, tokens) = test_ctx();
        let peak = crate::motion::AuraFrame { intensity: 1.0, angle_deg: 40.0, bloom: 1.0 };
        let c = aura_scene(&tokens, peak, false);
        assert_eq!(c.cmds.iter().filter(|k| matches!(k, Cmd::GradStrokeRect { .. })).count(), 3);
        crate::widgets::test_util::assert_no_circles(&c.cmds);
        assert_gate("squircles + luminous aura (settled squircle)", &gfx, &tokens, &c.cmds);
        assert_gate("squircles + luminous aura (live)", &gfx, &tokens, &aura_scene(&tokens, peak, true).cmds);
    }

    #[test]
    fn ulw_aura_bloom_frames_p99_and_settle_to_zero_hz() {
        let (gfx, tokens) = test_ctx();
        let (window, mut surf, mut aura) = (BenchWindow::new(), LayeredSurface::default(), crate::motion::AuraBloom::default());
        let mut present = |aura: &crate::motion::AuraBloom| {
            let c = aura_scene(&tokens, aura.frame(), aura.is_moving());
            let t0 = Instant::now();
            surf.present_cmds(&gfx, window.0, 880, 640, 96, &tokens, 0, &c.cmds, None, 255).unwrap();
            t0.elapsed().as_secs_f64() * 1000.0
        };
        aura.trigger();
        present(&aura);
        check_p99("ULW 880x640 aura bloom frames", 4.0, true, false, || {
            (0..300).map(|_| { if !aura.step(1.0 / 60.0) { aura.trigger(); } present(&aura) }).collect()
        });
        while aura.step(1.0 / 60.0) {}
        assert!(!aura.is_moving() && !aura.step(1.0 / 60.0));
        assert!(!aura_scene(&tokens, aura.frame(), false).cmds.iter().any(|k| matches!(k, Cmd::GradStrokeRect { .. })));
    }

    const SCROLL_VIEW: Rect = Rect::new(236.0, 64.0, 680.0, 600.0);

    fn list_scene(tokens: &DesignTokens, scroll: f32) -> Canvas<u32> {
        let mut c: Canvas<u32> = Canvas::new(tokens.clone(), None);
        let p = tokens.palette;
        c.fill(Rect::new(0.0, 0.0, 960.0, 680.0), 0.0, p.panel_bg);
        c.text(Rect::new(236.0, 16.0, 400.0, 32.0), "Downloads", FontRole::Title, p.text, Align::Left);
        VirtualList::new(40, 44.0).draw(&mut c, SCROLL_VIEW, scroll, |c, i, r| {
            if i % 2 == 0 { c.fill(r.inset(4.0, 2.0), 8.0, p.pill_bg); }
            c.text(Rect::new(r.x + 16.0, r.y + 4.0, 400.0, 20.0), format!("Report {i}.pdf"), FontRole::Body, p.text, Align::Left);
            c.text(Rect::new(r.x + 16.0, r.y + 24.0, 400.0, 16.0), "2.4 MB", FontRole::Small, p.muted, Align::Left);
        });
        c
    }

    #[test]
    fn retained_scroll_moves_rows_and_repaints_only_the_exposed_strip() {
        let _guard = (BENCH_LOCK.lock(), crate::pacer::test_guard());
        let (gfx, tokens) = test_ctx();
        let bg = tokens.palette.panel_bg;
        assert_eq!(RetainedSurface::default().scroll(RectPx::new(0, 0, 10, 10), 5), None);
        for dpi in [96u32, 144, 192] {
            let s = dpi as f32 / 96.0;
            let (size, view, dpx) = (((960.0 * s) as i32, (680.0 * s) as i32), RectPx::from_dip(SCROLL_VIEW, dpi), (22.0 * s) as i32);
            let mut surf = RetainedSurface::default();
            surf.render(&gfx, size, dpi, &tokens, bg, &list_scene(&tokens, 0.0).cmds, None).unwrap();
            for (dy, scroll, want_strip) in [
                (-dpx, 22.0, RectPx::new(view.l, view.b - dpx, view.r, view.b)),
                (dpx, 0.0, RectPx::new(view.l, view.t, view.r, view.t + dpx)),
            ] {
                let strip = surf.scroll(view, dy).unwrap();
                assert_eq!(strip, want_strip);
                let out = surf.render(&gfx, size, dpi, &tokens, bg, &list_scene(&tokens, scroll).cmds, Some(strip)).unwrap();
                assert!(matches!(out, Presented::Dirty(_)));
                let mut reference = RetainedSurface::default();
                reference.render(&gfx, size, dpi, &tokens, bg, &list_scene(&tokens, scroll).cmds, None).unwrap();
                assert!(worst_channel_diff(&retained_pixels(&surf), &retained_pixels(&reference), 3) <= 1);
            }
            assert_eq!(surf.scroll(view, 0), Some(RectPx::default()));
            assert_eq!(surf.scroll(view, view.height() + 5), Some(view));
            assert_eq!(surf.scroll(RectPx::new(-50, -50, -10, -10), 4), None);
            assert_eq!(surf.scroll(RectPx::new(view.l, view.t, view.r, size.1 + 100), -4).unwrap().b, size.1);
        }
        let mut surf = RetainedSurface::default();
        surf.render(&gfx, (400, 300), 96, &tokens, bg, &list_scene(&tokens, 0.0).cmds, None).unwrap();
        let before = retained_pixels(&surf);
        assert_eq!(surf.scroll(RectPx::new(0, 100, 400, 300), -10), Some(RectPx::new(0, 290, 400, 300)));
        let after = retained_pixels(&surf);
        assert_eq!((&after[100 * 400..101 * 400], &after[50 * 400..51 * 400]), (&before[110 * 400..111 * 400], &before[50 * 400..51 * 400]));
        assert!(after[295 * 400..296 * 400].iter().all(|p| *p == 0));
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "4.0 ms gate is a release-build gate")]
    fn retained_scroll_strip_200_p99() {
        const DPI: u32 = 192;
        let (gfx, tokens) = test_ctx();
        let (bg, size, view) = (tokens.palette.panel_bg, (1920, 1360), RectPx::from_dip(SCROLL_VIEW, DPI));
        let scenes = [list_scene(&tokens, 0.0).cmds, list_scene(&tokens, 22.0).cmds];
        let (dst, mut surf) = (DibBuffer::new(size.0, size.1).unwrap(), RetainedSurface::default());
        surf.render(&gfx, size, DPI, &tokens, bg, &scenes[0], None).unwrap();
        let rc = RECT { left: view.l, top: view.t, right: view.r, bottom: view.b };
        check_p99("Retained list 1920x1360 @200% scroll 44px + strip", 4.0, true, false, || {
            (0..300).map(|i| {
                let t0 = Instant::now();
                let strip = surf.scroll(view, if i % 2 == 0 { -44 } else { 44 }).unwrap();
                let out = surf.render(&gfx, size, DPI, &tokens, bg, &scenes[(i + 1) % 2], Some(strip)).unwrap();
                assert!(surf.blit(dst.mem_dc, rc));
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                assert!(matches!(out, Presented::Dirty(_)), "{out:?}");
                ms
            }).collect()
        });
    }
}
