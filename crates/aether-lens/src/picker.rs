//! Interactive 11x11 magnified pixel colour eyedropper (`--pick`, `Win+Alt+C`).
//!
//! Click copies `#RRGGBB`, Shift+click copies `rgb(...)`; Esc, right-click or blur cancel.

use std::cell::RefCell;

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetKeyState, ReleaseCapture, VK_ESCAPE, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, GetMessageW, IsWindow, KillTimer, LoadCursorW, PostQuitMessage,
    RegisterClassW, SetForegroundWindow, SetTimer, ShowWindow, TranslateMessage, IDC_CROSS, MSG,
    SW_HIDE, SW_SHOW, WM_ACTIVATEAPP, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_GETOBJECT,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_TIMER, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::capture::{self, CapturedScreen};
use crate::gesture::SelRect;
use crate::gfx2d::{self, FontCache, FrameBuf};
use crate::lens_ui::{esc_down_elsewhere, take_foreground, EscHook, TIMER_ESC_POLL, WM_LENS_CANCEL};

const GRID: i32 = 11;

struct PickerState {
    screen: CapturedScreen,
    fb: FrameBuf,
    fonts: FontCache,
    /// `surface_hi`, `border`, `text`, `muted` as `0xRRGGBB`.
    surface: u32,
    border: u32,
    text: u32,
    muted: u32,
    s: f32,
    cur_x: i32,
    cur_y: i32,
    closing: bool,
    hook: Option<EscHook>,
}

thread_local! {
    static PICK_STATE: RefCell<Option<PickerState>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut PickerState) -> R) -> Option<R> {
    PICK_STATE.with(|cell| cell.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

impl PickerState {
    fn px(&self, v: f32) -> i32 {
        (v * self.s).round() as i32
    }

    /// Loupe card (magnifier + swatch row), offset from the cursor and kept on screen.
    fn card(&self) -> SelRect {
        let cell = self.px(12.0);
        let loupe = GRID * cell;
        let (w, h) = (loupe + self.px(16.0), loupe + self.px(62.0));
        let off = self.px(24.0);
        let mut x = self.cur_x + off;
        let mut y = self.cur_y + off;
        if x + w + self.px(8.0) > self.screen.width {
            x = self.cur_x - w - off;
        }
        if y + h + self.px(8.0) > self.screen.height {
            y = self.cur_y - h - off;
        }
        SelRect { x: x.max(self.px(8.0)), y: y.max(self.px(8.0)), w, h }
    }

    fn sample(&self, x: i32, y: i32) -> (u8, u8, u8) {
        capture::sample_rgb(self.screen.bgra_bytes(), self.screen.width, self.screen.height, x, y)
    }

    fn uia_tree(&self) -> aether_ui::uia::Tree {
        let (r, g, b) = self.sample(self.cur_x, self.cur_y);
        let hex = capture::encode_hex(r, g, b);
        let rgb = capture::encode_rgb(r, g, b);
        let card = self.card();
        let rect = aether_ui::scene::Rect::new(card.x as f32, card.y as f32, card.w as f32, card.h as f32);
        let label = format!("Colour picker, {hex}, {rgb}. Click to copy, Shift+click for RGB, Escape to cancel.");
        let texts = [(rect, label.as_str())];
        let hits: [(aether_ui::scene::Rect, &'static str); 0] = [];
        aether_ui::uia::tree("Colour picker", texts.into_iter(), &hits, ((0, 0), 1.0), |_| None)
    }

    fn paint(&mut self, clip: SelRect) {
        self.fb.set_clip(clip);
        // Un-dimmed screen so sampled colours stay faithful.
        self.fb.blit_pixels(&self.screen.px, clip);
        let card = self.card();
        if card.intersect(clip).is_none() {
            return;
        }
        let (cell, pad) = (self.px(12.0), self.px(8.0));
        let rad = 12.0 * self.s;
        self.fb.fill_squircle(card, rad, self.surface, 0xFF);
        self.fb.stroke_squircle(card, rad, 1, self.border, 0xFF);
        let (bx, by) = (card.x + pad, card.y + pad);
        let half = GRID / 2;
        for dy in 0..GRID {
            for dx in 0..GRID {
                let (r, g, b) = self.sample(self.cur_x + dx - half, self.cur_y + dy - half);
                let col = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
                self.fb.fill_rect(bx + dx * cell, by + dy * cell, cell - 1, cell - 1, col);
            }
        }
        let t = self.px(2.0).max(2);
        self.fb.stroke_rect(bx + half * cell - t, by + half * cell - t, cell - 1 + 2 * t, cell - 1 + 2 * t, t, self.text);

        let (r, g, b) = self.sample(self.cur_x, self.cur_y);
        let row_y = by + GRID * cell + pad;
        let sw = self.px(24.0);
        let swatch = SelRect { x: bx, y: row_y + self.px(6.0), w: sw, h: sw };
        self.fb.fill_squircle(swatch, 6.0 * self.s, ((r as u32) << 16) | ((g as u32) << 8) | (b as u32), 0xFF);
        self.fb.stroke_squircle(swatch, 6.0 * self.s, 1, self.border, 0xFF);
        let tx = bx + sw + pad;
        let tw = card.right() - pad - tx;
        let (body, small) = (self.px(14.0), self.px(12.0));
        let hex = SelRect { x: tx, y: row_y, w: tw, h: self.px(20.0) };
        let rgb = SelRect { x: tx, y: row_y + self.px(20.0), w: tw, h: self.px(18.0) };
        self.fb.draw_text(&self.fonts, hex, &capture::encode_hex(r, g, b), self.text, true, false, body);
        self.fb.draw_text(&self.fonts, rgb, &capture::encode_rgb(r, g, b), self.muted, false, false, small);
    }
}

pub fn run() -> Result<(), String> {
    let cfg = aether_config::load_readonly().config;
    let tokens = aether_ui::high_contrast::tokens_from_config(&cfg);
    let rgb = |rgba: u32| rgba >> 8;
    // SAFETY: plain user32 query, before our window shows.
    let prev_fg = unsafe { GetForegroundWindow() };
    let screen = capture::capture_cursor_monitor()?;
    let fb = FrameBuf::new(screen.width, screen.height)?;
    let mut pt = POINT::default();
    // SAFETY: local out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let cur_x = (pt.x - screen.origin_x).clamp(0, screen.width - 1);
    let cur_y = (pt.y - screen.origin_y).clamp(0, screen.height - 1);
    let (ox, oy, w, h) = (screen.origin_x, screen.origin_y, screen.width, screen.height);
    let s = screen.dpi.max(96) as f32 / 96.0;

    PICK_STATE.with(|cell| {
        *cell.borrow_mut() = Some(PickerState {
            screen,
            fb,
            fonts: FontCache::new(),
            surface: rgb(tokens.surface_hi),
            border: rgb(tokens.palette.border),
            text: rgb(tokens.palette.text),
            muted: rgb(tokens.palette.muted),
            s,
            cur_x,
            cur_y,
            closing: false,
            hook: None,
        });
    });

    // SAFETY: standard Win32 window lifecycle on this thread.
    unsafe {
        let inst = GetModuleHandleW(None).map_err(|e| format!("hinstance: {e}"))?;
        let cls = w!("AetherLensPickerWnd");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(picker_proc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: cls,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("Colour picker · click to copy · Esc or right-click to cancel"),
            WS_POPUP,
            ox,
            oy,
            w,
            h,
            None,
            None,
            Some(inst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))?;

        let _ = ShowWindow(hwnd, SW_SHOW);
        take_foreground(hwnd);
        let hook = EscHook::install(hwnd);
        with_state(|st| st.hook = hook);
        let _ = SetTimer(Some(hwnd), TIMER_ESC_POLL, 16, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    PICK_STATE.with(|cell| cell.borrow_mut().take());
    // Copy and cancel both return focus to the app the picker was opened over.
    // SAFETY: we were the foreground window, so handing it back is allowed.
    unsafe {
        if !prev_fg.is_invalid() && IsWindow(Some(prev_fg)).as_bool() {
            let _ = SetForegroundWindow(prev_fg);
        }
    }
    Ok(())
}

fn close(hwnd: HWND) {
    let first = with_state(|st| !std::mem::replace(&mut st.closing, true)).unwrap_or(true);
    if !first {
        return;
    }
    // SAFETY: our own window; re-entrant messages are ignored through `with_state`.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
        let _ = DestroyWindow(hwnd);
    }
}

unsafe extern "system" fn picker_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_GETOBJECT => {
            if let Some(r) = aether_ui::uia::get_object(hwnd, wp, lp, || {
                // SAFETY: our own window.
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }) {
                return r;
            }
            // SAFETY: passes on the message this window procedure was called with.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_PAINT => {
            let rects = gfx2d::update_rects(hwnd);
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: WM_PAINT of our own window; `ps` is a valid out-pointer and EndPaint follows.
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let rects = if rects.is_empty() { vec![gfx2d::rect_to_sel(&ps.rcPaint)] } else { rects };
            with_state(|st| {
                for r in rects {
                    st.paint(r);
                    st.fb.present_rect(hdc, r);
                }
                aether_ui::uia::publish(hwnd, || st.uia_tree());
            });
            // SAFETY: ends the BeginPaint above with the same `ps`.
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let mx = (lp.0 & 0xFFFF) as u16 as i16 as i32;
            let my = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            // Only the old and new loupe cards change.
            let dirty = with_state(|st| {
                let old = st.card();
                st.cur_x = mx.clamp(0, st.screen.width - 1);
                st.cur_y = my.clamp(0, st.screen.height - 1);
                [old, st.card()]
            });
            for r in dirty.into_iter().flatten() {
                let rc = RECT { left: r.x - 1, top: r.y - 1, right: r.right() + 1, bottom: r.bottom() + 1 };
                // SAFETY: our own window.
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), Some(&rc), false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // SAFETY: reads key state, no pointers.
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
            with_state(|st| {
                let (r, g, b) = st.sample(st.cur_x, st.cur_y);
                let text = if shift { capture::encode_rgb(r, g, b) } else { capture::encode_hex(r, g, b) };
                let _ = capture::copy_text_clipboard(&text);
            });
            close(hwnd);
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_LENS_CANCEL | WM_CLOSE => {
            close(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            close(hwnd);
            LRESULT(0)
        }
        WM_ACTIVATEAPP if wp.0 == 0 => {
            close(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_ESC_POLL => {
            if esc_down_elsewhere(hwnd) {
                close(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: our own timer.
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ESC_POLL);
            }
            drop(with_state(|st| st.hook.take()));
            // SAFETY: posts WM_QUIT to this window's own thread message queue.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: passes on the message this window procedure was called with.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn picker_uses_palette_tokens_only() {
        let src = include_str!("picker.rs");
        let body = &src[..src.find("#[cfg(test)]").unwrap()];
        for bad in ["0x101114", "0x60A5FA", "0xFFFFFF", "0x2D3340", "0xFAFAFA", "0x9BA3B0"] {
            assert!(!body.contains(bad), "{bad}");
        }
    }
}
