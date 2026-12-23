//! Dropdowns, tab strips and reorderable lists.

use aether_types::DesignTokens;

use crate::scene::{inner_radius, mix, Align, Canvas, FontRole, Rect};

use super::{
    alpha, blend_t, centered_text, interact, ring, scaled, with_clip, Button, ButtonStyle, Hit, ScrollArea,
    GLYPH_ADD, GLYPH_CHECK, GLYPH_DOWN, GLYPH_REMOVE, GLYPH_UP,
};

/// Closed select trigger plus its popup list.
#[derive(Debug, Clone, Copy, Default)]
pub struct Dropdown<'a> {
    pub items: &'a [&'a str],
    pub selected: Option<usize>,
    pub placeholder: &'a str,
    pub open: bool,
}

/// Popup placement resolved inside its allowed bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropdownLayout {
    pub panel: Rect,
    /// Item viewport inside the panel padding.
    pub list: Rect,
    pub row_h: f32,
    pub content_h: f32,
    /// Whether the panel was flipped above the trigger.
    pub above: bool,
}

impl Dropdown<'_> {
    const MAX_ROWS: f32 = 8.0;

    /// Draw the closed pill trigger.
    pub fn draw_trigger<A>(&self, c: &mut Canvas<A>, rect: Rect, action: Option<A>) -> Hit {
        let enabled = action.is_some();
        let hit = interact(c, rect, action);
        let p = c.pal;
        let t = blend_t(None, enabled && (self.open || hit.hovered));
        if self.open && enabled {
            let radius = c.tokens.pill_radius;
            ring(c, rect, radius, p.accent, 0.6);
        }
        c.pill(rect, t, p.accent);
        let chevron_w = scaled(&c.tokens, 28.0).min(rect.w);
        let pad = scaled(&c.tokens, 10.0);
        let label = Rect::new(rect.x + pad, rect.y, (rect.w - pad - chevron_w).max(0.0), rect.h);
        let current = self.selected.and_then(|i| self.items.get(i)).copied();
        let ink = match current {
            Some(_) if enabled => p.text,
            _ => alpha(p.muted, if enabled { 0xFF } else { 0x80 }),
        };
        c.text(label, current.unwrap_or(self.placeholder), FontRole::Body, ink, Align::Left);
        let glyph = if self.open { GLYPH_UP } else { GLYPH_DOWN };
        let chevron = Rect::new(rect.right() - chevron_w, rect.y, chevron_w, rect.h);
        centered_text(c, chevron, glyph, FontRole::Icon, mix(p.muted, p.text, t));
        hit
    }

    /// Place the popup below `trigger`, flipping above when that side has more usable room. The
    /// panel never leaves `bounds`.
    pub fn popup_layout(&self, tokens: &DesignTokens, trigger: Rect, bounds: Rect) -> DropdownLayout {
        let row_h = scaled(tokens, 30.0);
        let pad = scaled(tokens, 4.0);
        let gap = scaled(tokens, 4.0);
        let content_h = self.items.len() as f32 * row_h;
        let want = content_h.min(Self::MAX_ROWS * row_h) + 2.0 * pad;
        let below = (bounds.bottom() - trigger.bottom() - gap).max(0.0);
        let over = (trigger.y - gap - bounds.y).max(0.0);
        let above = want > below && over > below;
        let h = want.min(if above { over } else { below }).min(bounds.h.max(0.0));
        let w = trigger.w.min(bounds.w).max(0.0);
        let y = if above { trigger.y - gap - h } else { trigger.bottom() + gap };
        let panel = Rect::new(
            trigger.x.min(bounds.right() - w).max(bounds.x),
            y.min(bounds.bottom() - h).max(bounds.y),
            w,
            h,
        );
        DropdownLayout {
            panel,
            list: panel.inset(pad, pad),
            row_h,
            content_h,
            above,
        }
    }

    /// Draw the popup. Call after all other content so it layers on top. `dismiss` is registered
    /// across `bounds` beneath the items, blocking clicks to whatever the popup covers.
    pub fn draw_popup<A>(
        &self,
        c: &mut Canvas<A>,
        trigger: Rect,
        bounds: Rect,
        scroll: f32,
        dismiss: A,
        item_action: impl Fn(usize) -> A,
    ) -> DropdownLayout {
        let l = self.popup_layout(&c.tokens, trigger, bounds);
        interact(c, bounds, Some(dismiss));
        let p = c.pal;
        let radius = c.tokens.corner_radius;
        let surface = c.tokens.surface_hi;
        c.fill(l.panel, radius, alpha(p.panel_bg, 0xFF));
        c.fill(l.panel, radius, surface);
        c.stroke(l.panel, radius, p.border, 1.0);
        let pad = scaled(&c.tokens, 8.0);
        let check_w = scaled(&c.tokens, 22.0);
        ScrollArea::new(l.list, l.content_h, scroll).draw(c, None, |c, content| {
            for (i, item) in self.items.iter().enumerate() {
                let row = Rect::new(content.x, content.y + i as f32 * l.row_h, content.w, l.row_h);
                if l.list.intersect(&row).is_none() {
                    continue;
                }
                let hit = interact(c, row, Some(item_action(i)));
                let selected = self.selected == Some(i);
                let r = inner_radius(radius, l.list.x - l.panel.x);
                if hit.hovered {
                    c.fill(row.inset(0.0, 1.0), r, p.pill_hover);
                } else if selected {
                    c.fill(row.inset(0.0, 1.0), r, alpha(p.accent, 0x24));
                }
                let check = Rect::new(row.right() - check_w - pad, row.y, check_w, row.h);
                let text = Rect::new(row.x + pad, row.y, (check.x - row.x - pad).max(0.0), row.h);
                c.text(text, *item, FontRole::Body, p.text, Align::Left);
                if selected {
                    centered_text(c, check, GLYPH_CHECK, FontRole::Icon, p.accent);
                }
            }
        });
        l
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TabStripMode {
    LeftRail,
    #[default]
    Horizontal,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TabItem<'a> {
    pub label: &'a str,
    pub icon: Option<&'a str>,
}

/// Tab strip with an active indicator bar.
#[derive(Debug, Clone, Copy, Default)]
pub struct Tabs<'a> {
    pub items: &'a [TabItem<'a>],
    pub selected: usize,
    pub mode: TabStripMode,
}

impl Tabs<'_> {
    /// Rect of tab `i` within `rect`.
    pub fn tab_rect(&self, tokens: &DesignTokens, rect: Rect, i: usize) -> Rect {
        let gap = scaled(tokens, 2.0);
        match self.mode {
            TabStripMode::LeftRail => {
                // A tall navigation rail may allocate more breathing room.
                // Keep the compact target as the minimum on short screens.
                let available = (rect.h + gap) / self.items.len().max(1) as f32 - gap;
                let h = available.clamp(scaled(tokens, 34.0), scaled(tokens, 42.0));
                Rect::new(rect.x, rect.y + i as f32 * (h + gap), rect.w, h)
            }
            TabStripMode::Horizontal => {
                let n = self.items.len().max(1) as f32;
                let w = ((rect.w - gap * (n - 1.0)) / n).clamp(0.0, scaled(tokens, 150.0));
                Rect::new(rect.x + i as f32 * (w + gap), rect.y, w, rect.h)
            }
        }
    }

    /// Active indicator bar for a tab rect.
    pub fn indicator_rect(&self, tokens: &DesignTokens, tab: Rect) -> Rect {
        let thick = scaled(tokens, 3.0);
        match self.mode {
            TabStripMode::LeftRail => Rect::new(tab.x, tab.y + tab.h * 0.25, thick, tab.h * 0.5),
            TabStripMode::Horizontal => {
                Rect::new(tab.x + tab.w * 0.2, tab.bottom() - thick, tab.w * 0.6, thick)
            }
        }
    }

    /// Draw the strip and return the hovered tab, if any.
    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect, action: impl Fn(usize) -> A) -> Option<usize> {
        self.draw_with_highlight(c, rect, None, action)
    }

    /// Like [`Self::draw`], with the selection wash and indicator at `highlight` (a
    /// [`super::Glide`] springing between tab rects) instead of snapping to the selected tab.
    pub fn draw_with_highlight<A>(
        &self,
        c: &mut Canvas<A>,
        rect: Rect,
        highlight: Option<Rect>,
        action: impl Fn(usize) -> A,
    ) -> Option<usize> {
        let mut hovered = None;
        let gliding = highlight.filter(|r| r.w > 0.0 && r.h > 0.0 && self.selected < self.items.len());
        with_clip(c, rect, |c| {
            let p = c.pal;
            let selected_fill = if c.tokens.theme == aether_types::ThemeName::Hearth {
                c.tokens.selected_bg
            } else { alpha(p.accent, 0x1E) };
            if let Some(g) = gliding {
                let radius = c.tokens.pill_radius;
                c.fill(g, radius, selected_fill);
                let bar = self.indicator_rect(&c.tokens, g);
                c.fill(bar, 2.0, p.accent);
            }
            for (i, item) in self.items.iter().enumerate() {
                let tab = self.tab_rect(&c.tokens, rect, i);
                let hit = interact(c, tab, Some(action(i)));
                let active = i == self.selected;
                if hit.hovered {
                    hovered = Some(i);
                }
                let radius = c.tokens.pill_radius;
                if active && gliding.is_none() {
                    c.fill(tab, radius, selected_fill);
                } else if hit.hovered && !active {
                    c.fill(tab, radius, p.pill_hover);
                }
                let ink = if active || hit.hovered { p.text } else { p.muted };
                let icon_ink = if active { p.accent } else { ink };
                // Selection is the wash + indicator; the weight never shifts.
                let role = FontRole::Body;
                let mut body = tab.inset(scaled(&c.tokens, 10.0).min(tab.w * 0.2), 0.0);
                match item.icon {
                    Some(icon) if item.label.is_empty() => centered_text(c, tab, icon, FontRole::Icon, icon_ink),
                    Some(icon) => {
                        let w = (c.tokens.body_size * 1.75).min(body.w);
                        c.text(Rect { w, ..body }, icon, FontRole::Icon, icon_ink, Align::Left);
                        body.x += w;
                        body.w -= w;
                        c.text(body, item.label, role, ink, Align::Left);
                    }
                    None => {
                        let align = match self.mode {
                            TabStripMode::LeftRail => Align::Left,
                            TabStripMode::Horizontal => Align::Center,
                        };
                        c.text(body, item.label, role, ink, align);
                    }
                }
                if active && gliding.is_none() {
                    let bar = self.indicator_rect(&c.tokens, tab);
                    c.fill(bar, 2.0, p.accent);
                }
            }
        });
        hovered
    }
}

/// Typed edit emitted by [`EditableList`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListAction {
    Select(usize),
    MoveUp(usize),
    MoveDown(usize),
    Remove(usize),
    Add,
}

impl ListAction {
    /// Apply a reorder/remove to `items`, returning whether it changed. `Select` and `Add` need
    /// caller context and, like out-of-range indices, leave the list untouched.
    pub fn apply<T>(self, items: &mut Vec<T>) -> bool {
        match self {
            Self::MoveUp(i) if i > 0 && i < items.len() => items.swap(i - 1, i),
            Self::MoveDown(i) if i < items.len().saturating_sub(1) => items.swap(i, i + 1),
            Self::Remove(i) if i < items.len() => {
                items.remove(i);
            }
            _ => return false,
        }
        true
    }
}

/// One settings-style list row: leading 20 DIP icon, Body title, optional Small muted detail line,
/// optional right muted value and trailing control slot, inset hairline separator.
///
/// 44 DIP tall, 54 DIP with a detail line. The title never switches weight on selection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListRow<'a> {
    pub label: &'a str,
    /// Second line; empty for a single-line row.
    pub detail: &'a str,
    pub icon: Option<&'a str>,
}

/// Per-draw state for [`ListRow::draw`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ListRowStyle<'a> {
    /// Right-aligned muted value, e.g. "On" or "48 kHz".
    pub value: Option<&'a str>,
    /// Width reserved at the right for a caller-drawn control (toggle, chevron); `0` = none.
    pub trailing_w: f32,
    pub selected: bool,
    /// Inset hairline under the row; off for the last row of a group.
    pub separator: bool,
    /// Animated hover progress; `None` follows the pointer.
    pub glow: Option<f32>,
}

/// Result of [`ListRow::draw`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ListRowOutput {
    pub hit: Hit,
    /// Slot for the trailing control, vertically centred; empty when `trailing_w == 0`.
    pub trailing: Rect,
}

impl ListRow<'_> {
    /// Leading icon box side in DIPs before UI scale.
    pub const ICON_DIP: f32 = 20.0;

    /// Row height: 44 DIP, or 54 DIP with a detail line.
    pub fn height(&self, tokens: &DesignTokens) -> f32 {
        scaled(tokens, if self.detail.is_empty() { 44.0 } else { 54.0 })
    }

    /// X where the title (and the separator) start.
    pub fn text_x(&self, tokens: &DesignTokens, rect: Rect) -> f32 {
        let pad = scaled(tokens, 12.0);
        match self.icon {
            Some(_) => rect.x + pad + scaled(tokens, Self::ICON_DIP) + pad,
            None => rect.x + pad,
        }
    }

    /// Draws the row into `rect` (use [`Self::height`]) and registers `action` across it.
    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect, style: ListRowStyle<'_>, action: Option<A>) -> ListRowOutput {
        let enabled = action.is_some();
        let hit = interact(c, rect, action);
        let p = c.pal;
        let hover = if enabled { blend_t(style.glow, hit.hovered) } else { 0.0 };
        let radius = inner_radius(scaled(&c.tokens, 12.0), scaled(&c.tokens, 4.0));
        if style.selected {
            c.fill(rect, radius, alpha(p.accent, 0x1E));
        } else if hover > 0.0 {
            let a = ((p.pill_hover & 0xFF) as f32 * hover).round() as u8;
            c.fill(rect, radius, alpha(p.pill_hover, a));
        }
        let pad = scaled(&c.tokens, 12.0);
        if let Some(icon) = self.icon {
            let side = scaled(&c.tokens, Self::ICON_DIP);
            let r = Rect::new(rect.x + pad, rect.y + (rect.h - side) * 0.5, side, side);
            centered_text(c, r, icon, FontRole::Icon, mix(p.muted, p.text, hover.max(f32::from(u8::from(style.selected)))));
        }
        let mut right = rect.right() - pad;
        let trailing = if style.trailing_w > 0.0 {
            let w = style.trailing_w.min((right - rect.x).max(0.0));
            right -= w;
            let t = Rect::new(right, rect.y, w, rect.h);
            right -= pad;
            t
        } else {
            Rect::new(right, rect.y, 0.0, rect.h)
        };
        let x = self.text_x(&c.tokens, rect);
        if let Some(value) = style.value {
            let est = value.chars().count() as f32 * c.tokens.body_size * 0.56 + scaled(&c.tokens, 4.0);
            let w = est.min(((right - x) * 0.45).max(0.0));
            c.text(Rect::new(right - w, rect.y, w, rect.h), value, FontRole::Body, p.muted, Align::Right);
            right -= w + pad;
        }
        let w = (right - x).max(0.0);
        if self.detail.is_empty() {
            c.text(Rect::new(x, rect.y, w, rect.h), self.label, FontRole::Body, p.text, Align::Left);
        } else {
            let line = (c.tokens.body_size * 1.35).round();
            let small = (c.tokens.small_size * 1.35).round();
            let top = rect.y + ((rect.h - line - small) * 0.5).max(0.0);
            c.text(Rect::new(x, top, w, line), self.label, FontRole::Body, p.text, Align::Left);
            c.text(Rect::new(x, top + line, w, small), self.detail, FontRole::Small, p.muted, Align::Left);
        }
        if style.separator {
            let y = rect.bottom() - 0.5;
            c.line((x, y), (rect.right(), y), alpha(p.border, 0x80), 1.0);
        }
        ListRowOutput { hit, trailing }
    }
}

/// Reorderable row list with a trailing Add row.
#[derive(Debug, Clone, Copy, Default)]
pub struct EditableList<'a> {
    pub rows: &'a [ListRow<'a>],
    pub selected: Option<usize>,
    /// Add-row caption; `None` hides the row.
    pub add_label: Option<&'a str>,
}

/// Resolved geometry of one [`EditableList`] row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowLayout {
    pub row: Rect,
    pub body: Rect,
    pub up: Rect,
    pub down: Rect,
    pub remove: Rect,
}

impl EditableList<'_> {
    fn metrics(tokens: &DesignTokens) -> (f32, f32) {
        (scaled(tokens, 36.0), scaled(tokens, 4.0))
    }

    /// Total height including the Add row.
    pub fn height(&self, tokens: &DesignTokens) -> f32 {
        let (h, gap) = Self::metrics(tokens);
        let n = (self.rows.len() + usize::from(self.add_label.is_some())) as f32;
        (n * (h + gap) - gap).max(0.0)
    }

    /// Geometry of row `i`, laid out from the top of `rect`.
    pub fn row_layout(&self, tokens: &DesignTokens, rect: Rect, i: usize) -> RowLayout {
        let (h, gap) = Self::metrics(tokens);
        let row = Rect::new(rect.x, rect.y + i as f32 * (h + gap), rect.w.max(0.0), h);
        let side = scaled(tokens, 26.0).min(row.w / 4.0);
        let pad = scaled(tokens, 4.0).min(row.w / 16.0);
        let x = |slot: f32| row.right() - pad - side * slot;
        let y = row.y + (row.h - side) * 0.5;
        RowLayout {
            row,
            body: Rect::new(row.x, row.y, (x(3.0) - row.x).max(0.0), row.h),
            up: Rect::new(x(3.0), y, side, side),
            down: Rect::new(x(2.0), y, side, side),
            remove: Rect::new(x(1.0), y, side, side),
        }
    }

    /// Rect of the Add row, which sits where the next row would be.
    pub fn add_rect(&self, tokens: &DesignTokens, rect: Rect) -> Option<Rect> {
        self.add_label?;
        Some(self.row_layout(tokens, rect, self.rows.len()).row)
    }

    /// Draw all rows; `map` converts each [`ListAction`] into the surface's action type. Up on the
    /// first row and Down on the last are shown disabled and emit nothing.
    pub fn draw<A>(&self, c: &mut Canvas<A>, rect: Rect, map: impl Fn(ListAction) -> A) {
        let p = c.pal;
        let pad = scaled(&c.tokens, 10.0);
        for (i, item) in self.rows.iter().enumerate() {
            let l = self.row_layout(&c.tokens, rect, i);
            // The row itself is the hit target so gaps around the buttons still select it.
            let hit = interact(c, l.row, Some(map(ListAction::Select(i))));
            let selected = self.selected == Some(i);
            // Borderless level-1 rows: a fill step on hover, an accent wash when selected.
            let radius = c.tokens.pill_radius;
            let fill = if selected { alpha(p.accent, 0x1E) } else { mix(p.pill_bg, p.pill_hover, blend_t(None, hit.hovered)) };
            c.fill(l.row, radius, fill);

            let mut x = l.body.x + pad;
            if let Some(icon) = item.icon {
                let w = c.tokens.body_size * 1.5;
                centered_text(c, Rect::new(x, l.row.y, w, l.row.h), icon, FontRole::Icon, p.muted);
                x += w + pad * 0.5;
            }
            let mut text = Rect::new(x, l.row.y, (l.body.right() - x).max(0.0), l.row.h);
            if !item.detail.is_empty() {
                let w = text.w * 0.4;
                let detail = Rect::new(text.right() - w, text.y, (w - pad).max(0.0), text.h);
                c.text(detail, item.detail, FontRole::Small, p.muted, Align::Right);
                text.w -= w;
            }
            c.text(text, item.label, FontRole::Body, p.text, Align::Left);

            let ghost = |glyph| Button::new("", ButtonStyle::Ghost).icon(glyph);
            let up = (i > 0).then(|| map(ListAction::MoveUp(i)));
            let down = (i + 1 < self.rows.len()).then(|| map(ListAction::MoveDown(i)));
            ghost(GLYPH_UP).draw(c, l.up, up);
            ghost(GLYPH_DOWN).draw(c, l.down, down);
            ghost(GLYPH_REMOVE).draw(c, l.remove, Some(map(ListAction::Remove(i))));
        }
        if let (Some(label), Some(add)) = (self.add_label, self.add_rect(&c.tokens, rect)) {
            Button::new(label, ButtonStyle::Secondary)
                .icon(GLYPH_ADD)
                .draw(c, add, Some(map(ListAction::Add)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_util::*;
    use super::*;
    use crate::scene::hit_test;

    fn center(r: Rect) -> (f32, f32) {
        (r.x + r.w * 0.5, r.y + r.h * 0.5)
    }

    fn assert_inside(outer: Rect, inner: Rect) {
        const E: f32 = 1e-2;
        assert!(
            inner.x >= outer.x - E
                && inner.y >= outer.y - E
                && inner.right() <= outer.right() + E
                && inner.bottom() <= outer.bottom() + E,
            "{inner:?} escapes {outer:?}"
        );
    }

    #[test]
    fn editable_list_emits_row_actions() {
        let rows = [ListRow { label: "One", detail: "x", icon: Some("\u{E713}") }; 3];
        let list = EditableList { rows: &rows, selected: Some(1), add_label: Some("Add item") };
        let rect = Rect::new(10.0, 10.0, 320.0, 300.0);
        let mut c = canvas(None);
        list.draw(&mut c, rect, |a| a);
        let at = |r: Rect| hit_test(&c.hits, center(r));
        let l: Vec<_> = (0..3).map(|i| list.row_layout(&c.tokens, rect, i)).collect();

        assert_eq!(at(l[1].up), Some(ListAction::MoveUp(1)));
        assert_eq!(at(l[1].down), Some(ListAction::MoveDown(1)));
        assert_eq!(at(l[1].remove), Some(ListAction::Remove(1)));
        assert_eq!(at(l[1].body), Some(ListAction::Select(1)));
        // Boundary moves are disabled and fall through to row selection.
        assert_eq!(at(l[0].up), Some(ListAction::Select(0)));
        assert_eq!(at(l[2].down), Some(ListAction::Select(2)));
        let add = list.add_rect(&c.tokens, rect).unwrap();
        assert_eq!(at(add), Some(ListAction::Add));
        assert!((rect.y + list.height(&c.tokens) - add.bottom()).abs() < 1e-2);
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn list_row_is_crisp_borderless_and_never_bolds() {
        use crate::scene::Cmd;
        let mut c = canvas::<u32>(None);
        let row = ListRow { label: "Output", detail: "", icon: Some("\u{E767}") };
        let two = ListRow { detail: "Speakers", ..row };
        assert_eq!((row.height(&c.tokens), two.height(&c.tokens)), (44.0, 54.0));
        let rect = Rect::new(0.0, 0.0, 320.0, row.height(&c.tokens));
        let style = ListRowStyle { value: Some("48 kHz"), trailing_w: 38.0, selected: true, separator: true, glow: None };
        let out = row.draw(&mut c, rect, style, Some(1));
        assert_eq!(c.hits.len(), 1);
        assert!(out.trailing.w == 38.0 && out.trailing.right() <= rect.right() - 11.9);
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::StrokeRect { .. } | Cmd::Text { role: FontRole::BodyBold, .. })));
        let (border, muted) = (c.pal.border, c.pal.muted);
        let x = row.text_x(&c.tokens, rect);
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Line { a, color, width, .. }
            if a.0 == x && *color == alpha(border, 0x80) && *width == 1.0)), "inset hairline");
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Text { text, color, .. } if &**text == "48 kHz" && *color == muted)));
        let mut c = canvas::<u32>(None);
        two.draw(&mut c, Rect { h: 54.0, ..rect }, ListRowStyle::default(), None);
        assert!(c.hits.is_empty());
        assert!(c.cmds.iter().any(|k| matches!(k, Cmd::Text { text, role: FontRole::Small, .. } if &**text == "Speakers")));
        assert!(!c.cmds.iter().any(|k| matches!(k, Cmd::Line { .. } | Cmd::FillRect { .. })), "resting row draws no chrome");
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn empty_editable_list_still_offers_add() {
        let list = EditableList { add_label: Some("Add"), ..Default::default() };
        let mut c = canvas(None);
        list.draw(&mut c, Rect::new(0.0, 0.0, 200.0, 100.0), |a| a);
        assert_eq!(c.hits.len(), 1);
        assert_eq!(c.hits[0].1, ListAction::Add);
        assert_eq!(EditableList::default().height(&c.tokens), 0.0);
    }

    #[test]
    fn list_actions_apply_safely() {
        let mut v = vec![1, 2, 3];
        assert!(ListAction::MoveUp(2).apply(&mut v));
        assert_eq!(v, [1, 3, 2]);
        assert!(ListAction::MoveDown(0).apply(&mut v));
        assert_eq!(v, [3, 1, 2]);
        assert!(ListAction::Remove(1).apply(&mut v));
        assert_eq!(v, [3, 2]);
        for a in [
            ListAction::MoveUp(0),
            ListAction::MoveUp(9),
            ListAction::MoveDown(1),
            ListAction::MoveDown(usize::MAX),
            ListAction::Remove(2),
            ListAction::Add,
            ListAction::Select(0),
        ] {
            assert!(!a.apply(&mut v));
        }
        assert_eq!(v, [3, 2]);
        assert!(!ListAction::MoveDown(0).apply(&mut Vec::<u8>::new()));
    }

    #[test]
    fn dropdown_popup_stays_in_bounds() {
        let items = ["a"; 20];
        let d = Dropdown { items: &items, ..Default::default() };
        let c = canvas::<u32>(None);
        let bounds = Rect::new(0.0, 0.0, 300.0, 300.0);
        let triggers = [
            (Rect::new(10.0, 10.0, 120.0, 30.0), false),
            (Rect::new(250.0, 260.0, 120.0, 30.0), true),
            (Rect::new(-20.0, 100.0, 500.0, 30.0), false),
            (Rect::new(0.0, 400.0, 50.0, 30.0), true),
        ];
        for (trigger, above) in triggers {
            let l = d.popup_layout(&c.tokens, trigger, bounds);
            assert_eq!(l.above, above);
            assert_inside(bounds, l.panel);
            assert_inside(l.panel, l.list);
            assert!(trigger.intersect(&l.panel).is_none());
        }
    }

    #[test]
    fn dropdown_popup_hits_respect_scroll_and_dismiss() {
        let items = ["a"; 20];
        let d = Dropdown { items: &items, selected: Some(3), placeholder: "", open: true };
        let mut c = canvas(None);
        let bounds = Rect::new(0.0, 0.0, 300.0, 400.0);
        let trigger = Rect::new(10.0, 10.0, 120.0, 30.0);
        assert!(d.draw_trigger(&mut c, trigger, Some(500)).clicked((20.0, 20.0)));
        let row_h = d.popup_layout(&c.tokens, trigger, bounds).row_h;
        let l = d.draw_popup(&mut c, trigger, bounds, row_h * 3.0, 999usize, |i| i);
        assert_eq!(hit_test(&c.hits, (l.list.x + 5.0, l.list.y + 5.0)), Some(3));
        assert_eq!(hit_test(&c.hits, (290.0, 390.0)), Some(999));
        assert_eq!(hit_test(&c.hits, (l.panel.x + 5.0, l.panel.bottom() + 5.0)), Some(999));
        assert_eq!(hit_test(&c.hits, (20.0, 20.0)), Some(999));
        assert_clips_balanced(&c.cmds);
        assert_no_circles(&c.cmds);
    }

    #[test]
    fn tabs_hit_and_hover_in_both_modes() {
        let items = [
            TabItem { label: "General", icon: Some("\u{E713}") },
            TabItem { label: "Audio", icon: None },
            TabItem { label: "", icon: Some("\u{E767}") },
        ];
        for (mode, h) in [(TabStripMode::LeftRail, 300.0), (TabStripMode::Horizontal, 36.0)] {
            let tabs = Tabs { items: &items, selected: 0, mode };
            let rect = Rect::new(0.0, 0.0, 240.0, h);
            let probe = canvas::<usize>(None);
            let second = tabs.tab_rect(&probe.tokens, rect, 1);
            let mut c = canvas(Some(center(second)));
            assert_eq!(tabs.draw(&mut c, rect, |i| i), Some(1));
            for i in 0..3 {
                let r = tabs.tab_rect(&c.tokens, rect, i);
                assert_eq!(hit_test(&c.hits, center(r)), Some(i));
                assert_inside(rect, r);
                assert_inside(r, tabs.indicator_rect(&c.tokens, r));
            }
            assert_clips_balanced(&c.cmds);
            assert_no_circles(&c.cmds);
        }
    }

    #[test]
    fn tab_highlight_glides_between_tabs() {
        use crate::scene::Cmd;
        use crate::widgets::Glide;
        let items = [TabItem { label: "A", icon: None }, TabItem { label: "B", icon: None }];
        let tabs = Tabs { items: &items, selected: 1, mode: TabStripMode::LeftRail };
        let rect = Rect::new(0.0, 0.0, 200.0, 200.0);
        let probe = canvas::<usize>(None);
        let (a, b) = (tabs.tab_rect(&probe.tokens, rect, 0), tabs.tab_rect(&probe.tokens, rect, 1));
        let mut g = Glide::default();
        g.to(a, true);
        g.to(b, true);
        g.step(1.0 / 60.0);
        let mid = g.rect().unwrap();
        let mut c = canvas::<usize>(None);
        tabs.draw_with_highlight(&mut c, rect, Some(mid), |i| i);
        let washes: Vec<Rect> = c
            .cmds
            .iter()
            .filter_map(|k| match k {
                Cmd::FillRect { rect: r, .. } if r.w == a.w => Some(*r),
                _ => None,
            })
            .collect();
        assert_eq!(washes, vec![mid], "one wash, at the glide position");
        assert_clips_balanced(&c.cmds);
        assert_no_circles(&c.cmds);
    }
}
