//! Quick Captures popover: the newest six screenshots under the bar's Shots pill.
//!
//! A level-2 [`aether_ui::PopoverHost`] (344 DIP wide; dismisses on blur). Header "Screenshots"
//! with a ghost "Capture" (Screen Lens region capture; never the Snipping Tool URI), a 2×3 grid of
//! `ThumbSize::Quick` (152×86) thumbnails decoded on the worker (`pill_bg` placeholders while
//! loading, r8 via `BitmapRounded`) and an "All captures ›" footer into the Hub.
//!
//! - Click / Enter / Ctrl+C copies the capture (`ole_drag::copy_capture`), toasts and credits the
//!   Captures quick action.
//! - Dragging a tile starts an OLE file drag with its thumbnail.
//! - Right click: Open / Reveal / Search image / Delete… (Delete asks inline first).
//! - Opening marks every capture as seen.

use std::cell::RefCell;

use aether_types::{DesignTokens, HubTab, QuickActionKind, ScreenshotItem};
use aether_ui::motion::PressFeedback;
use aether_ui::overlay::menu::{ContextMenuHost, MenuEntry, MenuOutcome, MenuState};
use aether_ui::scene::{Align, BitmapData, Canvas, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, ListRow, ListRowStyle, SectionHeader};
use aether_types::ActionId;

use crate::anchor::BarAnchor;
use crate::control_center::pop::{self, Input, Pop};
use crate::hub_ui::ShotOp;

pub const WIDTH: f32 = 344.0;
const PAD: f32 = 16.0;
const IW: f32 = WIDTH - 2.0 * PAD;
const GAP: f32 = 8.0;
const GROUP_GAP: f32 = 12.0;
const ROW_H: f32 = 44.0;
/// Tiles shown (2 columns × 3 rows).
pub const MAX_TILES: usize = 6;
const COLS: usize = 2;
/// `ThumbSize::Quick` in DIPs.
pub const THUMB_W: f32 = 152.0;
pub const THUMB_H: f32 = 86.0;
/// Pointer travel (DIPs) that turns a press into a drag.
const DRAG_SLOP: f32 = 4.0;

const MENU_OPEN: u32 = 1;
const MENU_REVEAL: u32 = 2;
const MENU_SEARCH: u32 = 3;
const MENU_DELETE: u32 = 4;

#[derive(Debug, Clone, PartialEq)]
pub enum QcAction {
    /// Screen Lens region capture.
    Capture,
    /// Copy tile `i`.
    Copy(usize),
    AllCaptures,
    Delete(String),
    CancelDelete,
}

impl QcAction {
    fn key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        format!("{self:?}").hash(&mut h);
        h.finish()
    }
}

/// Inputs of one Quick Captures frame.
pub struct QcView<'a> {
    /// Newest first, at most [`MAX_TILES`].
    pub items: &'a [ScreenshotItem],
    /// Decoded `Quick` thumbnails (matched by path + mtime).
    pub thumbs: &'a [ScreenshotItem],
    pub selected: Option<usize>,
    /// Inline delete confirmation for this path.
    pub confirm: Option<&'a str>,
    /// `desktop.shell_chords`: Win+Shift+S opens Lens.
    pub shell_chords: bool,
    pub press: &'a PressFeedback<u64>,
}

/// Decoded thumbnail of `item`, if its pixels are ready and well formed.
fn thumb_of<'a>(thumbs: &'a [ScreenshotItem], item: &ScreenshotItem) -> Option<&'a ScreenshotItem> {
    thumbs.iter().find(|t| {
        t.path == item.path
            && t.modified_epoch == item.modified_epoch
            && t.thumb_width > 0
            && t.thumb_bgra.len() == (t.thumb_width * t.thumb_height * 4) as usize
    })
}

/// Grid rect of tile `i` with its top at `y`.
fn tile_rect(y: f32, i: usize) -> Rect {
    let (col, row) = (i % COLS, i / COLS);
    Rect::new(PAD + (THUMB_W + GAP) * col as f32, y + (THUMB_H + GAP) * row as f32, THUMB_W, THUMB_H)
}

fn key_hash(path: &str, mtime: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (path, mtime).hash(&mut h);
    h.finish()
}

/// Builds the popover content in card-local DIPs; returns the canvas and its height.
pub fn build(v: &QcView<'_>, tokens: &DesignTokens, mouse: Option<(f32, f32)>) -> (Canvas<QcAction>, f32) {
    let mut c: Canvas<QcAction> = Canvas::new(tokens.clone(), mouse);
    let p = c.pal;
    let hh = SectionHeader::height(tokens);
    SectionHeader { title: "Screenshots", action: Some("Capture") }.draw(&mut c, Rect::new(PAD, PAD, IW, hh), Some(QcAction::Capture));
    let mut y = PAD + hh;
    if v.items.is_empty() {
        let lines = if v.shell_chords {
            vec!["No screenshots yet", "Choose Capture to grab a region, or press Win+Shift+S"]
        } else {
            vec!["No screenshots yet", "Choose Capture to grab a region"]
        };
        let g = Rect::new(PAD, y, IW, 72.0);
        c.fill(g, 12.0, p.pill_bg);
        c.text(Rect::new(PAD + 12.0, y + 12.0, IW - 24.0, 22.0), lines[0], FontRole::Body, p.text, Align::Left);
        c.text(Rect::new(PAD + 12.0, y + 36.0, IW - 24.0, 22.0), lines[1], FontRole::Small, p.muted, Align::Left);
        y = g.bottom();
    } else {
        for (i, item) in v.items.iter().take(MAX_TILES).enumerate() {
            let r = tile_rect(y, i);
            let a = QcAction::Copy(i);
            let scale = v.press.scale(a.key());
            let hovered = c.hovered(&r);
            let selected = v.selected == Some(i);
            if selected {
                // Keyboard focus: an accent fill just outside the tile (fills only, no stroke).
                let ring = Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0);
                c.fill(ring, 10.0, p.accent);
            }
            c.with_transform(r, scale, (0.0, 0.0), |c| match thumb_of(v.thumbs, item) {
                Some(t) => {
                    let bmp = BitmapData {
                        key: key_hash(&t.path, t.modified_epoch),
                        width: t.thumb_width,
                        height: t.thumb_height,
                        bgra: t.thumb_bgra.clone(),
                    };
                    c.bitmap_rounded(r, 8.0, bmp);
                    if hovered {
                        c.fill(r, 8.0, aether_types::ThemePalette::with_alpha(0xFFFF_FFFF, 0x18));
                    }
                }
                None => {
                    let fill = if hovered { p.pill_hover } else { p.pill_bg };
                    c.fill(r, 8.0, fill);
                }
            });
            c.hit(r, a);
        }
        let rows = v.items.len().min(MAX_TILES).div_ceil(COLS);
        y += (THUMB_H + GAP) * rows as f32 - GAP;
    }
    y += GROUP_GAP;
    if let Some(path) = v.confirm {
        let name = std::path::Path::new(path).file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
        let g = Rect::new(PAD, y, IW, ROW_H + 8.0);
        c.fill(g, 12.0, p.pill_bg);
        c.text(Rect::new(PAD + 12.0, y, IW - 196.0, g.h), format!("Delete {name}?"), FontRole::Body, p.text, Align::Left);
        let go = Rect::new(PAD + IW - 8.0 - 84.0, y + 10.0, 84.0, 32.0);
        let cancel = Rect::new(go.x - 8.0 - 80.0, y + 10.0, 80.0, 32.0);
        Button::new("Cancel", ButtonStyle::Secondary).draw(&mut c, cancel, Some(QcAction::CancelDelete));
        Button::new("Delete", ButtonStyle::Danger).draw(&mut c, go, Some(QcAction::Delete(path.to_string())));
        y = g.bottom();
    } else {
        let r = Rect::new(PAD, y, IW, ROW_H);
        c.fill(r, 12.0, p.pill_bg);
        let row = ListRow { label: "All captures", ..Default::default() };
        row.draw(&mut c, r, ListRowStyle { value: Some("›"), ..Default::default() }, Some(QcAction::AllCaptures));
        y = r.bottom();
    }
    (c, (y + PAD).ceil())
}

/// Next selection for an arrow key over `n` tiles in a 2-column grid.
pub fn move_sel(sel: Option<usize>, n: usize, vk: u16) -> Option<usize> {
    const VK_LEFT: u16 = 0x25;
    const VK_UP: u16 = 0x26;
    const VK_RIGHT: u16 = 0x27;
    const VK_DOWN: u16 = 0x28;
    if n == 0 {
        return None;
    }
    let Some(i) = sel else { return Some(0) };
    let j = match vk {
        VK_LEFT => i.checked_sub(1),
        VK_RIGHT => Some(i + 1),
        VK_UP => i.checked_sub(COLS),
        VK_DOWN => Some(i + COLS),
        _ => Some(i),
    };
    Some(j.filter(|j| *j < n).unwrap_or(i))
}

// ---- Window state ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    pop: Option<Pop<QcAction>>,
    items: Vec<ScreenshotItem>,
    selected: Option<usize>,
    confirm: Option<String>,
    press: PressFeedback<u64>,
    /// Tile pressed and where (for drag detection).
    down: Option<(usize, (f32, f32))>,
    menu: Option<ContextMenuHost>,
    /// Path the context menu acts on.
    menu_path: Option<String>,
    dirty: Option<Rect>,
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
    if shared.game_focus() != crate::worker::GAME_FOCUS_NONE {
        return;
    }
    crate::control_center::hide();
    crate::today::hide();
    crate::background_apps::hide();
    let items: Vec<ScreenshotItem> = shared.shots.lock().iter().take(MAX_TILES).cloned().collect();
    let dpi = anchor.dpi.max(96);
    shared.request_quick_thumbs(items.iter().map(|i| (i.path.clone(), i.modified_epoch)).collect(), dpi as f32 / 96.0);
    // Every capture is seen once the popover shows them.
    crate::app::with_app(|a| a.bar.shared.shots_unseen = 0);
    crate::app::invalidate_bars();
    let animate = crate::app::animations();
    with_state(|s| {
        s.items = items;
        s.selected = None;
        s.confirm = None;
        s.down = None;
        s.dirty = None;
        s.press = PressFeedback::default();
        s.press.set_animate(animate);
        s.pop.get_or_insert_with(|| Pop::new(pop::MSG_QC)).show(anchor.popover());
    });
    render();
}

pub fn hide() {
    with_state(|s| {
        s.down = None;
        s.confirm = None;
        if let Some(m) = s.menu.as_mut() {
            m.dismiss();
        }
        if let Some(p) = s.pop.as_mut() {
            p.set_locked(false);
            p.set_frames(false);
            p.hide();
        }
    });
}

/// Thumbnails decoded (or the screenshot list changed) while open.
pub fn refresh() {
    if is_open() {
        render();
    }
}

fn render() {
    let thumbs = crate::app::shared().quick_thumbs.lock().clone();
    let shell_chords = crate::app::config().desktop.shell_chords;
    let tokens = pop::tokens();
    with_state(|s| {
        let Some(p) = s.pop.as_mut() else { return };
        if !p.is_visible() {
            return;
        }
        let view = QcView {
            items: &s.items,
            thumbs: &thumbs,
            selected: s.selected,
            confirm: s.confirm.as_deref(),
            shell_chords,
            press: &s.press,
        };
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
    let mut run: Vec<QcAction> = Vec::new();
    let mut drag: Option<usize> = None;
    let mut menu: Option<(usize, (f32, f32))> = None;
    for ev in inputs {
        match ev {
            Input::Dismissed => {
                with_state(|s| {
                    s.down = None;
                    s.press.release_all();
                    if let Some(p) = s.pop.as_mut() {
                        p.set_frames(false);
                    }
                });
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
                    if let Some((i, (dx, dy))) = s.down {
                        if (x - dx).abs().max((y - dy).abs()) > DRAG_SLOP {
                            s.down = None;
                            s.press.release_all();
                            drag = Some(i);
                            return true;
                        }
                    }
                    let Some(p) = s.pop.as_mut() else { return false };
                    let before = p.hit_at_mouse().map(|(r, _)| r);
                    p.mouse = Some((x, y));
                    let after = p.hit_at_mouse().map(|(r, _)| r);
                    if before == after {
                        return false;
                    }
                    s.dirty = pad_union(before, after);
                    true
                })
                .unwrap_or(false);
            }
            Input::Leave => {
                redraw |= with_state(|s| s.pop.as_mut().is_some_and(|p| p.mouse.take().is_some())).unwrap_or(false);
            }
            Input::Down(x, y) => {
                with_state(|s| {
                    if let Some((_, a)) = s.pop.as_ref().and_then(|p| p.hit_at((x, y))) {
                        s.press.press(a.key());
                        if let QcAction::Copy(i) = a {
                            s.down = Some((i, (x, y)));
                        }
                    }
                });
                redraw = true;
            }
            Input::Up(x, y) => {
                let a = with_state(|s| {
                    s.press.release_all();
                    s.down = None;
                    s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)
                })
                .flatten();
                run.extend(a);
                redraw = true;
            }
            Input::RightUp(x, y) => {
                let hit = with_state(|s| s.pop.as_ref().and_then(|p| p.hit_at((x, y))).map(|(_, a)| a)).flatten();
                if let Some(QcAction::Copy(i)) = hit {
                    menu = Some((i, (x, y)));
                }
            }
            Input::Key(vk) => {
                const VK_RETURN: u16 = 0x0D;
                const VK_C: u16 = 0x43;
                let ctrl = pop::ctrl_down();
                let sel = with_state(|s| {
                    let n = s.items.len().min(MAX_TILES);
                    match vk {
                        VK_RETURN => s.selected.or((n > 0).then_some(0)).map(QcAction::Copy),
                        VK_C if ctrl => s.selected.or((n > 0).then_some(0)).map(QcAction::Copy),
                        _ => {
                            s.selected = move_sel(s.selected, n, vk);
                            None
                        }
                    }
                })
                .flatten();
                run.extend(sel);
                redraw = true;
            }
            Input::Wheel(_) | Input::Back => {}
        }
    }
    if let Some(i) = drag {
        start_drag(i);
        return;
    }
    if let Some((i, at)) = menu {
        open_menu(i, at);
    }
    for a in run {
        redraw |= activate(a);
    }
    if redraw && is_open() {
        render();
    }
}

fn pad_union(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    let pad = |r: Rect| Rect::new(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0);
    match (a.map(pad), b.map(pad)) {
        (Some(a), Some(b)) => {
            let (x, y) = (a.x.min(b.x), a.y.min(b.y));
            Some(Rect::new(x, y, a.right().max(b.right()) - x, a.bottom().max(b.bottom()) - y))
        }
        (a, b) => a.or(b),
    }
}

/// OLE file drag of tile `i` (modal); the popover stays put while it runs, then closes.
fn start_drag(i: usize) {
    let Some(item) = with_state(|s| s.items.get(i).cloned()).flatten() else { return };
    let thumbs = crate::app::shared().quick_thumbs.lock().clone();
    let thumb = thumb_of(&thumbs, &item).cloned();
    with_state(|s| s.pop.as_mut().map(|p| p.set_locked(true)));
    let drag_thumb = thumb.as_ref().map(|t| crate::ole_drag::DragThumb { width: t.thumb_width, height: t.thumb_height, bgra: &t.thumb_bgra });
    let _ = crate::ole_drag::drag_files_with(std::slice::from_ref(&item.path), drag_thumb);
    crate::app::shared().record_quick(QuickActionKind::Captures, 1.0);
    hide();
}

/// Right-click menu for tile `i` at card point `at`.
fn open_menu(i: usize, at: (f32, f32)) {
    let Some(owner) = pop::owner() else { return };
    let Ok(gfx) = aether_ui::overlay::thread_gfx() else { return };
    let tokens = pop::tokens();
    let entry = |id: u32, label: &str, icon: char, danger: bool| MenuEntry::Action {
        id: ActionId(id),
        label: label.into(),
        shortcut: None,
        icon: Some(icon),
        danger,
        disabled: false,
    };
    let items = vec![
        entry(MENU_OPEN, "Open", '\u{E8E5}', false),
        entry(MENU_REVEAL, "Reveal in folder", '\u{E838}', false),
        entry(MENU_SEARCH, "Search image", '\u{E721}', false),
        MenuEntry::Separator,
        entry(MENU_DELETE, "Delete…", '\u{E74D}', true),
    ];
    with_state(|s| {
        let Some(path) = s.items.get(i).map(|x| x.path.clone()) else { return };
        let Some(p) = s.pop.as_mut() else { return };
        let Some(pt) = p.to_screen(Rect::new(at.0, at.1, 0.0, 0.0)) else { return };
        let work = monitor_work((pt.left, pt.top));
        // Locked while the menu has the foreground; unlocked when it closes.
        p.set_locked(true);
        s.menu_path = Some(path);
        let m = s.menu.get_or_insert_with(ContextMenuHost::default);
        m.set_notify(owner, pop::MSG_QC_MENU);
        let state = MenuState::new(items, (pt.left as f32, pt.top as f32), work.0, work.1);
        if m.show(&gfx, &tokens, state).is_err() || !m.is_open() {
            p.set_locked(false);
        }
    });
}

fn monitor_work(pt: (i32, i32)) -> (Rect, u32) {
    let monitors = aether_ui::overlay::toast::enum_monitors();
    let mon = aether_ui::overlay::toast::monitor_index_at(&monitors, pt).and_then(|i| monitors.get(i));
    mon.map_or((Rect::new(0.0, 0.0, 1920.0, 1040.0), 96), |m| (m.rect(), m.dpi))
}

/// Context menu input.
pub fn pump_menu() {
    let Ok(gfx) = aether_ui::overlay::thread_gfx() else { return };
    let tokens = pop::tokens();
    let Some(outcome) = with_state(|s| s.menu.as_mut().and_then(|m| m.pump(&gfx, &tokens))).flatten() else { return };
    let path = with_state(|s| {
        if let Some(p) = s.pop.as_mut() {
            p.set_locked(false);
        }
        s.menu_path.take()
    })
    .flatten();
    let Some(path) = path else { return };
    match outcome {
        // v6.0-M2/M3: Aether Photos (images), Aether Video (recordings) and Aether Files with
        // `apps.files_internal`, else Windows' handlers.
        MenuOutcome::Activated(ActionId(MENU_OPEN)) => {
            hide();
            crate::app::open_media(std::path::Path::new(&path));
        }
        MenuOutcome::Activated(ActionId(MENU_REVEAL)) => {
            hide();
            crate::app::open_folder_or_files(std::path::Path::new(&path));
        }
        MenuOutcome::Activated(ActionId(MENU_SEARCH)) => {
            hide();
            crate::hub_window::shot(ShotOp::Search, path);
        }
        MenuOutcome::Activated(ActionId(MENU_DELETE)) => {
            with_state(|s| s.confirm = Some(path));
            render();
        }
        MenuOutcome::Activated(_) | MenuOutcome::Dismissed => {
            // Clicked elsewhere: the popover lost the foreground too.
            let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
            let ours = with_state(|s| s.pop.as_ref().and_then(Pop::hwnd)).flatten();
            if ours != Some(fg) {
                hide();
            }
        }
    }
}

/// Copies capture `i` to the clipboard (image + file), toasts and credits the quick action.
fn copy(i: usize) {
    let Some(item) = with_state(|s| s.items.get(i).cloned()).flatten() else { return };
    hide();
    let r = crate::ole_drag::copy_capture(std::path::Path::new(&item.path));
    match r {
        Ok(()) => {
            crate::app::set_bar_toast("Copied screenshot".into(), true);
            crate::app::shared().record_quick(QuickActionKind::Captures, 1.0);
        }
        Err(e) => crate::app::set_bar_toast(e, false),
    }
}

fn activate(a: QcAction) -> bool {
    match a {
        QcAction::Capture => {
            hide();
            crate::app::launch_lens("--lens");
            return false;
        }
        QcAction::Copy(i) => {
            copy(i);
            return false;
        }
        QcAction::AllCaptures => {
            hide();
            crate::hub_window::toggle(HubTab::Captures);
            return false;
        }
        QcAction::Delete(path) => {
            with_state(|s| {
                s.confirm = None;
                s.items.retain(|x| x.path != path);
                s.selected = None;
            });
            crate::hub_window::shot(ShotOp::Delete, path);
        }
        QcAction::CancelDelete => {
            with_state(|s| s.confirm = None);
        }
    }
    true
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

    fn texts(c: &Canvas<QcAction>) -> Vec<String> {
        c.cmds.iter().filter_map(|c| if let Cmd::Text { text, .. } = c { Some(text.to_string()) } else { None }).collect()
    }

    fn shot(i: u64) -> ScreenshotItem {
        ScreenshotItem {
            path: format!(r"C:\shots\s{i}.png"),
            name: format!("s{i}.png"),
            modified_epoch: 100 + i,
            size_bytes: 0,
            thumb_width: 0,
            thumb_height: 0,
            thumb_bgra: Vec::new().into(),
        }
    }

    fn decoded(s: &ScreenshotItem) -> ScreenshotItem {
        ScreenshotItem { thumb_width: 152, thumb_height: 86, thumb_bgra: vec![0u8; 152 * 86 * 4].into(), ..s.clone() }
    }

    fn view<'a>(items: &'a [ScreenshotItem], thumbs: &'a [ScreenshotItem], press: &'a PressFeedback<u64>) -> QcView<'a> {
        QcView { items, thumbs, selected: None, confirm: None, shell_chords: false, press }
    }

    #[test]
    fn empty_state_explains_capture_and_mentions_the_chord_only_when_on() {
        let press = PressFeedback::default();
        let (c, h) = build(&view(&[], &[], &press), &tokens(), None);
        let t = texts(&c);
        assert!(t.iter().any(|x| x == "No screenshots yet"), "{t:?}");
        assert!(t.iter().any(|x| x == "Choose Capture to grab a region"), "{t:?}");
        assert!(!t.iter().any(|x| x.contains("Win+Shift+S")));
        assert!(c.hits.iter().any(|(_, a)| *a == QcAction::Capture) && c.hits.iter().any(|(_, a)| *a == QcAction::AllCaptures));
        assert_clamped(&c.cmds);
        assert!(c.hits.iter().all(|(r, _)| r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
        let v = QcView { shell_chords: true, ..view(&[], &[], &press) };
        assert!(texts(&build(&v, &tokens(), None).0).iter().any(|x| x.contains("Win+Shift+S")));
    }

    #[test]
    fn six_newest_tiles_in_a_two_by_three_grid() {
        let press = PressFeedback::default();
        let items: Vec<_> = (0..6).map(shot).collect();
        let thumbs = vec![decoded(&items[0]), decoded(&items[3])];
        let (c, h) = build(&view(&items, &thumbs, &press), &tokens(), None);
        let tiles: Vec<_> = c.hits.iter().filter(|(_, a)| matches!(a, QcAction::Copy(_))).map(|(r, _)| *r).collect();
        assert_eq!(tiles.len(), MAX_TILES);
        for r in &tiles {
            assert_eq!((r.w, r.h), (THUMB_W, THUMB_H));
        }
        assert_eq!(tiles[1].y, tiles[0].y, "two columns");
        assert!(tiles[2].y > tiles[0].y && tiles[4].y > tiles[2].y, "three rows");
        let bitmaps = c.cmds.iter().filter(|k| matches!(k, Cmd::BitmapRounded { radius, .. } if *radius == 8.0)).count();
        assert_eq!(bitmaps, 2, "decoded thumbs are r8 bitmaps");
        let placeholders = c
            .cmds
            .iter()
            .filter(|k| matches!(k, Cmd::FillRect { rect, color, .. } if rect.w == THUMB_W && *color == c.pal.pill_bg))
            .count();
        assert_eq!(placeholders, 4, "pill_bg placeholders while loading");
        assert_clamped(&c.cmds);
        assert!(c.hits.iter().all(|(r, _)| r.x >= 0.0 && r.right() <= WIDTH + 0.01 && r.bottom() <= h + 0.01));
        assert!(!texts(&c).iter().any(|x| x.contains("screenclip")));
    }

    #[test]
    fn click_copies_and_keys_move_selection() {
        let press = PressFeedback::default();
        let items: Vec<_> = (0..5).map(shot).collect();
        let (c, _) = build(&view(&items, &[], &press), &tokens(), None);
        let r = c.hits.iter().find(|(_, a)| *a == QcAction::Copy(3)).unwrap().0;
        let at = |p: (f32, f32)| c.hits.iter().rev().find(|(r, _)| r.contains(p)).map(|(_, a)| a.clone());
        assert_eq!(at((r.x + 10.0, r.y + 10.0)), Some(QcAction::Copy(3)), "click = copy");
        assert_eq!(move_sel(None, 5, 0x27), Some(0));
        assert_eq!(move_sel(Some(0), 5, 0x27), Some(1));
        assert_eq!(move_sel(Some(1), 5, 0x28), Some(3));
        assert_eq!(move_sel(Some(3), 5, 0x28), Some(3), "no tile 5");
        assert_eq!(move_sel(Some(2), 5, 0x26), Some(0));
        assert_eq!(move_sel(Some(0), 0, 0x27), None);
        let v = QcView { confirm: Some(&items[1].path), ..view(&items, &[], &press) };
        let (c, _) = build(&v, &tokens(), None);
        assert!(c.hits.iter().any(|(_, a)| *a == QcAction::Delete(items[1].path.clone())), "delete asks first");
        assert!(texts(&c).iter().any(|x| x == "Delete s1.png?"));
    }

    #[test]
    fn press_scales_thumbs_only_and_settles_to_zero_hz() {
        let mut press = PressFeedback::default();
        press.press(QcAction::Copy(0).key());
        settle(|dt| press.step(dt) && press.scale(QcAction::Copy(0).key()) > 0.961);
        let items: Vec<_> = (0..2).map(shot).collect();
        let (c, h) = build(&view(&items, &[], &press), &tokens(), None);
        let mut depth = 0;
        let mut scaled = false;
        for k in &c.cmds {
            match k {
                Cmd::PushTransform { .. } => {
                    depth += 1;
                    scaled = true;
                }
                Cmd::PopTransform => depth -= 1,
                Cmd::Text { .. } => assert_eq!(depth, 0, "text never scales"),
                _ => {}
            }
        }
        assert!(scaled);
        press.release_all();
        settle(|dt| press.step(dt));
        let t = std::sync::Arc::new(tokens());
        let mut p: Pop<QcAction> = Pop::new(pop::MSG_QC);
        p.show(aether_ui::Anchor::Point(300, 300));
        p.present(&t, c, (WIDTH, h));
        p.set_frames(true);
        p.set_frames(press.is_moving());
        assert!(!p.frames_on());
        p.hide();
        drop(p);
        assert_zero_subscribers();
    }
}
