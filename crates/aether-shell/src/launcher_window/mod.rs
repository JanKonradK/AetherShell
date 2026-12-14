//! One fixed 720×560 launcher surface with two modes ([`LauncherMode`]):
//!
//! - **Apps** (App Menu): search bar, `Pinned` · `All apps` segments ([`apps`], [`all_apps`]).
//! - **Spotlight**: search bar over the Start Deck ([`start_deck`]).
//!   An optional widget row ([`widgets`]) sits above the deck while the raw query is empty.
//! - Typing anything in either mode shows ranked results grouped under sentence-case headers
//!   ([`spotlight`]), an optional Answer Card and a detail pane for controls and text.
//! - Footer ([`footer`]): avatar + name, `Windows ▾`, `Aether ⚙`, `Power ⏻`.
//! - Same mode again hides; the other mode switches in place with a [`FadeThrough`].
//! - Motion runs on the shared frame pacer (`WM_AETHER_FRAME`), never `SetTimer`: window reveal
//!   ([`SurfaceReveal`], position + alpha through `LayeredSurface::transform`), a content-space
//!   [`SelectionPill`] and pixel [`SmoothScroll`]. No root scale.
//! - Right-click / `Ctrl+K` / `Shift+F10` / `Menu`: one ULW [`ContextMenuHost`].
//! - Hides on blur through [`AutoHide`] unless locked; press-and-drag on empty space moves it and
//!   the spot is remembered in `state.toml` ("Reset position" forgets it).

mod all_apps;
mod apps;
mod footer;
mod spotlight;
mod widgets;

use std::cell::Cell;
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use aether_launcher::commands::QUERY_PREFIX;
use aether_launcher::extras::format_quicklink;
use aether_launcher::{actions_for, parse_mode, translate, AppsCatalog, CatalogApp, QueryMode};
use aether_types::{
    ActionId, AnswerKind, Config, DesignTokens, DockPosition, HubTab, LauncherAction, LauncherAnswer,
    LauncherCategory, LauncherItem, LauncherMode, LauncherWidgetItem, PowerAction, SurfaceStyle, ThemePalette,
};
use aether_ui::icons::{CachedIcon, IconSource, IconStore};
#[cfg(test)]
use aether_ui::motion::{AuraBloom, AuraFrame};
use aether_ui::motion::{FadeThrough, FlingTracker, SelectionPill, SmoothScroll, SurfaceReveal};
use aether_ui::overlay::menu::{ContextMenuHost, MenuEntry, MenuOutcome, MenuState};
use aether_ui::pacer::{self, FrameToken, RateCap, WM_AETHER_FRAME};
use aether_ui::present::{LayeredSurface, Presented, RectPx};
use aether_ui::scene::{BitmapData, Cmd as UiCmd, Rect as UiRect};
use aether_ui::shadow::{baked_margin_px, BakedShadow};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetKeyState, ReleaseCapture, SendInput, SetCapture, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_1, VK_2, VK_5, VK_A, VK_APPS, VK_BACK, VK_C,
    VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F10, VK_HOME, VK_K, VK_L, VK_LEFT, VK_MENU, VK_NEXT,
    VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP, VK_V, VK_X, VK_Y, VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetCursorPos, GetForegroundWindow, GetWindowLongW, LoadCursorW, SetCursor, SetForegroundWindow,
    SetTimer, SetWindowLongW, SetWindowPos, ShowWindow, GWL_EXSTYLE, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST,
    IDC_SIZEALL, SWP_NOACTIVATE, SW_HIDE, SW_SHOWNA, WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE,
    WM_DESTROY, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_PAINT, WM_RBUTTONDOWN, WM_SYSKEYDOWN, WM_TIMER,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

use crate::app::{self, with_app, Toast};
use crate::appbar::{self, Monitor};
use crate::autohide::{AutoHide, Fg, FgClass, Kind, Signal, Verdict};
use crate::d2d;
use crate::input::TextInput;
use crate::launcher_widgets::{self as lw, DeckNav, WidgetId, WidgetMenuCmd};
use crate::power_ui;
use crate::scene::{hit_test, mix, Align, Canvas, Cmd, Font, Rect};
use crate::start_deck::{
    self, action_glyph, build_into, build_into_shifted, button, hover_fill, icon_path, icon_slot, idle_entries, looks_like_path,
    row_radius, surface, token_canvas, Glance, IconMap, IdleEntry, IdleKey, StartDeckView, ROW_INSET,
};
use crate::tray::{self, TrayCommand, TrayExtra};
use crate::window_move::{self, MoveDrag, MoveStep, SavedPos, WindowState};
use crate::worker::{WM_APP_DISMISS, WM_APP_ENGINE, WM_APP_LAUNCHER_ICONS, WM_APP_LAUNCHER_MENU};

use self::all_apps::AzLayout;
use self::apps::{PinTile, RecentTile};
pub use self::widgets::data_changed as widget_data_changed;
use self::widgets::{Row, WidgetData, WidgetsView};

pub const CLIP_PREFIX: &str = ">clip ";

/// Fixed size of both modes; the window never resizes.
pub const WIDTH: f32 = 720.0;
pub const HEIGHT: f32 = 560.0;

const SEARCH_H: f32 = 56.0;
const FOOTER_H: f32 = 44.0;
const FOOTER_Y: f32 = HEIGHT - FOOTER_H;
/// Top of the body below the search bar.
const BODY_Y: f32 = 64.0;
/// Bottom of the body above the footer.
const BODY_BOTTOM: f32 = FOOTER_Y - 8.0;
const M: f32 = 16.0;
const ROW_H: f32 = 44.0;
const ROW_ICON: f32 = 24.0;
/// Text x of a row, relative to the row.
const ROW_TEXT_X: f32 = 46.0;
/// Answer card heights. Translation is fixed so an async result never moves the rows below.
const ANSWER_H: f32 = 84.0;
const TRANSLATION_H: f32 = 108.0;
const ANSWER_LINES: usize = 3;
/// Divider between list and detail pane, and the pane's content box.
const DIVIDER_X: f32 = 416.0;
const DETAIL: Rect = Rect::new(424.0, 72.0, 280.0, BODY_BOTTOM - 72.0);
/// `All apps` · `Pinned` segmented control.
const SEGMENTS: Rect = Rect::new(248.0, 68.0, 224.0, 32.0);
/// Reveal travel in DIPs (translate only).
const RISE_DIP: f32 = 10.0;
/// Wheel notch in DIPs.
const WHEEL_NOTCH: f32 = 2.0 * ROW_H;

const TIMER_CARET: usize = 101;
const CARET_BLINK_MS: u32 = 530;
/// Retries a dismiss that could not be decided yet.
const TIMER_DISMISS: usize = 102;
/// One-shot: a precision-touchpad gesture ended (no delta for [`FLING_IDLE_MS`]) → fling.
const TIMER_FLING: usize = 103;
const FLING_IDLE_MS: u32 = 60;
/// Focus widget countdown: armed only while it is visible and running.
const TIMER_WIDGET: usize = 104;
const DISMISS_RETRY_MS: u32 = 50;
/// Null-foreground retries (2 s) before the launcher is treated as blurred.
const DISMISS_TRIES: u8 = 40;

/// Preset buttons shown for one control.
const MAX_PRESETS: usize = 5;
/// Bitmap key spaces sharing one render target: store icons (small sequential ids) and media
/// thumbnails (hashes with the top bit set) can never collide.
const ICON_KEY: u64 = 0x4C49_0000_0000_0000;
const THUMB_KEY: u64 = 1 << 63;
/// `GetDriveTypeW` result for mapped network drives.
const DRIVE_REMOTE: u32 = 4;
/// Toast when Windows refuses to hand over the keyboard twice.
const FOCUS_REFUSED: &str = "Windows kept the keyboard in another app. Press the shortcut again.";

#[derive(Debug, Clone, PartialEq)]
pub enum LaunchHit {
    InputBox,
    Lock,
    Segment(AppsTab),
    Row(usize),
    /// The Answer Card, which is `items[0]`.
    Answer,
    /// "Search the web" row of an empty result list.
    WebSearch,
    /// Entry of the Spotlight Start Deck.
    Idle(usize),
    /// Card of the widget row.
    Widget(WidgetId),
    /// "1 / 2": the next page of the widget row.
    WidgetPage,
    /// Pin of the Apps grid.
    Pin(usize),
    /// Recent app below the pins.
    Recent(usize),
    /// Row of the A–Z list.
    App(usize),
    /// Letter `i` of the A–Z jump strip.
    Jump(usize),
    Glance(HubTab),
    /// Applies a preview preset without closing the launcher.
    Preset(LauncherAction),
    ConfirmRun,
    ConfirmCancel,
    FooterWindows,
    FooterAether,
    FooterPower,
    /// "Desktop: Companion ›": Settings ▸ Quick setup.
    FooterDesktop,
}

/// Tabs of the Apps mode; the App Drawer grid of every app opens first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AppsTab {
    #[default]
    AllApps,
    Pinned,
}

impl AppsTab {
    pub const ALL: [AppsTab; 2] = [AppsTab::AllApps, AppsTab::Pinned];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pinned => "Pinned",
            Self::AllApps => "All apps",
        }
    }
}

/// What the body shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum View {
    /// Spotlight at rest: Start Deck.
    Deck,
    Pinned,
    AllApps,
    /// Any query (or Clipboard mode), in either mode.
    Results,
}

/// Body for `mode`/`tab`: typing anything (or Clipboard) escalates to results.
pub fn view_of(mode: LauncherMode, tab: AppsTab, query: &str, clip_mode: bool) -> View {
    if !is_idle(query, clip_mode) {
        return View::Results;
    }
    match (mode, tab) {
        // The window picker lists every window before anything is typed.
        (LauncherMode::Windows, _) => View::Results,
        (LauncherMode::Spotlight, _) => View::Deck,
        (LauncherMode::Apps, AppsTab::Pinned) => View::Pinned,
        (LauncherMode::Apps, AppsTab::AllApps) => View::AllApps,
    }
}

/// What a mode hotkey does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToggleStep {
    /// Hidden: open on the requested mode.
    Open,
    /// Showing the other mode: switch in place.
    Switch,
    /// Showing this mode: focus or hide (auto-hide verdict).
    SameMode,
}

pub fn toggle_step(visible: bool, current: LauncherMode, requested: LauncherMode) -> ToggleStep {
    match (visible, current == requested) {
        (false, _) => ToggleStep::Open,
        (true, true) => ToggleStep::SameMode,
        (true, false) => ToggleStep::Switch,
    }
}

/// Resting top-left on `mon` for a `size` window: the remembered spot (as a fraction of the work
/// area, so it follows the launcher to whichever monitor it opens on), else centred.
pub fn rest_for(mon: &Monitor, (w, h): (i32, i32), saved: Option<&SavedPos>) -> (i32, i32) {
    let work = mon.work;
    let centred = (work.left + (work.right - work.left - w) / 2, work.top + (work.bottom - work.top - h) / 2);
    saved
        .and_then(|p| SavedPos { monitor: mon.name.clone(), ..p.clone() }.restore((w, h), std::slice::from_ref(mon)))
        .map_or(centred, |r| (r.left, r.top))
}

/// Auto-hide policy of this window; the lock lives for the session.
pub struct Policy(AutoHide);

impl Default for Policy {
    fn default() -> Self {
        Self(AutoHide::new(Kind::Launcher))
    }
}

#[derive(Default)]
pub struct Launcher {
    pub layered: LayeredSurface,
    /// Cached baked 9-slice shadow commands keyed by `(radius_px, dpi, strength_pct)`.
    /// Baked inside the single Launcher ULW window so there is never a companion shadow HWND that
    /// can desync or leave ghost artifacts on dismiss.
    baked_shadow: Option<(i32, u32, u16, std::sync::Arc<[UiCmd]>)>,
    pub visible: bool,
    pub input: TextInput,
    pub items: Vec<LauncherItem>,
    /// Describes `items[0]` when present.
    pub answer: Option<LauncherAnswer>,
    /// Latest blank-query results, which feed the Start Deck.
    home: Vec<LauncherItem>,
    /// The query in flight is blank.
    blank: bool,
    /// `items` answer the newest query.
    fresh: bool,
    pub selected: usize,
    pub idle_selected: usize,
    /// Deck selection: an ordinary entry (mirrored by `idle_selected`) or a widget.
    pub deck_nav: DeckNav,
    /// Page of the widget row.
    pub widget_page: usize,
    /// The selected widget was reached by keyboard and shows the outline.
    pub widget_keyboard_focus: bool,
    /// `items` before the last direct Remove.
    pub widget_undo: Option<Vec<LauncherWidgetItem>>,
    /// Text composition is active: the widget row is hidden.
    pub ime_composing: bool,
    /// Data behind the cards of the last frame.
    widget_data: Option<WidgetData>,
    /// Data the pending press or the open menu was made from.
    widget_armed: Option<WidgetData>,
    /// [`TIMER_WIDGET`] is armed.
    widget_tick: bool,
    pub clip_mode: bool,
    pub hits: Vec<(Rect, LaunchHit)>,
    pub generation: u64,
    pub mode: LauncherMode,
    /// Win+W rows, snapshotted when the picker opens.
    pub picker: Vec<PickerWindow>,
    pub tab: AppsTab,
    pub reveal: SurfaceReveal,
    pill: SelectionPill,
    scroll: SmoothScroll,
    /// Precision-touchpad deltas of the current gesture (fling on release) and the last one's time.
    fling: FlingTracker,
    wheel_at: Option<Instant>,
    /// Raised `Pinned · All apps` segment, gliding between tabs.
    seg_pill: SelectionPill,
    /// Pin tiles: hover lift and press feedback.
    tile_fx: apps::TileFx,
    /// Keyboard moved the selection: scroll it into view on the next paint.
    follow: bool,
    fade: FadeThrough,
    /// Body of the previous mode, fading out.
    fade_old: Vec<Cmd>,
    /// Body of the last frame (un-faded), captured for a mode switch.
    last_body: Vec<Cmd>,
    /// View the pill and scroll belong to, and whether it had a widget row.
    shown_view: Option<(View, bool)>,
    /// Paced frames while something moves; dropped at rest (0 Hz).
    frames: Option<FrameToken>,
    catalog: Option<AppsCatalog>,
    az_layout: AzLayout,
    /// Selection in the Pinned view (pins, then recents).
    grid_sel: usize,
    /// Selection in the A–Z list.
    az_sel: usize,
    /// Press on a pin and where it started (DIPs).
    pin_press: Option<(usize, (f32, f32))>,
    /// Pin being dragged and the slot it would land in.
    pin_drag: Option<(usize, usize)>,
    /// Press anywhere but typed text or a Shift-pressed pin; moves the window once past the drag
    /// threshold.
    move_drag: Option<MoveDrag>,
    /// What that press would click (hit, DIP point, double click): dispatched on release unless
    /// the press became a window move.
    pending_click: Option<(LaunchHit, (f32, f32), bool)>,
    /// Remembered position, loaded when shown.
    saved_pos: Option<SavedPos>,
    pub caret_on: bool,
    pub caret_last_move: Option<Instant>,
    pub scroll_x: f32,
    pub dragging_text: bool,
    pub input_rect: Rect,
    pub confirm: Option<LauncherItem>,
    pub menu: ContextMenuHost,
    /// Commands of the open menu, indexed by [`ActionId`].
    menu_cmds: Vec<MenuCmd>,
    policy: Policy,
    pub toast: Option<Toast>,
    pub monitor: Monitor,
    pub previous: HWND,
    pub rest: (i32, i32),
    pub mouse: Option<(f32, f32)>,
    pub icons: IconStore,
    live: LiveControl,
    /// Action `live` was read for.
    live_for: Option<LauncherAction>,
    /// Display-list diff of the last presented frame: caret blinks, pill glides and hover changes
    /// re-render and commit only their rect.
    diff: crate::cmd_dirty::CmdDirty,
    /// What the last [`LayeredSurface::present`] committed (tests and diagnostics).
    last_present: Option<Presented>,
    /// Start Deck entries and Pinned grid, rebuilt only when their inputs change.
    body_cache: BodyCache,
    /// Bumped whenever `home` or `catalog` is replaced.
    inputs_gen: u64,
}

/// Body inputs derived from the config, the blank-query results and the app catalog. Paints reuse
/// them until one of those changes (or the minute turns, for the "12 min ago" labels).
#[derive(Default)]
struct BodyCache {
    idle_key: Option<(usize, u64)>,
    idle: std::sync::Arc<[IdleEntry]>,
    grid_key: Option<(usize, u64, u64)>,
    grid: std::sync::Arc<(Vec<PinTile>, Vec<RecentTile>)>,
}

impl Launcher {
    /// Start Deck entries, cached on (config, `home`).
    fn idle_cached(&mut self, cfg: &std::sync::Arc<Config>) -> std::sync::Arc<[IdleEntry]> {
        let key = (std::sync::Arc::as_ptr(cfg) as usize, self.inputs_gen);
        if self.body_cache.idle_key != Some(key) {
            self.body_cache.idle = idle_entries(cfg, &self.home).into();
            self.body_cache.idle_key = Some(key);
        }
        self.body_cache.idle.clone()
    }

    /// Pinned grid, cached on (config, catalog, minute).
    fn grid_cached(&mut self, cfg: &std::sync::Arc<Config>) -> std::sync::Arc<(Vec<PinTile>, Vec<RecentTile>)> {
        let key = (std::sync::Arc::as_ptr(cfg) as usize, self.inputs_gen, unix_now() / 60);
        if self.body_cache.grid_key != Some(key) {
            self.body_cache.grid = std::sync::Arc::new(self.grid(cfg));
            self.body_cache.grid_key = Some(key);
        }
        self.body_cache.grid.clone()
    }
}

impl Launcher {
    fn note_edit(&mut self) {
        self.caret_on = true;
        self.caret_last_move = Some(Instant::now());
    }

    fn view(&self) -> View {
        view_of(self.mode, self.tab, self.input.text(), self.clip_mode)
    }

    fn reset_selection(&mut self) {
        self.selected = 0;
        self.pill.clear();
        self.scroll.jump_to(0.0);
        self.follow = false;
    }

    fn moving(&self) -> bool {
        self.move_drag.is_some_and(|d| d.is_moving())
    }

    fn set_animate(&mut self, on: bool) {
        self.reveal.set_animate(on);
        self.pill.set_animate(on);
        self.scroll.set_animate(on);
        self.fade.set_animate(on);
        self.seg_pill.set_animate(on);
        self.tile_fx.set_animate(on);
    }

    /// Steps every body spring; `true` while one moves.
    fn step_body(&mut self, dt: f32) -> bool {
        [self.pill.step(dt), self.scroll.step(dt), self.fade.step(dt), self.seg_pill.step(dt), self.tile_fx.step(dt)]
            .contains(&true)
    }

    /// Takes over search results, grouped by section. A `patch` completes the current list (an
    /// async answer arrived), so the selection stays where the user left it.
    fn apply_results(&mut self, items: Vec<LauncherItem>, answer: Option<LauncherAnswer>, patch: bool) {
        let items = spotlight::grouped(items, answer.is_some());
        self.answer = answer.filter(|_| !items.is_empty());
        self.items = items;
        self.fresh = true;
        if patch {
            self.selected = self.selected.min(self.items.len().saturating_sub(1));
        } else {
            self.reset_selection();
        }
    }

    /// Pins and recents of the Pinned view.
    fn grid(&self, cfg: &Config) -> (Vec<PinTile>, Vec<RecentTile>) {
        let catalog = self.catalog.as_ref();
        (apps::pins(cfg, catalog), apps::recents(cfg, catalog, unix_now()))
    }

    /// What Enter and the menu act on.
    fn current(&self, cfg: &Config) -> Option<LauncherItem> {
        let app = |title: &str, action: LauncherAction| plain_item(title, LauncherCategory::App, action);
        match self.view() {
            // Widgets have their own commands ([`widgets::activate`]).
            View::Deck if self.selected_widget(cfg).is_some() => None,
            View::Deck => self.deck(cfg).0.into_iter().nth(self.idle_selected).map(entry_item),
            View::Pinned => {
                let (pins, recents) = self.grid(cfg);
                match pins.get(self.grid_sel) {
                    Some(p) => Some(app(&p.title, p.action.clone())),
                    None => recents.get(self.grid_sel - pins.len()).map(|r| app(&r.title, r.action.clone())),
                }
            }
            View::AllApps => {
                let a = self.catalog.as_ref()?.apps.get(self.az_sel)?;
                Some(app(&a.name, all_apps::action_of(a)))
            }
            View::Results => {
                if self.items.is_empty() && self.fresh {
                    let query = self.input.text();
                    return web_fallback(query, self.clip_mode)
                        .filter(|_| self.mode != LauncherMode::Windows)
                        .map(|action| plain_item("Search the web", LauncherCategory::Quicklink, action));
                }
                self.items.get(self.selected).cloned()
            }
        }
    }

    /// Enter must do nothing: the answer is still loading.
    fn pending_selected(&self) -> bool {
        self.view() == View::Results && self.selected == 0 && self.answer.as_ref().is_some_and(|a| a.pending)
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn plain_item(title: &str, category: LauncherCategory, action: LauncherAction) -> LauncherItem {
    LauncherItem { title: title.into(), subtitle: String::new(), category, score: 0, action }
}

fn entry_item(e: IdleEntry) -> LauncherItem {
    plain_item(&e.title, LauncherCategory::App, e.action)
}

/// No query and no Clipboard mode.
fn is_idle(query: &str, clip_mode: bool) -> bool {
    query.trim().is_empty() && !clip_mode
}

/// Web search offered when a plain query has no results.
fn web_fallback(query: &str, clip_mode: bool) -> Option<LauncherAction> {
    let q = query.trim();
    (!clip_mode && !q.is_empty() && parse_mode(q) == QueryMode::All)
        .then(|| LauncherAction::OpenUrl(format_quicklink("https://www.google.com/search?q={query}", q)))
}

/// Items drawn above the rows (the Answer Card).
fn base_of(answer: Option<&LauncherAnswer>) -> usize {
    usize::from(answer.is_some())
}

/// Results viewport below an optional Answer Card, narrowed when a detail pane shows.
fn results_rect(answer: Option<&LauncherAnswer>, detail: bool) -> Rect {
    let top = match answer.map(|a| a.kind) {
        None => BODY_Y,
        Some(AnswerKind::Translation) => BODY_Y + TRANSLATION_H + 8.0,
        Some(_) => BODY_Y + ANSWER_H + 8.0,
    };
    let w = if detail { DIVIDER_X - 2.0 * ROW_INSET } else { WIDTH - 2.0 * ROW_INSET };
    Rect::new(ROW_INSET, top, w, BODY_BOTTOM - top)
}

fn answer_rect(kind: AnswerKind) -> Rect {
    let h = if kind == AnswerKind::Translation { TRANSLATION_H } else { ANSWER_H };
    Rect::new(ROW_INSET, BODY_Y, WIDTH - 2.0 * ROW_INSET, h)
}

fn segment_rect(tab: AppsTab) -> Rect {
    let w = SEGMENTS.w / 2.0;
    let i = AppsTab::ALL.iter().position(|t| *t == tab).unwrap_or(0);
    Rect::new(SEGMENTS.x + i as f32 * w, SEGMENTS.y, w, SEGMENTS.h)
}

/// Search field outline used by dirty-rect aura tests.
#[cfg(test)]
pub(crate) const SEARCH_AURA_RECT: Rect = Rect::new(10.0, 8.0, WIDTH - 20.0, SEARCH_H - 16.0);

/// Aura commands tested in isolation; runtime launcher stays calm (no decorative glows).
#[cfg(test)]
fn aura_cmds(tokens: &DesignTokens, frame: AuraFrame, search: AuraFrame) -> Vec<UiCmd> {
    if frame.intensity <= 0.0 && search.intensity <= 0.0 {
        return Vec::new();
    }
    let mut c: aether_ui::scene::Canvas<()> = aether_ui::scene::Canvas::new(tokens.clone(), None);
    let ui = |r: Rect| UiRect::new(r.x, r.y, r.w, r.h);
    let s = SEARCH_AURA_RECT;
    aether_ui::widgets::draw_luminous_aura(&mut c, ui(s), clamp_radius(tokens.pill_radius, s), search, search.bloom > 0.0);
    let root = Rect::new(0.0, 0.0, WIDTH, HEIGHT).inset(1.5, 1.5);
    aether_ui::widgets::draw_luminous_aura(&mut c, ui(root), clamp_radius(tokens.window_radius - 1.5, root), frame, frame.bloom > 0.0);
    c.cmds
}

fn clamp_radius(radius: f32, r: Rect) -> f32 {
    radius.min(0.4 * r.w.min(r.h)).max(0.0)
}

/// Window fill: opaque except for Glass.
fn root_fill(pal: &ThemePalette, t: &DesignTokens) -> u32 {
    if t.surface_style == SurfaceStyle::Glass {
        pal.panel_bg
    } else {
        pal.panel_bg | 0xFF
    }
}

/// Outgoing body of a mode switch.
#[derive(Debug, Clone, Copy)]
pub struct FadeView<'a> {
    pub old: &'a [Cmd],
    pub out_alpha: f32,
    pub in_alpha: f32,
    pub in_offset: f32,
}

/// Pure view input for rendering and unit-testing the launcher layout without Win32 state.
pub struct LauncherView<'a> {
    pub cfg: &'a Config,
    pub mode: LauncherMode,
    pub tab: AppsTab,
    pub query: &'a str,
    pub cursor: usize,
    pub selection: Option<(usize, usize)>,
    pub caret_on: bool,
    pub scroll_x: f32,
    pub clip_mode: bool,
    pub items: &'a [LauncherItem],
    pub answer: Option<&'a LauncherAnswer>,
    /// `items` are final for `query`.
    pub fresh: bool,
    pub selected: usize,
    /// Pixel scroll of the scrolling view (results or A–Z).
    pub scroll: f32,
    /// Selection pill in view space; `None` draws none.
    pub pill: Option<Rect>,
    pub idle: &'a [IdleEntry],
    pub idle_selected: usize,
    /// Widget row above the deck; `None` draws the plain deck.
    pub widgets: Option<WidgetsView<'a>>,
    pub pins: &'a [PinTile],
    pub recents: &'a [RecentTile],
    pub grid_sel: usize,
    /// Pin being dragged and the slot it would land in.
    pub drag: Option<(usize, usize)>,
    pub az: &'a [CatalogApp],
    pub az_layout: &'a AzLayout,
    pub az_sel: usize,
    pub glance: Option<&'a Glance>,
    pub locked: bool,
    pub confirm: Option<&'a LauncherItem>,
    pub toast: Option<(&'a str, bool)>,
    /// Windows user name for the footer.
    pub user: &'a str,
    pub measure: &'a dyn Fn(&str, Font) -> f32,
    pub measure_prefix: &'a dyn Fn(&str, usize, Font) -> f32,
    pub tokens: &'a DesignTokens,
    pub icons: &'a IconMap,
    pub live: &'a LiveControl,
    /// One device pixel in DIPs.
    pub hair: f32,
    pub fade: Option<FadeView<'a>>,
    /// Pin tile motion (hover lift, press); `None` draws them at rest.
    pub tiles: Option<&'a apps::TileFx>,
    /// Raised segment rect while it glides; `None` = at the active tab.
    pub segment: Option<Rect>,
    /// Every OS replacement is off: the footer offers "Desktop: Companion ›".
    pub companion: bool,
}

impl LauncherView<'_> {
    fn view(&self) -> View {
        view_of(self.mode, self.tab, self.query, self.clip_mode)
    }
}

/// Current OS value behind a Direct Control action.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LiveControl {
    #[default]
    Unknown,
    Scroll(u32),
    Speed(u32),
    Precision(bool),
    DarkTheme(bool),
    /// Active rate and the supported ones, highest first.
    Refresh { current: u32, rates: Vec<u32> },
}

/// Reads (never writes) the state `action` would change.
fn read_live(action: &LauncherAction) -> LiveControl {
    match action {
        LauncherAction::AdjustMouseScroll(_) => LiveControl::Scroll(aether_system::get_wheel_scroll_lines()),
        LauncherAction::AdjustMouseSpeed(_) => LiveControl::Speed(aether_system::get_mouse_speed()),
        LauncherAction::ToggleEnhancePointerPrecision => {
            LiveControl::Precision(aether_system::get_enhance_pointer_precision())
        }
        LauncherAction::ToggleWindowsTheme => LiveControl::DarkTheme(aether_system::is_windows_dark_mode()),
        LauncherAction::SetDisplayRefresh { device, .. } => {
            let device = (!device.is_empty()).then_some(device.as_str());
            let mut rates = aether_system::list_refresh_rates(device);
            rates.reverse();
            LiveControl::Refresh { current: aether_system::current_refresh_hz(device), rates }
        }
        _ => LiveControl::Unknown,
    }
}

pub fn shell_owned(action: &LauncherAction) -> bool {
    matches!(
        action,
        LauncherAction::OpenHub(_)
            | LauncherAction::ReloadConfig
            | LauncherAction::OpenConfig
            | LauncherAction::RunDebloat
            | LauncherAction::OpenTerminal { .. }
            | LauncherAction::OpenFileManager { .. }
            | LauncherAction::StartEverything
            | LauncherAction::ObsToggleReplay
            | LauncherAction::ObsSaveReplay
            | LauncherAction::ObsToggleRecord
            | LauncherAction::ObsToggleOverlay
            | LauncherAction::ObsLaunch(_)
            | LauncherAction::VpnToggle(_)
            | LauncherAction::LaunchLocalSend
            | LauncherAction::RefreshAiUsage
            | LauncherAction::RefreshCalendars
            | LauncherAction::SwitchAudioOutput(_)
            | LauncherAction::ToggleWinKey
            | LauncherAction::LensCapture
            | LauncherAction::LensColorPick
            | LauncherAction::OpenSettings
            | LauncherAction::ManageWidgets
            | LauncherAction::ToggleDock
            | LauncherAction::FocusWindow(_)
    )
}

/// Last two folders of a path, never the drive.
fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.split(['\\', '/']).filter(|s| !s.is_empty() && !s.ends_with(':')).collect();
    match &parts[parts.len().saturating_sub(2)..] {
        [] => String::new(),
        tail => format!("…\\{}", tail.join("\\")),
    }
}

/// Muted text after a row's title: nothing for apps, a shortened folder for files.
pub fn display_subtitle(item: &LauncherItem) -> String {
    match item.category {
        LauncherCategory::App => String::new(),
        LauncherCategory::File | LauncherCategory::Folder => short_path(&item.subtitle),
        _ if looks_like_path(&item.subtitle) => short_path(&item.subtitle),
        _ => item.subtitle.clone(),
    }
}

/// Verb of the primary menu row.
fn primary_verb(action: &LauncherAction) -> &'static str {
    use LauncherAction as A;
    match action {
        A::FocusWindow(_) => "Switch to",
        A::CopyText(_) | A::CopyMediaFile(_) => "Copy",
        A::ConvertMedia { .. } => "Convert",
        A::KillProcess(_) => "End process",
        A::RunCommand(_) | A::RunDebloat => "Run",
        A::AdjustMouseScroll(_) | A::AdjustMouseSpeed(_) | A::SetDisplayRefresh { .. } => "Apply",
        A::ToggleEnhancePointerPrecision
        | A::ToggleWindowsTheme
        | A::ToggleDock
        | A::ToggleWinKey
        | A::VpnToggle(_)
        | A::ObsToggleReplay
        | A::ObsToggleRecord
        | A::ObsToggleOverlay => "Toggle",
        _ => "Open",
    }
}

/// Greedy wrap of `text` into at most `max_lines` lines of `width`; the last one is ellipsized.
fn wrap(text: &str, font: Font, width: f32, max_lines: usize, measure: &dyn Fn(&str, Font) -> f32) -> Vec<String> {
    /// Characters considered per line, which bounds the measuring work.
    const WINDOW: usize = 160;
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    let mut lines = Vec::new();
    let mut at = 0;
    while at < chars.len() && lines.len() < max_lines {
        let rest = &chars[at..chars.len().min(at + WINDOW)];
        let fits = |n: usize| measure(&rest[..n].iter().collect::<String>(), font) <= width;
        let (mut lo, mut hi) = (1, rest.len());
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if fits(mid) {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let last_line = lines.len() + 1 == max_lines;
        let more = at + lo < chars.len();
        if more && last_line {
            let keep = lo.saturating_sub(1).max(1);
            lines.push(rest[..keep].iter().collect::<String>().trim_end().to_string() + "…");
            break;
        }
        // Break at a space; scripts without spaces break anywhere.
        let end = if more && chars[at + lo] != ' ' {
            rest[..lo].iter().rposition(|c| *c == ' ').filter(|i| *i > 0).unwrap_or(lo)
        } else {
            lo
        };
        lines.push(rest[..end].iter().collect::<String>().trim_end().to_string());
        at += end;
        while chars.get(at) == Some(&' ') {
            at += 1;
        }
    }
    lines
}

fn hairline(pal: &ThemePalette) -> u32 {
    ThemePalette::with_alpha(pal.border, 0x80)
}

/// `color` (RGBA) with its alpha scaled by `a`.
fn fade_color(color: u32, a: f32) -> u32 {
    let alpha = ((color & 0xFF) as f32 * a.clamp(0.0, 1.0)).round() as u32;
    (color & !0xFF) | alpha
}

/// `cmds` at opacity `a`. Bitmaps (no per-command opacity) show only past the midpoint.
fn faded(cmds: &[Cmd], a: f32) -> Vec<Cmd> {
    let mut out = Vec::with_capacity(cmds.len());
    for cmd in cmds {
        let mut cmd = cmd.clone();
        match &mut cmd {
            Cmd::Fill { color, .. } | Cmd::Stroke { color, .. } | Cmd::Text { color, .. } | Cmd::Line { color, .. } => {
                *color = fade_color(*color, a);
            }
            Cmd::Spark { color, fill, .. } => {
                *color = fade_color(*color, a);
                *fill = fade_color(*fill, a);
            }
            Cmd::VuMeter { .. } | Cmd::Bitmap { .. } | Cmd::BitmapRounded { .. } if a < 0.5 => continue,
            _ => {}
        }
        out.push(cmd);
    }
    out
}

/// Rectangle of ordinary deck entry `idx`, below `row` when it is visible.
fn deck_rect(entries: &[IdleEntry], idx: usize, row: Option<&Row>) -> Rect {
    match row {
        Some(row) => lw::shifted_entry_rect(entries, idx, WIDTH, row.extra),
        None => start_deck::entry_rect(entries, idx, WIDTH),
    }
}

/// Content-space selection target of the current view (`None`: nothing highlighted by the pill).
fn content_pill(v: &LauncherView<'_>) -> Option<Rect> {
    match v.view() {
        View::Deck => match &v.widgets {
            Some(WidgetsView { row, selected: Some(id), .. }) => row.rect_of(*id),
            w => (!v.idle.is_empty()).then(|| deck_rect(v.idle, v.idle_selected, w.as_ref().map(|w| w.row))),
        },
        View::Pinned => (v.grid_sel < v.pins.len() + v.recents.len()).then(|| apps::grid_rect(v.grid_sel, v.pins.len())),
        View::AllApps => {
            let list = all_apps::list_rect();
            let cell = v.az_layout.cell_rect(v.az_sel)?;
            Some(Rect::new(cell.x, list.y + cell.y, cell.w, cell.h))
        }
        View::Results => {
            let base = base_of(v.answer);
            if v.selected < base || v.items.is_empty() {
                return None;
            }
            let list = results_rect(v.answer, detail_of(v).is_some());
            let top = spotlight::layout(v.items, base).row_top(v.selected)?;
            Some(Rect::new(list.x, list.y + top, list.w, ROW_H))
        }
    }
}

/// Viewport and content height of the scrolling view.
fn scroll_frame(v: &LauncherView<'_>) -> Option<(Rect, f32)> {
    match v.view() {
        View::Results if !v.items.is_empty() => {
            let list = results_rect(v.answer, detail_of(v).is_some());
            Some((list, spotlight::layout(v.items, base_of(v.answer)).height))
        }
        View::AllApps => Some((all_apps::list_rect(), v.az_layout.height)),
        _ => None,
    }
}

/// Builds the full launcher display list (`720 × 560`) and returns `(Canvas, text_rect)`.
#[cfg(test)]
pub fn build(v: &LauncherView<'_>, mouse: Option<(f32, f32)>) -> (Canvas<LaunchHit>, Rect) {
    let (c, text_rect, _) = build_full(v, mouse);
    (c, text_rect)
}

/// [`build`] plus the un-faded body commands (kept for a later mode switch).
fn build_full(v: &LauncherView<'_>, mouse: Option<(f32, f32)>) -> (Canvas<LaunchHit>, Rect, Vec<Cmd>) {
    let t = v.tokens;
    let mut c: Canvas<LaunchHit> = token_canvas(v.cfg, t, mouse);
    let pal = c.pal;

    // Level 0: one flat fill, no stroke at rest; the shadow separates it from the desktop.
    let root = Rect::new(0.0, 0.0, WIDTH, HEIGHT);
    c.fill(root, clamp_radius(t.window_radius, root), root_fill(&pal, t));

    let text_rect = draw_search_bar(&mut c, v);
    c.fill(Rect::new(0.0, SEARCH_H, WIDTH, v.hair), 0.0, hairline(&pal));

    let start = c.cmds.len();
    match v.view() {
        View::Deck => {
            let deck = StartDeckView {
                tokens: t,
                icons: v.icons,
                entries: v.idle,
                selected: v.idle_selected,
                highlight: v.pill,
            };
            match &v.widgets {
                Some(w) => {
                    widgets::draw(&mut c, v, w);
                    // One selection at a time: a selected widget leaves every entry plain.
                    let selected = if w.selected.is_some() { usize::MAX } else { deck.selected };
                    build_into_shifted(&mut c, &StartDeckView { selected, ..deck }, WIDTH, w.row.extra, LaunchHit::Idle);
                }
                None => build_into(&mut c, &deck, WIDTH, LaunchHit::Idle),
            }
        }
        View::Pinned => {
            draw_segments(&mut c, v);
            apps::draw(&mut c, v);
        }
        View::AllApps => {
            draw_segments(&mut c, v);
            all_apps::draw(&mut c, v);
        }
        View::Results if v.items.is_empty() => draw_no_results(&mut c, v),
        View::Results => draw_results(&mut c, v),
    }
    let body: Vec<Cmd> = c.cmds[start..].to_vec();
    if let Some(f) = &v.fade {
        // Fade-through: the old body fades out, the new one fades in rising into place
        // (translate only, rounded to whole DIPs).
        c.cmds.truncate(start);
        c.cmds.extend(faded(f.old, f.out_alpha));
        c.cmds.push(Cmd::PushTransform { cx: 0.0, cy: 0.0, scale: 1.0, dx: 0.0, dy: f.in_offset.round() });
        c.cmds.extend(faded(&body, f.in_alpha));
        c.cmds.push(Cmd::PopTransform);
    }

    footer::draw(&mut c, v);
    if let Some(item) = v.confirm {
        draw_confirm_modal(&mut c, t, item);
    }
    (c, text_rect, body)
}

/// Glyph, borderless input, mode chip and the trailing 28 DIP lock. Returns the text area.
fn draw_search_bar(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) -> Rect {
    let (pal, t) = (c.pal, v.tokens);
    c.text(Rect::new(18.0, 0.0, 20.0, SEARCH_H), "\u{E721}", Font::Icon, pal.muted, Align::Center);

    let lock = Rect::new(676.0, 14.0, 28.0, 28.0);
    if c.hovered(&lock) {
        c.fill(lock, clamp_radius(t.pill_radius, lock), pal.pill_hover);
    }
    let (glyph, ink) = if v.locked { ("\u{E840}", pal.accent) } else { ("\u{E718}", pal.muted) };
    c.text(lock, glyph, Font::Icon, ink, Align::Center);
    c.hit(lock, LaunchHit::Lock);

    let mut right = lock.x - 8.0;
    if let Some(label) = spotlight::mode_chip(v.query, v.clip_mode, v.cfg) {
        let w = ((v.measure)(&label, Font::Small).ceil() + 16.0).clamp(28.0, 120.0);
        let chip = Rect::new(right - w, 17.0, w, 22.0);
        c.fill(chip, clamp_radius(t.pill_radius, chip), pal.pill_bg);
        c.text(chip, label, Font::Small, pal.muted, Align::Center);
        right = chip.x - 8.0;
    }

    let text_rect = Rect::new(48.0, 8.0, right - 48.0, SEARCH_H - 16.0);
    c.hit(text_rect, LaunchHit::InputBox);
    c.begin_clip(text_rect);
    if v.query.is_empty() {
        let placeholder = match v.mode {
            LauncherMode::Apps => "Search apps",
            LauncherMode::Spotlight => "Search apps, files, commands…",
            LauncherMode::Windows => "Search open windows",
        };
        c.text(text_rect, placeholder, Font::Input, pal.muted, Align::Left);
    } else {
        if let Some((sa, sb)) = v.selection {
            let xa = text_rect.x - v.scroll_x + (v.measure_prefix)(v.query, sa, Font::Input);
            let xb = text_rect.x - v.scroll_x + (v.measure_prefix)(v.query, sb, Font::Input);
            if xb > xa + 0.5 {
                let r = Rect::new(xa, text_rect.y + 6.0, xb - xa, text_rect.h - 12.0);
                c.fill(r, clamp_radius(2.0, r), ThemePalette::with_alpha(pal.accent, 0x55));
            }
        }
        let scrolled = Rect::new(text_rect.x - v.scroll_x, text_rect.y, text_rect.w + v.scroll_x + 400.0, text_rect.h);
        c.text(scrolled, v.query, Font::Input, pal.text, Align::Left);
    }
    if v.caret_on {
        let cx = text_rect.x - v.scroll_x + (v.measure_prefix)(v.query, v.cursor.min(v.query.len()), Font::Input);
        if cx >= text_rect.x - 1.0 && cx <= text_rect.right() + 1.0 {
            let caret = Rect::new(cx, text_rect.y + 8.0, 1.75, text_rect.h - 16.0);
            c.fill(caret, clamp_radius(0.5, caret), pal.accent);
        }
    }
    c.end_clip();
    text_rect
}

/// `Pinned` · `All apps`: a level-1 track with the active segment raised; no strokes.
fn draw_segments(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) {
    let pal = c.pal;
    c.fill(SEGMENTS, clamp_radius(v.tokens.pill_radius.max(8.0), SEGMENTS), pal.pill_bg);
    // The raised segment glides between tabs (`SelectionPill`) instead of jumping.
    let raised_at = v.segment.unwrap_or_else(|| segment_rect(v.tab).inset(3.0, 3.0));
    c.fill(raised_at, clamp_radius(6.0, raised_at), c.hi | 0xFF);
    for tab in AppsTab::ALL {
        let r = segment_rect(tab);
        let on = v.tab == tab;
        let inner = r.inset(3.0, 3.0);
        if !on && c.hovered(&r) && raised_at.intersect(&inner).is_none() {
            c.fill(inner, clamp_radius(6.0, inner), pal.pill_hover);
        }
        c.text(r, tab.label(), Font::Small, if on { pal.text } else { pal.muted }, Align::Center);
        c.hit(r, LaunchHit::Segment(tab));
    }
}

fn draw_no_results(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) {
    if !v.fresh {
        return;
    }
    let pal = c.pal;
    let text = match (v.mode, v.query.trim().is_empty()) {
        (LauncherMode::Windows, true) => "No open windows",
        (LauncherMode::Windows, false) => "No matching windows",
        _ => "No results",
    };
    c.text(Rect::new(M, 228.0, WIDTH - 2.0 * M, 24.0), text, Font::Ui, pal.text, Align::Center);
    if v.mode != LauncherMode::Windows && web_fallback(v.query, v.clip_mode).is_some() {
        let r = Rect::new(M + 120.0, 256.0, WIDTH - 2.0 * M - 240.0, 32.0);
        if c.hovered(&r) {
            let fill = hover_fill(&pal);
            c.fill(r, clamp_radius(v.tokens.pill_radius, r), fill);
        }
        c.text(r, format!("Search the web for “{}”", v.query.trim()), Font::Small, pal.muted, Align::Center);
        c.hit(r, LaunchHit::WebSearch);
    }
}

fn draw_results(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) {
    let pal = c.pal;
    if let Some(answer) = v.answer {
        draw_answer(c, v, answer);
    }
    let detail = detail_of(v);
    let list = results_rect(v.answer, detail.is_some());
    let layout = spotlight::layout(v.items, base_of(v.answer));
    spotlight::draw_list(c, v, list, &layout);

    if let Some(detail) = detail {
        c.fill(Rect::new(DIVIDER_X, SEARCH_H + 1.0, v.hair, FOOTER_Y - SEARCH_H - 1.0), 0.0, hairline(&pal));
        match &detail.spec {
            Some(spec) => draw_spec(c, v, DETAIL, detail.item, spec),
            None => draw_text_detail(c, v, DETAIL, detail.item),
        }
    }
}

/// Calculation, currency or translation, drawn in place of the first row.
fn draw_answer(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, a: &LauncherAnswer) {
    let (pal, t) = (c.pal, v.tokens);
    let r = answer_rect(a.kind);
    let hi = c.hi | 0xFF;
    let fill = if v.selected == 0 { mix(hi, pal.accent | 0xFF, 0.12) } else { hi };
    c.fill(r, clamp_radius(t.corner_radius, r), fill);
    c.hit(r, LaunchHit::Answer);

    if a.kind == AnswerKind::Translation {
        const LANG_W: f32 = 220.0;
        let (x, w) = (r.x + M, r.w - 2.0 * M);
        let lang_r = Rect::new(r.right() - M - LANG_W, r.y + 10.0, LANG_W, 18.0);
        c.text(Rect::new(x, r.y + 10.0, w - LANG_W - 12.0, 18.0), &*a.source, Font::Small, pal.muted, Align::Left);
        c.text(lang_r, format!("{} → {}", a.source_label, a.result_label), Font::Small, pal.muted, Align::Right);
        let lines = match (a.pending, a.result.is_empty()) {
            (true, _) => vec!["...".to_string()],
            (false, true) => vec!["No translation".to_string()],
            _ => wrap(&a.result, Font::UiBold, w, ANSWER_LINES, v.measure),
        };
        for (i, line) in lines.into_iter().enumerate() {
            let line_r = Rect::new(x, r.y + 36.0 + i as f32 * 20.0, w, 20.0);
            c.text(line_r, line, Font::UiBold, pal.text, Align::Left);
        }
        return;
    }

    let half = r.w * 0.5 - 16.0 - M;
    let note = match (a.result_label.as_str(), a.note.as_str()) {
        ("", note) => note.to_string(),
        (label, "") => label.to_string(),
        (label, note) => format!("{label} · {note}"),
    };
    let captions = !(a.source_label.is_empty() && note.is_empty());
    let note_ink = if a.stale { pal.warn } else { pal.muted };
    let sides = [
        (r.x + M, a.source.as_str(), a.source_label.as_str(), pal.muted),
        (r.right() - M - half, a.result.as_str(), note.as_str(), note_ink),
    ];
    for (x, value, caption, ink) in sides {
        // Long values step down before they are ever cut off.
        let fits = (v.measure)(value, Font::MonoBig) <= half;
        let value_r = Rect::new(x, r.y + if captions { 14.0 } else { 24.0 }, half, 36.0);
        c.text(value_r, value, if fits { Font::MonoBig } else { Font::UiBold }, pal.text, Align::Left);
        if !caption.is_empty() {
            c.text(Rect::new(x, r.y + 52.0, half, 18.0), caption, Font::Small, ink, Align::Left);
        }
    }
    let arrow = Rect::new(r.x + r.w * 0.5 - 16.0, r.y, 32.0, r.h);
    c.text(arrow, "\u{E72A}", Font::Icon, pal.muted, Align::Center);
}

/// The selected item has something to adjust or read.
struct Detail<'a> {
    item: &'a LauncherItem,
    /// `None` for clipboard and snippet text.
    spec: Option<PreviewSpec>,
}

fn detail_for<'a>(
    items: &'a [LauncherItem],
    answer: Option<&LauncherAnswer>,
    selected: usize,
    live: &LiveControl,
    cfg: &Config,
) -> Option<Detail<'a>> {
    // The Answer Card needs the full width.
    let item = items.get(selected).filter(|_| answer.is_none())?;
    let spec = preview_spec(item, live, cfg);
    let text = matches!(item.category, LauncherCategory::Clipboard | LauncherCategory::Snippet);
    (spec.is_some() || text).then_some(Detail { item, spec })
}

fn detail_of<'a>(v: &LauncherView<'a>) -> Option<Detail<'a>> {
    if v.view() != View::Results {
        return None;
    }
    detail_for(v.items, v.answer, v.selected, v.live, v.cfg)
}

/// One quick-apply button of a preview.
#[derive(Debug, Clone, PartialEq)]
struct Preset {
    label: String,
    action: LauncherAction,
    /// Matches the live OS value.
    current: bool,
}

/// Structured preview of a control, game, media or settings action.
#[derive(Debug, Clone, PartialEq)]
struct PreviewSpec {
    rows: Vec<(&'static str, String)>,
    /// Whether it takes effect immediately.
    note: &'static str,
    /// Verb of the Enter hint.
    enter: &'static str,
    presets: Vec<Preset>,
}

const INSTANT: &str = "Applies instantly, no restart";

fn lines_label(lines: u32) -> String {
    match lines {
        u32::MAX => "One screen (Page)".into(),
        1 => "1 line".into(),
        n => format!("{n} lines"),
    }
}

fn file_rows(path: &str) -> Vec<(&'static str, String)> {
    let p = Path::new(path);
    let part = |s: Option<&std::ffi::OsStr>| s.map(|s| s.to_string_lossy().into_owned());
    let mut rows = vec![("File", part(p.file_name()).unwrap_or_else(|| path.into()))];
    if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
        rows.push(("Folder", short_path(&dir.to_string_lossy())));
    }
    rows
}

/// Conversions offered for an image, as `(label, worker format)`.
fn media_formats(path: &str) -> Vec<(&'static str, &'static str)> {
    let mut out: Vec<_> = aether_launcher::media::convert_formats(path)
        .map(|f| match f {
            "png" => ("PNG", f),
            "jpg" => ("JPG", f),
            _ => ("WebP", f),
        })
        .collect();
    // Only formats with transparency have a background to flatten.
    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    if matches!(ext.as_str(), "png" | "webp") {
        let at = out.len().min(1);
        out.insert(at, ("White-BG", "white_jpg"));
    }
    out
}

fn format_label(format: &str) -> &str {
    match format {
        "png" => "PNG",
        "jpg" | "jpeg" => "JPG",
        "white_jpg" => "JPG on white background (White-BG)",
        "webp" => "WebP (lossless)",
        other => other,
    }
}

fn media_presets(path: &str) -> Vec<Preset> {
    media_formats(path)
        .into_iter()
        .map(|(label, format)| Preset {
            label: label.into(),
            action: LauncherAction::ConvertMedia { path: path.into(), format: format.into() },
            current: false,
        })
        .collect()
}

/// `None` for actions without a dedicated preview.
fn preview_spec(item: &LauncherItem, live: &LiveControl, cfg: &Config) -> Option<PreviewSpec> {
    use LauncherAction as A;
    let on_off = |on: bool| if on { "On" } else { "Off" };
    let spec = match &item.action {
        A::OpenSettings => PreviewSpec {
            rows: vec![("Target", "AetherShell Settings".into()), ("Scope", "Appearance, bar, dock, media".into())],
            note: "Opens the Settings window",
            enter: "Open",
            presets: Vec::new(),
        },
        A::OpenSystemSetting(uri) => {
            let kind = match uri.rsplit_once('.') {
                Some((_, "cpl")) => "Control Panel applet",
                Some((_, "msc")) => "Management console",
                _ => "Windows Settings page",
            };
            PreviewSpec {
                rows: vec![("Target", uri.clone()), ("Type", kind.into())],
                note: "Opens in Windows, changes nothing",
                enter: "Open",
                presets: Vec::new(),
            }
        }
        A::AdjustMouseScroll(lines) => {
            let now = if let LiveControl::Scroll(n) = live { Some(*n) } else { None };
            let label = |n: u32| if n == u32::MAX { "Page".into() } else { n.to_string() };
            PreviewSpec {
                rows: vec![
                    ("Parameter", "Mouse wheel scroll".into()),
                    ("Current", now.map_or_else(|| "Unknown".into(), lines_label)),
                    ("Set to", lines_label(*lines)),
                ],
                note: INSTANT,
                enter: "Apply",
                presets: [1, 3, 6, 10, u32::MAX]
                    .map(|n| Preset { label: label(n), action: A::AdjustMouseScroll(n), current: now == Some(n) })
                    .into(),
            }
        }
        A::AdjustMouseSpeed(speed) => {
            let now = if let LiveControl::Speed(n) = live { Some(*n) } else { None };
            PreviewSpec {
                rows: vec![
                    ("Parameter", "Pointer speed (1-20)".into()),
                    ("Current", now.map_or_else(|| "Unknown".into(), |n| n.to_string())),
                    ("Set to", speed.to_string()),
                ],
                note: INSTANT,
                enter: "Apply",
                presets: [4, 8, 10, 14, 18]
                    .map(|n| Preset { label: n.to_string(), action: A::AdjustMouseSpeed(n), current: now == Some(n) })
                    .into(),
            }
        }
        A::ToggleEnhancePointerPrecision => {
            let now = if let LiveControl::Precision(on) = live { Some(*on) } else { None };
            PreviewSpec {
                rows: vec![
                    ("Parameter", "Enhance pointer precision".into()),
                    ("Current", now.map_or("Unknown", on_off).into()),
                    ("Set to", now.map_or("The other state", |on| on_off(!on)).into()),
                ],
                note: INSTANT,
                enter: "Toggle",
                presets: vec![Preset {
                    label: now.map_or_else(|| "Toggle".into(), |on| format!("Turn {}", on_off(!on))),
                    action: A::ToggleEnhancePointerPrecision,
                    current: false,
                }],
            }
        }
        A::ToggleWindowsTheme => {
            let name = |dark: bool| if dark { "Dark" } else { "Light" };
            let now = if let LiveControl::DarkTheme(dark) = live { Some(*dark) } else { None };
            PreviewSpec {
                rows: vec![
                    ("Parameter", "Windows theme".into()),
                    ("Current", now.map_or("Unknown", name).into()),
                    ("Set to", now.map_or("The other theme", |dark| name(!dark)).into()),
                ],
                note: INSTANT,
                enter: "Toggle",
                presets: vec![Preset {
                    label: now.map_or_else(|| "Toggle".into(), |dark| format!("Switch to {}", name(!dark))),
                    action: A::ToggleWindowsTheme,
                    current: false,
                }],
            }
        }
        A::SetDisplayRefresh { device, hz } => {
            let (now, rates): (u32, &[u32]) =
                if let LiveControl::Refresh { current, rates } = live { (*current, rates) } else { (0, &[]) };
            let display = match device.trim_start_matches(r"\\.\") {
                "" => "Primary display",
                name => name,
            };
            // Only rates the driver reports: anything else would be rejected.
            let presets = rates
                .iter()
                .take(MAX_PRESETS)
                .map(|&r| Preset {
                    label: r.to_string(),
                    action: A::SetDisplayRefresh { device: device.clone(), hz: r },
                    current: r == now,
                })
                .collect();
            PreviewSpec {
                rows: vec![
                    ("Parameter", format!("Refresh rate (Hz), {display}")),
                    ("Current", if now == 0 { "Unknown".into() } else { format!("{now} Hz") }),
                    ("Set to", format!("{hz} Hz")),
                ],
                note: INSTANT,
                enter: "Apply",
                presets,
            }
        }
        A::LaunchGame(target) => {
            let rows = if target.contains("://") { vec![("Launch URI", target.clone())] } else { file_rows(target) };
            PreviewSpec { rows, note: "Starts the game", enter: "Launch", presets: Vec::new() }
        }
        A::CopyMediaFile(path) => PreviewSpec {
            rows: [file_rows(path), vec![("Action", "Copy file to clipboard".into())]].concat(),
            note: "Ready to paste anywhere",
            enter: "Copy",
            presets: media_presets(path),
        },
        A::ConvertMedia { path, format } => PreviewSpec {
            rows: [file_rows(path), vec![("Convert to", format_label(format).into())]].concat(),
            note: "The original file is kept",
            enter: "Convert",
            presets: media_presets(path),
        },
        A::ToggleDock => PreviewSpec {
            rows: vec![
                ("Hotkey", cfg.dock.hotkey.clone()),
                ("Enabled", on_off(cfg.dock.enabled).into()),
                (
                    "Position",
                    match cfg.dock.position {
                        DockPosition::Bottom => "Bottom",
                        DockPosition::Left => "Left",
                        DockPosition::Right => "Right",
                    }
                    .into(),
                ),
                ("Pinned", format!("{} apps", cfg.dock.pin_apps.len())),
            ],
            note: "Shows or hides the dock",
            enter: "Toggle",
            presets: vec![Preset { label: "Toggle Dock".into(), action: A::ToggleDock, current: false }],
        },
        _ => return None,
    };
    Some(spec)
}

/// Title, parameters, presets and thumbnail stacked directly on the panel.
fn draw_spec(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, r: Rect, item: &LauncherItem, spec: &PreviewSpec) {
    const ROW: f32 = 24.0;
    let (pal, t) = (c.pal, v.tokens);
    c.text(Rect::new(r.x, r.y, r.w, 26.0), &*item.title, Font::Title, pal.text, Align::Left);
    c.text(Rect::new(r.x, r.y + 28.0, r.w, 18.0), display_subtitle(item), Font::Small, pal.muted, Align::Left);
    let mut y = r.y + 56.0;

    for (label, value) in &spec.rows {
        let target = matches!(*label, "Set to" | "Convert to");
        c.text(Rect::new(r.x, y, 84.0, ROW), *label, Font::Small, pal.muted, Align::Left);
        let font = if target { Font::UiBold } else { Font::Small };
        c.text(Rect::new(r.x + 88.0, y, r.w - 88.0, ROW), &**value, font, pal.text, Align::Left);
        y += ROW;
    }
    y += 8.0;
    c.text(Rect::new(r.x, y, r.w, 20.0), spec.note, Font::Small, pal.muted, Align::Left);
    y += 32.0;

    let presets = &spec.presets[..spec.presets.len().min(MAX_PRESETS)];
    if !presets.is_empty() {
        c.text(Rect::new(r.x, y, 120.0, 16.0), "Quick apply", Font::Small, pal.muted, Align::Left);
        let keys = match presets.len() {
            1 => "Ctrl+1".into(),
            n => format!("Ctrl+1 – Ctrl+{n}"),
        };
        c.text(Rect::new(r.right() - 140.0, y, 140.0, 16.0), keys, Font::Tiny, pal.muted, Align::Right);
        y += 22.0;
        let gap = 4.0;
        let bw = (r.w - gap * (presets.len() - 1) as f32) / presets.len() as f32;
        for (i, p) in presets.iter().enumerate() {
            let br = Rect::new(r.x + i as f32 * (bw + gap), y, bw, 30.0);
            button(c, t, br, &p.label, Font::Small, pal.text, p.current, LaunchHit::Preset(p.action.clone()));
        }
        y += 30.0 + 12.0;
    }

    // Thumbnail in whatever room is left, aspect preserved and never upscaled.
    let thumb = media_path(&item.action).map(thumb_id);
    if let Some((id, bmp)) = thumb.and_then(|id| v.icons.get(&id).map(|b| (id, b))) {
        let (bw, bh) = (bmp.width as f32, bmp.height as f32);
        let scale = (r.w / bw).min((r.bottom() - y) / bh).min(1.0);
        if bh * scale >= 24.0 {
            let (dw, dh) = (bw * scale, bh * scale);
            let rect = Rect::new(r.x + (r.w - dw) * 0.5, y, dw, dh);
            c.push(Cmd::BitmapRounded { rect, radius: clamp_radius(t.pill_radius, rect), path: id });
        }
    }
}

/// Full text of a clipboard entry or snippet.
fn draw_text_detail(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, r: Rect, item: &LauncherItem) {
    let pal = c.pal;
    c.text(Rect::new(r.x, r.y, r.w, 22.0), &*item.title, Font::UiBold, pal.text, Align::Left);
    let text = match &item.action {
        LauncherAction::CopyText(text) => text.as_str(),
        _ => item.subtitle.as_str(),
    };
    let cols = (r.w / (v.measure)("0", Font::Mono).max(1.0)) as usize;
    render_wrapped_lines(c, Rect::new(r.x, r.y + 32.0, r.w, r.h - 32.0), text, cols.max(8), pal.muted);
}

fn render_wrapped_lines(c: &mut Canvas<LaunchHit>, r: Rect, text: &str, cols: usize, color: u32) {
    let mut y = r.y;
    for raw_line in text.lines() {
        let mut rest = raw_line;
        loop {
            if y + 18.0 > r.bottom() {
                return;
            }
            let end = rest.char_indices().nth(cols).map_or(rest.len(), |(i, _)| i);
            c.text(Rect::new(r.x, y, r.w, 18.0), &rest[..end], Font::Mono, color, Align::Left);
            y += 18.0;
            if end >= rest.len() {
                break;
            }
            rest = &rest[end..];
        }
    }
}

/// Title and body of the confirm scrim for `action`.
fn confirm_copy(item: &LauncherItem) -> (String, &'static str) {
    if is_focus_reset(&item.action) {
        return ("Reset the focus timer?".into(), "The current session ends and its progress is lost.");
    }
    match power_ui::of_launcher_action(&item.action) {
        Some(p) => (power_ui::confirm_title(p).to_string(), power_ui::confirm_body(p)),
        None => (format!("Confirm: {}", item.title), "This ends a running process or changes system state."),
    }
}

/// Explicit verb for the destructive confirm button.
fn confirm_verb(item: &LauncherItem) -> &'static str {
    if is_focus_reset(&item.action) {
        return "Reset timer";
    }
    if let Some(p) = power_ui::of_launcher_action(&item.action) {
        return match p {
            PowerAction::Shutdown => "Shut down",
            PowerAction::Restart => "Restart",
            PowerAction::SignOut => "Sign out",
            _ => "Confirm",
        };
    }
    match item.action {
        LauncherAction::KillProcess(_) => "End process",
        LauncherAction::RunDebloat => "Run",
        _ => "Confirm",
    }
}

fn draw_confirm_modal(c: &mut Canvas<LaunchHit>, t: &DesignTokens, item: &LauncherItem) {
    let pal = c.pal;
    // A click on anything but the two buttons must never count as confirmation.
    c.hits.clear();
    let scrim = ThemePalette::with_alpha(pal.panel_bg, 0xB8);
    let root = Rect::new(0.0, 0.0, WIDTH, HEIGHT);
    c.fill(root, clamp_radius(t.window_radius, root), scrim);
    let r = Rect::new((WIDTH - 380.0) * 0.5, (HEIGHT - 148.0) * 0.5, 380.0, 148.0);
    let bg = c.hi | 0xFF;
    surface(c, r, clamp_radius(t.corner_radius, r), bg, pal.border, 1.0);
    let w = r.w - 2.0 * M;
    let (title, body) = confirm_copy(item);
    c.text(Rect::new(r.x + M, r.y + 16.0, w, 26.0), title, Font::Title, pal.text, Align::Left);
    c.text(Rect::new(r.x + M, r.y + 46.0, w, 22.0), body, Font::Small, pal.muted, Align::Left);
    // Right-aligned intrinsic buttons: secondary Cancel on the left, explicit destructive verb on the right.
    let verb = confirm_verb(item);
    let run_w = (verb.chars().count() as f32 * 8.0 + 36.0).clamp(96.0, 168.0);
    let cancel_w = 88.0;
    let btn_y = r.bottom() - 48.0;
    let run = Rect::new(r.right() - M - run_w, btn_y, run_w, 32.0);
    let cancel = Rect::new(run.x - 8.0 - cancel_w, btn_y, cancel_w, 32.0);
    let run_bg = if c.hovered(&run) { mix(pal.crit | 0xFF, 0xFFFF_FFFF, 0.12) } else { pal.crit | 0xFF };
    let run_ink = if lw::contrast_ratio(t.on_accent, run_bg) >= 4.5 { t.on_accent } else { pal.text };
    c.fill(run, clamp_radius(t.pill_radius, run), run_bg);
    c.text(run, verb, Font::Ui, run_ink, Align::Center);
    c.hit(run, LaunchHit::ConfirmRun);
    button(c, t, cancel, "Cancel", Font::Ui, pal.text, false, LaunchHit::ConfirmCancel);
}

// ---------- Context menu model ----------

/// What a menu row does.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MenuCmd {
    Run { title: String, action: LauncherAction },
    Pin(String),
    Unpin(LauncherAction),
    DockAdd(String),
    DockRemove(String),
    /// Replaces the query.
    Query(String),
    Tray(TrayCommand),
    TrayExtra(TrayExtra),
    /// Native power action; destructive ones go through the confirm scrim.
    Power(PowerAction),
    LockPc,
    /// Forgets the dragged position and returns to the default spot.
    ResetPosition,
    /// "Windows Start…" escape hatch: Windows Start for one visit.
    WindowsStart,
    /// Window Picker: a per-window action on the `aether-wm` thread.
    Window(isize, aether_wm::WinAction),
    /// Command of the selected widget.
    Widget(WidgetMenuCmd),
    /// Restores the layout from before the last "Remove widget".
    WidgetUndo,
}

/// Menu rows plus the command behind each [`ActionId`].
#[derive(Debug, Default)]
struct MenuModel {
    entries: Vec<MenuEntry>,
    cmds: Vec<MenuCmd>,
}

impl MenuModel {
    fn push(&mut self, label: impl Into<String>, shortcut: Option<&str>, glyph: &str, danger: bool, cmd: MenuCmd) {
        self.entries.push(MenuEntry::Action {
            id: ActionId(self.cmds.len() as u32),
            label: label.into(),
            shortcut: shortcut.map(str::to_string),
            icon: glyph.chars().next(),
            danger,
            disabled: false,
        });
        self.cmds.push(cmd);
    }

    fn separator(&mut self) {
        if !matches!(self.entries.last(), None | Some(MenuEntry::Separator)) {
            self.entries.push(MenuEntry::Separator);
        }
    }

    fn run(&mut self, label: impl Into<String>, shortcut: Option<&str>, title: &str, action: LauncherAction) {
        let danger = needs_confirmation(&action);
        let glyph = action_glyph(&action);
        self.push(label, shortcut, glyph, danger, MenuCmd::Run { title: title.into(), action });
    }

    /// Pin or Unpin `action` (hidden when the grid is full or the item cannot be pinned).
    fn pin_row(&mut self, action: &LauncherAction, cfg: &Config) {
        if start_deck::is_pinned(cfg, action) {
            self.push("Unpin", None, "\u{E77A}", false, MenuCmd::Unpin(action.clone()));
        } else if let Some(key) = start_deck::pin_key(action).filter(|_| start_deck::pin_keys(cfg).len() < apps::MAX_PINS) {
            self.push("Pin", None, "\u{E718}", false, MenuCmd::Pin(key));
        }
    }

    fn trim(mut self) -> Self {
        if matches!(self.entries.last(), Some(MenuEntry::Separator)) {
            self.entries.pop();
        }
        self
    }

    /// Appends "Reset position" when the window has been moved (a row with no effect is hidden).
    fn with_reset_position(mut self, moved: bool) -> Self {
        if moved {
            self.separator();
            self.push("Reset position", None, "\u{E72C}", false, MenuCmd::ResetPosition);
        }
        self
    }

    /// Appends "Undo remove widget" while the removal can still be undone.
    fn with_widget_undo(mut self, available: bool) -> Self {
        if available {
            self.separator();
            self.push("Undo remove widget", Some("Ctrl+Z"), "\u{E7A7}", false, MenuCmd::WidgetUndo);
        }
        self
    }
}

/// App context menu: Open · Run as administrator · Pin · Dock · Open file location · Uninstall.
/// Rows with no effect on packaged (Store / MSIX) apps are hidden.
fn app_menu(title: &str, path: &str, cfg: &Config) -> MenuModel {
    let mut m = MenuModel::default();
    let win32 = !aether_launcher::is_packaged_target(path);
    let launch = LauncherAction::LaunchApp { path: path.into(), args: None };
    m.run("Open", Some("Enter"), title, launch.clone());
    if win32 {
        let admin = LauncherAction::LaunchAppAdmin { path: path.into() };
        m.run("Run as administrator", Some("Ctrl+Shift+Enter"), title, admin);
    }
    m.pin_row(&launch, cfg);
    if win32 {
        if cfg.dock.pin_apps.iter().any(|p| p.eq_ignore_ascii_case(path)) {
            m.push("Remove from Dock", None, "\u{E737}", false, MenuCmd::DockRemove(path.into()));
        } else {
            m.push("Add to Dock", None, "\u{E737}", false, MenuCmd::DockAdd(path.into()));
        }
        let manager = app::folder_opener_name(cfg);
        let label = if manager == "File Explorer" { "Open file location".to_string() } else { format!("Open in {manager}") };
        m.run(label, None, title, LauncherAction::RevealPath(path.into()));
    }
    m.separator();
    let uninstall = LauncherAction::OpenSystemSetting("ms-settings:appsfeatures".into());
    m.push("Uninstall", None, "\u{E74D}", false, MenuCmd::Run { title: title.into(), action: uninstall });
    m
}

/// Apps get [`app_menu`]; everything else: primary and secondary actions, pinning, then anything
/// destructive.
fn row_menu(item: &LauncherItem, cfg: &Config) -> MenuModel {
    if let LauncherAction::LaunchApp { path, args: None } = &item.action {
        return app_menu(&item.title, path, cfg);
    }
    let mut m = MenuModel::default();
    let mut danger = Vec::new();
    for (i, (label, action)) in actions_for(item, cfg).into_iter().enumerate() {
        if matches!(&action, LauncherAction::CopyText(t) if t.is_empty()) {
            continue;
        }
        let (label, shortcut) =
            if i == 0 { (primary_verb(&action).to_string(), Some("Enter")) } else { (label, None) };
        if needs_confirmation(&action) {
            danger.push((label, shortcut, action));
        } else {
            m.run(label, shortcut, &item.title, action);
        }
    }
    m.separator();
    m.pin_row(&item.action, cfg);
    if !danger.is_empty() {
        m.separator();
        for (label, shortcut, action) in danger {
            m.run(label, shortcut, &item.title, action);
        }
    }
    if let LauncherAction::FocusWindow(raw) = item.action {
        m.separator();
        for (label, glyph, a) in window_actions(app::is_game_window(raw)) {
            m.push(label, None, glyph, false, MenuCmd::Window(raw, a));
        }
    }
    m.trim()
}

/// Window Picker per-window actions. The experimental ones (opacity, borderless) are never
/// offered for a game window.
pub(crate) fn window_actions(game: bool) -> Vec<(&'static str, &'static str, aether_wm::WinAction)> {
    use aether_wm::WinAction as W;
    let mut v = vec![("Keep on top", "\u{E718}", W::ToggleTopmost), ("Center", "\u{E799}", W::Center)];
    if !game {
        v.push(("Translucent (experimental)", "\u{E790}", W::Opacity(217)));
        v.push(("Opaque", "\u{E790}", W::Opacity(255)));
        v.push(("Toggle borderless (experimental)", "\u{E740}", W::ToggleBorderless));
    }
    v
}

/// Two-letter code whose native label is `label`.
fn lang_code_of(label: &str) -> Option<String> {
    ('a'..='z')
        .flat_map(|a| ('a'..='z').map(move |b| [a, b].iter().collect::<String>()))
        .find(|alias| translate::lang_code(alias).is_some_and(|code| translate::lang_label(code) == label))
}

/// Query for the opposite direction, when both sides are known.
fn swapped_query(a: &LauncherAnswer) -> Option<String> {
    if a.pending {
        return None;
    }
    match a.kind {
        AnswerKind::Calculation => None,
        AnswerKind::Currency => Some(format!("{} {} to {}", a.source, a.result_label, a.source_label)),
        AnswerKind::Translation if a.result.is_empty() => None,
        AnswerKind::Translation => Some(format!("tr:{} {}", lang_code_of(&a.source_label)?, a.result)),
    }
}

fn answer_menu(item: &LauncherItem, a: &LauncherAnswer) -> MenuModel {
    let mut m = MenuModel::default();
    if let LauncherAction::CopyText(text) = &item.action {
        if !text.is_empty() && !a.pending {
            m.run("Copy result", Some("Enter"), &item.title, item.action.clone());
            let side = |value: &str, label: &str| match a.kind {
                AnswerKind::Currency => format!("{value} {label}"),
                _ => value.to_string(),
            };
            let pair = format!("{} = {}", side(&a.source, &a.source_label), side(&a.result, &a.result_label));
            m.run("Copy \"source = result\"", None, &item.title, LauncherAction::CopyText(pair));
        }
    }
    if let Some(query) = swapped_query(a) {
        m.separator();
        m.push("Swap", None, "\u{E8AB}", false, MenuCmd::Query(query));
    }
    m
}

/// The tray menu plus "Lock PC", for empty space.
fn shell_menu(cfg: &Config) -> MenuModel {
    let mut m = MenuModel::default();
    let entries = tray::build_menu_entries_for(cfg);
    let exit_group = entries.iter().rposition(|e| matches!(e, MenuEntry::Separator));
    for (i, entry) in entries.into_iter().enumerate() {
        if Some(i) == exit_group {
            m.push("Lock PC", Some("Win+L"), power_ui::glyph(PowerAction::Lock), false, MenuCmd::LockPc);
        }
        match entry {
            MenuEntry::Separator => m.separator(),
            MenuEntry::Action { id, label, shortcut, icon, danger, .. } => {
                let glyph = icon.map(String::from).unwrap_or_default();
                let id = id.0 as usize;
                // Opening the launcher (or App Menu) from itself would do nothing.
                let cmd = match (tray::command(id), tray::extra_command(id)) {
                    (Some(TrayCommand::Launcher), _) | (_, Some(TrayExtra::AppMenu)) => continue,
                    (Some(c), _) => MenuCmd::Tray(c),
                    (None, Some(x)) => MenuCmd::TrayExtra(x),
                    (None, None) => continue,
                };
                m.push(label, shortcut.as_deref(), &glyph, danger, cmd);
            }
        }
    }
    m
}

// ---------- Window Creation, Visibility, Search & Execution ----------

pub fn create() -> windows::core::Result<HWND> {
    let hwnd = app::create_window(
        w!("AetherShellLauncher"),
        w!("AetherShell Launcher"),
        WS_EX_LAYERED | WS_EX_TOOLWINDOW,
        Some(wndproc),
    )?;
    // Per-pixel alpha popup: the scene draws its own corners.
    d2d::apply_dwm_style(hwnd, false);
    power_ui::install_backend();
    Ok(hwnd)
}

/// Feeds the auto-hide policy; the foreground is classified before anything is borrowed.
fn signal(s: Signal) -> Option<Verdict> {
    // SAFETY: foreground query.
    let fg = app::fg_class(unsafe { GetForegroundWindow() }, app::windows().launcher);
    with_app(|a| a.launcher.policy.0.on(s, fg, Instant::now()))
}

/// Opens the launcher on `mode` (switching in place when the other mode is showing).
pub fn open_mode(mode: LauncherMode) {
    let state = with_app(|a| (a.launcher.visible, a.launcher.mode));
    match state.map(|(visible, current)| toggle_step(visible, current, mode)) {
        Some(ToggleStep::SameMode) => {
            claim_focus(app::windows().launcher);
        }
        Some(ToggleStep::Switch) => switch_mode(mode),
        _ => show_mode(mode, ""),
    }
}

/// Mode hotkey: hidden opens, the other mode switches in place, the same mode hides (or takes
/// the focus back when locked and blurred).
pub fn toggle_mode(mode: LauncherMode) {
    let Some((visible, current)) = with_app(|a| (a.launcher.visible, a.launcher.mode)) else { return };
    match toggle_step(visible, current, mode) {
        ToggleStep::Open => show_mode(mode, ""),
        ToggleStep::Switch => switch_mode(mode),
        ToggleStep::SameMode => match signal(Signal::HotkeyToggle) {
            Some(Verdict::Focus) => {
                claim_focus(app::windows().launcher);
            }
            Some(_) => hide(),
            None => {}
        },
    }
}

/// Launcher hotkey, tray click, hot corner: Spotlight.
pub fn toggle() {
    toggle_mode(LauncherMode::Spotlight);
}

/// One row of the Win+W picker, snapshotted when the picker opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerWindow {
    pub hwnd: isize,
    pub title: String,
    /// App name (exe stem), never a path.
    pub app: String,
}

/// Win+W: every top-level app window, most recently used first (the Dock's MRU), focused with
/// Enter or a click. No `VK_TAB` anywhere: the chord router posts `ShellChord::WindowPicker`.
pub fn open_windows_picker() {
    let windows = snapshot_windows();
    with_app(|a| a.launcher.picker = windows);
    if with_app(|a| a.launcher.visible && a.launcher.mode == LauncherMode::Windows) == Some(true) {
        // Same chord while showing: a fresh list, kept open.
        run_search();
        paint();
        claim_focus(app::windows().launcher);
        return;
    }
    open_mode(LauncherMode::Windows);
}

fn snapshot_windows() -> Vec<PickerWindow> {
    let mut wins = aether_system::windows_ctl::top_level_windows();
    crate::dock::window::sort_by_mru(&mut wins);
    wins.into_iter()
        .filter(|w| !w.title.trim().is_empty())
        .map(|w| PickerWindow { hwnd: w.hwnd, app: crate::dock::window::app_name_of(w.pid), title: w.title })
        .collect()
}

/// Picker rows matching `query` (case-insensitive, title or app name), in MRU order.
pub fn window_items(windows: &[PickerWindow], query: &str) -> Vec<LauncherItem> {
    let q = query.trim().to_lowercase();
    windows
        .iter()
        .filter(|w| q.is_empty() || w.title.to_lowercase().contains(&q) || w.app.to_lowercase().contains(&q))
        .enumerate()
        .map(|(i, w)| LauncherItem {
            title: w.title.trim().to_string(),
            subtitle: w.app.clone(),
            category: LauncherCategory::WindowAction,
            score: 10_000 - i.min(10_000) as i32,
            action: LauncherAction::FocusWindow(w.hwnd),
        })
        .collect()
}

/// Brings the picked window forward: it becomes the window the launcher yields focus to.
fn focus_window(raw: isize) {
    let target = HWND(raw as *mut _);
    // SAFETY: liveness / show-state queries of a user window; restoring while we still hold the
    // foreground (a minimized window must come back before it can take the focus).
    let alive = unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow, SW_RESTORE};
        let alive = IsWindow(Some(target)).as_bool();
        if alive && IsIconic(target).as_bool() {
            let _ = ShowWindow(target, SW_RESTORE);
        }
        alive
    };
    if !alive {
        // Closed since the picker opened: refresh the list instead.
        open_windows_picker();
        return;
    }
    with_app(|a| a.launcher.previous = target);
    hide();
    crate::dock::window::activate_window(raw);
}

fn take_focus(hwnd: HWND) {
    // SAFETY: own visible window.
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

/// One `HOOK_TAG`-tagged press of an unassigned key: Windows grants the foreground to the process
/// that received the last input. The Win-key hook ignores tagged input.
fn focus_nudge() {
    let vk = VIRTUAL_KEY(crate::win_key::selected_mask_vk());
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: crate::win_key::HOOK_TAG },
        },
    };
    // SAFETY: two fully initialised INPUT structs.
    unsafe {
        SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32);
    }
}

/// Takes the foreground and verifies it; one tagged nudge and retry when Windows refuses.
fn claim_focus(hwnd: HWND) -> bool {
    // SAFETY: foreground queries.
    let foreground = || unsafe { GetForegroundWindow() } == hwnd;
    take_focus(hwnd);
    if foreground() {
        return true;
    }
    focus_nudge();
    take_focus(hwnd);
    foreground()
}

/// Caret blink on the pausable timer registry: it stops while the session is locked or every
/// display is off, and each blink commits only the caret's dirty rect.
fn start_caret(hwnd: HWND) {
    crate::frame::arm_timer(hwnd, TIMER_CARET, CARET_BLINK_MS, None);
}

/// Starts paced frames for `hwnd` (no-op while subscribed).
fn kick(l: &mut Launcher, hwnd: HWND) {
    if l.frames.is_none() && !hwnd.0.is_null() {
        l.frames = Some(pacer::subscribe(hwnd, RateCap::Monitor));
    }
}

fn shadow_radius(tokens: &DesignTokens, dpi: u32) -> i32 {
    (tokens.window_radius * dpi.max(96) as f32 / 96.0).round() as i32
}

/// Physical padding (px) around the `720×560` launcher card for the baked single-HWND shadow.
fn shadow_margin_px(dpi: u32) -> i32 {
    baked_margin_px(dpi.max(96))
}

/// Toggles `WS_EX_TRANSPARENT` on the launcher HWND so clicks pass through while fading out.
fn set_click_through(hwnd: HWND, on: bool) {
    if hwnd.0.is_null() {
        return;
    }
    // SAFETY: toggling extended style on our own launcher window.
    unsafe {
        let cur = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_TRANSPARENT.0 as i32;
        let next = if on { cur | flag } else { cur & !flag };
        if next != cur {
            SetWindowLongW(hwnd, GWL_EXSTYLE, next);
        }
    }
}

/// Stops every timer owned by the launcher window.
fn stop_all_timers(hwnd: HWND) {
    crate::frame::disarm_timer(hwnd, TIMER_CARET);
    crate::frame::disarm_timer(hwnd, TIMER_FLING);
    crate::frame::disarm_timer(hwnd, TIMER_WIDGET);
    app::stop_timer(hwnd, TIMER_DISMISS);
}

/// Spotlight with `prefix` typed (`CLIP_PREFIX` opens Clipboard).
pub fn show(prefix: &str) {
    if with_app(|a| a.launcher.visible && a.launcher.mode != LauncherMode::Spotlight) == Some(true) {
        switch_mode(LauncherMode::Spotlight);
        if !prefix.is_empty() {
            set_query(prefix);
        }
        return;
    }
    show_mode(LauncherMode::Spotlight, prefix);
}

/// Copies the engine's app catalog (never blocks on a busy engine).
fn refresh_catalog() {
    let catalog = app::shared()
        .catalog_snapshot()
        .map(|c| (*c).clone())
        .or_else(|| app::shared().engine.try_lock().and_then(|g| g.as_ref().map(|e| e.catalog())));
    if let Some(catalog) = catalog {
        with_app(|a| {
            let l = &mut a.launcher;
            l.az_layout = all_apps::layout(&catalog.apps);
            l.az_sel = l.az_sel.min(catalog.apps.len().saturating_sub(1));
            l.catalog = Some(catalog);
            l.inputs_gen += 1;
        });
    }
}

/// Stale-on-open: rescans installed apps off the UI thread when the Start Menu changed or the
/// index is over a minute old; `WM_APP_ENGINE` refreshes the catalog afterwards.
fn rescan_if_stale() {
    let shared = app::shared().clone();
    let _ = std::thread::Builder::new().name("aether-app-rescan".into()).stack_size(512 * 1024).spawn(move || {
        let stale = shared.engine.lock().as_ref().is_some_and(|e| e.needs_rescan(Instant::now()));
        if stale {
            let cat = {
                let mut g = shared.engine.lock();
                g.as_mut().map(|e| {
                    e.refresh_apps();
                    e.catalog()
                })
            };
            if let Some(cat) = cat {
                shared.publish_catalog(cat);
            }
            shared.post(WM_APP_ENGINE);
        }
    });
}

fn show_mode(mode: LauncherMode, prefix: &str) {
    let mon = appbar::under_cursor().unwrap_or_default();
    // SAFETY: foreground window query before activating our popup.
    let foreground = unsafe { GetForegroundWindow() };
    let w_all = app::windows();
    let hwnd = w_all.launcher;
    let is_own = [w_all.bar, hwnd, w_all.overlay].contains(&foreground)
        || app::fg_class(foreground, hwnd).class == FgClass::OwnMenu;
    let animate = app::animations();
    let phys_w = appbar::scale_px(WIDTH, mon.dpi);
    let phys_h = appbar::scale_px(HEIGHT, mon.dpi);
    let saved = WindowState::load().launcher;
    let (rx, ry) = rest_for(&mon, (phys_w, phys_h), saved.as_ref());

    refresh_catalog();
    rescan_if_stale();
    with_app(|a| {
        let l = &mut a.launcher;
        if l.menu.is_open() {
            l.menu.dismiss();
        }
        l.policy.0.on(Signal::Shown, Fg::SELF, Instant::now());
        l.icons.set_notify(hwnd.0 as isize, WM_APP_LAUNCHER_ICONS);
        if !is_own && !foreground.0.is_null() {
            l.previous = foreground;
        }
        l.monitor = mon.clone();
        l.rest = (rx, ry);
        l.saved_pos = saved;
        l.move_drag = None;
        l.pending_click = None;
        l.pin_press = None;
        l.pin_drag = None;
        l.set_animate(animate);
        l.mode = mode;
        l.tab = AppsTab::AllApps;
        l.visible = true;
        l.mouse = None;
        l.clip_mode = prefix == CLIP_PREFIX;
        l.input.set(if l.clip_mode { "" } else { prefix });
        l.reset_selection();
        l.shown_view = None;
        l.release_widgets();
        l.reset_deck();
        l.grid_sel = 0;
        l.az_sel = 0;
        l.scroll_x = 0.0;
        l.confirm = None;
        l.live_for = None;
        l.fade_old.clear();
        l.seg_pill.clear();
        l.tile_fx = apps::TileFx::default();
        l.set_animate(animate);
        l.fling.reset();
        l.diff.invalidate();
        l.note_edit();
        l.reveal.show();
        if animate {
            kick(l, hwnd);
        }
    });

    set_click_through(hwnd, false);
    run_search();
    widgets::refresh_media_on_open();
    let offset = with_app(|a| a.launcher.reveal.offset(RISE_DIP)).unwrap_or(0.0);
    let top = ry + appbar::scale_px(offset, mon.dpi);
    let mp = shadow_margin_px(mon.dpi);
    paint();
    // SAFETY: own layered popup window positioned on cursor monitor.
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), rx - mp, top - mp, phys_w + 2 * mp, phys_h + 2 * mp, SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
    }
    if !claim_focus(hwnd) {
        hide();
        app::set_bar_toast(FOCUS_REFUSED.into(), false);
        return;
    }
    start_caret(hwnd);
    app::invalidate(app::windows().bar);
}

/// Switches a visible launcher to `mode` in place: the body fades through, the window stays.
fn switch_mode(mode: LauncherMode) {
    let hwnd = app::windows().launcher;
    with_app(|a| {
        let l = &mut a.launcher;
        if l.menu.is_open() {
            l.menu.dismiss();
        }
        l.mode = mode;
        l.tab = AppsTab::AllApps;
        l.fade_old = std::mem::take(&mut l.last_body);
        l.fade.start();
        l.input.set("");
        l.clip_mode = false;
        l.reset_selection();
        l.reset_deck();
        l.grid_sel = 0;
        l.az_sel = 0;
        l.pending_click = None;
        l.pin_press = None;
        l.pin_drag = None;
        l.scroll_x = 0.0;
        l.confirm = None;
        l.note_edit();
        if l.fade.is_moving() {
            kick(l, hwnd);
        }
    });
    run_search();
    widgets::refresh_media_on_open();
    paint();
    claim_focus(hwnd);
}

/// "Windows Start…": resumes a frozen Start, lets it past the Win-key bounce-back for 10 s and
/// opens it with a tagged Ctrl+Esc. Start is frozen again once it loses the foreground.
fn open_windows_start() {
    crate::shell_guard::open_start_hatch();
    crate::win_key::allow_windows_start(Duration::from_secs(10));
    crate::win_key::send_tagged_ctrl_esc();
}

pub fn hide() {
    let hwnd = app::windows().launcher;
    let previous = with_app(|a| {
        let l = &mut a.launcher;
        // First, so the menu hands the foreground back before it is passed on.
        if l.menu.is_open() {
            l.menu.dismiss();
        }
        l.menu_cmds.clear();
        l.policy.0.on(Signal::Hidden, Fg::SELF, Instant::now());
        l.caret_on = false;
        l.dragging_text = false;
        l.move_drag = None;
        l.pending_click = None;
        l.pin_press = None;
        l.pin_drag = None;
        l.mouse = None;
        l.fade_old.clear();
        l.sync_widget_tick(hwnd, false);
        // Keep `input`, `items`, `confirm`, and `widget_data` intact until `conceal(hwnd)` so the
        // closing fade stays visually frozen and never flashes an empty shell mid-fade.
        std::mem::replace(&mut l.visible, false).then_some(l.previous)
    });
    let Some(previous) = previous.flatten() else { return };
    stop_all_timers(hwnd);
    set_click_through(hwnd, true);
    let animate = app::yield_focus(hwnd, previous) && app::animations();
    with_app(|a| {
        let l = &mut a.launcher;
        l.reveal.set_animate(animate);
        l.reveal.hide();
        if animate {
            kick(l, hwnd);
        }
    });
    if !animate {
        conceal(hwnd);
    }
    app::invalidate(app::windows().bar);
}

/// Immediately hides and tears down the launcher without an exit fade (used for screen capture,
/// display reconfiguration, or when already mid-fade).
pub fn hide_now() {
    let hwnd = app::windows().launcher;
    let state = with_app(|a| {
        let l = &mut a.launcher;
        if !l.visible && l.reveal.is_hidden() {
            return None;
        }
        if l.menu.is_open() {
            l.menu.dismiss();
        }
        l.menu_cmds.clear();
        l.policy.0.on(Signal::Hidden, Fg::SELF, Instant::now());
        l.visible = false;
        l.sync_widget_tick(hwnd, false);
        Some(l.previous)
    })
    .flatten();
    if let Some(previous) = state {
        let _ = app::yield_focus(hwnd, previous);
        conceal(hwnd);
        app::invalidate(app::windows().bar);
    }
}

/// Hides after running something, or clears the query and stays when locked.
fn leave() {
    if with_app(|a| a.launcher.visible && a.launcher.policy.0.locked) == Some(true) {
        with_app(|a| {
            a.launcher.input.set("");
            a.launcher.clip_mode = false;
            a.launcher.confirm = None;
            a.launcher.note_edit();
        });
        after_edit();
    } else {
        hide();
    }
}

/// Lens and Color Pick need the screen immediately with zero fading ghost.
pub fn hide_exclusive() {
    if with_app(|a| a.launcher.visible || !a.launcher.reveal.is_hidden()) == Some(true) {
        signal(Signal::RunExclusive);
        hide_now();
    }
}

fn leave_exclusive() {
    signal(Signal::RunExclusive);
    hide_now();
}

fn toggle_lock() {
    if signal(Signal::LockToggled) == Some(Verdict::Hide) {
        hide();
    } else {
        paint();
    }
}

fn conceal(hwnd: HWND) {
    stop_all_timers(hwnd);
    set_click_through(hwnd, false);
    // SAFETY: releases COM/GDI backing surface when hidden.
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    with_app(|a| {
        let l = &mut a.launcher;
        l.visible = false;
        l.frames = None;
        l.reveal.snap(false);
        l.layered.reset();
        l.diff.invalidate();
        l.caret_on = false;
        l.dragging_text = false;
        l.move_drag = None;
        l.pending_click = None;
        l.pin_press = None;
        l.pin_drag = None;
        l.mouse = None;
        l.confirm = None;
        l.input.set("");
        l.clip_mode = false;
        l.fade_old.clear();
        l.release_widgets();
        l.widget_tick = false;
    });
}

thread_local! {
    /// Consecutive dismisses seen without any foreground window.
    static NULL_FOREGROUND: Cell<u8> = const { Cell::new(0) };
}

/// Decides a posted blur. Undecidable states (no foreground yet, state borrowed) are retried, never
/// dropped.
fn on_dismiss(hwnd: HWND) {
    app::stop_timer(hwnd, TIMER_DISMISS);
    // SAFETY: foreground query.
    let fg = unsafe { GetForegroundWindow() };
    let tries = if fg.0.is_null() { NULL_FOREGROUND.get() + 1 } else { 0 };
    let undecided = tries > 0 && tries < DISMISS_TRIES;
    NULL_FOREGROUND.set(if undecided { tries } else { 0 });
    let class = app::fg_class(fg, hwnd);
    let verdict = with_app(|a| {
        let l = &mut a.launcher;
        if !l.visible {
            return Some(Verdict::Stay);
        }
        // Another surface's menu (tray, hub) closes without telling us, so look again.
        let foreign_menu = class.class == FgClass::OwnMenu && !l.policy.0.menu_open && !l.policy.0.locked;
        // Being dragged is never a blur (same rule as an OLE drag); decide once it is dropped.
        if undecided || foreign_menu || l.moving() {
            return None;
        }
        Some(l.policy.0.on(Signal::Deactivated, class, Instant::now()))
    })
    .flatten();
    match verdict {
        // SAFETY: own window; re-arming replaces the pending timer.
        None => unsafe {
            SetTimer(Some(hwnd), TIMER_DISMISS, DISMISS_RETRY_MS, None);
        },
        Some(Verdict::Hide) => hide(),
        // Staying without the keyboard: no caret.
        Some(_) if class.class != FgClass::SelfWindow => {
            app::stop_timer(hwnd, TIMER_CARET);
            if with_app(|a| std::mem::take(&mut a.launcher.caret_on) && a.launcher.visible) == Some(true) {
                paint();
            }
        }
        Some(_) => {}
    }
}

pub fn run_search() {
    // The window picker filters its snapshot locally: no engine round trip, no stale results.
    let picked = with_app(|a| {
        let l = &mut a.launcher;
        if l.mode != LauncherMode::Windows {
            return false;
        }
        l.blank = false;
        l.generation = u64::MAX;
        let items = window_items(&l.picker, l.input.text());
        l.apply_results(items, None, false);
        true
    });
    if picked == Some(true) {
        return;
    }
    let query = with_app(|a| {
        let l = &mut a.launcher;
        l.blank = is_idle(l.input.text(), l.clip_mode);
        l.fresh = false;
        let raw = l.input.text().to_string();
        if l.clip_mode && !raw.trim_start().starts_with(">clip") {
            format!("{CLIP_PREFIX}{raw}")
        } else {
            raw
        }
    })
    .unwrap_or_default();
    let gen = app::shared().search(query);
    with_app(|a| {
        a.launcher.generation = gen;
        a.launcher.selected = 0;
    });
}

/// Re-runs the search after the query changed.
fn after_edit() {
    with_app(|a| {
        a.launcher.reset_deck();
        a.launcher.reset_selection();
    });
    run_search();
    paint();
}

/// Replaces the query (mode discovery commands, Swap); `CLIP_PREFIX` enters Clipboard mode.
fn set_query(query: &str) {
    with_app(|a| {
        let l = &mut a.launcher;
        l.clip_mode = query == CLIP_PREFIX;
        l.input.set(if l.clip_mode { "" } else { query });
        l.scroll_x = 0.0;
        l.note_edit();
    });
    after_edit();
}

pub fn search_ready() {
    let Some(res) = app::shared().search_results.lock().take() else { return };
    let updated = with_app(|a| {
        let l = &mut a.launcher;
        if l.generation != res.generation {
            return false;
        }
        if let Some(items) = res.items {
            if l.blank {
                l.home = items.clone();
                l.inputs_gen += 1;
            }
            l.apply_results(items, res.answer, res.patch);
        }
        l.visible
    });
    if updated == Some(true) {
        paint();
    }
}

/// Opens `model` at a physical screen point.
fn open_menu(model: MenuModel, anchor: (f32, f32), keyboard: bool) {
    if model.cmds.is_empty() {
        return;
    }
    let hwnd = app::windows().launcher;
    let tokens = app::tokens();
    with_app(|a| {
        let l = &mut a.launcher;
        let work = l.monitor.work;
        let area = UiRect::new(
            work.left as f32,
            work.top as f32,
            (work.right - work.left) as f32,
            (work.bottom - work.top) as f32,
        );
        let mut state = MenuState::new(model.entries, anchor, area, l.monitor.dpi.max(96));
        if keyboard {
            state.move_next();
        }
        l.menu_cmds = model.cmds;
        l.menu.set_notify(hwnd, WM_APP_LAUNCHER_MENU);
        l.policy.0.on(Signal::MenuOpened, Fg::SELF, Instant::now());
        let _ = l.menu.show(a.gfx.ui(), &tokens, state);
        if !l.menu.is_open() {
            l.policy.0.on(Signal::MenuClosed, Fg::SELF, Instant::now());
        }
    });
}

/// Opens `model` at the pointer.
fn open_menu_at_cursor(model: MenuModel) {
    let pt = cursor_pos();
    open_menu(model, (pt.x as f32, pt.y as f32), false);
}

/// Menu and anchor rect (window DIPs) of the highlighted entry, answer or row.
fn current_menu(cfg: &Config) -> Option<(MenuModel, Rect)> {
    with_app(|a| {
        if let Some(menu) = widgets::selected_menu(&mut a.launcher, cfg) {
            return Some(menu);
        }
        let l = &a.launcher;
        let item = l.current(cfg)?;
        let rect = match l.view() {
            View::Deck => {
                let (entries, row) = l.deck(cfg);
                deck_rect(&entries, l.idle_selected, row.as_ref())
            }
            View::Pinned => apps::grid_rect(l.grid_sel, apps::pins(cfg, l.catalog.as_ref()).len()),
            View::AllApps => {
                let list = all_apps::list_rect();
                let cell = l.az_layout.cell_rect(l.az_sel).unwrap_or(Rect::new(list.x, 0.0, list.w, all_apps::CELL_H));
                let y = (list.y + cell.y - l.scroll.offset()).clamp(list.y, list.bottom() - cell.h);
                Rect::new(cell.x, y, cell.w, cell.h)
            }
            View::Results => {
                if let Some(answer) = l.answer.as_ref().filter(|_| l.selected == 0) {
                    return Some((answer_menu(&item, answer), answer_rect(answer.kind)));
                }
                let list = results_rect(l.answer.as_ref(), false);
                let top = spotlight::layout(&l.items, base_of(l.answer.as_ref())).row_top(l.selected).unwrap_or(0.0);
                let y = (list.y + top - l.scroll.offset()).clamp(list.y, list.bottom() - ROW_H);
                Rect::new(list.x, y, list.w, ROW_H)
            }
        };
        Some((row_menu(&item, cfg), rect))
    })
    .flatten()
}

/// Ctrl+K / Menu / Shift+F10: the menu hangs below the highlighted item (or the search bar).
fn open_actions() {
    let cfg = app::config();
    let Some((rest, scale, moved, undo)) = with_app(|a| {
        let l = &a.launcher;
        (l.rest, l.monitor.scale(), l.saved_pos.is_some(), l.pending_undo(&cfg).is_some())
    }) else {
        return;
    };
    let (model, r) = current_menu(&cfg)
        .unwrap_or_else(|| (MenuModel::default(), Rect::new(ROW_INSET, 0.0, WIDTH - 2.0 * ROW_INSET, SEARCH_H)));
    let x = rest.0 as f32 + (r.x + ROW_TEXT_X.min(r.w * 0.5)) * scale;
    let y = rest.1 as f32 + r.bottom() * scale;
    open_menu(model.with_widget_undo(undo).with_reset_position(moved), (x, y), true);
}

/// Forgets the remembered position and returns to the default spot on the current monitor.
fn reset_position() {
    let mut state = WindowState::load();
    if state.launcher.take().is_some() {
        let _ = state.save();
    }
    let hwnd = app::windows().launcher;
    let tokens = app::tokens();
    with_app(|a| {
        let l = &mut a.launcher;
        l.saved_pos = None;
        let dpi = l.monitor.dpi.max(96);
        let size = (appbar::scale_px(WIDTH, dpi), appbar::scale_px(HEIGHT, dpi));
        l.rest = rest_for(&l.monitor, size, None);
        place_cached(l, hwnd, &tokens);
    });
}

/// Moves the last frame to `rest` (plus the reveal offset) without redrawing; the baked shadow
/// moves atomically inside the single layered HWND.
fn place_cached(l: &mut Launcher, hwnd: HWND, _tokens: &DesignTokens) {
    let dpi = l.monitor.dpi.max(96);
    let mp = shadow_margin_px(dpi);
    let (left, top) = (l.rest.0 - mp, l.rest.1 + appbar::scale_px(l.reveal.offset(RISE_DIP), dpi) - mp);
    let alpha = l.reveal.alpha();
    let _ = l.layered.transform(hwnd, Some((left, top)), alpha);
}

/// Physical window rect at rest (the same for both modes).
fn rest_rect(l: &Launcher) -> RECT {
    let dpi = l.monitor.dpi.max(96);
    let (w, h) = (appbar::scale_px(WIDTH, dpi), appbar::scale_px(HEIGHT, dpi));
    RECT { left: l.rest.0, top: l.rest.1, right: l.rest.0 + w, bottom: l.rest.1 + h }
}

fn cursor_pos() -> POINT {
    let mut pt = POINT::default();
    // SAFETY: local POINT out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    pt
}

/// Feeds `cursor` to an armed window move. Once past the threshold the press is a move: its
/// deferred click and tile press are dropped and `rest` follows the window.
fn move_step(l: &mut Launcher, cursor: POINT, clamp: impl FnOnce(RECT) -> RECT) -> Option<MoveStep> {
    let step = l.move_drag.as_mut()?.update_with(cursor, clamp);
    if let MoveStep::Moved(r) = step {
        l.pending_click = None;
        l.tile_fx.press.release_all();
        l.rest = (r.left, r.top);
    }
    Some(step)
}

/// Follows the pointer while a window move is armed; `true` when the gesture is a move.
fn drag_window(hwnd: HWND) -> bool {
    let tokens = app::tokens();
    let cursor = cursor_pos();
    let moved = with_app(|a| {
        let l = &mut a.launcher;
        match move_step(l, cursor, window_move::clamp)? {
            MoveStep::Pending => Some(false),
            MoveStep::Moved(_) => {
                if l.tile_fx.is_moving() {
                    kick(l, hwnd);
                }
                place_cached(l, hwnd, &tokens);
                Some(true)
            }
        }
    })
    .flatten();
    if moved == Some(true) {
        // SAFETY: stock cursor; shown only while actually moving.
        unsafe {
            if let Ok(c) = LoadCursorW(None, IDC_SIZEALL) {
                SetCursor(Some(c));
            }
        }
    }
    moved.is_some()
}

/// Ends a window move; a real move is remembered and the window adopts its new monitor's DPI.
fn end_drag() -> bool {
    let Some((moved, rect)) = with_app(|a| {
        let l = &mut a.launcher;
        let drag = l.move_drag.take()?;
        Some((drag.is_moving(), rest_rect(l)))
    })
    .flatten() else {
        return false;
    };
    if !moved {
        return false;
    }
    let monitors = appbar::enumerate();
    let pos = SavedPos::capture(rect, &monitors);
    let mut state = WindowState::load();
    state.launcher = pos.clone();
    let _ = state.save();
    let (cx, cy) = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
    let host = monitors.into_iter().find(|m| {
        let r = m.rect;
        cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom
    });
    let redraw = with_app(|a| {
        let l = &mut a.launcher;
        l.saved_pos = pos;
        match host {
            Some(m) if m.dpi != l.monitor.dpi => {
                l.monitor = m;
                true
            }
            Some(m) => {
                l.monitor = m;
                false
            }
            None => false,
        }
    });
    if redraw == Some(true) {
        paint();
    }
    true
}

/// Pumps the launcher's context menu and runs the chosen command with nothing borrowed.
pub fn pump_menu() {
    let hwnd = app::windows().launcher;
    let tokens = app::tokens();
    let pumped = with_app(|a| {
        let l = &mut a.launcher;
        let cmd = match l.menu.pump(a.gfx.ui(), &tokens) {
            Some(MenuOutcome::Activated(id)) => l.menu_cmds.get(id.0 as usize).cloned(),
            _ => None,
        };
        let closed = l.policy.0.menu_open && !l.menu.is_open();
        if closed {
            l.menu_cmds.clear();
        }
        (cmd, closed)
    });
    let Some((cmd, closed)) = pumped else {
        // State is borrowed: try again later, queued menu input must not strand.
        app::post(hwnd, WM_APP_LAUNCHER_MENU);
        return;
    };
    if !closed {
        return;
    }
    // SAFETY: foreground query.
    let fg = unsafe { GetForegroundWindow() };
    let verdict = if fg.0.is_null() {
        // Focus is in transit; the posted dismiss decides.
        app::post(hwnd, WM_APP_DISMISS);
        with_app(|a| a.launcher.policy.0.on(Signal::MenuClosed, Fg::SELF, Instant::now()))
    } else {
        signal(Signal::MenuClosed)
    };
    if let Some(cmd) = cmd {
        run_menu_cmd(cmd);
    }
    if verdict == Some(Verdict::Hide) {
        hide();
    }
}

fn run_menu_cmd(cmd: MenuCmd) {
    match cmd {
        MenuCmd::Run { title, action } => request(&title, action),
        MenuCmd::Pin(key) => {
            app::edit_config(|c| {
                if !start_deck::pin_keys(c).iter().any(|p| p.eq_ignore_ascii_case(&key)) {
                    c.app_menu.pinned.push(start_deck::key_ref(&key));
                }
            });
            paint();
        }
        MenuCmd::Unpin(action) => {
            app::edit_config(|c| c.app_menu.pinned = start_deck::without_pin(c, &action));
            paint();
        }
        MenuCmd::DockAdd(path) => {
            app::edit_config(|c| {
                if !c.dock.pin_apps.iter().any(|p| p.eq_ignore_ascii_case(&path)) {
                    c.dock.pin_apps.push(path);
                }
            });
            crate::dock::refresh_config();
        }
        MenuCmd::DockRemove(path) => {
            app::edit_config(|c| c.dock.pin_apps.retain(|p| !p.eq_ignore_ascii_case(&path)));
            crate::dock::refresh_config();
        }
        MenuCmd::Query(query) => set_query(&query),
        MenuCmd::Power(p) => match power_ui::gate(p) {
            power_ui::Gate::Run => {
                leave();
                power_ui::run(p);
            }
            power_ui::Gate::Confirm => request(power_ui::label(p), power_ui::launcher_action(p)),
        },
        MenuCmd::LockPc => {
            leave();
            power_ui::run(PowerAction::Lock);
        }
        MenuCmd::ResetPosition => reset_position(),
        MenuCmd::WindowsStart => {
            leave();
            open_windows_start();
        }
        MenuCmd::Window(raw, action) => {
            leave();
            app::wm_window_action(raw, action);
        }
        MenuCmd::Widget(cmd) => widgets::run_menu(cmd),
        MenuCmd::WidgetUndo => {
            widgets::undo_remove();
        }
        MenuCmd::TrayExtra(x) => {
            leave();
            tray::run_extra(x);
        }
        MenuCmd::Tray(cmd) => {
            match cmd {
                TrayCommand::Lens | TrayCommand::ColorPick => leave_exclusive(),
                TrayCommand::Settings
                | TrayCommand::Hub(_)
                | TrayCommand::Dock
                | TrayCommand::OpenConfig
                | TrayCommand::DebloatFolder => leave(),
                _ => {}
            }
            app::tray_command(cmd);
        }
    }
}

/// Moves finished icon loads into the cache and repaints.
pub fn drain_icons() {
    match with_app(|a| (a.launcher.icons.drain(), a.launcher.visible)) {
        Some((true, true)) => paint(),
        Some(_) => {}
        // The store posts once per drain cycle, so a skipped drain would silence it.
        None => app::post(app::windows().launcher, WM_APP_LAUNCHER_ICONS),
    }
}

pub fn launched() {
    let Some(res) = app::shared().launched.lock().take() else { return };
    let (msg, ok) = match res {
        Ok(m) => (m, true),
        Err(e) => (e, false),
    };
    if with_app(|a| a.launcher.visible) == Some(true) {
        with_app(|a| {
            // Whatever ran may have changed the previewed OS value.
            a.launcher.live_for = None;
            a.launcher.toast = Some(Toast::new(if ok { Ok(msg.clone()) } else { Err(msg.clone()) }));
        });
        paint();
    } else if !msg.is_empty() {
        app::set_bar_toast(msg, ok);
    }
}

/// The engine re-indexed (or a rescan finished): new catalog, fresh results.
pub fn engine_updated() {
    refresh_catalog();
    if with_app(|a| a.launcher.visible) == Some(true) {
        run_search();
        paint();
    }
}

/// Re-reads the previewed OS value when the selection moves to another control.
fn refresh_live() {
    let stale = with_app(|a| {
        let l = &a.launcher;
        let selected = l.items.get(l.selected).filter(|_| l.view() == View::Results).map(|i| &i.action);
        (l.visible && selected != l.live_for.as_ref()).then(|| selected.cloned())
    })
    .flatten();
    if let Some(action) = stale {
        let live = action.as_ref().map(read_live).unwrap_or_default();
        with_app(|a| {
            a.launcher.live = live;
            a.launcher.live_for = action;
        });
    }
}

/// Icon paths (with their DIP size) of everything on screen, selection first.
fn wanted_icons(
    l: &Launcher,
    view: View,
    idle: &[IdleEntry],
    pins: &[PinTile],
    recents: &[RecentTile],
) -> Vec<(String, f32)> {
    match view {
        View::Deck => idle
            .iter()
            .filter_map(|e| Some((e.icon.clone()?, if e.pinned { start_deck::PIN_ICON } else { start_deck::ROW_ICON })))
            .collect(),
        View::Pinned => {
            let p = pins.iter().filter_map(|t| Some((t.icon.clone()?, apps::PIN_ICON)));
            p.chain(recents.iter().filter_map(|t| Some((t.icon.clone()?, apps::RECENT_ICON)))).collect()
        }
        View::AllApps => {
            let Some(catalog) = &l.catalog else { return Vec::new() };
            let list = all_apps::list_rect();
            // One tile row of slack each way, so icons are ready before a row scrolls in.
            let (from, to) = (l.scroll.offset() - all_apps::CELL_H, l.scroll.offset() + list.h + all_apps::CELL_H);
            let mut out = Vec::new();
            for s in &l.az_layout.sections {
                for i in s.first..s.first + s.count {
                    let Some(cell) = l.az_layout.cell_rect(i) else { continue };
                    if cell.bottom() < from || cell.y > to {
                        continue;
                    }
                    if let Some(path) = catalog.apps.get(i).and_then(|a| icon_path(&all_apps::action_of(a)).map(str::to_string)) {
                        out.push((path, all_apps::GRID_ICON));
                    }
                }
            }
            // Selection first, like the other views.
            let sel = catalog.apps.get(l.az_sel).and_then(|a| icon_path(&all_apps::action_of(a)).map(str::to_string));
            if let Some(sel) = sel {
                if let Some(pos) = out.iter().position(|(p, _)| *p == sel) {
                    let first = out.remove(pos);
                    out.insert(0, first);
                }
            }
            out
        }
        View::Results => {
            let list = results_rect(l.answer.as_ref(), false);
            let layout = spotlight::layout(&l.items, base_of(l.answer.as_ref()));
            let paths = row_icon_paths(&l.items, &layout, l.scroll.offset(), list.h, l.selected);
            paths.into_iter().map(|p| (p, ROW_ICON)).collect()
        }
    }
}

/// Icon paths of the rows in a `view_h` viewport scrolled by `scroll`, selected one first.
fn row_icon_paths(
    items: &[LauncherItem],
    layout: &spotlight::ResultsLayout,
    scroll: f32,
    view_h: f32,
    selected: usize,
) -> Vec<String> {
    let in_view = layout.slots.iter().filter_map(|(y, s)| match s {
        spotlight::Slot::Row(i) if *y + ROW_H >= scroll && *y <= scroll + view_h => items.get(*i),
        _ => None,
    });
    let mut out: Vec<String> = Vec::new();
    for item in items.get(selected).into_iter().chain(in_view) {
        if let Some(path) = icon_path(&item.action) {
            if !out.iter().any(|p| p == path) {
                out.push(path.to_string());
            }
        }
    }
    out
}

/// Cached icon for `path` at `px`, queued on the icon thread when missing. `shell:AppsFolder\…`
/// items load through the shell item path; mapped network drives are never touched cold.
fn request_icon(store: &mut IconStore, path: &str, px: u32) -> Option<CachedIcon> {
    let source = if start_deck::is_apps_folder(path) {
        IconSource::ShellItem(path.to_string())
    } else {
        if store.slot(path, px).is_none() && is_remote_drive(path) {
            return None;
        }
        IconSource::Path(path.to_string())
    };
    store.request(path, px, source)
}

fn is_remote_drive(path: &str) -> bool {
    let Some(root) = path.get(..2) else { return false };
    // SAFETY: reads the drive type from a NUL-terminated root path; never touches the network.
    unsafe { GetDriveTypeW(&HSTRING::from(format!("{root}\\"))) == DRIVE_REMOTE }
}

fn icon_bitmap(icon: &CachedIcon) -> BitmapData {
    BitmapData { key: ICON_KEY | icon.id, width: icon.width, height: icon.height, bgra: icon.bgra.clone() }
}

fn media_path(action: &LauncherAction) -> Option<&str> {
    match action {
        LauncherAction::CopyMediaFile(path) | LauncherAction::ConvertMedia { path, .. } => Some(path),
        _ => None,
    }
}

/// Key of a media thumbnail inside an [`IconMap`]; `|` cannot occur in a path.
fn thumb_id(path: &str) -> String {
    format!("thumb|{path}")
}

fn thumb_bitmap_key(path: &str, mtime: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (path, mtime).hash(&mut h);
    h.finish() | THUMB_KEY
}

/// Translates the scene, splicing icon bitmaps in at their draw position so clips still apply and
/// overlays stay on top. Pixels are shared, never copied.
fn compose_ui_cmds(cmds: &[Cmd], icons: &HashMap<String, BitmapData>) -> Vec<UiCmd> {
    let mut out = Vec::with_capacity(cmds.len());
    let mut start = 0;
    for (i, cmd) in cmds.iter().enumerate() {
        let (rect, radius, path) = match cmd {
            Cmd::Bitmap { rect, path } => (rect, None, path),
            Cmd::BitmapRounded { rect, radius, path } => (rect, Some(*radius), path),
            _ => continue,
        };
        out.extend(d2d::to_ui_cmds(&cmds[start..i], &[]));
        start = i + 1;
        if let Some(bitmap) = icons.get(path) {
            let rect = UiRect::new(rect.x, rect.y, rect.w, rect.h);
            let bitmap = bitmap.clone();
            out.push(match radius {
                Some(r) => UiCmd::BitmapRounded { rect, radius: rect.clamped_radius(r), bitmap },
                None => UiCmd::Bitmap { rect, bitmap },
            });
        }
    }
    out.extend(d2d::to_ui_cmds(&cmds[start..], &[]));
    out
}

pub fn paint() {
    let hwnd = app::windows().launcher;
    if hwnd.0.is_null() {
        return;
    }
    let cfg = app::config();
    let tokens = app::tokens();
    refresh_live();
    let user = footer::user_name();
    let companion = aether_types::OsSurfaceState::from_config(&cfg).all_off();
    with_app(|a| {
        let l = &mut a.launcher;
        // Never repaint once hiding has started: exit animation strictly transforms the frozen surface.
        if !l.visible {
            return;
        }
        let (gfx, ui) = (&a.gfx, a.gfx.ui());
        let measure = |s: &str, f: Font| ui.measure(&tokens, s, d2d::map_font(f));
        let measure_prefix = |s: &str, idx: usize, f: Font| gfx.measure_prefix(s, idx, f);

        let view_kind = l.view();
        let row = l.widget_row(&cfg);
        let shown_view = Some((view_kind, row.is_some()));
        if l.shown_view != shown_view {
            // A new view: the pill snaps into place and the list starts at the top.
            l.shown_view = shown_view;
            l.pill.clear();
            l.scroll.jump_to(0.0);
        }
        let data = row.as_ref().map(|_| WidgetData::read(&cfg));
        let (idle, glance) = if let (Some(row), Some(d)) = (&row, &data) {
            (row.fit(l.idle_cached(&cfg).to_vec()).into(), d.glance(row))
        } else if view_kind == View::Deck {
            let sh = app::shared();
            let now = chrono::Utc::now().timestamp();
            // One lock at a time (never both held).
            let (sched, ai) = (sh.schedule.lock().clone(), sh.ai.lock().clone());
            let glance = start_deck::glance(&sched, &ai, now);
            (l.idle_cached(&cfg), glance)
        } else {
            (std::sync::Arc::from(Vec::new()), None)
        };
        let grid = if view_kind == View::Pinned { l.grid_cached(&cfg) } else { std::sync::Arc::default() };
        let (pins, recents) = (&grid.0[..], &grid.1[..]);
        l.reconcile_deck(idle.len(), row.as_ref());
        let cards = row.as_ref().zip(data.as_ref()).map(|(r, d)| d.cards(r)).unwrap_or_default();
        let ticks = l.visible && row.as_ref().zip(data.as_ref()).is_some_and(|(r, d)| d.ticks(r));
        l.sync_widget_tick(hwnd, ticks);
        l.widget_data = data.filter(|_| l.visible);
        l.grid_sel = l.grid_sel.min((pins.len() + recents.len()).saturating_sub(1));

        let scale = l.monitor.scale();
        let mut icons = IconMap::new();
        for (path, dip) in wanted_icons(l, view_kind, &idle, pins, recents) {
            if let Some(icon) = request_icon(&mut l.icons, &path, (dip * scale).round() as u32) {
                icons.insert(path, icon_bitmap(&icon));
            }
        }
        let media = l.items.get(l.selected).filter(|_| view_kind == View::Results).and_then(|i| media_path(&i.action));
        if let Some(path) = media {
            let library = app::shared().media.lock().clone();
            if let Some(m) = library.iter().find(|m| m.path == path && m.thumb_width > 0 && m.thumb_height > 0) {
                let key = thumb_bitmap_key(&m.path, m.modified_epoch);
                let bgra = m.thumb_bgra.clone();
                icons.insert(thumb_id(path), BitmapData { key, width: m.thumb_width, height: m.thumb_height, bgra });
            }
        }

        let cursor = l.input.cursor();
        let prefix_w = measure_prefix(l.input.text(), cursor, Font::Input);
        let box_w = l.input_rect.w.max(300.0);
        if prefix_w - l.scroll_x > box_w - 16.0 {
            l.scroll_x = (prefix_w - box_w + 24.0).max(0.0);
        } else if prefix_w - l.scroll_x < 8.0 {
            l.scroll_x = (prefix_w - 20.0).max(0.0);
        }

        let (mut pill, mut scroll, fade, follow) = (l.pill, l.scroll, l.fade, l.follow);
        let dpi = l.monitor.dpi.max(96);
        let no_catalog = AzLayout::default();
        let (az, az_layout): (&[CatalogApp], &AzLayout) =
            l.catalog.as_ref().map_or((&[], &no_catalog), |c| (&c.apps, &l.az_layout));
        let mut view = LauncherView {
            cfg: &cfg,
            mode: l.mode,
            tab: l.tab,
            query: l.input.text(),
            cursor,
            selection: l.input.selection(),
            caret_on: l.caret_on,
            scroll_x: l.scroll_x,
            clip_mode: l.clip_mode,
            items: &l.items,
            answer: l.answer.as_ref(),
            fresh: l.fresh,
            selected: l.selected,
            scroll: 0.0,
            pill: None,
            idle: &idle,
            idle_selected: l.idle_selected,
            widgets: row.as_ref().map(|row| WidgetsView {
                row,
                cards: &cards,
                selected: l.selected_widget(&cfg),
                keyboard: l.widget_keyboard_focus,
            }),
            pins,
            recents,
            grid_sel: l.grid_sel,
            drag: l.pin_drag,
            az,
            az_layout,
            az_sel: l.az_sel,
            glance: glance.as_ref(),
            locked: l.policy.0.locked,
            confirm: l.confirm.as_ref(),
            toast: l.toast.as_ref().and_then(|t| t.live().then_some((t.text.as_str(), t.ok))),
            user,
            measure: &measure,
            measure_prefix: &measure_prefix,
            tokens: &tokens,
            icons: &icons,
            live: &l.live,
            hair: 96.0 / dpi as f32,
            fade: fade.is_moving().then_some(FadeView {
                old: &l.fade_old,
                out_alpha: fade.out_alpha(),
                in_alpha: fade.in_alpha(),
                in_offset: fade.in_offset(),
            }),
            tiles: Some(&l.tile_fx),
            segment: None,
            companion,
        };
        let mut seg_pill = l.seg_pill;
        if matches!(view_kind, View::Pinned | View::AllApps) {
            let r = segment_rect(l.tab).inset(3.0, 3.0);
            seg_pill.to(UiRect::new(r.x, r.y, r.w, r.h));
            view.segment = seg_pill.rect().map(|r| Rect::new(r.x, r.y, r.w, r.h));
        } else {
            seg_pill.clear();
        }
        let target = content_pill(&view);
        match target {
            Some(r) => pill.to(UiRect::new(r.x, r.y, r.w, r.h)),
            None => pill.clear(),
        }
        match scroll_frame(&view) {
            Some((list, content_h)) => {
                scroll.set_max((content_h - list.h).max(0.0));
                if let Some(r) = target.filter(|_| follow) {
                    // Keep the group / letter header above the row in view too.
                    let top = r.y - list.y - spotlight::HEADER_H;
                    scroll.ensure_visible(top.max(0.0), r.bottom() - list.y, list.h, 0.0);
                }
            }
            None => {
                scroll.set_max(0.0);
                scroll.jump_to(0.0);
            }
        }
        view.scroll = scroll.offset();
        view.pill = target.and_then(|_| pill.rect_at((0.0, view.scroll))).map(|r| Rect::new(r.x, r.y, r.w, r.h));
        let (canvas, tr, body) = build_full(&view, l.mouse);

        let moving = pill.is_moving() || scroll.is_moving() || fade.is_moving() || seg_pill.is_moving() || l.tile_fx.is_moving();
        l.seg_pill = seg_pill;
        l.pill = pill;
        l.scroll = scroll;
        l.follow = false;
        if !fade.is_moving() {
            l.fade_old.clear();
        }
        l.last_body = body;
        l.input_rect = tr;
        l.hits = canvas.hits;
        if moving {
            kick(l, hwnd);
        }
        let phys_w = appbar::scale_px(WIDTH, dpi);
        let phys_h = appbar::scale_px(HEIGHT, dpi);
        let mp = shadow_margin_px(dpi);
        let m_dip = mp as f32 / (dpi as f32 / 96.0);
        let surf_w = phys_w + 2 * mp;
        let surf_h = phys_h + 2 * mp;
        let top = l.rest.1 + appbar::scale_px(l.reveal.offset(RISE_DIP), dpi);
        let rx = l.rest.0;
        let alpha = l.reveal.alpha();
        let rad_px = shadow_radius(&tokens, dpi);
        let strength_pct = (tokens.shadow_strength.clamp(0.0, 1.5) * 100.0).round() as u16;
        let shadow_cmds: std::sync::Arc<[UiCmd]> = match &l.baked_shadow {
            Some((rp, d, sp, cmds)) if *rp == rad_px && *d == dpi && *sp == strength_pct => cmds.clone(),
            _ => {
                let cmds: std::sync::Arc<[UiCmd]> = if tokens.shadow_strength > 0.01 {
                    BakedShadow::new(rad_px, dpi, tokens.shadow_strength)
                        .cmds(UiRect::new(m_dip, m_dip, WIDTH, HEIGHT))
                        .into()
                } else {
                    std::sync::Arc::from([])
                };
                l.baked_shadow = Some((rad_px, dpi, strength_pct, cmds.clone()));
                l.diff.invalidate();
                cmds
            }
        };
        let ui_cmds = compose_ui_cmds(&canvas.cmds, &icons);
        // Only what changed since the last frame is rendered and committed (caret, pill, hover).
        let dirty = match l.diff.diff(&ui_cmds, (WIDTH, HEIGHT), dpi as f32 / 96.0) {
            aether_ui::dirty::Dirty::Full => None,
            aether_ui::dirty::Dirty::None => Some(RectPx::new(0, 0, 0, 0)),
            aether_ui::dirty::Dirty::Rect(r) => Some(RectPx::new(
                (r.l + mp).max(0),
                (r.t + mp).max(0),
                (r.r + mp).min(surf_w),
                (r.b + mp).min(surf_h),
            )),
        };
        let mut final_cmds = Vec::with_capacity(shadow_cmds.len() + ui_cmds.len() + 2);
        final_cmds.extend_from_slice(&shadow_cmds);
        final_cmds.push(UiCmd::PushTransform { cx: 0.0, cy: 0.0, scale: 1.0, dx: m_dip, dy: m_dip });
        final_cmds.extend(ui_cmds);
        final_cmds.push(UiCmd::PopTransform);
        let frame = aether_ui::present::Frame {
            phys_w: surf_w,
            phys_h: surf_h,
            dpi,
            tokens: &tokens,
            bg_clear: 0x0000_0000,
            cmds: &final_cmds,
            pos: Some((rx - mp, top - mp)),
            alpha,
            dirty,
        };
        match l.layered.present(ui, hwnd, &frame) {
            Ok(p) => l.last_present = Some(p),
            Err(_) => {
                // The baseline the diff assumed was not committed.
                l.diff.invalidate();
                l.last_present = None;
            }
        }
    });
}

/// One paced frame: steps reveal, pill, scroll and fade; drops the subscription at rest.
/// While hiding (`!l.visible`), ONLY reveal transforms the frozen cached surface until `conceal`.
fn on_frame(hwnd: HWND, wp: WPARAM, lp: LPARAM) {
    let info = pacer::receive(wp.0, lp.0);
    let Some((visible, reveal, body, gone)) = with_app(|a| {
        let l = &mut a.launcher;
        let dt = info.dt;
        let reveal = l.reveal.step(dt);
        if !l.visible {
            let gone = l.reveal.is_hidden() || !reveal;
            return (false, reveal, false, gone);
        }
        let body = l.step_body(dt);
        (true, reveal, body, false)
    }) else {
        return;
    };
    if gone {
        conceal(hwnd);
        return;
    }
    if !visible {
        let tokens = app::tokens();
        with_app(|a| place_cached(&mut a.launcher, hwnd, &tokens));
        return;
    }
    if body {
        paint();
    } else if reveal {
        let tokens = app::tokens();
        with_app(|a| place_cached(&mut a.launcher, hwnd, &tokens));
    }
    if !(reveal || body) {
        with_app(|a| a.launcher.frames = None);
    }
}

pub fn execute_selected() {
    let cfg = app::config();
    let widget = with_app(|a| a.launcher.selected_widget(&cfg).filter(|_| a.launcher.confirm.is_none())).flatten();
    if let Some(id) = widget {
        widgets::activate_selected(id);
        return;
    }
    let item = with_app(|a| {
        let l = &mut a.launcher;
        if let Some(item) = l.confirm.take() {
            return Some((item, true));
        }
        let item = l.current(&cfg).filter(|_| !l.pending_selected())?;
        Some((item, false))
    })
    .flatten();
    match item {
        Some((item, true)) => dispatch_action(item.action),
        Some((item, false)) => request(&item.title, item.action),
        None => paint(),
    }
}

/// `Ctrl+Shift+Enter`: the highlighted Win32 app as administrator.
fn run_selected_as_admin() {
    let cfg = app::config();
    let target = with_app(|a| a.launcher.current(&cfg)).flatten().and_then(|item| match item.action {
        LauncherAction::LaunchApp { path, args: None } if !aether_launcher::is_packaged_target(&path) => {
            Some((item.title, path))
        }
        _ => None,
    });
    if let Some((title, path)) = target {
        request(&title, LauncherAction::LaunchAppAdmin { path });
    }
}

/// Runs `action`, asking first when it is destructive.
fn request(title: &str, action: LauncherAction) {
    if needs_confirmation(&action) {
        with_app(|a| a.launcher.confirm = Some(plain_item(title, LauncherCategory::Command, action)));
        paint();
    } else {
        dispatch_action(action);
    }
}

fn dispatch_action(action: LauncherAction) {
    if let LauncherAction::FocusWindow(raw) = action {
        focus_window(raw);
        return;
    }
    if let LauncherAction::RunCommand(id) = &action {
        // Mode discovery: insert the mode's prefix instead of running anything.
        if let Some(prefix) = id.strip_prefix(QUERY_PREFIX) {
            set_query(prefix);
            return;
        }
    }
    if is_focus_reset(&action) {
        widgets::reset_timer();
        return;
    }
    if let Some(p) = power_ui::of_launcher_action(&action) {
        leave();
        power_ui::run(p);
        return;
    }
    match &action {
        // A pending answer: copying it would clear the clipboard.
        LauncherAction::CopyText(text) if text.is_empty() => return,
        LauncherAction::CopyText(_) => {}
        LauncherAction::LensCapture | LauncherAction::LensColorPick => leave_exclusive(),
        _ => leave(),
    }
    if shell_owned(&action) {
        run_shell_action(action);
    } else {
        app::shared().launch(action);
    }
}

/// Runs a preview preset. Controls stay adjustable, so the launcher only closes for shell surfaces.
fn apply_preset(action: LauncherAction) {
    if shell_owned(&action) || needs_confirmation(&action) {
        dispatch_action(action);
    } else {
        app::shared().launch(action);
    }
}

/// Reset of the Focus widget's timer, which keeps the launcher open.
fn is_focus_reset(a: &LauncherAction) -> bool {
    matches!(a, LauncherAction::RunCommand(id) if id == widgets::FOCUS_RESET)
}

/// Destructive actions go through the confirm scrim (Enter confirms, Esc cancels).
fn needs_confirmation(a: &LauncherAction) -> bool {
    matches!(a, LauncherAction::KillProcess(_) | LauncherAction::RunDebloat)
        || is_focus_reset(a)
        || power_ui::of_launcher_action(a).is_some_and(|p| p.needs_confirm())
}

pub fn run_shell_action(action: LauncherAction) {
    match action {
        LauncherAction::OpenHub(tab) => crate::app::open_hub_tab(tab),
        LauncherAction::OpenConfig => app::open_config(),
        LauncherAction::OpenSettings => crate::settings_window::open(),
        LauncherAction::ManageWidgets => crate::settings_window::open_section("launcher"),
        LauncherAction::ReloadConfig => app::reload_config(),
        LauncherAction::RunDebloat => app::run_debloat_preview(),
        LauncherAction::OpenTerminal { terminal, cwd, admin } => {
            let cfg = app::config();
            let term = terminal.unwrap_or_else(|| cfg.preferred_terminal.clone());
            app::shared().record_app_use(term.clone(), 2);
            app::shared().run_shell(move || {
                aether_files::open_terminal(&term, cwd.as_deref(), admin).map(|_| "Terminal opened".into())
            });
        }
        // v6.0-M2: folder results open in Aether Files when `apps.files_internal` (an explicit
        // manager still wins).
        LauncherAction::OpenFileManager { manager: None, path } if app::config().apps.files_internal => {
            app::open_folder_or_files(std::path::Path::new(&path));
        }
        LauncherAction::OpenFileManager { manager, path } => {
            if let Some(m) = &manager {
                app::shared().record_app_use(m.clone(), 2);
            }
            app::open_in_manager(manager, path, false);
        }
        LauncherAction::ToggleWinKey => {
            app::toggle_win_key();
            // Honest state: wanted, but no hook took the key.
            let cfg = app::config();
            let status = crate::win_key::honest_status(cfg.replace_win_key, crate::win_key::hook_installed());
            if status == crate::win_key::WinKeyStatus::Unavailable {
                app::set_bar_toast(crate::win_key::FAILURE_TEXT.into(), false);
            }
        }
        LauncherAction::LensCapture => app::launch_lens("--lens"),
        LauncherAction::LensColorPick => app::launch_lens("--pick"),
        LauncherAction::ObsToggleOverlay => crate::overlay_window::toggle(),
        LauncherAction::ObsToggleRecord => app::obs_toggle_record(true),
        LauncherAction::ObsToggleReplay => app::obs_toggle_replay(true),
        LauncherAction::ObsSaveReplay => app::obs_save_replay(true),
        LauncherAction::ObsLaunch(prof) => {
            app::shared().record_app_use("obs64.exe".into(), 2);
            app::obs_launch(prof, None, true);
        }
        LauncherAction::VpnToggle(id) => app::toggle_vpn(id, true),
        LauncherAction::LaunchLocalSend => {
            let exe = app::config().localsend_exe.clone();
            app::shared().record_app_use(exe.clone(), 2);
            app::shared().run_shell(move || aether_connectivity::launch_localsend(&exe).map(|_| "LocalSend opened".into()));
        }
        LauncherAction::RefreshAiUsage => app::shared().refresh_ai(),
        LauncherAction::RefreshCalendars => app::shared().sync_calendars(true),
        LauncherAction::SwitchAudioOutput(id) => app::switch_audio(id, true),
        LauncherAction::StartEverything => {
            app::shared().request_file_reindex();
            app::set_bar_toast("Rebuilding native file index…".into(), true);
        }
        // Applied by the worker's launch lane.
        other => app::shared().launch(other),
    }
}

/// Moves a wrapping selection by `delta` over `len` entries.
pub fn step_selection(delta: isize, len: usize, selected: &mut usize) {
    *selected = if len == 0 { 0 } else { (*selected as isize + delta).rem_euclid(len as isize) as usize };
}

/// Moves the selection of the list view by `delta` rows (results wrap, A–Z clamps).
fn step_rows(delta: isize) {
    let hwnd = app::windows().launcher;
    with_app(|a| {
        let l = &mut a.launcher;
        match l.view() {
            View::AllApps => {
                // Grid rows, crossing letter sections like the arrows do.
                let len = l.catalog.as_ref().map_or(0, |c| c.apps.len());
                let key = if delta < 0 { IdleKey::Up } else { IdleKey::Down };
                for _ in 0..delta.unsigned_abs() {
                    l.az_sel = l.az_layout.step_grid(l.az_sel, len, key);
                }
            }
            View::Results => step_selection(delta, l.items.len(), &mut l.selected),
            _ => return,
        }
        l.follow = true;
        kick(l, hwnd);
    });
    paint();
}

/// Arrow keys in the Deck, Pinned and All apps grids; `false` when another view handles them.
fn step_grid(key: IdleKey) -> bool {
    let cfg = app::config();
    let hwnd = app::windows().launcher;
    let moved = with_app(|a| {
        let l = &mut a.launcher;
        match l.view() {
            View::Deck => l.step_deck(&cfg, key),
            View::Pinned => {
                let (pins, recents) = l.grid(&cfg);
                l.grid_sel = apps::step_grid(l.grid_sel, pins.len(), recents.len(), key);
            }
            View::AllApps => {
                let len = l.catalog.as_ref().map_or(0, |c| c.apps.len());
                l.az_sel = l.az_layout.step_grid(l.az_sel, len, key);
                l.follow = true;
            }
            _ => return false,
        }
        kick(l, hwnd);
        true
    });
    if moved == Some(true) {
        paint();
    }
    moved == Some(true)
}

/// `Ctrl+1` / `Ctrl+2` and the segments.
fn set_tab(tab: AppsTab) {
    with_app(|a| {
        let l = &mut a.launcher;
        l.tab = tab;
        l.grid_sel = 0;
        l.pending_click = None;
        l.pin_press = None;
        l.pin_drag = None;
    });
    paint();
}

/// Moves pin `from` to slot `to` and writes the order to `[app_menu] pinned`.
fn reorder_pin(from: usize, to: usize) {
    if from != to {
        app::edit_config(|c| c.app_menu.pinned = apps::reordered_refs(c, from, to));
    }
    with_app(|a| a.launcher.grid_sel = to);
    paint();
}

/// A–Z strip: jumps to letter section `i`.
fn jump_to_section(i: usize) {
    let hwnd = app::windows().launcher;
    with_app(|a| {
        let l = &mut a.launcher;
        let Some(s) = l.az_layout.sections.get(i).copied() else { return };
        l.az_sel = s.first;
        l.scroll.scroll_to(s.y);
        kick(l, hwnd);
    });
    paint();
}

/// Applies an edit to the input; re-searches when it changed the text.
fn edit(f: impl FnOnce(&mut TextInput) -> bool) {
    let changed = with_app(|a| {
        let changed = f(&mut a.launcher.input);
        if changed {
            a.launcher.note_edit();
        }
        changed
    });
    if changed == Some(true) {
        after_edit();
    }
}

/// Moves the caret.
fn move_caret(f: impl FnOnce(&mut TextInput) -> bool) {
    let moved = with_app(|a| {
        let moved = f(&mut a.launcher.input);
        a.launcher.note_edit();
        moved
    });
    if moved == Some(true) {
        paint();
    }
}

fn ctrl_key(vk: u16, shift: bool) -> bool {
    let view = with_app(|a| a.launcher.view()).unwrap_or(View::Deck);
    match vk {
        x if x == VK_A.0 => {
            with_app(|a| {
                a.launcher.input.select_all();
                a.launcher.note_edit();
            });
            paint();
        }
        x if x == VK_C.0 => {
            let text = with_app(|a| a.launcher.input.selected_text().map(str::to_string)).flatten();
            if let Some(text) = text {
                app::shared().launch(LauncherAction::CopyText(text));
            }
        }
        x if x == VK_X.0 => {
            let cut = with_app(|a| a.launcher.input.cut()).flatten();
            if let Some(text) = cut {
                app::shared().launch(LauncherAction::CopyText(text));
                with_app(|a| a.launcher.note_edit());
                after_edit();
            }
        }
        x if x == VK_V.0 => {
            if let Some(clip) = app::clipboard_text() {
                edit(|i| i.paste(&clip));
            }
        }
        x if x == VK_Z.0 && shift => edit(TextInput::redo),
        x if x == VK_Z.0 => {
            if !widgets::undo_remove() {
                edit(TextInput::undo);
            }
        }
        x if x == VK_Y.0 => edit(TextInput::redo),
        x if x == VK_K.0 => open_actions(),
        x if x == VK_L.0 => toggle_lock(),
        x if x == VK_RETURN.0 && shift => run_selected_as_admin(),
        x if (x == VK_LEFT.0 || x == VK_RIGHT.0) && shift && view == View::Pinned => {
            let cfg = app::config();
            let target = with_app(|a| {
                let l = &a.launcher;
                let pins = apps::pins(&cfg, l.catalog.as_ref()).len();
                let from = l.grid_sel;
                let to = if x == VK_LEFT.0 { from.saturating_sub(1) } else { (from + 1).min(pins.saturating_sub(1)) };
                (from < pins).then_some((from, to))
            })
            .flatten();
            if let Some((from, to)) = target {
                reorder_pin(from, to);
            }
        }
        x if (x == VK_LEFT.0 || x == VK_RIGHT.0) && shift && view == View::Deck => {
            return widgets::reorder_selected(x == VK_LEFT.0);
        }
        x if (x == VK_1.0 || x == VK_2.0) && matches!(view, View::Pinned | View::AllApps) => {
            set_tab(AppsTab::ALL[usize::from(x != VK_1.0)]);
        }
        x if (VK_1.0..=VK_5.0).contains(&x) => {
            let cfg = app::config();
            let action = with_app(|a| {
                let l = &a.launcher;
                if l.view() != View::Results {
                    return None;
                }
                let presets = detail_for(&l.items, l.answer.as_ref(), l.selected, &l.live, &cfg)?.spec?.presets;
                presets.into_iter().nth(usize::from(x - VK_1.0)).map(|p| p.action)
            })
            .flatten();
            if let Some(action) = action {
                apply_preset(action);
            }
        }
        _ => return false,
    }
    true
}

pub fn key_down(vk: u16) -> bool {
    // SAFETY: keyboard state queries.
    let (ctrl, shift, alt) = unsafe {
        (
            GetKeyState(VK_CONTROL.0 as i32) < 0,
            GetKeyState(VK_SHIFT.0 as i32) < 0,
            GetKeyState(VK_MENU.0 as i32) < 0,
        )
    };
    if alt {
        return false;
    }
    if with_app(|a| a.launcher.confirm.is_some()) == Some(true) {
        match vk {
            x if x == VK_RETURN.0 => execute_selected(),
            x if x == VK_ESCAPE.0 => {
                with_app(|a| a.launcher.confirm = None);
                paint();
            }
            _ => {}
        }
        return true;
    }
    if ctrl && ctrl_key(vk, shift) {
        return true;
    }

    let view = with_app(|a| a.launcher.view()).unwrap_or(View::Deck);
    let page = if view == View::AllApps {
        grid_page()
    } else {
        ((BODY_BOTTOM - BODY_Y) / ROW_H) as isize - 1
    };
    match vk {
        x if x == VK_ESCAPE.0 => {
            // Esc clears the query first, then hides.
            let cleared = with_app(|a| {
                let l = &mut a.launcher;
                let had = !l.input.text().is_empty() || l.clip_mode;
                if had {
                    l.input.set("");
                    l.clip_mode = false;
                    l.note_edit();
                }
                had
            });
            if cleared == Some(true) {
                after_edit();
            } else {
                signal(Signal::Escape);
                hide();
            }
        }
        // Launcher-local: Tab toggles Clipboard (never a global binding).
        x if x == VK_TAB.0 => {
            with_app(|a| {
                a.launcher.clip_mode = !a.launcher.clip_mode;
                a.launcher.reset_selection();
            });
            after_edit();
        }
        x if x == VK_APPS.0 => open_actions(),
        x if x == VK_LEFT.0 => {
            if !step_grid(IdleKey::Left) {
                move_caret(|i| i.move_left(ctrl, shift));
            }
        }
        x if x == VK_RIGHT.0 => {
            if !step_grid(IdleKey::Right) {
                move_caret(|i| i.move_right(ctrl, shift));
            }
        }
        x if x == VK_HOME.0 => move_caret(|i| i.move_home(shift)),
        x if x == VK_END.0 => move_caret(|i| i.move_end(shift)),
        x if x == VK_BACK.0 => edit(|i| if ctrl { i.backspace_word() } else { i.backspace() }),
        x if x == VK_DELETE.0 => edit(|i| i.delete_forward(ctrl)),
        x if x == VK_UP.0 => {
            if !step_grid(IdleKey::Up) {
                step_rows(-1);
            }
        }
        x if x == VK_DOWN.0 => {
            if !step_grid(IdleKey::Down) {
                step_rows(1);
            }
        }
        x if x == VK_PRIOR.0 && matches!(view, View::Results | View::AllApps) => step_rows(-page),
        x if x == VK_NEXT.0 && matches!(view, View::Results | View::AllApps) => step_rows(page),
        x if x == VK_RETURN.0 => execute_selected(),
        _ => return false,
    }
    true
}

/// Page Up / Page Down in the All apps grid: the tile rows that fit the viewport.
fn grid_page() -> isize {
    ((all_apps::list_rect().h / (all_apps::CELL_H + all_apps::GAP_Y)).floor() as isize).max(1)
}

fn char_input(ch_code: u16) {
    if ch_code < 0x20 || ch_code == 0x7F || with_app(|a| a.launcher.confirm.is_some()) == Some(true) {
        return;
    }
    // Typing in Apps escalates to unified results ([`view_of`]).
    edit(|i| i.push_unit(ch_code));
}

/// What a left press does at once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PressKind {
    /// Caret placement and drag-selection in typed text.
    TextDrag,
    /// Shift+press on pin `i`: dragging reorders it, a release launches it.
    PinReorder(usize),
    /// Press on empty space while a confirmation is up: cancels it.
    CancelConfirm,
    /// Everything else: the window moves once the pointer passes the drag threshold, otherwise
    /// the click runs on release ([`dispatch_click`]).
    Deferred,
}

fn press_kind(hit: Option<&LaunchHit>, text_empty: bool, shift: bool, view: View, confirming: bool) -> PressKind {
    match hit {
        Some(LaunchHit::InputBox) if !text_empty => PressKind::TextDrag,
        Some(LaunchHit::Pin(i)) if shift && view == View::Pinned => PressKind::PinReorder(*i),
        None if confirming => PressKind::CancelConfirm,
        _ => PressKind::Deferred,
    }
}

/// Arms a deferred press: remembers its click, sinks a pressed tile and (unless it is a double
/// click) arms `drag` to move the window.
fn arm_press(l: &mut Launcher, hit: Option<LaunchHit>, at: (f32, f32), double_click: bool, drag: MoveDrag) {
    if let Some(LaunchHit::Pin(i) | LaunchHit::App(i)) = hit {
        l.tile_fx.press.press(i);
    }
    // The release runs a widget only if it still shows what was pressed.
    l.widget_armed = l.widget_data.clone().filter(|_| matches!(hit, Some(LaunchHit::Widget(_))));
    l.pending_click = hit.map(|h| (h, at, double_click));
    l.move_drag = (!double_click).then_some(drag);
}

fn lbutton_down(hwnd: HWND, x: f32, y: f32, double_click: bool) {
    // SAFETY: keyboard state query.
    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
    let Some((hit, kind)) = with_app(|a| {
        let l = &a.launcher;
        let hit = hit_test(&l.hits, (x, y));
        let kind = press_kind(hit.as_ref(), l.input.text().is_empty(), shift, l.view(), l.confirm.is_some());
        (hit, kind)
    }) else {
        return;
    };
    match kind {
        PressKind::TextDrag => {
            with_app(|a| {
                let rel_x = x - a.launcher.input_rect.x + a.launcher.scroll_x;
                let idx = a.gfx.hit_test_x(a.launcher.input.text(), Font::Input, rel_x.max(0.0));
                if double_click {
                    a.launcher.input.select_word_at(idx);
                } else {
                    a.launcher.input.set_cursor(idx, shift);
                    a.launcher.dragging_text = true;
                    // SAFETY: own window; released on button up.
                    unsafe {
                        let _ = SetCapture(hwnd);
                    }
                }
                a.launcher.note_edit();
            });
            paint();
        }
        PressKind::PinReorder(i) => {
            // Shift+drag reorders; a release without a drag launches the pin.
            with_app(|a| {
                let l = &mut a.launcher;
                l.pin_press = Some((i, (x, y)));
                l.grid_sel = i;
                l.tile_fx.press.press(i);
                if l.tile_fx.is_moving() {
                    kick(l, hwnd);
                }
            });
            // SAFETY: own window; released on button up or capture loss.
            unsafe {
                let _ = SetCapture(hwnd);
            }
            paint();
        }
        PressKind::CancelConfirm => {
            with_app(|a| a.launcher.confirm = None);
            paint();
        }
        PressKind::Deferred => {
            let cursor = cursor_pos();
            with_app(|a| {
                let l = &mut a.launcher;
                let drag = MoveDrag::arm(cursor, rest_rect(l));
                arm_press(l, hit, (x, y), double_click, drag);
                if l.tile_fx.is_moving() {
                    kick(l, hwnd);
                }
            });
            // SAFETY: own window; released on button up or capture loss.
            unsafe {
                let _ = SetCapture(hwnd);
            }
            paint();
        }
    }
}

/// Runs a press that was released without moving the window.
/// Only the caret uses the point: the hit already says what was pressed.
fn dispatch_click(hwnd: HWND, hit: LaunchHit, x: f32, _y: f32, double_click: bool) {
    match hit {
        // Empty field: place the caret (nothing to drag-select yet).
        LaunchHit::InputBox => {
            // SAFETY: keyboard state query.
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
            with_app(|a| {
                let rel_x = x - a.launcher.input_rect.x + a.launcher.scroll_x;
                let idx = a.gfx.hit_test_x(a.launcher.input.text(), Font::Input, rel_x.max(0.0));
                if double_click {
                    a.launcher.input.select_word_at(idx);
                } else {
                    a.launcher.input.set_cursor(idx, shift);
                }
                a.launcher.note_edit();
            });
            start_caret(hwnd);
            paint();
        }
        LaunchHit::Lock => toggle_lock(),
        LaunchHit::Segment(tab) => set_tab(tab),
        hit @ (LaunchHit::Row(_)
        | LaunchHit::Answer
        | LaunchHit::Idle(_)
        | LaunchHit::Pin(_)
        | LaunchHit::Recent(_)
        | LaunchHit::App(_)) => {
            select_hit(&hit);
            execute_selected();
        }
        LaunchHit::Widget(id) => {
            select_hit(&hit);
            let shown = with_app(|a| a.launcher.widget_armed.take()).flatten();
            widgets::activate(id, shown, None);
        }
        LaunchHit::WidgetPage => widgets::flip(true),
        LaunchHit::Jump(i) => jump_to_section(i),
        LaunchHit::WebSearch | LaunchHit::ConfirmRun => execute_selected(),
        LaunchHit::Preset(action) => apply_preset(action),
        LaunchHit::Glance(tab) => {
            leave();
            crate::app::open_hub_tab(tab);
        }
        LaunchHit::FooterWindows => open_menu_at_cursor(footer::windows_menu()),
        LaunchHit::FooterAether => dispatch_action(LauncherAction::OpenSettings),
        LaunchHit::FooterPower => open_menu_at_cursor(footer::power_menu(power_ui::caps())),
        LaunchHit::FooterDesktop => {
            leave();
            crate::settings_window::open_section(crate::settings_window::SettingsSection::QuickSetup);
        }
        LaunchHit::ConfirmCancel => {
            with_app(|a| a.launcher.confirm = None);
            paint();
        }
    }
}

/// Button up: commits a Shift+drag pin reorder, ends a window move, else runs the deferred click.
fn lbutton_up(hwnd: HWND) {
    with_app(|a| a.launcher.dragging_text = false);
    pin_release();
    let released = with_app(|a| {
        let l = &mut a.launcher;
        let pressed = !l.tile_fx.press.is_empty();
        l.tile_fx.press.release_all();
        if l.tile_fx.is_moving() {
            kick(l, hwnd);
        }
        pressed
    })
    .unwrap_or(false);
    let moved = end_drag();
    let pending = with_app(|a| a.launcher.pending_click.take()).flatten();
    // SAFETY: releases only our own capture.
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
    match pending.filter(|_| !moved) {
        Some((hit, (px, py), dbl)) => dispatch_click(hwnd, hit, px, py, dbl),
        None if released => paint(),
        None => {}
    }
}

/// Ends a pin press: a drag commits the new order, a click launches the pin.
fn pin_release() {
    let hwnd = app::windows().launcher;
    with_app(|a| {
        let l = &mut a.launcher;
        l.tile_fx.press.release_all();
        if l.tile_fx.is_moving() {
            kick(l, hwnd);
        }
    });
    let state = with_app(|a| (a.launcher.pin_press.take(), a.launcher.pin_drag.take())).unwrap_or_default();
    match state {
        (_, Some((from, over))) => reorder_pin(from, over),
        (Some((i, _)), None) => {
            with_app(|a| a.launcher.grid_sel = i);
            execute_selected();
        }
        (None, None) => {}
    }
}

/// Highlights what was clicked.
fn select_hit(hit: &LaunchHit) {
    let cfg = app::config();
    with_app(|a| {
        let l = &mut a.launcher;
        match hit {
            LaunchHit::Row(idx) => l.selected = *idx,
            LaunchHit::Answer => l.selected = 0,
            LaunchHit::Idle(idx) => l.select_idle(*idx),
            LaunchHit::Widget(id) => l.select_widget(*id),
            LaunchHit::Pin(idx) => l.grid_sel = *idx,
            LaunchHit::Recent(idx) => l.grid_sel = apps::pins(&cfg, l.catalog.as_ref()).len() + idx,
            LaunchHit::App(idx) => l.az_sel = *idx,
            _ => {}
        }
    });
}

fn rbutton_down(x: f32, y: f32) {
    let cfg = app::config();
    let state = with_app(|a| {
        let l = &a.launcher;
        (l.confirm.is_some(), hit_test(&l.hits, (x, y)), l.saved_pos.is_some(), l.pending_undo(&cfg).is_some())
    });
    let Some((false, hit, moved, undo)) = state else { return };
    let model = match hit {
        Some(
            hit @ (LaunchHit::Row(_)
            | LaunchHit::Answer
            | LaunchHit::Idle(_)
            | LaunchHit::Widget(_)
            | LaunchHit::Pin(_)
            | LaunchHit::Recent(_)
            | LaunchHit::App(_)),
        ) => {
            select_hit(&hit);
            paint();
            current_menu(&cfg).map(|(model, _)| model)
        }
        Some(LaunchHit::FooterPower) => Some(footer::power_menu(power_ui::caps())),
        Some(LaunchHit::FooterWindows) => Some(footer::windows_menu()),
        Some(LaunchHit::InputBox) => None,
        _ => Some(shell_menu(&cfg).with_widget_undo(undo).with_reset_position(moved)),
    };
    if let Some(model) = model {
        open_menu_at_cursor(model);
    }
}

fn mouse_move(hwnd: HWND, x: f32, y: f32) {
    if with_app(|a| a.launcher.move_drag.is_some()) == Some(true) {
        // Moving the window: the frame is only re-positioned, never redrawn.
        drag_window(hwnd);
        return;
    }
    let cfg = app::config();
    with_app(|a| {
        let l = &mut a.launcher;
        l.mouse = Some((x, y));
        let over_pin = match hit_test(&l.hits, (x, y)) {
            Some(LaunchHit::Pin(i)) if l.view() == View::Pinned && l.pin_drag.is_none() => Some(i),
            Some(LaunchHit::App(i)) if l.view() == View::AllApps => Some(i),
            _ => None,
        };
        if l.tile_fx.hover(over_pin) && l.tile_fx.is_moving() {
            kick(l, hwnd);
        }
        if let Some((from, (sx, sy))) = l.pin_press {
            let far = (x - sx).abs().max((y - sy).abs()) > apps::DRAG_SLOP;
            if far || l.pin_drag.is_some() {
                let n = apps::pins(&cfg, l.catalog.as_ref()).len();
                l.pin_drag = Some((from, apps::slot_at((x, y), n)));
            }
        }
        if l.dragging_text {
            let rel_x = x - l.input_rect.x + l.scroll_x;
            let idx = a.gfx.hit_test_x(l.input.text(), Font::Input, rel_x.max(0.0));
            if l.input.set_cursor(idx, true) {
                l.note_edit();
            }
        }
    });
    paint();
}

fn on_wheel(delta: i32) {
    let hwnd = app::windows().launcher;
    // Precision touchpads send sub-notch deltas: track them for an inertial fling on release.
    let precise = delta.abs() < 120;
    let scrolled = with_app(|a| {
        let l = &mut a.launcher;
        if !matches!(l.view(), View::Results | View::AllApps) {
            return false;
        }
        if precise {
            let now = Instant::now();
            let dt = l.wheel_at.map_or(1.0, |t| now.duration_since(t).as_secs_f32());
            l.wheel_at = Some(now);
            l.fling.push(dt, -(delta as f32 / 120.0) * WHEEL_NOTCH);
        } else {
            l.fling.reset();
        }
        l.scroll.wheel(delta, WHEEL_NOTCH);
        kick(l, hwnd);
        true
    });
    if scrolled == Some(true) {
        if precise {
            crate::frame::arm_timer(hwnd, TIMER_FLING, FLING_IDLE_MS, None);
        }
        paint();
    }
}

/// End of a precision-touchpad gesture: the list keeps going with the finger's speed and rubber
/// bands at the ends ([`SmoothScroll::fling`]).
fn fling_end(hwnd: HWND) {
    crate::frame::disarm_timer(hwnd, TIMER_FLING);
    let moving = with_app(|a| {
        let l = &mut a.launcher;
        let v = l.fling.velocity();
        l.fling.reset();
        l.wheel_at = None;
        if !matches!(l.view(), View::Results | View::AllApps) {
            return false;
        }
        l.scroll.fling(v);
        let moving = l.scroll.is_moving();
        if moving {
            kick(l, hwnd);
        }
        moving
    });
    if moving == Some(true) {
        paint();
    }
}

fn on_timer(hwnd: HWND, id: usize) {
    if id == TIMER_WIDGET {
        paint();
        return;
    }
    if id == TIMER_FLING {
        fling_end(hwnd);
        return;
    }
    if id == TIMER_DISMISS {
        on_dismiss(hwnd);
        return;
    }
    if id == TIMER_CARET {
        let should_paint = with_app(|a| {
            if !a.launcher.visible {
                return false;
            }
            if a.launcher.caret_last_move.is_some_and(|t| t.elapsed() < Duration::from_millis(350)) {
                a.launcher.caret_on = true;
            } else {
                a.launcher.caret_on = !a.launcher.caret_on;
            }
            true
        });
        if should_paint == Some(true) {
            paint();
        }
    }
}

pub unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let is_visible = || with_app(|a| a.launcher.visible) == Some(true);
    let dip = || {
        let (dpi, scale) = with_app(|a| (a.launcher.monitor.dpi.max(96), a.launcher.monitor.scale())).unwrap_or((96, 1.0));
        let m_dip = shadow_margin_px(dpi) as f32 / scale;
        let (x, y) = app::mouse_dip(lp, scale);
        (x - m_dip, y - m_dip)
    };
    match msg {
        WM_AETHER_FRAME => {
            on_frame(hwnd, wp, lp);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            let hit = with_app(|a| {
                let l = &a.launcher;
                if !l.visible {
                    return HTTRANSPARENT as isize;
                }
                if l.moving() {
                    return HTCLIENT as isize;
                }
                let dpi = l.monitor.dpi.max(96);
                let phys_w = appbar::scale_px(WIDTH, dpi);
                let phys_h = appbar::scale_px(HEIGHT, dpi);
                let top = l.rest.1 + appbar::scale_px(l.reveal.offset(RISE_DIP), dpi);
                let sx = i32::from((lp.0 & 0xFFFF) as i16);
                let sy = i32::from(((lp.0 >> 16) & 0xFFFF) as i16);
                if sx >= l.rest.0 && sx < l.rest.0 + phys_w && sy >= top && sy < top + phys_h {
                    HTCLIENT as isize
                } else {
                    HTTRANSPARENT as isize
                }
            })
            .unwrap_or(HTTRANSPARENT as isize);
            LRESULT(hit)
        }
        WM_PAINT => {
            app::ack_paint(hwnd);
            if is_visible() {
                paint();
            }
            LRESULT(0)
        }
        WM_APP_DISMISS => {
            on_dismiss(hwnd);
            LRESULT(0)
        }
        WM_APP_LAUNCHER_MENU => {
            pump_menu();
            LRESULT(0)
        }
        WM_APP_LAUNCHER_ICONS => {
            drain_icons();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if !is_visible() {
                return LRESULT(0);
            }
            // A held Enter runs a deck command once: in-place controls keep the launcher open, and
            // the confirm scrim must not be answered by the key that opened it.
            let repeat = lp.0 & (1 << 30) != 0;
            if repeat && wp.0 as u16 == VK_RETURN.0 && with_app(|a| a.launcher.view()) == Some(View::Deck) {
                return LRESULT(0);
            }
            if key_down(wp.0 as u16) {
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
            }
        }
        // F10 is a system key: Shift+F10 opens the context menu.
        WM_SYSKEYDOWN if wp.0 as u16 == VK_F10.0 => {
            if is_visible() {
                open_actions();
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if is_visible() {
                char_input(wp.0 as u16);
            }
            LRESULT(0)
        }
        WM_IME_STARTCOMPOSITION | WM_IME_ENDCOMPOSITION => {
            let composing = msg == WM_IME_STARTCOMPOSITION;
            with_app(|a| a.launcher.ime_composing = composing);
            // SAFETY: default composition window handling of our own message.
            let result = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            if is_visible() {
                if composing {
                    paint();
                } else {
                    // After the committed characters, so the row never flashes in between.
                    app::invalidate(hwnd);
                }
            }
            result
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            if is_visible() {
                let (x, y) = dip();
                lbutton_down(hwnd, x, y, msg == WM_LBUTTONDBLCLK);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if is_visible() {
                lbutton_up(hwnd);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // Capture taken away mid-gesture: keep wherever the window got to, drop a pin drag
            // and the click the press was holding.
            with_app(|a| {
                let l = &mut a.launcher;
                l.dragging_text = false;
                l.pin_press = None;
                l.pin_drag = None;
                l.pending_click = None;
                l.tile_fx.press.release_all();
                if l.visible && l.tile_fx.is_moving() {
                    kick(l, hwnd);
                }
            });
            end_drag();
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            if is_visible() {
                let (x, y) = dip();
                rbutton_down(x, y);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if is_visible() {
                let (x, y) = dip();
                mouse_move(hwnd, x, y);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if is_visible() {
                on_wheel(i32::from((wp.0 >> 16) as i16));
            }
            LRESULT(0)
        }
        WM_TIMER => {
            on_timer(hwnd, wp.0);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // Borrow-free: this re-enters from inside `with_app` (menu show/dismiss).
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                app::post(hwnd, WM_APP_DISMISS);
            } else if is_visible() {
                start_caret(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            signal(Signal::CloseButton);
            hide();
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::{TaskbarMode, ThemeName};

    const USER: &str = "Sam Doe";

    fn measure(s: &str, f: Font) -> f32 {
        let per = match f {
            Font::MonoBig => 13.0,
            Font::Small => 6.2,
            _ => 7.0,
        };
        s.chars().count() as f32 * per
    }

    fn measure_prefix(s: &str, idx: usize, f: Font) -> f32 {
        measure(&s.chars().take(idx).collect::<String>(), f)
    }

    fn make_item(title: &str, cat: LauncherCategory, action: LauncherAction) -> LauncherItem {
        LauncherItem { title: title.into(), subtitle: "sub".into(), category: cat, score: 10, action }
    }

    fn app_item(title: &str, path: &str) -> LauncherItem {
        let action = LauncherAction::LaunchApp { path: path.into(), args: None };
        LauncherItem { subtitle: path.into(), ..make_item(title, LauncherCategory::App, action) }
    }

    fn apps(n: usize) -> Vec<LauncherItem> {
        (0..n).map(|i| app_item(&format!("App {i}"), &format!(r"C:\Apps\{i}.exe"))).collect()
    }

    fn copy(text: &str) -> LauncherAction {
        LauncherAction::CopyText(text.into())
    }

    fn answer(kind: AnswerKind) -> LauncherAnswer {
        let (source, source_label, result, result_label, note) = match kind {
            AnswerKind::Calculation => ("2+2*8", "", "18", "", ""),
            AnswerKind::Currency => ("100", "USD", "92.13", "EUR", "ER-API · 1 Dec"),
            AnswerKind::Translation => ("hello", "English", "cześć", "Polski", "Google Translate"),
        };
        LauncherAnswer {
            kind,
            source: source.into(),
            source_label: source_label.into(),
            result: result.into(),
            result_label: result_label.into(),
            note: note.into(),
            pending: false,
            stale: false,
        }
    }

    fn answer_items(a: &LauncherAnswer, rows: usize) -> Vec<LauncherItem> {
        let text = if a.pending { "" } else { a.result.as_str() };
        let mut items = vec![make_item("answer", LauncherCategory::Currency, copy(text))];
        items.extend(apps(rows));
        items
    }

    fn pin_tiles(n: usize) -> Vec<PinTile> {
        (0..n)
            .map(|i| {
                let path = format!(r"C:\Pins\Tool {i}.lnk");
                let action = LauncherAction::LaunchApp { path: path.clone(), args: None };
                PinTile { title: format!("Tool {i}"), action, icon: Some(path) }
            })
            .collect()
    }

    fn recent_tiles(n: usize) -> Vec<RecentTile> {
        (0..n)
            .map(|i| {
                let path = format!(r"C:\Recent\Tool {i}.lnk");
                let action = LauncherAction::LaunchApp { path: path.clone(), args: None };
                RecentTile { title: format!("Recent {i}"), action, icon: Some(path), when: "5 min ago".into(), frequent: false }
            })
            .collect()
    }

    /// `n` apps spread over the alphabet, already A–Z.
    fn catalog_apps(n: usize) -> Vec<CatalogApp> {
        let mut out: Vec<CatalogApp> = (0..n)
            .map(|i| {
                let name = format!("{}app {i:02}", (b'A' + (i % 26) as u8) as char);
                CatalogApp { target: format!(r"C:\Start\{name}.lnk"), name, packaged: false, last_used: None, uses: 0 }
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    #[derive(Default)]
    struct Fixture {
        cfg: Config,
        mode: LauncherMode,
        tab: AppsTab,
        query: &'static str,
        items: Vec<LauncherItem>,
        answer: Option<LauncherAnswer>,
        selected: usize,
        glance: Option<Glance>,
        locked: bool,
        icons: IconMap,
        live: LiveControl,
        confirm: Option<LauncherItem>,
        toast: Option<(&'static str, bool)>,
        pins: Vec<PinTile>,
        recents: Vec<RecentTile>,
        az: Vec<CatalogApp>,
        grid_sel: usize,
        az_sel: usize,
        fade_old: Vec<Cmd>,
        /// `(out_alpha, in_alpha, in_offset)`.
        fade: Option<(f32, f32, f32)>,
        /// Blink phase: the caret is hidden.
        caret_off: bool,
        /// Every OS replacement off (footer "Desktop: Companion ›").
        companion: bool,
        /// Selection pill in view space.
        pill: Option<Rect>,
        /// Pixel scroll of the list.
        scroll: Option<f32>,
        /// Window rim and search field aura frames.
        aura: AuraFrame,
        search_aura: AuraFrame,
        /// Live data of the widget row (shown when `cfg` and `query` allow it).
        widgets: WidgetData,
        widget_sel: Option<WidgetId>,
        composing: bool,
    }

    impl Fixture {
        fn selecting(items: Vec<LauncherItem>, selected: usize) -> Self {
            let live = live_for(&items[selected].action);
            Self { query: "query", items, selected, live, ..Default::default() }
        }

        fn answering(a: LauncherAnswer, rows: usize, selected: usize) -> Self {
            Self { answer: Some(a.clone()), ..Self::selecting(answer_items(&a, rows), selected) }
        }

        fn apps_mode(tab: AppsTab) -> Self {
            Self {
                mode: LauncherMode::Apps,
                tab,
                pins: pin_tiles(8),
                recents: recent_tiles(3),
                az: catalog_apps(40),
                ..Default::default()
            }
        }

        fn row(&self) -> Option<Row> {
            let items = widgets::eligible(&self.cfg, view_of(self.mode, self.tab, self.query, false), self.query, self.composing);
            Row::new(items, 0, self.widget_sel, 1.0, &DesignTokens::from_config(&self.cfg))
        }

        fn build(&self) -> (Canvas<LaunchHit>, Rect) {
            let tokens = DesignTokens::from_config(&self.cfg);
            let row = self.row();
            let entries = idle_entries(&self.cfg, &self.items);
            let idle = row.as_ref().map_or(entries.clone(), |r| r.fit(entries));
            let cards = row.as_ref().map(|r| self.widgets.cards(r)).unwrap_or_default();
            let az_layout = all_apps::layout(&self.az);
            let mut view = LauncherView {
                cfg: &self.cfg,
                mode: self.mode,
                tab: self.tab,
                query: self.query,
                cursor: self.query.len(),
                selection: None,
                caret_on: !self.caret_off,
                scroll_x: 0.0,
                clip_mode: false,
                items: &self.items,
                answer: self.answer.as_ref(),
                fresh: true,
                selected: self.selected,
                scroll: 0.0,
                pill: None,
                idle: &idle,
                idle_selected: 0,
                widgets: row.as_ref().map(|row| WidgetsView {
                    row,
                    cards: &cards,
                    selected: self.widget_sel,
                    keyboard: self.widget_sel.is_some(),
                }),
                pins: &self.pins,
                recents: &self.recents,
                grid_sel: self.grid_sel,
                drag: None,
                az: &self.az,
                az_layout: &az_layout,
                az_sel: self.az_sel,
                glance: self.glance.as_ref(),
                locked: self.locked,
                confirm: self.confirm.as_ref(),
                toast: self.toast,
                user: USER,
                measure: &measure,
                measure_prefix: &measure_prefix,
                tokens: &tokens,
                icons: &self.icons,
                live: &self.live,
                hair: 1.0,
                fade: self.fade.map(|(out_alpha, in_alpha, in_offset)| FadeView {
                    old: &self.fade_old,
                    out_alpha,
                    in_alpha,
                    in_offset,
                }),
                tiles: None,
                segment: None,
                companion: self.companion,
            };
            let target = content_pill(&view);
            if let Some((list, h)) = scroll_frame(&view) {
                let mut s = SmoothScroll::default();
                s.set_max((h - list.h).max(0.0));
                if let Some(r) = target {
                    s.ensure_visible((r.y - list.y - spotlight::HEADER_H).max(0.0), r.bottom() - list.y, list.h, 0.0);
                }
                s.jump_to(s.target());
                view.scroll = s.offset();
            }
            view.pill = target.map(|r| Rect { y: r.y - view.scroll, ..r });
            if let Some(p) = self.pill {
                view.pill = Some(p);
            }
            if let Some(y) = self.scroll {
                view.scroll = y;
            }
            build(&view, None)
        }

        /// The committed display list (icons spliced in), as `paint` presents it.
        fn ui_cmds(&self) -> Vec<UiCmd> {
            let mut cmds = compose_ui_cmds(&self.build().0.cmds, &self.icons);
            cmds.extend(aura_cmds(&DesignTokens::from_config(&self.cfg), self.aura, self.search_aura));
            cmds
        }
    }

    unsafe extern "system" fn test_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        // SAFETY: default handling for a test window.
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// Hidden layered popup sized like the launcher at `dpi`, destroyed on drop.
    struct TestLayered(HWND);

    impl TestLayered {
        fn new(dpi: u32) -> Self {
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, RegisterClassExW, WNDCLASSEXW, WS_POPUP};
            // SAFETY: idempotent class registration and a hidden window owned by the test.
            unsafe {
                let hinst = GetModuleHandleW(None).unwrap();
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(test_wndproc),
                    hInstance: hinst.into(),
                    lpszClassName: w!("AetherLauncherTestLayered"),
                    ..Default::default()
                };
                let _ = RegisterClassExW(&wc);
                let hwnd = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                    w!("AetherLauncherTestLayered"),
                    w!("AetherLauncherTest"),
                    WS_POPUP,
                    0,
                    0,
                    appbar::scale_px(WIDTH, dpi),
                    appbar::scale_px(HEIGHT, dpi),
                    None,
                    None,
                    Some(hinst.into()),
                    None,
                );
                Self(hwnd.unwrap())
            }
        }
    }

    impl Drop for TestLayered {
        fn drop(&mut self) {
            // SAFETY: own window on this thread.
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0);
            }
        }
    }

    #[test]
    fn caret_blink_presents_a_dirty_rect_never_a_full_frame() {
        use aether_ui::dirty::Dirty;
        let mut f = Fixture { query: "notes", ..Default::default() };
        let on = f.ui_cmds();
        f.caret_off = true;
        let off = f.ui_cmds();
        let full_px = i64::from(appbar::scale_px(WIDTH, 144)) * i64::from(appbar::scale_px(HEIGHT, 144));
        let mut diff = crate::cmd_dirty::CmdDirty::default();
        assert_eq!(diff.diff(&on, (WIDTH, HEIGHT), 1.5), Dirty::Full, "first frame");
        assert_eq!(diff.diff(&on, (WIDTH, HEIGHT), 1.5), Dirty::None, "idle repaint renders nothing");
        let Dirty::Rect(r) = diff.diff(&off, (WIDTH, HEIGHT), 1.5) else { panic!("blink must be a dirty rect") };
        assert!(r.area() * 100 < full_px, "caret only: {r:?}");

        // Real commits through `UpdateLayeredWindowIndirect`: blinks are never full 720x560 frames.
        let tokens = DesignTokens::from_config(&f.cfg);
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let window = TestLayered::new(144);
        let (w, h) = (appbar::scale_px(WIDTH, 144), appbar::scale_px(HEIGHT, 144));
        let mut surface = LayeredSurface::default();
        let mut diff = crate::cmd_dirty::CmdDirty::default();
        let mut present = |cmds: &[UiCmd]| {
            let dirty = diff.diff(cmds, (WIDTH, HEIGHT), 1.5).as_present();
            let frame = aether_ui::present::Frame { dirty, alpha: 255, ..aether_ui::present::Frame::new(w, h, 144, &tokens, cmds) };
            surface.present(&gfx, window.0, &frame).unwrap()
        };
        assert_eq!(present(&on), Presented::Full);
        for i in 0..6 {
            let out = present(if i % 2 == 0 { &off } else { &on });
            match out {
                Presented::Dirty(r) => assert!(r.area() * 100 < full_px, "blink {i}: {r:?}"),
                Presented::Full => panic!("blink {i} committed a full frame"),
            }
        }
    }

    #[test]
    fn typing_pulse_redraws_only_the_search_band_and_auras_rest_at_zero() {
        use aether_ui::dirty::Dirty;
        let mut a = AuraBloom::default();
        a.pulse();
        let mut f = Fixture { query: "no", ..Default::default() };
        let full_px = i64::from(appbar::scale_px(WIDTH, 96)) * i64::from(appbar::scale_px(HEIGHT, 96));
        let mut diff = crate::cmd_dirty::CmdDirty::default();
        diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0);
        let mut steps = 0;
        while a.step(1.0 / 60.0) {
            f.search_aura = a.frame();
            match diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0) {
                Dirty::Rect(r) => {
                    assert!(r.b <= (SEARCH_H + 14.0) as i32, "pulse {steps} leaves the search band: {r:?}");
                    assert!(r.area() * 4 < full_px, "pulse {steps}: {r:?}");
                }
                Dirty::None => {}
                Dirty::Full => panic!("pulse {steps} redrew the whole launcher"),
            }
            steps += 1;
        }
        assert!(steps > 10);
        // Settled: no aura command at all, and the caret blink stays a dirty rect.
        f.search_aura = a.frame();
        assert_eq!(a.frame().intensity, 0.0);
        assert!(aura_cmds(&DesignTokens::from_config(&f.cfg), AuraFrame::default(), a.frame()).is_empty());
        diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0);
        f.caret_off = true;
        assert!(matches!(diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0), Dirty::Rect(_)));
        // The boot sweep draws clamped rounded strokes only (zero circles).
        let boot = aura_cmds(&DesignTokens::from_config(&f.cfg), AuraFrame { intensity: 1.0, angle_deg: 30.0, bloom: 1.0 }, AuraFrame { intensity: 1.0, angle_deg: 0.0, bloom: 0.5 });
        assert_eq!(boot.len(), 6);
        for c in &boot {
            let UiCmd::GradStrokeRect { rect, radius, .. } = c else { panic!("unexpected {c:?}") };
            assert!(*radius <= 0.4 * rect.w.min(rect.h) + 1e-3);
        }
    }

    #[test]
    fn window_picker_menu_offers_wm_actions_but_never_experimental_ones_for_games() {
        use aether_wm::WinAction as W;
        let all = window_actions(false);
        assert!(all.iter().any(|(_, _, a)| *a == W::ToggleTopmost) && all.iter().any(|(_, _, a)| *a == W::Center));
        assert!(all.iter().any(|(_, _, a)| matches!(a, W::Opacity(_))) && all.iter().any(|(_, _, a)| *a == W::ToggleBorderless));
        let game = window_actions(true);
        assert!(game.iter().all(|(_, _, a)| matches!(a, W::ToggleTopmost | W::Center)), "{game:?}");
        let item = window_items(&[PickerWindow { hwnd: 77, app: "notes".into(), title: "Notes".into() }], "")[0].clone();
        let m = row_menu(&item, &Config::default());
        assert!(m.cmds.iter().any(|c| matches!(c, MenuCmd::Window(77, W::Center))));
        assert!(m.cmds.iter().any(|c| matches!(c, MenuCmd::Window(77, W::ToggleTopmost))));
    }

    #[test]
    fn pill_glide_and_list_scroll_stay_inside_their_regions() {
        use aether_ui::dirty::Dirty;
        let items: Vec<LauncherItem> = apps(30);
        let mut f = Fixture::selecting(items, 0);
        let list = results_rect(None, f.build().0.hits.iter().any(|_| false));
        let row = |y: f32| Rect::new(list.x, y, list.w, ROW_H);
        f.pill = Some(row(list.y + 30.0));
        let mut diff = crate::cmd_dirty::CmdDirty::default();
        diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0);
        // A glide step moves the pill by a few DIPs: only around the pill is redrawn.
        f.pill = Some(row(list.y + 36.0));
        let Dirty::Rect(r) = diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0) else { panic!("pill step must be dirty") };
        // The pill's old and new place, plus at most the one row drawn right after it.
        assert!(r.height() <= (2.0 * ROW_H) as i32 && r.t >= list.y as i32 && r.b <= (list.y + 36.0 + ROW_H + 2.0) as i32, "{r:?}");
        // Scrolling the list never dirties the search bar or the footer.
        f.scroll = Some(20.0);
        match diff.diff(&f.ui_cmds(), (WIDTH, HEIGHT), 1.0) {
            Dirty::Rect(r) => assert!(r.t >= (BODY_Y - 2.0) as i32 && r.b <= (FOOTER_Y + 2.0) as i32, "{r:?}"),
            Dirty::Full => {}
            Dirty::None => panic!("scroll must redraw the list"),
        }
    }

    fn texts(c: &Canvas<LaunchHit>) -> Vec<&str> {
        c.cmds
            .iter()
            .filter_map(|cmd| match cmd {
                Cmd::Text { text, .. } => Some(&**text),
                _ => None,
            })
            .collect()
    }

    fn text_cmd<'a>(c: &'a Canvas<LaunchHit>, want: &str) -> (Rect, Font, u32) {
        let found = c.cmds.iter().find_map(|cmd: &'a Cmd| match cmd {
            Cmd::Text { text, rect, font, color, .. } if &**text == want => Some((*rect, *font, *color)),
            _ => None,
        });
        found.unwrap_or_else(|| panic!("no text {want:?}"))
    }

    fn strokes(c: &Canvas<LaunchHit>) -> Vec<f32> {
        c.cmds.iter().filter_map(|cmd| if let Cmd::Stroke { radius, .. } = cmd { Some(*radius) } else { None }).collect()
    }

    fn is_chrome(h: &LaunchHit) -> bool {
        matches!(
            h,
            LaunchHit::InputBox
                | LaunchHit::Lock
                | LaunchHit::Segment(_)
                | LaunchHit::Glance(_)
                | LaunchHit::FooterWindows
                | LaunchHit::FooterAether
                | LaunchHit::FooterPower
                | LaunchHit::FooterDesktop
        )
    }

    fn assert_clean_hits(c: &Canvas<LaunchHit>) {
        for (i, (r1, h1)) in c.hits.iter().enumerate() {
            assert!(r1.x >= 0.0 && r1.right() <= WIDTH + 0.5, "{h1:?} {r1:?}");
            assert!(r1.y >= 0.0 && r1.bottom() <= HEIGHT + 0.5, "{h1:?} {r1:?}");
            for (r2, h2) in &c.hits[i + 1..] {
                let overlap = r1.intersect(r2).is_some_and(|o| o.w > 0.5 && o.h > 0.5);
                assert!(!overlap, "{h1:?} {r1:?} overlaps {h2:?} {r2:?}");
            }
        }
    }

    /// Every rounded shape keeps `radius <= 0.4 * min(w, h)`; transforms never scale.
    fn assert_geometry(c: &Canvas<LaunchHit>) {
        for cmd in &c.cmds {
            match cmd {
                Cmd::Fill { rect, radius, .. }
                | Cmd::Stroke { rect, radius, .. }
                | Cmd::BitmapRounded { rect, radius, .. } => {
                    assert!(*radius <= 0.4 * rect.w.min(rect.h) + 0.01, "radius {radius} on {rect:?}");
                }
                Cmd::PushTransform { scale, .. } => assert_eq!(*scale, 1.0, "no root scale"),
                _ => {}
            }
        }
    }

    // ---------- Modes, views, toggling ----------

    #[test]
    fn mode_hotkeys_open_switch_or_hide() {
        use LauncherMode::{Apps, Spotlight};
        assert_eq!(toggle_step(false, Spotlight, Apps), ToggleStep::Open);
        assert_eq!(toggle_step(false, Apps, Apps), ToggleStep::Open);
        assert_eq!(toggle_step(true, Apps, Apps), ToggleStep::SameMode);
        assert_eq!(toggle_step(true, Spotlight, Apps), ToggleStep::Switch);
        assert_eq!(toggle_step(true, Apps, Spotlight), ToggleStep::Switch);
    }

    #[test]
    fn typing_escalates_to_results_in_either_mode() {
        use LauncherMode::{Apps, Spotlight};
        assert_eq!(view_of(Spotlight, AppsTab::AllApps, "", false), View::Deck);
        assert_eq!(view_of(Apps, AppsTab::Pinned, "", false), View::Pinned);
        assert_eq!(view_of(Apps, AppsTab::AllApps, "  ", false), View::AllApps);
        assert_eq!(view_of(Apps, AppsTab::Pinned, "c", false), View::Results);
        assert_eq!(view_of(Apps, AppsTab::AllApps, "", true), View::Results);
        assert_eq!(view_of(Spotlight, AppsTab::Pinned, "x", false), View::Results);
    }

    #[test]
    fn both_modes_share_one_fixed_size() {
        let mut l = Launcher { rest: (100, 100), ..Default::default() };
        l.monitor.dpi = 96;
        for mode in [LauncherMode::Apps, LauncherMode::Spotlight] {
            l.mode = mode;
            let r = rest_rect(&l);
            assert_eq!((r.right - r.left, r.bottom - r.top), (720, 560));
        }
        let pinned = Fixture::apps_mode(AppsTab::Pinned).build().0;
        let deck = Fixture { items: apps(9), ..Default::default() }.build().0;
        for c in [pinned, deck] {
            let Cmd::Fill { rect, .. } = &c.cmds[0] else { panic!("root first") };
            assert_eq!(*rect, Rect::new(0.0, 0.0, WIDTH, HEIGHT));
        }
    }

    #[test]
    fn placeholders_follow_the_mode() {
        let (c, _) = Fixture::apps_mode(AppsTab::Pinned).build();
        assert!(texts(&c).contains(&"Search apps"));
        let (c, _) = Fixture { items: apps(3), ..Default::default() }.build();
        assert!(texts(&c).contains(&"Search apps, files, commands…"));
    }

    #[test]
    fn every_view_in_every_theme_is_calm() {
        for theme in ThemeName::all() {
            let cfg = Config { theme: *theme, ..Default::default() };
            let fixtures = [
                Fixture { cfg: cfg.clone(), items: apps(9), ..Default::default() },
                Fixture { cfg: cfg.clone(), ..Fixture::apps_mode(AppsTab::Pinned) },
                Fixture { cfg: cfg.clone(), az_sel: 30, ..Fixture::apps_mode(AppsTab::AllApps) },
                Fixture { cfg: cfg.clone(), ..Fixture::selecting(apps(14), 3) },
                Fixture { cfg: cfg.clone(), ..Fixture::answering(answer(AnswerKind::Currency), 6, 2) },
            ];
            for f in fixtures {
                let (c, _) = f.build();
                let chrome = c.hits.iter().filter(|(_, h)| is_chrome(h)).count();
                assert!(chrome <= 7, "{theme:?}: {chrome} primary controls at rest");
                assert!(strokes(&c).is_empty(), "{theme:?}: no strokes at rest");
                assert_geometry(&c);
                assert_clean_hits(&c);
                for cmd in &c.cmds {
                    if let Cmd::Text { text, font, .. } = cmd {
                        let caps = text.chars().count() > 3 && text.chars().all(|ch| ch.is_ascii_uppercase());
                        assert!(!caps, "ALL-CAPS {text:?}");
                        if f.answer.is_none() && f.row().is_none() {
                            assert_ne!(*font, Font::UiBold, "{theme:?}: bold {text:?}");
                        }
                    }
                }
            }
        }
    }

    // ---------- Apps mode ----------

    #[test]
    fn pinned_view_has_segments_pins_and_recents() {
        let (c, _) = Fixture::apps_mode(AppsTab::Pinned).build();
        let hits: Vec<&LaunchHit> = c.hits.iter().map(|(_, h)| h).collect();
        assert_eq!(hits.iter().filter(|h| matches!(h, LaunchHit::Pin(_))).count(), 8);
        assert_eq!(hits.iter().filter(|h| matches!(h, LaunchHit::Recent(_))).count(), 3);
        assert!(hits.contains(&&LaunchHit::Segment(AppsTab::Pinned)));
        assert!(hits.contains(&&LaunchHit::Segment(AppsTab::AllApps)));
        let all = texts(&c);
        assert!(all.contains(&"Pinned") && all.contains(&"All apps") && all.contains(&"Recent"));
        assert_eq!(text_cmd(&c, "Pinned").2, c.pal.text, "active segment");
        assert_eq!(text_cmd(&c, "All apps").2, c.pal.muted);
        // The pill sits on the selected pin.
        let pin = apps::pin_rect(0);
        assert!(c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, color, .. } if *rect == pin && *color == c.pal.pill_hover)));
    }

    #[test]
    fn all_apps_lists_letters_and_follows_the_selection() {
        let mut f = Fixture::apps_mode(AppsTab::AllApps);
        let (c, _) = f.build();
        let layout = all_apps::layout(&f.az);
        let jumps = c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Jump(_))).count();
        assert_eq!(jumps, layout.sections.len());
        f.az_sel = 39;
        let (c, _) = f.build();
        let list = all_apps::list_rect();
        let row = c.hits.iter().find(|(_, h)| *h == LaunchHit::App(39)).expect("last app scrolled into view").0;
        assert!(row.y >= list.y && row.bottom() <= list.bottom() + 0.5, "{row:?}");
        assert!(c.hits.iter().all(|(_, h)| *h != LaunchHit::App(0)), "first app scrolled away");
    }

    #[test]
    fn apps_mode_opens_on_the_all_apps_grid() {
        assert_eq!(AppsTab::default(), AppsTab::AllApps);
        assert_eq!(AppsTab::ALL, [AppsTab::AllApps, AppsTab::Pinned]);
        assert_eq!(AppsTab::ALL.map(AppsTab::label), ["All apps", "Pinned"]);
        assert!(segment_rect(AppsTab::AllApps).x < segment_rect(AppsTab::Pinned).x, "segments follow ALL");
        assert_eq!(view_of(LauncherMode::Apps, AppsTab::default(), "", false), View::AllApps);
        let (c, _) = Fixture::apps_mode(AppsTab::default()).build();
        assert_eq!(text_cmd(&c, "All apps").2, c.pal.text, "active segment");
        assert_eq!(text_cmd(&c, "Pinned").2, c.pal.muted);
        // A grid of tiles: five per row, each with a 44 DIP icon slot.
        let tiles: Vec<Rect> = c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::App(_))).map(|(r, _)| *r).collect();
        assert!(tiles.len() >= all_apps::GRID_COLS, "{}", tiles.len());
        let first_row = tiles.iter().filter(|r| (r.y - tiles[0].y).abs() < 0.5).count();
        assert!(first_row <= all_apps::GRID_COLS);
        assert!(tiles.iter().all(|r| r.w > all_apps::GRID_ICON && r.h <= all_apps::CELL_H + 0.5));
        // Icons still loading sit on a squircle well, never bare.
        let well = |r: &Rect, radius: f32| (r.w - all_apps::GRID_ICON).abs() < 0.01 && radius > 0.0;
        assert!(c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, radius, color } if well(rect, *radius) && *color == c.pal.pill_bg)));
    }

    #[test]
    fn grid_pill_tracks_the_selected_tile_and_icons_preload_by_row() {
        let f = Fixture { az_sel: 7, ..Fixture::apps_mode(AppsTab::AllApps) };
        let layout = all_apps::layout(&f.az);
        let cell = layout.cell_rect(7).unwrap();
        let (c, _) = f.build();
        let tile = c.hits.iter().find(|(_, h)| *h == LaunchHit::App(7)).expect("selected tile drawn").0;
        assert!((tile.x - cell.x).abs() < 0.01 && (tile.w - cell.w).abs() < 0.01);
        // The selection pill is the tile itself.
        let near = |a: &Rect| (a.x - tile.x).abs() + (a.y - tile.y).abs() + (a.w - tile.w).abs() + (a.h - tile.h).abs() < 0.01;
        assert!(c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, color, .. } if near(rect) && *color == c.pal.pill_hover)));
        let mut l = Launcher { catalog: Some(AppsCatalog { apps: f.az.clone(), generation: 1 }), az_layout: layout, az_sel: 3, ..Default::default() };
        l.tab = AppsTab::AllApps;
        l.mode = LauncherMode::Apps;
        let wanted = wanted_icons(&l, View::AllApps, &[], &[], &[]);
        assert!(!wanted.is_empty() && wanted.iter().all(|(_, dip)| *dip == all_apps::GRID_ICON));
        assert_eq!(wanted[0].0, f.az[3].target, "selection first");
        // Only rows near the viewport (one row of slack) are requested.
        let list = all_apps::list_rect();
        for (path, _) in &wanted {
            let i = f.az.iter().position(|a| &a.target == path).unwrap();
            let r = l.az_layout.cell_rect(i).unwrap();
            assert!(r.y <= list.h + all_apps::CELL_H && r.bottom() >= -all_apps::CELL_H, "{i} {r:?}");
        }
        assert!(wanted.len() < f.az.len());
    }

    // ---------- Pointer: drag anywhere ----------

    fn armed(hit: Option<LaunchHit>, double_click: bool) -> Launcher {
        let mut l = Launcher { rest: (100, 100), ..Default::default() };
        let drag = MoveDrag::with_threshold(POINT { x: 500, y: 500 }, rest_rect(&l), (4, 4));
        arm_press(&mut l, hit, (40.0, 300.0), double_click, drag);
        l
    }

    #[test]
    fn presses_defer_their_click_except_text_and_shift_pin_drags() {
        use LaunchHit as H;
        let kind = |hit: Option<H>, text_empty, shift, view, confirming| press_kind(hit.as_ref(), text_empty, shift, view, confirming);
        assert_eq!(kind(Some(H::InputBox), false, false, View::Results, false), PressKind::TextDrag);
        assert_eq!(kind(Some(H::InputBox), true, false, View::AllApps, false), PressKind::Deferred);
        assert_eq!(kind(Some(H::Pin(2)), true, true, View::Pinned, false), PressKind::PinReorder(2));
        assert_eq!(kind(Some(H::Pin(2)), true, false, View::Pinned, false), PressKind::Deferred);
        assert_eq!(kind(None, true, false, View::Pinned, true), PressKind::CancelConfirm);
        assert_eq!(kind(None, true, false, View::Pinned, false), PressKind::Deferred);
        for hit in [
            H::Segment(AppsTab::Pinned),
            H::Lock,
            H::App(4),
            H::Recent(0),
            H::Row(1),
            H::Answer,
            H::Idle(0),
            H::Jump(2),
            H::WebSearch,
            H::FooterWindows,
            H::FooterAether,
            H::FooterPower,
            H::FooterDesktop,
        ] {
            assert_eq!(kind(Some(hit.clone()), true, false, View::AllApps, false), PressKind::Deferred, "{hit:?}");
            assert_eq!(kind(Some(hit.clone()), false, true, View::Results, false), PressKind::Deferred, "{hit:?}");
        }
    }

    #[test]
    fn a_press_anywhere_arms_both_a_move_and_its_click() {
        use LaunchHit as H;
        for hit in [H::App(3), H::Pin(1), H::Segment(AppsTab::Pinned), H::FooterAether, H::InputBox] {
            let l = armed(Some(hit.clone()), false);
            assert!(l.move_drag.is_some_and(|d| !d.is_moving()), "{hit:?}");
            assert_eq!(l.pending_click, Some((hit.clone(), (40.0, 300.0), false)));
            let tile = matches!(hit, H::App(_) | H::Pin(_));
            assert_eq!(!l.tile_fx.press.is_empty(), tile, "press feedback only on tiles: {hit:?}");
        }
        // Empty space: a move, no click.
        let l = armed(None, false);
        assert!(l.move_drag.is_some() && l.pending_click.is_none());
        // A double click never moves the window; it stays a click.
        let l = armed(Some(H::App(3)), true);
        assert!(l.move_drag.is_none());
        assert_eq!(l.pending_click, Some((H::App(3), (40.0, 300.0), true)));
    }

    #[test]
    fn dragging_past_the_threshold_moves_instead_of_clicking() {
        let mut l = armed(Some(LaunchHit::App(3)), false);
        // Jitter inside the drag rectangle keeps the click.
        assert_eq!(move_step(&mut l, POINT { x: 502, y: 499 }, |r| r), Some(MoveStep::Pending));
        assert!(l.pending_click.is_some() && !l.moving());
        assert_eq!(l.rest, (100, 100));
        // Past it the press is a move: the click is dropped and the window follows.
        let Some(MoveStep::Moved(r)) = move_step(&mut l, POINT { x: 540, y: 520 }, |r| r) else { panic!("must move") };
        assert_eq!((r.left, r.top), (140, 120));
        assert!(l.pending_click.is_none() && l.moving());
        assert_eq!(l.rest, (140, 120));
        // Coming back near the grab point is still a move.
        assert!(matches!(move_step(&mut l, POINT { x: 500, y: 500 }, |r| r), Some(MoveStep::Moved(_))));
        assert!(l.pending_click.is_none());
        // Without an armed move nothing happens (text and Shift+pin drags).
        let mut idle = Launcher::default();
        assert_eq!(move_step(&mut idle, POINT { x: 900, y: 900 }, |r| r), None);
    }

    // ---------- Results ----------

    #[test]
    fn selection_wraps() {
        let mut sel = 0;
        step_selection(-1, 5, &mut sel);
        assert_eq!(sel, 4);
        step_selection(1, 5, &mut sel);
        assert_eq!(sel, 0);
        step_selection(1, 0, &mut sel);
        assert_eq!(sel, 0);
    }

    #[test]
    fn results_viewport_sits_below_any_answer() {
        let cases = [
            (None, 64.0),
            (Some(AnswerKind::Calculation), 156.0),
            (Some(AnswerKind::Currency), 156.0),
            (Some(AnswerKind::Translation), 180.0),
        ];
        for (kind, top) in cases {
            let a = kind.map(answer);
            let r = results_rect(a.as_ref(), false);
            assert_eq!((r.y, r.bottom()), (top, BODY_BOTTOM));
            assert!(results_rect(a.as_ref(), true).right() < DIVIDER_X);
        }
    }

    #[test]
    fn rows_are_one_calm_column_under_sentence_case_headers() {
        let f = Fixture::selecting(apps(12), 0);
        let (c, text_r) = f.build();
        assert_eq!((text_r.x, text_r.y), (48.0, 8.0));
        let rows: Vec<_> = c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Row(_))).collect();
        assert!(rows.len() >= 9, "{}", rows.len());
        assert!(rows.iter().all(|(r, _)| r.w == WIDTH - 16.0 && r.h <= ROW_H));
        let all = texts(&c);
        assert_eq!(all.iter().filter(|t| **t == "Applications").count(), 1);
        // No per-row category column, no path in any app row, no strokes.
        assert!(!all.contains(&"Application"));
        assert!(all.iter().all(|t| !t.contains(r":\")));
        assert!(strokes(&c).is_empty());
        assert_clean_hits(&c);
    }

    #[test]
    fn selection_is_a_fill_never_bold() {
        for selected in [0, 3, 7] {
            let (c, _) = Fixture::selecting(apps(12), selected).build();
            for i in 0..8 {
                assert_eq!(text_cmd(&c, &format!("App {i}")).1, Font::Ui, "row {i} with {selected} selected");
            }
            let row = c.hits.iter().find(|(_, h)| *h == LaunchHit::Row(selected)).unwrap().0;
            let filled = c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, color, .. } if *rect == row && *color == c.pal.pill_hover));
            assert!(filled, "pill on row {selected}");
        }
    }

    #[test]
    fn grouped_results_get_one_header_per_section() {
        let mut items = apps(2);
        let display = LauncherAction::OpenSystemSetting("ms-settings:display".into());
        items.insert(1, make_item("Display", LauncherCategory::Settings, display));
        items.push(make_item("clip", LauncherCategory::Clipboard, copy("text")));
        let mut l = Launcher::default();
        l.input.set("d");
        l.apply_results(items, None, false);
        let titles: Vec<&str> = l.items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["App 0", "App 1", "Display", "clip"]);
        let (c, _) = Fixture { items: l.items.clone(), query: "d", ..Default::default() }.build();
        let all = texts(&c);
        for header in ["Applications", "System settings", "Clipboard"] {
            assert_eq!(all.iter().filter(|t| **t == header).count(), 1, "{header}");
        }
    }

    #[test]
    fn rows_below_an_answer_start_under_their_header() {
        let (c, _) = Fixture::answering(answer(AnswerKind::Currency), 6, 2).build();
        let row = c.hits.iter().find(|(_, h)| *h == LaunchHit::Row(1)).unwrap().0;
        assert_eq!(row.y, 156.0 + spotlight::HEADER_H);
    }

    #[test]
    fn destructive_and_power_actions_need_confirmation() {
        assert!(needs_confirmation(&LauncherAction::KillProcess(1234)));
        assert!(needs_confirmation(&LauncherAction::RunDebloat));
        assert!(!needs_confirmation(&LauncherAction::LensCapture));
        for p in [PowerAction::SignOut, PowerAction::Restart, PowerAction::Shutdown] {
            assert!(needs_confirmation(&power_ui::launcher_action(p)), "{p:?}");
        }
        for p in [PowerAction::Lock, PowerAction::Sleep, PowerAction::Hibernate] {
            assert!(!needs_confirmation(&power_ui::launcher_action(p)), "{p:?}");
        }
    }

    #[test]
    fn shell_owned_actions_never_reach_the_engine() {
        assert!(shell_owned(&LauncherAction::ToggleWinKey));
        assert!(shell_owned(&LauncherAction::OpenHub(HubTab::Metrics)));
        assert!(shell_owned(&LauncherAction::OpenSettings));
        assert!(shell_owned(&LauncherAction::ToggleDock));
        assert!(!shell_owned(&LauncherAction::OpenUrl("https://example.com".into())));
        for item in control_items().iter().chain(&media_items()) {
            assert!(!shell_owned(&item.action), "{:?}", item.action);
            assert!(!needs_confirmation(&item.action), "{:?}", item.action);
        }
    }

    fn control_items() -> Vec<LauncherItem> {
        use LauncherAction as A;
        [
            A::AdjustMouseScroll(6),
            A::AdjustMouseScroll(u32::MAX),
            A::AdjustMouseSpeed(12),
            A::ToggleEnhancePointerPrecision,
            A::ToggleWindowsTheme,
            A::SetDisplayRefresh { device: r"\\.\DISPLAY2".into(), hz: 144 },
        ]
        .map(|a| make_item("Control", LauncherCategory::Settings, a))
        .into()
    }

    fn media_items() -> Vec<LauncherItem> {
        let path = r"D:\Shots\boss.png".to_string();
        vec![
            make_item("boss.png", LauncherCategory::Media, LauncherAction::CopyMediaFile(path.clone())),
            make_item("Convert", LauncherCategory::Media, LauncherAction::ConvertMedia { path, format: "webp".into() }),
        ]
    }

    /// One item per dedicated preview plus generic ones.
    fn all_items() -> Vec<LauncherItem> {
        let mut items = control_items();
        items.extend(media_items());
        items.extend([
            make_item("Settings", LauncherCategory::Settings, LauncherAction::OpenSettings),
            make_item("Wi-Fi", LauncherCategory::Settings, LauncherAction::OpenSystemSetting("ms-settings:network-wifi".into())),
            make_item("Quest", LauncherCategory::Game, LauncherAction::LaunchGame("steam://rungameid/1".into())),
            make_item("Dock", LauncherCategory::Command, LauncherAction::ToggleDock),
            make_item("42", LauncherCategory::Calculator, copy("42")),
            make_item("😀 grin", LauncherCategory::Emoji, copy("😀")),
            make_item("clip", LauncherCategory::Clipboard, copy("text")),
            app_item("Notepad", r"C:\Windows\notepad.exe"),
        ]);
        items
    }

    fn live_for(action: &LauncherAction) -> LiveControl {
        match action {
            LauncherAction::AdjustMouseScroll(_) => LiveControl::Scroll(3),
            LauncherAction::AdjustMouseSpeed(_) => LiveControl::Speed(10),
            LauncherAction::ToggleEnhancePointerPrecision => LiveControl::Precision(true),
            LauncherAction::ToggleWindowsTheme => LiveControl::DarkTheme(true),
            LauncherAction::SetDisplayRefresh { .. } => {
                LiveControl::Refresh { current: 120, rates: vec![240, 165, 144, 120, 100, 60] }
            }
            _ => LiveControl::Unknown,
        }
    }

    #[test]
    fn detail_pane_opens_only_for_controls_and_text() {
        let items = all_items();
        for selected in 0..items.len() {
            let (c, _) = Fixture::selecting(items.clone(), selected).build();
            let divided = c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { rect, .. } if rect.x == DIVIDER_X && rect.w == 1.0));
            let it = &items[selected];
            let want = preview_spec(it, &LiveControl::Unknown, &Config::default()).is_some()
                || matches!(it.category, LauncherCategory::Clipboard | LauncherCategory::Snippet);
            assert_eq!(divided, want, "{:?}", it.category);
            assert_clean_hits(&c);
            assert_geometry(&c);
            // Rows half-scrolled at the viewport edge are clipped to the body.
            let mut clips: Vec<Rect> = Vec::new();
            for cmd in &c.cmds {
                match cmd {
                    Cmd::PushClip(r) => clips.push(*r),
                    Cmd::PopClip => drop(clips.pop()),
                    _ => {}
                }
                let Cmd::Text { rect, text, .. } = cmd else { continue };
                let bottom = clips.iter().fold(rect.bottom(), |b, clip| b.min(clip.bottom()));
                assert!(rect.right() <= WIDTH || rect.y < SEARCH_H, "{text:?} {rect:?}");
                assert!(bottom <= FOOTER_Y || rect.y >= FOOTER_Y, "{text:?} {rect:?} crosses the footer");
                if divided && rect.y > SEARCH_H && rect.y < FOOTER_Y {
                    assert!(rect.right() <= DIVIDER_X || rect.x >= DETAIL.x, "{text:?} crosses the divider");
                }
            }
        }
    }

    #[test]
    fn subtitles_hide_apps_and_shorten_paths() {
        let sub = |cat, subtitle: &str| {
            display_subtitle(&LauncherItem { subtitle: subtitle.into(), ..make_item("x", cat, copy("x")) })
        };
        assert_eq!(sub(LauncherCategory::App, r"C:\Apps\a.exe"), "");
        assert_eq!(sub(LauncherCategory::File, r"C:\Users\me\Work\Reports"), r"…\Work\Reports");
        assert_eq!(sub(LauncherCategory::Folder, r"D:\Shots"), r"…\Shots");
        assert_eq!(sub(LauncherCategory::Folder, r"C:\"), "");
        assert_eq!(sub(LauncherCategory::Game, r"D:\Games\Elden Ring"), r"…\Games\Elden Ring");
        assert_eq!(sub(LauncherCategory::Command, "Terminate all processes"), "Terminate all processes");
    }

    #[test]
    fn lock_is_muted_at_rest_and_accent_when_locked() {
        for locked in [false, true] {
            let f = Fixture { locked, ..Fixture::selecting(apps(1), 0) };
            let (c, _) = f.build();
            let (glyph, ink) = if locked { ("\u{E840}", c.pal.accent) } else { ("\u{E718}", c.pal.muted) };
            let (rect, _, color) = text_cmd(&c, glyph);
            assert_eq!((rect, color), (Rect::new(676.0, 14.0, 28.0, 28.0), ink));
            assert!(c.hits.iter().any(|(r, h)| *h == LaunchHit::Lock && *r == rect));
        }
    }

    #[test]
    fn calculation_and_currency_cards_show_two_halves() {
        let (c, _) = Fixture::answering(answer(AnswerKind::Currency), 12, 0).build();
        let card = c.hits.iter().find(|(_, h)| *h == LaunchHit::Answer).unwrap().0;
        assert_eq!(card, Rect::new(8.0, 64.0, 704.0, 84.0));
        assert_eq!(text_cmd(&c, "100").1, Font::MonoBig);
        assert!(text_cmd(&c, "92.13").0.x > WIDTH * 0.5);
        assert_eq!(text_cmd(&c, "EUR · ER-API · 1 Dec").2, c.pal.muted);
        assert!(c.hits.iter().any(|(_, h)| matches!(h, LaunchHit::Row(_))));
        assert!(!c.hits.iter().any(|(_, h)| *h == LaunchHit::Row(0)), "items[0] is the card");
        assert_clean_hits(&c);

        let stale = LauncherAnswer { stale: true, ..answer(AnswerKind::Currency) };
        let (c, _) = Fixture::answering(stale, 2, 1).build();
        assert_eq!(text_cmd(&c, "EUR · ER-API · 1 Dec").2, c.pal.warn);

        let long = LauncherAnswer { result: "9".repeat(40), ..answer(AnswerKind::Calculation) };
        let (c, _) = Fixture::answering(long, 0, 0).build();
        assert_eq!(text_cmd(&c, &"9".repeat(40)).1, Font::UiBold);
        assert!(texts(&c).contains(&"\u{E72A}"));
    }

    #[test]
    fn translation_card_never_moves_the_rows() {
        let row_tops = |a: LauncherAnswer| {
            let (c, _) = Fixture::answering(a, 12, 0).build();
            assert_clean_hits(&c);
            let rows: Vec<f32> =
                c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Row(_))).map(|(r, _)| r.y).collect();
            rows
        };
        let done = answer(AnswerKind::Translation);
        let pending = LauncherAnswer { pending: true, result: String::new(), ..done.clone() };
        let long = LauncherAnswer { result: "bardzo długie zdanie ".repeat(40), ..done.clone() };
        let tops = row_tops(pending.clone());
        assert_eq!(tops[0], 180.0 + spotlight::HEADER_H);
        assert_eq!(row_tops(done), tops);
        assert_eq!(row_tops(long.clone()), tops);

        let (c, _) = Fixture::answering(pending, 3, 0).build();
        assert!(texts(&c).contains(&"..."));
        assert!(texts(&c).contains(&"English → Polski"));
        let (c, _) = Fixture::answering(long, 3, 0).build();
        let lines: Vec<_> = c
            .cmds
            .iter()
            .filter(|cmd| matches!(cmd, Cmd::Text { rect, font: Font::UiBold, .. } if rect.y < 172.0 && rect.y > 64.0))
            .collect();
        assert_eq!(lines.len(), ANSWER_LINES);
        let card = answer_rect(AnswerKind::Translation);
        for l in lines {
            let Cmd::Text { rect, text, .. } = l else { unreachable!() };
            assert!(rect.bottom() <= card.bottom() && measure(text, Font::UiBold) <= rect.w);
        }
    }

    #[test]
    fn wrapping_respects_width_words_and_line_cap() {
        let w = |text: &str, width: f32, n: usize| wrap(text, Font::Ui, width, n, &measure);
        assert_eq!(w("one two three", 7.0 * 7.0, 3), ["one two", "three"]);
        assert_eq!(w("  a \n b ", 700.0, 3), ["a b"]);
        assert_eq!(w("日本語日本語日本語", 7.0 * 4.0, 3), ["日本語日", "本語日本", "語"]);
        assert_eq!(w("aaaaaaaaaa", 7.0 * 4.0, 2), ["aaaa", "aaa…"]);
        assert!(w("", 100.0, 3).is_empty());
        assert_eq!(w("abc", 0.0, 2).len(), 2);
    }

    #[test]
    fn a_patch_keeps_the_selection() {
        let a = LauncherAnswer { pending: true, ..answer(AnswerKind::Translation) };
        let mut l = Launcher::default();
        l.input.set("tr hello to pl");
        l.apply_results(answer_items(&a, 10), Some(a.clone()), false);
        assert!(l.pending_selected(), "Enter is a no-op while pending");
        l.selected = 8;
        let done = LauncherAnswer { pending: false, ..a };
        l.apply_results(answer_items(&done, 10), Some(done.clone()), true);
        assert_eq!(l.selected, 8);
        assert_eq!(l.answer.as_ref(), Some(&done));
        assert!(!l.pending_selected());

        l.apply_results(apps(3), None, false);
        assert_eq!(l.selected, 0);
        assert_eq!(l.answer, None);
        l.selected = 2;
        l.apply_results(apps(1), None, true);
        assert_eq!(l.selected, 0, "clamped, never dangling");
        l.apply_results(Vec::new(), Some(done), false);
        assert_eq!(l.answer, None, "an answer always describes items[0]");
    }

    #[test]
    fn enter_runs_the_highlighted_visible_entry() {
        let mut cfg = Config::default();
        cfg.app_menu.pinned = vec![start_deck::key_ref("aether:settings")];
        // Results of an older query are still around but not on screen.
        let mut l = Launcher { items: apps(5), home: apps(9), ..Default::default() };
        assert_eq!(l.current(&cfg).unwrap().action, LauncherAction::OpenSettings);
        let entries = idle_entries(&cfg, &l.home);
        for (i, e) in entries.iter().enumerate() {
            l.idle_selected = i;
            assert_eq!(l.current(&cfg).unwrap().action, e.action);
        }
        l.idle_selected = entries.len();
        assert_eq!(l.current(&cfg), None);
        l.input.set("app");
        assert_eq!(l.current(&cfg), Some(apps(5)[0].clone()));

        // Apps mode: the pins, then the A–Z grid.
        l.input.set("");
        l.mode = LauncherMode::Apps;
        l.tab = AppsTab::Pinned;
        assert_eq!(l.current(&cfg).unwrap().action, LauncherAction::OpenSettings);
        l.tab = AppsTab::AllApps;
        let listed = catalog_apps(3);
        l.az_layout = all_apps::layout(&listed);
        l.catalog = Some(AppsCatalog { apps: listed.clone(), generation: 1 });
        l.az_sel = 2;
        assert_eq!(l.current(&cfg).unwrap().action, all_apps::action_of(&listed[2]));
    }

    #[test]
    fn empty_results_offer_a_web_search_once_final() {
        let cfg = Config::default();
        let mut l = Launcher::default();
        l.input.set("zzzz");
        assert_eq!(l.current(&cfg), None, "still searching");
        l.apply_results(Vec::new(), None, false);
        assert!(matches!(l.current(&cfg).unwrap().action, LauncherAction::OpenUrl(u) if u.ends_with("q=zzzz")));
        l.input.set("f zzzz");
        assert_eq!(l.current(&cfg), None, "prefixed modes stay local");
        assert_eq!(web_fallback("secret", true), None);

        let (c, _) = Fixture { query: "zzzz", ..Default::default() }.build();
        assert!(texts(&c).contains(&"No results"));
        assert!(c.hits.iter().any(|(_, h)| *h == LaunchHit::WebSearch));
        assert_clean_hits(&c);
    }

    #[test]
    fn footer_has_avatar_name_and_three_menus() {
        let mut f = Fixture { items: apps(9), ..Default::default() };
        let (c, _) = f.build();
        let all = texts(&c);
        assert!(all.contains(&"SD") && all.contains(&USER));
        assert!(all.contains(&"Windows") && all.contains(&"Aether") && all.contains(&"Power"));
        for want in [LaunchHit::FooterWindows, LaunchHit::FooterAether, LaunchHit::FooterPower] {
            assert!(c.hits.iter().any(|(r, h)| *h == want && r.y >= FOOTER_Y), "{want:?}");
        }
        f.glance = Some(Glance { text: "Review · in 10 min".into(), alert: false, tab: HubTab::Schedule });
        let (c, _) = f.build();
        assert!(c.hits.iter().any(|(r, h)| *h == LaunchHit::Glance(HubTab::Schedule) && r.y >= FOOTER_Y));
        assert_clean_hits(&c);
        f.toast = Some(("Copied", true));
        let (c, _) = f.build();
        assert!(texts(&c).contains(&"Copied") && !c.hits.iter().any(|(_, h)| matches!(h, LaunchHit::Glance(_))));
        assert!(!texts(&c).contains(&USER), "the toast takes the name's place");
    }

    #[test]
    fn companion_row_shows_only_with_every_replacement_off() {
        let mut f = Fixture::default();
        assert!(aether_types::OsSurfaceState::from_config(&Config::default()).all_off(), "fresh defaults are Companion");
        f.companion = true;
        let (c, _) = f.build();
        assert!(texts(&c).contains(&footer::COMPANION_LABEL));
        assert!(c.hits.iter().any(|(r, h)| *h == LaunchHit::FooterDesktop && r.y >= FOOTER_Y));
        assert_clean_hits(&c);
        f.companion = false;
        let (c, _) = f.build();
        assert!(!texts(&c).contains(&footer::COMPANION_LABEL) && !c.hits.iter().any(|(_, h)| *h == LaunchHit::FooterDesktop));
        // A toast takes the footer over.
        f.companion = true;
        f.toast = Some(("Copied", true));
        assert!(!texts(&f.build().0).contains(&footer::COMPANION_LABEL));
    }

    #[test]
    fn window_picker_lists_every_window_and_filters_by_title_or_app() {
        let wins = vec![
            PickerWindow { hwnd: 11, title: "notes.txt - Notepad".into(), app: "notepad".into() },
            PickerWindow { hwnd: 12, title: "Inbox".into(), app: "olk".into() },
            PickerWindow { hwnd: 13, title: "Scene".into(), app: "obs64".into() },
        ];
        let all = window_items(&wins, "");
        assert_eq!(all.iter().map(|i| i.action.clone()).collect::<Vec<_>>(), (11..=13).map(LauncherAction::FocusWindow).collect::<Vec<_>>(), "MRU order kept");
        assert!(all.iter().all(|i| i.category == LauncherCategory::WindowAction && shell_owned(&i.action)));
        assert_eq!(window_items(&wins, "NOTE")[0].action, LauncherAction::FocusWindow(11));
        assert_eq!(window_items(&wins, "obs")[0].action, LauncherAction::FocusWindow(13), "app name matches");
        assert!(window_items(&wins, "zzz").is_empty());
        assert_eq!(view_of(LauncherMode::Windows, AppsTab::Pinned, "", false), View::Results, "listed before typing");
        assert_eq!(primary_verb(&LauncherAction::FocusWindow(1)), "Switch to");
        // Never persisted: the variant is skipped by serde.
        assert!(serde_json::to_string(&LauncherAction::FocusWindow(1)).is_err());
    }

    #[test]
    fn window_picker_shows_its_own_empty_state_and_no_web_search() {
        let f = Fixture { mode: LauncherMode::Windows, ..Default::default() };
        let (c, _) = f.build();
        assert!(texts(&c).contains(&"No open windows"));
        assert!(!c.hits.iter().any(|(_, h)| *h == LaunchHit::WebSearch));
        let f = Fixture { mode: LauncherMode::Windows, query: "zzz", ..Default::default() };
        let (c, _) = f.build();
        assert!(texts(&c).contains(&"No matching windows") && !c.hits.iter().any(|(_, h)| *h == LaunchHit::WebSearch));
    }

    #[test]
    fn launcher_springs_settle_and_release_paced_frames() {
        let mut l = Launcher::default();
        l.set_animate(true);
        l.reveal.show();
        l.pill.to(UiRect::new(8.0, 64.0, 700.0, 44.0));
        l.pill.to(UiRect::new(8.0, 152.0, 700.0, 44.0));
        l.seg_pill.to(UiRect::new(0.0, 0.0, 90.0, 24.0));
        l.seg_pill.to(UiRect::new(90.0, 0.0, 90.0, 24.0));
        l.scroll.set_max(400.0);
        l.scroll.fling(1800.0);
        l.fade.start();
        l.tile_fx.hover(Some(2));
        l.tile_fx.press.press(2);
        l.tile_fx.press.release_all();
        l.frames = Some(pacer::subscribe(HWND::default(), RateCap::Monitor));
        let mut n = 0;
        loop {
            let reveal = l.reveal.step(1.0 / 60.0);
            let body = l.step_body(1.0 / 60.0);
            if !(reveal || body) {
                l.frames = None;
                break;
            }
            n += 1;
            assert!(n < 180, "settles within 3 s (fling + rubber band included)");
        }
        crate::control_center::pop::test_util::assert_zero_subscribers();
    }

    #[test]
    fn previews_describe_target_and_enter_verb() {
        let cfg = Config::default();
        let spec = |item: &LauncherItem| preview_spec(item, &live_for(&item.action), &cfg).expect("dedicated preview");
        let row = |s: &PreviewSpec, label: &str| s.rows.iter().find(|(l, _)| *l == label).map(|(_, v)| v.clone());

        let controls = control_items();
        for (item, current, target) in [
            (&controls[0], "3 lines", "6 lines"),
            (&controls[1], "3 lines", "One screen (Page)"),
            (&controls[2], "10", "12"),
            (&controls[3], "On", "Off"),
            (&controls[4], "Dark", "Light"),
            (&controls[5], "120 Hz", "144 Hz"),
        ] {
            let s = spec(item);
            assert_eq!(s.note, INSTANT);
            assert_eq!(row(&s, "Current").as_deref(), Some(current));
            assert_eq!(row(&s, "Set to").as_deref(), Some(target));
            assert!(!s.presets.is_empty() && s.presets.len() <= MAX_PRESETS);
        }
        assert!(row(&spec(&controls[5]), "Parameter").is_some_and(|p| p.ends_with("DISPLAY2")));

        for (item, enter, label, value) in [
            (9, "Open", "Target", "ms-settings:network-wifi"),
            (10, "Launch", "Launch URI", "steam://rungameid/1"),
            (7, "Convert", "Convert to", "WebP (lossless)"),
            (6, "Copy", "File", "boss.png"),
            (6, "Copy", "Folder", r"…\Shots"),
            (11, "Toggle", "Hotkey", "Win+Alt+D"),
        ] {
            let s = spec(&all_items()[item]);
            assert_eq!(s.enter, enter);
            assert_eq!(row(&s, label).as_deref(), Some(value));
        }
        assert!(preview_spec(&all_items()[12], &LiveControl::Unknown, &cfg).is_none());
    }

    #[test]
    fn unknown_live_state_never_claims_a_value() {
        for item in control_items() {
            let s = preview_spec(&item, &LiveControl::Unknown, &Config::default()).unwrap();
            assert!(s.rows.contains(&("Current", "Unknown".into())));
            assert!(s.presets.iter().all(|p| !p.current));
        }
    }

    #[test]
    fn presets_are_clickable_and_mark_the_live_value() {
        let (c, _) = Fixture::selecting(control_items(), 0).build();
        let presets: Vec<_> =
            c.hits.iter().filter_map(|(_, h)| if let LaunchHit::Preset(a) = h { Some(a.clone()) } else { None }).collect();
        assert_eq!(presets, [1, 3, 6, 10, u32::MAX].map(LauncherAction::AdjustMouseScroll));
        let s = preview_spec(&control_items()[0], &LiveControl::Scroll(3), &Config::default()).unwrap();
        assert_eq!(s.presets.iter().filter(|p| p.current).map(|p| p.label.as_str()).collect::<Vec<_>>(), ["3"]);
        assert!(texts(&c).contains(&INSTANT));
    }

    #[test]
    fn refresh_presets_offer_only_reported_rates_on_the_same_display() {
        let item = &control_items()[5];
        let s = preview_spec(item, &live_for(&item.action), &Config::default()).unwrap();
        assert_eq!(s.presets.len(), MAX_PRESETS);
        for p in &s.presets {
            assert!(matches!(&p.action, LauncherAction::SetDisplayRefresh { device, .. } if device == r"\\.\DISPLAY2"));
        }
    }

    #[test]
    fn media_presets_use_formats_the_converter_accepts() {
        let formats = |p: &str| media_formats(p).into_iter().map(|(l, _)| l).collect::<Vec<_>>();
        assert_eq!(formats(r"D:\a.png"), ["JPG", "White-BG", "WebP"]);
        assert_eq!(formats(r"D:\a.webp"), ["PNG", "White-BG", "JPG"]);
        assert_eq!(formats(r"D:\a.JPEG"), ["PNG", "WebP"]);
        assert!(formats(r"D:\a.mkv").is_empty());
        for (_, f) in media_formats(r"D:\a.png") {
            // Names understood by `aether_media`.
            assert!(["png", "jpg", "white_jpg", "webp"].contains(&f), "{f}");
            assert_ne!(format_label(f), f);
        }
    }

    #[test]
    fn confirmation_blocks_everything_beneath() {
        let mut f = Fixture::selecting(all_items(), 0);
        f.confirm = Some(make_item("Kill", LauncherCategory::Command, LauncherAction::KillProcess(4)));
        let (c, _) = f.build();
        let hits: Vec<_> = c.hits.iter().map(|(_, h)| h.clone()).collect();
        assert_eq!(hits, [LaunchHit::ConfirmRun, LaunchHit::ConfirmCancel]);
        assert_clean_hits(&c);
    }

    #[test]
    fn power_confirmation_names_the_action() {
        let mut f = Fixture::apps_mode(AppsTab::Pinned);
        let restart = power_ui::launcher_action(PowerAction::Restart);
        f.confirm = Some(plain_item("Restart…", LauncherCategory::Command, restart));
        let (c, _) = f.build();
        let all = texts(&c);
        assert!(all.contains(&power_ui::confirm_title(PowerAction::Restart)));
        assert!(all.contains(&power_ui::confirm_body(PowerAction::Restart)));
        assert_eq!(c.hits.len(), 2, "only Confirm and Cancel");
    }

    #[test]
    fn deck_is_calm_and_inside_the_window() {
        let f = Fixture { items: apps(20), ..Default::default() };
        let (c, _) = f.build();
        assert_clean_hits(&c);
        assert!(c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Idle(_))).count() <= 12);
        let all = texts(&c);
        for gone in ["Muted", "VPN OFF", "SHELL TOOLS", "LIVE GLANCE", "PINNED & FREQUENT"] {
            assert!(!all.iter().any(|t| t.contains(gone)), "{gone}");
        }
        assert!(all.contains(&"Suggested"));
        assert!(all.iter().all(|t| !t.contains(r":\") && !t.contains(".lnk")));
    }

    // ---------- Widget row ----------

    /// The row with `ids` at equal widths, above seven pins.
    fn widget_cfg(ids: &[WidgetId]) -> Config {
        let items = ids.iter().map(|id| LauncherWidgetItem { id: id.id().into(), weight: 1 }).collect();
        let launcher_widgets = aether_types::LauncherWidgetsConfig { enabled: true, items };
        let mut cfg = Config { launcher_widgets, ..Default::default() };
        cfg.app_menu.pinned = (0..7).map(|i| start_deck::key_ref(&format!(r"C:\Pins\Tool {i}.lnk"))).collect();
        cfg
    }

    fn widget_launcher(cfg: &Config) -> Launcher {
        let mut l = Launcher { home: apps(9), ..Default::default() };
        l.monitor.dpi = 96;
        l.reset_deck();
        assert!(l.widget_row(cfg).is_some());
        l
    }

    fn widget_hits(c: &Canvas<LaunchHit>) -> Vec<WidgetId> {
        c.hits.iter().filter_map(|(_, h)| if let LaunchHit::Widget(id) = h { Some(*id) } else { None }).collect()
    }

    fn fills(c: &Canvas<LaunchHit>, want: u32) -> Vec<Rect> {
        c.cmds.iter().filter_map(|x| if let Cmd::Fill { rect, color, .. } = x { (*color == want).then_some(*rect) } else { None }).collect()
    }

    #[test]
    fn widget_row_shows_only_for_a_raw_empty_query_without_composition() {
        let ids = [WidgetId::Schedule, WidgetId::Focus];
        let mut f = Fixture { cfg: widget_cfg(&ids), items: apps(9), ..Default::default() };
        assert_eq!(widget_hits(&f.build().0), ids);
        // What the plain deck draws, with no trace of the row.
        let mut off = Fixture { cfg: widget_cfg(&ids), items: apps(9), ..Default::default() };
        off.cfg.launcher_widgets.enabled = false;
        let plain = off.build().0;
        assert!(widget_hits(&plain).is_empty());
        let idle_rects = |c: &Canvas<LaunchHit>| {
            c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Idle(_))).map(|(r, _)| *r).collect::<Vec<_>>()
        };
        f.query = " ";
        let c = f.build().0;
        assert!(widget_hits(&c).is_empty(), "one space hides the row");
        assert_eq!(idle_rects(&c), idle_rects(&plain));
        f.query = "";
        f.composing = true;
        let c = f.build().0;
        assert!(widget_hits(&c).is_empty(), "composition hides the row");
        assert_eq!(idle_rects(&c), idle_rects(&plain));
        f.composing = false;
        f.cfg.launcher_widgets.items.clear();
        assert!(f.row().is_none(), "enabled without items is no row");
        for view in [View::Pinned, View::AllApps, View::Results] {
            assert!(widgets::eligible(&widget_cfg(&ids), view, "", false).is_empty(), "{view:?}");
        }
    }

    #[test]
    fn widgets_and_seven_pins_stay_calm_and_inside_the_body() {
        for n in 1..=WidgetId::ALL.len() {
            let ids = &WidgetId::ALL[..n];
            for sel in [None, Some(ids[n - 1])] {
                let f = Fixture { cfg: widget_cfg(ids), items: apps(20), widget_sel: sel, ..Default::default() };
                let (c, _) = f.build();
                assert_clean_hits(&c);
                assert_geometry(&c);
                let deck: Vec<_> = c
                    .hits
                    .iter()
                    .filter(|(_, h)| matches!(h, LaunchHit::Idle(_) | LaunchHit::Widget(_) | LaunchHit::WidgetPage))
                    .collect();
                assert!(deck.len() <= 12, "{n} widgets: {} hits", deck.len());
                assert!(deck.iter().all(|(r, _)| r.y >= SEARCH_H && r.bottom() <= BODY_BOTTOM + 0.5), "{deck:?}");
                let pins = idle_entries(&f.cfg, &f.items).iter().filter(|e| e.pinned).count();
                let idle = deck.iter().filter(|(_, h)| matches!(h, LaunchHit::Idle(_))).count();
                assert!(pins == 7 && idle >= pins, "pins always stay: {idle}");
            }
        }
    }

    #[test]
    fn a_selected_widget_is_the_only_highlight() {
        let ids = [WidgetId::Schedule, WidgetId::Focus];
        let mut f = Fixture { cfg: widget_cfg(&ids), items: apps(9), ..Default::default() };
        assert!(strokes(&f.build().0).is_empty(), "no outline at rest");
        f.widget_sel = Some(WidgetId::Focus);
        let row = f.row().unwrap();
        let rect = row.rect_of(WidgetId::Focus).unwrap();
        let (c, _) = f.build();
        assert_eq!(strokes(&c).len(), 1, "keyboard outline");
        assert_eq!(fills(&c, c.pal.pill_hover), [rect], "the card and no ordinary entry");
        // Between two cards the outline moves with the pill.
        let from = row.rect_of(WidgetId::Schedule).unwrap();
        f.pill = Some(Rect { x: (from.x + rect.x) * 0.5, ..rect });
        let (c, _) = f.build();
        assert_eq!(strokes(&c).len(), 1);
        assert_geometry(&c);
    }

    #[test]
    fn glance_never_repeats_a_visible_card() {
        let now = 1_700_000_000;
        let event = aether_types::CalendarEvent { title: "Standup".into(), start_epoch: now + 600, end_epoch: now + 1200, ..Default::default() };
        let schedule = aether_types::ScheduleSnapshot { next_event: Some(event), ..Default::default() };
        let data = WidgetData { schedule: schedule.into(), now, has_calendars: true, ..Default::default() };
        let footer = |ids: &[WidgetId]| {
            let mut f = Fixture { cfg: widget_cfg(ids), items: apps(9), widgets: data.clone(), ..Default::default() };
            f.glance = data.glance(&f.row().unwrap());
            f.build().0.hits.iter().any(|(_, h)| matches!(h, LaunchHit::Glance(HubTab::Schedule)))
        };
        assert!(!footer(&[WidgetId::Schedule, WidgetId::Focus]));
        assert!(footer(&[WidgetId::Focus]), "kept while no card shows the event");
    }

    #[test]
    fn enter_on_open_runs_the_first_entry_never_a_widget() {
        let cfg = widget_cfg(&WidgetId::ALL);
        let mut l = widget_launcher(&cfg);
        let first = entry_item(idle_entries(&cfg, &l.home).remove(0));
        assert_eq!(l.selected_widget(&cfg), None);
        assert_eq!(l.current(&cfg).map(|i| i.action), Some(first.action.clone()));
        // A widget never reaches the launch path (Enter and Ctrl+Shift+Enter).
        l.step_deck(&cfg, IdleKey::Up);
        assert_eq!(l.selected_widget(&cfg), Some(WidgetId::ALL[0]));
        assert!(l.widget_keyboard_focus && l.current(&cfg).is_none());
        // A query edit starts over at the first entry.
        l.input.set(" ");
        assert_eq!(l.selected_widget(&cfg), None, "hidden row, no widget");
        l.input.set("");
        l.reset_deck();
        assert_eq!((l.idle_selected, l.widget_page, l.widget_keyboard_focus), (0, 0, false));
        assert_eq!(l.current(&cfg).map(|i| i.action), Some(first.action));
    }

    #[test]
    fn arrows_walk_the_row_and_return_to_the_same_pin() {
        let cfg = widget_cfg(&WidgetId::ALL);
        let mut l = widget_launcher(&cfg);
        l.step_deck(&cfg, IdleKey::Right);
        l.step_deck(&cfg, IdleKey::Right);
        assert_eq!(l.idle_selected, 2);
        l.step_deck(&cfg, IdleKey::Up);
        for id in &WidgetId::ALL[1..] {
            l.step_deck(&cfg, IdleKey::Right);
            assert_eq!(l.selected_widget(&cfg), Some(*id));
            let row = l.widget_row(&cfg).unwrap();
            assert!(row.rect_of(*id).is_some() && row.layout.page == l.widget_page, "always on the shown page");
        }
        l.step_deck(&cfg, IdleKey::Down);
        assert_eq!((l.selected_widget(&cfg), l.idle_selected), (None, 2));
        assert!(!l.widget_keyboard_focus);
        // A click selects without the keyboard outline.
        l.select_widget(WidgetId::Focus);
        assert!(l.selected_widget(&cfg) == Some(WidgetId::Focus) && !l.widget_keyboard_focus);
    }

    #[test]
    fn a_flipped_page_never_leaves_the_selection_off_screen() {
        let mut cfg = widget_cfg(&WidgetId::ALL);
        cfg.typography.base_font_size = 20.0;
        let mut l = widget_launcher(&cfg);
        let row = l.widget_row(&cfg).unwrap();
        assert!(row.layout.page_count > 1, "large text pages the row: {:?}", row.layout);
        l.flip_page(&cfg, true);
        assert_eq!((l.widget_page, l.selected_widget(&cfg)), (1, None), "the entry selection stays");
        l.flip_page(&cfg, false);
        l.select_widget(WidgetId::ALL[0]);
        l.flip_page(&cfg, true);
        let row = l.widget_row(&cfg).unwrap();
        assert_eq!(row.layout.page, 1);
        assert_eq!(l.selected_widget(&cfg), Some(row.shown()[0]));
    }

    #[test]
    fn a_removed_widget_falls_back_to_an_entry_and_can_be_undone() {
        let mut cfg = widget_cfg(&WidgetId::ALL);
        let mut l = widget_launcher(&cfg);
        l.select_widget(WidgetId::Focus);
        let before = cfg.launcher_widgets.items.clone();
        l.widget_undo = lw::remove_widget(&mut cfg.launcher_widgets, WidgetId::Focus);
        let (entries, row) = l.deck(&cfg);
        l.reconcile_deck(entries.len(), row.as_ref());
        assert_eq!((l.selected_widget(&cfg), l.idle_selected), (None, 0));
        assert_eq!(l.pending_undo(&cfg), Some(before));
        // Typed text owns Ctrl+Z, and a later layout edit is never overwritten.
        l.input.set("a");
        assert_eq!(l.pending_undo(&cfg), None);
        l.input.set("");
        cfg.launcher_widgets.items.reverse();
        assert_eq!(l.pending_undo(&cfg), None);
    }

    #[test]
    fn stale_widget_commands_never_run() {
        use aether_types::{ControlCenterSnapshot, MediaCmd, NowPlaying, PlaybackStatus, PomodoroPhase, PomodoroSnapshot};
        use lw::WidgetAction as A;
        let playing = |title: &str, status| {
            let caps = aether_types::media_caps::PLAY_PAUSE | aether_types::media_caps::NEXT;
            let np = NowPlaying { app: "Player".into(), title: title.into(), artist: "Band".into(), status, caps, art: None, gen: 1 };
            WidgetData { cc: ControlCenterSnapshot { now_playing: Some(np), ..Default::default() }.into(), ..Default::default() }
        };
        let id = WidgetId::NowPlaying;
        let a = playing("One", PlaybackStatus::Playing);
        assert_eq!(a.resolve(&a, id, Some(A::Media(MediaCmd::Next))), Some(A::Media(MediaCmd::Next)));
        assert!(a.resolve(&a, id, None).is_some());
        for other in [playing("Two", PlaybackStatus::Playing), playing("One", PlaybackStatus::Paused), WidgetData::default()] {
            assert_eq!(a.resolve(&other, id, None), None, "another track, verb or no player");
        }
        let focus = |running| {
            let pomo = PomodoroSnapshot { phase: PomodoroPhase::Focus, remaining_secs: 60, total_secs: 1500, running };
            WidgetData { pomo, ..Default::default() }
        };
        assert_eq!(focus(true).resolve(&focus(true), WidgetId::Focus, None), Some(A::FocusPauseResume));
        assert_eq!(focus(true).resolve(&focus(false), WidgetId::Focus, None), None, "Pause never resumes");
        assert_eq!(focus(true).resolve(&WidgetData::default(), WidgetId::Focus, Some(A::FocusReset)), None);
        // 1 Hz only while the countdown runs on screen.
        let row = |ids: &[WidgetId]| Fixture { cfg: widget_cfg(ids), ..Default::default() }.row().unwrap();
        assert!(focus(true).ticks(&row(&[WidgetId::Focus])));
        assert!(!focus(false).ticks(&row(&[WidgetId::Focus])) && !focus(true).ticks(&row(&[WidgetId::Schedule])));
    }

    #[test]
    fn focus_reset_is_confirmed_and_widget_menus_split_actions_from_layout() {
        let reset = LauncherAction::RunCommand(widgets::FOCUS_RESET.into());
        assert!(needs_confirmation(&reset));
        assert_eq!(confirm_copy(&plain_item("Reset timer", LauncherCategory::Command, reset)).0, "Reset the focus timer?");
        let cfg = widget_cfg(&WidgetId::ALL);
        let card = WidgetData::default().card(WidgetId::Focus, 200.0);
        let actions = card.menu.len();
        let m = widgets::menu_model(lw::widget_menu(&card, &cfg.launcher_widgets, 1));
        assert!(matches!(m.entries[actions], MenuEntry::Separator));
        assert_eq!(m.entries.iter().filter(|e| matches!(e, MenuEntry::Separator)).count(), 1);
        assert!(m.cmds.iter().all(|c| matches!(c, MenuCmd::Widget(_))));
        let undo = MenuModel::default().with_widget_undo(true);
        assert_eq!(undo.cmds, [MenuCmd::WidgetUndo]);
        assert!(MenuModel::default().with_widget_undo(false).cmds.is_empty());
    }

    #[test]
    fn only_the_modal_popover_has_a_border() {
        let mut f = Fixture::selecting(all_items(), 0);
        f.cfg.appearance.corner_radius = 12.0;
        f.cfg.appearance.pill_radius = 5.0;
        assert!(strokes(&f.build().0).is_empty(), "no strokes at rest");
        f.confirm = Some(make_item("Kill", LauncherCategory::Command, LauncherAction::KillProcess(4)));
        assert_eq!(strokes(&f.build().0), [12.0], "modal popover only");
        f.cfg.appearance.surface_style = SurfaceStyle::Oled;
        let (c, _) = f.build();
        assert_eq!(c.pal, DesignTokens::from_config(&f.cfg).palette);
        assert_eq!(shadow_radius(&DesignTokens::from_config(&f.cfg), 144), 27);
    }

    #[test]
    fn root_is_opaque_except_for_glass() {
        for theme in ThemeName::all() {
            for style in [SurfaceStyle::Matte, SurfaceStyle::Elevated, SurfaceStyle::Oled, SurfaceStyle::Glass] {
                let mut f = Fixture { cfg: Config { theme: *theme, ..Default::default() }, ..Default::default() };
                f.cfg.appearance.surface_style = style;
                let (c, _) = f.build();
                let Cmd::Fill { rect, color, .. } = &c.cmds[0] else { panic!("root first") };
                assert_eq!(*rect, Rect::new(0.0, 0.0, 720.0, 560.0));
                let want = if style == SurfaceStyle::Glass { c.pal.panel_bg } else { c.pal.panel_bg | 0xFF };
                assert_eq!(*color, want);
            }
        }
    }

    #[test]
    fn mode_switch_fades_through_without_scaling() {
        assert_eq!(fade_color(0x1122_33FF, 0.4), 0x1122_3366);
        assert_eq!(fade_color(0x1122_3380, 0.0), 0x1122_3300);
        let old = vec![Cmd::Fill { rect: Rect::new(20.0, 120.0, 40.0, 40.0), radius: 8.0, color: 0x1122_33FF }];
        let f = Fixture { fade_old: old, fade: Some((0.4, 0.5, 4.0)), ..Fixture::apps_mode(AppsTab::Pinned) };
        let (c, _) = f.build();
        assert!(c.cmds.iter().any(|cmd| matches!(cmd, Cmd::Fill { color: 0x1122_3366, .. })), "old body at out alpha");
        let rises = c.cmds.iter().any(|cmd| matches!(cmd, Cmd::PushTransform { scale, dy, .. } if *scale == 1.0 && *dy == 4.0));
        assert!(rises, "new body rises, translate only");
        assert_geometry(&c);
        // Hits stay at rest geometry and belong to the new body only.
        assert_eq!(c.hits.iter().filter(|(_, h)| matches!(h, LaunchHit::Pin(_))).count(), 8);
    }

    // ---------- Menus ----------

    fn labels(m: &MenuModel) -> Vec<String> {
        m.entries
            .iter()
            .map(|e| match e {
                MenuEntry::Action { label, .. } => label.clone(),
                MenuEntry::Separator => "-".into(),
            })
            .collect()
    }

    fn assert_menu_ids(m: &MenuModel) {
        let ids: Vec<u32> = m
            .entries
            .iter()
            .filter_map(|e| if let MenuEntry::Action { id, .. } = e { Some(id.0) } else { None })
            .collect();
        assert_eq!(ids, (0..m.cmds.len() as u32).collect::<Vec<_>>());
        assert!(!matches!(m.entries.last(), Some(MenuEntry::Separator)));
    }

    #[test]
    fn app_menu_offers_the_full_win32_set() {
        let mut cfg = Config::default();
        let item = app_item("Foo", r"C:\Start\Foo.lnk");
        let m = row_menu(&item, &cfg);
        assert_menu_ids(&m);
        assert_eq!(labels(&m), ["Open", "Run as administrator", "Pin", "Add to Dock", "Open file location", "-", "Uninstall"]);
        let admin = LauncherAction::LaunchAppAdmin { path: r"C:\Start\Foo.lnk".into() };
        assert!(m.cmds.contains(&MenuCmd::Run { title: "Foo".into(), action: admin }));
        let uninstall = matches!(m.cmds.last(), Some(MenuCmd::Run { action: LauncherAction::OpenSystemSetting(u), .. }) if u == "ms-settings:appsfeatures");
        assert!(uninstall);

        cfg.app_menu.pinned.push(start_deck::key_ref(r"C:\Start\Foo.lnk"));
        cfg.dock.pin_apps.push(r"c:\start\foo.LNK".into());
        cfg.preferred_file_manager = r"C:\Tools\Files.exe".into();
        let l = labels(&row_menu(&item, &cfg));
        assert_eq!(l[2..5], ["Unpin", "Remove from Dock", "Open in Files"]);

        // A full grid has no room, so pinning would have no visible effect.
        cfg.app_menu.pinned = (0..apps::MAX_PINS).map(|i| start_deck::key_ref(&format!("aether:{i}"))).collect();
        assert!(!labels(&row_menu(&item, &cfg)).contains(&"Pin".to_string()));
    }

    #[test]
    fn packaged_apps_hide_rows_without_effect() {
        let cfg = Config::default();
        let item = app_item("Calculator", r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App");
        let m = row_menu(&item, &cfg);
        assert_menu_ids(&m);
        assert_eq!(labels(&m), ["Open", "Pin", "-", "Uninstall"]);
    }

    #[test]
    fn destructive_rows_come_last_in_danger_ink() {
        let item = make_item("chrome.exe", LauncherCategory::Command, LauncherAction::KillProcess(7));
        let m = row_menu(&item, &Config::default());
        assert_menu_ids(&m);
        let Some(MenuEntry::Action { label, danger, .. }) = m.entries.last() else { panic!() };
        assert!(*danger && label == "End process");
        assert!(matches!(m.cmds.last(), Some(MenuCmd::Run { action, .. }) if needs_confirmation(action)));
    }

    #[test]
    fn answer_menu_copies_and_swaps() {
        let cfg = Config::default();
        let item = |t: &str| make_item("answer", LauncherCategory::Currency, copy(t));
        let a = answer(AnswerKind::Currency);
        let m = answer_menu(&item("92.13"), &a);
        assert_menu_ids(&m);
        assert_eq!(labels(&m), ["Copy result", "Copy \"source = result\"", "-", "Swap"]);
        assert!(matches!(&m.cmds[1], MenuCmd::Run { action, .. } if *action == copy("100 USD = 92.13 EUR")));
        let MenuCmd::Query(q) = &m.cmds[2] else { panic!() };
        assert_eq!(aether_launcher::web_mode(q, &cfg), Some(LauncherCategory::Currency), "{q}");

        let a = answer(AnswerKind::Translation);
        let q = swapped_query(&a).unwrap();
        assert_eq!(q, "tr:en cześć");
        assert_eq!(aether_launcher::web_mode(&q, &cfg), Some(LauncherCategory::Translation));
        let auto = LauncherAnswer { source_label: "Auto-detect".into(), ..a.clone() };
        assert_eq!(swapped_query(&auto), None);
        let pending = LauncherAnswer { pending: true, ..a };
        assert!(answer_menu(&item(""), &pending).cmds.is_empty(), "nothing to copy yet");
        assert_eq!(labels(&answer_menu(&item("18"), &answer(AnswerKind::Calculation))).len(), 2);
        assert_eq!(lang_code_of("中文(繁體)").and_then(|c| translate::lang_code(&c)), Some("zh-TW"));
    }

    #[test]
    fn shell_menu_reuses_the_tray_and_adds_lock_pc() {
        let m = shell_menu(&Config::default());
        assert_menu_ids(&m);
        let l = labels(&m);
        let lock = l.iter().position(|x| x == "Lock PC").unwrap();
        assert_eq!(l[lock + 1], "-");
        assert!(l.last().unwrap().starts_with("Exit"));
        assert!(!m.cmds.contains(&MenuCmd::Tray(TrayCommand::Launcher)));
        assert!(!m.cmds.contains(&MenuCmd::TrayExtra(TrayExtra::AppMenu)), "opening itself does nothing");
        assert!(!m.cmds.contains(&MenuCmd::TrayExtra(TrayExtra::RestoreTaskbar)));
        for tab in HubTab::ALL {
            assert!(m.cmds.contains(&MenuCmd::Tray(TrayCommand::Hub(*tab))), "{tab:?}");
        }
        assert!(m.cmds.contains(&MenuCmd::LockPc));

        let mut cfg = Config::default();
        cfg.desktop.taskbar_mode = TaskbarMode::AutoHide;
        let m = shell_menu(&cfg);
        assert_menu_ids(&m);
        assert!(m.cmds.contains(&MenuCmd::TrayExtra(TrayExtra::RestoreTaskbar)));
    }

    #[test]
    fn footer_power_rows_are_gated_like_the_confirm_scrim() {
        let m = footer::power_menu(aether_types::PowerCaps { sleep: true, hibernate: false });
        let actions = m.entries.iter().filter(|e| matches!(e, MenuEntry::Action { .. }));
        for (e, cmd) in actions.zip(&m.cmds) {
            let (MenuEntry::Action { danger, .. }, MenuCmd::Power(p)) = (e, cmd) else { panic!("{cmd:?}") };
            assert_eq!(*danger, p.needs_confirm(), "{p:?}");
            let confirm = power_ui::gate(*p) == power_ui::Gate::Confirm;
            assert_eq!(confirm, needs_confirmation(&power_ui::launcher_action(*p)), "{p:?}");
        }
    }

    // ---------- Auto-hide ----------

    #[test]
    fn locked_blur_keeps_unlocked_hides_and_menus_never_hide() {
        let now = Instant::now();
        let away = Fg::foreign(0x77);
        let mut l = Launcher::default();
        assert_eq!(l.policy.0.kind, Kind::Launcher);
        assert_eq!(l.policy.0.clone().on(Signal::Deactivated, away, now), Verdict::Hide);

        l.policy.0.on(Signal::MenuOpened, Fg::SELF, now);
        assert_eq!(l.policy.0.on(Signal::Deactivated, Fg::MENU, now), Verdict::Stay);
        assert_eq!(l.policy.0.on(Signal::MenuClosed, Fg::SELF, now), Verdict::Stay);

        l.policy.0.on(Signal::LockToggled, Fg::SELF, now);
        assert_eq!(l.policy.0.on(Signal::Deactivated, away, now), Verdict::Stay);
        assert_eq!(l.policy.0.on(Signal::HotkeyToggle, away, now), Verdict::Focus);
        assert_eq!(l.policy.0.on(Signal::RunExclusive, away, now), Verdict::Hide);
        assert_eq!(l.policy.0.on(Signal::Escape, Fg::SELF, now), Verdict::Hide);
        assert!(!l.policy.0.locked);
    }

    // ---------- Icons ----------

    fn bitmap(key: u64) -> BitmapData {
        BitmapData { key, width: 2, height: 2, bgra: vec![0xFFu8; 16].into() }
    }

    #[test]
    fn icons_are_spliced_zero_copy_beneath_overlays() {
        let path = r"C:\Windows\notepad.exe";
        let mut f = Fixture::selecting(vec![app_item("Notepad", path)], 0);
        f.icons.insert(path.into(), bitmap(ICON_KEY | 1));
        f.confirm = Some(make_item("Kill", LauncherCategory::Command, LauncherAction::KillProcess(4)));
        let (c, _) = f.build();
        let scrim = ThemePalette::with_alpha(c.pal.panel_bg, 0xB8);
        let ui = compose_ui_cmds(&c.cmds, &f.icons);
        let drawn: Vec<usize> =
            ui.iter().enumerate().filter(|(_, u)| matches!(u, UiCmd::Bitmap { .. })).map(|(i, _)| i).collect();
        assert_eq!(drawn.len(), 1);
        for i in &drawn {
            let UiCmd::Bitmap { bitmap, .. } = &ui[*i] else { unreachable!() };
            assert!(std::sync::Arc::ptr_eq(&bitmap.bgra, &f.icons[path].bgra));
        }
        let modal = ui.iter().position(|u| matches!(u, UiCmd::FillRect { color, .. } if *color == scrim)).unwrap();
        assert!(drawn.iter().all(|i| *i < modal));
        let depth = |want: fn(&UiCmd) -> bool| ui.iter().filter(|u| want(u)).count();
        assert_eq!(depth(|u| matches!(u, UiCmd::PushClip(_))), depth(|u| matches!(u, UiCmd::PopClip)));
    }

    #[test]
    fn media_thumbnail_fits_the_pane_with_round_corners() {
        let mut f = Fixture::selecting(media_items(), 0);
        let id = thumb_id(r"D:\Shots\boss.png");
        let bgra = vec![0u8; 320 * 180 * 4].into();
        f.icons.insert(id.clone(), BitmapData { key: THUMB_KEY, width: 320, height: 180, bgra });
        let (c, _) = f.build();
        let r = c
            .cmds
            .iter()
            .find_map(|cmd| match cmd {
                Cmd::BitmapRounded { rect, path, .. } if *path == id => Some(*rect),
                _ => None,
            })
            .unwrap();
        assert!((r.w / r.h - 320.0 / 180.0).abs() < 0.01);
        assert!(r.x >= DETAIL.x && r.bottom() <= FOOTER_Y);
        assert!(compose_ui_cmds(&c.cmds, &f.icons).iter().any(|u| matches!(u, UiCmd::BitmapRounded { .. })));
    }

    #[test]
    fn bitmap_key_spaces_are_disjoint() {
        let icon = CachedIcon { id: 0x000A_0001, width: 1, height: 1, bgra: vec![0u8; 4].into() };
        assert_eq!(icon_bitmap(&icon).key & THUMB_KEY, 0);
        assert_ne!(thumb_bitmap_key(r"D:\a.png", 1) & THUMB_KEY, 0);
        assert_ne!(thumb_bitmap_key(r"D:\a.png", 1), thumb_bitmap_key(r"D:\a.png", 2));
    }

    #[test]
    fn icon_requests_put_the_selection_first_and_dedupe() {
        let items = vec![app_item("a", r"C:\a.exe"), app_item("wt", "wt.exe"), app_item("b", r"C:\b.exe")];
        let layout = spotlight::layout(&items, 0);
        assert_eq!(row_icon_paths(&items, &layout, 0.0, 400.0, 2), [r"C:\b.exe", r"C:\a.exe"]);
        assert!(row_icon_paths(&[], &spotlight::layout(&[], 0), 0.0, 400.0, 0).is_empty());
    }

    // ---------- Window ----------

    #[test]
    fn rest_is_centred_on_the_cursor_monitor_or_the_remembered_fraction() {
        let work = RECT { left: -1920, top: 0, right: 0, bottom: 1040 };
        let mon = Monitor { name: r"\\.\DISPLAY2".into(), rect: RECT { bottom: 1080, ..work }, work, primary: false, dpi: 96 };
        assert_eq!(rest_for(&mon, (720, 560), None), (-1920 + 600, 240));
        // Saved on another monitor: the same relative spot here.
        let size = (720, 440);
        let saved = SavedPos { monitor: r"\\.\DISPLAY1".into(), fx: 0.25, fy: 0.5 };
        assert_eq!(rest_for(&mon, size, Some(&saved)), (-1920 + 480, 520));
        // Mostly off-screen there: back to the centre.
        let off = SavedPos { fx: 0.95, ..saved };
        assert_eq!(rest_for(&mon, size, Some(&off)), (-1920 + 600, 300));
    }

    #[test]
    fn empty_space_press_arms_a_move_but_text_and_rows_keep_their_gestures() {
        let mut l = Launcher::default();
        l.rest = (100, 100);
        l.monitor.dpi = 96;
        let r = rest_rect(&l);
        assert_eq!((r.right - r.left, r.bottom - r.top), (720, 560));
        let mut d = MoveDrag::with_threshold(POINT { x: 300, y: 300 }, r, (4, 4));
        assert_eq!(d.update(POINT { x: 301, y: 301 }), MoveStep::Pending, "a click is still a click");
        l.move_drag = Some(d);
        assert!(!l.moving(), "below the threshold blur still dismisses");
        assert!(matches!(d.update(POINT { x: 340, y: 300 }), MoveStep::Moved(m) if m.left == 140));
        l.move_drag = Some(d);
        assert!(l.moving());
        let f = Fixture::selecting(apps(3), 0);
        let (c, text) = f.build();
        assert_eq!(hit_test(&c.hits, (text.x + 4.0, text.y + 4.0)), Some(LaunchHit::InputBox));
        assert!(c.hits.iter().any(|h| matches!(h.1, LaunchHit::Row(_))));
        assert_eq!(hit_test(&c.hits, (WIDTH - 4.0, HEIGHT * 0.6)), None, "margin beside rows is empty space");
    }

    #[test]
    fn ctrl_k_offers_reset_position_only_after_a_move() {
        let names = |m: &MenuModel| {
            m.entries
                .iter()
                .filter_map(|e| match e {
                    MenuEntry::Action { label, .. } => Some(label.clone()),
                    MenuEntry::Separator => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(names(&MenuModel::default().with_reset_position(false)).is_empty());
        let m = MenuModel::default().with_reset_position(true);
        assert_eq!(names(&m), ["Reset position"]);
        assert_eq!(m.cmds, [MenuCmd::ResetPosition]);
    }
}
