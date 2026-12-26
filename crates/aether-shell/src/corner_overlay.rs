//! Native full-monitor hot corner editor (child of `settings_window`).
//!
//! - `WS_POPUP` + `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED` covering exactly the chosen
//!   monitor, `LWA_ALPHA` so the desktop stays faintly visible; never `UpdateLayeredWindow`.
//! - Painted through `RetainedSurface` + [`CmdDirty`]: only what changed is re-rendered.
//! - Takes the keyboard while open (arrows, Enter, Delete, Escape); closes on Done, Escape or blur.
//! - [`editing`] is readable from any thread so the hot corner runtime can stay quiet meanwhile.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};

use aether_ui::motion::{preset, Spring};
use aether_ui::pacer::{self, FrameToken, RateCap, WM_AETHER_FRAME};
use aether_ui::present::RetainedSurface;
use aether_ui::scene::{hit_test, Rect};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, LoadCursorW, RegisterClassExW, SetForegroundWindow, SetWindowPos, HWND_TOPMOST,
    IDC_ARROW, SWP_SHOWWINDOW, WA_INACTIVE, WM_ACTIVATE, WM_DESTROY, WM_ERASEBKGND, WM_GETOBJECT, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::appbar::MonitorInfo;
use crate::cmd_dirty::CmdDirty;
use crate::settings_ui::corner_editor::{self, Editor, Hit, Outcome};
use crate::settings_ui::displays;

/// Window opacity: the editor reads as a sheet over the real desktop.
const ALPHA: u8 = 0xEB;
const WM_MOUSELEAVE: u32 = 0x02A3;

static EDITING: AtomicBool = AtomicBool::new(false);

struct Overlay {
    hwnd: HWND,
    surface: RetainedSurface,
    diff: CmdDirty,
    ed: Editor,
    monitor: MonitorInfo,
    index: usize,
    hits: Vec<(Rect, Hit)>,
    mouse: Option<(f32, f32)>,
    hover: Option<Hit>,
    tracking: bool,
    pressed: Option<Hit>,
    reveal: Option<(Spring, FrameToken)>,
}

thread_local! {
    static OVERLAY: RefCell<Option<Overlay>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Overlay) -> R) -> Option<R> {
    OVERLAY.with(|o| o.try_borrow_mut().ok().and_then(|mut o| o.as_mut().map(f)))
}

/// Whether the on-screen editor is open (any thread).
pub fn editing() -> bool {
    EDITING.load(Ordering::Acquire)
}

fn scale(m: &MonitorInfo) -> f32 {
    m.dpi.max(96) as f32 / 96.0
}

fn px(m: &MonitorInfo) -> (i32, i32) {
    ((m.rect.right - m.rect.left).max(1), (m.rect.bottom - m.rect.top).max(1))
}

fn dip_size(m: &MonitorInfo) -> (f32, f32) {
    let (w, h) = px(m);
    (w as f32 / scale(m), h as f32 / scale(m))
}

fn invalidate() {
    if let Some(h) = with(|o| o.hwnd) {
        // SAFETY: own window.
        unsafe {
            let _ = InvalidateRect(Some(h), None, false);
        }
    }
}

/// Opens the editor over `m` (index `index` in the Settings screen list), replacing any open one.
pub fn open(m: &MonitorInfo, index: usize) {
    close(false);
    // SAFETY: registers the class once and creates a topmost popup over the monitor on the UI thread.
    let hwnd = unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return };
        let class = w!("AetherShellCornerEditor");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
            class,
            w!("Hot corners"),
            WS_POPUP,
            m.rect.left,
            m.rect.top,
            px(m).0,
            px(m).1,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .unwrap_or_default()
    };
    if hwnd.is_invalid() {
        return;
    }
    let reveal = crate::app::animations().then(|| {
        let mut fade = preset::WINDOW.spring(0.0);
        fade.set(1.);
        (fade, pacer::subscribe(hwnd, RateCap::FULL_REDRAW))
    });
    crate::app::set_alpha(hwnd, if reveal.is_some() { 144 } else { ALPHA });
    OVERLAY.with(|o| {
        *o.borrow_mut() = Some(Overlay {
            hwnd,
            surface: RetainedSurface::default(),
            diff: CmdDirty::default(),
            ed: Editor::new(dip_size(m)),
            monitor: m.clone(),
            index,
            hits: Vec::new(),
            mouse: None,
            hover: None,
            tracking: false,
            pressed: None,
            reveal,
        })
    });
    EDITING.store(true, Ordering::Release);
    let (w, h) = px(m);
    // SAFETY: own window; Settings holds the foreground, so it may hand it over.
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), m.rect.left, m.rect.top, w, h, SWP_SHOWWINDOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

/// Closes the editor; `restore` hands the keyboard back to Settings (not after a blur).
pub fn close(restore: bool) {
    let taken = OVERLAY.with(|o| o.try_borrow_mut().ok().and_then(|mut o| o.take()));
    EDITING.store(false, Ordering::Release);
    let Some(o) = taken else { return };
    // SAFETY: own window on this thread; the state was taken first, so re-entrant messages no-op.
    unsafe {
        let _ = DestroyWindow(o.hwnd);
        if restore {
            let settings = super::hwnd();
            if !settings.is_invalid() {
                let _ = SetForegroundWindow(settings);
            }
        }
    }
    drop(o);
    crate::app::invalidate(super::hwnd());
}

/// Monitors changed: close when the edited one left, else follow its new geometry.
pub fn displays_changed(screens: &[MonitorInfo]) {
    let Some(id) = with(|o| o.monitor.id().to_owned()) else { return };
    match screens.iter().position(|m| m.matches(&id)) {
        Some(i) if with(|o| o.monitor == screens[i]) == Some(true) => {}
        Some(i) => {
            let m = screens[i].clone();
            open(&m, i);
        }
        None => close(true),
    }
}

/// Config changed elsewhere (Settings, Keep/Revert): repaint.
pub fn refresh() {
    invalidate();
}

fn view(o: &Overlay) -> corner_editor::View {
    displays::editor_view(&crate::app::config(), &o.monitor, o.index)
}

fn run(out: Outcome) {
    let Some(m) = with(|o| o.monitor.clone()) else { return };
    match out {
        Outcome::Nothing => return,
        Outcome::Redraw => {}
        Outcome::Assign(slot, a) => {
            super::commit(|cfg| displays::assign(cfg, &m, slot, a));
        }
        Outcome::EnableDock => {
            let screens = crate::appbar::enumerate_info();
            super::commit(|cfg| displays::enable_dock(cfg, &m, &screens));
        }
        Outcome::Shared => {
            super::commit(|cfg| displays::use_shared(cfg, &m));
        }
        Outcome::Off => {
            super::commit(|cfg| displays::turn_off(cfg, &m));
        }
        Outcome::Close => return close(true),
    }
    crate::app::invalidate(super::hwnd());
    invalidate();
}

fn paint(h: HWND) {
    let tokens = crate::app::tokens();
    let Ok(gfx) = aether_ui::overlay::thread_gfx() else { return crate::app::ack_paint(h) };
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: own window inside WM_PAINT; BeginPaint / EndPaint are paired.
    let hdc = unsafe { BeginPaint(h, &mut ps) };
    let retry = with(|o| {
        let v = view(o);
        let measure = |t: &str, r| gfx.measure(&tokens, t, r);
        let c = corner_editor::build(&tokens, &o.ed, &v, o.mouse, &measure);
        let region = o.diff.diff(&c.cmds, o.ed.size, scale(&o.monitor)).as_present();
        let failed = o.surface.render(&gfx, px(&o.monitor), o.monitor.dpi.max(96), &tokens, c.pal.panel_bg, &c.cmds, region).is_err();
        if failed {
            o.diff.invalidate();
        }
        if !hdc.is_invalid() {
            o.surface.blit(hdc, ps.rcPaint);
        }
        let s = scale(&o.monitor);
        aether_ui::uia::publish(h, || {
            aether_ui::uia::canvas_tree("Hot corners", &c, ((0, 0), s), |hit| corner_editor::describe(&o.ed, &v, hit))
        });
        o.hits = c.hits;
        failed && o.surface.should_retry()
    });
    // SAFETY: pairs the BeginPaint above.
    unsafe {
        let _ = EndPaint(h, &ps);
    }
    if retry == Some(true) {
        invalidate();
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: standard window procedure; all handles are our own.
    unsafe {
        match msg {
            WM_PAINT => paint(hwnd),
            WM_AETHER_FRAME => {
                // Compositor opacity only. Never repaint the monitor-sized
                // surface for the reveal, and release the subscription at rest.
                let info = pacer::receive(wp.0, lp.0);
                let alpha = with(|o| {
                    let (fade, _) = o.reveal.as_mut()?;
                    if !crate::app::animations() || !fade.step(info.dt.clamp(0., aether_ui::motion::MAX_DT)) {
                        o.reveal = None;
                        return Some(ALPHA);
                    }
                    Some(144 + ((ALPHA - 144) as f32 * fade.value().clamp(0., 1.)).round() as u8)
                });
                if let Some(Some(a)) = alpha {
                    crate::app::set_alpha(hwnd, a);
                }
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_GETOBJECT => {
                if let Some(r) = aether_ui::uia::get_object(hwnd, wp, lp, invalidate) {
                    return r;
                }
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_ACTIVATE if wp.0 & 0xFFFF == WA_INACTIVE as usize => {
                // Every floating surface hides on blur.
                if with(|o| o.hwnd == hwnd) == Some(true) {
                    close(false);
                }
            }
            WM_MOUSEMOVE => {
                let changed = with(|o| {
                    let p = crate::app::mouse_dip(lp, scale(&o.monitor));
                    o.mouse = Some(p);
                    if !o.tracking {
                        crate::app::track_leave(hwnd);
                        o.tracking = true;
                    }
                    let hit = hit_test(&o.hits, p);
                    std::mem::replace(&mut o.hover, hit) != hit
                });
                if changed == Some(true) {
                    invalidate();
                }
            }
            WM_MOUSELEAVE => {
                with(|o| {
                    o.tracking = false;
                    o.mouse = None;
                    o.hover = None;
                    o.pressed = None;
                });
                invalidate();
            }
            WM_LBUTTONDOWN => {
                with(|o| {
                    let p = crate::app::mouse_dip(lp, scale(&o.monitor));
                    o.pressed = hit_test(&o.hits, p);
                });
            }
            WM_LBUTTONUP => {
                let out = with(|o| {
                    let p = crate::app::mouse_dip(lp, scale(&o.monitor));
                    let hit = hit_test(&o.hits, p);
                    if hit.is_none() || o.pressed.take() != hit {
                        return Outcome::Nothing;
                    }
                    o.ed.click(hit, &view(o))
                });
                if let Some(out) = out {
                    run(out);
                }
            }
            WM_KEYDOWN => {
                let tokens = crate::app::tokens();
                let out = with(|o| {
                    let v = view(o);
                    o.ed.key(wp.0 as u16, &v, &tokens)
                });
                if let Some(out) = out {
                    run(out);
                }
            }
            WM_DESTROY => {
                if with(|o| o.hwnd == hwnd) == Some(true) {
                    OVERLAY.with(|o| o.borrow_mut().take());
                    EDITING.store(false, Ordering::Release);
                }
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    LRESULT(0)
}
