//! Background apps popover: the Windows notification-area (tray) apps, read through UI
//! Automation by `aether_system::tray_icons`, under the bar's tray pill.
//!
//! - Rows show the app icon (registry `IconSnapshot` PNG, else a monogram) and its name. Names and
//!   icons are display-only: never logged, never persisted.
//! - Open restores the main app window first and resolves live icons for tray-only apps.
//! - Right click opens the app's own tray menu: the tray peeks, a tagged right click is injected
//!   at the item's bounds, and the tray re-hides on a timer.
//!   Without a verified live target Snow leaves the tray visible and reports the failure.
//! - Keyboard: Up/Down focus (scrolled into view), Enter/Space open, Right/Apps/Shift+F10 menu;
//!   the Peek slot is focusable on the list and on the fallback card. A hint line says so.
//! - `TrayState::Unavailable` (or `desktop.tray_uia = false`) shows an honest fallback card.
//!
//! Tray reads run only while this popover is open ([`crate::worker::Shared::set_tray_wanted`]).

use std::cell::RefCell;
use std::sync::Arc;

use aether_types::{DesignTokens, TrayItem, TrayState};
use aether_ui::motion::PressFeedback;
use aether_ui::scene::{Align, BitmapData, Canvas, FontRole, Rect};
use aether_ui::widgets::{focus_ring, Button, ButtonStyle, ListRow, ListRowStyle, SectionHeader};

use crate::anchor::BarAnchor;
use crate::control_center::pop::{self, Input, Pop};

pub const WIDTH: f32 = 344.0;
const PAD: f32 = 16.0;
const IW: f32 = WIDTH - 2.0 * PAD;
/// Fallback card height with its Peek button.
const FALLBACK_H: f32 = 124.0;
const ROW_H: f32 = 44.0;
const ICON: f32 = 24.0;
/// Maximum items shown (scrollable when taller than the monitor work area).
const MAX_ROWS: usize = 32;
/// Re-hides a peeked Windows tray (owner window timer id).
pub const REHIDE_TIMER: usize = 0x7E;
const REHIDE_MS: u32 = 8_000;
/// `MSG_DATA` code: an invoke failed on the worker, peek the tray instead (UI thread).
pub const DATA_PEEK: usize = 0x10;
/// Icons are decoded at most this large (px).
const ICON_PX: u32 = 32;



#[derive(Debug, Clone, PartialEq)]
pub enum TrayAction {
    Invoke(u64),
    Menu(u64),
    Peek,
}

/// Discoverability line under the list: both pointer buttons and their keyboard equivalents.
const HINT: &str = "Enter to open  ·  Right-click for menu";
const HINT_H: f32 = 36.0;

/// What one key press does, given the focusable slots: `items` rows, then the peek slot when
/// `can_peek` (also reachable from the fallback card, where `items == 0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOutcome {
    Focus(usize),
    /// Left-click equivalent on row `n`.
    Open(usize),
    /// Right-click equivalent on row `n` (the app's own tray menu).
    Menu(usize),
    Peek,
    None,
}

pub fn key_outcome(vk: u16, focused: Option<usize>, items: usize, can_peek: bool) -> KeyOutcome {
    let total = items + usize::from(can_peek);
    let on_item = focused.filter(|&i| i < items);
    let on_peek = can_peek && focused == Some(items);
    match vk {
        pop::VK_UP | pop::VK_DOWN => pop::step_focus(focused, total, vk == pop::VK_UP).map_or(KeyOutcome::None, KeyOutcome::Focus),
        pop::VK_RETURN | pop::VK_SPACE => match (on_item, on_peek) {
            (Some(i), _) => KeyOutcome::Open(i),
            (None, true) => KeyOutcome::Peek,
            // Nothing focused on the fallback card: Enter still reaches the only action.
            (None, false) if focused.is_none() && items == 0 && can_peek => KeyOutcome::Peek,
            _ => KeyOutcome::None,
        },
        pop::VK_APPS | pop::VK_F10 | pop::VK_RIGHT => on_item.map_or(KeyOutcome::None, KeyOutcome::Menu),
        _ => KeyOutcome::None,
    }
}

/// Top (content y, unscrolled) and height of focus slot `idx`; the peek slot follows the rows
/// after the hint line, or is the fallback card's button when there are no rows.
fn slot_rect(idx: usize, items: usize, header_h: f32) -> (f32, f32) {
    let top = PAD + header_h;
    if items == 0 {
        return (top, FALLBACK_H);
    }
    if idx < items {
        (top + ROW_H * idx as f32, ROW_H)
    } else {
        (top + ROW_H * items as f32 + HINT_H, ROW_H)
    }
}

/// Scroll offset that keeps `slot` (top, height) fully inside a `view_h` viewport.
pub fn scroll_into_view(scroll: f32, slot: (f32, f32), view_h: f32) -> f32 {
    let (top, h) = slot;
    if top - PAD < scroll {
        (top - PAD).max(0.0)
    } else if top + h + PAD > scroll + view_h {
        (top + h + PAD - view_h).max(0.0)
    } else {
        scroll
    }
}

/// Inputs of one frame.
pub struct TrayView<'a> {
    /// `None` while the first read is in flight.
    pub state: Option<&'a TrayState>,
    /// `desktop.tray_uia`.
    pub uia: bool,
    /// The Windows tray is hidden (taskbar replaced) and can peek.
    pub can_peek: bool,
    pub icons: &'a IconCache,
    pub press: &'a PressFeedback<u64>,
    pub focused: Option<usize>,
    pub scroll: f32,
}

/// Decoded tray icons keyed by item key (+ PNG length, so a changed icon re-decodes).
#[derive(Default)]
pub struct IconCache(Vec<(u64, usize, Option<(u32, u32, Arc<[u8]>)>)>);

impl IconCache {
    fn get(&self, it: &TrayItem) -> Option<&(u32, u32, Arc<[u8]>)> {
        let len = it.icon_png.as_ref().map_or(0, |p| p.len());
        self.0.iter().find(|(k, l, _)| *k == it.key && *l == len).and_then(|(_, _, d)| d.as_ref())
    }

    /// Decodes icons not seen yet; keeps at most the current items.
    pub fn sync(&mut self, items: &[TrayItem]) {
        self.0.retain(|(k, l, _)| items.iter().any(|i| i.key == *k && i.icon_png.as_ref().map_or(0, |p| p.len()) == *l));
        for it in items {
            let len = it.icon_png.as_ref().map_or(0, |p| p.len());
            if !self.0.iter().any(|(k, l, _)| *k == it.key && *l == len) {
                let decoded = it.icon_png.as_deref().and_then(decode_icon);
                self.0.push((it.key, len, decoded));
            }
        }
    }
}

/// PNG → premultiplied BGRA, at most [`ICON_PX`] square.
pub fn decode_icon(png: &[u8]) -> Option<(u32, u32, Arc<[u8]>)> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?.to_rgba8();
    let img = if img.width() > ICON_PX || img.height() > ICON_PX {
        image::imageops::resize(&img, ICON_PX, ICON_PX, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for px in img.pixels() {
        let [r, g, b, a] = px.0;
        let pm = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
        out.extend_from_slice(&[pm(b), pm(g), pm(r), a]);
    }
    Some((w, h, out.into()))
}

/// Builds the popover content in card-local DIPs; returns the canvas and its total content height.
pub fn build(v: &TrayView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<TrayAction>, f32) {
    let mut c: Canvas<TrayAction> = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let muted = p.readable_muted(p.pill_bg);
    let hh = SectionHeader::height(tokens);
    let mut y = PAD - v.scroll;
    SectionHeader::new("Background apps").draw(&mut c, Rect::new(PAD, y, IW, hh), None::<TrayAction>);
    y += hh;
    let items = match v.state {
        Some(TrayState::Live(items)) if v.uia && !items.is_empty() => Some(items),
        _ => None,
    };
    match (items, v.state) {
        (Some(items), _) => {
            let shown = &items[..items.len().min(MAX_ROWS)];
            let g = Rect::new(PAD, y, IW, ROW_H * shown.len() as f32);
            c.fill(g, 12.0, p.pill_bg);
            for (i, it) in shown.iter().enumerate() {
                let r = Rect::new(PAD, y + ROW_H * i as f32, IW, ROW_H);
                let a = TrayAction::Invoke(it.key);
                if c.hovered(&r) {
                    c.fill(r.inset(2.,2.), 12.0, p.pill_hover);
                }
                let ir = Rect::new(r.x + 12.0, r.y + (ROW_H - ICON) * 0.5, ICON, ICON);
                let s = v.press.scale(it.key);
                c.with_transform(ir, s, (0.0, 0.0), |c| match v.icons.get(it) {
                    Some((w, h, bgra)) => {
                        c.bitmap_rounded(ir, 4.0, BitmapData { key: it.key ^ 0x7A4, width: *w, height: *h, bgra: bgra.clone() });
                    }
                    None => {
                        c.fill(ir, 7., p.pill_hover);
                        let letter = it.name.chars().next().unwrap_or('?').to_uppercase().to_string();
                        c.text(ir,letter,FontRole::Body,p.accent,Align::Center);
                    }
                });
                c.text(Rect::new(ir.right() + 12.0, r.y, IW - 92.0, ROW_H), &*it.name, FontRole::Body, p.text, Align::Left);
                if v.focused == Some(i) {
                    focus_ring(&mut c, r.inset(1.0, 1.0), 8.0, p.accent);
                }
                let more = Rect::new(r.right()-42.,r.y+3.,38.,ROW_H-6.);
                if c.hovered(&more) { c.fill(more,10.,p.panel_bg); }
                c.text(more,"•••",FontRole::Small,if c.hovered(&more){p.accent}else{muted},Align::Center);
                c.hit(r,a);
                c.hit(more,TrayAction::Menu(it.key));
            }
            y = g.bottom();
            c.text_wrap(Rect::new(PAD + 4.0, y + 6.0, IW - 8.0, HINT_H - 8.0), HINT, FontRole::Small, muted, Align::Left);
            y += HINT_H;
            if v.can_peek {
                let pr = Rect::new(PAD, y, IW, ROW_H);
                c.fill(pr, 12.0, p.pill_bg);
                let row = ListRow { label: "Peek Windows tray", ..Default::default() };
                row.draw(&mut c, pr, ListRowStyle { value: Some("›"), ..Default::default() }, Some(TrayAction::Peek));
                if v.focused == Some(shown.len()) {
                    focus_ring(&mut c, pr.inset(1.0, 1.0), 12.0, p.accent);
                }
                y = pr.bottom();
            }
        }
        (None, None) if v.uia => {
            let g = Rect::new(PAD, y, IW, ROW_H);
            c.fill(g, 12.0, p.pill_bg);
            c.text(Rect::new(PAD + 12.0, y, IW - 24.0, ROW_H), "Reading the tray…", FontRole::Body, muted, Align::Left);
            y = g.bottom();
        }
        _ => {
            // Honest fallback: say why the list is missing and offer the Windows tray itself.
            let (title, body) = if !v.uia {
                ("Tray icon reading is off", "Turn on tray icons in Settings › Desktop to list them here.")
            } else if matches!(v.state, Some(TrayState::Live(_))) {
                ("No background apps", "Nothing is running in the notification area.")
            } else {
                ("Windows isn't sharing its tray", "Explorer didn't answer the accessibility query.")
            };
            let h = if v.can_peek { FALLBACK_H } else { 80.0 };
            let g = Rect::new(PAD, y, IW, h);
            c.fill(g, 12.0, p.pill_bg);
            c.text(Rect::new(PAD + 12.0, y + 12.0, IW - 24.0, 22.0), title, FontRole::Body, p.text, Align::Left);
            c.text_wrap(Rect::new(PAD + 12.0, y + 36.0, IW - 24.0, 36.0), body, FontRole::Small, muted, Align::Left);
            if v.can_peek {
                let b = Rect::new(PAD + 12.0, y + 80.0, 160.0, 32.0);
                Button::new("Peek Windows tray", ButtonStyle::Secondary).draw(&mut c, b, Some(TrayAction::Peek));
                if v.focused == Some(0) {
                    focus_ring(&mut c, b.inset(-2.0, -2.0), 10.0, p.accent);
                }
            }
            y = g.bottom();
        }
    }
    (c, (y + v.scroll + PAD).ceil())
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<TrayAction>>,
    icons: IconCache,
    press: PressFeedback<u64>,
    dirty: Option<Rect>,
    rehide_armed: bool,
    focused: Option<usize>,
    pressed: Option<TrayAction>,
    scroll: f32,
    content_h: f32,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().map(|mut g| f(&mut g)))
}

pub fn is_open() -> bool {
    with_state(|s| s.pop.as_ref().is_some_and(Pop::is_visible)).unwrap_or(false)
}

/// Toggles the popover under `anchor`.
pub fn toggle_at(anchor: &BarAnchor) {
    if is_open() {
        hide();
        return;
    }
    let shared = crate::app::shared();
    if crate::app::game_on_panel_monitor(anchor.popover()) {
        return;
    }
    pop::hide_all_except("background_apps");
    let animate = crate::app::animations();
    with_state(|s| {
        s.press = PressFeedback::default();
        s.press.set_animate(animate);
        s.dirty = None;
        s.focused = None;
        s.pressed = None;
        s.scroll = 0.0;
        s.pop.get_or_insert_with(|| Pop::new(pop::MSG_TRAY)).show(anchor.popover());
    });
    // Starts the Explorer event watch (debounced re-reads) only while open.
    shared.set_tray_wanted(true);
    render();
}

pub fn hide() {
    let was = with_state(|s| {
        s.pop.as_mut().is_some_and(|p| {
            let v = p.is_visible();
            p.set_frames(false);
            p.hide();
            v
        })
    });
    if was == Some(true) {
        crate::app::shared().set_tray_wanted(false);
    }
}

/// Drops popover UI state before OLE / COM teardown on process exit.
pub fn teardown() {
    with_state(|s| *s = State::default());
}

/// Tray data changed (worker) while open.
pub fn refresh() {
    if is_open() {
        render();
    }
}

/// Re-hides a peeked Windows tray (owner timer).
pub fn rehide() {
    if let Some(o) = pop::owner() {
        crate::frame::disarm_timer(o, REHIDE_TIMER);
    }
    with_state(|s| s.rehide_armed = false);
    if crate::taskbar_ctl::is_peeking() {
        crate::taskbar_ctl::peek_tray(false);
    }
}

/// Peeks the hidden Windows tray and arms the re-hide timer.
pub fn peek() {
    crate::taskbar_ctl::peek_tray(true);
    if let Some(o) = pop::owner() {
        crate::frame::arm_timer(o, REHIDE_TIMER, REHIDE_MS, None);
        with_state(|s| s.rehide_armed = true);
    }
}

/// Peeks the tray with a menu grace window so hiding our popover or opening an app's menu does not
/// immediately cancel the peek.
fn peek_for_menu() {
    crate::taskbar_ctl::peek_tray_for_menu();
    if let Some(o) = pop::owner() {
        crate::frame::arm_timer(o, REHIDE_TIMER, REHIDE_MS, None);
        with_state(|s| s.rehide_armed = true);
    }
}

fn render() {
    let shared = crate::app::shared();
    let state = shared.tray.lock().clone();
    let cfg = crate::app::config();
    let uia = cfg.desktop.tray_uia;
    let can_peek = cfg.desktop.taskbar_mode == aether_types::TaskbarMode::Replace;
    let tokens = pop::tokens();
    with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return };
        if !p.is_visible() {
            return;
        }
        if let Some(TrayState::Live(items)) = state.as_deref() {
            s.icons.sync(items);
        }
        let max_h = p.max_height_dip().unwrap_or(560.0).max(200.0);
        let view = TrayView {
            state: state.as_deref(),
            uia,
            can_peek,
            icons: &s.icons,
            press: &s.press,
            focused: s.focused,
            scroll: s.scroll,
        };
        let (canvas, total_h) = build(&view, &tokens, p.mouse);
        s.content_h = total_h;
        let max_scroll = (total_h - max_h).max(0.0);
        let dirty = s.dirty.take();
        if s.scroll > max_scroll {
            s.scroll = max_scroll;
            let (canvas, _) = build(&TrayView { scroll: s.scroll, ..view }, &tokens, p.mouse);
            p.present(&tokens, canvas, (WIDTH, total_h.min(max_h)));
        } else {
            p.present_dirty(&tokens, canvas, (WIDTH, total_h.min(max_h)), dirty);
        }
        p.set_frames(s.press.is_moving());
    });
}

/// Drains popover input.
pub fn pump() {
    let Some(inputs) = with_state(|s| s.pop.as_mut().map(Pop::inputs)).flatten() else { return };
    let mut redraw = false;
    let mut run: Option<TrayAction> = None;
    let mut menu: Option<u64> = None;
    for ev in inputs {
        match ev {
            Input::Dismissed => {
                with_state(|s| {
                    s.press.release_all();
                    if let Some(p) = s.pop.as_mut() {
                        p.set_frames(false);
                    }
                });
                crate::app::shared().set_tray_wanted(false);
                return;
            }
            Input::Frame(dt) => {
                let moving = with_state(|s| s.press.step(dt)).unwrap_or(false);
                redraw = true;
                if !moving {
                    with_state(|s| s.pop.as_mut().map(|p| p.set_frames(false)));
                }
            }
            Input::Move(x, y) => {
                redraw |= with_state(|s| {
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    p.mouse = Some((x, y));
                    let after = p.hit_at_mouse().map(|(r, _)| r);
                    if before == after {
                        return false;
                    }
                    s.dirty = pop::pad_union(before, after, 2.0);
                    true
                })
                .unwrap_or(false);
            }
            Input::Leave => {
                redraw |= with_state(|s| s.pop.as_mut().is_some_and(|p| p.mouse.take().is_some())).unwrap_or(false);
            }
            Input::Down(x, y) => {
                with_state(|s| {
                    s.pressed = s.pop.as_ref().and_then(|p|p.hit_at((x,y))).map(|(_,a)|a);
                    if let Some(TrayAction::Invoke(k)) = s.pressed {
                        s.press.press(k);
                    }
                });
                redraw = true;
            }
            Input::Up(x, y) => {
                run = with_state(|s| {
                    s.press.release_all();
                    let down = s.pressed.take();
                    s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)
                        .filter(|a|Some(a)==down.as_ref())
                })
                .flatten();
                redraw = true;
            }
            Input::RightUp(x, y) => {
                if let Some(TrayAction::Invoke(k) | TrayAction::Menu(k)) = with_state(|s| s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)).flatten() {
                    menu = Some(k);
                }
            }
            Input::Wheel(delta) => {
                redraw |= with_state(|s| {
                    let max_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(560.0);
                    let changed = pop::wheel_scroll(&mut s.scroll, delta, ROW_H, s.content_h, max_h);
                    if changed {
                        s.dirty = None;
                    }
                    changed
                })
                .unwrap_or(false);
            }
            Input::Key(vk) => {
                let shared = crate::app::shared();
                let state = shared.tray.lock().clone();
                let cfg = crate::app::config();
                let can_peek = cfg.desktop.taskbar_mode == aether_types::TaskbarMode::Replace;
                // Mirrors `build`: rows only while reading is on and the list is non-empty.
                let items: Vec<u64> = match state.as_deref() {
                    Some(TrayState::Live(list)) if cfg.desktop.tray_uia => list.iter().take(MAX_ROWS).map(|i| i.key).collect(),
                    _ => Vec::new(),
                };
                let focused = with_state(|s| s.focused).flatten();
                match key_outcome(vk, focused, items.len(), can_peek) {
                    KeyOutcome::Focus(i) => {
                        let hh = SectionHeader::height(&pop::tokens());
                        redraw |= with_state(|s| {
                            s.focused = Some(i);
                            let view_h = s.pop.as_ref().and_then(Pop::max_height_dip).unwrap_or(560.0).min(s.content_h.max(1.0));
                            s.scroll = scroll_into_view(s.scroll, slot_rect(i, items.len(), hh), view_h);
                            s.dirty = None;
                            true
                        })
                        .unwrap_or(false);
                    }
                    KeyOutcome::Open(i) => run = items.get(i).map(|&k| TrayAction::Invoke(k)),
                    KeyOutcome::Menu(i) => menu = items.get(i).copied(),
                    KeyOutcome::Peek => run = Some(TrayAction::Peek),
                    KeyOutcome::None => {}
                }
            }
            Input::Back => {}
        }
    }
    match menu.map(TrayAction::Menu).or(run) {
        Some(action @ (TrayAction::Invoke(key) | TrayAction::Menu(key))) => {
            let item = crate::app::shared().tray.lock().as_deref().and_then(|state| match state {
                TrayState::Live(items) => items.iter().find(|it| it.key == key).cloned(),
                _ => None,
            });
            hide();
            if let Some(item) = item {
                activate_item(item, matches!(action,TrayAction::Menu(_)));
            } else {
                crate::app::set_bar_toast("The tray changed. Open Background apps again.".into(),false);
            }
            return;
        }
        Some(TrayAction::Peek) => {
            hide();
            peek();
            return;
        }
        None => {}
    }
    if redraw && is_open() {
        render();
    }
}

/// Prefer the actual app window. A tray icon can have a different default
/// action (for instance, starting a capture), and overflow keys are not UIA IDs.
fn activate_item(item: TrayItem, menu: bool) {
    let owner = pop::owner().map(|h|h.0 as isize);
    if menu { peek_for_menu(); }
    crate::app::shared().run_shell(move || {
        let exe = item.exe.as_deref();
        if !menu {
            if exe.is_some_and(aether_system::tray_icons::focus_tray_app) { return Ok(String::new()); }
            if exe.is_some_and(|e|e.eq_ignore_ascii_case("ShareX.exe")) {
                return Err("ShareX could not be restored. Use its ••• menu.".into());
            }
            if let Some(raw) = owner {
                // SAFETY: post only to Snow's message-only window.
                unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(windows::Win32::Foundation::HWND(raw as *mut _)), pop::MSG_DATA,
                    windows::Win32::Foundation::WPARAM(DATA_PEEK), windows::Win32::Foundation::LPARAM(0)); }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(140));
        if let Some(pt) = aether_system::tray_icons::live_action(&item.name,exe,menu)? {
            right_click_at(pt);
        }
        Ok(String::new())
    });
}

/// Tagged absolute right click at screen point `pt` (virtual desktop).
fn right_click_at(pt: (i32, i32)) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };
    // SAFETY: plain metrics queries.
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    };
    let nx = ((pt.0 - vx) as i64 * 65_535 / (vw - 1).max(1) as i64) as i32;
    let ny = ((pt.1 - vy) as i64 * 65_535 / (vh - 1).max(1) as i64) as i32;
    let ev = |flags: MOUSE_EVENT_FLAGS| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: nx,
                dy: ny,
                mouseData: 0,
                dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: crate::win_key::HOOK_TAG,
            },
        },
    };
    let inputs = [ev(MOUSEEVENTF_MOVE), ev(MOUSEEVENTF_RIGHTDOWN), ev(MOUSEEVENTF_RIGHTUP)];
    // SAFETY: a stack array of fully initialized mouse inputs.
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control_center::pop::test_util::*;
    use aether_types::Config;
    use aether_ui::scene::Cmd;

    fn tokens() -> DesignTokens {
        DesignTokens::from_config(&Config::default())
    }

    fn texts(c: &Canvas<TrayAction>) -> Vec<String> {
        c.cmds
            .iter()
            .filter_map(|c| match c {
                Cmd::Text { text, .. } | Cmd::TextWrap { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect()
    }

    fn png(w: u32, h: u32) -> Arc<[u8]> {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([255, 0, 0, 128]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner().into()
    }

    fn item(key: u64, name: &str, icon: Option<Arc<[u8]>>) -> TrayItem {
        TrayItem { key, name: name.into(), exe: None, icon_png: icon, promoted: false, invokable: true }
    }

    #[test]
    fn live_items_show_icons_or_glyphs_and_invoke() {
        let state = TrayState::Live(vec![item(1, "Sync", Some(png(64, 64))), item(2, "Chat", None)]);
        let mut icons = IconCache::default();
        if let TrayState::Live(items) = &state {
            icons.sync(items);
        }
        let press = PressFeedback::default();
        let v = TrayView { state: Some(&state), uia: true, can_peek: true, icons: &icons, press: &press, focused: None, scroll: 0.0 };
        let (c, h) = build(&v, &tokens(), None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "Sync") && t.iter().any(|x| x == "Chat") && t.iter().any(|x| x == "C"));
        let bmp = c.cmds.iter().find_map(|k| match k {
            Cmd::BitmapRounded { bitmap, .. } => Some((bitmap.width, bitmap.height, bitmap.bgra.len())),
            _ => None,
        });
        assert_eq!(bmp, Some((ICON_PX, ICON_PX, (ICON_PX * ICON_PX * 4) as usize)), "decoded + downscaled");
        assert!(c.hits.iter().any(|(_, a)| *a == TrayAction::Invoke(1)) && c.hits.iter().any(|(_, a)| *a == TrayAction::Invoke(2)));
        assert_clamped(&c.cmds);
        assert!(c.hits.iter().all(|(r, _)| r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
    }

    #[test]
    fn unavailable_or_off_shows_an_honest_fallback() {
        let icons = IconCache::default();
        let press = PressFeedback::default();
        let v = TrayView { state: Some(&TrayState::Unavailable), uia: true, can_peek: true, icons: &icons, press: &press, focused: None, scroll: 0.0 };
        let (c, _) = build(&v, &tokens(), None);
        assert!(texts(&c).iter().any(|x| x == "Windows isn't sharing its tray"));
        assert!(c.hits.iter().any(|(_, a)| *a == TrayAction::Peek));
        let live = TrayState::Live(vec![item(1, "Sync", None)]);
        let v = TrayView { state: Some(&live), uia: false, can_peek: false, icons: &icons, press: &press, focused: None, scroll: 0.0 };
        let (c, _) = build(&v, &tokens(), None);
        assert!(texts(&c).iter().any(|x| x == "Tray icon reading is off"));
        assert!(!texts(&c).iter().any(|x| x == "Sync"), "names hidden when reading is off");
        assert!(!c.hits.iter().any(|(_, a)| *a == TrayAction::Peek), "no peek when the tray is already visible");
        assert_clamped(&c.cmds);
        let v = TrayView { state: None, uia: true, can_peek: false, icons: &icons, press: &press, focused: None, scroll: 0.0 };
        assert!(texts(&build(&v, &tokens(), None).0).iter().any(|x| x == "Reading the tray…"));
    }

    #[test]
    fn icon_decode_premultiplies_and_caches() {
        let (w, h, px) = decode_icon(&png(16, 16)).unwrap();
        assert_eq!((w, h), (16, 16));
        assert_eq!(&px[..4], &[0, 0, 128, 128], "BGRA premultiplied");
        assert!(decode_icon(b"not a png").is_none());
        let mut cache = IconCache::default();
        let items = vec![item(7, "A", Some(png(8, 8)))];
        cache.sync(&items);
        cache.sync(&items);
        assert_eq!(cache.0.len(), 1);
        cache.sync(&[]);
        assert!(cache.0.is_empty());
    }

    #[test]
    fn keyboard_reaches_open_menu_and_peek() {
        use pop::{VK_APPS, VK_DOWN, VK_F10, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP};
        // 2 rows + peek slot.
        assert_eq!(key_outcome(VK_DOWN, None, 2, true), KeyOutcome::Focus(0));
        assert_eq!(key_outcome(VK_UP, None, 2, true), KeyOutcome::Focus(2), "wraps to the peek slot");
        assert_eq!(key_outcome(VK_RETURN, Some(1), 2, true), KeyOutcome::Open(1));
        assert_eq!(key_outcome(VK_SPACE, Some(2), 2, true), KeyOutcome::Peek);
        for vk in [VK_RIGHT, VK_APPS, VK_F10] {
            assert_eq!(key_outcome(vk, Some(0), 2, true), KeyOutcome::Menu(0));
        }
        assert_eq!(key_outcome(VK_RIGHT, Some(2), 2, true), KeyOutcome::None, "no menu on the peek slot");
        assert_eq!(key_outcome(VK_LEFT, Some(0), 2, true), KeyOutcome::None);
        // Fallback card: the Peek button is focusable and Enter reaches it even unfocused.
        assert_eq!(key_outcome(VK_DOWN, None, 0, true), KeyOutcome::Focus(0));
        assert_eq!(key_outcome(VK_RETURN, Some(0), 0, true), KeyOutcome::Peek);
        assert_eq!(key_outcome(VK_RETURN, None, 0, true), KeyOutcome::Peek);
        // Taskbar not replaced: no peek slot.
        assert_eq!(key_outcome(VK_DOWN, None, 0, false), KeyOutcome::None);
        assert_eq!(key_outcome(VK_RETURN, None, 0, false), KeyOutcome::None);
        assert_eq!(key_outcome(VK_UP, Some(0), 1, false), KeyOutcome::Focus(0));
    }

    #[test]
    fn focus_scrolls_into_view() {
        let hh = 20.0;
        let view = 200.0;
        let (top, h) = slot_rect(10, 20, hh);
        let s = scroll_into_view(0.0, (top, h), view);
        assert!(top + h + PAD <= s + view + 0.01 && top >= s, "row 10 visible after scroll {s}");
        assert_eq!(scroll_into_view(s, slot_rect(0, 20, hh), view), slot_rect(0, 20, hh).0 - PAD, "back to the top");
        assert_eq!(scroll_into_view(0.0, slot_rect(1, 20, hh), view), 0.0, "visible row keeps scroll");
        assert_eq!(slot_rect(2, 2, hh).0, PAD + hh + 2.0 * ROW_H + HINT_H, "peek slot after the hint");
    }

    #[test]
    fn list_shows_hint_and_fallback_peek_takes_focus() {
        let state = TrayState::Live(vec![item(1, "Sync", None)]);
        let icons = IconCache::default();
        let press = PressFeedback::default();
        let v = TrayView { state: Some(&state), uia: true, can_peek: true, icons: &icons, press: &press, focused: Some(1), scroll: 0.0 };
        let (c, h) = build(&v, &tokens(), None);
        assert!(texts(&c).iter().any(|x| x == HINT));
        let peek = c.hits.iter().find(|(_, a)| *a == TrayAction::Peek).map(|(r, _)| *r).unwrap();
        assert!((peek.y - slot_rect(1, 1, SectionHeader::height(&tokens())).0).abs() < 0.5, "slot_rect matches layout");
        assert!(peek.bottom() <= h + 0.01);
        assert_clamped(&c.cmds);
        let plain = |c: &Canvas<TrayAction>| c.cmds.len();
        let v0 = TrayView { state: Some(&TrayState::Unavailable), uia: true, can_peek: true, icons: &icons, press: &press, focused: None, scroll: 0.0 };
        let v1 = TrayView { focused: Some(0), ..TrayView { state: Some(&TrayState::Unavailable), uia: true, can_peek: true, icons: &icons, press: &press, focused: None, scroll: 0.0 } };
        assert!(plain(&build(&v1, &tokens(), None).0) > plain(&build(&v0, &tokens(), None).0), "focus ring drawn on the fallback Peek");
    }

    #[test]
    fn native_background_actions() {
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let state = TrayState::Live(vec![item(1,"Music",None),item(2,"Sync",None),item(3,"Task Manager",None)]);
        let icons = IconCache::default();
        let press = PressFeedback::default();
        for (dpi,scale) in [(96,1.),(144,1.15),(192,1.35)] {
            let mut cfg = Config::default();
            cfg.typography.ui_scale = scale;
            let t = DesignTokens::from_config(&cfg);
            let v = TrayView {state:Some(&state),uia:true,can_peek:true,icons:&icons,press:&press,focused:Some(1),scroll:0.};
            let (c,h) = build(&v,&t,Some((310.,60.)));
            for k in 1..=3 {
                let r=c.hits.iter().find(|(_,a)|*a==TrayAction::Menu(k)).unwrap().0;
                let hit=|x|c.hits.iter().rev().find(|(r2,_)|r2.contains((x,r.y+10.))).map(|(_,a)|a.clone());
                assert_eq!(hit(r.x+5.),Some(TrayAction::Menu(k)));
                assert_eq!(hit(60.),Some(TrayAction::Invoke(k)));
            }
            crate::d2d::review_scene(&gfx,&t,&c.cmds,(WIDTH,h),dpi,&format!("background-{dpi}"));
        }
    }

    #[test]
    fn press_settles_to_zero_hz() {
        let mut press = PressFeedback::<u64>::default();
        press.press(1);
        press.release_all();
        settle(|dt| press.step(dt));
        assert!(!press.is_moving());
        assert_zero_subscribers();
    }
}
