//! Schema-driven Settings sections and the live Bar Composer.
//!
//! Everything here is pure: [`build`] turns state and config into a [`Frame`] of draw commands and
//! hit targets, and [`edit`] applies a hit target to a [`Config`]. `settings_window` owns the Win32
//! side.

pub mod appearance;
pub mod bar_composer;
pub mod quick;
pub mod schema;
pub mod sections;
pub mod system;

use std::time::Instant;

use aether_types::{
    BarLayoutConfig, BarZone, Config, DesignTokens, PresetId, QuickActionKind, SettingKind, SettingValue, ThemeName,
    ThemePalette,
};
use aether_ui::motion::{FadeThrough, PressFeedback, SelectionPill, SmoothScroll, ToggleThumb};
use aether_ui::scene::{Align, Canvas, Cmd, FontRole, Rect};
use aether_ui::widgets::{
    clamp_scroll, Badge, Button, ButtonStyle, Dropdown, ListAction, ScrollArea, SectionHeader, Segmented, Slider,
    TabItem, TabStripMode, Tabs, TextInputWidget, Toggle, Tone, FLUENT_ICONS, GLYPH_DOWN, GLYPH_REMOVE, GLYPH_UP,
};

use crate::input::TextInput;
use appearance::RevertGuard;
use schema::{Group, SECTIONS, SPECS};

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
    ObsConn,
    Toml,
    Diagnostics,
    /// Top bar: "Clear usage history".
    Usage,
    /// System ▸ Personalization: apps the window styler and tiling leave alone.
    WmExclude,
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
    /// Key of the Wi-Fi network in `SysState::key_for` (masked; never stored, wiped on blur).
    WifiKey,
    /// System ▸ Apps installed-apps filter.
    AppFilter,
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

/// Hit target. Setting indices refer to [`SPECS`], module indices to `bar_layout.modules`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Section(usize),
    Focus(Field),
    ClearSearch,
    Toggle(usize),
    Slider(usize),
    Open(usize),
    Pick(usize, usize),
    Dismiss,
    Button(usize),
    Theme(ThemeName),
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
    /// Target on a System page (resolved by `system::plan`).
    Sys(system::SysAct),
}

/// Window springs, stepped by paced frames (`WM_AETHER_FRAME`); everything settled = 0 Hz.
#[derive(Debug, Default)]
pub struct Motion {
    /// Sidebar selection highlight gliding between sections.
    pub rail: SelectionPill,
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
        self.rail.set_animate(on);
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
        let mut moving = self.rail.step(dt) | self.fade.step(dt) | self.scroll.step(dt) | self.press.step(dt);
        self.toggles.retain_mut(|(_, t)| {
            let m = t.step(dt);
            moving |= m;
            m || t.pressed() > 0.001
        });
        moving
    }

    pub fn is_moving(&self) -> bool {
        self.rail.is_moving()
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
    pub section: usize,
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
    /// Frame pacing diagnostics line (Advanced).
    pub pacing: Option<String>,
    pub motion: Motion,
    /// System pages: last probe results and their transient state.
    pub sys: system::SysState,
}

impl SettingsState {
    pub fn go(&mut self, section: usize) {
        let section = section.min(SECTIONS.len() - 1);
        if section != self.section {
            self.motion.fade.start();
        }
        self.section = section;
        self.search.set("");
        self.set_scroll(0.0);
        self.popup = None;
        self.module = None;
        self.focus = None;
        self.open = 0;
        self.confirm_reset_bar = false;
        self.sys.leave();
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
            Field::GameDir | Field::WifiKey => String::new(),
            Field::AppFilter => self.sys.app_filter.clone(),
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
        if matches!(field, Field::WifiKey | Field::AppFilter) {
            return Ok(false);
        }
        let text = self.edit.text();
        if field != Field::GameDir && text.trim() == self.field_text(field, cfg).trim() {
            return Ok(false);
        }
        match field {
            Field::Search | Field::WifiKey | Field::AppFilter => Ok(false),
            Field::Spec(i) => match schema::set(cfg, SPECS[i].id, &SettingValue::Text(text.into())) {
                true => Ok(true),
                false if SPECS[i].id.ends_with("hotkey") => Err("Not a valid hotkey, try Alt+Space"),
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
        Act::Section(_)
        | Act::Focus(_)
        | Act::ClearSearch
        | Act::Slider(_)
        | Act::Open(_)
        | Act::Dismiss
        | Act::Button(_)
        | Act::Zone(_)
        | Act::Module(_)
        | Act::Keep
        | Act::Revert
        | Act::Thumb
        | Act::Disclose(_)
        | Act::Row(_)
        | Act::QuickPreset(_)
        | Act::PresetKeep
        | Act::PresetRevert
        | Act::Fix(_)
        | Act::CopyPolicyPath
        | Act::BarMore
        | Act::ResetBarCancel
        | Act::NoticeUndo
        | Act::NoticeDismiss
        | Act::Sys(_) => false,
    }
}

/// Follow-up work in the shell after a config change.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Effects {
    pub reposition: bool,
    pub hotkeys: bool,
    pub win_key: bool,
    pub overlay: bool,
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
        overlay: true,
        clock: true,
        dock: true,
        hot_corners: true,
        taskbar: true,
        icons: true,
        wm: true,
        shell_guard: true,
    };

    pub fn between(old: &Config, new: &Config) -> Self {
        Self {
            reposition: (old.bar_height, old.edge, old.opacity) != (new.bar_height, new.edge, new.opacity),
            hotkeys: (&old.launcher_hotkey, &old.lens_hotkey, &old.dock.hotkey)
                != (&new.launcher_hotkey, &new.lens_hotkey, &new.dock.hotkey),
            win_key: (
                old.replace_win_key,
                old.desktop.replace_win_s,
                old.desktop.shell_chords,
                old.desktop.replace_osd,
                old.desktop.pass_media_keys,
                old.apps.settings_win_i,
                old.apps.files_win_e,
                old.wm.tiling_chords,
            ) != (
                new.replace_win_key,
                new.desktop.replace_win_s,
                new.desktop.shell_chords,
                new.desktop.replace_osd,
                new.desktop.pass_media_keys,
                new.apps.settings_win_i,
                new.apps.files_win_e,
                new.wm.tiling_chords,
            ),
            overlay: old.obs.overlay_enabled != new.obs.overlay_enabled,
            clock: old.show_seconds != new.show_seconds,
            dock: old.dock != new.dock,
            hot_corners: old.hot_corners != new.hot_corners,
            taskbar: old.desktop.taskbar_mode != new.desktop.taskbar_mode,
            icons: old.desktop.hide_desktop_icons != new.desktop.hide_desktop_icons,
            wm: old.wm != new.wm,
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
    /// System page sliders and their tracks.
    pub sys_sliders: Vec<(system::SysSlider, Rect)>,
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
    sys_sliders: Vec<(system::SysSlider, Rect)>,
    texts: Vec<TextSlot>,
    trigger: Option<Rect>,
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
        self.c.fill(card, radius, pal.pill_bg);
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
            "bar.quick_action" => sections::quick_now(self.cfg, self.st.quick_now),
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
                if choices.len() <= MAX_SEGMENTS {
                    Segmented { items: &items, selected: current }.draw(&mut self.c, r, |k| Act::Pick(i, k));
                    if spec.id == "bar.layout_preset" {
                        // Custom is derived from the composer: shown, never clickable.
                        let custom = choices.iter().position(|c| c.0 == "custom");
                        self.c.hits.retain(|h| custom.is_none_or(|k| h.1 != Act::Pick(i, k)));
                    }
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
        // The key is drawn as one `*` per character, so the editor's character carets fit the mask.
        let masked;
        let text = match field {
            Field::WifiKey => {
                masked = "*".repeat(text.chars().count());
                masked.as_str()
            }
            _ => text,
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
        sys_sliders: Vec::new(),
        texts: Vec::new(),
        trigger: None,
    };
    let rail_target = rail(&mut ui, rail_w, h);

    let strip = st.preset_pending.is_some() || st.sys.guard.is_active() || st.guard.is_active();
    let strip_h = if strip { ui.control_h() + 24.0 * s } else { 0.0 };
    // The scrollbar sits at the window edge, outside the column.
    ui.viewport = Rect::new(rail_w + 1.0, 0.0, (w - rail_w - 1.0).max(0.0), (h - strip_h).max(0.0));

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
    } else if st.sys.guard.is_active() {
        let secs = u64::from(st.sys.guard.seconds_left(now));
        let (keep, revert) = (Act::Sys(system::SysAct::DisplayKeep), Act::Sys(system::SysAct::DisplayRevert));
        keep_strip(&mut ui, strip_rect, secs, "Keep this display setting? Otherwise it reverts.", keep, revert);
    } else if st.guard.is_active() {
        let secs = u64::from(st.guard.seconds_left(now));
        keep_strip(&mut ui, strip_rect, secs, "Keep these changes? Otherwise they revert.", Act::Keep, Act::Revert);
    }
    let popup = popup(&mut ui, Rect::new(0.0, 0.0, w, h));
    Frame {
        canvas: ui.c,
        sliders: ui.sliders,
        texts: ui.texts,
        area,
        popup,
        rail_target,
        sys_sliders: ui.sys_sliders,
    }
}

fn content(ui: &mut Ui<'_>) {
    if ui.st.searching() {
        let found = schema::filter_specs(ui.st.search.text());
        if found.is_empty() {
            ui.note("No settings match your search.");
        }
        // Everything that matches, also what is collapsed or has no effect right now.
        for (i, section) in SECTIONS.iter().enumerate() {
            let lines: Vec<Line<'_>> = found
                .iter()
                .filter(|spec| schema::section_index(spec.section) == Some(i))
                .filter_map(|spec| schema::index_of(spec.id).map(Line::Spec))
                .collect();
            if !lines.is_empty() {
                ui.group(section.label);
                ui.lines(&lines);
            }
        }
        return;
    }
    let section = &SECTIONS[ui.st.section.min(SECTIONS.len() - 1)];
    let (s, title) = (ui.s(), ui.c.tokens.title_size);
    let r = ui.take(title * 1.6, 8.0 * s);
    let ink = ui.c.pal.text;
    ui.c.text(r, section.label, FontRole::Title, ink, Align::Left);
    if let Some(page) = system::Page::of(section.id) {
        system::draw(ui, page);
        return;
    }
    match section.id {
        "quick" => quick::draw(ui),
        "appearance" => appearance::draw(ui),
        "bar" => bar_composer::draw(ui),
        "launcher" => {
            sections::launcher(ui);
            ui.card("Screen Lens", &[Item::Spec("lens_auto_search")]);
        }
        "media" => sections::media(ui),
        "gaming" => sections::gaming(ui),
        "desktop" => sections::desktop(ui),
        _ => sections::advanced(ui),
    }
}

/// Draws the sidebar; returns where its selection pill rests.
///
/// Two groups, System and AetherShell: the group of the current section is open (header and its
/// sections); the other one is a single row that opens its first section.
fn rail(ui: &mut Ui<'_>, w: f32, h: f32) -> Option<Rect> {
    let s = ui.s();
    let pal = ui.c.pal;
    ui.c.fill(Rect::new(0.0, 0.0, w, h), 0.0, pal.bar_bg);
    let hairline = ThemePalette::with_alpha(pal.border, (pal.border & 0xFF) as u8 / 2);
    ui.c.fill(Rect::new(w, 0.0, 1.0, h), 0.0, hairline);
    let head_h = ui.control_h();
    let search = Rect::new(12.0 * s, 12.0 * s, w - 24.0 * s, head_h);
    ui.input(Field::Search, search, "", "Search");
    if ui.st.searching() {
        let r = Rect::new(search.right() - head_h, search.y, head_h, head_h);
        Button::new("", ButtonStyle::Ghost).icon(GLYPH_REMOVE).draw(&mut ui.c, r, Some(Act::ClearSearch));
    }
    let current = ui.st.section.min(SECTIONS.len() - 1);
    let active = SECTIONS[current].group;
    let bottom = (h - 40.0 * s).max(0.0);
    let x = 8.0 * s;
    let inner_w = w - 16.0 * s;
    let mut y = search.bottom() + 12.0 * s;
    let mut target = None;
    for group in Group::ALL {
        let indices: Vec<usize> = schema::group_sections(group).collect();
        let Some(&first) = indices.first() else { continue };
        if group != active {
            let r = Rect::new(x, y, inner_w, 34.0 * s);
            collapsed_group(ui, group, r, Act::Section(first));
            y = r.bottom() + 6.0 * s;
            continue;
        }
        let head_h = SectionHeader::height(&ui.c.tokens);
        let head = Rect::new(x + 10.0 * s, y + 4.0 * s, inner_w - 10.0 * s, head_h);
        SectionHeader::new(group.label()).draw::<Act>(&mut ui.c, head, None);
        y = head.bottom();
        let items: Vec<TabItem<'_>> =
            indices.iter().map(|&i| TabItem { label: SECTIONS[i].label, icon: Some(SECTIONS[i].icon) }).collect();
        let selected = match ui.st.searching() {
            true => usize::MAX,
            false => indices.iter().position(|&i| i == current).unwrap_or(usize::MAX),
        };
        let tabs = Tabs { items: &items, selected, mode: TabStripMode::LeftRail };
        let last = tabs.tab_rect(&ui.c.tokens, Rect::new(x, y, inner_w, 0.0), items.len() - 1);
        let area = Rect::new(x, y, inner_w, (last.bottom() - y).min((bottom - y).max(0.0)));
        target = (selected < items.len()).then(|| tabs.tab_rect(&ui.c.tokens, area, selected));
        // The pill glides from where it is; before its first placement it rests on the target.
        let highlight = target.map(|t| ui.st.motion.rail.rect().unwrap_or(t));
        tabs.draw_with_highlight(&mut ui.c, area, highlight, |k| Act::Section(indices[k]));
        y = area.bottom() + 10.0 * s;
    }
    if let Some((text, ok)) = &ui.st.status {
        let r = Rect::new(14.0 * s, h - 34.0 * s, w - 24.0 * s, 24.0 * s);
        ui.c.text(r, text.clone(), FontRole::Small, if *ok { pal.ok } else { pal.crit }, Align::Left);
    }
    target
}

/// A closed rail group: its name and a chevron; opens the group's first section.
fn collapsed_group(ui: &mut Ui<'_>, group: Group, r: Rect, act: Act) {
    let s = ui.s();
    let pal = ui.c.pal;
    let hovered = ui.c.hovered(&r);
    ui.c.hit(r, act);
    if hovered {
        let radius = ui.c.tokens.pill_radius;
        ui.c.fill(r, radius, pal.pill_hover);
    }
    let ink = if hovered { pal.text } else { pal.muted };
    let side = ui.c.tokens.body_size * 1.5;
    let chevron = Rect::new(r.right() - 10.0 * s - side, r.y, side, r.h);
    ui.c.text(chevron, "\u{E76C}", FontRole::Icon, ink, Align::Right);
    let label = Rect::new(r.x + 10.0 * s, r.y, (chevron.x - r.x - 10.0 * s).max(0.0), r.h);
    ui.c.text(label, group.label(), FontRole::Body, ink, Align::Left);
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
    let selected = match schema::get(ui.cfg, SPECS[i].id) {
        Some(SettingValue::Choice(k)) => choices.iter().position(|c| c.0 == k),
        _ => None,
    };
    let dd = Dropdown { items: &items, selected, placeholder: "", open: true };
    let l = dd.draw_popup(&mut ui.c, trigger, bounds, scroll, Act::Dismiss, |k| Act::Pick(i, k));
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

    fn frame(st: &SettingsState, cfg: &Config, now: Instant) -> Frame {
        let measure = |t: &str, _: FontRole| t.chars().count() as f32 * 7.0;
        build(st, cfg, DesignTokens::from_config(cfg), SIZE, Some((500.0, 300.0)), &measure, now)
    }

    fn assert_clean(f: &Frame) {
        let mut depth = 0;
        for cmd in &f.canvas.cmds {
            match cmd {
                Cmd::PushClip(_) => depth += 1,
                Cmd::PopClip => depth -= 1,
                Cmd::FillRect { rect, radius, .. }
                | Cmd::StrokeRect { rect, radius, .. }
                | Cmd::GradRect { rect, radius, .. } => {
                    assert!(*radius <= 0.4 * rect.w.min(rect.h).max(0.0) + 1e-3, "circular: {cmd:?}");
                }
                _ => {}
            }
            assert!((0..=1).contains(&depth));
        }
        assert_eq!(depth, 0);
    }

    fn has(f: &Frame, act: Act) -> bool {
        f.canvas.hits.iter().any(|(_, a)| *a == act)
    }

    /// Every hit target of a section, gathered by scrolling through it.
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
    fn every_section_draws_clean_and_exposes_its_settings() {
        for scale in [0.85, 1.0, 1.35] {
            let mut cfg = Config::default();
            cfg.typography.ui_scale = scale;
            cfg.appearance.corner_radius = 16.0;
            cfg.appearance.pill_radius = 14.0;
            cfg.hot_corners.enabled = true;
            cfg.dock.enabled = true;
            cfg.media.replay_toast_enabled = true;
            cfg.obs.auto_read_ws_config = false;
            cfg.desktop.replace_osd = true;
            // Gated rows: Full Shell lock needs Full Shell; window styling and tiling their switches.
            cfg.desktop.taskbar_mode = aether_types::TaskbarMode::Replace;
            cfg.replace_win_key = true;
            cfg.wm.enabled = true;
            cfg.wm.tiling_chords = true;
            for (i, section) in SECTIONS.iter().enumerate() {
                let mut st = SettingsState::default();
                st.go(i);
                st.module = (section.id == "bar").then_some(0);
                st.open = u16::MAX;
                if section.group == Group::System {
                    st.sys = system::tests::sample();
                }
                st.legacy_exists = true;
                let hits = all_hits(&mut st, &cfg);
                for (k, spec) in SPECS.iter().enumerate().filter(|(_, x)| x.section == section.id) {
                    // Drawn by dedicated controls instead of a row.
                    let custom = match spec.id {
                        "theme" => Some(Act::Theme(ThemeName::CarbonGlass)),
                        "bar.layout" => Some(Act::Move(1, true)),
                        "bar.reset" => Some(Act::BarMore),
                        "gaming.extra_game_dirs" => Some(Act::GameDirs(ListAction::Add)),
                        id if id.starts_with("preset.") || id.starts_with("system.") => Some(Act::Row(k)),
                        _ => None,
                    };
                    let found = match custom {
                        Some(a) => hits.contains(&a),
                        None => hits.iter().any(|a| {
                            [Act::Toggle(k), Act::Slider(k), Act::Open(k), Act::Pick(k, 0), Act::Button(k)].contains(a)
                                || *a == Act::Focus(Field::Spec(k))
                        }),
                    };
                    assert!(found, "{} unreachable at {scale}", spec.id);
                }
            }
        }
    }

    #[test]
    fn appearance_lists_all_themes_and_the_banner_until_dismissed() {
        let mut cfg = Config::default();
        let mut st = at("appearance");
        let hits = all_hits(&mut st, &cfg);
        assert!(ThemeName::all().iter().all(|t| hits.contains(&Act::Theme(*t))));
        let review = Act::Section(schema::section_index("desktop").unwrap());
        assert!(hits.contains(&Act::DismissBanner));
        assert!(has(&frame(&at("appearance"), &cfg, Instant::now()), review));
        let mut opted = cfg.clone();
        opted.dock.enabled = true;
        assert!(!all_hits(&mut st, &opted).contains(&Act::DismissBanner), "the claim no longer holds");
        assert!(edit(Act::DismissBanner, &mut cfg) && !edit(Act::DismissBanner, &mut cfg));
        let hits = all_hits(&mut st, &cfg);
        assert!(!hits.contains(&Act::DismissBanner));
    }

    /// Setting rows of a section in its current state.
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

    /// A section at rest (its fade-through already finished).
    fn at(section: &str) -> SettingsState {
        let mut st = SettingsState::default();
        st.go(schema::section_index(section).unwrap());
        st.motion = Motion::default();
        st
    }

    #[test]
    fn desktop_is_calm_at_rest_and_discloses_progressively() {
        let mut cfg = Config::default();
        let mut st = at("desktop");
        let rest = [
            "desktop.taskbar_mode",
            "replace_win_key",
            "desktop.replace_win_s",
            "desktop.shell_chords",
            "apps.settings_win_i",
            "desktop.hide_desktop_icons",
            "desktop.replace_osd",
            "desktop.win_n_button",
        ];
        let aether = ["apps.files_win_e", "apps.files_internal"];
        let opt = ["dock.enabled", "hot_corners.enabled"];
        assert_eq!(rows(&mut st, &cfg), [&rest[..], &aether[..], &opt[..]].concat());

        cfg.desktop.replace_osd = true;
        assert!(rows(&mut st, &cfg).contains(&"desktop.pass_media_keys"), "media keys only with the indicator");
        cfg.hot_corners.enabled = true;
        assert!(rows(&mut st, &cfg).contains(&"hot_corners.top_left"));
        cfg.dock.enabled = true;
        let shown = rows(&mut st, &cfg);
        for id in ["dock.position", "dock.icon_size", "dock.stacks", "dock.trash", "dock.hotkey"] {
            assert!(shown.contains(&id), "{id}");
        }
        // Nothing advanced lives here any more.
        assert!(!shown.iter().any(|id| id.starts_with("advanced.")));
        st.go(0);
        assert_eq!(st.open, 0);
    }

    #[test]
    fn advanced_holds_config_tools_and_diagnostics() {
        let cfg = Config::default();
        let mut st = at("advanced");
        assert_eq!(rows(&mut st, &cfg), ["advanced.open_config"], "nothing to import");
        st.legacy_exists = true;
        assert_eq!(rows(&mut st, &cfg), ["advanced.open_config", "advanced.reimport"]);
        assert!(!all_hits(&mut st, &cfg).contains(&Act::Disclose(Disclosure::Diagnostics)), "no stats yet");
        st.pacing = Some("Frame pacing: 0 fps".into());
        assert!(all_hits(&mut st, &cfg).contains(&Act::Disclose(Disclosure::Diagnostics)));
        st.disclose(Disclosure::Diagnostics);
        let f = frame(&st, &cfg, Instant::now());
        assert!(f.canvas.cmds.iter().any(|c| matches!(c, Cmd::Text { text, .. } if text.starts_with("Frame pacing"))));
    }

    #[test]
    fn raw_config_is_shown_only_on_request() {
        let cfg = Config::default();
        let mut st = at("advanced");
        st.toml = Some("secret_line = 1".into());
        let shows = |st: &SettingsState| {
            let f = frame(st, &cfg, Instant::now());
            assert_clean(&f);
            f.canvas.cmds.iter().any(|c| matches!(c, Cmd::Text { text, .. } if text.contains("secret_line")))
        };
        assert!(!shows(&st));
        st.disclose(Disclosure::Toml);
        st.scroll = 10_000.0;
        let f = frame(&st, &cfg, Instant::now());
        st.scroll = f.area.max_scroll();
        assert!(shows(&st));
    }

    /// Text commands, in draw order.
    fn texts(f: &Frame) -> Vec<(String, Rect)> {
        f.canvas
            .cmds
            .iter()
            .filter_map(|c| match c {
                Cmd::Text { text, rect, .. } => Some((text.to_string(), *rect)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn quick_setup_leads_with_the_full_shell_hero_and_hides_clean_desktop() {
        let mut cfg = Config::default();
        let mut st = SettingsState::default();
        assert_eq!(SECTIONS[st.section].id, "quick", "Settings opens on Quick setup");
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        let t: Vec<String> = texts(&f).into_iter().map(|x| x.0).collect();
        let pos = |title: &str| t.iter().position(|x| x == title).unwrap_or_else(|| panic!("{title}"));
        assert!(pos("Full Shell") < pos("Companion") && pos("Companion") < pos("Gamer"), "hero first");
        assert!(!t.iter().any(|x| x == "Clean desktop"), "deprecated preset is not offered");
        assert!(t.iter().any(|x| x == "Hide Windows"));
        // Defaults: Companion is in use (the v5.1 bar hides OBS, so Gamer is not).
        assert_eq!(t.iter().filter(|x| *x == "In use").count(), 1);
        assert!(has(&f, Act::QuickPreset(PresetId::FullShell)) && has(&f, Act::QuickPreset(PresetId::Gamer)));
        assert!(!has(&f, Act::QuickPreset(PresetId::CleanDesktop)));

        // An applied preset shows the Keep/Revert bar with its countdown.
        st.preset_pending = Some(crate::confirm::ConfirmView { title: "Hide Windows", secs_left: 7 });
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        assert!(has(&f, Act::PresetKeep) && has(&f, Act::PresetRevert));
        assert!(texts(&f).iter().any(|x| x.0 == "7s"));
        assert!(f.area.viewport.bottom() < SIZE.1);

        // Companion offers "Restore Windows" once something is replaced.
        cfg.replace_win_key = true;
        let f = frame(&SettingsState::default(), &cfg, Instant::now());
        assert!(has(&f, Act::QuickPreset(PresetId::Companion)));
        assert!(texts(&f).iter().any(|x| x.0 == "Restore Windows"));
        assert!(!edit(Act::QuickPreset(PresetId::Gamer), &mut cfg), "applied by the window, not a plain edit");

        // Pressing a card sinks its fill only.
        let mut st = SettingsState::default();
        st.motion.press.press(Act::QuickPreset(PresetId::FullShell));
        for _ in 0..30 {
            st.motion.step(1.0 / 60.0);
        }
        assert!(st.motion.press.scale(Act::QuickPreset(PresetId::FullShell)) < 1.0);
        assert_clean(&frame(&st, &Config::default(), Instant::now()));
        st.motion.press.release(Act::QuickPreset(PresetId::FullShell));
        let n = (0..600).take_while(|_| st.motion.step(1.0 / 60.0)).count();
        assert!(n < 120 && !st.motion.is_moving(), "settles: {n}");
    }

    #[test]
    fn top_bar_offers_center_action_layout_and_guards_reset() {
        let mut cfg = Config::default();
        let mut st = at("bar");
        let qa = schema::index_of("bar.quick_action").unwrap();
        let lp = schema::index_of("bar.layout_preset").unwrap();
        st.quick_now = Some(aether_types::QuickActionKind::Captures);
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        assert!(has(&f, Act::Open(qa)) && has(&f, Act::Pick(lp, 0)) && has(&f, Act::Pick(lp, 1)));
        assert!(!has(&f, Act::Pick(lp, 2)), "Custom is shown, never clickable");
        let t: Vec<String> = texts(&f).into_iter().map(|x| x.0).collect();
        for label in ["Center action", "Now: Screenshots", "Minimal", "Telemetry", "Custom"] {
            assert!(t.iter().any(|x| x == label), "{label}");
        }
        assert!(!t.iter().any(|x| x == "Clean"), "never collides with Clean desktop");
        // Reset is not at rest: "…" menu, then an inline confirmation.
        assert!(has(&f, Act::BarMore) && !has(&f, Act::ResetBar));
        st.confirm_reset_bar = true;
        let f = frame(&st, &cfg, Instant::now());
        assert!(has(&f, Act::ResetBar) && has(&f, Act::ResetBarCancel));
        // Telemetry, then any edit reads as Custom.
        assert!(edit(Act::Pick(lp, 1), &mut cfg) && schema::layout_preset(&cfg.bar_layout) == "telemetry");
        assert!(!edit(Act::Pick(lp, 2), &mut cfg), "Custom never applies");
        assert!(edit(Act::Visible(0), &mut cfg) && schema::layout_preset(&cfg.bar_layout) == "custom");
        assert!(edit(Act::ResetBar, &mut cfg) && schema::layout_preset(&cfg.bar_layout) == "minimal");
        // Clear usage history sits in a collapsed disclosure.
        let clear = Act::Button(schema::index_of("bar.clear_usage").unwrap());
        assert!(!all_hits(&mut at("bar"), &cfg).contains(&clear));
        let mut st = at("bar");
        st.disclose(Disclosure::Usage);
        assert!(all_hits(&mut st, &cfg).contains(&clear));
    }

    #[test]
    fn migration_notice_is_one_row_with_clean_and_undo() {
        let mut cfg = Config::default();
        let mut st = at("bar");
        assert!(!has(&frame(&st, &cfg, Instant::now()), Act::NoticeUndo));
        st.bar_notice = Some(aether_types::BarLayoutConfig::v5_0_default());
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        let t: Vec<String> = texts(&f).into_iter().map(|x| x.0).collect();
        for label in [bar_composer::NOTICE_TEXT, bar_composer::NOTICE_CLEAN, bar_composer::NOTICE_UNDO] {
            assert!(t.iter().any(|x| x == label), "{label}");
        }
        assert!(has(&f, Act::NoticeMinimal) && has(&f, Act::NoticeUndo) && has(&f, Act::NoticeDismiss));
        cfg.bar_layout = aether_types::BarLayoutConfig::telemetry();
        assert!(edit(Act::NoticeMinimal, &mut cfg) && schema::layout_preset(&cfg.bar_layout) == "minimal");
    }

    #[test]
    fn desktop_shows_full_shell_health_and_the_policy_notice_read_only() {
        let mut cfg = Config::default();
        let mut st = at("desktop");
        st.health = Some(sections::Health::default());
        let f = frame(&st, &cfg, Instant::now());
        assert!(!texts(&f).iter().any(|x| x.0 == "Full Shell"), "nothing to check in Companion");
        cfg.desktop.taskbar_mode = aether_types::TaskbarMode::Replace;
        cfg.desktop.hide_desktop_icons = true;
        st.health = Some(sections::Health {
            trays: (0, 1),
            icons_hidden: true,
            policy: aether_types::WinKeysPolicy { hkcu_no_win_keys: true, ..Default::default() },
            ..sections::Health::default()
        });
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        let t: Vec<String> = texts(&f).into_iter().map(|x| x.0).collect();
        assert!(t.iter().any(|x| x == "Windows taskbar hidden on 0/1 displays"));
        assert!(t.iter().any(|x| x == sections::POLICY_NOTICE[0]));
        assert!(has(&f, Act::Fix(Fix::Trays)) && !has(&f, Act::Fix(Fix::Icons)));
        assert!(has(&f, Act::CopyPolicyPath));
    }

    #[test]
    fn appearance_has_a_live_mini_bar_right_above_the_theme_picker() {
        let mut cfg = Config::default();
        cfg.desktop.first_run_banner_dismissed = true;
        let preview = |cfg: &Config| {
            let f = frame(&at("appearance"), cfg, Instant::now());
            assert_clean(&f);
            let theme_y = texts(&f).into_iter().find(|x| x.0 == "Theme").unwrap().1.y;
            let bar = cfg.theme.palette().bar_bg;
            let strip = f
                .canvas
                .cmds
                .iter()
                .find_map(|c| match c {
                    // The rail shares `bar_bg`; the preview sits in the content column.
                    Cmd::FillRect { rect, color, .. } if *color == bar && rect.x > RAIL_W && rect.y < theme_y => Some(*rect),
                    _ => None,
                })
                .expect("mini bar");
            assert!(theme_y - strip.bottom() < 40.0, "directly above the theme picker");
            let inside: Vec<(String, Rect)> =
                texts(&f).into_iter().filter(|x| x.1.y >= strip.y && x.1.bottom() <= strip.bottom() + 0.01).collect();
            (strip, inside, f)
        };
        let (strip, inside, f) = preview(&cfg);
        let x_of = |name: &str| inside.iter().find(|x| x.0 == name).map(|x| x.1.x);
        let clock = x_of(appearance::PREVIEW_CLOCK).expect("clock");
        assert!((clock - (strip.x + strip.w * 0.5)).abs() < strip.w * 0.25, "clock is centered");
        assert!(x_of("Gaming").unwrap() > clock, "right zone");
        let bar_section = Act::Section(schema::section_index("bar").unwrap());
        assert!(f.canvas.hits.iter().any(|(r, a)| *a == bar_section && *r == strip), "opens Top bar");

        // Live: hidden modules leave, the theme recolors it.
        let gaming = cfg.bar_layout.modules.iter().position(|m| m.id == aether_types::BarModuleId::Gaming).unwrap();
        cfg.bar_layout.modules[gaming].visible = false;
        cfg.theme = ThemeName::Nord;
        let (_, inside, _) = preview(&cfg);
        assert!(!inside.iter().any(|x| x.0 == "Gaming"));
    }

    #[test]
    fn motion_springs_settle_and_toggles_track_their_value() {
        let cfg = Config::default();
        let mut st = SettingsState::default();
        let mut m = Motion::default();
        assert!(!m.is_moving());
        // Rail pill: first placement snaps, later moves glide and settle.
        let a = Rect::new(8.0, 60.0, 190.0, 34.0);
        m.rail.to(a);
        assert!(!m.is_moving());
        m.rail.to(Rect { y: 132.0, ..a });
        assert!(m.is_moving());
        // Toggle: press squishes, flip travels, release springs back; then the thumb is dropped.
        let act = Act::Toggle(schema::index_of("show_seconds").unwrap());
        m.press(act, false, true);
        m.flip(act, true);
        m.press(act, true, false);
        assert!(m.thumb(act).is_some_and(|t| t.is_on()));
        let frames = (0..600).take_while(|_| m.step(1.0 / 60.0)).count();
        assert!(frames < 120 && !m.is_moving(), "{frames}");
        assert!(m.thumb(act).is_none());
        // Section switch starts a fade-through; scroll jumps to the top.
        st.scroll = 300.0;
        st.go(schema::section_index("media").unwrap());
        assert!(st.motion.fade.is_moving() && st.scroll == 0.0);
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        assert!(f.rail_target.is_some());
        st.search.set("dock");
        assert!(frame(&st, &cfg, Instant::now()).rail_target.is_none(), "no selection while searching");
    }

    #[test]
    fn cards_are_single_unstroked_fills_with_intrinsic_controls() {
        let cfg = Config::default();
        for id in ["quick", "appearance", "launcher", "media", "gaming", "desktop", "advanced"] {
            let st = at(id);
            let f = frame(&st, &cfg, Instant::now());
            let row = |x: &Rect| x.w > 500.0 && x.x > 208.0;
            assert!(
                !f.canvas.cmds.iter().any(|c| matches!(c, Cmd::StrokeRect { rect, .. } if row(rect) && rect.h > 40.0)),
                "{id}: bordered row or card"
            );
            let rows: Vec<Rect> =
                f.canvas.hits.iter().filter(|h| matches!(h.1, Act::Row(_))).map(|h| h.0).collect();
            assert!(!rows.is_empty() && rows.iter().all(|r| r.w <= COLUMN_W + 0.01), "{id}");
            for (r, a) in &f.canvas.hits {
                if matches!(a, Act::Toggle(_) | Act::Open(_) | Act::Slider(_) | Act::Focus(Field::Spec(_))) {
                    assert!(r.w <= 220.01, "{id}: {a:?} is {} wide", r.w);
                }
            }
        }
        // Large windows centre the column instead of stretching it.
        let measure = |t: &str, _: FontRole| t.chars().count() as f32 * 7.0;
        let f = build(&at("media"), &cfg, DesignTokens::from_config(&cfg), (1600.0, 900.0), None, &measure, Instant::now());
        let r = f.canvas.hits.iter().find(|h| matches!(h.1, Act::Row(_))).unwrap().0;
        assert_eq!(r.w, COLUMN_W);
        assert!(((r.x - RAIL_W) - (1600.0 - r.right())).abs() < 0.01);
    }

    #[test]
    fn controls_win_over_their_row_and_rows_are_inert() {
        let mut cfg = Config::default();
        let f = frame(&at("media"), &cfg, Instant::now());
        let i = schema::index_of("media.watch_obs").unwrap();
        let r = f.canvas.hits.iter().find(|h| h.1 == Act::Toggle(i)).unwrap().0;
        assert_eq!(hit_test(&f.canvas.hits, (r.x + r.w / 2.0, r.y + r.h / 2.0)), Some(Act::Toggle(i)));
        assert_eq!(hit_test(&f.canvas.hits, (r.x - 60.0, r.y + r.h / 2.0)), Some(Act::Row(i)));
        assert!(!edit(Act::Row(i), &mut cfg) && !edit(Act::Disclose(Disclosure::Toml), &mut cfg));
    }

    #[test]
    fn search_lives_in_the_rail_and_bypasses_gates() {
        let cfg = Config::default();
        let mut st = at("appearance");
        let f = frame(&st, &cfg, Instant::now());
        let search = f.canvas.hits.iter().find(|h| h.1 == Act::Focus(Field::Search)).unwrap().0;
        assert!(search.right() <= RAIL_W && search.y < 20.0);
        st.search.set("top-left");
        let f = frame(&st, &cfg, Instant::now());
        let note = |c: &Cmd| matches!(c, Cmd::Text { text, .. } if &**text == "Applies when Hot corners is on");
        assert!(f.canvas.cmds.iter().any(note));
        st.search.set("legacy");
        assert!(has(&frame(&st, &cfg, Instant::now()), Act::Button(schema::index_of("advanced.reimport").unwrap())));
    }

    #[test]
    fn search_replaces_the_section_and_shows_matches() {
        let cfg = Config::default();
        let mut st = SettingsState::default();
        st.search.set("dock position");
        let f = frame(&st, &cfg, Instant::now());
        assert!(has(&f, Act::Pick(schema::index_of("dock.position").unwrap(), 0)));
        assert!(has(&f, Act::ClearSearch) && !has(&f, Act::Theme(ThemeName::Nord)));
        st.search.set("zzzz");
        assert!(frame(&st, &cfg, Instant::now()).sliders.is_empty());
    }

    #[test]
    fn guard_strip_shows_only_while_armed_and_is_clickable() {
        let cfg = Config::default();
        let mut st = SettingsState::default();
        let t0 = Instant::now();
        assert!(!has(&frame(&st, &cfg, t0), Act::Keep));
        st.guard.arm_or_refresh(&cfg, t0);
        let f = frame(&st, &cfg, t0 + Duration::from_secs(5));
        assert_clean(&f);
        for act in [Act::Keep, Act::Revert] {
            let r = f.canvas.hits.iter().find(|h| h.1 == act).unwrap().0;
            assert_eq!(hit_test(&f.canvas.hits, (r.x + r.w / 2.0, r.y + r.h / 2.0)), Some(act));
        }
        assert!(f.canvas.cmds.iter().any(|c| matches!(c, Cmd::Text { text, .. } if &**text == "10s")));
        assert!(f.area.viewport.bottom() < SIZE.1);
    }

    #[test]
    fn open_dropdown_covers_everything_below_it() {
        let mut cfg = Config::default();
        cfg.desktop.first_run_banner_dismissed = true;
        let mut st = SettingsState::default();
        st.search.set("top-left");
        let i = schema::index_of("hot_corners.top_left").unwrap();
        assert!(has(&frame(&st, &cfg, Instant::now()), Act::Open(i)));
        st.popup = Some((i, 0.0));
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        assert!(f.popup.is_some() && has(&f, Act::Pick(i, 0)));
        assert_eq!(hit_test(&f.canvas.hits, (20.0, 100.0)), Some(Act::Dismiss));
    }

    #[test]
    fn slider_drag_is_frozen_until_release() {
        let mut cfg = Config::default();
        cfg.desktop.first_run_banner_dismissed = true;
        let mut st = SettingsState::default();
        st.search.set("bar height");
        let i = schema::index_of("bar_height").unwrap();
        let track = frame(&st, &cfg, Instant::now()).sliders.iter().find(|x| x.0 == i).unwrap().1;
        let mut d = Drag { spec: i, track, value: 32.0 };
        assert!(d.follow(track.right() + 500.0));
        assert_eq!(d.value, 56.0);
        assert!(!d.follow(track.right() + 900.0), "jitter past the end changes nothing");
        st.drag = Some(d);
        let f = frame(&st, &cfg, Instant::now());
        assert!(f.canvas.cmds.iter().any(|c| matches!(c, Cmd::Text { text, .. } if &**text == "56px")));
        assert_eq!(cfg.bar_height, 32);
        assert_eq!(f.sliders.iter().find(|x| x.0 == i).unwrap().1, track);
    }

    #[test]
    fn fields_commit_validate_and_ignore_no_ops() {
        let mut cfg = Config::default();
        let mut st = SettingsState::default();
        let hotkey = Field::Spec(schema::index_of("launcher_hotkey").unwrap());
        st.focus_field(hotkey, &cfg);
        assert_eq!(st.edit.text(), "Alt+Space");
        assert_eq!(st.commit_field(&mut cfg), Ok(false));
        st.edit.set("nonsense");
        assert!(st.commit_field(&mut cfg).is_err());
        st.edit.set("Ctrl+Space");
        assert_eq!(st.commit_field(&mut cfg), Ok(true));
        assert_eq!(cfg.launcher_hotkey, "Ctrl+Space");

        st.module = Some(1);
        st.focus_field(Field::Glyph, &cfg);
        st.edit.set("AB");
        assert!(st.commit_field(&mut cfg).is_err() && cfg.bar_layout.modules[1].icon.is_none());
        st.edit.set("A");
        assert_eq!(st.commit_field(&mut cfg), Ok(true));
        st.edit.set(" ");
        assert_eq!(st.commit_field(&mut cfg), Ok(true));
        assert!(cfg.bar_layout.modules[1].icon.is_none());

        st.focus_field(Field::GameDir, &cfg);
        assert_eq!(st.commit_field(&mut cfg), Ok(false));
        st.edit.set(r"D:\Games");
        assert_eq!(st.commit_field(&mut cfg), Ok(true));
        assert!(edit(Act::GameDirs(ListAction::Remove(0)), &mut cfg));
        assert!(cfg.gaming.extra_game_dirs.is_empty());
        st.go(99);
        assert_eq!((st.section, st.focus, st.module), (SECTIONS.len() - 1, None, None));
    }

    #[test]
    fn edits_report_changes_and_effects() {
        let old = Config::default();
        let idx = |id| schema::index_of(id).unwrap();
        let after = |act| {
            let mut c = old.clone();
            assert!(edit(act, &mut c));
            Effects::between(&old, &c)
        };
        assert_eq!(after(Act::Theme(ThemeName::Nord)), Effects::default());
        assert_eq!(after(Act::Visible(0)), Effects::default());
        assert!(after(Act::Pick(idx("edge"), 1)).reposition);
        assert!(after(Act::Toggle(idx("replace_win_key"))).win_key);
        assert!(after(Act::Toggle(idx("obs.overlay_enabled"))).overlay);
        assert!(after(Act::Toggle(idx("show_seconds"))).clock);
        let mut c = old.clone();
        for noop in [Act::Theme(old.theme), Act::Pick(idx("edge"), 0), Act::Pick(0, 99), Act::Preset(0, 9999), Act::Keep] {
            assert!(!edit(noop, &mut c), "{noop:?}");
        }
        assert!(edit(Act::Preset(0, 0), &mut c));
        assert_eq!(c.bar_layout.modules[0].icon.as_deref(), Some(FLUENT_ICONS[0].glyph));
        // v6.0: the styler, Win+I routing and the Full Shell lock reach their syncs.
        let mut c = old.clone();
        c.wm.focus_border = true;
        let e = Effects::between(&old, &c);
        assert!(e.wm && !e.win_key && !e.shell_guard);
        assert!(after(Act::Toggle(idx("wm.tiling_chords"))).win_key);
        assert!(after(Act::Toggle(idx("apps.settings_win_i"))).win_key);
        // v6.0-M2: Win+E routing re-syncs the hook; folder routing is read at open time.
        assert!(after(Act::Toggle(idx("apps.files_win_e"))).win_key);
        let e = after(Act::Toggle(idx("apps.files_internal")));
        assert!(!e.win_key && !e.shell_guard);
        assert!(after(Act::Toggle(idx("shell.freeze_search"))).shell_guard);
        assert!(after(Act::Toggle(idx("replace_win_key"))).shell_guard);
        assert!(Effects::ALL.wm && Effects::ALL.shell_guard);
    }

    /// A System page at rest with sample probe results.
    fn system_at(section: &str) -> SettingsState {
        let mut st = at(section);
        st.sys = system::tests::sample();
        st
    }

    /// No circles, ellipses or arcs: every rounded shape on every System page, including its
    /// confirmation cards, key entry and Keep/Revert bar, stays within `0.4 * min(w, h)`.
    #[test]
    fn system_pages_draw_no_circles_in_any_state() {
        let geometric = |c: &Cmd| match c {
            Cmd::FillRect { rect, radius, .. }
            | Cmd::StrokeRect { rect, radius, .. }
            | Cmd::GradRect { rect, radius, .. }
            | Cmd::FillRectLive { rect, radius, .. }
            | Cmd::StrokeRectLive { rect, radius, .. }
            | Cmd::GradRectLive { rect, radius, .. }
            | Cmd::GradStrokeRect { rect, radius, .. } => Some((*rect, *radius)),
            _ => None,
        };
        for theme in [ThemeName::TokyoNight, ThemeName::PureOled, ThemeName::CarbonGlass] {
            for scale in [0.85, 1.0, 1.35] {
                let mut cfg = Config::default();
                cfg.theme = theme;
                cfg.typography.ui_scale = scale;
                cfg.appearance.corner_radius = 40.0;
                cfg.appearance.pill_radius = 40.0;
                for page in system::Page::ALL {
                    let mut st = system_at(page.section());
                    st.sys.key_for = Some("Cafe".into());
                    st.sys.confirm = Some(system::Confirm::Clean);
                    st.sys.guard.arm(Box::default(), Instant::now());
                    let mut scroll = 0.0;
                    loop {
                        st.scroll = scroll;
                        let f = frame(&st, &cfg, Instant::now());
                        assert_clean(&f);
                        for (rect, radius) in f.canvas.cmds.iter().filter_map(geometric) {
                            let max = 0.4 * rect.w.min(rect.h).max(0.0) + 1e-3;
                            assert!(radius <= max, "{page:?} at {scale}: radius {radius} on {rect:?}");
                        }
                        if scroll >= f.area.max_scroll() {
                            break;
                        }
                        scroll = scrolled(scroll, 200.0, f.area.content_h, f.area.viewport.h);
                    }
                }
            }
        }
    }

    #[test]
    fn search_finds_system_settings_and_opens_their_page() {
        let cfg = Config::default();
        let mut st = SettingsState::default();
        for (query, id) in [
            ("resolution", "system.display.resolution"),
            ("refresh rate", "system.display.refresh"),
            ("volume", "system.sound.output"),
            ("wi-fi", "system.network.wifi"),
            ("bluetooth", "system.network.bluetooth"),
            ("wallpaper", "system.personalization.wallpaper"),
            ("uninstall", "system.apps.installed"),
            ("startup", "system.apps.startup"),
            ("power plan", "system.power.plan"),
            ("sleep", "system.power.sleep"),
            ("default apps", "system.about.defaults"),
            ("rounded corners", "wm.corners"),
            ("tiling", "wm.tiling_chords"),
        ] {
            st.search.set(query);
            let f = frame(&st, &cfg, Instant::now());
            assert_clean(&f);
            let k = schema::index_of(id).unwrap();
            let reachable = [Act::Button(k), Act::Toggle(k), Act::Open(k), Act::Pick(k, 0), Act::Slider(k)];
            assert!(f.canvas.hits.iter().any(|h| reachable.contains(&h.1)), "{query} -> {id}");
            assert!(f.rail_target.is_none());
        }
        // Results are grouped under their page's name.
        st.search.set("resolution");
        let f = frame(&st, &cfg, Instant::now());
        assert!(texts(&f).iter().any(|x| x.0 == SECTIONS[schema::section_index("system_display").unwrap()].label));
    }

    #[test]
    fn rail_opens_one_group_and_offers_the_other_as_a_row() {
        let cfg = Config::default();
        let system = schema::section_index("system_display").unwrap();
        let sound = schema::section_index("system_sound").unwrap();
        // AetherShell open: all 8 sections, System collapsed to its first page.
        let f = frame(&at("quick"), &cfg, Instant::now());
        assert_clean(&f);
        for i in schema::group_sections(Group::AetherShell) {
            assert!(has(&f, Act::Section(i)), "{}", SECTIONS[i].id);
        }
        assert!(has(&f, Act::Section(system)) && !has(&f, Act::Section(sound)));
        let t: Vec<String> = texts(&f).into_iter().map(|x| x.0).collect();
        assert!(t.iter().any(|x| x == "AetherShell") && t.iter().any(|x| x == "System"));
        // System open: its 7 pages, AetherShell collapsed to Quick setup; the pill rests in the rail.
        let f = frame(&system_at("system_sound"), &cfg, Instant::now());
        for i in schema::group_sections(Group::System) {
            assert!(has(&f, Act::Section(i)), "{}", SECTIONS[i].id);
        }
        assert!(has(&f, Act::Section(0)) && !has(&f, Act::Section(schema::section_index("advanced").unwrap())));
        let pill = f.rail_target.expect("selected page");
        assert!(pill.right() <= RAIL_W && pill.bottom() <= SIZE.1);
        // Everything fits a 640 DIP window even at a large UI scale.
        let mut big = cfg.clone();
        big.typography.ui_scale = 1.35;
        for id in ["quick", "system_display"] {
            let f = frame(&at(id), &big, Instant::now());
            let rail_hits = f.canvas.hits.iter().filter(|h| matches!(h.1, Act::Section(_)) && h.0.x < RAIL_W);
            assert!(rail_hits.clone().count() >= 8 && rail_hits.clone().all(|h| h.0.bottom() <= SIZE.1), "{id}");
        }
    }

    #[test]
    fn display_change_shows_its_own_keep_bar_and_the_key_is_masked() {
        let cfg = Config::default();
        let mut st = system_at("system_display");
        let t0 = Instant::now();
        st.sys.guard.arm(Box::default(), t0);
        let f = frame(&st, &cfg, t0 + Duration::from_secs(5));
        assert_clean(&f);
        let (keep, revert) = (Act::Sys(system::SysAct::DisplayKeep), Act::Sys(system::SysAct::DisplayRevert));
        for act in [keep, revert] {
            let r = f.canvas.hits.iter().find(|h| h.1 == act).unwrap().0;
            assert_eq!(hit_test(&f.canvas.hits, (r.x + r.w / 2.0, r.y + r.h / 2.0)), Some(act));
        }
        assert!(texts(&f).iter().any(|x| x.0 == "10s") && f.area.viewport.bottom() < SIZE.1);
        assert!(!has(&f, Act::Keep), "the appearance guard is separate");

        // The Wi-Fi key is never drawn as typed.
        let mut st = system_at("system_network");
        st.sys.key_for = Some("Cafe".into());
        st.focus = Some(Field::WifiKey);
        st.edit.set("hunter2\u{E9}");
        let f = frame(&st, &cfg, Instant::now());
        assert_clean(&f);
        let t: Vec<String> = texts(&f).into_iter().map(|x| x.0).collect();
        assert!(!t.iter().any(|x| x.contains("hunter")), "key drawn in clear");
        assert!(t.iter().any(|x| x == "********"), "one mask character per typed character");
        assert!(has(&f, Act::Sys(system::SysAct::WifiSubmit)) && has(&f, Act::Sys(system::SysAct::WifiCancel)));
        assert_eq!(st.field_text(Field::WifiKey, &cfg), "", "nothing stored to start from");
        let mut c = cfg.clone();
        assert_eq!(st.commit_field(&mut c), Ok(false), "never written to the config");
    }

    #[test]
    fn personalization_hosts_window_styling_with_progressive_rows() {
        let mut cfg = Config::default();
        let mut st = system_at("system_personalization");
        let shown = rows(&mut st, &cfg);
        for id in ["system.personalization.wallpaper", "theme", "wm.enabled", "wm.tiling_chords"] {
            assert!(shown.contains(&id), "{id}");
        }
        assert!(!shown.contains(&"wm.focus_border") && !shown.contains(&"wm.gap_dip"), "gated at rest");
        cfg.wm.enabled = true;
        cfg.wm.tiling_chords = true;
        let shown = rows(&mut st, &cfg);
        for id in ["wm.focus_border", "wm.caption_tint", "wm.corners", "wm.dark_titlebars", "wm.gap_dip"] {
            assert!(shown.contains(&id), "{id}");
        }
        assert!(!shown.contains(&"wm.exclude_exes"), "collapsed");
        st.disclose(Disclosure::WmExclude);
        assert!(rows(&mut st, &cfg).contains(&"wm.exclude_exes"));
        // Nothing is open before its probe lands.
        let f = frame(&at("system_personalization"), &cfg, Instant::now());
        assert!(texts(&f).iter().any(|x| x.0.starts_with("Reading")));
    }
}
