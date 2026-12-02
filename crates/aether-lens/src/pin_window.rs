//! Always-on-top draggable, zoomable floating screenshot pin card.

use std::cell::RefCell;
use std::path::Path;

use aether_types::DesignTokens;
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FrameRect, SetStretchBltMode,
    StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, PAINTSTRUCT,
    SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowRect, LoadCursorW, PostQuitMessage, RegisterClassW, SetLayeredWindowAttributes,
    SetWindowPos, ShowWindow, TranslateMessage, HWND_TOPMOST, IDC_SIZEALL, LWA_ALPHA, MSG,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_SHOW, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_RBUTTONUP, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

struct PinState {
    bgra: Vec<u8>,
    src_w: i32,
    src_h: i32,
    scale: f32,
    opacity: u8,
    dragging: bool,
    drag_offset: (i32, i32),
    border_colorref: u32,
}

fn rgba_to_colorref(rgba: u32) -> u32 {
    let r = (rgba >> 24) & 0xFF;
    let g = (rgba >> 16) & 0xFF;
    let b = (rgba >> 8) & 0xFF;
    (b << 16) | (g << 8) | r
}

/// Checks header dimensions against the 32 MP cap BEFORE decoding, then launches a floating topmost pin card.
pub fn run_pinned_file(path: &Path, screen_x: Option<i32>, screen_y: Option<i32>) -> Result<(), String> {
    let reader = image::ImageReader::open(path)
        .map_err(|e| format!("Failed to open {}: {e}", path.display()))?
        .with_guessed_format()
        .map_err(|e| format!("Unrecognized image {}: {e}", path.display()))?;
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| format!("Cannot read dimensions {}: {e}", path.display()))?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 32_000_000 {
        return Err("Pin image dimensions out of bounds (<= 32 MP)".into());
    }
    let img = image::ImageReader::open(path)
        .map_err(|e| format!("Failed to reopen {}: {e}", path.display()))?
        .with_guessed_format()
        .map_err(|e| format!("Unrecognized image {}: {e}", path.display()))?
        .decode()
        .map_err(|e| format!("Failed to decode {}: {e}", path.display()))?
        .to_rgba8();
    let mut bgra = img.into_raw();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    run_pinned(bgra, w, h, screen_x.unwrap_or(120), screen_y.unwrap_or(120))
}

thread_local! {
    static PIN_STATE: RefCell<Option<PinState>> = const { RefCell::new(None) };
}

/// Opens a floating pin card containing `(bgra, w, h)` anchored near `(screen_x, screen_y)`.
pub fn run_pinned(bgra: Vec<u8>, w: u32, h: u32, screen_x: i32, screen_y: i32) -> Result<(), String> {
    if w == 0 || h == 0 || bgra.len() < (w as usize) * (h as usize) * 4 {
        return Err("Empty pin crop".into());
    }
    let tokens = DesignTokens::from_config(&aether_config::load_readonly().config);
    let src_w = w as i32;
    let src_h = h as i32;
    PIN_STATE.with(|cell| {
        *cell.borrow_mut() = Some(PinState {
            bgra,
            src_w,
            src_h,
            scale: 1.0,
            opacity: 255,
            dragging: false,
            drag_offset: (0, 0),
            border_colorref: rgba_to_colorref(tokens.palette.accent),
        });
    });

    unsafe {
        let inst = GetModuleHandleW(None).map_err(|e| format!("hinstance: {e}"))?;
        let cls = w!("AetherLensPinWnd");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(pin_proc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
            lpszClassName: cls,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
            cls,
            w!("AetherLens Pin"),
            WS_POPUP,
            screen_x,
            screen_y,
            src_w,
            src_h,
            None,
            None,
            Some(inst.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))?;

        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        let _ = ShowWindow(hwnd, SW_SHOW);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

unsafe extern "system" fn pin_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rect = RECT::default();
            let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
            let cur_w = (rect.right - rect.left).max(1);
            let cur_h = (rect.bottom - rect.top).max(1);

            PIN_STATE.with(|cell| {
                if let Some(st) = cell.borrow().as_ref() {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: st.src_w,
                            biHeight: -st.src_h,
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    unsafe {
                        let _ = SetStretchBltMode(hdc, HALFTONE);
                        let _ = StretchDIBits(
                            hdc,
                            0,
                            0,
                            cur_w,
                            cur_h,
                            0,
                            0,
                            st.src_w,
                            st.src_h,
                            Some(st.bgra.as_ptr().cast()),
                            &bmi,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        );
                        // Crisp 2px themed accent border around pinned card.
                        let brush = CreateSolidBrush(COLORREF(st.border_colorref));
                        let outer = RECT { left: 0, top: 0, right: cur_w, bottom: cur_h };
                        let inner = RECT { left: 1, top: 1, right: (cur_w - 1).max(1), bottom: (cur_h - 1).max(1) };
                        let _ = FrameRect(hdc, &outer, brush);
                        let _ = FrameRect(hdc, &inner, brush);
                        let _ = DeleteObject(brush.into());
                    }
                }
            });
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut cur = POINT::default();
            let mut wr = RECT::default();
            unsafe {
                let _ = GetCursorPos(&mut cur);
                let _ = GetWindowRect(hwnd, &mut wr);
                let _ = SetCapture(hwnd);
            }
            PIN_STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.dragging = true;
                    st.drag_offset = (cur.x - wr.left, cur.y - wr.top);
                }
            });
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let move_pos = PIN_STATE.with(|cell| {
                cell.borrow().as_ref().filter(|s| s.dragging).map(|s| s.drag_offset)
            });
            if let Some((ox, oy)) = move_pos {
                let mut cur = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cur);
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        cur.x - ox,
                        cur.y - oy,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER,
                    );
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            PIN_STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.dragging = false;
                }
            });
            unsafe {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) as i16) as i32;
            let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
            let mut new_size = None;
            let mut new_alpha = None;
            PIN_STATE.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    if ctrl {
                        let next = (st.opacity as i32 + if delta > 0 { 18 } else { -18 }).clamp(75, 255) as u8;
                        st.opacity = next;
                        new_alpha = Some(next);
                    } else {
                        let factor = if delta > 0 { 1.12 } else { 0.89 };
                        st.scale = (st.scale * factor).clamp(0.25, 4.0);
                        let nw = ((st.src_w as f32 * st.scale).round() as i32).max(48);
                        let nh = ((st.src_h as f32 * st.scale).round() as i32).max(32);
                        new_size = Some((nw, nh));
                    }
                }
            });
            if let Some(a) = new_alpha {
                unsafe {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), a, LWA_ALPHA);
                }
            }
            if let Some((w, h)) = new_size {
                unsafe {
                    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, w, h, SWP_NOMOVE | SWP_SHOWWINDOW);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PIN_STATE.with(|cell| *cell.borrow_mut() = None);
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
