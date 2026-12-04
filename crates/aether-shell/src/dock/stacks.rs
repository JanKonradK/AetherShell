//! Stack popovers (Downloads / Screenshots, 3×3 grid) and the window picker of a multi-window app
//! (title + icon rows). One no-activate layered window with a baked 9-slice shadow; the hover
//! highlight glides on Dock frames. It closes on a foreground change, a Dock hide or a second
//! click on its tile (B8: no outside-click polling).

use aether_types::{DesignTokens, DockPosition, HubTab, ScreenshotItem};
use aether_ui::motion::SelectionPill;
use aether_ui::present::{Frame, LayeredSurface};
use aether_ui::scene::{Align, BitmapData, Canvas, FontRole, Rect};
use aether_ui::shadow::{BakedShadow, BAKED_MARGIN_DIP};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::OnceLock;

use super::icons as dock_icons;
use super::menu;
use super::state::{StackKind, TileKey};
use super::window::{self, with_dock};
use crate::app;
use crate::ole_drag;

// Popover geometry (DIP).
pub const POP_COLS: usize = 3;
pub const POP_MAX: usize = 9;
pub const POP_CELL: (f32, f32) = (120.0, 68.0);
pub const POP_CELL_R: f32 = 8.0;
pub const POP_GAP: f32 = 8.0;
pub const POP_PAD: f32 = 12.0;
pub const POP_HEAD: f32 = 24.0;
pub const POP_FOOT: f32 = 32.0;
pub const POP_BTN_W: f32 = 112.0;
/// Window picker rows.
pub const ROW_H: f32 = 44.0;
pub const ROW_W: f32 = 320.0;
pub const ROW_MAX: usize = 8;
/// Distance between the Dock body and its popover.
pub const POP_OFFSET: f32 = 8.0;
const WM_MOUSELEAVE_EVT: u32 = 0x02A3;

static POP_HWND: AtomicIsize = AtomicIsize::new(0);

/// What the popover shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopKind {
    Stack(StackKind),
    /// Window picker of the app tile `TileKey`.
    Windows(TileKey),
}

/// What a press on the popover hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopHit {
    Item(usize),
    Folder,
    Hub,
}

/// One popover cell or row.
#[derive(Clone)]
pub struct PopItem {
    pub path: String,
    pub hwnd: isize,
    pub name: String,
    pub thumb: Option<BitmapData>,
}

/// Popover geometry: card-local DIPs plus the screen placement of the card.
#[derive(Debug, Clone, PartialEq)]
pub struct PopoverLayout {
    pub dip_w: f32,
    pub dip_h: f32,
    /// Card origin / size (physical px).
    pub origin: (i32, i32),
    pub phys: (i32, i32),
    pub title: Rect,
    pub cells: Vec<Rect>,
    pub empty: Option<Rect>,
    pub folder: Option<Rect>,
    pub hub: Option<Rect>,
}

/// The open popover; its window is created once and hidden when closed.
#[derive(Default)]
pub struct Popover {
    pub open: Option<PopKind>,
    layered: LayeredSurface,
    shadow: Option<BakedShadow>,
    pub items: Vec<PopItem>,
    title: String,
    folder: Option<String>,
    layout: Option<PopoverLayout>,
    hits: Vec<(Rect, PopHit)>,
    hover: Option<PopHit>,
    mouse: Option<(f32, f32)>,
    tracking: bool,
    press: Option<(PopHit, POINT)>,
    pub glide: SelectionPill,
    /// App icon shown on window-picker rows.
    icon: Option<aether_ui::icons::CachedIcon>,
}

/// Places a card of `(dip_w, dip_h)` next to the Dock body (`dock`, physical) on the inner side,
/// centred on `anchor` (physical) and kept inside `work`.
fn place_card(dip_w: f32, dip_h: f32, dock: RECT, anchor: RECT, work: RECT, dpi: u32, pos: DockPosition) -> ((i32, i32), (i32, i32)) {
    let scale = dpi.max(96) as f32 / 96.0;
    let (pw, ph) = ((dip_w * scale).round() as i32, (dip_h * scale).round() as i32);
    let gap = (POP_OFFSET * scale).round() as i32;
    let (cx, cy) = ((anchor.left + anchor.right) / 2, (anchor.top + anchor.bottom) / 2);
    let (x, y) = match pos {
        DockPosition::Bottom => (cx - pw / 2, dock.top - gap - ph),
        DockPosition::Left => (dock.right + gap, cy - ph / 2),
        DockPosition::Right => (dock.left - gap - pw, cy - ph / 2),
    };
    let x = x.clamp(work.left, (work.right - pw).max(work.left));
    let y = y.clamp(work.top, (work.bottom - ph).max(work.top));
    ((x, y), (pw, ph))
}

/// Stack popover: a title, up to 3×3 cells (or an empty state) and a footer.
pub fn popover_layout(n: usize, dock: RECT, anchor: RECT, work: RECT, dpi: u32, pos: DockPosition, folder: bool) -> PopoverLayout {
    let shown = n.min(POP_MAX);
    let rows = shown.div_ceil(POP_COLS).max(1);
    let dip_w = 2.0 * POP_PAD + POP_COLS as f32 * POP_CELL.0 + (POP_COLS - 1) as f32 * POP_GAP;
    let title = Rect::new(POP_PAD, POP_PAD, dip_w - 2.0 * POP_PAD, POP_HEAD);
    let top = title.bottom() + 8.0;
    let cells = (0..shown)
        .map(|i| {
            let (row, col) = (i / POP_COLS, i % POP_COLS);
            Rect::new(POP_PAD + col as f32 * (POP_CELL.0 + POP_GAP), top + row as f32 * (POP_CELL.1 + POP_GAP), POP_CELL.0, POP_CELL.1)
        })
        .collect();
    let body_h = rows as f32 * POP_CELL.1 + (rows - 1) as f32 * POP_GAP;
    let empty = (shown == 0).then(|| Rect::new(POP_PAD, top, dip_w - 2.0 * POP_PAD, body_h));
    let foot_y = top + body_h + 8.0;
    let dip_h = foot_y + POP_FOOT + POP_PAD;
    let (origin, phys) = place_card(dip_w, dip_h, dock, anchor, work, dpi, pos);
    PopoverLayout {
        dip_w,
        dip_h,
        origin,
        phys,
        title,
        cells,
        empty,
        folder: folder.then(|| Rect::new(POP_PAD, foot_y, POP_BTN_W, POP_FOOT)),
        hub: Some(Rect::new(dip_w - POP_PAD - POP_BTN_W, foot_y, POP_BTN_W, POP_FOOT)),
    }
}

/// Window picker: a title and one 44 DIP row per window.
pub fn picker_layout(n: usize, dock: RECT, anchor: RECT, work: RECT, dpi: u32, pos: DockPosition) -> PopoverLayout {
    let shown = n.min(ROW_MAX);
    let title = Rect::new(POP_PAD, POP_PAD, ROW_W - 2.0 * POP_PAD, POP_HEAD);
    let top = title.bottom() + 4.0;
    let cells = (0..shown).map(|i| Rect::new(4.0, top + i as f32 * ROW_H, ROW_W - 8.0, ROW_H)).collect();
    let dip_h = top + shown as f32 * ROW_H + 4.0;
    let (origin, phys) = place_card(ROW_W, dip_h, dock, anchor, work, dpi, pos);
    PopoverLayout { dip_w: ROW_W, dip_h, origin, phys, title, cells, empty: None, folder: None, hub: None }
}

pub fn popover_open() -> bool {
    with_dock(|s| s.pop.open.is_some()).unwrap_or(false)
}

pub fn open_kind() -> Option<PopKind> {
    with_dock(|s| s.pop.open).flatten()
}

pub fn pop_hwnd() -> HWND {
    HWND(POP_HWND.load(Ordering::Acquire) as *mut _)
}

fn ensure_pop_hwnd() -> HWND {
    let raw = POP_HWND.load(Ordering::Acquire);
    if raw != 0 {
        return HWND(raw as *mut _);
    }
    // SAFETY: registers and creates the no-activate layered popover once on the UI thread.
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else { return HWND::default() };
        let class = w!("AetherShellDockStack");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(pop_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            class,
            w!("AetherShell Dock popover"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            return HWND::default();
        };
        crate::d2d::apply_dwm_style(hwnd, false);
        POP_HWND.store(hwnd.0 as isize, Ordering::Release);
        hwnd
    }
}

/// Stable bitmap key for a capture thumbnail (distinct from icon ids).
pub fn thumb_key(path: &str, mtime: u64) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in path.bytes().chain(mtime.to_le_bytes()) {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h | (1 << 63)
}

/// Screenshots newest first (`shared.shots`).
fn shots_newest() -> Vec<ScreenshotItem> {
    let mut v: Vec<ScreenshotItem> = app::shared().shots.lock().as_ref().clone();
    v.sort_by(|a, b| b.modified_epoch.cmp(&a.modified_epoch));
    v
}

/// Whether the Screenshots folder holds any capture (B7: the stack hides while empty).
pub fn screenshots_nonempty() -> bool {
    !app::shared().shots.lock().is_empty()
}

/// Allocation-free fingerprint of everything the stack tiles draw from: the newest screenshot,
/// the newest downloads and the newest reported capture.
pub fn art_fingerprint(reported_shot: Option<&String>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some(newest) = app::shared().shots.lock().iter().max_by_key(|i| i.modified_epoch) {
        (newest.modified_epoch, newest.path.as_str()).hash(&mut h);
    }
    for e in app::shared().files.lock().recent_downloads.iter().filter(|e| !e.is_dir).take(3) {
        e.path.hash(&mut h);
    }
    reported_shot.hash(&mut h);
    h.finish()
}

/// Newest (up to `n`) downloaded files, newest first.
pub fn newest_downloads(n: usize) -> Vec<String> {
    app::shared().files.lock().recent_downloads.iter().filter(|e| !e.is_dir).take(n).map(|e| e.path.clone()).collect()
}

fn stack_items(kind: StackKind) -> Vec<PopItem> {
    match kind {
        StackKind::Screenshots => shots_newest()
            .into_iter()
            .take(POP_MAX)
            .map(|i| PopItem {
                thumb: (i.thumb_width > 0 && i.thumb_height > 0).then(|| BitmapData {
                    key: thumb_key(&i.path, i.modified_epoch),
                    width: i.thumb_width,
                    height: i.thumb_height,
                    bgra: i.thumb_bgra.clone(),
                }),
                path: i.path,
                hwnd: 0,
                name: i.name,
            })
            .collect(),
        StackKind::Downloads => app::shared()
            .files
            .lock()
            .recent_downloads
            .iter()
            .filter(|e| !e.is_dir)
            .take(POP_MAX)
            .map(|e| PopItem { path: e.path.clone(), hwnd: 0, name: e.name.clone(), thumb: None })
            .collect(),
    }
}

/// Newest capture of a stack: the watcher's last report, else the newest scanned file.
pub fn latest_path(reported: Option<&String>, kind: StackKind) -> Option<String> {
    reported.cloned().or_else(|| match kind {
        StackKind::Screenshots => shots_newest().into_iter().next().map(|i| i.path),
        StackKind::Downloads => newest_downloads(1).into_iter().next(),
    })
}

fn known_downloads() -> Option<String> {
    static DIR: OnceLock<Option<String>> = OnceLock::new();
    DIR.get_or_init(|| {
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
        // SAFETY: the returned PWSTR is CoTaskMemAlloc'd and freed right after copying it.
        unsafe {
            let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s.filter(|s| !s.is_empty())
        }
    })
    .clone()
}

pub fn stack_folder(kind: StackKind, cfg: &aether_types::Config) -> Option<String> {
    let set = |d: Option<&str>| d.map(str::trim).filter(|d| !d.is_empty()).map(String::from);
    match kind {
        StackKind::Screenshots => set(Some(cfg.screenshots_dir.as_str()))
            .or_else(|| aether_system::resolve_screenshots_dir().map(|p| p.to_string_lossy().into_owned())),
        StackKind::Downloads => set(cfg.media.downloads_dir.as_deref()).or_else(known_downloads),
    }
}

pub fn copy_path(kind: StackKind, path: String) {
    let shared = app::shared();
    match kind {
        StackKind::Screenshots => shared.run(move || aether_system::copy_image_to_clipboard(&path).map(|_| "Image copied".into())),
        StackKind::Downloads => shared.run(move || ole_drag::copy_files_to_clipboard(None, &[path]).map(|_| "File copied".into())),
    }
}

fn short_name(name: &str, max: usize) -> String {
    if name.chars().count() <= max {
        return name.to_string();
    }
    let mut s: String = name.chars().take(max.saturating_sub(1)).collect();
    s.push('\u{2026}');
    s
}

/// A click on a stack tile opens its popover, or closes it when it is already open.
pub fn toggle(kind: PopKind) {
    let open = open_kind();
    close(true);
    if open != Some(kind) {
        open_popover(kind);
    }
}

fn open_popover(kind: PopKind) {
    let cfg = app::config();
    let (items, title, folder, icon_ident) = match kind {
        PopKind::Stack(k) => (stack_items(k), k.label().to_string(), stack_folder(k, &cfg), None),
        PopKind::Windows(key) => {
            let Some(g) = with_dock(|s| s.group(key).cloned()).flatten() else { return };
            let rows = g
                .windows
                .iter()
                .take(ROW_MAX)
                .map(|w| PopItem { path: String::new(), hwnd: w.hwnd, name: w.title.trim().to_string(), thumb: None })
                .collect();
            (rows, g.display_name.clone(), None, Some(g.identity()))
        }
    };
    let hwnd = ensure_pop_hwnd();
    if hwnd.is_invalid() {
        return;
    }
    let animate = window::animate();
    let ok = with_dock(|s| {
        let g = s.geom.as_ref()?;
        let tile = match kind {
            PopKind::Stack(k) => TileKey::Stack(k),
            PopKind::Windows(k) => k,
        };
        let (_, m) = g.tile(tile)?;
        let anchor = g.to_screen(s.origin, g.icon_rect(m, 0.0));
        let dock_rc = g.to_screen(s.origin, g.body);
        let work = s.monitor.work;
        let layout = match kind {
            PopKind::Stack(_) => popover_layout(items.len(), dock_rc, anchor, work, s.monitor.dpi, g.pos, folder.is_some()),
            PopKind::Windows(_) => picker_layout(items.len(), dock_rc, anchor, work, s.monitor.dpi, g.pos),
        };
        if let PopKind::Stack(k) = kind {
            s.stacks[k.index()].unseen = 0;
        }
        let px = (24.0 * s.monitor.scale()).round() as u32;
        let icon = icon_ident.and_then(|id| match s.icons.slot(&id, aether_ui::icons::px_bucket(px)).cloned() {
            Some(aether_ui::icons::Slot::Ready(i)) => Some(i),
            _ => match s.icons.slot(&id, aether_ui::icons::px_bucket((s.geom.as_ref()?.icon * s.monitor.scale()).round() as u32)).cloned() {
                Some(aether_ui::icons::Slot::Ready(i)) => Some(i),
                _ => None,
            },
        });
        let p = &mut s.pop;
        p.open = Some(kind);
        p.items = items;
        p.title = title;
        p.folder = folder;
        p.layout = Some(layout);
        p.hits.clear();
        p.hover = None;
        p.mouse = None;
        p.tracking = false;
        p.press = None;
        p.glide = SelectionPill::default();
        p.glide.set_animate(animate);
        p.icon = icon;
        Some(())
    })
    .flatten();
    if ok.is_none() {
        return;
    }
    window::hold(true);
    paint();
    // SAFETY: own no-activate popover window.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    window::repaint();
}

/// Hides the popover; `release` drops the Dock's hold (skipped while the Dock hides).
pub fn close(release: bool) {
    let was_open = with_dock(|s| {
        let open = s.pop.open.take().is_some();
        if open {
            s.pop.layered.reset();
            s.pop.items.clear();
            s.pop.hits.clear();
            s.pop.hover = None;
            s.pop.press = None;
            s.pop.icon = None;
        }
        open
    })
    .unwrap_or(false);
    if !was_open {
        return;
    }
    let hwnd = pop_hwnd();
    if !hwnd.is_invalid() {
        // SAFETY: own popover window.
        unsafe {
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    if release {
        window::hold(false);
    }
}

fn highlight(layout: Option<&PopoverLayout>, hover: Option<PopHit>) -> Option<Rect> {
    match hover? {
        PopHit::Item(i) => layout?.cells.get(i).map(|r| r.inset(-4.0, -4.0)),
        PopHit::Folder | PopHit::Hub => None,
    }
}

/// Steps the hover glide; `true` while it moves.
pub fn step(dt: f32) -> bool {
    with_dock(|s| s.pop.open.is_some() && s.pop.glide.step(dt)).unwrap_or(false)
}

pub fn paint() {
    let hwnd = pop_hwnd();
    if hwnd.is_invalid() {
        return;
    }
    let cfg = app::config();
    let tokens = DesignTokens::from_config(&cfg);
    app::with_app(|a| {
        with_dock(|s| {
            let (Some(kind), Some(l)) = (s.pop.open, s.pop.layout.clone()) else { return };
            let dpi = s.monitor.dpi;
            let scale = s.monitor.scale();
            let m = BAKED_MARGIN_DIP;
            let card = Rect::new(m, m, l.dip_w, l.dip_h);
            let mouse = s.pop.mouse.map(|(x, y)| (x + m, y + m));
            let mut c: Canvas<PopHit> = Canvas::new(tokens.clone(), mouse);
            let pal = c.pal;
            let r_surf = 12.0f32.min(0.4 * card.w.min(card.h));
            let radius_px = (r_surf * scale).round() as i32;
            let strength = tokens.shadow_strength;
            let stale = s.pop.shadow.as_ref().is_none_or(|b| b.margin_px() != aether_ui::shadow::baked_margin_px(dpi));
            if stale {
                s.pop.shadow = Some(BakedShadow::new(radius_px, dpi, strength));
            }
            if let Some(b) = &s.pop.shadow {
                for cmd in b.cmds(card) {
                    c.push(cmd);
                }
            }
            c.fill(card, r_surf, tokens.surface_hi);
            c.stroke(card, r_surf, pal.border, 1.0);
            let at = |r: Rect| Rect::new(r.x + m, r.y + m, r.w, r.h);
            c.text(at(l.title), s.pop.title.as_str(), FontRole::BodyBold, pal.text, Align::Left);
            if let Some(g) = s.pop.glide.rect() {
                c.fill(at(g), POP_CELL_R + 4.0, pal.pill_hover);
            }
            let icon_px = aether_ui::icons::px_bucket((32.0 * scale).round() as u32);
            let items = s.pop.items.clone();
            for (i, cell) in l.cells.iter().enumerate() {
                let Some(item) = items.get(i) else { continue };
                let cell_c = at(*cell);
                match kind {
                    PopKind::Windows(_) => {
                        let ic = Rect::new(cell_c.x + 8.0, cell_c.y + (ROW_H - 24.0) * 0.5, 24.0, 24.0);
                        if let Some(icon) = s.pop.icon.clone() {
                            c.bitmap(ic, icon.id, icon.width, icon.height, icon.bgra);
                        }
                        let tr = Rect::new(ic.right() + 12.0, cell_c.y, cell_c.right() - ic.right() - 20.0, ROW_H);
                        let name = if item.name.is_empty() { "Untitled window".to_string() } else { short_name(&item.name, 40) };
                        c.text(tr, name, FontRole::Body, pal.text, Align::Left);
                    }
                    PopKind::Stack(_) => match item.thumb.clone() {
                        Some(b) => c.bitmap_rounded(cell_c, POP_CELL_R, b),
                        None => {
                            c.fill(cell_c, POP_CELL_R, pal.pill_bg);
                            let ic = Rect::new(cell_c.x + (cell_c.w - 32.0) * 0.5, cell_c.y + 8.0, 32.0, 32.0);
                            let ident = format!("file:{}", item.path.to_ascii_lowercase());
                            let path = item.path.clone();
                            match window::cached_icon(&mut s.icons, &ident, icon_px, || dock_icons::file_icon_job(path)) {
                                Some(icon) => c.bitmap(ic, icon.id, icon.width, icon.height, icon.bgra),
                                None => c.text(ic, "\u{E8A5}", FontRole::Icon, pal.muted, Align::Center),
                            }
                            let label = Rect::new(cell_c.x + 6.0, cell_c.y + 44.0, cell_c.w - 12.0, 20.0);
                            c.text(label, short_name(&item.name, 18), FontRole::Small, pal.text, Align::Center);
                        }
                    },
                }
                c.hit(cell_c, PopHit::Item(i));
            }
            if let (Some(e), PopKind::Stack(k)) = (l.empty, kind) {
                let e = at(e);
                c.text(Rect::new(e.x, e.y + 8.0, e.w, 28.0), k.glyph(), FontRole::Icon, pal.muted, Align::Center);
                c.text(Rect::new(e.x, e.y + 40.0, e.w, 20.0), k.empty_text(), FontRole::Small, pal.muted, Align::Center);
            }
            let button = |c: &mut Canvas<PopHit>, r: Rect, label: &str, hit: PopHit, ink: u32| {
                let r = at(r);
                if c.hovered(&r) {
                    c.fill(r, 8.0, pal.pill_hover);
                }
                c.text(r, label, FontRole::Body, ink, Align::Center);
                c.hit(r, hit);
            };
            if let Some(f) = l.folder {
                button(&mut c, f, "Open folder", PopHit::Folder, pal.text);
            }
            if let Some(h) = l.hub {
                button(&mut c, h, "Open in Hub", PopHit::Hub, pal.accent);
            }
            let mp = (m * scale).round() as i32;
            let (pw, ph) = (l.phys.0 + 2 * mp, l.phys.1 + 2 * mp);
            let frame = Frame { pos: Some((l.origin.0 - mp, l.origin.1 - mp)), ..Frame::new(pw, ph, dpi, &tokens, &c.cmds) };
            let _ = s.pop.layered.present(a.gfx.ui(), hwnd, &frame);
            // Hits are card-local.
            s.pop.hits = c.hits.into_iter().map(|(r, h)| (Rect::new(r.x - m, r.y - m, r.w, r.h), h)).collect();
        });
    });
}

fn hit_at(lp: LPARAM) -> Option<PopHit> {
    with_dock(|s| {
        let (x, y) = app::mouse_dip(lp, s.monitor.scale());
        let m = BAKED_MARGIN_DIP;
        aether_ui::scene::hit_test(&s.pop.hits, (x - m, y - m))
    })
    .flatten()
}

fn mouse_move(hwnd: HWND, lp: LPARAM) {
    let mut cur = POINT::default();
    // SAFETY: stateless metric / cursor queries.
    let drag_px = unsafe {
        let _ = GetCursorPos(&mut cur);
        GetSystemMetrics(SM_CXDRAG).max(4)
    };
    let res = with_dock(|s| {
        let (x, y) = app::mouse_dip(lp, s.monitor.scale());
        let m = BAKED_MARGIN_DIP;
        let pt = (x - m, y - m);
        s.pop.mouse = Some(pt);
        let first = !s.pop.tracking;
        s.pop.tracking = true;
        if let (Some((PopHit::Item(i), p0)), Some(PopKind::Stack(_))) = (s.pop.press, s.pop.open) {
            if (cur.x - p0.x).abs() > drag_px || (cur.y - p0.y).abs() > drag_px {
                s.pop.press = None;
                return (first, false, s.pop.items.get(i).cloned());
            }
        }
        let next = aether_ui::scene::hit_test(&s.pop.hits, pt);
        let changed = s.pop.hover != next;
        if changed {
            s.pop.hover = next;
            match highlight(s.pop.layout.as_ref(), next) {
                Some(r) => s.pop.glide.to(r),
                None => s.pop.glide.clear(),
            }
        }
        (first, changed, None)
    });
    let Some((first, changed, drag)) = res else { return };
    if first {
        let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
        // SAFETY: struct sized correctly; own window.
        unsafe {
            let _ = TrackMouseEvent(&mut t);
        }
    }
    if let Some(item) = drag {
        return drag_out(hwnd, item);
    }
    if changed {
        window::request_frames();
        paint();
    }
}

/// Native OLE drag of one stack item (copy/link, never move).
fn drag_out(hwnd: HWND, item: PopItem) {
    // SAFETY: own popover window.
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
    let fitted = item.thumb.as_ref().and_then(|b| ole_drag::fit_thumb(b.width, b.height, &b.bgra[..], 96));
    let thumb = fitted.as_ref().map(|(w, h, px)| ole_drag::DragThumb { width: *w, height: *h, bgra: px });
    if ole_drag::drag_files_with(&[item.path], thumb) == ole_drag::DragResult::Dropped {
        close(true);
    }
}

fn activate(hit: PopHit) {
    let (kind, item, folder) = with_dock(|s| {
        let item = match hit {
            PopHit::Item(i) => s.pop.items.get(i).cloned(),
            _ => None,
        };
        (s.pop.open, item, s.pop.folder.clone())
    })
    .unwrap_or((None, None, None));
    close(true);
    match (hit, kind) {
        (PopHit::Item(_), Some(PopKind::Windows(_))) => {
            if let Some(i) = item {
                window::activate_window(i.hwnd);
            }
        }
        (PopHit::Item(_), _) => {
            if let Some(p) = item.map(|i| i.path) {
                window::open_item(p);
            }
        }
        (PopHit::Folder, _) => {
            if let Some(d) = folder {
                crate::app::open_folder_or_files(std::path::Path::new(&d));
            }
        }
        (PopHit::Hub, _) => crate::hub_window::show(HubTab::Captures),
    }
}

unsafe extern "system" fn pop_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            mouse_move(hwnd, lp);
            LRESULT(0)
        }
        WM_MOUSELEAVE_EVT => {
            with_dock(|s| {
                s.pop.tracking = false;
                s.pop.mouse = None;
                s.pop.hover = None;
                s.pop.glide.clear();
            });
            paint();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let hit = hit_at(lp);
            let mut pt = POINT::default();
            // SAFETY: local out-pointer; own window.
            unsafe {
                let _ = GetCursorPos(&mut pt);
                if hit.is_some() {
                    SetCapture(hwnd);
                }
            }
            with_dock(|s| s.pop.press = hit.map(|h| (h, pt)));
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let hit = hit_at(lp);
            let pressed = with_dock(|s| s.pop.press.take()).flatten();
            // SAFETY: own window.
            unsafe {
                if GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
            }
            if let Some((h, _)) = pressed.filter(|(h, _)| Some(*h) == hit) {
                activate(h);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            if let Some(PopHit::Item(i)) = hit_at(lp) {
                let item = with_dock(|s| s.pop.open.zip(s.pop.items.get(i).cloned())).flatten();
                match item {
                    Some((PopKind::Stack(kind), it)) => {
                        let fm = app::folder_opener_name(&app::config());
                        window::open_menu(menu::stack_item_menu(kind, &it.path, &fm));
                    }
                    Some((PopKind::Windows(_), it)) => window::activate_window(it.hwnd),
                    None => {}
                }
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            with_dock(|s| s.pop.press = None);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stack_popover_is_a_3x3_grid_beside_the_dock() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let dock = RECT { left: 600, top: 960, right: 1320, bottom: 1030 };
        let anchor = RECT { left: 1100, top: 967, right: 1144, bottom: 1011 };
        let l = popover_layout(14, dock, anchor, work, 96, DockPosition::Bottom, true);
        assert_eq!(l.cells.len(), 9);
        for (i, a) in l.cells.iter().enumerate() {
            assert!(POP_CELL_R <= 0.4 * a.w.min(a.h));
            assert!(a.bottom() < l.hub.unwrap().y);
            for b in &l.cells[i + 1..] {
                assert!(a.intersect(b).filter(|o| o.w > 0.01 && o.h > 0.01).is_none());
            }
        }
        assert!(l.origin.1 + l.phys.1 <= dock.top - POP_OFFSET as i32, "above the Dock");
        assert_eq!(l.origin.0 + l.phys.0 / 2, (anchor.left + anchor.right) / 2, "centred on the tile");
        let none = popover_layout(0, dock, anchor, work, 96, DockPosition::Bottom, false);
        assert!(none.cells.is_empty() && none.empty.is_some() && none.folder.is_none());
        // Side Docks open towards the screen centre.
        let left = RECT { left: 8, top: 300, right: 76, bottom: 800 };
        let tile = RECT { left: 20, top: 700, right: 68, bottom: 748 };
        let s = popover_layout(5, left, tile, work, 144, DockPosition::Left, true);
        assert!(s.origin.0 >= left.right && s.origin.1 + s.phys.1 <= work.bottom);
        assert_eq!(s.phys.0, (s.dip_w * 1.5).round() as i32);
        let right = RECT { left: 1844, top: 300, right: 1912, bottom: 800 };
        let r = popover_layout(5, right, tile, work, 96, DockPosition::Right, true);
        assert!(r.origin.0 + r.phys.0 <= right.left);
    }

    #[test]
    fn window_picker_rows() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let dock = RECT { left: 8, top: 300, right: 76, bottom: 800 };
        let tile = RECT { left: 20, top: 400, right: 68, bottom: 448 };
        let l = picker_layout(3, dock, tile, work, 96, DockPosition::Left);
        assert_eq!(l.cells.len(), 3);
        assert!(l.cells.iter().all(|c| c.h == ROW_H));
        assert!(l.origin.0 >= dock.right && l.folder.is_none() && l.hub.is_none());
        assert_eq!(picker_layout(20, dock, tile, work, 96, DockPosition::Left).cells.len(), ROW_MAX);
        assert_ne!(thumb_key("a", 1), thumb_key("a", 2));
        assert_eq!(short_name("abcdef", 4), "abc\u{2026}");
    }
}
