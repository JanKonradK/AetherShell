//! Hub popup window: placement, animation, input and action dispatch (layouts live in `hub_ui`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use aether_system as sys;
use aether_types::{ActionId, BarEdge, ClipboardContentKind, DesignTokens, HubTab, PomodoroPhase};
use aether_ui::overlay::menu::{MenuEntry, MenuOutcome, MenuState};
use aether_ui::overlay::tooltip::TipSide;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use aether_ui::motion::{self as anim, ease_out_cubic, preset, Anim, Spring};
use aether_ui::motion::{FadeThrough, FlingTracker, PressFeedback, SmoothScroll};
use aether_ui::pacer::{self, FrameToken, RateCap, WM_AETHER_FRAME};
use aether_ui::present::RectPx;
use crate::app::{self, with_app, App, Toast};
use crate::appbar;
use crate::autohide::{self, AutoHide, Fg, FgClass, Signal, Verdict};
use crate::d2d::Layered;
use crate::hub_ui::{self, FilesFilter, HubAction, HubView, MediaFilter, MenuRow, ShotOp};
use crate::input::TextInput;
use crate::ole_drag::{self, ClipPayload, DragResult, DragThumb};
use crate::overlay_window;
use crate::scene::{hit_region, hit_test, slider_pct, Cmd, Font, Rect};
use crate::window_move::{self, MoveDrag, MoveStep, SavedPos, WindowState};
use crate::worker::{self, VolTarget, WM_APP_DISMISS, WM_APP_HUB_MENU, WM_APP_REDRAW};

const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_TICK: usize = 1;
/// One-shot: a precision-touchpad gesture ended (no delta for [`FLING_IDLE_MS`]) → fling.
const TIMER_FLING: usize = 4;
const FLING_IDLE_MS: u32 = 60;
/// Smallest hit region that counts as a card for press feedback (DIPs).
const CARD_MIN: (f32, f32) = (96.0, 40.0);
/// Header tooltip delay.
const TIMER_TIP: usize = 3;
/// Context menu action ids start here; `id - base` indexes `Hub.menu_actions`.
const MENU_BASE: u32 = 0x4800;
const TIP_WARM: Duration = Duration::from_millis(800);
const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
/// `WM_APP_DISMISS` wParam: posted by the foreground hook (else by `WM_ACTIVATE`).
const DISMISS_FROM_HOOK: usize = 1;

/// Menu popup HWND (identity for `FgClass::OwnMenu`), readable without borrowing `App`.
static HUB_MENU_HWND: AtomicIsize = AtomicIsize::new(0);
/// The single out-of-context `EVENT_SYSTEM_FOREGROUND` hook (0 = none).
static FG_HOOK: AtomicIsize = AtomicIsize::new(0);
/// Coalesces hook posts until `WM_APP_DISMISS` runs.
static DISMISS_PENDING: AtomicBool = AtomicBool::new(false);
static HUB_HWND: AtomicIsize = AtomicIsize::new(0);
const ARM_WINDOW: Duration = Duration::from_secs(3);
/// Scroll distance per wheel notch in DIPs.
const WHEEL_STEP: f32 = 64.0;

struct Drag {
    target: VolTarget,
    track: Rect,
    pct: u8,
}

pub struct Hub {
    pub surface: Layered,
    pub tab: HubTab,
    pub visible: bool,
    /// Window that had focus before the hub took it.
    pub previous: HWND,
    hits: Vec<(Rect, HubAction)>,
    mouse: Option<(f32, f32)>,
    armed: Option<(u32, Instant)>,
    input: TextInput,
    focused: bool,
    /// Pixel-snapped content scroll.
    scroll: SmoothScroll,
    /// Content height of the last build, for scroll limits.
    content: f32,
    toast: Option<Toast>,
    motion: WinMotion,
    /// Paced frames (`WM_AETHER_FRAME`) while anything moves; `None` at rest (0 Hz).
    frames: Option<FrameToken>,
    /// Tab-switch content cross-fade.
    fade: FadeThrough,
    /// Rail highlight gliding between tab indices.
    rail: Spring,
    /// Captures hero cross-fade after a new capture (0 → 1).
    hero: Anim,
    /// Window move by the header / empty background.
    move_drag: Option<MoveDrag>,
    /// DPI the window was moved onto (`WM_DPICHANGED`); `None` follows the bar's monitor.
    dpi: Option<u32>,
    /// Saved position from `state.toml`; loaded on first show.
    saved: Option<Option<SavedPos>>,
    /// Resting position of the window.
    rest: RECT,
    vu: HashMap<String, f32>,
    drag: Option<Drag>,
    files_filter: FilesFilter,
    media_tab: MediaFilter,
    media_preview: Option<String>,
    obs_profile: Option<String>,
    obs_collection: Option<String>,
    selected_paths: Vec<String>,
    select_anchor: Option<String>,
    /// Armed OLE drag: `Some(path)` from a file/folder item, `None` from the selection toolbar,
    /// plus the button-down point used for the drag threshold.
    file_drag: Option<(Option<String>, (f32, f32))>,
    ole_dragging: bool,
    /// Set once an OLE drag ran, so the matching button-up does not also count as a click.
    did_ole_drag: bool,
    /// Explorer-style selection change deferred from a card press to its release.
    pending_click: Option<(String, PendingClick)>,
    /// Auto-hide + session lock policy.
    policy: AutoHide,
    /// Action behind each context menu row (`ActionId - MENU_BASE`).
    menu_actions: Vec<HubAction>,
    /// Header button under the pointer (tooltip target).
    tip_hover: Option<HubAction>,
    tip_warm_until: Option<Instant>,
    /// Precision-touchpad deltas of the current gesture (fling on release).
    fling: FlingTracker,
    wheel_at: Option<Instant>,
    /// Press tint on the card under the pointer (tint only: cards never scale).
    press: PressFeedback<u64>,
    pressed: Option<Rect>,
}

/// Selection change applied on button-up (so a press can still start a drag).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingClick {
    /// Ctrl+click: toggle the card.
    Toggle,
    /// Plain click on a card inside a multi-selection: collapse to that card.
    Collapse,
}

/// Hub open/close motion: a WINDOW spring on open (scale 0.975 → 1, 10 DIP slide) and a 140 ms
/// ease-out on close (scale → 0.985, 4 DIP slide). `p` is the shown fraction.
#[derive(Debug, Clone, Copy)]
struct WinMotion {
    open: Spring,
    /// Close progress: `(seconds elapsed, p at the start)`.
    close: Option<(f32, f32)>,
}

const OPEN_SLIDE_DIP: f32 = 10.0;
const CLOSE_SLIDE_DIP: f32 = 4.0;
const CLOSE_SECS: f32 = 0.14;
/// Captures hero cross-fade rate (≈ 250 ms).
const RATE_HERO: f32 = 12.0;

impl Default for WinMotion {
    fn default() -> Self {
        // Starts fully closed.
        Self { open: preset::WINDOW.spring(0.0), close: Some((CLOSE_SECS, 0.0)) }
    }
}

impl WinMotion {
    /// Shown fraction in `0..=1` (spring overshoot is clamped).
    fn p(&self) -> f32 {
        let p = match self.close {
            Some((t, p0)) => p0 * (1.0 - ease_out_cubic((t / CLOSE_SECS).clamp(0.0, 1.0))),
            None => self.open.value(),
        };
        p.clamp(0.0, 1.0)
    }

    fn go(&mut self, shown: bool, animate: bool) {
        if shown {
            let from = if self.close.is_some() { self.p() } else { self.open.value() };
            self.close = None;
            self.open.snap(from);
            if animate {
                self.open.set(1.0);
            } else {
                self.open.snap(1.0);
            }
        } else if animate {
            self.close = Some((0.0, self.p()));
        } else {
            self.close = Some((CLOSE_SECS, 0.0));
            self.open.snap(0.0);
        }
    }

    /// Advances by `dt`; returns whether it is still moving.
    fn step(&mut self, dt: f32) -> bool {
        match &mut self.close {
            Some((t, _)) => {
                *t = (*t + dt.clamp(0.0, anim::MAX_DT)).min(CLOSE_SECS);
                if *t >= CLOSE_SECS {
                    self.open.snap(0.0);
                }
                *t < CLOSE_SECS
            }
            None => self.open.step(dt),
        }
    }

    fn settled(&self) -> bool {
        match self.close {
            Some((t, _)) => t >= CLOSE_SECS,
            None => self.open.settled(),
        }
    }

    fn alpha(&self) -> u8 {
        (self.p() * 255.0).round() as u8
    }

    /// Slide away from the resting position in DIPs.
    fn offset(&self) -> f32 {
        let slide = if self.close.is_some() { CLOSE_SLIDE_DIP } else { OPEN_SLIDE_DIP };
        slide * (1.0 - self.p())
    }

    /// Fully closed with nothing left to play.
    fn gone(&self) -> bool {
        self.close.is_some() && self.settled()
    }
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            surface: Layered::default(),
            tab: HubTab::Metrics,
            visible: false,
            previous: HWND::default(),
            hits: Vec::new(),
            mouse: None,
            armed: None,
            input: TextInput::default(),
            focused: false,
            scroll: SmoothScroll::default(),
            content: 0.0,
            toast: None,
            motion: WinMotion::default(),
            frames: None,
            fade: FadeThrough::default(),
            rail: preset::GLIDE.spring(0.0),
            hero: {
                let mut a = Anim::default();
                a.snap(1.0);
                a
            },
            move_drag: None,
            dpi: None,
            saved: None,
            rest: RECT::default(),
            vu: HashMap::new(),
            drag: None,
            files_filter: FilesFilter::default(),
            media_tab: MediaFilter::default(),
            media_preview: None,
            obs_profile: None,
            obs_collection: None,
            selected_paths: Vec::new(),
            select_anchor: None,
            file_drag: None,
            ole_dragging: false,
            did_ole_drag: false,
            fling: FlingTracker::default(),
            wheel_at: None,
            press: PressFeedback::default(),
            pressed: None,
            pending_click: None,
            policy: AutoHide::new(autohide::Kind::Hub),
            menu_actions: Vec::new(),
            tip_hover: None,
            tip_warm_until: None,
        }
    }
}

pub fn create() -> windows::core::Result<HWND> {
    let hwnd = app::create_window(
        w!("AetherShellHub"),
        w!("AetherShell Hub"),
        WS_EX_LAYERED | WS_EX_TOOLWINDOW,
        Some(wndproc),
    )?;
    crate::d2d::apply_dwm_style(hwnd, true);
    HUB_HWND.store(hwnd.0 as isize, Ordering::Release);
    Ok(hwnd)
}

struct Scene {
    cmds: Vec<Cmd>,
    hits: Vec<(Rect, HubAction)>,
    content: f32,
}

impl App {
    /// Panel height in DIPs, limited by the space left beside the bar.
    fn hub_height(&self) -> f32 {
        let (m, b) = (self.bar.monitor.rect, self.bar.rect);
        let free = (m.bottom - m.top - (b.bottom - b.top)) as f32 / self.bar.monitor.scale() - 24.0;
        hub_ui::HEIGHT.min(free.max(240.0))
    }

    fn hub_scene(&self) -> Scene {
        let s = app::shared();
        let cfg = app::config();
        let (snapshot, game) = (s.snapshot.lock().clone(), s.game.lock().clone());
        let (media, clipboard, game_state) =
            (s.media.lock().clone(), s.clipboard.lock().clone(), s.game_state.lock().clone());
        let shots = s.shots.lock().clone();
        let browse_thumbs = s.browse_thumbs.lock().clone();
        let mut all_shots = (*shots).clone();
        for bt in browse_thumbs.iter() {
            if !all_shots.iter().any(|x| x.path == bt.path) {
                all_shots.push(bt.clone());
            }
        }
        let browse_dir = s.browse_dir.lock().clone();
        let browse_entries = s.browse_entries.lock().clone();
        let (ai, schedule, obs) = (s.ai.lock().clone(), s.schedule.lock().clone(), s.obs.lock().clone());
        let (vpn, devices, localsend) = (s.vpn.lock().clone(), s.devices.lock().clone(), s.localsend.lock().clone());
        let (files, mixer, collections) =
            (s.files.lock().clone(), s.mixer.lock().clone(), s.obs_collections.lock().clone());
        let mon = &self.bar.monitor;
        let device = mon.name.trim_start_matches(r"\\.\");
        let (gfx, hub) = (&self.gfx, &self.hub);
        let view = HubView {
            tab: hub.tab,
            cfg: &cfg,
            snapshot: &snapshot,
            shots: &all_shots,
            media: &media,
            clipboard: &clipboard,
            game: &game,
            game_state: &game_state,
            media_tab: hub.media_tab,
            media_preview: hub.media_preview.as_deref(),
            pomodoro: &s.pomodoro_snapshot(),
            ai: &ai,
            ai_busy: s.ai_busy.load(Ordering::Acquire),
            schedule: &schedule,
            schedule_busy: s.schedule_busy.load(Ordering::Acquire),
            obs: &obs,
            obs_collections: &collections,
            obs_pick: (hub.obs_profile.as_deref(), hub.obs_collection.as_deref()),
            overlay_on: self.overlay.visible,
            vpn: &vpn,
            devices: &devices,
            localsend: &localsend,
            files: &files,
            files_filter: hub.files_filter,
            browse_dir: browse_dir.as_deref(),
            browse_entries: &browse_entries,
            selected_paths: &hub.selected_paths,
            locked: hub.policy.locked,
            mixer: &mixer,
            drag: hub.drag.as_ref().map(|d| (&d.target, d.pct)),
            vu: &|id| hub.vu.get(id).copied().unwrap_or(0.0),
            notes: self.notes.items(),
            input: hub.input.text(),
            input_focused: hub.focused,
            armed_kill: hub.armed.filter(|(_, t)| t.elapsed() < ARM_WINDOW).map(|(pid, _)| pid),
            toast: hub.toast.as_ref().filter(|t| t.live()).map(|t| (t.text.as_str(), t.ok)),
            bar_off_primary: (!mon.primary).then_some(device),
            now: chrono::Utc::now().timestamp(),
            measure: &|t: &str, f: Font| gfx.measure(t, f),
        };
        let fx = hub_ui::HubFx {
            rail: (!hub.rail.settled()).then(|| hub.rail.value()),
            hero_fade: hub.hero.value().clamp(0.0, 1.0),
            content_alpha: hub.fade.in_alpha(),
            content_dy: hub.fade.in_offset(),
        };
        // Pixel scroll: whole device pixels, so text never shimmers while gliding.
        let scale = self.hub_scale();
        // Rubber band past an edge moves the content visually only (hits follow the drawn rows).
        let scroll = ((hub.scroll.offset() + hub.scroll.overscroll()) * scale).round() / scale;
        let (mut c, content) = hub_ui::build_with(&view, self.hub_height(), scroll, hub.mouse, &fx);
        if let Some(r) = hub.pressed {
            let t = hub.press.tint(card_key(r));
            if t > 0.004 {
                let ink = aether_types::ThemePalette::with_alpha(c.pal.text, (t * 20.0).round().clamp(0.0, 255.0) as u8);
                c.fill(r, 12.0f32.min(0.4 * r.w.min(r.h)), ink);
            }
        }
        Scene { cmds: c.cmds, hits: c.hits, content }
    }

    /// Runs `f` on a lightweight view of the current hub state (no measuring, no live meters).
    fn with_hub_view<R>(&self, f: impl FnOnce(&HubView) -> R) -> R {
        let s = app::shared();
        let cfg = app::config();
        let (snapshot, shots, game) = (s.snapshot.lock().clone(), s.shots.lock().clone(), s.game.lock().clone());
        let (media, clipboard, game_state) =
            (s.media.lock().clone(), s.clipboard.lock().clone(), s.game_state.lock().clone());
        // Same thumbnail set as `hub_scene`, so image cards are partitioned exactly as drawn.
        let browse_thumbs = s.browse_thumbs.lock().clone();
        let mut all_shots = (*shots).clone();
        for bt in browse_thumbs.iter() {
            if !all_shots.iter().any(|x| x.path == bt.path) {
                all_shots.push(bt.clone());
            }
        }
        let browse_dir = s.browse_dir.lock().clone();
        let browse_entries = s.browse_entries.lock().clone();
        let (ai, schedule, obs) = (s.ai.lock().clone(), s.schedule.lock().clone(), s.obs.lock().clone());
        let (vpn, devices, localsend) = (s.vpn.lock().clone(), s.devices.lock().clone(), s.localsend.lock().clone());
        let (files, mixer, collections) = (s.files.lock().clone(), s.mixer.lock().clone(), s.obs_collections.lock().clone());
        let hub = &self.hub;
        let view = HubView {
            tab: hub.tab,
            cfg: &cfg,
            snapshot: &snapshot,
            shots: &all_shots,
            media: &media,
            clipboard: &clipboard,
            game: &game,
            game_state: &game_state,
            media_tab: hub.media_tab,
            media_preview: hub.media_preview.as_deref(),
            pomodoro: &s.pomodoro_snapshot(),
            ai: &ai,
            ai_busy: false,
            schedule: &schedule,
            schedule_busy: false,
            obs: &obs,
            obs_collections: &collections,
            obs_pick: (None, None),
            overlay_on: self.overlay.visible,
            vpn: &vpn,
            devices: &devices,
            localsend: &localsend,
            files: &files,
            files_filter: hub.files_filter,
            browse_dir: browse_dir.as_deref(),
            browse_entries: &browse_entries,
            selected_paths: &hub.selected_paths,
            locked: hub.policy.locked,
            mixer: &mixer,
            drag: None,
            vu: &|_| 0.0,
            notes: self.notes.items(),
            input: "",
            input_focused: false,
            armed_kill: None,
            toast: None,
            bar_off_primary: None,
            now: chrono::Utc::now().timestamp(),
            measure: &|_, _| 40.0,
        };
        f(&view)
    }

    fn hub_visible_paths(&self) -> Vec<String> {
        self.with_hub_view(|v| hub_ui::visible_selectable_paths(v))
    }

    /// Resting screen rectangle next to the tab's pill.
    fn hub_rect(&self) -> RECT {
        let mon = &self.bar.monitor;
        let (w, h) = (appbar::scale_px(hub_ui::WIDTH, mon.dpi), appbar::scale_px(self.hub_height(), mon.dpi));
        let anchor = app::pill_anchor(self, self.hub.tab);
        let gap = appbar::scale_px(6.0, mon.dpi);
        let (x, y) = appbar::popup_origin(mon.rect, self.bar.rect, app::bar_edge(), anchor, w, h, gap);
        RECT { left: x, top: y, right: x + w, bottom: y + h }
    }

    /// DPI the Hub renders at: the monitor it was moved onto, else the bar's.
    fn hub_dpi(&self) -> u32 {
        self.hub.dpi.unwrap_or(self.bar.monitor.dpi).max(96)
    }

    /// Physical pixels per DIP of the Hub window.
    fn hub_scale(&self) -> f32 {
        self.hub_dpi() as f32 / 96.0
    }

    /// Resting rectangle: the saved position (`state.toml`) when it still fits a monitor,
    /// otherwise next to the tab's pill.
    fn hub_rest(&mut self) -> RECT {
        let anchored = self.hub_rect();
        let saved = self.hub.saved.get_or_insert_with(|| WindowState::load().hub).clone();
        let size = (anchored.right - anchored.left, anchored.bottom - anchored.top);
        saved.and_then(|s| s.restore(size, &appbar::enumerate())).unwrap_or(anchored)
    }

    /// Window top for the current open/close progress.
    fn hub_top(&self) -> i32 {
        let off = appbar::scale_px(self.hub.motion.offset(), self.hub_dpi());
        match app::bar_edge() {
            BarEdge::Top => self.hub.rest.top + off,
            BarEdge::Bottom => self.hub.rest.top - off,
        }
    }

    fn paint_hub(&mut self) {
        self.paint_hub_region(None);
    }

    /// Renders and commits the Hub with one `UpdateLayeredWindow`; `dirty` (DIPs) limits the
    /// redraw to a region (hover, scroll, meters). Open/close motion is window position + alpha
    /// only ([`LayeredSurface::transform`]), never a scene transform. While the window is being
    /// dragged the position is left to the drag (`pos = None`).
    fn paint_hub_region(&mut self, dirty: Option<Rect>) {
        if !self.hub.visible && self.hub.motion.gone() {
            return;
        }
        let scene = self.hub_scene();
        let shots = app::shared().shots.lock().clone();
        let browse_thumbs = app::shared().browse_thumbs.lock().clone();
        let media = app::shared().media.lock().clone();
        let clipboard = app::shared().clipboard.lock().clone();
        let preview_item = app::shared().media_preview_item.lock().clone();
        let mut all_shots = (*shots).clone();
        for bt in browse_thumbs.iter() {
            if !all_shots.iter().any(|x| x.path == bt.path) {
                all_shots.push(bt.clone());
            }
        }
        for m in media.iter() {
            if !m.thumb_bgra.is_empty() && !all_shots.iter().any(|x| x.path == m.path) {
                all_shots.push(aether_types::ScreenshotItem {
                    path: m.path.clone(),
                    name: m.name.clone(),
                    modified_epoch: m.modified_epoch,
                    size_bytes: m.size_bytes,
                    thumb_width: m.thumb_width,
                    thumb_height: m.thumb_height,
                    thumb_bgra: m.thumb_bgra.clone(),
                });
            }
        }
        for c in clipboard.iter() {
            if !c.thumb_bgra.is_empty() {
                all_shots.push(aether_types::ScreenshotItem {
                    path: hub_ui::clip_key(c.id),
                    name: c.preview.clone(),
                    modified_epoch: c.captured_epoch,
                    size_bytes: c.byte_size as u64,
                    thumb_width: worker::clip_thumb_dims(c.width, c.height).0,
                    thumb_height: worker::clip_thumb_dims(c.width, c.height).1,
                    thumb_bgra: c.thumb_bgra.clone(),
                });
            }
        }
        if let Some(p) = preview_item {
            all_shots.push(p);
        }
        all_shots.extend(app::shared().hero_thumbs.lock().iter().cloned());
        let dpi = self.hub_dpi();
        let size = (appbar::scale_px(hub_ui::WIDTH, dpi), appbar::scale_px(self.hub_height(), dpi));
        let pos = self.hub.move_drag.is_none().then(|| (self.hub.rest.left, self.hub_top()));
        let alpha = self.hub.motion.alpha();
        let s = dpi as f32 / 96.0;
        let dirty = dirty.map(|r| RectPx {
            l: (r.x * s).floor() as i32,
            t: (r.y * s).floor() as i32,
            r: (r.right() * s).ceil() as i32,
            b: (r.bottom() * s).ceil() as i32,
        });
        let hwnd = app::windows().hub;
        if self.hub.surface.present(&self.gfx, hwnd, size, dpi, &scene.cmds, &all_shots, pos, alpha, dirty).is_err() {
            self.hub.surface.release();
        }
        self.hub.hits = scene.hits;
        self.hub.content = scene.content;
        // Content may have shrunk below the scroll position.
        let max = hub_ui::max_scroll(scene.content, self.hub_height());
        let over = self.hub.scroll.target() > max;
        self.hub.scroll.set_max(max);
        if over {
            self.hub.scroll.jump_to(max);
            app::invalidate(hwnd);
        }
    }

    /// Resets per-tab state and publishes the tab to the workers.
    fn enter_tab(&mut self, tab: HubTab, focus: bool, media_tab: Option<MediaFilter>) {
        let h = &mut self.hub;
        if let Some(f) = media_tab.filter(|_| tab == HubTab::Captures && !(h.visible && h.tab == tab)) {
            h.media_tab = f;
        }
        let index = hub_ui::tab_index(tab) as f32;
        if h.visible && app::animations() {
            h.rail.set(index);
        } else {
            h.rail.snap(index);
        }
        let switching = h.visible && h.tab != tab;
        h.tab = tab;
        h.armed = None;
        h.drag = None;
        h.scroll.jump_to(0.0);
        h.fade.set_animate(app::animations());
        if switching {
            h.fade.start();
        }
        h.toast = None;
        h.focused = focus && tab == HubTab::Productivity;
        h.vu.clear();
        h.selected_paths.clear();
        h.select_anchor = None;
        h.file_drag = None;
        h.did_ole_drag = false;
        h.pending_click = None;
        h.media_preview = None;
    }
}

/// The tab that shows `tab` in the v5 Hub: legacy tabs route through [`HubTab::canonical`];
/// Metrics stays reachable (off the rail) for the Control Center's system summary.
pub fn route(tab: HubTab) -> HubTab {
    match tab {
        HubTab::Metrics => HubTab::Metrics,
        t => t.canonical(),
    }
}

/// Where a bar / hotkey toggle of `tab` lands in v5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Hub(HubTab),
    ControlCenter,
    Today,
}

/// Quick network and sound controls moved to the Control Center, the timer and notes to the
/// Today popover; every other tab opens the Hub on its routed tab.
pub fn entry(tab: HubTab) -> Entry {
    match tab {
        HubTab::Network | HubTab::Audio => Entry::ControlCenter,
        HubTab::Productivity => Entry::Today,
        t => Entry::Hub(route(t)),
    }
}

pub fn toggle(tab: HubTab) {
    let tab = match entry(tab) {
        Entry::ControlCenter => return crate::control_center::toggle(false),
        Entry::Today => return crate::today::toggle(),
        Entry::Hub(t) => t,
    };
    if with_app(|a| a.hub.visible && a.hub.tab == tab).unwrap_or(false) {
        let hwnd = app::windows().hub;
        // SAFETY: simple query.
        let fg = hub_fg(unsafe { GetForegroundWindow() }, hwnd);
        match with_app(|a| a.hub.policy.on(Signal::HotkeyToggle, fg, Instant::now())) {
            // Locked but unfocused: bring it forward instead of closing.
            Some(Verdict::Focus) => unsafe {
                let _ = SetForegroundWindow(hwnd);
            },
            _ => hide(),
        }
    } else {
        show(tab);
    }
}

/// Foreground class by HWND identity: our menu popup is `OwnMenu`; other own windows (even the
/// shared `AetherUiOverlay` class of toasts/tooltips) are `OwnOther`.
fn hub_fg(fg: HWND, hub: HWND) -> Fg {
    let menu = HUB_MENU_HWND.load(Ordering::Acquire);
    if menu != 0 && fg.0 as isize == menu {
        return Fg::MENU;
    }
    let c = app::fg_class(fg, hub);
    if c.class == FgClass::OwnMenu {
        Fg::OWN
    } else {
        c
    }
}

fn install_fg_hook() {
    // Unhook-before-hook keeps exactly one hook alive.
    remove_fg_hook();
    // SAFETY: out-of-context hook; its proc only posts to our own window.
    let h = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(fg_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
        )
    };
    if !h.is_invalid() {
        let old = FG_HOOK.swap(h.0 as isize, Ordering::AcqRel);
        if old != 0 {
            // SAFETY: a hook installed by this function.
            unsafe {
                let _ = UnhookWinEvent(HWINEVENTHOOK(old as *mut _));
            }
        }
    }
}

fn remove_fg_hook() {
    let old = FG_HOOK.swap(0, Ordering::AcqRel);
    if old != 0 {
        // SAFETY: a hook installed by `install_fg_hook` on this (UI) thread.
        unsafe {
            let _ = UnhookWinEvent(HWINEVENTHOOK(old as *mut _));
        }
    }
    DISMISS_PENDING.store(false, Ordering::Release);
}

unsafe extern "system" fn fg_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_thread: u32,
    _time: u32,
) {
    let raw = HUB_HWND.load(Ordering::Acquire);
    if raw == 0 || DISMISS_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    if PostMessageW(Some(HWND(raw as *mut _)), WM_APP_DISMISS, WPARAM(DISMISS_FROM_HOOK), LPARAM(0)).is_err() {
        DISMISS_PENDING.store(false, Ordering::Release);
    }
}

/// Runs the policy for a deactivation / foreground change, resolved with `GetForegroundWindow`.
fn on_dismiss(hwnd: HWND, from_hook: bool) {
    if from_hook {
        DISMISS_PENDING.store(false, Ordering::Release);
    }
    // SAFETY: simple query.
    let fg = hub_fg(unsafe { GetForegroundWindow() }, hwnd);
    // Moving the window never dismisses it.
    if with_app(|a| a.hub.move_drag.is_some_and(|m| m.is_moving())) == Some(true) {
        return;
    }
    let signal = if from_hook { Signal::ForegroundChanged } else { Signal::Deactivated };
    let verdict = with_app(|a| a.hub.visible.then(|| a.hub.policy.on(signal, fg, Instant::now()))).flatten();
    if verdict == Some(Verdict::Hide) {
        hide();
    }
}

fn apply_verdict(v: Option<Verdict>) {
    if v == Some(Verdict::Hide) {
        hide();
    }
}

/// Tells the workers which tab to feed.
fn publish_tab(tab: Option<HubTab>) {
    app::shared().set_open_hub(tab);
}

/// Subscribes the Hub to paced frames (`WM_AETHER_FRAME`) until everything settles.
fn start_frames(hwnd: HWND) {
    with_app(|a| {
        if a.hub.frames.is_none() {
            a.hub.frames = Some(pacer::subscribe(hwnd, RateCap::Monitor));
        }
    });
}

fn stop_frames() {
    with_app(|a| a.hub.frames = None);
}

/// Switches tabs from the navigation strip without moving the panel.
/// Captures opens on Screenshots while one is under 10 minutes old ([`hub_ui::default_filter`]).
fn entry_filter(tab: HubTab) -> Option<MediaFilter> {
    if tab != HubTab::Captures {
        return None;
    }
    let s = app::shared();
    let (media, shots) = (s.media.lock().clone(), s.shots.lock().clone());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    Some(hub_ui::default_filter(&media, &shots, now))
}

fn switch(tab: HubTab) {
    let passive = app::shared().game.lock().active_game.is_some();
    let media_tab = entry_filter(tab);
    let glide = with_app(|a| {
        a.enter_tab(tab, !passive, media_tab);
        !a.hub.rail.settled() || a.hub.fade.is_moving()
    });
    publish_tab(Some(tab));
    if glide == Some(true) {
        start_frames(app::windows().hub);
    }
    app::invalidate(app::windows().hub);
    app::invalidate(app::windows().bar);
}

/// Pumps the Hub ULW context menu. A busy `App` re-posts `WM_APP_HUB_MENU` so no input is lost.
pub fn pump_menu() {
    let tokens = DesignTokens::from_config(&app::config());
    let hwnd = app::windows().hub;
    let Some(outcome) = with_app(|a| a.hub_menu.pump(a.gfx.ui(), &tokens)) else {
        app::post(hwnd, WM_APP_HUB_MENU);
        return;
    };
    let Some(outcome) = outcome else { return };
    let action = match outcome {
        MenuOutcome::Activated(id) => with_app(|a| {
            id.0.checked_sub(MENU_BASE).and_then(|i| a.hub.menu_actions.get(i as usize)).cloned()
        })
        .flatten(),
        MenuOutcome::Dismissed => None,
    };
    // Nothing is borrowed: run the policy, then the action.
    // SAFETY: simple query.
    let fg = hub_fg(unsafe { GetForegroundWindow() }, hwnd);
    let verdict = with_app(|a| a.hub.visible.then(|| a.hub.policy.on(Signal::MenuClosed, fg, Instant::now()))).flatten();
    if let Some(action) = action {
        act(action);
    } else {
        refresh(None);
    }
    apply_verdict(verdict);
}

/// Shows `rows` as the ULW context menu at the cursor.
fn open_menu(rows: Vec<MenuRow>) {
    if rows.is_empty() {
        return;
    }
    let hwnd = app::windows().hub;
    let tokens = DesignTokens::from_config(&app::config());
    let mut entries = Vec::with_capacity(rows.len());
    let mut actions = Vec::new();
    for row in rows {
        match row {
            MenuRow::Item { label, icon, shortcut, action, danger, disabled } => {
                let id = ActionId(MENU_BASE + actions.len() as u32);
                actions.push(action);
                entries.push(MenuEntry::Action { id, label, shortcut: shortcut.map(Into::into), icon, danger, disabled });
            }
            MenuRow::Info(text) => entries.push(MenuEntry::info(text)),
            MenuRow::Separator => {
                if entries.last().is_some_and(|e| *e != MenuEntry::Separator) {
                    entries.push(MenuEntry::Separator);
                }
            }
        }
    }
    while entries.last() == Some(&MenuEntry::Separator) {
        entries.pop();
    }
    let mut pt = POINT::default();
    // SAFETY: local POINT out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let monitors = aether_ui::overlay::toast::enum_monitors();
    let mon = aether_ui::overlay::toast::monitor_index_at(&monitors, (pt.x, pt.y)).and_then(|i| monitors.get(i));
    let (work, dpi) = mon.map_or((aether_ui::scene::Rect::new(0.0, 0.0, 1920.0, 1040.0), 96), |m| (m.rect(), m.dpi));
    let state = MenuState::new(entries, (pt.x as f32, pt.y as f32), work, dpi);
    let shown = with_app(|a| {
        a.hub.menu_actions = actions;
        a.hub.policy.on(Signal::MenuOpened, Fg::SELF, Instant::now());
        a.hub_tooltip.state.clear();
        a.hub_tooltip.hide();
        a.hub_menu.set_notify(hwnd, WM_APP_HUB_MENU);
        let ok = a.hub_menu.show(a.gfx.ui(), &tokens, state).is_ok() && a.hub_menu.is_open();
        if !ok {
            a.hub.policy.menu_open = false;
        }
        ok.then(|| a.hub_menu.hwnd().map_or(0, |h| h.0 as isize))
    })
    .flatten();
    if let Some(raw) = shown {
        HUB_MENU_HWND.store(raw, Ordering::Release);
    }
}

/// Right-click / menu key on the media selection; a card outside the selection is selected alone.
fn open_media_menu(path: Option<&str>) {
    let rows = with_app(|a| {
        if let Some(p) = path {
            if !a.hub.selected_paths.iter().any(|x| x == p) {
                a.hub.selected_paths = vec![p.to_string()];
                a.hub.select_anchor = Some(p.to_string());
            }
        }
        let paths = match (&a.hub.media_preview, path) {
            (Some(p), _) => vec![p.clone()],
            _ => a.hub.selected_paths.clone(),
        };
        a.with_hub_view(|v| hub_ui::media_menu(v, &paths))
    })
    .unwrap_or_default();
    app::invalidate(app::windows().hub);
    open_menu(rows);
}

fn open_clip_menu(id: u64) {
    let entry = app::shared().clipboard.lock().iter().find(|e| e.id == id).cloned();
    if let Some(e) = entry {
        open_menu(hub_ui::clipboard_menu(&e));
    }
}

pub fn show(tab: HubTab) {
    let tab = route(tab);
    let hwnd = app::windows().hub;
    // SAFETY: simple query.
    let foreground = unsafe { GetForegroundWindow() };
    // Never steal focus from a running game: stay passive until the user clicks inside.
    let passive = app::shared().game.lock().active_game.is_some();
    let animate = app::animations();
    let media_tab = entry_filter(tab);
    let shown = with_app(|a| {
        if !is_own(foreground) {
            a.hub.previous = foreground;
        }
        a.enter_tab(tab, !passive, media_tab);
        a.hub.visible = true;
        a.hub.mouse = None;
        a.hub.policy.on(Signal::Shown, Fg::SELF, Instant::now());
        a.hub.motion.go(true, animate);
        a.hub.dpi = None;
        a.hub.move_drag = None;
        a.hub.rest = a.hub_rest();
        // First frame (size, position and alpha in one ULW) before the window is shown.
        a.paint_hub();
    });
    if shown.is_none() {
        return;
    }
    publish_tab(Some(tab));
    install_fg_hook();
    // 1 Hz clock / meters: a pausable timer (stops while the session is locked).
    crate::frame::arm_timer(hwnd, TIMER_TICK, 1000, None);
    // SAFETY: own window, nothing borrowed.
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE);
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        if !passive {
            let _ = SetForegroundWindow(hwnd);
        }
    }
    if animate {
        start_frames(hwnd);
    }
    app::invalidate(app::windows().bar);
}

/// Notifies the open Captures tab that a new screenshot/download/recording landed: the hero
/// cross-fades to the new item.
pub fn on_capture() {
    let hwnd = app::windows().hub;
    let fade = with_app(|a| {
        let on = a.hub.visible && a.hub.tab == HubTab::Captures && a.hub.media_preview.is_none();
        if on && app::animations() {
            a.hub.hero.snap(0.0);
            a.hub.hero.set(1.0);
        }
        on
    });
    if fade == Some(true) && app::animations() {
        start_frames(hwnd);
    }
    refresh(Some(HubTab::Captures));
}

pub fn hide() {
    let hwnd = app::windows().hub;
    // Cleared first: handing the focus back deactivates us and would re-enter.
    let previous = with_app(|a| {
        // Our menu goes first so it never outlives the panel.
        a.hub_menu.dismiss();
        a.hub_tooltip.state.clear();
        a.hub_tooltip.hide();
        a.hub.tip_hover = None;
        a.hub.focused = false;
        a.hub.drag = None;
        a.hub.did_ole_drag = false;
        a.hub.pending_click = None;
        a.hub.policy.on(Signal::Hidden, Fg::SELF, Instant::now());
        std::mem::replace(&mut a.hub.visible, false).then_some(a.hub.previous)
    });
    app::stop_timer(hwnd, TIMER_TIP);
    let Some(previous) = previous.flatten() else { return };
    let animate = app::yield_focus(hwnd, previous) && app::animations();
    with_app(|a| {
        a.hub.motion.go(false, animate);
        a.hub.move_drag = None;
    });
    publish_tab(None);
    crate::frame::disarm_timer(hwnd, TIMER_TICK);
    crate::frame::disarm_timer(hwnd, TIMER_FLING);
    with_app(|a| {
        a.hub.fling.reset();
        a.hub.press.release_all();
        a.hub.pressed = None;
    });
    if animate {
        start_frames(hwnd);
    } else {
        conceal(hwnd);
    }
    app::invalidate(app::windows().bar);
}


/// Final step of hiding: no frame subscription survives and device resources are freed.
fn conceal(hwnd: HWND) {
    stop_frames();
    remove_fg_hook();
    // SAFETY: own window, nothing borrowed.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    with_app(|a| a.hub.surface.release());
}

/// What a paced frame has to commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameWork {
    /// Window position / alpha only: a zero-copy ULW transform of the cached frame.
    Move,
    /// Scrolled content only: redraw the viewport.
    Viewport,
    /// Rail glide, cross-fade or hero fade: redraw everything.
    Full,
}

/// Picks the cheapest commit for a frame.
fn frame_work(fading: bool, scrolling: bool, other: bool) -> Option<FrameWork> {
    if other {
        Some(FrameWork::Full)
    } else if scrolling {
        Some(FrameWork::Viewport)
    } else if fading {
        Some(FrameWork::Move)
    } else {
        None
    }
}

/// One paced frame (`WM_AETHER_FRAME`) of the reveal, scroll, rail and fade animations.
fn frame(hwnd: HWND, dt: f32) {
    let dt = if dt.is_finite() { dt.clamp(0.0, 0.05) } else { 0.05 };
    let Some((work, done, gone)) = with_app(|a| {
        let h = &mut a.hub;
        let fading = !h.motion.settled();
        let scrolling = h.scroll.is_moving();
        let other = !h.rail.settled() || !h.hero.settled() || h.fade.is_moving() || h.press.is_moving();
        let moving = h.motion.step(dt)
            | h.scroll.step(dt)
            | h.rail.step(dt)
            | h.hero.step(dt, RATE_HERO)
            | h.fade.step(dt)
            | h.press.step(dt);
        if !h.press.is_moving() && h.press.tint(h.pressed.map_or(0, card_key)) <= 0.0 {
            h.pressed = None;
        }
        let gone = !h.visible && h.motion.gone();
        let work = frame_work(fading, scrolling, other);
        match work {
            Some(FrameWork::Full) => a.paint_hub(),
            Some(FrameWork::Viewport) => a.paint_hub_region(Some(hub_ui::viewport_rect(a.hub_height()))),
            Some(FrameWork::Move) => {
                // Drag owns the position; the pacer only fades.
                let pos = a.hub.move_drag.is_none().then(|| (a.hub.rest.left, a.hub_top()));
                if !a.hub.surface.transform(hwnd, pos, a.hub.motion.alpha()) {
                    a.paint_hub();
                }
            }
            None => {}
        }
        (work, !moving, gone)
    }) else {
        return;
    };
    let _ = work;
    if gone {
        return conceal(hwnd);
    }
    if done {
        stop_frames();
    }
}

/// Repaints after a data change when `only` (or any tab) is visible. Legacy tabs refresh the tab
/// that now hosts them; the Today and Control Center popovers follow their data too.
pub fn refresh(only: Option<HubTab>) {
    if matches!(only, None | Some(HubTab::Schedule | HubTab::Productivity)) {
        crate::today::refresh();
    }
    if matches!(only, None | Some(HubTab::Network | HubTab::Audio | HubTab::Metrics)) {
        crate::control_center::refresh();
    }
    let hit = |t: HubTab, shown: HubTab| t == shown || route(t) == shown || t.canonical() == shown;
    if with_app(|a| a.hub.visible && only.is_none_or(|t| hit(t, a.hub.tab))) == Some(true) {
        app::invalidate(app::windows().hub);
    }
}

/// Inline feedback; without an open hub, errors and loud results become notifications.
pub fn toast(r: Result<String, String>, loud: bool) {
    // Jobs that report elsewhere (e.g. through `finish_loud`) answer with an empty success.
    if matches!(&r, Ok(t) if t.is_empty()) {
        return;
    }
    let shown = with_app(|a| {
        if a.hub.visible {
            a.hub.toast = Some(Toast::new(r.clone()));
        }
        a.hub.visible
    });
    if shown == Some(true) {
        app::invalidate(app::windows().hub);
        return;
    }
    match r {
        Err(e) => app::notify("AetherShell", &e),
        Ok(t) if loud => app::notify("AetherShell", &t),
        Ok(_) => {}
    }
}

pub fn is_own(h: HWND) -> bool {
    let w = app::windows();
    h == w.hub || h == w.bar || h == w.launcher || h == w.overlay || h.is_invalid()
}

fn act(action: HubAction) {
    let shared = app::shared();
    if !matches!(action, HubAction::Kill { .. }) {
        with_app(|a| a.hub.armed = None);
    }
    match action {
        HubAction::Close => {
            let v = with_app(|a| a.hub.policy.on(Signal::CloseButton, Fg::SELF, Instant::now()));
            apply_verdict(v.or(Some(Verdict::Hide)));
        }
        HubAction::Tab(tab) => switch(tab),
        HubAction::Kill { pid, name } => kill(pid, name),
        HubAction::AiRefresh => shared.refresh_ai(),
        HubAction::AiEdit => app::edit_ai_accounts(),
        HubAction::SetDefault(id) | HubAction::UseAudio(id) => app::switch_audio(id, false),
        // Sliders act on button-down.
        HubAction::Volume(_) => {}
        HubAction::Mute(t) => app::toggle_mute_of(t),
        HubAction::MediaPrev => sys::media_prev(),
        HubAction::MediaPlayPause => sys::media_play_pause(),
        HubAction::MediaNext => sys::media_next(),
        HubAction::ObsLaunch => {
            let pick = with_app(|a| (a.hub.obs_profile.clone(), a.hub.obs_collection.clone())).unwrap_or_default();
            app::obs_launch(pick.0, pick.1, false);
        }
        HubAction::ObsStop => shared.obs_lane.run(false, |o, _| o.stop_obs().map(|_| "Asked OBS to close".into())),
        HubAction::ObsRecord => app::obs_toggle_record(false),
        HubAction::ObsStream => {
            shared.obs_lane.run(false, |o, _| o.toggle_stream().map(|_| "Streaming toggled".into()))
        }
        HubAction::ObsReplay => app::obs_toggle_replay(false),
        HubAction::ObsSaveReplay => app::obs_save_replay(false),
        HubAction::ObsProfile(p) => {
            with_app(|a| a.hub.obs_profile = Some(p.clone()));
            if shared.obs.lock().ws_connected {
                shared.obs_lane.run(false, move |o, _| o.set_profile(&p).map(|_| format!("Profile · {p}")));
            }
        }
        HubAction::ObsCollection(name) => {
            let running = shared.obs.lock().running;
            with_app(|a| a.hub.obs_collection = Some(name.clone()));
            let when = if running { "after restarting OBS" } else { "on next launch" };
            toast(Ok(format!("{name} · used {when}")), false);
        }
        HubAction::ObsScene(s) => {
            shared.obs_lane.run(false, move |o, _| o.switch_scene(&s).map(|_| format!("Scene · {s}")))
        }
        HubAction::Overlay => overlay_window::toggle(),
        HubAction::RunScript(path) => shared.obs_lane.run(false, move |_, _| {
            aether_obs::run_companion_script(&path).map(|_| "Script started".into())
        }),
        HubAction::GameMode => shared.run(|| {
            let on = sys::toggle_game_mode()?;
            std::sync::Arc::make_mut(&mut *app::shared().game.lock()).game_mode_enabled = on;
            Ok(format!("Game Mode {}", if on { "on" } else { "off" }))
        }),
        HubAction::LaunchRtss => {
            let exe = app::config().gaming.rtss_exe.clone();
            shared.run(move || {
                let r = worker::launch_rtss_configured(&exe).map(|_| "RTSS launched".into());
                app::shared().helper_changed();
                r
            })
        }
        HubAction::PlanBalanced => shared.run(|| sys::set_power_plan_balanced().map(|_| "Balanced power plan".into())),
        HubAction::PlanHighPerf => {
            shared.run(|| sys::set_power_plan_high_perf().map(|_| "High performance plan".into()))
        }
        HubAction::TrimRam => shared.run(|| Ok(format!("Trimmed {} processes", sys::trim_idle_working_sets()))),
        HubAction::CalendarRefresh => shared.sync_calendars(true),
        HubAction::CalendarFolder => app::open_calendars_folder(),
        HubAction::OpenConfig => app::open_config(),
        HubAction::VpnToggle(id) => {
            toast(Ok("Working…".into()), false);
            app::toggle_vpn(id, false);
        }
        HubAction::OpenStorage(path) => app::open_target(path),
        HubAction::BluetoothSettings => shared.run_shell(|| {
            aether_connectivity::open_bluetooth_settings();
            Ok("Bluetooth settings opened".into())
        }),
        HubAction::OpenLocalSend => {
            let exe = app::config().localsend_exe.clone();
            shared.run_shell(move || aether_connectivity::launch_localsend(&exe).map(|_| "LocalSend opened".into()));
        }
        HubAction::ReceiveFolder => shared.run_shell(|| {
            aether_connectivity::open_receive_dir();
            Ok("Receive folder opened".into())
        }),
        HubAction::NetRefresh => shared.rescan_network(),
        HubAction::Terminal { admin } => app::open_terminal(admin),
        HubAction::Manager(exe) => {
            let home = app::config().favorite_folders.first().map(|f| f.path.clone());
            app::open_in_manager(Some(exe), home.unwrap_or_else(|| r"C:\".into()), false);
        }
        HubAction::StartEverything => {
            let exe = app::config().everything_exe.clone();
            shared.files_lane.run(false, move |_, _| {
                aether_files::start_everything(&exe).map(|_| "Everything is running".into())
            });
        }
        HubAction::OpenFolder(path) => app::open_folder_or_files(std::path::Path::new(&path)),
        HubAction::BrowseFolder(path) => {
            with_app(|a| {
                a.hub.selected_paths.clear();
                a.hub.select_anchor = None;
                a.hub.scroll.jump_to(0.0);
            });
            shared.browse_folder(Some(path));
        }
        HubAction::BrowseClose => {
            with_app(|a| {
                a.hub.selected_paths.clear();
                a.hub.select_anchor = None;
                a.hub.scroll.jump_to(0.0);
            });
            shared.browse_folder(None);
        }
        HubAction::SelectFile { path, .. } => select_file_click(&path),
        HubAction::ToggleSelect(path) => toggle_select(&path),
        HubAction::SelectAllVisible => {
            with_app(|a| {
                let all = a.hub_visible_paths();
                a.hub.selected_paths = all;
            });
        }
        HubAction::ClearSelection => {
            with_app(|a| {
                a.hub.selected_paths.clear();
                a.hub.select_anchor = None;
            });
        }
        HubAction::CopySelectedFiles => {
            let paths = with_app(|a| a.hub.selected_paths.clone()).unwrap_or_default();
            let count = paths.len();
            match crate::ole_drag::copy_files_to_clipboard(Some(app::windows().hub), &paths) {
                Ok(()) => toast(Ok(format!("Copied {count} file(s)")), false),
                Err(e) => toast(Err(e), false),
            }
        }
        HubAction::SendSelectedFiles => {
            let paths = with_app(|a| a.hub.selected_paths.clone()).unwrap_or_default();
            let exe = app::config().localsend_exe.clone();
            if !paths.is_empty() {
                shared.run_shell(move || {
                    aether_connectivity::send_files_with_localsend(&exe, &paths)
                        .map(|_| format!("Handed {} item(s) to LocalSend", paths.len()))
                });
            }
        }
        // Drag source only; handled by `begin_drag` / `maybe_start_ole_drag`.
        HubAction::DragSelected => {}
        HubAction::UseGlobalCap(exe) => {
            let live = shared.game_state.lock().rtss.global_limit.filter(|l| l.is_finite() && *l > 0.0);
            let cap = live.map(|l| l.round() as u32).or(app::config().gaming.default_fps_cap).unwrap_or(0);
            elevated(move || worker::request_use_global_cap(exe, cap));
        }
        HubAction::OpenPath(path) => open_path(path),
        HubAction::Lens => {
            hide();
            app::launch_lens("--lens");
        }
        HubAction::Reveal(path) => app::open_folder_or_files(std::path::Path::new(&path)),
        HubAction::Filter(f) => {
            with_app(|a| {
                a.hub.files_filter = f;
                a.hub.selected_paths.clear();
            });
        }
        HubAction::Shot(op, path) => shot(op, path),
        HubAction::Focus(m) => timer(|p| p.start_focus(m)),
        HubAction::Break(m) => timer(|p| p.start_break(m)),
        HubAction::CycleLayout => app::cycle_layout(),
        HubAction::PauseResume => timer(|p| p.toggle_pause()),
        HubAction::ResetTimer => timer(|p| p.reset()),
        HubAction::FocusNoteInput => {
            with_app(|a| a.hub.focused = true);
            // SAFETY: own window, nothing borrowed; typing needs activation.
            unsafe {
                let _ = SetForegroundWindow(app::windows().hub);
            }
        }
        HubAction::AddNote => add_note(),
        HubAction::ToggleNote(id) => {
            with_app(|a| a.notes.toggle_done(id));
        }
        HubAction::DeleteNote(id) => {
            with_app(|a| a.notes.delete(id));
        }
        HubAction::OpenSettings => {
            // Settings takes the foreground; an unlocked Hub steps aside first.
            let tab = with_app(|a| a.hub.tab).unwrap_or(HubTab::Metrics);
            if with_app(|a| a.hub.policy.locked) == Some(false) {
                hide();
            }
            crate::settings_window::open_section(hub_ui::settings_section(tab));
        }
        HubAction::ToggleLock => {
            let hwnd = app::windows().hub;
            // SAFETY: simple query.
            let fg = hub_fg(unsafe { GetForegroundWindow() }, hwnd);
            let v = with_app(|a| a.hub.policy.on(Signal::LockToggled, fg, Instant::now()));
            let locked = with_app(|a| a.hub.policy.locked).unwrap_or(false);
            toast(Ok(if locked { "Hub locked open".into() } else { "Hub hides on blur".into() }), false);
            apply_verdict(v);
        }
        HubAction::MediaTab(tab) => {
            with_app(|a| a.hub.media_tab = tab);
        }
        HubAction::MediaPreview(path) => {
            with_app(|a| a.hub.media_preview = path.clone());
            if let Some(p) = path {
                shared.request_media_preview(p);
            } else {
                shared.set_media_preview_item(None);
            }
        }
        HubAction::LaunchGame(uri) => {
            shared.run_shell(move || sys::open_file(&uri).map(|_| "Game launched".into()));
        }
        HubAction::SetRtssCap(fps) => {
            app::edit_config(|c| c.gaming.default_fps_cap = (fps > 0).then_some(fps));
            shared.run(move || {
                let label = if fps == 0 {
                    "Unlimited".to_string()
                } else {
                    format!("{fps} FPS")
                };
                let r = crate::worker::request_elevated_rtss_cap(fps);
                app::shared().helper_changed();
                match r {
                    Ok(msg) => Ok(msg),
                    Err(e) if e == crate::worker::ERR_ELEVATED_NOT_RUNNING => Ok(format!(
                        "Saved cap target ({label}) — start aether-elevated.exe to write RTSS profile"
                    )),
                    Err(e) => Err(e),
                }
            });
        }
        // New copies are never self-tagged, so they land in the instant clipboard history.
        HubAction::MediaCopyFile(path) => copy_payload(vec![path], false),
        HubAction::MediaCopyImage(path) => copy_payload(vec![path], true),
        HubAction::MediaCopySelection => {
            let paths = with_app(|a| match &a.hub.media_preview {
                Some(p) => vec![p.clone()],
                None => a.hub.selected_paths.clone(),
            })
            .unwrap_or_default();
            if !paths.is_empty() {
                copy_payload(paths, true);
            }
        }
        HubAction::MediaConvert { path, format } => convert_and_copy(vec![path], format),
        HubAction::MediaConvertMany { paths, format } => convert_and_copy(paths, format),
        HubAction::MediaLocalSend(path) => shot(ShotOp::LocalSend, path),
        HubAction::MediaMenu(path) => open_media_menu(Some(&path)),
        // Selection happens on press/release in the window procedure.
        HubAction::MediaCard(_) => {}
        HubAction::ClipCopy(id) => copy_clip_entry(id),
        HubAction::ClipClear => {
            shared.clear_clipboard();
            toast(Ok("Clipboard history cleared".into()), false);
        }
        HubAction::RtssToggleStealth(exe) => {
            let cfg = app::config();
            let gs = shared.game_state.lock().clone();
            let current = gs.rtss.overrides.iter().find(|o| o.exe.eq_ignore_ascii_case(&exe)).cloned();
            let stealth = !current.as_ref().and_then(|o| o.stealth).unwrap_or(false);
            let cap = current
                .and_then(|o| o.limit)
                .map(|l| l.round() as u32)
                .or(cfg.gaming.default_fps_cap)
                .unwrap_or(0);
            elevated(move || worker::request_elevated_rtss_profile(Some(exe), cap, Some(stealth), false, Vec::new()));
        }
        HubAction::RtssSetupHelper => elevated(worker::install_elevated_helper_uac),
        HubAction::RtssFixDetection => {
            let cfg = app::config();
            let gs = shared.game_state.lock().clone();
            let cap = cfg.gaming.default_fps_cap.unwrap_or(0);
            let games: Vec<String> = gs.discovered.iter().map(|g| g.exe_name.clone()).filter(|e| !e.is_empty()).collect();
            let rtss_exe = cfg.gaming.rtss_exe.clone();
            let running = gs.rtss.running;
            elevated(move || {
                if !running {
                    worker::ensure_rtss_running_or_launch(&rtss_exe)?;
                }
                worker::request_elevated_rtss_profile(None, cap, None, true, games)
            });
        }
    }
    refresh(None);
}

/// Elevated/UAC jobs: the secure desktop deactivates the Hub, so outcomes go through
/// `finish_loud` (global toast) instead of the Hub subtitle.
fn elevated(job: impl FnOnce() -> Result<String, String> + Send + 'static) {
    app::shared().run_shell(move || {
        let r = job();
        // Profiles or the helper may have changed: re-query instead of polling.
        app::shared().helper_changed();
        let r = match r {
            Err(e) if e == worker::ERR_ELEVATED_NOT_RUNNING => {
                Err("The elevated helper isn't running. Use Set up helper first.".into())
            }
            other => other,
        };
        app::shared().finish_loud(r);
        Ok(String::new())
    });
}

/// One clipboard session on the job thread: a single still image gets `CF_HDROP` + `CF_DIBV5` +
/// `PNG` (when `images`), everything else `CF_HDROP`; never self-tagged.
fn copy_payload(paths: Vec<String>, images: bool) {
    app::shared().run(move || {
        let payload = if images { ole_drag::build_clip_payload(&paths) } else { ClipPayload::files(paths.clone(), false) };
        ole_drag::write_clipboard(None, &payload)?;
        Ok(match (paths.len(), payload.dibv5.is_some()) {
            (1, true) => "Copied image".into(),
            (1, false) => "Copied file".into(),
            (n, _) => format!("Copied {n} files"),
        })
    });
}

fn convert_and_copy(paths: Vec<String>, format: String) {
    app::shared().run(move || {
        let fmt = aether_media::ConvertFormat::parse(&format).ok_or_else(|| format!("Unsupported format: {format}"))?;
        let staging = aether_media::default_staging_dir();
        let mut outs = Vec::with_capacity(paths.len());
        for p in &paths {
            let out = aether_media::convert_image_file(std::path::Path::new(p), fmt, &staging)?;
            outs.push(out.to_string_lossy().into_owned());
        }
        let payload = ole_drag::build_clip_payload(&outs);
        ole_drag::write_clipboard(None, &payload)?;
        Ok(match outs.as_slice() {
            [one] => {
                let name = std::path::Path::new(one).file_name().map(|n| n.to_string_lossy().into_owned());
                format!("Converted and copied {}", name.unwrap_or_default())
            }
            many => format!("Converted and copied {} images", many.len()),
        })
    });
}

/// History re-copies are self-tagged so they do not duplicate the entry. Images are written from
/// the retained PNG bytes (`CF_DIBV5` + `PNG`).
fn copy_clip_entry(id: u64) {
    let shared = app::shared();
    let entry = shared.clipboard.lock().iter().find(|e| e.id == id).cloned();
    match entry {
        Some(e) if e.kind == ClipboardContentKind::Image => {
            if e.image_png.is_empty() {
                toast(Err("This image is no longer cached".into()), false);
                return;
            }
            shared.run(move || {
                let rgba = image::load_from_memory(&e.image_png).map_err(|err| format!("Image decode: {err}"))?.to_rgba8();
                let (w, h) = rgba.dimensions();
                let payload = ClipPayload {
                    paths: Vec::new(),
                    dibv5: ole_drag::build_dibv5(w, h, rgba.as_raw()),
                    png: Some(e.image_png.to_vec()),
                    self_tag: true,
                };
                ole_drag::write_clipboard(None, &payload).map(|_| "Copied image".into())
            });
        }
        Some(_) => shared.copy_clipboard_entry(id),
        None => {}
    }
}

fn timer(f: impl FnOnce(&mut sys::PomodoroTimer)) {
    f(&mut app::shared().pomodoro.lock());
    app::arm_clock();
    app::invalidate(app::windows().bar);
}

fn add_note() {
    with_app(|a| {
        let text = a.hub.input.take();
        a.notes.add(&text);
    });
}

/// First click arms, second click within [`ARM_WINDOW`] terminates.
fn kill(pid: u32, name: String) {
    let confirmed = with_app(|a| {
        let armed = a.hub.armed.is_some_and(|(p, t)| p == pid && t.elapsed() < ARM_WINDOW);
        a.hub.armed = (!armed).then(|| (pid, Instant::now()));
        armed
    });
    if confirmed == Some(true) {
        app::shared().run(move || sys::kill_process(pid).map(|_| format!("Killed {name}")));
    }
}

/// Hub "open": folders in Aether Files, images in Aether Photos and videos in Aether Video
/// (`apps.files_internal`), anything else (and `shell:` targets) with its Windows handler.
fn open_path(path: String) {
    let p = std::path::Path::new(&path);
    match app::path_route(app::config().apps.files_internal, p) {
        app::OpenRoute::External => app::open_target(path),
        _ if p.is_dir() => app::open_folder_or_files(p),
        _ => app::open_media(p),
    }
}

pub(crate) fn shot(op: ShotOp, path: String) {
    let shared = app::shared();
    match op {
        ShotOp::Copy => shared.run(move || sys::copy_image_to_clipboard(&path).map(|_| "Image copied".into())),
        ShotOp::Path => shared.run(move || sys::copy_path_to_clipboard(&path).map(|_| "Path copied".into())),
        // v6.0-M2/M3: images go to Aether Photos, recordings to Aether Video and folders to Aether
        // Files when `apps.files_internal`; otherwise (or if the role fails) Windows' handlers.
        ShotOp::Open if app::is_photo_path(std::path::Path::new(&path)) => app::open_image_or_photos(std::path::Path::new(&path), false),
        ShotOp::Open if app::is_video_path(std::path::Path::new(&path)) => app::open_video_or_player(std::path::Path::new(&path)),
        ShotOp::Open => shared.run_shell(move || sys::open_file(&path).map(|_| "Opened".into())),
        ShotOp::Reveal if app::config().apps.files_internal => app::open_folder_or_files(std::path::Path::new(&path)),
        ShotOp::Reveal => shared.run_shell(move || sys::reveal_in_file_pilot(&path).map(|_| "Revealed".into())),
        ShotOp::LocalSend => {
            let exe = app::config().localsend_exe.clone();
            shared.run_shell(move || {
                aether_connectivity::send_file_with_localsend(&exe, &path).map(|_| "Handed to LocalSend".into())
            });
        }
        ShotOp::Search => {
            shared.search_image_file(path);
            toast(Ok("Searching the web for this image…".into()), false);
        }
        ShotOp::Delete => shared.run_shell(move || {
            recycle(&path)?;
            app::shared().kick_slow();
            let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned());
            Ok(format!("Moved {} to the Recycle Bin", name.unwrap_or(path)))
        }),
    }
}

/// Moves `path` to the Recycle Bin (`FO_DELETE | FOF_ALLOWUNDO`, the shell confirms).
fn recycle(path: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FO_DELETE, SHFILEOPSTRUCTW};
    // pFrom is a double-NUL-terminated list.
    let from: Vec<u16> = path.encode_utf16().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: windows::core::PCWSTR(from.as_ptr()),
        fFlags: FOF_ALLOWUNDO.0 as u16,
        ..Default::default()
    };
    // SAFETY: `from` outlives the call; no owner window (runs on the shell thread).
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 {
        return Err(format!("Couldn't delete ({rc:#x})"));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err("Delete cancelled".into());
    }
    Ok(())
}

// ---- Window move -------------------------------------------------------------------------

fn cursor_pos() -> POINT {
    let mut p = POINT::default();
    // SAFETY: plain out-pointer.
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

/// Follows the pointer while a header/background press moves the window.
fn update_move(hwnd: HWND) -> bool {
    let cursor = cursor_pos();
    let step = with_app(|a| {
        let m = a.hub.move_drag.as_mut()?;
        Some(m.update_with(cursor, window_move::clamp))
    })
    .flatten();
    match step {
        None => false,
        Some(MoveStep::Pending) => true,
        Some(MoveStep::Moved(r)) => {
            with_app(|a| {
                let (w, h) = (a.hub.rest.right - a.hub.rest.left, a.hub.rest.bottom - a.hub.rest.top);
                a.hub.rest = RECT { left: r.left, top: r.top, right: r.left + w, bottom: r.top + h };
            });
            app::move_window(hwnd, r.left, r.top);
            // SAFETY: shared system cursor.
            unsafe {
                if let Ok(c) = LoadCursorW(None, IDC_SIZEALL) {
                    SetCursor(Some(c));
                }
            }
            true
        }
    }
}

/// Ends a window move; a real move saves the position and swallows the click.
fn end_move(hwnd: HWND) -> Option<bool> {
    let m = with_app(|a| a.hub.move_drag.take()).flatten()?;
    // SAFETY: own capture.
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
    if m.is_moving() {
        save_position(with_app(|a| a.hub.rest));
    }
    Some(m.is_moving())
}

/// Persists the Hub position (or clears it with `None`) in `state.toml` off the UI thread.
fn save_position(rest: Option<RECT>) {
    let saved = rest.and_then(|r| SavedPos::capture(r, &appbar::enumerate()));
    with_app(|a| a.hub.saved = Some(saved.clone()));
    std::thread::spawn(move || {
        let mut st = WindowState::load();
        st.hub = saved;
        if let Err(e) = st.save() {
            eprintln!("AetherShell: hub position not saved: {e}");
        }
    });
}

/// Header double-click: forget the saved position and dock back next to the pill.
fn reset_position(hwnd: HWND) {
    save_position(None);
    let r = with_app(|a| {
        a.hub.saved = Some(None);
        a.hub.rest = a.hub_rect();
        (a.hub.rest, a.hub_top())
    });
    if let Some((r, top)) = r {
        app::move_window(hwnd, r.left, top);
        app::invalidate(hwnd);
    }
}

// ---- Sliders ---------------------------------------------------------------------------------

fn toggle_select(path: &str) {
    with_app(|a| {
        if let Some(pos) = a.hub.selected_paths.iter().position(|p| p == path) {
            a.hub.selected_paths.remove(pos);
        } else {
            a.hub.selected_paths.push(path.to_string());
            a.hub.select_anchor = Some(path.to_string());
        }
    });
}

fn select_file_click(path: &str) {
    // SAFETY: stateless keyboard modifier queries.
    let (ctrl, shift) = unsafe {
        (
            GetKeyState(VK_CONTROL.0 as i32) < 0,
            GetKeyState(VK_SHIFT.0 as i32) < 0,
        )
    };
    with_app(|a| {
        if ctrl {
            if let Some(pos) = a.hub.selected_paths.iter().position(|p| p == path) {
                a.hub.selected_paths.remove(pos);
            } else {
                a.hub.selected_paths.push(path.to_string());
                a.hub.select_anchor = Some(path.to_string());
            }
            return;
        }
        if shift {
            let visible = a.hub_visible_paths();
            if let (Some(anchor), Some(i1)) = (
                a.hub.select_anchor.as_ref().and_then(|anc| visible.iter().position(|p| p == anc)),
                visible.iter().position(|p| p == path),
            ) {
                let (lo, hi) = if anchor <= i1 { (anchor, i1) } else { (i1, anchor) };
                a.hub.selected_paths = visible[lo..=hi].to_vec();
                return;
            }
        }
        a.hub.selected_paths = vec![path.to_string()];
        a.hub.select_anchor = Some(path.to_string());
    });
}

/// Starts dragging when `p` is on a volume slider, or arms an OLE drag when on a file/folder item
/// or on the selection toolbar's drag handle.
fn begin_drag(hwnd: HWND, p: (f32, f32)) {
    enum HitDrag {
        Vol,
        ArmFile,
        Move,
    }
    let started = with_app(|a| {
        // A fresh press: a drag loop that swallowed its button-up must not eat this click.
        a.hub.did_ole_drag = false;
        a.hub.move_drag = None;
        let arm_move = |a: &mut App| {
            let mut wr = a.hub.rest;
            // SAFETY: own window.
            unsafe {
                let _ = GetWindowRect(hwnd, &mut wr);
            }
            a.hub.move_drag = Some(MoveDrag::arm(cursor_pos(), wr));
            Some(HitDrag::Move)
        };
        // Empty background moves the window; sliders and OLE drags keep priority.
        let Some((rect, action)) = hit_region(&a.hub.hits, p).cloned() else {
            return arm_move(a);
        };
        match action {
            HubAction::Volume(target) => {
                a.hub.drag = Some(Drag { target, track: rect, pct: 255 });
                Some(HitDrag::Vol)
            }
            // Files and folders are both draggable.
            HubAction::SelectFile { path, .. } => {
                a.hub.file_drag = Some((Some(path), p));
                Some(HitDrag::ArmFile)
            }
            // Media cards: Explorer-style selection on press, then arm the drag.
            HubAction::MediaCard(path) => {
                let (ctrl, shift) = modifiers();
                let visible = a.hub_visible_paths();
                let h = &mut a.hub;
                h.pending_click = press_select(&mut h.selected_paths, &mut h.select_anchor, &path, ctrl, shift, &visible)
                    .map(|pc| (path.clone(), pc));
                h.file_drag = Some((Some(path), p));
                Some(HitDrag::ArmFile)
            }
            HubAction::DragSelected => {
                a.hub.file_drag = Some((None, p));
                Some(HitDrag::ArmFile)
            }
            // Header controls still click; dragging past the threshold moves the window.
            _ if hub_ui::in_header(p) => arm_move(a),
            _ => None,
        }
    })
    .flatten();
    match started {
        Some(HitDrag::Vol) => {
            // SAFETY: own window, nothing borrowed.
            unsafe {
                SetCapture(hwnd);
            }
            update_drag(hwnd, p);
        }
        Some(HitDrag::ArmFile) => {
            // SAFETY: own window, nothing borrowed. Capture keeps the threshold check alive
            // while the pointer leaves the hub before the drag starts.
            unsafe {
                SetCapture(hwnd);
            }
            app::invalidate(hwnd);
        }
        Some(HitDrag::Move) => {
            // SAFETY: own window, nothing borrowed.
            unsafe {
                SetCapture(hwnd);
            }
        }
        None => {}
    }
}

fn modifiers() -> (bool, bool) {
    // SAFETY: stateless keyboard modifier queries.
    unsafe { (GetKeyState(VK_CONTROL.0 as i32) < 0, GetKeyState(VK_SHIFT.0 as i32) < 0) }
}

/// Explorer press rules: unselected + no modifiers selects it alone now; Shift selects the range
/// from the anchor now; Ctrl defers a toggle to the release; a plain press inside a
/// multi-selection defers collapsing to the release (so the whole selection can be dragged).
fn press_select(
    selected: &mut Vec<String>,
    anchor: &mut Option<String>,
    path: &str,
    ctrl: bool,
    shift: bool,
    visible: &[String],
) -> Option<PendingClick> {
    if ctrl {
        return Some(PendingClick::Toggle);
    }
    if shift {
        let a = anchor.as_ref().and_then(|anc| visible.iter().position(|p| p == anc));
        if let (Some(a), Some(b)) = (a, visible.iter().position(|p| p == path)) {
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            *selected = visible[lo..=hi].to_vec();
            return None;
        }
    }
    if selected.iter().any(|p| p == path) {
        return (selected.len() > 1).then_some(PendingClick::Collapse);
    }
    *selected = vec![path.to_string()];
    *anchor = Some(path.to_string());
    None
}

/// Applies a deferred press decision on a click release (no drag happened).
fn release_select(selected: &mut Vec<String>, anchor: &mut Option<String>, path: &str, pc: PendingClick) {
    match pc {
        PendingClick::Toggle => {
            if let Some(i) = selected.iter().position(|p| p == path) {
                selected.remove(i);
            } else {
                selected.push(path.to_string());
                *anchor = Some(path.to_string());
            }
        }
        PendingClick::Collapse => {
            *selected = vec![path.to_string()];
            *anchor = Some(path.to_string());
        }
    }
}

/// Neighbour of `current` `step` cards away in `visible` (clamped); the first card when nothing is selected.
fn arrow_target(visible: &[String], current: Option<&str>, step: isize) -> Option<String> {
    if visible.is_empty() {
        return None;
    }
    let Some(i) = current.and_then(|c| visible.iter().position(|p| p == c)) else {
        return Some(visible[0].clone());
    };
    let j = (i as isize + step).clamp(0, visible.len() as isize - 1) as usize;
    Some(visible[j].clone())
}

/// Moves the media selection with the arrow keys and scrolls the card into view.
fn move_selection(hwnd: HWND, step: isize) {
    let scrolled = with_app(|a| {
        if a.hub.tab != HubTab::Captures || a.hub.media_preview.is_some() || a.hub.media_tab == MediaFilter::Clipboard {
            return None;
        }
        let visible = a.hub_visible_paths();
        let current = a.hub.select_anchor.clone().or_else(|| a.hub.selected_paths.last().cloned());
        let next = arrow_target(&visible, current.as_deref(), step)?;
        let index = visible.iter().position(|p| *p == next)?;
        a.hub.selected_paths = vec![next.clone()];
        a.hub.select_anchor = Some(next);
        let (top, bottom) = hub_ui::card_span(index);
        let vh = hub_ui::viewport_height(a.hub_height());
        let max = hub_ui::max_scroll(a.hub.content, a.hub_height());
        a.hub.scroll.set_max(max);
        a.hub.scroll.set_animate(app::animations());
        Some(a.hub.scroll.ensure_visible(top, bottom, vh, 8.0))
    })
    .flatten();
    if scrolled == Some(true) && app::animations() {
        start_frames(hwnd);
    }
    app::invalidate(hwnd);
}

/// Checks if an armed press has crossed the drag threshold and runs native `DoDragDrop`.
fn maybe_start_ole_drag(hwnd: HWND, p: (f32, f32)) {
    // System drag rectangle (physical px) converted to DIPs.
    // SAFETY: stateless metric queries.
    let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXDRAG).max(1), GetSystemMetrics(SM_CYDRAG).max(1)) };
    let payload = with_app(|a| {
        let (path, start) = a.hub.file_drag.clone()?;
        let scale = a.hub_scale();
        let (dx, dy) = ((p.0 - start.0).abs(), (p.1 - start.1).abs());
        if dx <= cx as f32 / scale && dy <= cy as f32 / scale {
            return None;
        }
        let drag_paths = match path {
            Some(path) => {
                if a.hub.selected_paths.iter().any(|x| *x == path) {
                    a.hub.selected_paths.clone()
                } else {
                    a.hub.selected_paths = vec![path.clone()];
                    a.hub.select_anchor = Some(path.clone());
                    vec![path]
                }
            }
            None => {
                if a.hub.selected_paths.is_empty() {
                    return None;
                }
                a.hub.selected_paths.clone()
            }
        };
        a.hub.file_drag = None;
        a.hub.pending_click = None;
        a.hub.ole_dragging = true;
        a.hub.did_ole_drag = true;
        // Set before the modal loop: it dispatches posted WM_APP_DISMISS messages.
        a.hub.policy.on(Signal::DragStart, Fg::SELF, Instant::now());
        Some(drag_paths)
    })
    .flatten();

    if let Some(paths) = payload {
        // SAFETY: own window, nothing borrowed.
        if unsafe { GetCapture() } == hwnd {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        let thumb = drag_thumb(&paths[0]);
        let result = ole_drag::drag_files_with(
            &paths,
            thumb.as_ref().map(|(w, h, px)| DragThumb { width: *w, height: *h, bgra: px }),
        );
        let drop_target = if result == DragResult::Dropped { app::drop_target_root_at_cursor() } else { 0 };
        with_app(|a| {
            a.hub.ole_dragging = false;
            a.hub.policy.on(Signal::DragEnd { drop_target }, Fg::SELF, Instant::now());
        });
        match result {
            DragResult::Dropped => toast(Ok(format!("Shared {} file(s)", paths.len())), false),
            DragResult::Cancelled => {}
            DragResult::Failed(hr) => toast(Err(format!("Drag unavailable (0x{:08X})", hr as u32)), false),
        }
        app::invalidate(hwnd);
    }
}

/// Premultiplied BGRA thumbnail of `path` for the drag image, if one is cached.
fn drag_thumb(path: &str) -> Option<(u32, u32, std::sync::Arc<[u8]>)> {
    let shared = app::shared();
    let media = shared.media.lock().clone();
    if let Some(m) = media.iter().find(|m| m.path == path && !m.thumb_bgra.is_empty()) {
        return Some((m.thumb_width, m.thumb_height, m.thumb_bgra.clone()));
    }
    let shots = shared.shots.lock().clone();
    shots
        .iter()
        .find(|s| s.path == path && !s.thumb_bgra.is_empty())
        .map(|s| (s.thumb_width, s.thumb_height, s.thumb_bgra.clone()))
}

fn update_drag(hwnd: HWND, p: (f32, f32)) {
    let changed = with_app(|a| {
        let d = a.hub.drag.as_mut()?;
        let pct = slider_pct(d.track, p.0);
        (std::mem::replace(&mut d.pct, pct) != pct).then(|| (d.target.clone(), pct))
    });
    if let Some((target, pct)) = changed.flatten() {
        app::shared().set_volume(target, pct);
        app::invalidate(hwnd);
    }
}

/// Ends a drag; the final value stays visible until the lane has published it.
fn end_drag(hwnd: HWND) -> bool {
    let Some(d) = with_app(|a| a.hub.drag.take()).flatten() else { return false };
    let mut slot = app::shared().mixer.lock();
    let m = std::sync::Arc::make_mut(&mut *slot);
    match &d.target {
        VolTarget::Device { id, .. } => {
            m.outputs.iter_mut().chain(&mut m.inputs).filter(|x| x.id == *id).for_each(|x| x.volume_pct = d.pct)
        }
        VolTarget::Session(id) => m.sessions.iter_mut().filter(|x| x.id == *id).for_each(|x| x.volume_pct = d.pct),
    }
    drop(slot);
    // SAFETY: own window, nothing borrowed.
    unsafe {
        let _ = ReleaseCapture();
    }
    app::invalidate(hwnd);
    true
}

/// Press-feedback key of a card rect.
fn card_key(r: Rect) -> u64 {
    (u64::from(r.x.to_bits()) << 32) ^ u64::from(r.y.to_bits()) ^ (u64::from(r.w.to_bits()) << 16)
}

/// Starts the press tint on the card under `p` (rows and buttons keep their own feedback).
fn press_card(hwnd: HWND, p: (f32, f32)) {
    let pressed = with_app(|a| {
        let r = hit_region(&a.hub.hits, p).map(|(r, _)| *r).filter(|r| r.w >= CARD_MIN.0 && r.h >= CARD_MIN.1)?;
        a.hub.press.set_animate(app::animations());
        a.hub.press.press(card_key(r));
        a.hub.pressed = Some(r);
        Some(())
    })
    .flatten();
    if pressed.is_some() {
        start_frames(hwnd);
    }
}

fn release_card(hwnd: HWND) {
    let any = with_app(|a| {
        a.hub.press.release_all();
        a.hub.pressed.is_some()
    });
    if any == Some(true) {
        start_frames(hwnd);
    }
}

/// End of a precision-touchpad gesture: the list keeps going with the finger's speed.
fn fling_end(hwnd: HWND) {
    crate::frame::disarm_timer(hwnd, TIMER_FLING);
    let moving = with_app(|a| {
        let v = a.hub.fling.velocity();
        a.hub.fling.reset();
        a.hub.wheel_at = None;
        a.hub.scroll.fling(v);
        a.hub.scroll.is_moving()
    });
    if moving == Some(true) {
        start_frames(hwnd);
    }
}

fn wheel(hwnd: HWND, delta: i16) {
    let precise = i32::from(delta).abs() < 120;
    let moved = with_app(|a| {
        let max = hub_ui::max_scroll(a.hub.content, a.hub_height());
        a.hub.scroll.set_max(max);
        a.hub.scroll.set_animate(app::animations());
        if precise {
            let now = Instant::now();
            let dt = a.hub.wheel_at.map_or(1.0, |t| now.duration_since(t).as_secs_f32());
            a.hub.wheel_at = Some(now);
            a.hub.fling.push(dt, -(f32::from(delta) / 120.0) * WHEEL_STEP);
        } else {
            a.hub.fling.reset();
        }
        let (before, offset) = (a.hub.scroll.target(), a.hub.scroll.offset());
        a.hub.scroll.wheel(delta as i32, WHEEL_STEP);
        let moved = a.hub.scroll.target() != before || a.hub.scroll.offset() != offset;
        if moved && !a.hub.scroll.is_moving() {
            // Touchpad 1:1 / no-animation jump: redraw only the viewport now.
            a.paint_hub_region(Some(hub_ui::viewport_rect(a.hub_height())));
        }
        moved.then_some(a.hub.scroll.is_moving())
    })
    .flatten();
    if precise {
        crate::frame::arm_timer(hwnd, TIMER_FLING, FLING_IDLE_MS, None);
    }
    if moved == Some(true) {
        start_frames(hwnd);
    }
}

/// Esc: lightbox → selection → close (clears the session lock).
fn escape() {
    enum Step {
        Lightbox,
        Selection,
        Browser,
        Close,
    }
    let browsing = app::shared().browse_dir.lock().is_some();
    let step = with_app(|a| {
        if a.hub.media_preview.is_some() {
            Step::Lightbox
        } else if !a.hub.selected_paths.is_empty() && matches!(a.hub.tab, HubTab::Captures | HubTab::Files) {
            Step::Selection
        } else if browsing && a.hub.tab == HubTab::Files {
            Step::Browser
        } else {
            Step::Close
        }
    });
    match step {
        Some(Step::Lightbox) => act(HubAction::MediaPreview(None)),
        Some(Step::Selection) => act(HubAction::ClearSelection),
        Some(Step::Browser) => act(HubAction::BrowseClose),
        Some(Step::Close) => {
            let v = with_app(|a| a.hub.policy.on(Signal::Escape, Fg::SELF, Instant::now()));
            apply_verdict(v.or(Some(Verdict::Hide)));
        }
        None => hide(),
    }
}

fn key_down(vk: u16) {
    if vk == VK_ESCAPE.0 {
        return escape();
    }
    let hwnd = app::windows().hub;
    let (typing, media) = with_app(|a| {
        let media = a.hub.tab == HubTab::Captures && a.hub.media_tab != MediaFilter::Clipboard;
        (a.hub.tab == HubTab::Productivity && a.hub.focused, media)
    })
    .unwrap_or((false, false));
    // SAFETY: key state query.
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    let ctrl = down(VK_CONTROL);
    let shift = down(VK_SHIFT);
    match VIRTUAL_KEY(vk) {
        VK_LEFT if media && !typing => return move_selection(hwnd, -1),
        VK_RIGHT if media && !typing => return move_selection(hwnd, 1),
        VK_UP if media && !typing => return move_selection(hwnd, -(hub_ui::MEDIA_COLS as isize)),
        VK_DOWN if media && !typing => return move_selection(hwnd, hub_ui::MEDIA_COLS as isize),
        VK_RETURN if media && !typing && !ctrl => {
            if let Some(p) = focus_path() {
                shot(ShotOp::Open, p);
            }
            return;
        }
        VK_R if media && !typing && ctrl && shift => {
            if let Some(p) = focus_path() {
                shot(ShotOp::Reveal, p);
            }
            return;
        }
        VK_L if media && !typing && ctrl => {
            if let Some(p) = focus_path() {
                shot(ShotOp::Search, p);
            }
            return;
        }
        VK_SPACE if media && !typing => {
            let one = with_app(|a| match a.hub.selected_paths.as_slice() {
                [p] if a.hub.media_preview.is_none() => Some(p.clone()),
                _ => None,
            })
            .flatten();
            if let Some(p) = one {
                act(HubAction::MediaPreview(Some(p)));
            }
            return;
        }
        VK_APPS if media && !typing => return open_media_menu(None),
        VK_F10 if media && shift && !typing => return open_media_menu(None),
        VK_TAB if ctrl => {
            let Some(tab) = with_app(|a| a.hub.tab) else { return };
            return switch(neighbour(tab, if shift { -1 } else { 1 }));
        }
        VK_PRIOR => return wheel(app::windows().hub, 480),
        VK_NEXT => return wheel(app::windows().hub, -480),
        VK_RETURN if typing => add_note(),
        VK_LEFT if typing => {
            with_app(|a| a.hub.input.move_left(ctrl, shift));
        }
        VK_RIGHT if typing => {
            with_app(|a| a.hub.input.move_right(ctrl, shift));
        }
        VK_HOME if typing => {
            with_app(|a| a.hub.input.move_home(shift));
        }
        VK_END if typing => {
            with_app(|a| a.hub.input.move_end(shift));
        }
        VK_BACK if typing => {
            with_app(|a| if ctrl { a.hub.input.backspace_word() } else { a.hub.input.backspace() });
        }
        VK_DELETE if typing => {
            with_app(|a| a.hub.input.delete_forward(ctrl));
        }
        VK_A if typing && ctrl => {
            with_app(|a| a.hub.input.select_all());
        }
        VK_A if ctrl => {
            let file_tab = with_app(|a| matches!(a.hub.tab, HubTab::Files | HubTab::Captures)).unwrap_or(false);
            if file_tab {
                act(HubAction::SelectAllVisible);
                return;
            }
            return;
        }
        VK_C if !typing && ctrl && shift => {
            let paths = with_app(|a| match &a.hub.media_preview {
                Some(p) => vec![p.clone()],
                None => a.hub.selected_paths.clone(),
            })
            .unwrap_or_default();
            if !paths.is_empty() {
                app::shared().run(move || {
                    aether_launcher::clipboard::copy_text(&paths.join("\r\n"))
                        .map(|_| if paths.len() == 1 { "Path copied".into() } else { format!("{} paths copied", paths.len()) })
                });
            }
            return;
        }
        VK_C if !typing && ctrl => {
            let (has_sel, preview) =
                with_app(|a| (!a.hub.selected_paths.is_empty(), a.hub.media_preview.is_some())).unwrap_or_default();
            if media || preview {
                if has_sel || preview {
                    act(HubAction::MediaCopySelection);
                }
            } else if has_sel {
                act(HubAction::CopySelectedFiles);
            }
            return;
        }
        VK_Z if typing && ctrl => {
            with_app(|a| if shift { a.hub.input.redo() } else { a.hub.input.undo() });
        }
        VK_Y if typing && ctrl => {
            with_app(|a| a.hub.input.redo());
        }
        VK_V if typing && ctrl => {
            if let Some(t) = app::clipboard_text() {
                with_app(|a| a.hub.input.paste(&t));
            }
        }
        _ => return,
    }
    refresh(None);
}

/// The Captures item keyboard shortcuts act on: the preview, else a single selection.
fn focus_path() -> Option<String> {
    with_app(|a| match (&a.hub.media_preview, a.hub.selected_paths.as_slice()) {
        (Some(p), _) => Some(p.clone()),
        (None, [p]) => Some(p.clone()),
        _ => None,
    })
    .flatten()
}

/// Tab `step` positions along the navigation strip, wrapping.
fn neighbour(tab: HubTab, step: isize) -> HubTab {
    let all = hub_ui::RAIL_TABS;
    let i = all.iter().position(|t| *t == tab).unwrap_or(0) as isize;
    all[(i + step).rem_euclid(all.len() as isize) as usize]
}

/// Dirty rect (DIP, inflated 4 for hover fills) when the hovered hit region changes between
/// `old` and `new`; `None` when the pointer stays on the same region (or on none).
fn hover_dirty(hits: &[(Rect, HubAction)], old: Option<(f32, f32)>, new: Option<(f32, f32)>) -> Option<Rect> {
    let region = |p: Option<(f32, f32)>| p.and_then(|p| crate::scene::hit_region(hits, p)).map(|(r, _)| *r);
    let (a, b) = (region(old), region(new));
    if a == b {
        return None;
    }
    let grow = |r: Rect| Rect::new(r.x - 4.0, r.y - 4.0, r.w + 8.0, r.h + 8.0);
    match (a.map(grow), b.map(grow)) {
        (Some(a), Some(b)) => {
            let (l, t) = (a.x.min(b.x), a.y.min(b.y));
            Some(Rect::new(l, t, a.right().max(b.right()) - l, a.bottom().max(b.bottom()) - t))
        }
        (a, b) => a.or(b),
    }
}

/// Once-a-second housekeeping; returns whether a repaint is needed.
fn tick(a: &mut App) -> bool {
    let h = &mut a.hub;
    let expired = h.toast.as_ref().is_some_and(|t| !t.live());
    if expired {
        h.toast = None;
    }
    let disarm = h.armed.is_some_and(|(_, t)| t.elapsed() >= ARM_WINDOW);
    if disarm {
        h.armed = None;
    }
    let live = match h.tab {
        HubTab::AiUsage | HubTab::Schedule => true,
        HubTab::Productivity => app::shared().pomodoro_snapshot().phase != PomodoroPhase::Idle,
        _ => false,
    };
    expired || disarm || live
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: standard window procedure; all handles are our own.
    unsafe {
        match msg {
            WM_PAINT => {
                app::ack_paint(hwnd);
                if with_app(|a| a.paint_hub()).is_none() {
                    app::post(hwnd, WM_APP_REDRAW);
                }
                return LRESULT(0);
            }
            WM_APP_REDRAW => app::invalidate(hwnd),
            WM_ERASEBKGND => return LRESULT(1),
            WM_DPICHANGED => {
                // Moved onto a monitor with another scale: rebuild at the new DPI, take the
                // suggested rect.
                let dpi = (wp.0 & 0xFFFF) as u32;
                let r = *(lp.0 as *const RECT);
                // One synchronous ULW step (size + position + pixels) at the suggested rect; no
                // SetWindowPos, so there is never a frame at the old size on the new monitor.
                with_app(|a| {
                    a.hub.dpi = Some(dpi.max(96));
                    a.hub.surface.release();
                    a.hub.rest = r;
                    a.paint_hub();
                });
                return LRESULT(0);
            }
            WM_MOUSEACTIVATE => {
                let game = app::shared().game.lock().active_game.is_some();
                if game && GetForegroundWindow() != hwnd {
                    return LRESULT(MA_NOACTIVATE as isize);
                }
            }
            WM_ACTIVATE => {
                if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                    app::post(hwnd, WM_APP_DISMISS);
                }
                return LRESULT(0);
            }
            WM_APP_DISMISS => {
                // The policy keeps the Hub during OLE drags, our menu, the drop grace and the lock.
                on_dismiss(hwnd, wp.0 == DISMISS_FROM_HOOK);
                return LRESULT(0);
            }
            WM_APP_HUB_MENU => {
                pump_menu();
                return LRESULT(0);
            }
            WM_TIMER => {
                match wp.0 {
                    TIMER_TIP => {
                        app::stop_timer(hwnd, TIMER_TIP);
                        sync_tooltip(hwnd);
                    }
                    TIMER_TICK if with_app(tick) == Some(true) => app::invalidate(hwnd),
                    TIMER_FLING => fling_end(hwnd),
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                if update_move(hwnd) {
                    return LRESULT(0);
                }
                let moved = with_app(|a| {
                    let p = app::mouse_dip(lp, a.hub_scale());
                    let old = a.hub.mouse.replace(p);
                    let dirty = hover_dirty(&a.hub.hits, old, Some(p));
                    (old.is_none(), a.hub.drag.is_some(), a.hub.file_drag.is_some(), p, dirty)
                });
                if let Some((first, dragging, file_dragging, p, dirty)) = moved {
                    if first {
                        track_leave(hwnd);
                    }
                    if dragging {
                        update_drag(hwnd, p);
                    } else if file_dragging {
                        maybe_start_ole_drag(hwnd, p);
                    } else {
                        hover_tip(hwnd, Some(p));
                        // Hover changes repaint only the two affected hit regions.
                        if let Some(r) = dirty {
                            with_app(|a| a.paint_hub_region(Some(r)));
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                let dirty = with_app(|a| hover_dirty(&a.hub.hits, a.hub.mouse.take(), None)).flatten();
                hover_tip(hwnd, None);
                if let Some(r) = dirty {
                    with_app(|a| a.paint_hub_region(Some(r)));
                }
                return LRESULT(0);
            }
            WM_AETHER_FRAME => {
                let info = pacer::receive(wp.0, lp.0);
                frame(hwnd, info.dt);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                hide_tip(hwnd);
                if let Some(p) = with_app(|a| app::mouse_dip(lp, a.hub_scale())) {
                    begin_drag(hwnd, p);
                    press_card(hwnd, p);
                }
                return LRESULT(0);
            }
            WM_LBUTTONDBLCLK => {
                let hit = with_app(|a| hit_test(&a.hub.hits, app::mouse_dip(lp, a.hub_scale()))).flatten();
                match hit {
                    Some(HubAction::SelectFile { path, is_dir }) => {
                        if is_dir {
                            act(HubAction::BrowseFolder(path));
                        } else {
                            act(HubAction::OpenPath(path));
                        }
                    }
                    Some(HubAction::MediaCard(path)) => {
                        // A double-click previews; it never starts a drag.
                        let armed = with_app(|a| {
                            a.hub.pending_click = None;
                            a.hub.selected_paths = vec![path.clone()];
                            a.hub.select_anchor = Some(path.clone());
                            a.hub.file_drag.take().is_some()
                        });
                        if armed == Some(true) && GetCapture() == hwnd {
                            let _ = ReleaseCapture();
                        }
                        act(HubAction::MediaPreview(Some(path)));
                    }
                    // Double-click on the bare header docks the Hub back next to its pill.
                    None if with_app(|a| hub_ui::in_header(app::mouse_dip(lp, a.hub_scale()))) == Some(true) => {
                        reset_position(hwnd);
                    }
                    // Other targets treat the second click as a fresh press.
                    _ => {
                        if let Some(p) = with_app(|a| app::mouse_dip(lp, a.hub_scale())) {
                            begin_drag(hwnd, p);
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                release_card(hwnd);
                if end_move(hwnd) == Some(true) {
                    // The press moved the window; it is not a click.
                    return LRESULT(0);
                }
                let (armed, did_ole, pending) = with_app(|a| {
                    (
                        a.hub.file_drag.take().is_some(),
                        std::mem::replace(&mut a.hub.did_ole_drag, false),
                        a.hub.pending_click.take(),
                    )
                })
                .unwrap_or((false, false, None));
                if armed && GetCapture() == hwnd {
                    let _ = ReleaseCapture();
                }
                if did_ole {
                    // The press became an OLE drag; it is not a click.
                    return LRESULT(0);
                }
                if end_drag(hwnd) {
                    return LRESULT(0);
                }
                let hit = with_app(|a| hit_test(&a.hub.hits, app::mouse_dip(lp, a.hub_scale()))).flatten();
                match (hit, pending) {
                    (Some(HubAction::MediaCard(path)), Some((pressed, pc))) if path == pressed => {
                        with_app(|a| {
                            let h = &mut a.hub;
                            release_select(&mut h.selected_paths, &mut h.select_anchor, &path, pc);
                        });
                        app::invalidate(hwnd);
                    }
                    (Some(action), _) => act(action),
                    (None, _) => {}
                }
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                end_move(hwnd);
                with_app(|a| a.hub.file_drag = None);
                end_drag(hwnd);
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                hide_tip(hwnd);
                let hit = with_app(|a| hit_test(&a.hub.hits, app::mouse_dip(lp, a.hub_scale()))).flatten();
                match hit {
                    Some(HubAction::MediaCard(p) | HubAction::ToggleSelect(p))
                        if with_app(|a| a.hub.tab == HubTab::Captures) == Some(true) =>
                    {
                        open_media_menu(Some(&p));
                    }
                    Some(HubAction::MediaPreview(Some(p))) => open_media_menu(Some(&p)),
                    Some(HubAction::ClipCopy(id)) => open_clip_menu(id),
                    other => {
                        if let Some(action) = other.as_ref().and_then(hub_ui::secondary) {
                            act(action);
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                wheel(hwnd, (wp.0 >> 16) as u16 as i16);
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                key_down(wp.0 as u16);
                return LRESULT(0);
            }
            WM_CHAR => {
                let changed = with_app(|a| {
                    a.hub.tab == HubTab::Productivity && a.hub.focused && a.hub.input.push_unit(wp.0 as u16)
                });
                if changed == Some(true) {
                    app::invalidate(hwnd);
                }
                return LRESULT(0);
            }
            // Alt+F4 only dismisses.
            WM_CLOSE => {
                hide();
                return LRESULT(0);
            }
            WM_DESTROY => {
                remove_fg_hook();
                with_app(|a| {
                    a.hub_menu.dismiss();
                    a.hub_tooltip.hide();
                });
                HUB_MENU_HWND.store(0, Ordering::Release);
                HUB_HWND.store(0, Ordering::Release);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// Tooltip text of a header icon button.
fn tip_text(action: &HubAction, locked: bool) -> Option<&'static str> {
    match action {
        HubAction::OpenSettings => Some("Settings"),
        HubAction::ToggleLock => Some(if locked { "Unlock (hide on blur)" } else { "Lock open" }),
        HubAction::Close => Some("Close"),
        _ => None,
    }
}

fn tip_id(action: &HubAction) -> ActionId {
    match action {
        HubAction::OpenSettings => ActionId(1),
        HubAction::ToggleLock => ActionId(2),
        _ => ActionId(3),
    }
}

/// Tracks the header button under the pointer and schedules its tooltip.
fn hover_tip(hwnd: HWND, p: Option<(f32, f32)>) {
    let due = with_app(|a| {
        let now = Instant::now();
        let target = p.and_then(|p| {
            hub_ui::header_buttons()
                .into_iter()
                .zip([HubAction::OpenSettings, HubAction::ToggleLock, HubAction::Close])
                .find(|(r, _)| r.contains(p))
                .map(|(_, act)| act)
        });
        if target == a.hub.tip_hover {
            return None;
        }
        let was_visible = a.hub_tooltip.state.is_visible(now);
        a.hub.tip_hover = target.clone();
        match target.and_then(|t| tip_text(&t, a.hub.policy.locked).map(|txt| (t, txt))) {
            Some((t, txt)) => {
                let warm = a.hub.tip_warm_until;
                a.hub_tooltip.state.hover_warm(tip_id(&t), txt, now, warm);
                a.hub_tooltip.state.remaining(now)
            }
            None => {
                if was_visible {
                    a.hub.tip_warm_until = Some(now + TIP_WARM);
                }
                a.hub_tooltip.state.clear();
                a.hub_tooltip.hide();
                None
            }
        }
    })
    .flatten();
    match due {
        Some(d) if d.is_zero() => sync_tooltip(hwnd),
        Some(d) => {
            // SAFETY: own window.
            unsafe {
                SetTimer(Some(hwnd), TIMER_TIP, d.as_millis().clamp(1, 5000) as u32, None);
            }
        }
        None => {}
    }
}

fn hide_tip(hwnd: HWND) {
    app::stop_timer(hwnd, TIMER_TIP);
    with_app(|a| {
        a.hub_tooltip.state.clear();
        a.hub_tooltip.hide();
        a.hub.tip_hover = None;
    });
}

fn sync_tooltip(hwnd: HWND) {
    let tokens = DesignTokens::from_config(&app::config());
    let mut wr = RECT::default();
    // SAFETY: own window rect.
    if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() {
        return;
    }
    with_app(|a| {
        let Some(t) = a.hub.tip_hover.clone() else { return };
        let idx = match t {
            HubAction::OpenSettings => 0,
            HubAction::ToggleLock => 1,
            _ => 2,
        };
        let r = hub_ui::header_buttons()[idx];
        let mon = &a.bar.monitor;
        let scale = a.hub_scale();
        let target = aether_ui::scene::Rect::new(
            wr.left as f32 + r.x * scale,
            wr.top as f32 + r.y * scale,
            r.w * scale,
            r.h * scale,
        );
        let m = mon.rect;
        let work = aether_ui::scene::Rect::new(m.left as f32, m.top as f32, (m.right - m.left) as f32, (m.bottom - m.top) as f32);
        a.hub_tooltip.side = TipSide::Below;
        let dpi = mon.dpi.max(96);
        let _ = a.hub_tooltip.sync(a.gfx.ui(), &tokens, target, work, dpi, Instant::now());
    });
}

/// Requests a `WM_MOUSELEAVE` for `hwnd`.
pub fn track_leave(hwnd: HWND) {
    let mut t = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    // SAFETY: struct sized correctly.
    unsafe {
        let _ = TrackMouseEvent(&mut t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(m: &mut WinMotion, secs: f32) -> Vec<(f32, f32, f32)> {
        let mut out = Vec::new();
        let mut t = 0.0;
        while t < secs {
            m.step(1.0 / 60.0);
            out.push((m.p(), f32::from(m.alpha()), m.offset()));
            t += 1.0 / 60.0;
        }
        out
    }

    #[test]
    fn window_motion_opens_with_a_spring_and_closes_in_140ms() {
        let mut m = WinMotion::default();
        assert!(m.gone() && m.alpha() == 0, "starts closed");
        m.go(true, true);
        assert!(m.alpha() == 0 && (m.offset() - OPEN_SLIDE_DIP).abs() < 1e-4, "position + alpha only, no scale");
        let frames = run(&mut m, 1.0);
        for (p, alpha, off) in &frames {
            assert!((0.0..=1.0).contains(p));
            assert!((0.0..=255.0).contains(alpha));
            assert!((0.0..=OPEN_SLIDE_DIP).contains(off));
        }
        assert!(m.settled() && m.alpha() == 255 && m.offset() == 0.0);

        m.go(false, true);
        assert!(!m.gone());
        let frames = run(&mut m, CLOSE_SECS + 0.02);
        assert!(frames.windows(2).all(|w| w[1].0 <= w[0].0), "close is monotonic");
        assert!(frames.iter().all(|f| f.2 <= CLOSE_SLIDE_DIP + 1e-4));
        assert!(m.gone() && m.alpha() == 0);
        // 140 ms at 60 fps is 9 frames.
        let mut m2 = WinMotion::default();
        m2.go(true, false);
        m2.go(false, true);
        let steps = (0..30).take_while(|_| m2.step(1.0 / 60.0)).count();
        assert!((7..=9).contains(&steps), "{steps}");
    }

    #[test]
    fn window_motion_reverses_mid_flight_and_snaps_without_animation() {
        let mut m = WinMotion::default();
        m.go(true, true);
        run(&mut m, 0.5);
        m.go(false, true);
        m.step(0.05);
        let mid = m.p();
        assert!(mid > 0.0 && mid < 1.0);
        m.go(true, true);
        assert!((m.p() - mid).abs() < 1e-4, "reopening starts where the close left off");
        m.go(false, false);
        assert!(m.gone());
        m.go(true, false);
        assert!(m.settled() && m.alpha() == 255);
    }

    #[test]
    fn ctrl_tab_walks_the_six_rail_tabs_and_wraps() {
        let rail = hub_ui::RAIL_TABS;
        assert_eq!(rail.len(), 6);
        let mut t = rail[0];
        for expected in rail {
            assert_eq!(t, *expected);
            t = neighbour(t, 1);
        }
        assert_eq!(t, rail[0]);
        assert_eq!(neighbour(rail[0], -1), rail[5]);
        // Metrics is reachable but off the rail; Ctrl+Tab from it lands on the rail.
        assert!(rail.contains(&neighbour(HubTab::Metrics, 1)));
    }

    #[test]
    fn legacy_tabs_route_to_their_v5_homes() {
        assert_eq!(entry(HubTab::Network), Entry::ControlCenter);
        assert_eq!(entry(HubTab::Audio), Entry::ControlCenter);
        assert_eq!(entry(HubTab::Productivity), Entry::Today);
        assert_eq!(entry(HubTab::Metrics), Entry::Hub(HubTab::Metrics));
        for t in hub_ui::RAIL_TABS {
            assert_eq!(entry(*t), Entry::Hub(*t), "rail tabs open themselves");
            assert_eq!(route(*t), *t);
        }
        for t in HubTab::ALL {
            let r = route(*t);
            assert!(hub_ui::RAIL_TABS.contains(&r) || r == HubTab::Metrics, "{t:?} -> {r:?}");
        }
    }

    #[test]
    fn paced_frames_pick_the_cheapest_commit() {
        assert_eq!(frame_work(false, false, false), None);
        assert_eq!(frame_work(true, false, false), Some(FrameWork::Move), "open/close is a ULW transform");
        assert_eq!(frame_work(true, true, false), Some(FrameWork::Viewport));
        assert_eq!(frame_work(false, true, true), Some(FrameWork::Full));
    }

    #[test]
    fn hover_repaints_only_the_changed_regions() {
        let hits = vec![
            (Rect::new(10.0, 10.0, 40.0, 20.0), HubAction::Tab(HubTab::Files)),
            (Rect::new(10.0, 50.0, 40.0, 20.0), HubAction::Tab(HubTab::Gaming)),
        ];
        assert_eq!(hover_dirty(&hits, Some((12.0, 12.0)), Some((30.0, 15.0))), None, "same region");
        assert_eq!(hover_dirty(&hits, Some((200.0, 200.0)), Some((300.0, 300.0))), None, "no region");
        assert_eq!(hover_dirty(&hits, None, Some((12.0, 12.0))), Some(Rect::new(6.0, 6.0, 48.0, 28.0)));
        let u = hover_dirty(&hits, Some((12.0, 12.0)), Some((12.0, 55.0))).unwrap();
        assert_eq!(u, Rect::new(6.0, 6.0, 48.0, 68.0), "union of both, inflated");
    }

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn explorer_press_and_release_selection() {
        let visible = v(&["a", "b", "c", "d"]);
        let (mut sel, mut anchor) = (Vec::new(), None);
        // Plain press on an unselected card selects it now.
        assert_eq!(press_select(&mut sel, &mut anchor, "b", false, false, &visible), None);
        assert_eq!((sel.clone(), anchor.clone()), (v(&["b"]), Some("b".into())));
        // Shift selects the range from the anchor now.
        assert_eq!(press_select(&mut sel, &mut anchor, "d", false, true, &visible), None);
        assert_eq!(sel, v(&["b", "c", "d"]));
        // A plain press inside the multi-selection keeps it (drag), collapsing on release.
        assert_eq!(press_select(&mut sel, &mut anchor, "c", false, false, &visible), Some(PendingClick::Collapse));
        assert_eq!(sel.len(), 3);
        release_select(&mut sel, &mut anchor, "c", PendingClick::Collapse);
        assert_eq!(sel, v(&["c"]));
        // Ctrl defers a toggle.
        assert_eq!(press_select(&mut sel, &mut anchor, "a", true, false, &visible), Some(PendingClick::Toggle));
        assert_eq!(sel, v(&["c"]));
        release_select(&mut sel, &mut anchor, "a", PendingClick::Toggle);
        assert_eq!(sel, v(&["c", "a"]));
        release_select(&mut sel, &mut anchor, "c", PendingClick::Toggle);
        assert_eq!(sel, v(&["a"]));
        // A single selected card needs no deferred action.
        assert_eq!(press_select(&mut sel, &mut anchor, "a", false, false, &visible), None);
    }

    #[test]
    fn arrows_move_and_clamp() {
        let visible = v(&["a", "b", "c", "d", "e"]);
        assert_eq!(arrow_target(&visible, None, 1).as_deref(), Some("a"));
        assert_eq!(arrow_target(&visible, Some("b"), 2).as_deref(), Some("d"));
        assert_eq!(arrow_target(&visible, Some("d"), 2).as_deref(), Some("e"));
        assert_eq!(arrow_target(&visible, Some("a"), -1).as_deref(), Some("a"));
        assert_eq!(arrow_target(&[], Some("a"), 1), None);
    }

    #[test]
    fn foreign_overlay_class_is_not_our_menu() {
        // An invalid HWND is foreign; our menu is identified by HWND identity only.
        assert_eq!(hub_fg(HWND::default(), HWND::default()).class, FgClass::Foreign);
    }
}
