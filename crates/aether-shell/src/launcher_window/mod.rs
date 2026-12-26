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
mod actions;
mod input;
mod menu;
mod render;
#[cfg(test)]
mod tests;

pub use actions::{drain_icons, engine_updated, execute_selected, launched, pump_menu, run_search, search_ready};
pub use render::{display_subtitle, shell_owned, FadeView, LauncherView, LiveControl};
#[cfg(test)]
pub use render::build;
use actions::*;
use input::*;
use menu::*;
use render::*;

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
    IDC_SIZEALL, SWP_NOACTIVATE, SW_HIDE, SW_SHOWNA, WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_GETOBJECT,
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
pub use self::apps::relative_time;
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
/// Bitmap key space of store icons (small sequential ids) on the shared render target.
const ICON_KEY: u64 = 0x4C49_0000_0000_0000;
/// `GetDriveTypeW` result for mapped network drives.
const DRIVE_REMOTE: u32 = 4;
/// Toast when Windows refuses to hand over the keyboard twice.
const FOCUS_REFUSED: &str = "Windows kept the keyboard in another app. Press the shortcut again.";

#[derive(Debug, Clone, PartialEq)]
pub enum LaunchHit {
    InputBox,
    Actions,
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

// ---------- Window Creation, Visibility, Search & Execution ----------

pub fn create() -> windows::core::Result<HWND> {
    let hwnd = app::create_window(
        w!("AetherShellLauncher"),
        w!("Snow Launcher"),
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
    // SAFETY: query only. The shared Dock path restores asynchronously after dismissal.
    let alive = unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(target)).as_bool() };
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
    let is_own = [w_all.bar, hwnd].contains(&foreground)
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

fn elements(l: &Launcher, view: View, c: &Canvas<LaunchHit>, place: ((i32, i32), f32)) -> aether_ui::uia::Tree {
    let mut tree = crate::scene::uia_tree("Snow launcher", &c.cmds, &c.hits, place, |h| describe_hit(l, view, h));
    // A tile scrolled half out of view has no label to read; it comes back when scrolled to.
    tree.nodes.retain(|n| !n.guessed || n.info.role != aether_ui::uia::Role::Item);
    tree
}

/// What a screen reader says about a launcher target. The search box keeps the keyboard, so the
/// chosen entry is reported as focused, as in other search boxes.
fn describe_hit(l: &Launcher, view: View, h: &LaunchHit) -> Option<aether_ui::uia::Info> {
    use aether_ui::uia::{Info, Role};
    let list = matches!(view, View::Results);
    let chosen = match h {
        LaunchHit::Answer => list && l.selected == 0,
        LaunchHit::Row(i) => l.selected == *i,
        LaunchHit::Idle(i) => l.deck_nav.selection == lw::DeckSelection::Entry(*i),
        LaunchHit::Widget(id) => l.deck_nav.selection == lw::DeckSelection::Widget(*id),
        LaunchHit::Pin(i) => view == View::Pinned && l.grid_sel == *i,
        LaunchHit::App(i) => view == View::AllApps && l.az_sel == *i,
        LaunchHit::Segment(t) => l.tab == *t,
        _ => false,
    };
    Some(match h {
        LaunchHit::InputBox => Info {
            name: Some("Search".into()),
            role: Role::Edit,
            value: Some(l.input.text().to_string()),
            ..Info::default()
        },
        LaunchHit::Segment(_) => Info { role: Role::Item, selected: chosen, ..Info::default() },
        LaunchHit::Row(i) if l.items.get(*i).is_some() => {
            let item = &l.items[*i];
            let name = [item.title.as_str(), item.subtitle.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
            Info { name: Some(name), role: Role::Item, selected: chosen, focused: chosen, ..Info::default() }
        }
        LaunchHit::Row(_) | LaunchHit::Answer | LaunchHit::Idle(_) | LaunchHit::Widget(_) | LaunchHit::Pin(_) | LaunchHit::Recent(_) | LaunchHit::App(_) => {
            Info { role: Role::Item, selected: chosen, focused: chosen, ..Info::default() }
        }
        LaunchHit::Lock => Info { name: Some("Keep the launcher open".into()), ..Info::default() },
        LaunchHit::FooterAether => Info { name: Some("Snow Settings".into()), ..Info::default() },
        LaunchHit::FooterWindows => Info { name: Some("Windows Settings".into()), ..Info::default() },
        LaunchHit::FooterPower => Info { name: Some("Power".into()), ..Info::default() },
        LaunchHit::WidgetPage => Info { name: Some("Next widgets".into()), ..Info::default() },
        _ => Info::default(),
    })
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
            let ai = app::shared().ai.lock().clone();
            let glance = start_deck::glance(&ai);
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
        aether_ui::uia::publish(hwnd, || {
            let m = shadow_margin_px(dpi);
            elements(l, view_kind, &canvas, ((m, m), dpi as f32 / 96.0))
        });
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
