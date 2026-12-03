//! Background apps popover: the Windows notification-area (tray) apps, read through UI
//! Automation by `aether_system::tray_icons`, under the bar's tray pill.
//!
//! - Rows show the app icon (registry `IconSnapshot` PNG, else a glyph) and its name. Names and
//!   icons are display-only: never logged, never persisted.
//! - Left click invokes the item (UIA `InvokePattern`); when that fails the hidden Windows tray
//!   peeks instead.
//! - Right click opens the app's own tray menu: the tray peeks, a tagged right click is injected
//!   at the item's bounds, and the tray re-hides on a timer.
//! - `TrayState::Unavailable` (or `desktop.tray_uia = false`) shows an honest fallback card.
//!
//! Tray reads run only while this popover is open ([`crate::worker::Shared::set_tray_wanted`]).

use std::cell::RefCell;
use std::sync::Arc;

use aether_types::{DesignTokens, TrayItem, TrayState};
use aether_ui::motion::PressFeedback;
use aether_ui::scene::{Align, BitmapData, Canvas, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, SectionHeader};

use crate::anchor::BarAnchor;
use crate::control_center::pop::{self, Input, Pop};

pub const WIDTH: f32 = 344.0;
const PAD: f32 = 16.0;
const IW: f32 = WIDTH - 2.0 * PAD;
const ROW_H: f32 = 44.0;
const ICON: f32 = 20.0;
/// Rows shown at most (the tray rarely has more; the card never scrolls).
const MAX_ROWS: usize = 14;
/// Re-hides a peeked Windows tray (owner window timer id).
pub const REHIDE_TIMER: usize = 0x7E;
const REHIDE_MS: u32 = 8_000;
/// `MSG_DATA` code: an invoke failed on the worker, peek the tray instead (UI thread).
pub const DATA_PEEK: usize = 0x10;
/// Icons are decoded at most this large (px).
const ICON_PX: u32 = 32;

const GLYPH_APP: &str = "\u{E74C}";

#[derive(Debug, Clone, PartialEq)]
pub enum TrayAction {
    Invoke(u64),
    Peek,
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

/// Builds the popover content in card-local DIPs; returns the canvas and its height.
pub fn build(v: &TrayView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<TrayAction>, f32) {
    let mut c: Canvas<TrayAction> = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let hh = SectionHeader::height(tokens);
    SectionHeader::new("Background apps").draw(&mut c, Rect::new(PAD, PAD, IW, hh), None::<TrayAction>);
    let mut y = PAD + hh;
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
                    c.fill(r, 12.0, p.pill_hover);
                }
                let ir = Rect::new(r.x + 12.0, r.y + (ROW_H - ICON) * 0.5, ICON, ICON);
                let s = v.press.scale(it.key);
                c.with_transform(ir, s, (0.0, 0.0), |c| match v.icons.get(it) {
                    Some((w, h, bgra)) => {
                        c.bitmap_rounded(ir, 4.0, BitmapData { key: it.key ^ 0x7A4, width: *w, height: *h, bgra: bgra.clone() });
                    }
                    None => c.text(ir, GLYPH_APP, FontRole::Icon, p.muted, Align::Center),
                });
                c.text(Rect::new(ir.right() + 12.0, r.y, IW - 56.0, ROW_H), &*it.name, FontRole::Body, p.text, Align::Left);
                if i + 1 < shown.len() {
                    let sep = aether_types::ThemePalette::with_alpha(p.border, 0x80);
                    c.line((ir.right() + 12.0, r.bottom() - 0.5), (PAD + IW, r.bottom() - 0.5), sep, 1.0);
                }
                c.hit(r, a);
            }
            y = g.bottom();
        }
        (None, None) if v.uia => {
            let g = Rect::new(PAD, y, IW, ROW_H);
            c.fill(g, 12.0, p.pill_bg);
            c.text(Rect::new(PAD + 12.0, y, IW - 24.0, ROW_H), "Reading the tray…", FontRole::Body, p.muted, Align::Left);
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
            let h = if v.can_peek { 116.0 } else { 72.0 };
            let g = Rect::new(PAD, y, IW, h);
            c.fill(g, 12.0, p.pill_bg);
            c.text(Rect::new(PAD + 12.0, y + 12.0, IW - 24.0, 22.0), title, FontRole::Body, p.text, Align::Left);
            c.text(Rect::new(PAD + 12.0, y + 36.0, IW - 24.0, 22.0), body, FontRole::Small, p.muted, Align::Left);
            if v.can_peek {
                let b = Rect::new(PAD + 12.0, y + 72.0, 160.0, 32.0);
                Button::new("Peek Windows tray", ButtonStyle::Secondary).draw(&mut c, b, Some(TrayAction::Peek));
            }
            y = g.bottom();
        }
    }
    (c, (y + PAD).ceil())
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<TrayAction>>,
    icons: IconCache,
    press: PressFeedback<u64>,
    dirty: Option<Rect>,
    rehide_armed: bool,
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
#[allow(dead_code)] // TODO(seam): W2A bar/chord callers.
pub fn toggle_at(anchor: &BarAnchor) {
    if is_open() {
        hide();
        return;
    }
    let shared = crate::app::shared();
    if shared.game_focus() != crate::worker::GAME_FOCUS_NONE {
        return;
    }
    crate::control_center::hide();
    crate::today::hide();
    crate::quick_captures::hide();
    let animate = crate::app::animations();
    with_state(|s| {
        s.press = PressFeedback::default();
        s.press.set_animate(animate);
        s.dirty = None;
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
        let view = TrayView { state: state.as_deref(), uia, can_peek, icons: &s.icons, press: &s.press };
        let (canvas, h) = build(&view, &tokens, p.mouse);
        let dirty = s.dirty.take();
        p.present_dirty(&tokens, canvas, (WIDTH, h), dirty);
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
                    s.dirty = match (before, after) {
                        (Some(a), Some(b)) => {
                            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
                            Some(Rect::new(x - 2.0, y - 2.0, a.right().max(b.right()) - x + 4.0, a.bottom().max(b.bottom()) - y + 4.0))
                        }
                        (a, b) => a.or(b).map(|r| Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0)),
                    };
                    true
                })
                .unwrap_or(false);
            }
            Input::Leave => {
                redraw |= with_state(|s| s.pop.as_mut().is_some_and(|p| p.mouse.take().is_some())).unwrap_or(false);
            }
            Input::Down(x, y) => {
                with_state(|s| {
                    if let Some((_, TrayAction::Invoke(k))) = s.pop.as_ref().and_then(|p| p.hit_at((x, y))) {
                        s.press.press(k);
                    }
                });
                redraw = true;
            }
            Input::Up(x, y) => {
                run = with_state(|s| {
                    s.press.release_all();
                    s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)
                })
                .flatten();
                redraw = true;
            }
            Input::RightUp(x, y) => {
                if let Some(TrayAction::Invoke(k)) = with_state(|s| s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)).flatten() {
                    menu = Some(k);
                }
            }
            Input::Key(_) | Input::Wheel(_) | Input::Back => {}
        }
    }
    if let Some(key) = menu {
        open_in_windows_tray(key);
        return;
    }
    match run {
        Some(TrayAction::Invoke(key)) => {
            hide();
            invoke(key);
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

/// UIA invoke on a short-lived thread (the tray worker may take up to its 500 ms budget); a
/// failure peeks the Windows tray on the UI thread.
fn invoke(key: u64) {
    let owner = pop::owner().map(|h| h.0 as isize);
    let spawned = std::thread::Builder::new().name("aether-tray-invoke".into()).spawn(move || {
        if aether_system::tray_icons::invoke(key).is_err() {
            if let Some(raw) = owner {
                // SAFETY: posting to our own owner window.
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        Some(windows::Win32::Foundation::HWND(raw as *mut _)),
                        pop::MSG_DATA,
                        windows::Win32::Foundation::WPARAM(DATA_PEEK),
                        windows::Win32::Foundation::LPARAM(0),
                    );
                }
            }
        }
    });
    if spawned.is_err() {
        peek();
    }
}

/// "Open in Windows tray": peek the tray, then right-click the item where it is (tagged input,
/// so AetherShell's own hooks ignore it); the tray re-hides on a timer.
fn open_in_windows_tray(key: u64) {
    hide();
    peek();
    let _ = std::thread::Builder::new().name("aether-tray-menu".into()).spawn(move || {
        // Give a peeked tray a moment to lay out before asking for bounds.
        std::thread::sleep(std::time::Duration::from_millis(120));
        if let Some(r) = aether_system::tray_icons::bounds(key) {
            right_click_at(((r.left + r.right) / 2, (r.top + r.bottom) / 2));
        }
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
        c.cmds.iter().filter_map(|c| if let Cmd::Text { text, .. } = c { Some(text.to_string()) } else { None }).collect()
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
        let v = TrayView { state: Some(&state), uia: true, can_peek: true, icons: &icons, press: &press };
        let (c, h) = build(&v, &tokens(), None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "Sync") && t.iter().any(|x| x == "Chat") && t.iter().any(|x| x == GLYPH_APP));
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
        let v = TrayView { state: Some(&TrayState::Unavailable), uia: true, can_peek: true, icons: &icons, press: &press };
        let (c, _) = build(&v, &tokens(), None);
        assert!(texts(&c).iter().any(|x| x == "Windows isn't sharing its tray"));
        assert!(c.hits.iter().any(|(_, a)| *a == TrayAction::Peek));
        let live = TrayState::Live(vec![item(1, "Sync", None)]);
        let v = TrayView { state: Some(&live), uia: false, can_peek: false, icons: &icons, press: &press };
        let (c, _) = build(&v, &tokens(), None);
        assert!(texts(&c).iter().any(|x| x == "Tray icon reading is off"));
        assert!(!texts(&c).iter().any(|x| x == "Sync"), "names hidden when reading is off");
        assert!(!c.hits.iter().any(|(_, a)| *a == TrayAction::Peek), "no peek when the tray is already visible");
        assert_clamped(&c.cmds);
        let v = TrayView { state: None, uia: true, can_peek: false, icons: &icons, press: &press };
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
    fn press_settles_to_zero_hz() {
        let mut press = PressFeedback::<u64>::default();
        press.press(1);
        press.release_all();
        settle(|dt| press.step(dt));
        assert!(!press.is_moving());
        assert_zero_subscribers();
    }
}
