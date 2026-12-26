//! Schema-driven Settings sections and the live Bar Composer.
//!
//! Everything here is pure: [`build`] turns state and config into a [`Frame`] of draw commands and
//! hit targets, and [`edit`] applies a hit target to a [`Config`]. `settings_window` owns the Win32
//! side.

pub mod appearance;
pub mod corner_editor;
pub mod displays;
mod startup;
pub mod bar_composer;
pub mod quick;
pub mod schema;
pub mod sections;
pub mod win_catalog;

use std::time::Instant;

use aether_types::{
    AccentChoice, BarLayoutConfig, BarZone, Config, DesignTokens, PresetId, QuickActionKind, SettingKind, SettingValue, ThemeName,
    ThemePalette,
};
use aether_ui::motion::{FadeThrough, PressFeedback, SelectionPill, SmoothScroll, SurfaceReveal, ToggleThumb};
use aether_ui::scene::{Align, Canvas, Cmd, FontRole, Rect};
use aether_ui::widgets::{
    clamp_scroll, focus_ring, Badge, Button, ButtonStyle, Dropdown, ListAction, ScrollArea, Segmented,
    Slider, TabItem, TabStripMode, Tabs, TextInputWidget, Toggle, Tone, FLUENT_ICONS, GLYPH_DOWN, GLYPH_REMOVE,
    GLYPH_UP,
};

use crate::input::TextInput;
use crate::launcher_widgets::WidgetId;
use appearance::RevertGuard;
use schema::{SECTIONS, SPECS};

/// Dropdowns with at most this many choices are drawn as a segmented control.
const MAX_SEGMENTS: usize = 3;
/// Widest content column, in unscaled DIPs.
const COLUMN_W: f32 = 680.0;
const RAIL_W: f32 = 208.0;
/// Horizontal padding inside a card; hairlines start here too.
pub(super) const ROW_PAD: f32 = 16.0;
pub(super) const GROUP_GAP: f32 = 20.0;

/// Collapsed part of a section. Opened per session and closed when the section changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disclosure {
    FineTune,
    ClipLimits,
    Toml,
    Diagnostics,
    /// Top bar: "Clear usage history".
    Usage,
    /// System ▸ Personalization: apps the window styler and tiling leave alone.
    WmExclude,
    SharedCorners,
    /// Dock & desktop: the less common Windows replacements.
    MoreWindows,
    /// Dock & desktop: window borders, corners and tiling past the master switch.
    WmFineTune,
    /// Spotlight & files: web answers, shortcuts and preferred apps.
    MoreSpotlight,
    /// System: gaming, AI usage and media.
    MoreSystem,
}

/// Content of a [`Ui::card`].
#[derive(Clone, Copy)]
pub enum Item<'a> {
    /// Setting, by id.
    Spec(&'a str),
    /// Collapsible row followed by its items while open. Hidden when it has items but none is visible.
    More(Disclosure, &'a str, &'a [Item<'a>]),
}

/// Resolved card row.
#[derive(Clone, Copy)]
enum Line<'a> {
    Spec(usize),
    More(Disclosure, &'a str),
}

/// Focusable text field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Search,
    /// Text setting, by index into [`SPECS`].
    Spec(usize),
    /// Label of the module open in the composer.
    Label,
    /// Custom glyph of the module open in the composer.
    Glyph,
    /// New game folder.
    GameDir,
}

/// One fix action of a failing Full Shell health line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fix {
    /// Hide the Windows taskbar again.
    Trays,
    /// Re-place the top bar on every display.
    Bars,
    /// Reinstall the keyboard hook.
    WinKey,
    /// Hide the desktop icons again.
    Icons,
    /// Read the tray icons again.
    Tray,
}

/// Caption button of Snow's own title bar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Caption {
    #[default]
    Minimize,
    Maximize,
    Close,
}

impl Caption {
    fn glyph(self, maximized: bool) -> &'static str {
        match self {
            Caption::Minimize => "\u{E921}",
            Caption::Maximize if maximized => "\u{E923}",
            Caption::Maximize => "\u{E922}",
            Caption::Close => "\u{E8BB}",
        }
    }
}

/// Window chrome the title bar draws from; set by the window from non-client messages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Chrome {
    pub maximized: bool,
    pub hover: Option<Caption>,
    pub pressed: Option<Caption>,
}

/// Title bar height, in unscaled DIPs.
pub const TITLE_H: f32 = 40.0;
const CAPTION_W: f32 = 46.0;

/// Title bar geometry: a drag strip across the window and three caption buttons at its right.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TitleBar {
    pub bar: Rect,
    pub buttons: [(Caption, Rect); 3],
}

impl TitleBar {
    pub fn new(w: f32, s: f32) -> Self {
        let (h, bw) = (TITLE_H * s, CAPTION_W * s);
        let at = |n: f32| Rect::new(w - bw * n, 0.0, bw, h);
        Self {
            bar: Rect::new(0.0, 0.0, w, h),
            buttons: [(Caption::Minimize, at(3.0)), (Caption::Maximize, at(2.0)), (Caption::Close, at(1.0))],
        }
    }

    pub fn button_at(&self, p: (f32, f32)) -> Option<Caption> {
        self.buttons.iter().find(|(_, r)| r.contains(p)).map(|b| b.0)
    }
}

/// Hit target. Setting indices refer to [`SPECS`], module indices to `bar_layout.modules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Section(usize),
    StartupToggle(usize),
    Display(usize),
    BarOn(usize),
    DockOn(usize),
    UseShared,
    /// Selected display: turn its corners off.
    CornersOff,
    RestoreCorners,
    /// Drop corners saved for disconnected displays.
    ForgetCorners,
    /// Open the full-monitor corner editor on the selected display.
    EditCorners,
    Focus(Field),
    ClearSearch,
    Toggle(usize),
    Slider(usize),
    Open(usize),
    Pick(usize, usize),
    Dismiss,
    Button(usize),
    Theme(ThemeName),
    /// Accent chip in Appearance (`[appearance] accent`).
    Accent(AccentChoice),
    DismissBanner,
    Zone(Option<BarZone>),
    ResetBar,
    Module(usize),
    Visible(usize),
    Move(usize, bool),
    Mode(usize),
    CycleZone(usize),
    ClearLabel(usize),
    ClearIcon(usize),
    Preset(usize, usize),
    GameDirs(ListAction),
    /// Opt-in prompt-free game launch tasks; `Remove` is performed by the host (one UAC prompt).
    GameTasks(ListAction),
    Keep,
    Revert,
    Thumb,
    Disclose(Disclosure),
    /// Setting row around its control; only meaningful to a right click.
    Row(usize),
    /// Quick setup card button: applies Full Shell, Companion or Gamer (30 s Keep/Revert).
    QuickPreset(PresetId),
    /// Keep / Revert of an applied preset (30 s window).
    PresetKeep,
    PresetRevert,
    /// Fix action of a failing Full Shell health line.
    Fix(Fix),
    /// Copies the registry path of the Windows key policy (never edits it).
    CopyPolicyPath,
    /// Composer "\u{2026}" menu (Reset bar layout).
    BarMore,
    /// Leaves the Reset bar layout confirmation.
    ResetBarCancel,
    /// v5.1 migration notice: restore the pre-migration layout (Keep/Revert).
    NoticeUndo,
    /// v5.1 migration notice: apply the Minimal layout (Keep/Revert).
    NoticeMinimal,
    NoticeDismiss,
    /// Add or remove a widget from the empty Spotlight row.
    WidgetToggle(WidgetId),
    /// Move a Spotlight widget left (`-1`) or right (`1`).
    WidgetMove(WidgetId, i8),
    /// Resize a Spotlight widget larger (`true`) or smaller (`false`).
    WidgetResize(WidgetId, bool),
    /// System ▸ Windows settings: open a category of [`win_catalog::CATEGORIES`].
    WinCategory(usize),
    /// Back from a Windows settings category to the list.
    WinBack,
    /// Native Windows preference row of [`win_catalog::ITEMS`]: flip, step by ±1, or pick a value.
    WinToggle(usize),
    WinStep(usize, i8),
    WinPick(usize, usize),
    /// Hand a [`win_catalog::ITEMS`] row to Snow's surface or Windows Settings ([`win_catalog::route`]).
    WinOpen(usize),
}

/// Window springs, stepped by paced frames (`WM_AETHER_FRAME`); everything settled = 0 Hz.
#[derive(Debug, Default)]
pub struct Motion {
    pub snow: f32,
    /// Sidebar selection highlight gliding between sections.
    pub rail: SelectionPill,
    pub display: SelectionPill,
    pub menu: Option<SurfaceReveal>,
    /// Section content fade-through on a section switch.
    pub fade: FadeThrough,
    /// Pixel-smooth content scrolling; `SettingsState::scroll` mirrors its offset.
    pub scroll: SmoothScroll,
    /// Live toggle thumbs (`THUMB`) and press squish (`PRESS`), by their toggle action.
    pub toggles: Vec<(Act, ToggleThumb)>,
    /// Pressed cards (fill scale and tint only, never text).
    pub press: PressFeedback<Act>,
}

impl Motion {
    pub fn set_animate(&mut self, on: bool) {
        if !on { self.snow = 0.; }
        self.rail.set_animate(on);
        self.display.set_animate(on);
        if let Some(menu) = &mut self.menu { menu.set_animate(on); }
        self.fade.set_animate(on);
        self.scroll.set_animate(on);
        self.press.set_animate(on);
        for (_, t) in &mut self.toggles {
            t.set_animate(on);
        }
    }

    /// Advances every spring; returns whether anything still moves. Settled, released thumbs are
    /// dropped so a later config change elsewhere is drawn as stored.
    pub fn step(&mut self, dt: f32) -> bool {
        let mut moving = self.rail.step(dt) | self.display.step(dt) | self.fade.step(dt) | self.scroll.step(dt) | self.press.step(dt);
        self.snow = (self.snow - dt / 1.65).max(0.);
        moving |= self.snow > 0.;
        if let Some(menu) = &mut self.menu {
            if menu.step(dt) {
                moving = true;
            } else {
                self.menu = None;
            }
        }
        self.toggles.retain_mut(|(_, t)| {
            let m = t.step(dt);
            moving |= m;
            m || t.pressed() > 0.001
        });
        moving
    }

    pub fn is_moving(&self) -> bool {
        self.snow > 0. || self.rail.is_moving() || self.display.is_moving()
            || self.menu.as_ref().is_some_and(SurfaceReveal::is_moving)
            || self.fade.is_moving()
            || self.scroll.is_moving()
            || self.press.is_moving()
            || !self.toggles.is_empty()
    }

    pub fn thumb(&self, act: Act) -> Option<&ToggleThumb> {
        self.toggles.iter().find(|(a, _)| *a == act).map(|(_, t)| t)
    }

    fn thumb_mut(&mut self, act: Act, on: bool) -> &mut ToggleThumb {
        let i = match self.toggles.iter().position(|(a, _)| *a == act) {
            Some(i) => i,
            None => {
                self.toggles.push((act, ToggleThumb::new(on)));
                self.toggles.len() - 1
            }
        };
        &mut self.toggles[i].1
    }

    /// Pointer down / up on a toggle currently drawn as `on`.
    pub fn press(&mut self, act: Act, on: bool, down: bool) {
        self.thumb_mut(act, on).press(down);
    }

    /// The toggle's value changed from `!on` to `on`: the thumb travels.
    pub fn flip(&mut self, act: Act, on: bool) {
        self.thumb_mut(act, !on).set(on);
    }
}

/// Slider drag in progress. The value is only applied on release, so a drag never relayouts the
/// shell (or this window) under the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drag {
    pub spec: usize,
    pub track: Rect,
    pub value: f32,
}

impl Drag {
    /// Follows the pointer; returns whether the pending value changed.
    pub fn follow(&mut self, x: f32) -> bool {
        let SettingKind::Slider { min, max, step, .. } = SPECS[self.spec].kind else { return false };
        let v = aether_ui::widgets::value_at_x(self.track, min, max, step, x);
        std::mem::replace(&mut self.value, v) != v
    }
}

#[derive(Default)]
pub struct SettingsState {
    pub startup: Option<Vec<aether_system::startup::StartupEntry>>,
    pub startup_loading: bool,
    pub section: usize,
    pub screens: Vec<crate::appbar::MonitorInfo>,
    pub selected_display: Option<String>,
    pub search: TextInput,
    pub focus: Option<Field>,
    /// Editor for every focused field except the search box.
    pub edit: TextInput,
    pub edit_scroll: f32,
    pub scroll: f32,
    /// Open dropdown: setting index and popup scroll.
    pub popup: Option<(usize, f32)>,
    pub drag: Option<Drag>,
    pub guard: RevertGuard,
    pub zone: Option<BarZone>,
    /// Module expanded in the composer.
    pub module: Option<usize>,
    /// A first click on the legacy re-import asks for a second one.
    pub confirm_reimport: bool,
    pub status: Option<(String, bool)>,
    /// Raw config for the preview, once it has been read.
    pub toml: Option<String>,
    /// Open [`Disclosure`]s as a bit set.
    pub open: u16,
    /// A legacy config exists that could be imported.
    pub legacy_exists: bool,
    /// The composer shows the Reset bar layout confirmation (opened from its "\u{2026}" menu).
    pub confirm_reset_bar: bool,
    /// Live Full Shell health (Desktop), refreshed by the window.
    pub health: Option<sections::Health>,
    /// What the center action shows right now in Auto (usage engine).
    pub quick_now: Option<QuickActionKind>,
    /// Pre-v5.1 bar layout while the one-row migration notice is due.
    pub bar_notice: Option<BarLayoutConfig>,
    /// The pending Keep/Revert session (`confirm::view()`), mirrored as the bottom bar.
    pub preset_pending: Option<crate::confirm::ConfirmView>,
    /// Frame pacing diagnostics line (Gaming, AI & system).
    pub pacing: Option<String>,
    /// Live native file index status (Spotlight & files).
    pub file_index: Option<aether_files::FileIndexStatus>,
    /// Currently keyboard-focused interactive control (Tab / Shift+Tab); `None` during pointer use.
    pub kbd_focus: Option<Act>,
    /// Open Windows settings category (System).
    pub win_category: Option<usize>,
    /// Live native Windows preferences, refreshed by the window.
    pub win_prefs: win_catalog::WinPrefs,
    pub motion: Motion,
    pub chrome: Chrome,
}

impl SettingsState {
    pub fn go(&mut self, section: usize) {
        let section = section.min(SECTIONS.len() - 1);
        if section != self.section {
            self.motion.fade.start();
        }
        self.startup = None;
        self.section = section;
        self.search.set("");
        self.set_scroll(0.0);
        self.popup = None;
        self.module = None;
        self.focus = None;
        self.kbd_focus = None;
        self.open = 0;
        self.confirm_reset_bar = false;
        self.win_category = None;
    }

    /// Jumps the content to `offset` (no glide).
    pub fn set_scroll(&mut self, offset: f32) {
        self.scroll = if offset.is_finite() { offset.max(0.0) } else { 0.0 };
        self.motion.scroll.jump_to(self.scroll);
    }

    pub fn is_open(&self, d: Disclosure) -> bool {
        self.open & (1 << d as u16) != 0
    }

    pub fn disclose(&mut self, d: Disclosure) {
        self.open ^= 1 << d as u16;
    }

    pub fn searching(&self) -> bool {
        !self.search.text().trim().is_empty()
    }

    /// Stored text a field starts editing from.
    pub fn field_text(&self, field: Field, cfg: &Config) -> String {
        let module = self.module.and_then(|i| cfg.bar_layout.modules.get(i));
        match field {
            Field::Search => self.search.text().to_string(),
            Field::Spec(i) => match schema::get(cfg, SPECS[i].id) {
                Some(SettingValue::Text(t)) => t,
                _ => String::new(),
            },
            Field::Label => module.and_then(|m| m.label.clone()).unwrap_or_default(),
            Field::Glyph => module.and_then(|m| m.icon.clone()).unwrap_or_default(),
            Field::GameDir => String::new(),
        }
    }

    pub fn focus_field(&mut self, field: Field, cfg: &Config) {
        if self.focus == Some(field) {
            return;
        }
        if field != Field::Search {
            let text = self.field_text(field, cfg);
            self.edit.set(text);
            self.edit_scroll = 0.0;
        }
        self.focus = Some(field);
    }

    pub fn editor(&mut self) -> Option<&mut TextInput> {
        match self.focus? {
            Field::Search => Some(&mut self.search),
            _ => Some(&mut self.edit),
        }
    }

    /// Writes the focused field into `cfg`: `Ok(true)` when it changed, `Err` when it is invalid.
    pub fn commit_field(&self, cfg: &mut Config) -> Result<bool, &'static str> {
        let Some(field) = self.focus else { return Ok(false) };
        let text = self.edit.text();
        if field != Field::GameDir && text.trim() == self.field_text(field, cfg).trim() {
            return Ok(false);
        }
        match field {
            Field::Search => Ok(false),
            Field::Spec(i) => match schema::set(cfg, SPECS[i].id, &SettingValue::Text(text.into())) {
                true => Ok(true),
                false if SPECS[i].id.ends_with("hotkey") => Err("Not a valid hotkey, try Alt+Space"),
                false if SPECS[i].id == "appearance.custom_accent" => Err("Use a hex color such as #6FA8DC"),
                false => Err("That value is not valid"),
            },
            Field::Label => Ok(self.module.is_some_and(|i| bar_composer::set_label(&mut cfg.bar_layout, i, text))),
            Field::Glyph => {
                let Some(i) = self.module else { return Ok(false) };
                let glyph = Some(text).filter(|t| !t.trim().is_empty());
                match bar_composer::set_icon(&mut cfg.bar_layout, i, glyph) {
                    true => Ok(true),
                    false => Err("Use exactly one character or emoji"),
                }
            }
            Field::GameDir => Ok(sections::add_game_dir(cfg, text)),
        }
    }
}

/// Applies a hit target that is a plain config edit; returns whether `cfg` changed.
pub fn edit(act: Act, cfg: &mut Config) -> bool {
    let bar = &mut cfg.bar_layout;
    match act {
        Act::Toggle(i) => match schema::get(cfg, SPECS[i].id) {
            Some(SettingValue::Bool(b)) => schema::set(cfg, SPECS[i].id, &SettingValue::Bool(!b)),
            _ => false,
        },
        Act::Pick(i, k) => {
            let SettingKind::Dropdown { choices } = SPECS[i].kind else { return false };
            let Some((key, _)) = choices.get(k) else { return false };
            let next = SettingValue::Choice((*key).into());
            schema::get(cfg, SPECS[i].id).as_ref() != Some(&next) && schema::set(cfg, SPECS[i].id, &next)
        }
        Act::Theme(t) => std::mem::replace(&mut cfg.theme, t) != t,
        Act::Accent(a) => std::mem::replace(&mut cfg.appearance.accent, a) != a,
        Act::DismissBanner => !std::mem::replace(&mut cfg.desktop.first_run_banner_dismissed, true),
        Act::ResetBar => {
            let before = bar.clone();
            bar_composer::reset(bar);
            *bar != before
        }
        Act::NoticeMinimal => schema::apply_layout_preset(bar, "minimal"),
        Act::Visible(i) => bar_composer::toggle_visible(bar, i),
        Act::Move(i, down) => bar_composer::reorder(bar, i, down),
        Act::Mode(i) => bar_composer::cycle_mode(bar, i),
        Act::CycleZone(i) => bar_composer::cycle_zone(bar, i),
        Act::ClearLabel(i) => bar_composer::set_label(bar, i, ""),
        Act::ClearIcon(i) => bar_composer::set_icon(bar, i, None),
        Act::Preset(i, preset) => {
            FLUENT_ICONS.get(preset).is_some_and(|p| bar_composer::set_icon(bar, i, Some(p.glyph)))
        }
        Act::GameDirs(a) => a.apply(&mut cfg.gaming.extra_game_dirs),
        Act::GameTasks(a @ (ListAction::MoveUp(_) | ListAction::MoveDown(_))) => a.apply(&mut cfg.gaming.elevated_game_tasks),
        Act::WidgetToggle(id) => crate::launcher_widgets::toggle_widget(&mut cfg.launcher_widgets, id),
        Act::WidgetMove(id, delta) => crate::launcher_widgets::move_widget(&mut cfg.launcher_widgets, id, isize::from(delta)),
        Act::WidgetResize(id, larger) => crate::launcher_widgets::resize_widget(&mut cfg.launcher_widgets, id, larger),
        _ => false,
    }
}

/// Follow-up work in the shell after a config change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Effects {
    pub reposition: bool,
    pub hotkeys: bool,
    pub win_key: bool,
    pub clock: bool,
    pub dock: bool,
    pub hot_corners: bool,
    pub taskbar: bool,
    /// Desktop icons must be hidden or shown again.
    pub icons: bool,
    /// `[wm]` styler / tiling changed (`app::sync_wm`).
    pub wm: bool,
    /// Full Shell lock / freeze inputs changed (`app::sync_shell_guard`).
    pub shell_guard: bool,
}

impl Effects {
    pub const ALL: Self = Self {
        reposition: true,
        hotkeys: true,
        win_key: true,
        clock: true,
        dock: true,
        hot_corners: true,
        taskbar: true,
        icons: true,
        wm: true,
        shell_guard: true,
    };

    pub fn between(old: &Config, new: &Config) -> Self {
        let wk = |c: &Config| {
            (
                c.replace_win_key, c.desktop.replace_win_s, c.desktop.shell_chords, c.desktop.replace_osd,
                c.desktop.pass_media_keys, c.desktop.alt_tab, c.apps.settings_win_i, c.wm.tiling_chords,
            )
        };
        Self {
            reposition: old.monitor != new.monitor || (old.bar_height, old.edge, old.opacity) != (new.bar_height, new.edge, new.opacity),
            hotkeys: (&old.launcher_hotkey, &old.lens_hotkey, &old.dock.hotkey)
                != (&new.launcher_hotkey, &new.lens_hotkey, &new.dock.hotkey),
            win_key: wk(old) != wk(new),
            clock: old.show_seconds != new.show_seconds,
            dock: old.dock != new.dock,
            hot_corners: old.hot_corners != new.hot_corners,
            taskbar: old.desktop.taskbar_mode != new.desktop.taskbar_mode,
            icons: old.desktop.hide_desktop_icons != new.desktop.hide_desktop_icons,
            // The styler paints accent borders and tinted captions from the palette.
            wm: old.wm != new.wm
                || (new.wm.enabled && (old.theme, &old.appearance.accent, &old.appearance.custom_accent)
                    != (new.theme, &new.appearance.accent, &new.appearance.custom_accent)),
            shell_guard: old.shell != new.shell
                || (old.desktop.taskbar_mode, old.replace_win_key) != (new.desktop.taskbar_mode, new.replace_win_key),
        }
    }
}

/// Drawn text box, for mapping clicks to carets.
#[derive(Debug, Clone, Copy)]
pub struct TextSlot {
    pub field: Field,
    /// Text viewport.
    pub rect: Rect,
    pub scroll: f32,
}

pub struct Frame {
    pub canvas: Canvas<Act>,
    pub sliders: Vec<(usize, Rect)>,
    pub texts: Vec<TextSlot>,
    pub area: ScrollArea,
    /// Viewport and content heights of the open dropdown.
    pub popup: Option<(f32, f32)>,
    /// Where the sidebar selection pill should rest (`None` while searching).
    pub rail_target: Option<Rect>,
    pub display_pill: Option<SelectionPill>,
    pub title: TitleBar,
}

pub struct Ui<'a> {
    pub c: Canvas<Act>,
    pub st: &'a SettingsState,
    pub cfg: &'a Config,
    pub measure: &'a dyn Fn(&str, FontRole) -> f32,
    pub viewport: Rect,
    x: f32,
    y: f32,
    w: f32,
    sliders: Vec<(usize, Rect)>,
    texts: Vec<TextSlot>,
    trigger: Option<Rect>,
    display_pill: Option<SelectionPill>,
}

impl Ui<'_> {
    fn s(&self) -> f32 {
        self.c.tokens.ui_scale
    }

    fn control_h(&self) -> f32 {
        (30.0 * self.s()).max(self.c.tokens.body_size * 1.9)
    }

    /// Row height: 44, or 54 with a detail line, growing with large fonts.
    fn row_h(&self, detail: bool) -> f32 {
        let t = &self.c.tokens;
        let (s, text) = (t.ui_scale, t.body_size * 1.5);
        match detail {
            true => (54.0 * s).max(text + t.small_size * 1.5 + 10.0 * s),
            false => (44.0 * s).max(text + 16.0 * s),
        }
        .round()
    }

    /// Reserves the next `h` DIPs of the column, followed by `gap`.
    fn take(&mut self, h: f32, gap: f32) -> Rect {
        let r = Rect::new(self.x, self.y, self.w, h);
        self.y += h + gap;
        r
    }

    fn group(&mut self, title: &str) {
        let (s, small) = (self.s(), self.c.tokens.small_size);
        self.y += GROUP_GAP * s;
        let r = self.take(small * 1.5, 8.0 * s);
        let ink = self.c.pal.muted;
        let pad = ROW_PAD * s;
        let r = Rect::new(r.x + pad, r.y, (r.w - 2.0 * pad).max(0.0), r.h);
        self.c.text(r, title, FontRole::Small, ink, Align::Left);
    }

    fn note(&mut self, text: &str) {
        let (s, body) = (self.s(), self.c.tokens.body_size);
        let r = self.take(body * 2.0, 4.0 * s);
        let ink = self.c.pal.muted;
        self.c.text(r, text, FontRole::Small, ink, Align::Left);
    }

    /// Every setting of a section except `skip`, as one card.
    fn section_rows(&mut self, section: &str, skip: &[&str]) {
        let items: Vec<Item<'_>> = SPECS
            .iter()
            .filter(|s| s.section == section && !skip.contains(&s.id))
            .map(|s| Item::Spec(s.id))
            .collect();
        let mut lines = Vec::new();
        self.resolve(&items, &mut lines);
        self.lines(&lines);
    }

    /// Toggle drawn from its live thumb while one animates.
    fn toggle(&mut self, on: bool, r: Rect, act: Act) {
        let mut t = Toggle::new(on);
        if let Some(thumb) = self.st.motion.thumb(act).filter(|t| t.is_on() == on) {
            t = t.thumb(thumb).press(thumb.pressed());
        }
        t.draw(&mut self.c, r, Some(act));
    }

    fn shown(&self, id: &str) -> bool {
        schema::visible(self.cfg, id) && (id != "advanced.reimport" || self.st.legacy_exists)
    }

    fn resolve<'a>(&self, items: &[Item<'a>], out: &mut Vec<Line<'a>>) {
        for item in items {
            match *item {
                Item::Spec(id) if self.shown(id) => out.extend(schema::index_of(id).map(Line::Spec)),
                Item::Spec(_) => {}
                Item::More(d, label, inner) => {
                    let mut nested = Vec::new();
                    self.resolve(inner, &mut nested);
                    if inner.is_empty() || !nested.is_empty() {
                        out.push(Line::More(d, label));
                        if self.st.is_open(d) {
                            out.append(&mut nested);
                        }
                    }
                }
            }
        }
    }

    /// Grouped inset card of the items that have an effect; draws nothing at all when there are none.
    fn card(&mut self, label: &str, items: &[Item<'_>]) {
        let mut lines = Vec::new();
        self.resolve(items, &mut lines);
        if lines.is_empty() {
            return;
        }
        match label {
            "" => self.y += GROUP_GAP * self.s(),
            _ => self.group(label),
        }
        self.lines(&lines);
    }

    fn lines(&mut self, lines: &[Line<'_>]) {
        let heights: Vec<f32> = lines
            .iter()
            .map(|l| match l {
                Line::Spec(i) => self.row_h(!self.detail(*i).is_empty()),
                Line::More(..) => self.row_h(false),
            })
            .collect();
        let card = self.take(heights.iter().sum(), 0.0);
        let (pal, radius) = (self.c.pal, self.c.tokens.corner_radius);
        if self.c.tokens.theme == ThemeName::Hearth {
            self.c.grad(card, radius, self.c.tokens.surface_hi, pal.pill_bg, true);
        } else {
            self.c.fill(card, radius, pal.pill_bg);
        }
        let hairline = ThemePalette::with_alpha(pal.border, (pal.border & 0xFF) as u8 / 2);
        let mut y = card.y;
        for (n, (line, h)) in lines.iter().zip(heights).enumerate() {
            let r = Rect::new(card.x, y, card.w, h);
            if n > 0 {
                let x = r.x + ROW_PAD * self.s();
                self.c.fill(Rect::new(x, y.round(), r.right() - x, 1.0), 0.0, hairline);
            }
            match line {
                Line::Spec(i) => self.row_at(*i, r),
                Line::More(d, label) => self.more_row(*d, label, r),
            }
            y += h;
        }
    }

    /// Second line of a row; empty when the title says it all.
    fn detail(&self, i: usize) -> String {
        let spec = &SPECS[i];
        let base = match spec.id {
            "bar.layout_preset" if schema::layout_preset(&self.cfg.bar_layout) == "custom" => "Custom".into(),
            "bar.quick_action" => sections::quick_now(self.cfg, self.st.quick_now),
            "files.reindex" => sections::file_index_summary(self.st.file_index.as_ref())
                .unwrap_or_else(|| spec.description.to_string()),
            id => sections::summary(self.cfg, id).unwrap_or_else(|| spec.description.to_string()),
        };
        let parts = [
            base.as_str(),
            spec.elevated_note.unwrap_or_default(),
            if spec.requires_restart { "after restart" } else { "" },
            schema::hidden_note(self.cfg, spec.id).unwrap_or_default(),
        ];
        parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" \u{B7} ")
    }

    fn more_row(&mut self, d: Disclosure, label: &str, r: Rect) {
        let pad = ROW_PAD * self.s();
        let hovered = self.c.hovered(&r);
        self.c.hit(r, Act::Disclose(d));
        let pal = self.c.pal;
        let side = self.c.tokens.body_size * 1.5;
        let chevron = Rect::new(r.right() - pad - side, r.y, side, r.h);
        let glyph = if self.st.is_open(d) { GLYPH_UP } else { GLYPH_DOWN };
        self.c.text(chevron, glyph, FontRole::Icon, if hovered { pal.text } else { pal.muted }, Align::Right);
        let text = Rect::new(r.x + pad, r.y, (chevron.x - r.x - pad).max(0.0), r.h);
        self.c.text(text, label, FontRole::Body, pal.text, Align::Left);
    }

    /// Intrinsic control width, never more than 60 % of `avail`.
    fn control_w(&self, i: usize, avail: f32) -> f32 {
        let s = self.s();
        let spec = &SPECS[i];
        let w = match &spec.kind {
            SettingKind::Toggle => return Toggle::size(&self.c.tokens).0,
            SettingKind::Slider { .. } | SettingKind::Text { .. } => 220.0 * s,
            SettingKind::Dropdown { choices } => {
                let labels: Vec<&str> = choices.iter().map(|c| c.1).collect();
                if choices.len() <= MAX_SEGMENTS {
                    let seg = Segmented { items: &labels, selected: None };
                    seg.width(&self.c.tokens, |t| (self.measure)(t, FontRole::BodyBold))
                } else {
                    let widest = labels.iter().map(|t| (self.measure)(t, FontRole::Body)).fold(0.0, f32::max);
                    (widest + 52.0 * s).clamp(120.0 * s, 220.0 * s)
                }
            }
            SettingKind::Action { .. } => {
                (self.measure)(self.action_label(i).0, FontRole::Body) + 28.0 * s
            }
            SettingKind::IconPicker => 0.0,
        };
        w.min(avail * 0.6)
    }

    fn action_label(&self, i: usize) -> (&'static str, ButtonStyle) {
        match SPECS[i].kind {
            SettingKind::Action { .. } if self.st.confirm_reimport && SPECS[i].id == "advanced.reimport" => {
                ("Click again to replace", ButtonStyle::Danger)
            }
            SettingKind::Action { button_label } => (button_label, ButtonStyle::Secondary),
            _ => ("", ButtonStyle::Secondary),
        }
    }

    fn row_at(&mut self, i: usize, r: Rect) {
        self.c.hit(r, Act::Row(i));
        let spec = &SPECS[i];
        let (s, pal) = (self.s(), self.c.pal);
        let (body, small) = (self.c.tokens.body_size, self.c.tokens.small_size);
        let inner = r.inset(ROW_PAD * s, 0.0);
        let h = self.control_h().min(r.h - 4.0);
        let w = self.control_w(i, inner.w);
        let control = Rect::new(inner.right() - w, r.y + (r.h - h) * 0.5, w, h);

        let detail = self.detail(i);
        let text_w = (control.x - inner.x - 12.0 * s).max(0.0);
        let text_h = body * 1.5 + if detail.is_empty() { 0.0 } else { small * 1.5 };
        let title = Rect::new(inner.x, r.y + (r.h - text_h) * 0.5, text_w, body * 1.5);
        self.c.text(title, spec.title, FontRole::Body, pal.text, Align::Left);
        if !detail.is_empty() {
            let line = Rect::new(inner.x, title.bottom(), text_w, small * 1.5);
            self.c.text(line, detail, FontRole::Small, pal.muted, Align::Left);
        }
        self.control(i, control);
    }

    fn control(&mut self, i: usize, r: Rect) {
        let spec = &SPECS[i];
        let value = schema::get(self.cfg, spec.id);
        match &spec.kind {
            SettingKind::Toggle => {
                let (w, h) = Toggle::size(&self.c.tokens);
                let r = Rect::new(r.right() - w, r.y + (r.h - h) * 0.5, w, h);
                let on = value == Some(SettingValue::Bool(true));
                self.toggle(on, r, Act::Toggle(i));
            }
            SettingKind::Slider { min, max, step, suffix } => {
                let drag = self.st.drag.filter(|d| d.spec == i);
                let stored = value.as_ref().and_then(schema::number).unwrap_or(*min);
                let mut slider = Slider::new(drag.map_or(stored, |d| d.value), *min, *max, *step, suffix);
                slider.active = drag.is_some();
                self.sliders.push((i, slider.layout(&self.c.tokens, r).track));
                slider.draw(&mut self.c, r, Some(Act::Slider(i)));
            }
            SettingKind::Dropdown { choices } => {
                let current = match &value {
                    Some(SettingValue::Choice(k)) => choices.iter().position(|c| c.0 == k),
                    _ => None,
                };
                let items: Vec<&str> = choices.iter().map(|c| c.1).collect();
                // At high text scales a segmented control can clip every label.
                // Keep the popup open if a resize happens while it has focus.
                let fits = choices.len() <= MAX_SEGMENTS
                    && items.iter().all(|text| (self.measure)(text, FontRole::Body) + 10. * self.s() <= (r.w - 4.) / items.len() as f32);
                if fits && !self.st.popup.is_some_and(|p| p.0 == i) {
                    Segmented { items: &items, selected: current }.draw(&mut self.c, r, |k| Act::Pick(i, k));
                } else {
                    let open = self.st.popup.is_some_and(|p| p.0 == i);
                    let dd = Dropdown { items: &items, selected: current, placeholder: "Custom", open };
                    dd.draw_trigger(&mut self.c, r, Some(Act::Open(i)));
                    if open {
                        self.trigger = Some(r);
                    }
                }
            }
            SettingKind::Text { placeholder } => {
                let Some(SettingValue::Text(text)) = value else { return };
                self.input(Field::Spec(i), r, schema::display_text(spec.id, &text), placeholder);
            }
            SettingKind::Action { .. } => {
                let (label, style) = self.action_label(i);
                Button::new(label, style).draw(&mut self.c, r, Some(Act::Button(i)));
            }
            SettingKind::IconPicker => {}
        }
    }

    /// Text box showing `stored` until it is focused.
    fn input(&mut self, field: Field, r: Rect, stored: &str, placeholder: &str) {
        let st = self.st;
        let focused = st.focus == Some(field);
        let (text, editor) = match (field, focused) {
            (Field::Search, _) => (st.search.text(), &st.search),
            (_, true) => (st.edit.text(), &st.edit),
            (_, false) => (stored, &st.edit),
        };
        let measure = self.measure;
        let out = TextInputWidget {
            text,
            placeholder,
            icon: (field == Field::Search).then_some("\u{E721}"),
            role: FontRole::Body,
            focused,
            caret_visible: true,
            caret: editor.cursor(),
            selection: editor.selection(),
            scroll_x: st.edit_scroll,
        }
        .draw(&mut self.c, r, Some(Act::Focus(field)), |t| measure(t, FontRole::Body));
        self.texts.push(TextSlot { field, rect: out.text_rect, scroll: out.scroll_x });
    }
}

/// Whether `act` is a Tab-focusable control (excludes backdrop rows and scrollbar).
pub fn is_focusable(act: Act) -> bool {
    !matches!(act, Act::Row(_) | Act::Thumb | Act::Dismiss)
}

/// What a screen reader says about a control beyond the text drawn on it; `None` for targets that
/// are not controls.
pub fn describe(st: &SettingsState, cfg: &Config, act: Act) -> Option<aether_ui::uia::Info> {
    use aether_ui::uia::{Info, Role};
    if !is_focusable(act) {
        return None;
    }
    let spec = |i: usize| SPECS.get(i).map(|s| s.title.to_string());
    let screen = |i: usize| format!("Display {}", i + 1);
    let bool_of = |i: usize| match SPECS.get(i).and_then(|s| schema::get(cfg, s.id)) {
        Some(SettingValue::Bool(b)) => Some(b),
        _ => None,
    };
    let module = |i: usize| cfg.bar_layout.modules.get(i).map(|m| bar_composer::module_info(&m.id).0.to_string());
    let switch = |name: Option<String>, checked: Option<bool>| Info { name, role: Role::Switch, checked, ..Info::default() };
    let named = |name: Option<String>| Info { name, ..Info::default() };
    let mut info = match act {
        Act::Section(i) => Info { role: Role::Item, selected: st.section == i, ..Info::default() },
        Act::Toggle(i) => switch(spec(i), bool_of(i)),
        Act::Slider(i) => Info { name: spec(i), role: Role::Slider, value: schema::value_text(cfg, SPECS.get(i)?.id), ..Info::default() },
        Act::Open(i) => Info { name: spec(i), value: schema::value_text(cfg, SPECS.get(i)?.id), ..Info::default() },
        Act::Button(i) => named(match SPECS.get(i)?.kind {
            aether_types::SettingKind::Action { button_label } => Some(format!("{}, {button_label}", SPECS[i].title)),
            _ => spec(i),
        }),
        Act::Focus(f) => {
            let name = match f {
                Field::Search => "Search settings".to_string(),
                Field::Spec(i) => spec(i)?,
                Field::Label => "Label".into(),
                Field::Glyph => "Icon".into(),
                Field::GameDir => "New game folder".into(),
            };
            let value = match f {
                Field::Search => st.search.text().to_string(),
                Field::Spec(i) if st.focus != Some(f) => schema::value_text(cfg, SPECS.get(i)?.id).unwrap_or_default(),
                _ if st.focus == Some(f) => st.edit.text().to_string(),
                _ => String::new(),
            };
            Info { name: Some(name), role: Role::Edit, value: Some(value), focused: st.focus == Some(f), ..Info::default() }
        }
        Act::BarOn(i) => switch(Some(format!("Bar on {}", screen(i))), displays::checked(st, cfg, act)),
        Act::DockOn(i) => switch(Some(format!("Dock on {}", screen(i))), displays::checked(st, cfg, act)),
        Act::Visible(i) => switch(module(i).map(|m| format!("Show {m}")), cfg.bar_layout.modules.get(i).map(|m| m.visible)),
        Act::Move(i, up) => named(module(i).map(|m| format!("Move {m} {}", if up { "earlier" } else { "later" }))),
        Act::Mode(i) => named(module(i).map(|m| format!("{m}: icon or text"))),
        Act::CycleZone(i) => named(module(i).map(|m| format!("{m}: side of the bar"))),
        Act::Theme(t) => Info { name: Some(t.label().to_string()), role: Role::Item, selected: cfg.theme == t, ..Info::default() },
        Act::WidgetToggle(id) => {
            let on = crate::launcher_widgets::visible_items(&cfg.launcher_widgets).iter().any(|(w, _)| *w == id);
            switch(Some(id.label().to_string()), Some(on))
        }
        Act::WidgetMove(id, by) => named(Some(format!("Move {} {}", id.label(), if by < 0 { "left" } else { "right" }))),
        Act::WidgetResize(id, up) => named(Some(format!("Make {} {}", id.label(), if up { "larger" } else { "smaller" }))),
        Act::WinToggle(i) => switch(win_catalog::ITEMS.get(i).map(|x| x.title.to_string()), win_catalog::toggle_on(&st.win_prefs, act)),
        Act::WinStep(i, by) => named(win_catalog::ITEMS.get(i).map(|x| format!("{} {}", if by < 0 { "Less" } else { "More" }, x.title))),
        Act::StartupToggle(i) => {
            let e = st.startup.as_ref().and_then(|s| s.get(i));
            switch(e.map(|e| e.name.clone()), e.map(|e| e.enabled))
        }
        Act::Pick(i, k) => {
            let s = SPECS.get(i)?;
            let aether_types::SettingKind::Dropdown { choices } = s.kind else { return Some(Info::default()) };
            let label = choices.get(k).map(|c| c.1);
            let selected = label.is_some() && schema::value_text(cfg, s.id).as_deref() == label;
            Info { name: label.map(|l| format!("{}: {l}", s.title)), role: Role::Item, selected, ..Info::default() }
        }
        Act::Accent(a) => Info { name: Some(format!("Accent: {}", a.key())), role: Role::Item, selected: cfg.appearance.accent == a, ..Info::default() },
        Act::Module(i) => named(module(i).map(|m| format!("{m}: details"))),
        Act::WinCategory(i) => named(win_catalog::CATEGORIES.get(i).map(|c| format!("{}: {}", c.label, c.summary))),
        Act::Disclose(d) => switch(Some(match d {
            Disclosure::FineTune => "Fine-tune",
            Disclosure::ClipLimits => "Clipboard history limits",
            Disclosure::Toml => "Raw config",
            Disclosure::Diagnostics => "Diagnostics",
            Disclosure::Usage => "Usage history",
            Disclosure::SharedCorners => "Shared corner defaults",
            Disclosure::MoreWindows => "More replacements",
            _ => "More options",
        }.into()), Some(st.is_open(d))),
        Act::GameDirs(a) => {
            let dir = |i: usize, what: &str| Some(format!("{what} {}", cfg.gaming.extra_game_dirs.get(i)?));
            named(match a {
                ListAction::Add => Some("Add game folder".into()),
                ListAction::Remove(i) => dir(i, "Remove"),
                ListAction::MoveUp(i) => dir(i, "Move up"),
                ListAction::MoveDown(i) => dir(i, "Move down"),
                ListAction::Select(_) => None,
            })
        }
        Act::DismissBanner | Act::NoticeDismiss => named(Some("Dismiss".into())),
        Act::EditCorners => named(Some("Edit hot corners".into())),
        Act::BarMore => named(Some("More bar layout actions".into())),
        Act::WinBack => named(Some("Back".into())),
        _ => Info::default(),
    };
    if st.focus.is_none() {
        info.focused = st.kbd_focus == Some(act);
    }
    Some(info)
}

fn draw_kbd_focus(ui: &mut Ui<'_>, range: std::ops::Range<usize>) {
    let Some(focused) = ui.st.kbd_focus else { return };
    if let Some((r, _)) = ui.c.hits[range].iter().rev().find(|(_, a)| *a == focused).copied() {
        let (accent, rad) = (ui.c.pal.accent, ui.c.tokens.pill_radius);
        focus_ring(&mut ui.c, r, rad, accent);
    }
}

/// Lays out and draws the whole window.
pub fn build(
    st: &SettingsState,
    cfg: &Config,
    tokens: DesignTokens,
    size: (f32, f32),
    mouse: Option<(f32, f32)>,
    measure: &dyn Fn(&str, FontRole) -> f32,
    now: Instant,
) -> Frame {
    let s = tokens.ui_scale;
    let (w, h) = size;
    let rail_w = (RAIL_W * s).min(w * 0.3);
    let pad = 20.0 * s;
    let avail = (w - rail_w - 2.0 * pad).max(0.0);
    let col_w = avail.min(COLUMN_W * s);
    let col_x = rail_w + pad + (avail - col_w) * 0.5;
    let mut ui = Ui {
        c: Canvas::new(tokens, mouse),
        st,
        cfg,
        measure,
        viewport: Rect::default(),
        x: col_x,
        y: 0.0,
        w: col_w,
        sliders: Vec::new(),
        texts: Vec::new(),
        trigger: None,
        display_pill: None,
    };
    let title = TitleBar::new(w, s);
    let top = title.bar.h;
    let rail_target = rail(&mut ui, rail_w, h, top);
    let rail_hit_end = ui.c.hits.len();
    draw_kbd_focus(&mut ui, 0..rail_hit_end);


    let strip = st.preset_pending.is_some() || st.guard.is_active();
    let strip_h = if strip { ui.control_h() + 24.0 * s } else { 0.0 };
    // The scrollbar sits at the window edge, outside the column.
    ui.viewport = Rect::new(rail_w + 1.0, top, (w - rail_w - 1.0).max(0.0), (h - strip_h - top).max(0.0));

    let viewport = ui.viewport;
    let start = viewport.y - st.scroll;
    ui.y = start + 16.0 * s;
    ui.c.begin_clip(viewport);
    // Section switch: the new content fades in while rising into place (hits stay at rest); a
    // touchpad fling past an edge rubber-bands the content visually (layout never changes).
    let (alpha, dy) = (st.motion.fade.in_alpha(), st.motion.fade.in_offset() * s - st.motion.scroll.overscroll());
    let first = ui.c.cmds.len();
    let lifted = dy.abs() > 0.01;
    if lifted {
        ui.c.push(Cmd::PushTransform { cx: viewport.x, cy: viewport.y, scale: 1.0, dx: 0.0, dy });
    }
    content(&mut ui);
    let content_hit_end = ui.c.hits.len();
    draw_kbd_focus(&mut ui, rail_hit_end..content_hit_end);
    if lifted {
        ui.c.push(Cmd::PopTransform);
    }
    if alpha < 1.0 {
        let mut tail = ui.c.cmds.split_off(first);
        aether_ui::scene::fade(&mut tail, alpha);
        ui.c.cmds.append(&mut tail);
    }
    ui.c.end_clip();
    let area = ScrollArea::new(viewport, ui.y - start + pad, st.scroll);
    area.draw(&mut ui.c, Some(Act::Thumb), |_, _| {});

    let strip_rect = Rect::new(col_x, h - strip_h + 4.0 * s, col_w, strip_h - 12.0 * s);
    if let Some(view) = st.preset_pending {
        quick::strip(&mut ui, strip_rect, view);
    } else if st.guard.is_active() {
        let secs = u64::from(st.guard.seconds_left(now));
        keep_strip(&mut ui, strip_rect, secs, "Keep these changes? Otherwise they revert.", Act::Keep, Act::Revert);
    }
    title_bar(&mut ui, &title, rail_w);
    let popup = popup(&mut ui, Rect::new(0.0, 0.0, w, h));
    Frame {
        canvas: ui.c,
        sliders: ui.sliders,
        texts: ui.texts,
        area,
        popup,
        rail_target,
        display_pill: ui.display_pill,
        title,
    }
}

/// Snow's own title bar: a small crystal and name over the sidebar, caption buttons at the right.
/// The window maps the strip to `HTCAPTION` and the buttons to their non-client codes, so move,
/// Snap, double-click maximize and the Snap layouts flyout stay native.
fn title_bar(ui: &mut Ui<'_>, title: &TitleBar, rail_w: f32) {
    let s = ui.s();
    let pal = ui.c.pal;
    let bar = title.bar;
    let cy = bar.h * 0.5;
    let crystal = 7.0 * s;
    let cx = 20.0 * s;
    crate::hearth::crystal(cx, cy, crystal, |a, b| ui.c.line(a, b, pal.accent, 1.5 * s));
    let name_x = cx + crystal + 10.0 * s;
    let name = Rect::new(name_x, 0.0, (rail_w - name_x).max(0.0), bar.h);
    ui.c.text(name, "Snow", FontRole::BodyBold, pal.text, Align::Left);
    // A brief drift stays inside the empty drag strip and never displaces a control.
    let width = title.buttons[0].1.x - rail_w - 16. * s;
    if ui.c.tokens.winter_scene && width > 80. * s {
        crate::hearth::snow(&mut ui.c, Rect::new(rail_w, 0., width, bar.h), ui.st.motion.snow);
    }
    let chrome = ui.st.chrome;
    for (cap, r) in title.buttons {
        let lit = chrome.pressed == Some(cap) || (chrome.pressed.is_none() && chrome.hover == Some(cap));
        let ink = if lit && cap == Caption::Close {
            ui.c.fill(r, 0.0, pal.crit);
            pal.text
        } else {
            if lit {
                ui.c.fill(r, 0.0, pal.pill_hover);
            }
            if chrome.hover.is_some() || chrome.pressed.is_some() { pal.text } else { pal.muted }
        };
        ui.c.text(r, cap.glyph(chrome.maximized), FontRole::Icon, ink, Align::Center);
    }
}

fn content(ui: &mut Ui<'_>) {
    if ui.st.searching() {
        let found = schema::filter_specs(ui.st.search.text());
        let windows = win_catalog::filter(ui.st.search.text());
        if found.is_empty() && windows.is_empty() {
            ui.note("No settings match your search.");
        }
        // Everything that matches, also what is collapsed or has no effect right now.
        for (i, section) in SECTIONS.iter().enumerate() {
            let lines: Vec<Line<'_>> = found
                .iter()
                .filter(|spec| schema::section_index(spec.section) == Some(i))
                .filter(|spec| !windows.iter().any(|&item| win_catalog::route(item) == Some(win_catalog::Route::Snow(spec.id))))
                .filter_map(|spec| schema::index_of(spec.id).map(Line::Spec))
                .collect();
            if !lines.is_empty() {
                ui.group(section.label);
                ui.lines(&lines);
            }
        }
        let st = ui.st;
        win_catalog::search(ui, st.search.text());
        return;
    }
    if ui.st.startup.is_some() {
        return startup::draw(ui);
    }
    let section = &SECTIONS[ui.st.section.min(SECTIONS.len() - 1)];
    let (s, title) = (ui.s(), ui.c.tokens.title_size);
    let ink = ui.c.pal.text;
    let r = ui.take(title * 1.6, 8.0 * s);
    ui.c.text(r, section.label, FontRole::Title, ink, Align::Left);
    match section.id {
        "quick" => quick::draw(ui),
        "bar" => bar_composer::draw(ui),
        "displays" => displays::draw(ui, r),
        "desktop" => sections::desktop(ui),
        "launcher" => sections::launcher(ui),
        "appearance" => appearance::draw(ui),
        _ if ui.st.win_category.is_some() => win_catalog::draw(ui),
        _ => sections::gaming_ai_system(ui),
    }
}

/// Draws the flat seven-section sidebar (all sections always visible, matching `Ctrl+Tab` order);
/// returns where its selection pill rests.
fn rail(ui: &mut Ui<'_>, w: f32, h: f32, top: f32) -> Option<Rect> {
    let s = ui.s();
    let pal = ui.c.pal;
    let winter = ui.cfg.theme == ThemeName::Hearth;
    let paper = Rect::new(0., 0., w, h);
    if winter {
        ui.c.grad(paper, 0., pal.panel_bg, pal.bar_bg, true);
    } else {
        ui.c.fill(paper, 0., pal.bar_bg);
    }
    let hairline = ThemePalette::with_alpha(pal.border, (pal.border & 0xFF) as u8 / 2);
    ui.c.fill(Rect::new(w, 0.0, 1.0, h), 0.0, hairline);
    let head_h = ui.control_h();
    let search = Rect::new(12.0 * s, top + 4.0 * s, w - 24.0 * s, head_h);
    ui.input(Field::Search, search, "", "Search");
    if ui.st.searching() {
        let r = Rect::new(search.right() - head_h, search.y, head_h, head_h);
        Button::new("", ButtonStyle::Ghost).icon(GLYPH_REMOVE).draw(&mut ui.c, r, Some(Act::ClearSearch));
    }
    let current = ui.st.section.min(SECTIONS.len() - 1);
    let bottom = (h - 40.0 * s).max(0.0);
    let x = 8.0 * s;
    let inner_w = w - 16.0 * s;
    let y = search.bottom() + 12.0 * s;

    let items: Vec<TabItem<'_>> =
        SECTIONS.iter().map(|sec| TabItem { label: sec.label, icon: Some(sec.icon) }).collect();
    let selected = if ui.st.searching() { usize::MAX } else { current };
    let tabs = Tabs { items: &items, selected, mode: TabStripMode::LeftRail };
    let last = tabs.tab_rect(&ui.c.tokens, Rect::new(x, y, inner_w, 0.0), items.len() - 1);
    let limit = if ui.st.status.is_none() { h } else { bottom };
    let desired = if winter { (items.len() as f32 * 44. - 2.) * s } else { last.bottom() - y };
    let area = Rect::new(x, y, inner_w, desired.min((limit - y).max(0.0)));
    let target = (selected < items.len()).then(|| tabs.tab_rect(&ui.c.tokens, area, selected));
    // Resolve the new position before painting so reduced motion needs only one frame.
    let highlight = target.and_then(|t| {
        let mut rail = ui.st.motion.rail;
        rail.to(t);
        rail.rect()
    });
    tabs.draw_with_highlight(&mut ui.c, area, highlight, Act::Section);

    if let Some((text, ok)) = &ui.st.status {
        let r = Rect::new(14.0 * s, h - 34.0 * s, w - 24.0 * s, 24.0 * s);
        ui.c.text(r, text.clone(), FontRole::Small, if *ok { pal.ok } else { pal.crit }, Align::Left);
    }
    target
}

/// Bottom Keep/Revert bar of a pending change with its countdown.
fn keep_strip(ui: &mut Ui<'_>, r: Rect, secs: u64, text: &str, keep_act: Act, revert_act: Act) {
    let s = ui.s();
    let (pal, radius, surface) = (ui.c.pal, ui.c.tokens.corner_radius, ui.c.tokens.surface_hi);
    ui.c.fill(r, radius, surface);
    ui.c.stroke(r, radius, pal.warn, 1.0);
    let h = ui.control_h().min(r.h - 4.0);
    let y = r.y + (r.h - h) * 0.5;
    let keep = Rect::new(r.right() - 90.0 * s, y, 80.0 * s, h);
    let revert = Rect::new(keep.x - 118.0 * s, y, 110.0 * s, h);
    Button::new("Keep", ButtonStyle::Primary).draw(&mut ui.c, keep, Some(keep_act));
    Button::new("Revert now", ButtonStyle::Danger).draw(&mut ui.c, revert, Some(revert_act));
    let secs = format!("{secs}s");
    let (bw, bh) = Badge::size(&ui.c.tokens, (ui.measure)(&secs, Badge::ROLE));
    let badge = Rect::new(r.x + 12.0 * s, r.y + (r.h - bh) * 0.5, bw, bh);
    Badge::new(&secs, Tone::Warn).draw(&mut ui.c, badge);
    let x = badge.right() + 10.0 * s;
    let line = Rect::new(x, r.y, (revert.x - x - 8.0 * s).max(0.0), r.h);
    ui.c.text(line, text.to_string(), FontRole::Body, pal.text, Align::Left);
}

fn popup(ui: &mut Ui<'_>, bounds: Rect) -> Option<(f32, f32)> {
    let (i, scroll) = ui.st.popup?;
    let trigger = ui.trigger?;
    let SettingKind::Dropdown { choices } = SPECS[i].kind else { return None };
    let items: Vec<&str> = choices.iter().map(|c| c.1).collect();
    let selected = match displays::value(ui.st, ui.cfg, i) {
        Some(SettingValue::Choice(k)) => choices.iter().position(|c| c.0 == k),
        _ => None,
    };
    let dd = Dropdown { items: &items, selected, placeholder: "", open: true };
    let mut scroll = scroll;
    let start = ui.c.hits.len();
    if let Some(Act::Pick(j, k)) = ui.st.kbd_focus {
        if i == j {
            let l = dd.popup_layout(&ui.c.tokens, trigger, bounds);
            let top = k as f32 * l.row_h;
            scroll = scroll.min(top).max(top + l.row_h - l.list.h);
        }
    }
    let first = ui.c.cmds.len();
    let l = dd.draw_popup(&mut ui.c, trigger, bounds, scroll, Act::Dismiss, |k| Act::Pick(i, k));
    draw_kbd_focus(ui, start..ui.c.hits.len());
    if let Some(menu) = ui.st.motion.menu.filter(|m| m.is_moving()) {
        // Rise away from the trigger. Keep hit regions in their final positions.
        let dy = menu.offset(if l.above { 4.0 } else { -4.0 } * ui.s());
        let mut cmds = ui.c.cmds.split_off(first);
        aether_ui::scene::fade(&mut cmds, menu.opacity());
        ui.c.push(Cmd::PushTransform { cx: trigger.x, cy: trigger.y, scale: 1.0, dx: 0.0, dy });
        ui.c.cmds.append(&mut cmds);
        ui.c.push(Cmd::PopTransform);
    }
    Some((l.list.h, l.content_h))
}

/// Scroll offset after a wheel step of `delta` DIPs.
pub fn scrolled(scroll: f32, delta: f32, content_h: f32, view_h: f32) -> f32 {
    clamp_scroll(scroll + delta, content_h, view_h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_ui::scene::{hit_test, Cmd};
    use std::time::Duration;

    const SIZE: (f32, f32) = (880.0, 640.0);

    fn measure_stub(t: &str, _: FontRole) -> f32 {
        t.chars().count() as f32 * 7.0
    }

    fn frame(st: &SettingsState, cfg: &Config, now: Instant) -> Frame {
        build(st, cfg, DesignTokens::from_config(cfg), SIZE, Some((500.0, 300.0)), &measure_stub, now)
    }

    fn assert_clean(f: &Frame) {
        let mut depth = 0;
        for cmd in &f.canvas.cmds {
            match cmd {
                Cmd::PushClip(_) => depth += 1,
                Cmd::PopClip => depth -= 1,
                _ => {
                    if let Some((rect, radius)) = cmd.rounded_shape() {
                        assert!(radius <= 0.4 * rect.w.min(rect.h).max(0.0) + 1e-3, "circular: {cmd:?}");
                    }
                }
            }
            assert!((0..=1).contains(&depth));
        }
        assert_eq!(depth, 0);
    }

    fn has(f: &Frame, act: Act) -> bool {
        f.canvas.hits.iter().any(|(_, a)| *a == act)
    }

    fn texts(f: &Frame) -> Vec<(String, Rect)> {
        f.canvas.cmds.iter().filter_map(|c| match c {
            Cmd::Text { text, rect, .. } => Some((text.to_string(), *rect)),
            _ => None,
        }).collect()
    }

    fn has_text(f: &Frame, want: &str) -> bool {
        f.canvas.cmds.iter().any(|c| matches!(c, Cmd::Text { text, .. } if &**text == want))
    }

    fn all_hits(st: &mut SettingsState, cfg: &Config) -> Vec<Act> {
        let mut out = Vec::new();
        st.scroll = 0.0;
        loop {
            let f = frame(st, cfg, Instant::now());
            assert_clean(&f);
            out.extend(f.canvas.hits.iter().map(|h| h.1));
            if st.scroll >= f.area.max_scroll() {
                return out;
            }
            st.scroll = scrolled(st.scroll, 200.0, f.area.content_h, f.area.viewport.h);
        }
    }

    #[test]
    fn every_control_has_a_name_for_a_screen_reader() {
        let cfg = Config::default();
        let mut guessed = std::collections::BTreeSet::new();
        for section in SECTIONS {
            let mut st = at(section.id);
            st.open = u16::MAX;
            let mut names = Vec::new();
            loop {
                let f = frame(&st, &cfg, Instant::now());
                let tree = aether_ui::uia::canvas_tree("Snow Settings", &f.canvas, ((0, 0), 1.0), |a| describe(&st, &cfg, *a));
                for n in &tree.nodes {
                    assert!(!n.name().is_empty(), "{n:?}");
                    if n.guessed {
                        guessed.insert(format!("{}: {}", section.id, n.name()));
                    }
                    if n.at.is_some() && !names.contains(&n.name().to_string()) {
                        names.push(n.name().to_string());
                    }
                }
                if st.scroll >= f.area.max_scroll() {
                    break;
                }
                st.scroll = scrolled(st.scroll, 200.0, f.area.content_h, f.area.viewport.h);
            }
            println!("{}: {}", section.id, names.join(" | "));
        }
        assert!(guessed.is_empty(), "named after their action: {guessed:#?}");
        // The focus follows Tab, a switch says its state, a password-like secret is never invented.
        let mut st = at("desktop");
        let f = frame(&st, &cfg, Instant::now());
        let (_, toggle) = *f.canvas.hits.iter().find(|(_, a)| matches!(a, Act::Toggle(_))).unwrap();
        st.kbd_focus = Some(toggle);
        let info = describe(&st, &cfg, toggle).unwrap();
        assert!(info.focused && info.checked.is_some() && info.role == aether_ui::uia::Role::Switch, "{info:?}");
        assert_eq!(describe(&st, &cfg, Act::Dismiss), None);
    }

    fn rows(st: &mut SettingsState, cfg: &Config) -> Vec<&'static str> {
        let mut out = Vec::new();
        for a in all_hits(st, cfg) {
            if let Act::Row(i) = a {
                if !out.contains(&SPECS[i].id) {
                    out.push(SPECS[i].id);
                }
            }
        }
        out
    }

    fn at(section: &str) -> SettingsState {
        let mut st = SettingsState::default();
        st.go(schema::section_index(section).unwrap());
        st.motion = Motion::default();
        st
    }

    #[test]
    fn every_section_draws_clean_and_exposes_its_settings() {
        for scale in [0.85, 1.0, 1.35] {
            let mut cfg = Config::default();
            (cfg.typography.ui_scale, cfg.appearance.corner_radius, cfg.appearance.pill_radius) = (scale, 16.0, 14.0);
            (cfg.hot_corners.enabled, cfg.dock.enabled, cfg.dock.auto_hide) = (true, true, false);
            (cfg.desktop.replace_osd, cfg.replace_win_key) = (true, true);
            (cfg.desktop.taskbar_mode, cfg.wm.enabled, cfg.wm.tiling_chords) = (aether_types::TaskbarMode::Replace, true, true);
            cfg.appearance.accent = AccentChoice::Custom;
            for (i, section) in SECTIONS.iter().enumerate() {
                let mut st = SettingsState::default();
                st.go(i);
                (st.module, st.open, st.legacy_exists) = ((section.id == "bar").then_some(0), u16::MAX, true);
                let hits = all_hits(&mut st, &cfg);
                for (k, spec) in SPECS.iter().enumerate().filter(|(_, x)| x.section == section.id) {
                    let custom = match spec.id {
                        "theme" => Some(Act::Theme(ThemeName::CarbonGlass)),
                        "appearance.accent" => Some(Act::Accent(AccentChoice::Rose)),
                        "bar.layout" => Some(Act::Move(1, true)),
                        "bar.reset" => Some(Act::BarMore),
                        "gaming.extra_game_dirs" => Some(Act::GameDirs(ListAction::Add)),
                        id if id.starts_with("preset.") => Some(Act::Row(k)),
                        _ => None,
                    };
                    let found = custom.map_or_else(
                        || hits.iter().any(|a| [Act::Toggle(k), Act::Slider(k), Act::Open(k), Act::Pick(k, 0), Act::Button(k), Act::Focus(Field::Spec(k))].contains(a)),
                        |a| hits.contains(&a),
                    );
                    if !found && spec.id.starts_with("win.") {
                        // A catalog-only action must be reachable through a real category and row.
                        let (item, entry) = win_catalog::ITEMS.iter().enumerate()
                            .find(|(j, _)| win_catalog::route(*j) == Some(win_catalog::Route::Snow(spec.id)))
                            .unwrap_or_else(|| panic!("missing catalog action {}", spec.id));
                        let category = win_catalog::category_index(entry.category).unwrap();
                        assert!(hits.contains(&Act::WinCategory(category)));
                        win_catalog::navigate(&mut st, Some(category));
                        assert!(all_hits(&mut st, &cfg).contains(&Act::WinOpen(item)), "{}", spec.id);
                        win_catalog::navigate(&mut st, None);
                    } else {
                        assert!(found, "{} unreachable at {scale}", spec.id);
                    }
                }
            }
        }
    }

    #[test]
    fn appearance_themes_banner_and_live_mini_bar() {
        let mut cfg = Config::default();
        let mut st = at("appearance");
        let hits = all_hits(&mut st, &cfg);
        assert!(ThemeName::all().iter().all(|t| hits.contains(&Act::Theme(*t))));
        assert!(hits.contains(&Act::DismissBanner));
        assert!(has(&frame(&at("appearance"), &cfg, Instant::now()), Act::Section(schema::section_index("desktop").unwrap())));
        let mut opted = cfg.clone();
        opted.dock.enabled = true;
        assert!(!all_hits(&mut st, &opted).contains(&Act::DismissBanner));
        assert!(edit(Act::DismissBanner, &mut cfg) && !edit(Act::DismissBanner, &mut cfg));
        assert!(!all_hits(&mut st, &cfg).contains(&Act::DismissBanner));

        let preview = |c: &Config| {
            let f = frame(&at("appearance"), c, Instant::now());
            assert_clean(&f);
            let theme_y = texts(&f).into_iter().find(|x| x.0 == "Theme").unwrap().1.y;
            let bar = c.theme.palette().bar_bg;
            let jump = Act::Section(schema::section_index("bar").unwrap());
            let strip = f.canvas.hits.iter().find(|(r, a)| *a == jump && r.x > RAIL_W && r.y < theme_y)
                .expect("mini bar").0;
            assert!(f.canvas.cmds.iter().any(|cmd| matches!(cmd,
                Cmd::FillRect { rect, color, .. } if *color == bar && *rect == strip)));
            assert!(theme_y - strip.bottom() < 40.0);
            let inside: Vec<_> = texts(&f).into_iter().filter(|x| x.1.y >= strip.y && x.1.bottom() <= strip.bottom() + 0.01).collect();
            (strip, inside, f)
        };
        let (strip, inside, f) = preview(&cfg);
        let x_of = |name: &str| inside.iter().find(|x| x.0 == name).map(|x| x.1.x);
        let clock = x_of(appearance::PREVIEW_CLOCK).expect("clock");
        assert!((clock - (strip.x + strip.w * 0.5)).abs() < strip.w * 0.25 && x_of("Gaming").unwrap() > clock);
        assert!(f.canvas.hits.iter().any(|(r, a)| *a == Act::Section(schema::section_index("bar").unwrap()) && *r == strip));
        let gaming = cfg.bar_layout.modules.iter().position(|m| m.id == aether_types::BarModuleId::Gaming).unwrap();
        (cfg.bar_layout.modules[gaming].visible, cfg.theme) = (false, ThemeName::Nord);
        assert!(!preview(&cfg).1.iter().any(|x| x.0 == "Gaming"));
    }

    #[test]
    fn native_snow_startup_and_motion() {
        use aether_system::startup::{StartupEntry, StartupSource};
        let cfg = Config::default();
        let mut st = at("gaming");
        st.startup = Some(vec![
            StartupEntry { name: "AetherShell".into(), source: StartupSource::HkcuRun, enabled: true, target: None },
            StartupEntry { name: "Device service".into(), source: StartupSource::HklmRun, enabled: false, target: None },
        ]);
        st.motion.snow = 1.;
        for _ in 0..110 { st.motion.step(1./60.); }
        assert_eq!(st.motion.snow, 0.);
        st.motion.snow = 1.;
        st.motion.set_animate(false);
        assert_eq!(st.motion.snow, 0.);
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let f = frame(&st, &cfg, Instant::now());
        assert!(has(&f, Act::StartupToggle(0)));
        assert!(!has(&f, Act::StartupToggle(1)));
        assert!(has_text(&f, "Snow") && has_text(&f, "Startup apps"));
        assert_clean(&f);
        crate::d2d::review_scene(&gfx, &f.canvas.tokens, &f.canvas.cmds, (880.,640.), 96, "startup");
        st.go(0);
        assert!(st.startup.is_none());
    }

    #[test]
    fn native_hearth_settings() {
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let mut cfg = Config::default();
        for (size, dpi, scale, name) in [
            ((720., 640.), 96, 1., "standard"),
            ((880., 660.), 96, 1., "desktop"),
            ((720., 480.), 144, 1.35, "narrow"),
            ((1024., 820.), 192, 1.35, "large"),
        ] {
            for section in ["quick", "bar", "desktop", "appearance"] {
                let mut st = at(section);
                st.motion.set_animate(false);
                if name == "narrow" { st.kbd_focus = Some(Act::Section(st.section)); }
                cfg.typography.ui_scale = scale;
                let tokens = DesignTokens::from_config(&cfg);
                let measure = |text: &str, role| gfx.measure(&tokens, text, role);
                let f = build(&st, &cfg, tokens.clone(), size, None, &measure, Instant::now());
                assert_clean(&f);
                for i in 0..SECTIONS.len() { assert!(has(&f, Act::Section(i)), "{i} {name}"); }
                crate::d2d::review_scene(&gfx, &tokens, &f.canvas.cmds, size, dpi, &format!("hearth-{section}-{name}"));
            }
        }
    }

    #[test]
    fn native_high_contrast_settings() {
        use aether_types::{SurfaceStyle, SystemHighContrast};
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let cfg = Config::default();
        let schemes = [
            ("night-sky", SystemHighContrast {
                window: 0x0000_00FF, window_text: 0xFFFF_FFFF, highlight: 0xD6B4_FDFF, highlight_text: 0x2B2B_2BFF,
                btn_face: 0x0000_00FF, btn_text: 0xFFFF_FFFF, gray_text: 0x3FF2_3FFF, hotlight: 0x8080_FFFF,
            }),
            ("desert", SystemHighContrast {
                window: 0xFFFA_EFFF, window_text: 0x3D3D_3DFF, highlight: 0x9039_09FF, highlight_text: 0xFFF5_E3FF,
                btn_face: 0xFFFA_EFFF, btn_text: 0x2020_20FF, gray_text: 0x6767_67FF, hotlight: 0x1C5E_75FF,
            }),
        ];
        for (name, hc) in schemes {
            let tokens = DesignTokens::from_config_with_high_contrast(&cfg, Some(hc));
            assert!(tokens.high_contrast && !tokens.winter_scene && tokens.surface_style == SurfaceStyle::Matte);
            let mut st = at("appearance");
            st.motion.set_animate(false);
            st.kbd_focus = Some(Act::Section(st.section));
            let measure = |text: &str, role| gfx.measure(&tokens, text, role);
            let f = build(&st, &cfg, tokens.clone(), (880., 640.), None, &measure, Instant::now());
            assert_clean(&f);
            crate::d2d::review_scene(&gfx, &tokens, &f.canvas.cmds, (880., 640.), 144, &format!("high-contrast-{name}"));
        }
    }

    #[test]
    fn snow_title_bar_replaces_the_banner_and_brand() {
        let cfg = Config::default();
        for (i, sec) in SECTIONS.iter().enumerate() {
            let mut st = SettingsState::default();
            st.go(i);
            st.motion.set_animate(false);
            let f = frame(&st, &cfg, Instant::now());
            assert_clean(&f);
            let t = texts(&f);
            assert!(!t.iter().any(|x| x.0.contains("AetherShell")), "{}", sec.id);
            assert!(!f.canvas.cmds.iter().any(|c| matches!(c, Cmd::BitmapCover { .. })), "no scenery banner in {}", sec.id);
            let title_h = TITLE_H * f.canvas.tokens.ui_scale;
            assert!(t.iter().any(|x| x.0 == "Snow" && x.1.bottom() <= title_h + 0.01 && x.1.x < RAIL_W), "Snow heading");
            // Nothing interactive under the drag strip: it belongs to the window.
            assert!(f.canvas.hits.iter().all(|(r, _)| r.y >= title_h - 0.01), "{}", sec.id);
            assert!(f.area.viewport.y >= title_h);
        }
        let mut st = SettingsState::default();
        st.chrome = Chrome { maximized: true, hover: Some(Caption::Close), pressed: None };
        let f = frame(&st, &cfg, Instant::now());
        let glyphs: Vec<_> = texts(&f).into_iter().filter(|x| x.1.y < 1.0).map(|x| x.0).collect();
        assert!(["\u{E921}", "\u{E923}", "\u{E8BB}"].iter().all(|g| glyphs.iter().any(|x| x == g)));
        let close = f.title.buttons[2].1;
        assert!(f.canvas.cmds.iter().any(|c| matches!(c, Cmd::FillRect { rect, color, .. } if *rect == close && *color == f.canvas.pal.crit)));
        assert_eq!(f.title.button_at((close.x + 1.0, 1.0)), Some(Caption::Close));
        assert_eq!(f.title.button_at((close.x - 200.0, 1.0)), None);
    }

    #[test]
    fn native_bar_and_dock_controls_at_compact_and_large_sizes() {
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let mut cfg = Config::default();
        cfg.bar_layout = aether_types::BarLayoutConfig::workspace();
        cfg.dock.enabled = true;
        cfg.dock.pinned_only = true;
        cfg.dock.magnification_pct = 7;
        for (size, dpi, scale, name) in [
            ((720., 640.), 96, 1., "standard"),
            ((720., 480.), 144, 1.35, "narrow"),
            ((1024., 820.), 192, 1.35, "large"),
        ] {
            for section in ["bar", "desktop"] {
                let mut st = at(section);
                st.motion.set_animate(false);
                cfg.theme = if section == "bar" { ThemeName::Glacier } else { ThemeName::Snow };
                cfg.typography.ui_scale = scale;
                let tokens = DesignTokens::from_config(&cfg);
                let measure = |text: &str, role| gfx.measure(&tokens, text, role);
                let f = build(&st, &cfg, tokens.clone(), size, None, &measure, Instant::now());
                let index = schema::index_of("bar.layout_preset").unwrap();
                let action = if section == "desktop" {
                    Act::Toggle(schema::index_of("dock.enabled").unwrap())
                } else if has(&f, Act::Open(index)) {
                    Act::Open(index)
                } else {
                    Act::Pick(index, 2)
                };
                let (r, _) = f.canvas.hits.iter().find(|h| h.1 == action).expect("reachable control");
                assert_eq!(hit_test(&f.canvas.hits, (r.x + 0.5 * r.w, r.y + 0.5 * r.h)), Some(action));
                assert_clean(&f);
                crate::d2d::review_scene(&gfx, &tokens, &f.canvas.cmds, size, dpi, &format!("settings-{section}-{name}"));
            }
        }
    }

    #[test]
    fn desktop_disclosure_health_and_policy_notice() {
        let mut cfg = Config::default();
        let mut st = at("desktop");
        let expected = [
            "dock.enabled", "desktop.taskbar_mode", "replace_win_key", "desktop.replace_win_s",
            "desktop.alt_tab", "apps.settings_win_i", "wm.enabled",
        ];
        assert_eq!(rows(&mut st, &cfg), expected);
        st.disclose(Disclosure::MoreWindows);
        st.disclose(Disclosure::WmFineTune);
        let open = rows(&mut st, &cfg);
        assert!(["desktop.shell_chords", "desktop.hide_desktop_icons", "desktop.replace_osd", "desktop.win_n_button", "wm.tiling_chords"]
            .iter().all(|id| open.contains(id)));
        st.disclose(Disclosure::SharedCorners);
        assert!(rows(&mut st, &cfg).contains(&"hot_corners.enabled"));

        (cfg.desktop.replace_osd, cfg.hot_corners.enabled, cfg.dock.enabled) = (true, true, true);
        let shown = rows(&mut st, &cfg);
        for id in [
            "desktop.pass_media_keys", "hot_corners.top_left", "dock.auto_hide", "dock.pure_macos",
            "dock.show_labels", "dock.lock_position", "dock.position", "dock.icon_size", "dock.stacks",
            "dock.trash", "dock.hotkey", "dock.ring_colors", "dock.magnification_pct", "dock.pinned_only",
        ] {
            assert!(shown.contains(&id), "{id}");
        }
        cfg.dock.pure_macos = true;
        assert!(!rows(&mut st, &cfg).contains(&"dock.show_labels"));
        (cfg.wm.enabled, cfg.wm.tiling_chords) = (true, true);
        let shown = rows(&mut st, &cfg);
        assert!(["wm.focus_border", "wm.caption_tint", "wm.corners", "wm.dark_titlebars", "wm.gap_dip"].iter().all(|id| shown.contains(id)));
        assert!(!shown.contains(&"wm.exclude_exes") && !shown.iter().any(|id| id.starts_with("advanced.")));
        st.disclose(Disclosure::WmExclude);
        assert!(rows(&mut st, &cfg).contains(&"wm.exclude_exes"));
        st.go(0);
        assert_eq!(st.open, 0);

        // Full Shell health + read-only policy notice.
        let mut cfg = Config::default();
        let mut st = at("desktop");
        st.health = Some(sections::Health::default());
        assert!(!has_text(&frame(&st, &cfg, Instant::now()), "Full Shell"));
        (cfg.desktop.taskbar_mode, cfg.desktop.hide_desktop_icons) = (aether_types::TaskbarMode::Replace, true);
        st.health = Some(sections::Health {
            trays: (0, 1),
            icons_hidden: true,
            policy: aether_types::WinKeysPolicy { hkcu_no_win_keys: true, ..Default::default() },
            ..sections::Health::default()
        });
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        assert!(has_text(&f, "Windows taskbar hidden on 0/1 displays") && has_text(&f, sections::POLICY_NOTICE[0]));
        assert!(has(&f, Act::Fix(Fix::Trays)) && !has(&f, Act::Fix(Fix::Icons)) && has(&f, Act::CopyPolicyPath));
    }

    #[test]
    fn gaming_section_links_diagnostics_and_toml_disclosure() {
        let cfg = Config::default();
        let mut st = at("gaming");
        let r = rows(&mut st, &cfg);
        assert!(r.starts_with(&["win.sound", "win.network", "win.bluetooth"]) && !r.contains(&"ai.refresh"));
        st.disclose(Disclosure::MoreSystem);
        let r = rows(&mut st, &cfg);
        assert!(["ai.edit_accounts", "ai.refresh", "win.display", "win.startup", "win.defaults", "advanced.open_config"].iter().all(|id| r.contains(id)));
        assert!(!r.contains(&"advanced.reimport"));
        st.legacy_exists = true;
        assert!(rows(&mut st, &cfg).contains(&"advanced.reimport"));
        assert!(!all_hits(&mut st, &cfg).contains(&Act::Disclose(Disclosure::Diagnostics)));
        st.pacing = Some("Frame pacing: 0 fps".into());
        assert!(all_hits(&mut st, &cfg).contains(&Act::Disclose(Disclosure::Diagnostics)));
        st.disclose(Disclosure::Diagnostics);
        assert!(frame(&st, &cfg, Instant::now()).canvas.cmds.iter().any(|c| matches!(c, Cmd::Text { text, .. } if text.starts_with("Frame pacing"))));

        st.toml = Some("secret_line = 1".into());
        let shows = |s: &SettingsState| {
            let f = frame(s, &cfg, Instant::now());
            assert_clean(&f);
            f.canvas.cmds.iter().any(|c| matches!(c, Cmd::Text { text, .. } if text.contains("secret_line")))
        };
        assert!(!shows(&st));
        st.disclose(Disclosure::Toml);
        st.scroll = frame(&st, &cfg, Instant::now()).area.max_scroll();
        assert!(shows(&st));
    }

    #[test]
    fn quick_setup_top_bar_and_migration_notice() {
        let mut cfg = Config::default();
        let mut st = SettingsState::default();
        assert_eq!(SECTIONS[st.section].id, "quick");
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        let t: Vec<String> = texts(&f).into_iter().map(|x| x.0).collect();
        let pos = |title: &str| t.iter().position(|x| x == title).unwrap_or_else(|| panic!("{title}"));
        assert!(pos("Full Shell") < pos("Companion") && pos("Companion") < pos("Gamer"));
        assert!(!t.iter().any(|x| x == "Clean desktop") && t.iter().any(|x| x == "Hide Windows") && t.iter().filter(|x| *x == "In use").count() == 1);
        assert!(has(&f, Act::QuickPreset(PresetId::FullShell)) && has(&f, Act::QuickPreset(PresetId::Gamer)) && !has(&f, Act::QuickPreset(PresetId::CleanDesktop)));
        st.preset_pending = Some(crate::confirm::ConfirmView { title: "Hide Windows", secs_left: 7 });
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        assert!(has(&f, Act::PresetKeep) && has(&f, Act::PresetRevert) && has_text(&f, "7s") && f.area.viewport.bottom() < SIZE.1);
        cfg.replace_win_key = true;
        let f = frame(&SettingsState::default(), &cfg, Instant::now());
        assert!(has(&f, Act::QuickPreset(PresetId::Companion)) && has_text(&f, "Restore Windows") && !edit(Act::QuickPreset(PresetId::Gamer), &mut cfg));

        let mut pst = SettingsState::default();
        pst.motion.press.press(Act::QuickPreset(PresetId::FullShell));
        for _ in 0..30 { pst.motion.step(1.0 / 60.0); }
        assert!(pst.motion.press.scale(Act::QuickPreset(PresetId::FullShell)) < 1.0);
        assert_clean(&frame(&pst, &Config::default(), Instant::now()));
        pst.motion.press.release(Act::QuickPreset(PresetId::FullShell));
        assert!((0..600).take_while(|_| pst.motion.step(1.0 / 60.0)).count() < 120 && !pst.motion.is_moving());

        // Top bar controls, reset confirmation, and v5.1 migration notice.
        let mut cfg = Config::default();
        let mut st = at("bar");
        let (qa, lp) = (schema::index_of("bar.quick_action").unwrap(), schema::index_of("bar.layout_preset").unwrap());
        st.quick_now = Some(aether_types::QuickActionKind::Captures);
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        assert!(has(&f, Act::Open(qa)) && has(&f, Act::Pick(lp, 0)) && has(&f, Act::Pick(lp, 1)) && has(&f, Act::Pick(lp, 2)));
        assert!(["Center action", "Now: Screenshots", "Minimal", "Telemetry", "Workspace"].iter().all(|l| has_text(&f, l)) && !has_text(&f, "Clean"));
        assert!(has(&f, Act::BarMore) && !has(&f, Act::ResetBar) && !has(&f, Act::NoticeUndo));
        st.confirm_reset_bar = true;
        assert!(has(&frame(&st, &cfg, Instant::now()), Act::ResetBar) && has(&frame(&st, &cfg, Instant::now()), Act::ResetBarCancel));
        assert!(edit(Act::Pick(lp, 1), &mut cfg) && schema::layout_preset(&cfg.bar_layout) == "telemetry" );
        assert!(edit(Act::Pick(lp, 2), &mut cfg) && schema::layout_preset(&cfg.bar_layout) == "workspace");
        assert!(edit(Act::Visible(0), &mut cfg) && schema::layout_preset(&cfg.bar_layout) == "custom");
        assert!(edit(Act::ResetBar, &mut cfg) && schema::layout_preset(&cfg.bar_layout) == "minimal");
        let clear = Act::Button(schema::index_of("bar.clear_usage").unwrap());
        assert!(!all_hits(&mut at("bar"), &cfg).contains(&clear));
        let mut ust = at("bar");
        ust.disclose(Disclosure::Usage);
        assert!(all_hits(&mut ust, &cfg).contains(&clear));
        ust.scroll = 0.0;
        ust.bar_notice = Some(aether_types::BarLayoutConfig::v5_0_default());
        let f = frame(&ust, &cfg, Instant::now());
        assert_clean(&f);
        assert!([bar_composer::NOTICE_TEXT, bar_composer::NOTICE_CLEAN, bar_composer::NOTICE_UNDO].iter().all(|l| has_text(&f, l)));
        assert!(has(&f, Act::NoticeMinimal) && has(&f, Act::NoticeUndo) && has(&f, Act::NoticeDismiss));
        cfg.bar_layout = aether_types::BarLayoutConfig::telemetry();
        assert!(edit(Act::NoticeMinimal, &mut cfg) && schema::layout_preset(&cfg.bar_layout) == "minimal");
    }

    #[test]
    fn motion_layout_focus_search_guard_popup_and_drag() {
        let mut cfg = Config::default();
        // Motion springs settle cleanly.
        let mut m = Motion::default();
        assert!(!m.is_moving());
        let a = Rect::new(8.0, 60.0, 190.0, 34.0);
        m.rail.to(a);
        assert!(!m.is_moving());
        m.rail.to(Rect { y: 132.0, ..a });
        assert!(m.is_moving());
        let act = Act::Toggle(schema::index_of("show_seconds").unwrap());
        (m.press(act, false, true), m.flip(act, true), m.press(act, true, false));
        assert!(m.thumb(act).is_some_and(|t| t.is_on()));
        assert!((0..600).take_while(|_| m.step(1.0 / 60.0)).count() < 120 && !m.is_moving() && m.thumb(act).is_none());

        let mut st = SettingsState::default();
        st.scroll = 300.0;
        st.go(schema::section_index("gaming").unwrap());
        assert!(st.motion.fade.is_moving() && st.scroll == 0.0 && frame(&st, &cfg, Instant::now()).rail_target.is_some());
        st.search.set("dock");
        assert!(frame(&st, &cfg, Instant::now()).rail_target.is_none());

        // Cards are unstroked, intrinsic controls <= 220, centered column on wide windows.
        for id in ["quick", "desktop", "launcher", "appearance", "gaming"] {
            let f = frame(&at(id), &cfg, Instant::now());
            assert!(!f.canvas.cmds.iter().any(|c| matches!(c, Cmd::StrokeRect { rect, .. } if rect.w > 500.0 && rect.x > 208.0 && rect.h > 40.0)), "{id}");
            let rws: Vec<_> = f.canvas.hits.iter().filter(|h| matches!(h.1, Act::Row(_))).map(|h| h.0).collect();
            assert!(!rws.is_empty() && rws.iter().all(|r| r.w <= COLUMN_W + 0.01), "{id}");
            for (r, a) in &f.canvas.hits {
                if matches!(a, Act::Toggle(_) | Act::Open(_) | Act::Slider(_) | Act::Focus(Field::Spec(_))) {
                    assert!(r.w <= 220.01, "{id}: {a:?} is {} wide", r.w);
                }
            }
        }
        let wide = build(&at("gaming"), &cfg, DesignTokens::from_config(&cfg), (1600.0, 900.0), None, &measure_stub, Instant::now());
        let wr = wide.canvas.hits.iter().find(|h| matches!(h.1, Act::Row(_))).unwrap().0;
        assert_eq!(wr.w, COLUMN_W);
        assert!(((wr.x - RAIL_W) - (1600.0 - wr.right())).abs() < 0.01);

        // Controls win over their row; rows are inert; kbd focus draws 2px accent ring.
        let mut st = at("desktop");
        let i = schema::index_of("dock.enabled").unwrap();
        let f = frame(&st, &cfg, Instant::now());
        let r = f.canvas.hits.iter().find(|h| h.1 == Act::Toggle(i)).unwrap().0;
        assert_eq!(hit_test(&f.canvas.hits, (r.x + r.w / 2.0, r.y + r.h / 2.0)), Some(Act::Toggle(i)));
        assert_eq!(hit_test(&f.canvas.hits, (r.x - 60.0, r.y + r.h / 2.0)), Some(Act::Row(i)));
        assert!(!edit(Act::Row(i), &mut cfg) && !edit(Act::Disclose(Disclosure::Toml), &mut cfg));
        st.kbd_focus = Some(Act::Toggle(i));
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        assert!(f.canvas.cmds.iter().any(|c| matches!(c, Cmd::StrokeRect { width, color, .. } if (*width - 2.0).abs() < 0.01 && *color == f.canvas.pal.accent)));

        // Search in rail bypasses gates; dropdown popup covers content; guard strip + slider drag.
        let mut st = at("appearance");
        let search = frame(&st, &cfg, Instant::now()).canvas.hits.iter().find(|h| h.1 == Act::Focus(Field::Search)).unwrap().0;
        assert!(search.right() <= RAIL_W);
        assert_eq!(search.y, TITLE_H + 4.);
        st.search.set("top-left");
        let tl = schema::index_of("hot_corners.top_left").unwrap();
        let f = frame(&st, &cfg, Instant::now());
        assert!(has_text(&f, "Applies when Hot corners is on") && has(&f, Act::Open(tl)));
        st.popup = Some((tl, 0.0));
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        assert!(f.popup.is_some() && has(&f, Act::Pick(tl, 0)) && hit_test(&f.canvas.hits, (20.0, 100.0)) == Some(Act::Dismiss));
        st.popup = None;
        st.search.set("legacy");
        assert!(has(&frame(&st, &cfg, Instant::now()), Act::Button(schema::index_of("advanced.reimport").unwrap())));
        st.search.set("dock position");
        let f = frame(&st, &cfg, Instant::now());
        assert!(has(&f, Act::Pick(schema::index_of("dock.position").unwrap(), 0)) && has(&f, Act::ClearSearch) && !has(&f, Act::Theme(ThemeName::Nord)));
        st.search.set("zzzz");
        assert!(frame(&st, &cfg, Instant::now()).sliders.is_empty());

        let mut gst = SettingsState::default();
        let t0 = Instant::now();
        assert!(!has(&frame(&gst, &cfg, t0), Act::Keep));
        gst.guard.arm_or_refresh(&cfg, t0);
        let f = frame(&gst, &cfg, t0 + Duration::from_secs(5));
        assert_clean(&f);
        for act in [Act::Keep, Act::Revert] {
            let r = f.canvas.hits.iter().find(|h| h.1 == act).unwrap().0;
            assert_eq!(hit_test(&f.canvas.hits, (r.x + r.w / 2.0, r.y + r.h / 2.0)), Some(act));
        }
        assert!(has_text(&f, "10s") && f.area.viewport.bottom() < SIZE.1);

        cfg.desktop.first_run_banner_dismissed = true;
        let mut dst = SettingsState::default();
        dst.search.set("bar height");
        let bh = schema::index_of("bar_height").unwrap();
        let track = frame(&dst, &cfg, Instant::now()).sliders.iter().find(|x| x.0 == bh).unwrap().1;
        let mut d = Drag { spec: bh, track, value: 32.0 };
        assert!(d.follow(track.right() + 500.0) && d.value == 56.0 && !d.follow(track.right() + 900.0));
        dst.drag = Some(d);
        let f = frame(&dst, &cfg, Instant::now());
        assert!(has_text(&f, "56px") && cfg.bar_height == 32 && f.sliders.iter().find(|x| x.0 == bh).unwrap().1 == track);
    }

    #[test]
    fn fields_effects_rail_and_file_index() {
        let mut cfg = Config::default();
        let mut st = SettingsState::default();
        st.focus_field(Field::Spec(schema::index_of("launcher_hotkey").unwrap()), &cfg);
        assert_eq!((st.edit.text(), st.commit_field(&mut cfg)), ("Alt+Space", Ok(false)));
        st.edit.set("nonsense");
        assert!(st.commit_field(&mut cfg).is_err());
        st.edit.set("Ctrl+Space");
        assert!(st.commit_field(&mut cfg) == Ok(true) && cfg.launcher_hotkey == "Ctrl+Space");
        st.module = Some(1);
        st.focus_field(Field::Glyph, &cfg);
        st.edit.set("AB");
        assert!(st.commit_field(&mut cfg).is_err() && cfg.bar_layout.modules[1].icon.is_none());
        st.edit.set("A");
        assert_eq!(st.commit_field(&mut cfg), Ok(true));
        st.edit.set(" ");
        assert!(st.commit_field(&mut cfg) == Ok(true) && cfg.bar_layout.modules[1].icon.is_none());
        st.focus_field(Field::GameDir, &cfg);
        assert_eq!(st.commit_field(&mut cfg), Ok(false));
        st.edit.set(r"D:\Games");
        assert!(st.commit_field(&mut cfg) == Ok(true) && edit(Act::GameDirs(ListAction::Remove(0)), &mut cfg) && cfg.gaming.extra_game_dirs.is_empty());
        st.go(99);
        assert_eq!((st.section, st.focus, st.module), (SECTIONS.len() - 1, None, None));

        // Edit effects table.
        let old = Config::default();
        let idx = |id| schema::index_of(id).unwrap();
        let after = |act| {
            let mut c = old.clone();
            assert!(edit(act, &mut c));
            Effects::between(&old, &c)
        };
        assert_eq!((after(Act::Theme(ThemeName::Nord)), after(Act::Visible(0))), (Effects::default(), Effects::default()));
        assert!(after(Act::Pick(idx("edge"), 1)).reposition && after(Act::Toggle(idx("show_seconds"))).clock);
        for id in ["replace_win_key", "wm.tiling_chords", "apps.settings_win_i"] {
            assert!(after(Act::Toggle(idx(id))).win_key, "{id}");
        }
        assert!(after(Act::Toggle(idx("shell.freeze_search"))).shell_guard && after(Act::Toggle(idx("replace_win_key"))).shell_guard);
        let fi = after(Act::Toggle(idx("desktop.hide_desktop_icons")));
        assert!(!fi.win_key && !fi.shell_guard && Effects::ALL.wm && Effects::ALL.shell_guard);
        let mut c = old.clone();
        c.wm.focus_border = true;
        let wm_e = Effects::between(&old, &c);
        assert!(wm_e.wm && !wm_e.win_key && !wm_e.shell_guard);
        let mut c = old.clone();
        for noop in [Act::Theme(old.theme), Act::Pick(idx("edge"), 0), Act::Pick(0, 99), Act::Preset(0, 9999), Act::Keep] {
            assert!(!edit(noop, &mut c), "{noop:?}");
        }
        assert!(edit(Act::Preset(0, 0), &mut c) && c.bar_layout.modules[0].icon.as_deref() == Some(FLUENT_ICONS[0].glyph));

        // Flat rail at 1.0x and 1.35x + native file index status in Launcher.
        let f = frame(&at("quick"), &old, Instant::now());
        assert_clean(&f);
        assert!((0..SECTIONS.len()).all(|i| has(&f, Act::Section(i))));
        let pill = f.rail_target.expect("selected section");
        assert!(pill.right() <= RAIL_W && pill.bottom() <= SIZE.1);
        let mut big = old.clone();
        big.typography.ui_scale = 1.35;
        let bf = frame(&at("quick"), &big, Instant::now());
        let rail_hits: Vec<_> = bf.canvas.hits.iter().filter(|h| matches!(h.1, Act::Section(_)) && h.0.x < RAIL_W).collect();
        assert!(rail_hits.len() == SECTIONS.len() && rail_hits.iter().all(|h| h.0.bottom() <= SIZE.1));

        let mut lst = at("launcher");
        lst.file_index = Some(aether_files::FileIndexStatus { phase: aether_files::IndexPhase::Ready, entry_count: 42_500, updated_epoch: 1_800_000_000 });
        let lf = frame(&lst, &old, Instant::now());
        assert_clean(&lf);
        assert!(texts(&lf).iter().any(|x| x.0.contains("42,500 entries indexed")));
        assert!(has(&lf, Act::Button(schema::index_of("files.reindex").unwrap())));
    }

    #[test]
    fn widget_actions_and_launcher_widgets_group_render_clean() {
        use aether_types::LauncherWidgetItem;
        use WidgetId::{AiUsage, Focus, NowPlaying};

        fn summary(c: &Config) -> Vec<(&str, u8)> {
            c.launcher_widgets.items.iter().map(|i| (i.id.as_str(), i.weight)).collect()
        }
        let mut cfg = Config::default();
        cfg.launcher_widgets.items = vec![LauncherWidgetItem { id: "weather_future".into(), weight: 5 }];
        assert!(edit(Act::WidgetToggle(AiUsage), &mut cfg) && edit(Act::WidgetToggle(Focus), &mut cfg));
        assert_eq!(summary(&cfg), [("weather_future", 5), ("ai_usage", 1), ("focus", 1)]);
        assert!(edit(Act::WidgetResize(AiUsage, true), &mut cfg));
        assert_eq!(summary(&cfg), [("weather_future", 5), ("ai_usage", 2), ("focus", 1)]);
        assert!(edit(Act::WidgetMove(AiUsage, 1), &mut cfg) && !edit(Act::WidgetMove(AiUsage, 1), &mut cfg));
        assert_eq!(summary(&cfg), [("weather_future", 5), ("focus", 1), ("ai_usage", 2)]);
        assert!(edit(Act::WidgetResize(AiUsage, false), &mut cfg));
        assert_eq!(summary(&cfg), [("weather_future", 5), ("focus", 1), ("ai_usage", 1)]);
        assert!(edit(Act::WidgetResize(Focus, true), &mut cfg) && edit(Act::WidgetToggle(NowPlaying), &mut cfg));
        assert_eq!(summary(&cfg), [("weather_future", 5), ("focus", 1), ("ai_usage", 1), ("now_playing", 1)]);
        assert!(edit(Act::WidgetToggle(Focus), &mut cfg));
        assert_eq!(summary(&cfg), [("weather_future", 5), ("ai_usage", 1), ("now_playing", 1)]);

        let item = |id: WidgetId| LauncherWidgetItem { id: id.id().into(), weight: 1 };
        let configs = [(0usize, vec![], "0 of 3 active"), (2, vec![AiUsage, Focus], "2 of 3 active"), (3, WidgetId::ALL.to_vec(), "3 of 3 active")];
        let enabled_idx = schema::index_of("launcher_widgets.enabled").unwrap();
        for scale in [0.85, 1.0, 1.35] {
            for (count, active, count_text) in &configs {
                let mut cfg = Config::default();
                (cfg.typography.ui_scale, cfg.launcher_widgets.enabled) = (scale, *count > 0);
                cfg.launcher_widgets.items = active.iter().copied().map(item).collect();
                let mut st = at("launcher");
                let f = frame(&st, &cfg, Instant::now());
                assert_clean(&f);
                let controls: Vec<_> = f.canvas.hits.iter().copied().filter(|(_, a)| !matches!(a, Act::Row(_))).collect();
                for (i, (ar, aa)) in controls.iter().enumerate() {
                    for (br, ba) in &controls[i + 1..] {
                        assert!(ar.intersect(br).is_none_or(|o| o.w < 0.01 || o.h < 0.01), "{count} @{scale}: {aa:?} vs {ba:?}");
                    }
                }
                assert!(has(&f, Act::Toggle(enabled_idx)) && has_text(&f, "Widgets") && has_text(&f, count_text));
                if *count == 0 {
                    assert!(has_text(&f, "Select up to 3 widgets below to preview the row"));
                } else {
                    assert!(texts(&f).iter().any(|x| x.0.contains("18:42")));
                    let top = f.canvas.hits.iter().find(|(_, a)| *a == Act::Toggle(enabled_idx)).unwrap().0.bottom();
                    let bot = f.canvas.hits.iter().find(|(_, a)| *a == Act::WidgetToggle(AiUsage)).unwrap().0.y;
                    let stage = f.canvas.cmds.iter().find_map(|c| match c {
                        Cmd::FillRect { rect, color, .. } if *color == f.canvas.pal.panel_bg && rect.x > RAIL_W && rect.y >= top && rect.bottom() <= bot + 10.0 * scale => Some(*rect),
                        _ => None,
                    }).expect("preview stage");
                    assert!(controls.iter().all(|(hr, _)| stage.intersect(hr).is_none()), "preview must stay inert");
                }
                let hits = all_hits(&mut st, &cfg);
                assert!(WidgetId::ALL.iter().all(|id| hits.contains(&Act::WidgetToggle(*id))));
                if scale == 1.0 {
                    st.scroll = 0.0;
                    let f0 = frame(&st, &cfg, Instant::now());
                    let ys: Vec<_> = WidgetId::ALL.iter().map(|id| f0.canvas.hits.iter().find(|(_, a)| *a == Act::WidgetToggle(*id)).unwrap().0.y).collect();
                    assert!(ys.windows(2).all(|w| w[0] < w[1]), "fixed source order: {ys:?}");
                }
                match *count {
                    0 => assert!(!hits.iter().any(|a| matches!(a, Act::WidgetMove(..) | Act::WidgetResize(..)))),
                    2 => assert!(
                        hits.contains(&Act::WidgetMove(AiUsage, 1)) && !hits.contains(&Act::WidgetMove(AiUsage, -1))
                            && hits.contains(&Act::WidgetMove(Focus, -1))
                            && hits.contains(&Act::WidgetResize(AiUsage, true)) && hits.contains(&Act::WidgetResize(AiUsage, false))
                    ),
                    3 => assert!(
                        hits.contains(&Act::WidgetMove(NowPlaying, 1)) && hits.contains(&Act::WidgetMove(Focus, -1))
                            && hits.contains(&Act::WidgetMove(Focus, 1)) && !hits.contains(&Act::WidgetMove(AiUsage, 1))
                    ),
                    _ => unreachable!(),
                }
            }
        }
    }
}
