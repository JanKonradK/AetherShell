//! Custom ULW context menu: model, work-area placement, keyboard navigation and Win32 host.
//! Opens with the [`SurfaceReveal`] spring (fade + 4 DIP rise) and closes with a 120 ms fade, via
//! cached transforms (no redraws). Row highlights are instant: they follow the pointer and keys
//! in the same frame and never glide.
//!
//! [`SurfaceReveal`]: crate::motion::SurfaceReveal

use std::time::Duration;

use aether_types::{ActionId, DesignTokens, ThemePalette};
use windows::core::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_RETURN, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};

use super::{
    card_radius_px, clamp_into, estimate_text_width, phys_size, popup_card, present_popup, scale_of, sync_shadow,
    to_dip, to_win_rect, Curve, OverlayEvent, OverlayKind, OverlayWindow, Pose, Transit, POPUP_MS,
};
use crate::gfx::Gfx;
use crate::motion::{preset, Preset};
use crate::present::LayeredSurface;
use crate::scene::{inner_radius, Align, Canvas, FontRole, Rect};
use crate::shadow::ShadowHost;
use crate::uia;

const PAD: f32 = 5.0;
const SEPARATOR_H: f32 = 9.0;
const ICON_W: f32 = 30.0;
const ROW_PAD: f32 = 10.0;
const MIN_W: f32 = 180.0;
const MAX_W: f32 = 420.0;
const WHEEL_STEP: f32 = 60.0;
/// Glide distance of the open/close motion, in DIPs.
const GLIDE_DIP: f32 = 4.0;
/// Open spring: the one [`crate::motion::SurfaceReveal`] runs on, so menus reveal like windows.
const REVEAL: Preset = preset::WINDOW;

/// Open transit from `glide_px` (signed physical px) and transparent to rest on the reveal spring.
fn reveal_transit(rest: (i32, i32), glide_px: f32) -> Transit {
    Transit::new(rest, Pose::new(0.0, glide_px, 0.0), Pose::REST, Curve::Spring(REVEAL))
}

/// Id of [`MenuEntry::info`] rows; never activated.
const INFO_ID: ActionId = ActionId(u32::MAX);

/// One context menu row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    Action {
        id: ActionId,
        label: String,
        shortcut: Option<String>,
        /// Segoe Fluent Icons glyph.
        icon: Option<char>,
        danger: bool,
        disabled: bool,
    },
    Separator,
}

impl MenuEntry {
    /// Plain enabled action.
    pub fn action(id: ActionId, label: impl Into<String>) -> Self {
        Self::Action {
            id,
            label: label.into(),
            shortcut: None,
            icon: None,
            danger: false,
            disabled: false,
        }
    }

    /// Read-only caption: never selectable, drawn in muted (not faded) ink.
    pub fn info(label: impl Into<String>) -> Self {
        Self::Action {
            id: INFO_ID,
            label: label.into(),
            shortcut: None,
            icon: None,
            danger: false,
            disabled: true,
        }
    }

    fn enabled_id(&self) -> Option<ActionId> {
        match self {
            Self::Action { id, disabled: false, .. } => Some(*id),
            _ => None,
        }
    }
}

/// Context menu state; `anchor` and `work_area` are physical virtual-screen pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuState {
    pub open: bool,
    pub anchor: (f32, f32),
    pub selected: Option<usize>,
    pub items: Vec<MenuEntry>,
    pub work_area: Rect,
    pub dpi: u32,
    /// DIPs scrolled when the content is taller than the work area.
    pub scroll: f32,
}

impl Default for MenuState {
    fn default() -> Self {
        Self {
            open: false,
            anchor: (0.0, 0.0),
            selected: None,
            items: Vec::new(),
            work_area: Rect::default(),
            dpi: 96,
            scroll: 0.0,
        }
    }
}

impl MenuState {
    /// Open menu with nothing selected.
    pub fn new(items: Vec<MenuEntry>, anchor: (f32, f32), work_area: Rect, dpi: u32) -> Self {
        Self {
            open: true,
            anchor,
            items,
            work_area,
            dpi,
            ..Self::default()
        }
    }

    /// Select the next enabled action, wrapping past the end.
    pub fn move_next(&mut self) {
        let n = self.items.len();
        let start = self.selected.map_or(0, |i| i + 1);
        self.selected = (0..n).map(|k| (start + k) % n).find(|&i| self.is_enabled(i));
    }

    /// Select the previous enabled action, wrapping past the start.
    pub fn move_prev(&mut self) {
        let n = self.items.len();
        let end = self.selected.unwrap_or(0).min(n);
        // Walks `end - 1, end - 2, ...` modulo `n`.
        self.selected = (1..=n).map(|k| (end + n - k) % n).find(|&i| self.is_enabled(i));
    }

    fn is_enabled(&self, i: usize) -> bool {
        self.items[i].enabled_id().is_some()
    }

    /// Return the selected enabled action and close the menu; no-op otherwise.
    pub fn activate_selected(&mut self) -> Option<ActionId> {
        if !self.open {
            return None;
        }
        let id = self.items.get(self.selected?)?.enabled_id()?;
        self.dismiss();
        Some(id)
    }

    pub fn dismiss(&mut self) {
        self.open = false;
        self.selected = None;
        self.scroll = 0.0;
    }

    /// Menu size in DIPs.
    pub fn size(&self, tokens: &DesignTokens) -> (f32, f32) {
        self.layout(tokens).size
    }

    /// Enabled row under a window-local DIP point.
    pub fn index_at(&self, tokens: &DesignTokens, pt: (f32, f32)) -> Option<usize> {
        let l = self.layout(tokens);
        if !l.viewport.contains(pt) {
            return None;
        }
        let i = l.rows.iter().position(|r| r.contains(pt))?;
        self.is_enabled(i).then_some(i)
    }

    /// Scroll by DIPs, clamped to the content.
    pub fn scroll_by(&mut self, tokens: &DesignTokens, delta: f32) {
        let l = self.layout(tokens);
        self.scroll = (self.scroll + delta).clamp(0.0, l.max_scroll);
    }

    /// Scroll the selected row into the viewport.
    pub fn ensure_selected_visible(&mut self, tokens: &DesignTokens) {
        let l = self.layout(tokens);
        let Some(row) = self.selected.and_then(|i| l.rows.get(i)) else {
            return;
        };
        let delta = if row.y < l.viewport.y {
            row.y - l.viewport.y
        } else {
            (row.bottom() - l.viewport.bottom()).max(0.0)
        };
        self.scroll_by(tokens, delta);
    }

    fn layout(&self, tokens: &DesignTokens) -> MenuLayout {
        let row_h = (tokens.body_size * 2.2).round().max(28.0);
        let scale = scale_of(self.dpi);
        let limit = |px: f32| if px > 0.0 { px / scale } else { f32::INFINITY };

        let has_icons = self
            .items
            .iter()
            .any(|e| matches!(e, MenuEntry::Action { icon: Some(_), .. }));
        let icon_w = if has_icons { ICON_W } else { 0.0 };
        let (mut label_w, mut shortcut_w) = (0f32, 0f32);
        let mut content_h = 0.0;
        for e in &self.items {
            match e {
                MenuEntry::Action { label, shortcut, .. } => {
                    label_w = label_w.max(estimate_text_width(label, tokens.body_size));
                    if let Some(s) = shortcut {
                        shortcut_w = shortcut_w.max(estimate_text_width(s, tokens.small_size) + 8.0);
                    }
                    content_h += row_h;
                }
                MenuEntry::Separator => content_h += SEPARATOR_H,
            }
        }
        shortcut_w = shortcut_w.min(MAX_W * 0.4);
        let gap = if shortcut_w > 0.0 { 20.0 } else { 0.0 };
        let w = (icon_w + label_w + gap + shortcut_w + 2.0 * (ROW_PAD + PAD))
            .clamp(MIN_W, MAX_W)
            .ceil()
            .min(limit(self.work_area.w));
        let h = (content_h + 2.0 * PAD).min(limit(self.work_area.h));
        let viewport = Rect::new(PAD, PAD, (w - 2.0 * PAD).max(0.0), (h - 2.0 * PAD).max(0.0));
        let max_scroll = (content_h - viewport.h).max(0.0);

        let mut y = PAD - self.scroll.clamp(0.0, max_scroll);
        let rows = self
            .items
            .iter()
            .map(|e| {
                let rh = if matches!(e, MenuEntry::Separator) { SEPARATOR_H } else { row_h };
                let r = Rect::new(PAD, y, viewport.w, rh);
                y += rh;
                r
            })
            .collect();
        MenuLayout {
            size: (w, h),
            viewport,
            rows,
            icon_w,
            shortcut_w,
            max_scroll,
        }
    }
}

struct MenuLayout {
    size: (f32, f32),
    viewport: Rect,
    rows: Vec<Rect>,
    icon_w: f32,
    shortcut_w: f32,
    max_scroll: f32,
}

/// Place a popup at `anchor`, flipping left/up at the far edges and always staying inside
/// `work_area` (shrinking if larger). All arguments share one unit.
pub fn place_popup(anchor: (f32, f32), size: (f32, f32), work_area: Rect) -> Rect {
    let flip = |a: f32, len: f32, lo: f32, hi: f32| {
        if a + len > hi && a - len >= lo {
            a - len
        } else {
            a
        }
    };
    let x = flip(anchor.0, size.0, work_area.x, work_area.right());
    let y = flip(anchor.1, size.1, work_area.y, work_area.bottom());
    clamp_into(Rect::new(x, y, size.0, size.1), work_area)
}

/// Build the menu scene; `mouse` is in window-local DIPs. Only enabled rows get hit regions.
pub fn build_menu_scene(tokens: &DesignTokens, state: &MenuState, mouse: Option<(f32, f32)>) -> Canvas<ActionId> {
    let mut c = Canvas::new(tokens.clone(), mouse);
    if !state.open {
        return c;
    }
    let l = state.layout(tokens);
    let border = c.pal.border;
    popup_card(&mut c, Rect::new(0.0, 0.0, l.size.0, l.size.1), border);
    c.begin_clip(l.viewport);
    for (i, (entry, &row)) in state.items.iter().zip(&l.rows).enumerate() {
        match entry {
            MenuEntry::Separator => {
                let y = row.y + (row.h * 0.5).floor() + 0.5;
                c.line((row.x + 6.0, y), (row.right() - 6.0, y), border, 1.0);
            }
            MenuEntry::Action {
                id,
                label,
                shortcut,
                icon,
                danger,
                disabled,
            } => {
                let hot = !disabled && (state.selected == Some(i) || c.hovered(&row));
                let (fg, dim) = if *disabled && *id == INFO_ID {
                    (c.pal.muted, c.pal.muted)
                } else if *disabled {
                    let faded = ThemePalette::with_alpha(c.pal.muted, 0x80);
                    (faded, faded)
                } else if *danger {
                    (c.pal.crit, c.pal.crit)
                } else {
                    (c.pal.text, c.pal.muted)
                };
                if hot {
                    let bg = if *danger {
                        ThemePalette::with_alpha(c.pal.crit, 0x2E)
                    } else {
                        c.pal.pill_hover
                    };
                    c.fill(row.inset(0.0, 1.0), inner_radius(tokens.corner_radius, PAD), bg);
                }
                let mut x = row.x + ROW_PAD;
                if let Some(glyph) = icon {
                    let icon_fg = if hot && !danger { c.pal.accent } else { dim };
                    c.text(
                        Rect::new(x, row.y, 18.0, row.h),
                        glyph.to_string(),
                        FontRole::Icon,
                        icon_fg,
                        Align::Center,
                    );
                }
                x += l.icon_w;
                let mut right = row.right() - ROW_PAD;
                if l.shortcut_w > 0.0 {
                    let sx = right - l.shortcut_w;
                    if let Some(s) = shortcut {
                        c.text(
                            Rect::new(sx, row.y, l.shortcut_w, row.h),
                            s.as_str(),
                            FontRole::Small,
                            dim,
                            Align::Right,
                        );
                    }
                    right = sx - 8.0;
                }
                c.text(
                    Rect::new(x, row.y, (right - x).max(0.0), row.h),
                    label.as_str(),
                    FontRole::Body,
                    fg,
                    Align::Left,
                );
                if !disabled {
                    c.hit(row, *id);
                }
            }
        }
    }
    c.end_clip();
    c
}

/// Result of pumping input into an open menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuOutcome {
    Activated(ActionId),
    Dismissed,
}

/// Win32 popup presenting a [`MenuState`] with a companion shadow.
pub struct ContextMenuHost {
    pub state: MenuState,
    window: OverlayWindow,
    surface: LayeredSurface,
    shadow: ShadowHost,
    mouse: Option<(f32, f32)>,
    pressed: Option<usize>,
    prev_foreground: HWND,
}

impl Default for ContextMenuHost {
    fn default() -> Self {
        Self {
            state: MenuState::default(),
            window: OverlayWindow::new(OverlayKind::Activating),
            surface: LayeredSurface::default(),
            shadow: ShadowHost::default(),
            mouse: None,
            pressed: None,
            prev_foreground: HWND::default(),
        }
    }
}

impl ContextMenuHost {
    pub fn hwnd(&self) -> Option<HWND> {
        self.window.hwnd()
    }

    pub fn is_open(&self) -> bool {
        self.state.open
    }

    /// Post `msg` to `owner` when input is waiting; the owner then calls [`Self::pump`].
    pub fn set_notify(&self, owner: HWND, msg: u32) {
        self.window.set_notify(owner, msg);
    }

    /// Show `state` and take foreground (for keyboard input and click-away dismissal).
    pub fn show(&mut self, gfx: &Gfx, tokens: &DesignTokens, state: MenuState) -> Result<()> {
        self.close(false);
        if state.items.is_empty() {
            return Ok(());
        }
        self.state = state;
        self.state.open = true;
        self.window.ensure_created()?;
        let rest = self.rect(tokens);
        self.window.begin_transit(reveal_transit((rest.left, rest.top), self.glide_px(rest.top)));
        if let Err(e) = self.paint(gfx, tokens) {
            self.surface.reset();
            self.close(false);
            return Err(e);
        }
        self.window.attach_shadow(&self.shadow);
        if let Some(hwnd) = self.window.hwnd() {
            // SAFETY: plain foreground handoff to our own visible window.
            self.window.watch_presses(false);
            unsafe {
                self.prev_foreground = GetForegroundWindow();
                let _ = SetForegroundWindow(hwnd);
            }
        }
        Ok(())
    }

    /// Fade out, handing foreground back if the menu still holds it.
    pub fn dismiss(&mut self) {
        self.close(true);
    }

    /// Signed glide in physical pixels: menus opening downward drop in from above, and vice versa.
    fn glide_px(&self, rest_top: i32) -> f32 {
        let s = scale_of(self.state.dpi);
        if rest_top as f32 + 0.5 >= self.state.anchor.1 {
            -GLIDE_DIP * s
        } else {
            GLIDE_DIP * s
        }
    }

    fn rect(&self, tokens: &DesignTokens) -> windows::Win32::Foundation::RECT {
        let size = self.state.size(tokens);
        to_win_rect(place_popup(self.state.anchor, phys_size(size, self.state.dpi), self.state.work_area))
    }

    fn close(&mut self, animate: bool) {
        self.window.stop_watching();
        let was_open = self.state.open;
        self.state.dismiss();
        self.mouse = None;
        self.pressed = None;
        let prev = std::mem::take(&mut self.prev_foreground);
        if let (false, Some(hwnd)) = (prev.is_invalid(), self.window.hwnd()) {
            // SAFETY: a stale `prev` only makes the call fail.
            unsafe {
                if GetForegroundWindow() == hwnd {
                    let _ = SetForegroundWindow(prev);
                }
            }
        }
        match self.window.hwnd() {
            Some(hwnd) if animate && was_open && self.window.pose().alpha > 0.0 => {
                let (from, rest) = (self.window.pose(), self.window_rest(hwnd));
                let to = Pose::new(0.0, self.glide_px(rest.1) * 0.5, 0.0);
                let curve = Curve::EaseOut(Duration::from_millis(POPUP_MS));
                self.window.begin_transit(Transit::new(rest, from, to, curve).hiding());
                self.window.attach_shadow(&self.shadow);
                if !self.window.transit_active() {
                    self.shadow.hide();
                    self.window.hide();
                    self.surface.reset();
                }
            }
            _ => {
                self.shadow.hide();
                self.window.hide();
                self.surface.reset();
            }
        }
    }

    /// Resting top-left of the visible window (its current position minus the running pose).
    fn window_rest(&self, hwnd: HWND) -> (i32, i32) {
        let mut rc = windows::Win32::Foundation::RECT::default();
        // SAFETY: reads our own window's rect.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rc) };
        let p = self.window.pose();
        let (x, y) = p.at((0, 0));
        (rc.left - x, rc.top - y)
    }

    /// Process queued input, repainting as needed.
    pub fn pump(&mut self, gfx: &Gfx, tokens: &DesignTokens) -> Option<MenuOutcome> {
        let events = self.window.drain();
        if !self.state.open || events.is_empty() {
            return None;
        }
        for ev in events {
            if matches!(ev, OverlayEvent::Dismiss) {
                // A click elsewhere already chose a destination. Do not steal its focus back.
                self.prev_foreground = HWND::default();
                self.close(false);
                return Some(MenuOutcome::Dismissed);
            }
            if let Some(outcome) = self.apply(tokens, ev) {
                self.dismiss();
                return Some(outcome);
            }
        }
        if self.paint(gfx, tokens).is_err() {
            self.surface.reset();
            if self.paint(gfx, tokens).is_err() {
                self.dismiss();
                return Some(MenuOutcome::Dismissed);
            }
        }
        None
    }

    fn hover(&mut self, tokens: &DesignTokens, pt: (f32, f32)) {
        self.mouse = Some(pt);
        self.state.selected = self.state.index_at(tokens, pt);
    }

    fn apply(&mut self, tokens: &DesignTokens, ev: OverlayEvent) -> Option<MenuOutcome> {
        let dpi = self.state.dpi;
        match ev {
            OverlayEvent::MouseMove(x, y) => self.hover(tokens, to_dip((x, y), dpi)),
            OverlayEvent::MouseLeave => {
                self.mouse = None;
                self.state.selected = None;
                self.pressed = None;
            }
            OverlayEvent::LeftDown(x, y) => {
                self.hover(tokens, to_dip((x, y), dpi));
                self.pressed = self.state.selected;
            }
            // Requires a press on the same row, so the click that opened the menu cannot activate it.
            OverlayEvent::LeftUp(x, y) => {
                let pressed = self.pressed.take();
                self.hover(tokens, to_dip((x, y), dpi));
                if pressed.is_some() && pressed == self.state.selected {
                    return self.state.activate_selected().map(MenuOutcome::Activated);
                }
            }
            OverlayEvent::Wheel(delta) => {
                self.state.scroll_by(tokens, -(delta as f32) / 120.0 * WHEEL_STEP);
                if let Some(pt) = self.mouse {
                    self.hover(tokens, pt);
                }
            }
            OverlayEvent::Key(vk) => return self.apply_key(tokens, VIRTUAL_KEY(vk)),
            OverlayEvent::Dismiss => return Some(MenuOutcome::Dismissed),
            OverlayEvent::RightDown(_, _)
            | OverlayEvent::RightUp(_, _)
            | OverlayEvent::Char(_)
            | OverlayEvent::Frame
            | OverlayEvent::TransitDone => {}
        }
        None
    }

    fn apply_key(&mut self, tokens: &DesignTokens, vk: VIRTUAL_KEY) -> Option<MenuOutcome> {
        if vk == VK_ESCAPE || vk == VK_TAB {
            return Some(MenuOutcome::Dismissed);
        }
        if vk == VK_RETURN || vk == VK_SPACE {
            return self.state.activate_selected().map(MenuOutcome::Activated);
        }
        if vk == VK_HOME || vk == VK_END {
            self.state.selected = None;
        }
        if vk == VK_DOWN || vk == VK_HOME {
            self.state.move_next();
        } else if vk == VK_UP || vk == VK_END {
            self.state.move_prev();
        } else {
            return None;
        }
        // Keyboard navigation takes over from a resting pointer, so only one row is highlighted.
        self.mouse = None;
        self.state.ensure_selected_visible(tokens);
        None
    }

    fn paint(&mut self, gfx: &Gfx, tokens: &DesignTokens) -> Result<()> {
        self.window.ensure_created()?;
        let dpi = self.state.dpi;
        let size = self.state.size(tokens);
        let rect = self.rect(tokens);
        let canvas = build_menu_scene(tokens, &self.state, self.mouse);
        present_popup(&mut self.surface, gfx, &self.window, rect, dpi, &canvas)?;
        if let Some(hwnd) = self.window.hwnd() {
            let chosen = self.state.selected.and_then(|i| self.state.items.get(i)).and_then(MenuEntry::enabled_id);
            uia::publish(hwnd, || {
                uia::canvas_tree("Menu", &canvas, ((0, 0), scale_of(dpi)), |id| {
                    let on = chosen == Some(*id);
                    Some(uia::Info { role: uia::Role::MenuItem, selected: on, focused: on, ..Default::default() })
                })
            });
        }
        let radius = card_radius_px(tokens, Rect::new(0.0, 0.0, size.0, size.1), dpi);
        sync_shadow(&mut self.shadow, &self.window, rect, radius, tokens.shadow_strength);
        self.window.show_raised();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;
    use crate::scene::{hit_test, Cmd};

    fn disabled(id: u32) -> MenuEntry {
        MenuEntry::Action {
            id: ActionId(id),
            label: "Disabled".into(),
            shortcut: None,
            icon: None,
            danger: false,
            disabled: true,
        }
    }

    fn sample() -> MenuState {
        MenuState::new(
            vec![
                MenuEntry::Separator,
                MenuEntry::Action {
                    id: ActionId(1),
                    label: "Open".into(),
                    shortcut: Some("Ctrl+O".into()),
                    icon: Some('\u{E8E5}'),
                    danger: false,
                    disabled: false,
                },
                MenuEntry::Separator,
                disabled(2),
                MenuEntry::action(ActionId(3), "Rename"),
                MenuEntry::Separator,
            ],
            (100.0, 100.0),
            Rect::new(0.0, 0.0, 1920.0, 1040.0),
            96,
        )
    }

    fn host(state: MenuState) -> ContextMenuHost {
        ContextMenuHost {
            state,
            ..ContextMenuHost::default()
        }
    }

    #[test]
    fn popup_opens_at_anchor_when_it_fits() {
        let wa = Rect::new(0.0, 0.0, 1920.0, 1040.0);
        assert_eq!(
            place_popup((100.0, 50.0), (200.0, 300.0), wa),
            Rect::new(100.0, 50.0, 200.0, 300.0)
        );
    }

    #[test]
    fn popup_flips_and_stays_inside_at_bottom_right() {
        let wa = Rect::new(0.0, 0.0, 1920.0, 1040.0);
        let r = place_popup((1915.0, 1035.0), (220.0, 300.0), wa);
        assert_eq!(r, Rect::new(1695.0, 735.0, 220.0, 300.0));
        // Anchored inside the taskbar strip, outside the work area.
        assert!(inside(place_popup((1919.0, 1079.0), (220.0, 300.0), wa), wa));
    }

    #[test]
    fn popup_stays_inside_on_negative_monitor_and_when_oversized() {
        let wa = Rect::new(-2560.0, -300.0, 2560.0, 1400.0);
        for anchor in [(-2560.0, -300.0), (-1.0, 1099.0), (-9999.0, 9999.0), (500.0, 500.0)] {
            assert!(inside(place_popup(anchor, (300.0, 400.0), wa), wa));
            assert!(inside(place_popup(anchor, (9000.0, 9000.0), wa), wa));
        }
    }

    #[test]
    fn navigation_skips_separators_and_disabled_and_wraps() {
        let mut m = sample();
        m.move_next();
        assert_eq!(m.selected, Some(1));
        m.move_next();
        assert_eq!(m.selected, Some(4));
        m.move_next();
        assert_eq!(m.selected, Some(1));
        m.move_prev();
        assert_eq!(m.selected, Some(4));
        m.move_prev();
        assert_eq!(m.selected, Some(1));
        m.selected = None;
        m.move_prev();
        assert_eq!(m.selected, Some(4));
    }

    #[test]
    fn navigation_with_nothing_selectable_is_harmless() {
        for items in [vec![], vec![MenuEntry::Separator, disabled(1)]] {
            let mut m = sample();
            m.items = items;
            m.selected = Some(7);
            m.move_next();
            assert_eq!(m.selected, None);
            m.selected = Some(7);
            m.move_prev();
            assert_eq!(m.selected, None);
            assert_eq!(m.activate_selected(), None);
            assert!(m.open);
        }
    }

    #[test]
    fn activate_returns_id_and_closes_but_never_a_disabled_row() {
        let mut m = sample();
        m.selected = Some(3);
        assert_eq!(m.activate_selected(), None);
        m.selected = Some(4);
        assert_eq!(m.activate_selected(), Some(ActionId(3)));
        assert!(!m.open && m.selected.is_none());
        m.selected = Some(4);
        assert_eq!(m.activate_selected(), None, "closed menu must not activate");
    }

    #[test]
    fn scene_is_circle_free_with_hits_only_for_enabled_rows() {
        let t = tokens();
        let mut m = sample();
        m.selected = Some(1);
        let c = build_menu_scene(&t, &m, None);
        assert_circle_free(&c.cmds);
        assert_eq!(
            c.hits.iter().map(|h| h.1).collect::<Vec<_>>(),
            [ActionId(1), ActionId(3)]
        );
        let (r, _) = c.hits[0];
        let center = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        assert_eq!(hit_test(&c.hits, center), Some(ActionId(1)));
        assert_eq!(m.index_at(&t, center), Some(1));
        assert!(c
            .cmds
            .iter()
            .any(|cmd| matches!(cmd, Cmd::Text { text, align: Align::Right, .. } if &**text == "Ctrl+O")));
        assert!(c
            .cmds
            .iter()
            .any(|cmd| matches!(cmd, Cmd::Text { role: FontRole::Icon, .. })));
        m.dismiss();
        assert!(build_menu_scene(&t, &m, None).cmds.is_empty());
    }

    #[test]
    fn info_rows_are_readable_but_inert() {
        let t = tokens();
        let mut m = sample();
        m.items = vec![MenuEntry::info("Firefox"), MenuEntry::action(ActionId(1), "Open")];
        let c = build_menu_scene(&t, &m, Some((20.0, 12.0)));
        assert_eq!(c.hits.len(), 1);
        assert!(c.cmds.iter().any(
            |x| matches!(x, Cmd::Text { text, color, .. } if &**text == "Firefox" && *color == t.palette.muted)
        ));
        m.move_next();
        assert_eq!(m.selected, Some(1));
        m.selected = Some(0);
        assert_eq!(m.activate_selected(), None);
    }

    #[test]
    fn hover_and_selection_add_a_highlight() {
        let t = tokens();
        let mut m = sample();
        let fills = |c: &Canvas<ActionId>| c.cmds.iter().filter(|x| matches!(x, Cmd::FillRect { .. })).count();
        let plain = build_menu_scene(&t, &m, None);
        let r = plain.hits[0].0;
        let hovered = build_menu_scene(&t, &m, Some((r.x + 5.0, r.y + 5.0)));
        assert_eq!(fills(&hovered), fills(&plain) + 1);
        m.selected = Some(4);
        assert_eq!(fills(&build_menu_scene(&t, &m, None)), fills(&plain) + 1);
    }

    #[test]
    fn tall_menu_fits_work_area_and_scrolls_to_selection() {
        let t = tokens();
        let items = (0..60)
            .map(|i| MenuEntry::action(ActionId(i), format!("Item {i}")))
            .collect();
        let mut m = MenuState::new(items, (0.0, 0.0), Rect::new(0.0, 0.0, 800.0, 600.0), 144);
        assert!(phys_size(m.size(&t), m.dpi).1 <= 600.0);
        m.move_prev();
        assert_eq!(m.selected, Some(59));
        m.ensure_selected_visible(&t);
        assert!(build_menu_scene(&t, &m, None).hits.iter().any(|h| h.1 == ActionId(59)));
        m.move_next();
        m.ensure_selected_visible(&t);
        assert_eq!((m.selected, m.scroll), (Some(0), 0.0));
    }

    #[test]
    fn reveal_runs_on_the_surface_reveal_spring() {
        use crate::motion::SurfaceReveal;
        let mut reveal = SurfaceReveal::default();
        reveal.show();
        let mut t = reveal_transit((10, 20), GLIDE_DIP);
        let start = t.pose();
        assert_eq!((start.dy, start.alpha), (GLIDE_DIP, 0.0));
        for _ in 0..6 {
            reveal.step(1.0 / 60.0);
            let (pose, _) = t.advance(1.0 / 60.0);
            assert!((pose.dy - reveal.offset(GLIDE_DIP)).abs() < 1e-4, "rise tracks SurfaceReveal");
            assert!((pose.alpha - reveal.progress()).abs() < 1e-4);
        }
        let mut frames = 0;
        while !t.advance(1.0 / 60.0).1 {
            frames += 1;
            assert!(frames < 120);
        }
        assert_eq!(t.pose(), Pose::REST);
    }

    #[test]
    fn row_highlight_is_instant_under_fast_pointer_moves() {
        let t = tokens();
        let m = sample();
        let rows = build_menu_scene(&t, &m, None).hits;
        let highlight = |pt: (f32, f32)| {
            build_menu_scene(&t, &m, Some(pt))
                .cmds
                .into_iter()
                .filter_map(|k| match k {
                    Cmd::FillRect { rect, color, .. } if color == t.palette.pill_hover => Some(rect),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for (r, _) in rows.iter().chain(rows.iter().rev()) {
            let pt = (r.x + 4.0, r.y + 4.0);
            assert_eq!(highlight(pt), vec![r.inset(0.0, 1.0)], "lands on the hovered row in the same frame");
        }
    }

    #[test]
    fn host_requires_press_and_release_on_same_row() {
        let t = tokens();
        let mut h = host(sample());
        let hits = build_menu_scene(&t, &h.state, None).hits;
        let at = |i: usize| (hits[i].0.x as i32 + 10, hits[i].0.y as i32 + 10);
        let (a, b) = (at(0), at(1));
        assert_eq!(
            h.apply(&t, OverlayEvent::LeftUp(a.0, a.1)),
            None,
            "opening click must not activate"
        );
        h.apply(&t, OverlayEvent::LeftDown(a.0, a.1));
        assert_eq!(h.apply(&t, OverlayEvent::LeftUp(b.0, b.1)), None);
        h.apply(&t, OverlayEvent::LeftDown(b.0, b.1));
        assert_eq!(
            h.apply(&t, OverlayEvent::LeftUp(b.0, b.1)),
            Some(MenuOutcome::Activated(ActionId(3)))
        );
    }

    #[test]
    fn host_keyboard_and_deactivation() {
        let t = tokens();
        let mut h = host(sample());
        assert_eq!(h.apply(&t, OverlayEvent::Key(VK_END.0)), None);
        assert_eq!(
            h.apply(&t, OverlayEvent::Key(VK_RETURN.0)),
            Some(MenuOutcome::Activated(ActionId(3)))
        );
        let mut h = host(sample());
        assert_eq!(
            h.apply(&t, OverlayEvent::Key(VK_ESCAPE.0)),
            Some(MenuOutcome::Dismissed)
        );
        assert_eq!(h.apply(&t, OverlayEvent::Dismiss), Some(MenuOutcome::Dismissed));
    }
}
