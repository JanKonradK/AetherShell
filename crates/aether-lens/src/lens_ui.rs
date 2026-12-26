//! Full-monitor Square-to-Search Screen Lens overlay (`--lens`, `Win+Alt+Q`).
//!
//! GDI only: the capture is precomposed once into dim/clear planes ([`Backdrop`]) and every
//! mouse move repaints just the strips whose pixels change (memcpy + clipped chrome).

use std::cell::{Cell, RefCell};

use aether_types::{Config, DesignTokens};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::AttachThreadInput;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetCapture, GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE,
    VK_RETURN, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, IsWindow,
    KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
    SetTimer, SetWindowTextW, SetWindowsHookExW, ShowWindow, TranslateMessage, UnhookWindowsHookEx,
    HC_ACTION, HHOOK, IDC_CROSS, KBDLLHOOKSTRUCT, MSG, SW_HIDE, SW_SHOW, SW_SHOWNORMAL,
    WH_KEYBOARD_LL, WM_ACTIVATEAPP, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND,
    WM_GETOBJECT, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN,
    WM_SYSKEYDOWN, WM_TIMER, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::capture::{self, CapturedScreen};
use crate::gesture::{self, Pt, SelRect};
use crate::gfx2d::{self, Backdrop, FontCache, FrameBuf};
use crate::ocr;
use crate::pin_window;
use crate::search;

/// Posted by [`EscHook`] (and handled by the lens and the picker) to close the overlay.
pub(crate) const WM_LENS_CANCEL: u32 = WM_APP + 0x4C;
/// Belt-and-braces Esc poll while another window keeps the keyboard focus.
pub(crate) const TIMER_ESC_POLL: usize = 1;
const TIMER_PULSE: usize = 2;
const PULSE_FRAMES: u8 = 6;
const SCRIM_ALPHA: u8 = 0x8C;
const HINT: &str = "Drag to search · Esc or right-click to cancel";

/// Accessible one-line description of the overlay (also the hint pill's text).
pub(crate) fn hint_text(engine: &str) -> String {
    format!("{HINT} · {}", search::engine_label(engine))
}

// ---------------------------------------------------------------------------------------
// Foreground hand-off and the Esc-only keyboard hook
// ---------------------------------------------------------------------------------------

/// Take keyboard focus even when the foreground lock would refuse it: plain
/// `SetForegroundWindow` first, then briefly attach to the foreground thread's input queue.
pub(crate) fn take_foreground(hwnd: HWND) -> bool {
    // SAFETY: plain user32 calls on our own window; the input attachment is always undone.
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() != hwnd {
            let fg = GetForegroundWindow();
            let theirs = if fg.is_invalid() { 0 } else { GetWindowThreadProcessId(fg, None) };
            let ours = GetWindowThreadProcessId(hwnd, None);
            let attached = theirs != 0 && theirs != ours && AttachThreadInput(theirs, ours, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
            if attached {
                let _ = AttachThreadInput(theirs, ours, false);
            }
        } else {
            let _ = SetFocus(Some(hwnd));
        }
        GetForegroundWindow() == hwnd
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HookAction {
    /// Swallow the key and close the overlay.
    Cancel,
    /// Forward untouched (every key except Esc, notably `VK_TAB`).
    Pass,
}

/// Decision for the low-level hook: only Esc is ever consumed.
pub(crate) fn hook_action(vk: u32) -> HookAction {
    if vk == VK_ESCAPE.0 as u32 {
        HookAction::Cancel
    } else {
        HookAction::Pass
    }
}

thread_local! {
    static HOOK_TARGET: Cell<isize> = const { Cell::new(0) };
}

unsafe extern "system" fn esc_hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lp.0 != 0 {
        // SAFETY: for WH_KEYBOARD_LL with HC_ACTION, lParam points at a KBDLLHOOKSTRUCT.
        let kb = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if hook_action(kb.vkCode) == HookAction::Cancel {
            let target = HOOK_TARGET.with(Cell::get);
            if target != 0 && matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN) {
                // SAFETY: posting to our own (possibly already destroyed) window is harmless.
                unsafe {
                    let _ = PostMessageW(Some(HWND(target as *mut _)), WM_LENS_CANCEL, WPARAM(0), LPARAM(0));
                }
            }
            return LRESULT(1);
        }
    }
    // SAFETY: forwarding to the next hook as required.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// `WH_KEYBOARD_LL` hook alive only while an overlay is open; consumes Esc, forwards all else.
pub(crate) struct EscHook(HHOOK);

impl EscHook {
    pub(crate) fn install(target: HWND) -> Option<Self> {
        HOOK_TARGET.with(|t| t.set(target.0 as isize));
        // SAFETY: the hook proc lives for the whole program; unhooked in Drop.
        let inst = unsafe { GetModuleHandleW(None) }.ok()?;
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(esc_hook_proc), Some(inst.into()), 0) }
            .ok()
            .map(EscHook)
    }
}

impl Drop for EscHook {
    fn drop(&mut self) {
        HOOK_TARGET.with(|t| t.set(0));
        // SAFETY: the handle came from SetWindowsHookExW.
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}

/// Esc pressed while some other window still owns the keyboard (hook blocked, e.g. by an
/// elevated foreground app or a missed hand-off).
pub(crate) fn esc_down_elsewhere(hwnd: HWND) -> bool {
    // SAFETY: plain user32 state queries.
    unsafe { GetForegroundWindow() != hwnd && (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 }
}

// ---------------------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DockAction {
    ImageSearch,
    CopyText,
    SearchText,
    CopyImage,
    Pin,
    SaveJpg,
    /// Save a lossless PNG and open it in the Aether Photos editor.
    Edit,
    LocalSend,
    ColorHex,
}

impl DockAction {
    fn accessible_name(self) -> &'static str {
        match self {
            Self::ImageSearch => "Visual search",
            Self::CopyText => "Copy text",
            Self::SearchText => "Search text",
            Self::CopyImage => "Copy image",
            Self::Pin => "Pin to screen",
            Self::SaveJpg => "Save image",
            Self::Edit => "Edit image",
            Self::LocalSend => "Send with LocalSend",
            Self::ColorHex => "Copy hex colour",
        }
    }
}

const DOCK_ITEMS: [(DockAction, &str); 8] = [
    (DockAction::ImageSearch, "Search"),
    (DockAction::CopyText, "Text"),
    (DockAction::CopyImage, "Copy"),
    (DockAction::Pin, "Pin"),
    (DockAction::SaveJpg, "Save"),
    (DockAction::Edit, "Edit"),
    (DockAction::LocalSend, "Send"),
    (DockAction::ColorHex, "Colour"),
];

/// Palette tokens as `0xRRGGBB` (the lens never uses literal colours).
#[derive(Clone, Copy)]
struct LensColors {
    panel_bg: u32,
    pill_bg: u32,
    pill_hover: u32,
    surface_hi: u32,
    border: u32,
    text: u32,
    muted: u32,
    accent: u32,
}

impl LensColors {
    fn from_tokens(t: &DesignTokens) -> Self {
        let rgb = |rgba: u32| rgba >> 8;
        Self {
            panel_bg: rgb(t.palette.panel_bg),
            pill_bg: rgb(t.palette.pill_bg),
            pill_hover: rgb(t.palette.pill_hover),
            surface_hi: rgb(t.surface_hi),
            border: rgb(t.palette.border),
            text: rgb(t.palette.text),
            muted: rgb(t.palette.muted),
            accent: rgb(t.palette.accent),
        }
    }
}

/// DPI-scaled metrics.
#[derive(Clone, Copy)]
struct Metrics {
    s: f32,
    body: i32,
    small: i32,
}

impl Metrics {
    fn px(&self, v: f32) -> i32 {
        (v * self.s).round() as i32
    }
    /// Device-pixel thickness of one glow ring.
    fn ring(&self) -> i32 {
        self.px(1.0).max(1)
    }
    fn frame_radius(&self) -> f32 {
        8.0 * self.s
    }
    /// Gap between the selection edge and the corner brackets (clears the glow).
    fn bracket_gap(&self) -> i32 {
        3 * self.ring() + self.px(1.0)
    }
    fn bracket_thick(&self) -> i32 {
        self.px(3.0).max(2)
    }
    fn bracket_len(&self, sel: SelRect) -> i32 {
        ((0.18 * sel.w.min(sel.h) as f32).round() as i32).clamp(self.px(12.0), self.px(28.0))
    }
    /// Reach of all selection chrome around an edge (brackets run 28 px along each edge).
    fn chrome_pad(&self) -> i32 {
        self.bracket_gap() + self.bracket_thick() + self.px(28.0) + (PULSE_RINGS as i32) * self.ring() + 2
    }
}

const GLOW_ALPHA: [u8; 7] = [0x50, 0x28, 0x10, 0x0A, 0x06, 0x04, 0x02];
const PULSE_RINGS: usize = GLOW_ALPHA.len();

struct LensState {
    w: i32,
    h: i32,
    origin_x: i32,
    origin_y: i32,
    fb: FrameBuf,
    bd: Backdrop,
    fonts: FontCache,
    colors: LensColors,
    m: Metrics,
    search_engine: String,
    auto_search: bool,
    animations: bool,
    /// Marquee anchor while dragging.
    drag: Option<Pt>,
    cur: Pt,
    /// Space/Shift during the drag: open the tool dock instead of auto-searching.
    want_tools: bool,
    sel: Option<SelRect>,
    /// Size pill shown during the drag (rect + label), for exact invalidation.
    pill: Option<(SelRect, String)>,
    dock: Option<SelRect>,
    dock_hits: Vec<(SelRect, DockAction, &'static str)>,
    hover_idx: Option<usize>,
    toast: Option<String>,
    /// Confirm pulse frame (0..PULSE_FRAMES) before auto-search.
    pulse: Option<u8>,
    closing: bool,
    restore_focus: bool,
    hook: Option<EscHook>,
    pending_pin: Option<(Vec<u8>, u32, u32, i32, i32)>,
    /// Crop + engine searched after the overlay is destroyed, so the browser tab is never hidden behind it.
    pending_search: Option<(Vec<u8>, u32, u32, String)>,
}

thread_local! {
    static LENS_STATE: RefCell<Option<LensState>> = const { RefCell::new(None) };
}

/// Run `f` on the state unless it is missing or already borrowed (re-entrant messages sent
/// by `ShowWindow`/`DestroyWindow`/COM pumping are ignored instead of panicking).
fn with_state<R>(f: impl FnOnce(&mut LensState) -> R) -> Option<R> {
    LENS_STATE.with(|cell| cell.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn lparam_pt(lp: LPARAM) -> Pt {
    let x = (lp.0 & 0xFFFF) as u16 as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as f32;
    Pt { x, y }
}

impl LensState {
    fn new(screen: CapturedScreen, cfg: &Config) -> Result<Self, String> {
        let tokens = aether_ui::high_contrast::tokens_from_config(cfg);
        let colors = LensColors::from_tokens(&tokens);
        let s = screen.dpi.max(96) as f32 / 96.0;
        let m = Metrics { s, body: (tokens.body_size * s).round() as i32, small: (tokens.small_size * s).round() as i32 };
        let CapturedScreen { origin_x, origin_y, width: w, height: h, px, .. } = screen;
        let fb = FrameBuf::new(w, h)?;
        let bd = Backdrop::new(px, w, h, colors.panel_bg, SCRIM_ALPHA);
        Ok(Self {
            w,
            h,
            origin_x,
            origin_y,
            fb,
            bd,
            fonts: FontCache::new(),
            colors,
            m,
            search_engine: cfg.lens_search_engine.clone(),
            auto_search: cfg.lens_auto_search,
            animations: cfg.animations_enabled,
            drag: None,
            cur: Pt { x: 0.0, y: 0.0 },
            want_tools: false,
            sel: None,
            pill: None,
            dock: None,
            dock_hits: Vec::new(),
            hover_idx: None,
            toast: None,
            pulse: None,
            closing: false,
            restore_focus: false,
            hook: None,
            pending_pin: None,
            pending_search: None,
        })
    }

    fn uia_tree(&self) -> aether_ui::uia::Tree {
        use aether_ui::scene::Rect;
        use aether_ui::uia::{Info, Role};
        let to_rect = |r: SelRect| Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32);
        let hint = hint_text(&self.search_engine);
        let mut owned_texts: Vec<(Rect, String)> = Vec::new();
        if let Some(msg) = &self.toast {
            let r = self.hint_rect().0;
            owned_texts.push((to_rect(r), msg.clone()));
        } else if self.sel.is_none() {
            let r = self.hint_rect().0;
            owned_texts.push((to_rect(r), hint));
        }
        if let Some(sel) = self.sel {
            owned_texts.push((to_rect(sel), format!("Selection, {} by {} pixels", sel.w, sel.h)));
        }
        let hits: Vec<(Rect, (usize, DockAction))> = self
            .dock_hits
            .iter()
            .enumerate()
            .map(|(idx, (r, act, _))| (to_rect(*r), (idx, *act)))
            .collect();
        let texts_iter = owned_texts.iter().map(|(r, s)| (*r, s.as_str()));
        aether_ui::uia::tree("Screen Lens", texts_iter, &hits, ((0, 0), 1.0), |(idx, act)| {
            Some(Info {
                name: Some(act.accessible_name().to_string()),
                role: Role::Button,
                focused: self.hover_idx == Some(*idx),
                ..Default::default()
            })
        })
    }

    fn screen_rect(&self) -> SelRect {
        SelRect { x: 0, y: 0, w: self.w, h: self.h }
    }

    fn live_rect(&self) -> Option<SelRect> {
        let a = self.drag?;
        gesture::drag_rect(a, self.cur, self.w, self.h).filter(|r| !r.is_empty())
    }

    /// The clear cut-out currently shown.
    fn cut(&self) -> Option<SelRect> {
        if self.drag.is_some() {
            self.live_rect()
        } else {
            self.sel
        }
    }

    // ---- layout (pure geometry + text measurement) ----

    fn size_pill(&self, sel: SelRect) -> (SelRect, String) {
        let label = format!("{}\u{2009}×\u{2009}{}", sel.w, sel.h);
        let tw = self.fb.text_width(&self.fonts, &label, self.m.small, false);
        let (pw, ph) = (tw + self.m.px(20.0), self.m.small + self.m.px(12.0));
        let off = self.m.bracket_gap() + self.m.bracket_thick() + self.m.px(6.0);
        (place_pill(sel, pw, ph, off, self.m.px(4.0), self.w, self.h), label)
    }

    fn hint_rect(&self) -> (SelRect, i32) {
        let eng = search::engine_label(&self.search_engine);
        let w1 = self.fb.text_width(&self.fonts, HINT, self.m.body, false);
        let w2 = self.fb.text_width(&self.fonts, eng, self.m.body, false);
        let gap = self.m.px(12.0);
        let pad = self.m.px(16.0);
        let pw = (w1 + gap + w2 + 2 * pad).min(self.w - self.m.px(32.0)).max(1);
        let ph = self.m.body + self.m.px(16.0);
        let r = SelRect { x: (self.w - pw) / 2, y: self.h - self.m.px(32.0) - ph, w: pw, h: ph };
        (r, w1)
    }

    fn toast_rect(&self, msg: &str) -> SelRect {
        let tw = self.fb.text_width(&self.fonts, msg, self.m.small, false);
        let (pw, ph) = ((tw + self.m.px(24.0)).min(self.w - self.m.px(32.0)), self.m.small + self.m.px(14.0));
        let anchor = match self.dock {
            Some(d) if d.y >= ph + self.m.px(16.0) => d.y - ph - self.m.px(8.0),
            Some(d) => d.bottom() + self.m.px(8.0),
            None => self.hint_rect().0.y - ph - self.m.px(8.0),
        };
        let x = match self.dock {
            Some(d) => (d.x + (d.w - pw) / 2).clamp(0, (self.w - pw).max(0)),
            None => (self.w - pw) / 2,
        };
        SelRect { x, y: anchor, w: pw, h: ph }
    }

    fn layout_dock(&mut self) {
        self.dock_hits.clear();
        self.dock = None;
        let Some(sel) = self.sel else { return };
        let m = self.m;
        let (bh, pad_x, gap, group_pad) = (m.px(32.0), m.px(12.0), m.px(4.0), m.px(8.0));
        let widths: Vec<i32> = DOCK_ITEMS
            .iter()
            .enumerate()
            .map(|(i, (_, l))| (self.fb.text_width(&self.fonts, l, m.body, i == 0) + 2 * pad_x).max(m.px(44.0)))
            .collect();
        let total_w = widths.iter().sum::<i32>() + gap * (widths.len() as i32 - 1) + 2 * group_pad;
        let dock_h = bh + 2 * group_pad;
        let margin = m.px(12.0);
        let below = sel.bottom() + m.bracket_gap() + m.bracket_thick() + margin;
        let above = sel.y - m.bracket_gap() - m.bracket_thick() - margin - dock_h;
        let y = if below + dock_h + margin <= self.h {
            below
        } else if above >= margin {
            above
        } else {
            (self.h - dock_h - margin).max(margin)
        };
        let x = (sel.x + (sel.w - total_w) / 2).clamp(margin, (self.w - total_w - margin).max(margin));
        self.dock = Some(SelRect { x, y, w: total_w, h: dock_h });
        let mut bx = x + group_pad;
        for (&(act, label), &bw) in DOCK_ITEMS.iter().zip(&widths) {
            self.dock_hits.push((SelRect { x: bx, y: y + group_pad, w: bw, h: bh }, act, label));
            bx += bw + gap;
        }
    }

    // ---- painting ----

    /// Repaint `clip` completely: backdrop planes, then every overlay element clipped to it.
    fn paint(&mut self, clip: SelRect) {
        self.fb.set_clip(clip);
        let cut = self.cut();
        self.fb.compose(&self.bd, clip, cut);
        if let Some(c) = cut {
            let t = self.pulse.map_or(0.0, |f| f32::from(f + 1) / f32::from(PULSE_FRAMES));
            if t > 0.0 {
                self.fb.lift_rect(c, (15.0 * t).round() as u8);
            }
            self.fb.round_cut(&self.bd, c, self.m.frame_radius());
            self.draw_selection(c, t);
        }
        if self.drag.is_some() {
            if let Some((r, label)) = self.pill.clone() {
                self.draw_pill(r, &label, self.m.small);
            }
        } else if self.sel.is_some() {
            if self.pulse.is_none() {
                self.draw_dock();
            }
        } else {
            self.draw_hint();
        }
        if let Some(msg) = self.toast.clone() {
            let r = self.toast_rect(&msg);
            self.draw_pill(r, &msg, self.m.small);
        }
    }

    /// Glow rings, 2 px accent squircle frame and four L-shaped corner brackets.
    fn draw_selection(&mut self, c: SelRect, pulse: f32) {
        let (m, col) = (self.m, self.colors);
        let ring = m.ring();
        let rings = 3 + (4.0 * pulse).round() as usize;
        let gain = 1.0 + 0.6 * pulse;
        for (k, &a) in GLOW_ALPHA.iter().enumerate().take(rings) {
            let grow = ring * (k as i32 + 1);
            let alpha = (f32::from(a) * gain).min(255.0) as u8;
            self.fb.stroke_squircle(c.inflate(grow), m.frame_radius() + grow as f32, ring, col.accent, alpha);
        }
        self.fb.stroke_squircle(c, m.frame_radius(), m.px(2.0).max(2), col.accent, 0xFF);

        let (len, t, g) = (m.bracket_len(c), m.bracket_thick(), m.bracket_gap());
        let rad = 1.5 * m.s;
        let (l, tp, r, b) = (c.x - g - t, c.y - g - t, c.right() + g, c.bottom() + g);
        for arm in [
            SelRect { x: l, y: tp, w: len, h: t },
            SelRect { x: l, y: tp, w: t, h: len },
            SelRect { x: r + t - len, y: tp, w: len, h: t },
            SelRect { x: r, y: tp, w: t, h: len },
            SelRect { x: l, y: b, w: len, h: t },
            SelRect { x: l, y: b + t - len, w: t, h: len },
            SelRect { x: r + t - len, y: b, w: len, h: t },
            SelRect { x: r, y: b + t - len, w: t, h: len },
        ] {
            self.fb.fill_squircle(arm, rad, col.text, 0xF0);
        }
    }

    /// Elevated popover pill: `surface_hi` @ 0xF0, 1 px `border`, radius 8, centred text.
    fn draw_pill(&mut self, r: SelRect, label: &str, size: i32) {
        if r.intersect(self.fb.clip).is_none() {
            return;
        }
        let rad = self.m.frame_radius();
        self.fb.fill_squircle(r, rad, self.colors.surface_hi, 0xF0);
        self.fb.stroke_squircle(r, rad, 1, self.colors.border, 0xFF);
        self.fb.draw_text(&self.fonts, r, label, self.colors.text, false, true, size);
    }

    fn draw_hint(&mut self) {
        let (r, w1) = self.hint_rect();
        if r.intersect(self.fb.clip).is_none() {
            return;
        }
        let rad = self.m.frame_radius();
        let col = self.colors;
        self.fb.fill_squircle(r, rad, col.surface_hi, 0xF0);
        self.fb.stroke_squircle(r, rad, 1, col.border, 0xFF);
        let pad = self.m.px(16.0);
        let text_x = r.x + pad;
        let eng = search::engine_label(&self.search_engine);
        let main = SelRect { x: text_x, y: r.y, w: w1, h: r.h };
        self.fb.draw_text(&self.fonts, main, HINT, col.text, false, false, self.m.body);
        let tail_x = text_x + w1 + self.m.px(12.0);
        let tail = SelRect { x: tail_x, y: r.y, w: (r.right() - pad - tail_x).max(0), h: r.h };
        self.fb.draw_text(&self.fonts, tail, eng, col.muted, false, false, self.m.body);
    }

    /// Tool dock: one `pill_bg` group (no stroke), accent primary, `pill_bg`/`pill_hover` rest.
    fn draw_dock(&mut self) {
        let Some(dock) = self.dock else { return };
        if dock.intersect(self.fb.clip).is_none() {
            return;
        }
        let col = self.colors;
        let m = self.m;
        self.fb.fill_squircle(dock, 12.0 * m.s, col.pill_bg, 0xF8);
        for i in 0..self.dock_hits.len() {
            let (r, _, label) = self.dock_hits[i];
            let hovered = self.hover_idx == Some(i);
            let (fill, ink) = match (i, hovered) {
                (0, _) => (col.accent, col.panel_bg),
                (_, true) => (col.pill_hover, col.text),
                _ => (col.pill_bg, col.text),
            };
            self.fb.fill_squircle(r, m.frame_radius(), fill, 0xFF);
            if i == 0 && hovered {
                self.fb.lift_rect(r.inflate(-m.px(1.0)), 0x18);
            }
            self.fb.draw_text(&self.fonts, r, label, ink, i == 0, true, m.body);
        }
    }

    // ---- input → invalidation ----

    /// Advance the live marquee to `p`; returns the rectangles to repaint.
    fn drag_to(&mut self, p: Pt) -> Vec<SelRect> {
        if self.drag.is_none() || p == self.cur {
            return Vec::new();
        }
        let prev = self.live_rect().unwrap_or(SelRect { x: self.cur.x as i32, y: self.cur.y as i32, w: 0, h: 0 });
        self.cur = p;
        let next = self.live_rect();
        let next_or_point = next.unwrap_or(SelRect { x: p.x as i32, y: p.y as i32, w: 0, h: 0 });
        let mut dirty = gesture::dirty_strips(prev, next_or_point, self.m.chrome_pad());
        let pill = next.map(|r| self.size_pill(r));
        let old = std::mem::replace(&mut self.pill, pill);
        if old != self.pill {
            dirty.extend(old.map(|o| o.0.inflate(1)));
            dirty.extend(self.pill.as_ref().map(|n| n.0.inflate(1)));
        }
        dirty
    }
}

/// Size pill placement: below the bottom-right corner, flipped above the selection, then
/// inside it, whichever fits first; always clamped on screen.
fn place_pill(sel: SelRect, pw: i32, ph: i32, off: i32, margin: i32, sw: i32, sh: i32) -> SelRect {
    let x = (sel.right() - pw).clamp(margin, (sw - pw - margin).max(margin));
    let y = if sel.bottom() + off + ph + margin <= sh {
        sel.bottom() + off
    } else if sel.y - off - ph >= margin {
        sel.y - off - ph
    } else {
        (sel.bottom() - ph - off).clamp(margin, (sh - ph - margin).max(margin))
    };
    SelRect { x, y, w: pw, h: ph }
}

// ---------------------------------------------------------------------------------------
// Window
// ---------------------------------------------------------------------------------------

pub fn run() -> Result<(), String> {
    let cfg = aether_config::load_readonly().config;
    // Saved before our window shows so Esc/blur can hand focus straight back.
    // SAFETY: plain user32 query.
    let prev_fg = unsafe { GetForegroundWindow() };
    let screen = capture::capture_cursor_monitor()?;
    let (ox, oy, w, h) = (screen.origin_x, screen.origin_y, screen.width, screen.height);
    let state = LensState::new(screen, &cfg)?;
    LENS_STATE.with(|cell| *cell.borrow_mut() = Some(state));

    // SAFETY: standard Win32 window lifecycle on this thread.
    unsafe {
        let inst = GetModuleHandleW(None).map_err(|e| format!("hinstance: {e}"))?;
        let cls = w!("AetherLensOverlayWnd");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(lens_proc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: cls,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            cls,
            w!("AetherLens"),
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
        let _ = SetWindowTextW(hwnd, &HSTRING::from(hint_text(&cfg.lens_search_engine)));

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

    let st = LENS_STATE.with(|cell| cell.borrow_mut().take());
    let (pin, search_req, restore) = st.map_or((None, None, false), |s| (s.pending_pin, s.pending_search, s.restore_focus));
    // SAFETY: we were the foreground window, so handing it back is allowed.
    unsafe {
        if restore && !prev_fg.is_invalid() && IsWindow(Some(prev_fg)).as_bool() {
            let _ = SetForegroundWindow(prev_fg);
        }
    }
    // The overlay is gone by now: the browser tab opens in front, not behind a topmost window.
    if let Some((crop, cw, ch, engine)) = search_req {
        search::open_image_search(&crop, cw, ch, &engine)?;
    }
    if let Some((bgra, pw, ph, px, py)) = pin {
        pin_window::run_pinned(bgra, pw, ph, px, py)?;
    }
    Ok(())
}

fn invalidate(hwnd: HWND, rects: &[SelRect]) {
    for r in rects.iter().filter(|r| !r.is_empty()) {
        let rc = RECT { left: r.x, top: r.y, right: r.right(), bottom: r.bottom() };
        // SAFETY: our own window.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), Some(&rc), false);
        }
    }
}

fn invalidate_all(hwnd: HWND) {
    // SAFETY: our own window.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Hide immediately, release capture and destroy. `restore` hands focus back to the window
/// that was active before the lens (not done for searches: the browser takes it).
fn close(hwnd: HWND, restore: bool) {
    let first = with_state(|st| {
        let first = !st.closing;
        st.closing = true;
        st.restore_focus |= restore;
        st.drag = None;
        first
    })
    .unwrap_or(true);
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

fn cancel(hwnd: HWND) {
    close(hwnd, true);
}

/// Opens `saved` in the Windows image editor (`ShellExecuteW` "edit", e.g. Paint), falling back
/// to the default "open" handler. The path is the file argument, never a command line.
fn open_in_editor(saved: &std::path::Path) -> Result<(), String> {
    let file = HSTRING::from(saved.as_os_str());
    // SAFETY: NUL-terminated wide strings outlive the calls; results > 32 mean success.
    let ok = |verb: PCWSTR| unsafe { ShellExecuteW(None, verb, &file, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL).0 as isize > 32 };
    if ok(w!("edit")) || ok(w!("open")) {
        Ok(())
    } else {
        Err(format!("no app opens {}", saved.display()))
    }
}

fn open_url(url: &str) {
    let wurl = HSTRING::from(url);
    // SAFETY: NUL-terminated wide strings outlive the call.
    unsafe {
        let _ = ShellExecuteW(None, w!("open"), &wurl, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

enum After {
    Close { restore: bool },
    Toast,
}

fn run_dock_action(hwnd: HWND, action: DockAction) {
    // Gather the crop under a short borrow; side effects (OCR, shell, clipboard) run outside it.
    let Some(Some((sel, cw, ch, crop, engine, sample))) = with_state(|st| {
        let sel = st.sel?;
        let (cw, ch, crop) = capture::crop_bgra(st.bd.bgra_bytes(), st.w, st.h, sel.x, sel.y, sel.w, sel.h);
        let sample = capture::sample_rgb(st.bd.bgra_bytes(), st.w, st.h, sel.x + sel.w / 2, sel.y + sel.h / 2);
        Some((sel, cw, ch, crop, st.search_engine.clone(), sample))
    }) else {
        return;
    };
    let mut toast = None;
    let mut pin = None;
    let mut search_req = None;
    // Nothing closes on a failed copy: the selection is still there for another try.
    let copied = |r: Result<(), String>, toast: &mut Option<String>| match r {
        Ok(()) => After::Close { restore: true },
        Err(_) => {
            *toast = Some("Couldn't copy. Another app is using the clipboard".to_string());
            After::Toast
        }
    };
    let after = match action {
        DockAction::ImageSearch if cw == 0 || ch == 0 => {
            toast = Some("Selection is empty".to_string());
            After::Toast
        }
        DockAction::ImageSearch => {
            search_req = Some((crop, cw, ch, engine));
            After::Close { restore: false }
        }
        DockAction::CopyText => match ocr::ocr_bgra(&crop, cw, ch) {
            Ok(text) if !text.trim().is_empty() => {
                copied(capture::copy_text_clipboard(text.trim()), &mut toast)
            }
            Ok(_) => {
                toast = Some("No text found in the selection".to_string());
                After::Toast
            }
            Err(e) => {
                toast = Some(e);
                After::Toast
            }
        },
        DockAction::SearchText => match ocr::ocr_bgra(&crop, cw, ch) {
            Ok(text) if !text.trim().is_empty() => {
                let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
                open_url(&format!("https://www.google.com/search?q={}", capture::url_encode(&clean)));
                After::Close { restore: false }
            }
            _ => {
                toast = Some("No text found. Try image search".to_string());
                After::Toast
            }
        },
        DockAction::CopyImage => {
            copied(capture::copy_image_clipboard(&crop, cw, ch), &mut toast)
        }
        DockAction::Pin => {
            pin = Some(crop);
            After::Close { restore: true }
        }
        DockAction::SaveJpg => {
            let cfg = aether_config::load_readonly().config;
            match capture::save_crop_jpg(&crop, cw, ch, &capture::resolve_capture_dir(&cfg.screenshots_dir)) {
                Ok(path) => {
                    let _ = capture::copy_text_clipboard(&path.display().to_string());
                    After::Close { restore: true }
                }
                Err(_) => {
                    toast = Some("Couldn't save the image".to_string());
                    After::Toast
                }
            }
        }
        DockAction::Edit => {
            let cfg = aether_config::load_readonly().config;
            match capture::save_crop_png(&crop, cw, ch, &capture::resolve_capture_dir(&cfg.screenshots_dir)).and_then(|p| open_in_editor(&p)) {
                Ok(()) => After::Close { restore: false },
                Err(_) => {
                    toast = Some("Couldn't open the editor".to_string());
                    After::Toast
                }
            }
        }
        DockAction::LocalSend => {
            let cfg = aether_config::load_readonly().config;
            // Done here, not on a thread: this process ends with the overlay.
            match capture::save_crop_png_temp(&crop, cw, ch)
                .map_err(|_| "Couldn't save the image".to_string())
                .and_then(|p| aether_connectivity::send_file_with_localsend(&cfg.localsend_exe, &p.to_string_lossy()))
            {
                Ok(()) => After::Close { restore: true },
                Err(e) => {
                    toast = Some(e);
                    After::Toast
                }
            }
        }
        DockAction::ColorHex => {
            copied(capture::copy_text_clipboard(&capture::encode_hex(sample.0, sample.1, sample.2)), &mut toast)
        }
    };
    match after {
        After::Close { restore } => {
            with_state(|st| {
                st.pending_search = search_req;
                if let Some(bgra) = pin {
                    st.pending_pin = Some((bgra, cw, ch, st.origin_x + sel.x, st.origin_y + sel.y));
                }
            });
            close(hwnd, restore);
        }
        After::Toast => {
            if let Some(msg) = &toast {
                aether_ui::uia::announce(hwnd, msg);
            }
            with_state(|st| {
                st.toast = toast;
                if st.pulse.take().is_some() {
                    st.layout_dock();
                }
            });
            invalidate_all(hwnd);
        }
    }
}

/// Release with auto-search: play the confirm pulse (or search right away without animations).
fn confirm_search(hwnd: HWND) {
    let animate = with_state(|st| {
        st.pulse = st.animations.then_some(0);
        st.animations
    })
    .unwrap_or(false);
    if animate {
        // SAFETY: our own window.
        unsafe {
            let _ = SetTimer(Some(hwnd), TIMER_PULSE, 16, None);
        }
        invalidate_all(hwnd);
    } else {
        run_dock_action(hwnd, DockAction::ImageSearch);
    }
}

unsafe extern "system" fn lens_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_GETOBJECT => {
            if let Some(r) = aether_ui::uia::get_object(hwnd, wp, lp, || invalidate_all(hwnd)) {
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
        WM_RBUTTONDOWN | WM_LENS_CANCEL => {
            cancel(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let p = lparam_pt(lp);
            let (mx, my) = (p.x as i32, p.y as i32);
            enum Down {
                Dock(DockAction),
                Drag(Vec<SelRect>),
                Ignore,
            }
            let down = with_state(|st| {
                if st.pulse.is_some() || st.closing {
                    return Down::Ignore;
                }
                if let Some(&(_, act, _)) = st.dock_hits.iter().find(|(r, _, _)| r.contains(mx, my)) {
                    return Down::Dock(act);
                }
                // A previous selection, dock or toast needs a full repaint; otherwise only the hint goes.
                let full = st.sel.is_some() || st.toast.is_some();
                let hint = st.hint_rect().0;
                st.drag = Some(p);
                st.cur = p;
                st.want_tools = false;
                st.sel = None;
                st.dock = None;
                st.dock_hits.clear();
                st.toast = None;
                st.hover_idx = None;
                st.pill = None;
                Down::Drag(if full { vec![st.screen_rect()] } else { vec![hint.inflate(1)] })
            })
            .unwrap_or(Down::Ignore);
            match down {
                Down::Dock(act) => run_dock_action(hwnd, act),
                Down::Drag(rects) => {
                    // SAFETY: our own window.
                    unsafe {
                        let _ = SetCapture(hwnd);
                    }
                    invalidate(hwnd, &rects);
                }
                Down::Ignore => {}
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let p = lparam_pt(lp);
            let rects = with_state(|st| {
                if st.drag.is_some() {
                    return st.drag_to(p);
                }
                let next = st.dock_hits.iter().position(|(r, _, _)| r.contains(p.x as i32, p.y as i32));
                if next == st.hover_idx {
                    return Vec::new();
                }
                let rect_of = |i: Option<usize>| i.and_then(|i| st.dock_hits.get(i)).map(|h| h.0.inflate(1));
                let rects = [rect_of(st.hover_idx), rect_of(next)].into_iter().flatten().collect();
                st.hover_idx = next;
                rects
            })
            .unwrap_or_default();
            invalidate(hwnd, &rects);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // Shift (or Space during the drag) on release opens the tool dock instead of auto-searching.
            // SAFETY: reads key state, no pointers.
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
            let p = lparam_pt(lp);
            #[derive(PartialEq)]
            enum Release {
                Ignore,
                Repaint,
                Search,
            }
            let res = with_state(|st| {
                let Some(anchor) = st.drag.take() else { return Release::Ignore };
                st.cur = p;
                st.pill = None;
                st.sel = gesture::resolve_rect(anchor, p, st.w, st.h);
                if st.sel.is_some() && st.auto_search && !shift && !st.want_tools {
                    Release::Search
                } else {
                    st.layout_dock();
                    Release::Repaint
                }
            })
            .unwrap_or(Release::Ignore);
            // SAFETY: our own window.
            unsafe {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
            }
            match res {
                Release::Search => confirm_search(hwnd),
                Release::Repaint => invalidate_all(hwnd),
                Release::Ignore => {}
            }
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_ESC_POLL => {
                    if esc_down_elsewhere(hwnd) {
                        cancel(hwnd);
                    }
                }
                TIMER_PULSE => {
                    let done = with_state(|st| {
                        let f = st.pulse.map_or(PULSE_FRAMES, |f| f + 1);
                        st.pulse = Some(f);
                        f >= PULSE_FRAMES
                    })
                    .unwrap_or(true);
                    if done {
                        // SAFETY: our own window/timer.
                        unsafe {
                            let _ = KillTimer(Some(hwnd), TIMER_PULSE);
                        }
                        run_dock_action(hwnd, DockAction::ImageSearch);
                    } else {
                        let r = with_state(|st| {
                            let sel = st.sel.unwrap_or(SelRect::EMPTY);
                            gesture::chrome_bounds(sel, st.m.chrome_pad(), SelRect::EMPTY, st.screen_rect())
                        });
                        invalidate(hwnd, &r.into_iter().collect::<Vec<_>>());
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_ACTIVATEAPP => {
            // Blur closes (apple-craft auto-hide), except mid-drag or during the confirm pulse.
            let blur = wp.0 == 0
                && with_state(|st| st.drag.is_none() && st.pulse.is_none() && !st.closing).unwrap_or(false);
            if blur {
                cancel(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wp.0 as u16;
            if vk == VK_ESCAPE.0 {
                cancel(hwnd);
            } else if vk == VK_RETURN.0 {
                if with_state(|st| st.sel.is_some() && st.pulse.is_none()).unwrap_or(false) {
                    run_dock_action(hwnd, DockAction::ImageSearch);
                }
            } else if vk == VK_SPACE.0 {
                with_state(|st| st.want_tools |= st.drag.is_some());
            }
            LRESULT(0)
        }
        WM_CHAR => {
            let ch = char::from_u32(wp.0 as u32).map(|c| c.to_ascii_lowercase());
            let engine = match ch {
                Some('1') => Some("google"),
                Some('2') => Some("bing"),
                Some('3') => Some("yandex"),
                Some('4') => Some("tineye"),
                Some('5') => Some("saucenao"),
                // Window-local Tab (WM_CHAR), never a global VK_TAB binding.
                Some('\t') => with_state(|st| search::cycle_engine(&st.search_engine)),
                _ => None,
            };
            if let Some(eng) = engine {
                with_state(|st| {
                    st.search_engine = eng.to_string();
                    st.toast = Some(format!("Engine: {}", search::engine_label(eng)));
                });
                let _ = aether_config::patch_string_key("lens_search_engine", eng);
                // SAFETY: our own window; the string outlives the call.
                let _ = unsafe { SetWindowTextW(hwnd, &HSTRING::from(hint_text(eng))) };
                invalidate_all(hwnd);
                return LRESULT(0);
            }
            let act = match ch {
                Some('g') => Some(DockAction::ImageSearch),
                Some('t') => Some(DockAction::CopyText),
                Some('c') => Some(DockAction::CopyImage),
                Some('s') => Some(DockAction::SearchText),
                Some('p') => Some(DockAction::Pin),
                Some('j') => Some(DockAction::SaveJpg),
                Some('e') => Some(DockAction::Edit),
                Some('l') => Some(DockAction::LocalSend),
                Some('#') => Some(DockAction::ColorHex),
                _ => None,
            };
            if let Some(a) = act {
                if with_state(|st| st.pulse.is_none() && st.drag.is_none()).unwrap_or(false) {
                    run_dock_action(hwnd, a);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            cancel(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: our own window/timers.
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_ESC_POLL);
                let _ = KillTimer(Some(hwnd), TIMER_PULSE);
            }
            // Unhook now; the state itself (and any hook it still holds) drops after the loop.
            drop(with_state(|st| st.hook.take()));
            // SAFETY: posts to the calling thread only.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: passes on the message this window procedure was called with.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic(w: i32, h: i32) -> LensState {
        let px = (0..w * h).map(|i| 0xFF00_0000 | ((i as u32).wrapping_mul(2_654_435_761) & 0x00FF_FFFF)).collect();
        let screen = CapturedScreen { origin_x: 0, origin_y: 0, width: w, height: h, dpi: 96, px };
        LensState::new(screen, &Config::default()).unwrap()
    }

    #[test]
    fn dock_offers_edit_next_to_save() {
        let labels: Vec<&str> = DOCK_ITEMS.iter().map(|(_, l)| *l).collect();
        assert_eq!(labels, ["Search", "Text", "Copy", "Pin", "Save", "Edit", "Send", "Colour"]);
        let mut st = synthetic(1600, 900);
        st.sel = Some(SelRect { x: 400, y: 200, w: 600, h: 300 });
        st.layout_dock();
        let dock = st.dock.expect("dock");
        assert!(dock.x >= 0 && dock.right() <= 1600, "{dock:?}");
        let edit = st.dock_hits.iter().find(|(_, a, _)| *a == DockAction::Edit).expect("edit hit");
        assert_eq!(edit.2, "Edit");
        assert!(edit.0.x >= dock.x && edit.0.right() <= dock.right());
    }

    #[test]
    fn lens_dock_targets_have_clear_screen_reader_names() {
        let mut st = synthetic(1600, 900);
        let initial = st.uia_tree();
        assert!(initial.nodes.iter().any(|n| n.name().contains("Drag to search")));
        st.sel = Some(SelRect { x: 400, y: 200, w: 600, h: 300 });
        st.layout_dock();
        st.hover_idx = Some(1);
        let tree = st.uia_tree();
        let buttons: Vec<_> = tree.nodes.iter().filter(|n| n.info.role == aether_ui::uia::Role::Button).collect();
        assert_eq!(buttons.len(), DOCK_ITEMS.len());
        assert!(buttons.iter().all(|n| !n.guessed && !n.name().is_empty()), "{buttons:?}");
        assert!(buttons.iter().any(|n| n.name() == "Copy text" && n.info.focused));
    }

    #[test]
    fn hint_text() {
        assert_eq!(super::hint_text("google"), "Drag to search · Esc or right-click to cancel · Google Lens");
        assert_eq!(super::hint_text(""), "Drag to search · Esc or right-click to cancel · Google Lens");
        assert_eq!(super::hint_text("bing"), "Drag to search · Esc or right-click to cancel · Bing Visual");
        assert!(super::hint_text("yandex").starts_with(HINT));
    }

    #[test]
    fn esc_hook_passes_tab() {
        assert_eq!(hook_action(windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB.0 as u32), HookAction::Pass);
        assert_eq!(hook_action(VK_ESCAPE.0 as u32), HookAction::Cancel);
        let consumed: Vec<u32> = (0..=255).filter(|&vk| hook_action(vk) == HookAction::Cancel).collect();
        assert_eq!(consumed, [VK_ESCAPE.0 as u32]);
    }

    #[test]
    fn size_pill_flips_and_clamps() {
        let sel = SelRect { x: 100, y: 100, w: 200, h: 100 };
        assert_eq!(place_pill(sel, 80, 24, 8, 4, 1920, 1080), SelRect { x: 220, y: 208, w: 80, h: 24 });
        let low = SelRect { x: 1800, y: 1000, w: 120, h: 70 };
        assert_eq!(place_pill(low, 80, 24, 8, 4, 1920, 1080), SelRect { x: 1836, y: 968, w: 80, h: 24 });
        let full = SelRect { x: 0, y: 0, w: 1920, h: 1080 };
        let r = place_pill(full, 80, 24, 8, 4, 1920, 1080);
        assert!(r.y >= 4 && r.bottom() <= 1076 && r.right() <= 1916);
    }

    #[test]
    fn drag_invalidates_strips_and_pills_only() {
        let mut st = synthetic(800, 600);
        st.drag = Some(Pt { x: 100.0, y: 100.0 });
        st.cur = Pt { x: 100.0, y: 100.0 };
        let first = st.drag_to(Pt { x: 400.0, y: 300.0 });
        assert!(!first.is_empty() && st.pill.is_some());
        let small = st.drag_to(Pt { x: 401.0, y: 300.0 });
        let area: i64 = small.iter().map(|r| r.w as i64 * r.h as i64).sum();
        assert!(area < 800 * 600 / 2, "{small:?}");
        assert!(st.drag_to(Pt { x: 401.0, y: 300.0 }).is_empty());
        // Painting dirty rects yields exactly the full repaint.
        for r in &small {
            st.paint(*r);
        }
        let partial = st.fb.pixels().to_vec();
        st.paint(st.screen_rect());
        for r in &small {
            for y in r.y.max(0)..r.bottom().min(600) {
                for x in r.x.max(0)..r.right().min(800) {
                    let i = (y * 800 + x) as usize;
                    assert_eq!(partial[i], st.fb.pixels()[i]);
                }
            }
        }
    }

    #[test]
    fn overlay_uses_palette_tokens_only() {
        let src = include_str!("lens_ui.rs");
        let body = &src[..src.find("#[cfg(test)]").unwrap()];
        for bad in ["0x2B4970", "0x1D3554", "0x4C1D28", "0x9BA3B0", "0xFFFFFF", "0x101114", "0x60A5FA"] {
            assert!(!body.contains(bad), "{bad}");
        }
    }

    /// Release-build budget: a 4K drag repaints its dirty strips in <= 4 ms at p99.
    #[test]
    #[ignore = "release-only benchmark: cargo test --release -p aether-lens -- --ignored compose_4k"]
    fn compose_4k_drag_p99_under_4ms() {
        let (w, h) = (3840, 2160);
        let mut st = synthetic(w, h);
        let mut seed = 0x1234_5678u32;
        let mut rnd = |n: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed % n
        };
        let mut times = Vec::with_capacity(500);
        let mut drags = 0;
        while times.len() < 500 {
            // A fresh drag from a random anchor, then a fast random walk (up to ±96 px per move).
            let a = Pt { x: rnd(w as u32) as f32, y: rnd(h as u32) as f32 };
            st.drag = Some(a);
            st.cur = a;
            st.pill = None;
            drags += 1;
            let mut p = a;
            for _ in 0..50 {
                p = Pt {
                    x: (p.x + rnd(193) as f32 - 96.0).clamp(0.0, w as f32),
                    y: (p.y + rnd(193) as f32 - 96.0).clamp(0.0, h as f32),
                };
                let t0 = std::time::Instant::now();
                for r in st.drag_to(p) {
                    st.paint(r);
                }
                times.push(t0.elapsed().as_secs_f64() * 1e3);
            }
        }
        let t0 = std::time::Instant::now();
        st.paint(st.screen_rect());
        let full = t0.elapsed().as_secs_f64() * 1e3;
        times.sort_by(f64::total_cmp);
        let pct = |q: f64| times[((times.len() - 1) as f64 * q).round() as usize];
        let (p50, p99) = (pct(0.50), pct(0.99));
        println!("compose_4k_drag: {} frames / {drags} drags, p50 {p50:.3} ms, p99 {p99:.3} ms, max {:.3} ms, full-frame {full:.3} ms", times.len(), times[times.len() - 1]);
        assert!(p99 <= 4.0, "p99 {p99:.3} ms");
    }
}
