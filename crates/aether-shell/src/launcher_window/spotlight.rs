//! Ranked search results (`LauncherMode::Spotlight`, and any typed query in `Apps`): an optional
//! Answer Card, then rows grouped under sentence-case section headers.
//!
//! - Groups are ordered by their best-ranked row; rows keep their rank inside a group, so the
//!   linear selection index walks exactly what is drawn ([`grouped`]).
//! - No per-row category column and no bold-on-selection: selection is a fill only.

use aether_launcher::{parse_mode, web_mode, QueryMode};
use aether_types::{Config, LauncherCategory, LauncherItem};

use super::{
    action_glyph, display_subtitle, hover_fill, icon_path, icon_slot, row_radius, LaunchHit, LauncherView, Rect,
    ROW_H, ROW_ICON, ROW_TEXT_X,
};
use crate::scene::{Align, Canvas, Font};

/// Section header height above each group, in DIPs.
pub const HEADER_H: f32 = 28.0;

/// Section of the results list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    Applications,
    Commands,
    Files,
    Clipboard,
    Settings,
}

impl Group {
    /// Sentence-case header.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Applications => "Applications",
            Self::Commands => "Commands",
            Self::Files => "Files",
            Self::Clipboard => "Clipboard",
            Self::Settings => "System settings",
        }
    }
}

pub fn group_of(category: LauncherCategory) -> Group {
    use LauncherCategory as C;
    match category {
        C::App | C::Game => Group::Applications,
        C::File | C::Folder => Group::Files,
        C::Clipboard => Group::Clipboard,
        C::Settings => Group::Settings,
        _ => Group::Commands,
    }
}

/// `items` reordered group by group (groups by first appearance, rank kept inside a group). With
/// an Answer Card, `items[0]` stays first and outside every group.
pub fn grouped(items: Vec<LauncherItem>, has_answer: bool) -> Vec<LauncherItem> {
    let base = usize::from(has_answer && !items.is_empty());
    let mut it = items.into_iter();
    let mut out: Vec<LauncherItem> = it.by_ref().take(base).collect();
    let rest: Vec<LauncherItem> = it.collect();
    let mut order: Vec<Group> = Vec::new();
    for item in &rest {
        let g = group_of(item.category);
        if !order.contains(&g) {
            order.push(g);
        }
    }
    let mut rest: Vec<Option<LauncherItem>> = rest.into_iter().map(Some).collect();
    for g in order {
        for slot in rest.iter_mut() {
            if slot.as_ref().is_some_and(|i| group_of(i.category) == g) {
                out.extend(slot.take());
            }
        }
    }
    out
}

/// One line of the results list, in content space (y from the list top).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Slot {
    Header(Group),
    Row(usize),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResultsLayout {
    pub slots: Vec<(f32, Slot)>,
    pub height: f32,
}

impl ResultsLayout {
    /// Content-space top of row `idx`.
    pub fn row_top(&self, idx: usize) -> Option<f32> {
        self.slots.iter().find(|(_, s)| *s == Slot::Row(idx)).map(|(y, _)| *y)
    }
}

/// Headers and rows of `items[base..]` (already [`grouped`]).
pub fn layout(items: &[LauncherItem], base: usize) -> ResultsLayout {
    let mut slots = Vec::new();
    let mut y = 0.0;
    let mut current = None;
    for (idx, item) in items.iter().enumerate().skip(base) {
        let g = group_of(item.category);
        if current != Some(g) {
            slots.push((y, Slot::Header(g)));
            y += HEADER_H;
            current = Some(g);
        }
        slots.push((y, Slot::Row(idx)));
        y += ROW_H;
    }
    ResultsLayout { slots, height: y }
}

/// The single chip next to the query: a prefix mode, else a currency / translation trigger.
/// Always sentence case.
pub fn mode_chip(query: &str, clip_mode: bool, cfg: &Config) -> Option<String> {
    let mode = if clip_mode { QueryMode::Clipboard } else { parse_mode(query) };
    mode.label().map(str::to_string).or_else(|| web_mode(query, cfg).map(|cat| cat.label().to_string()))
}

/// Draws the rows of `layout` inside `list`, scrolled by `scroll`; one hit per visible row.
pub(super) fn draw_list(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, list: Rect, layout: &ResultsLayout) {
    let pal = c.pal;
    c.begin_clip(list);
    if let Some(pill) = v.pill {
        c.fill(pill, row_radius(v.tokens).min(0.4 * pill.h), pal.pill_hover);
        // Follows the gliding selection, distinct from the pointer hover wash.
        c.fill(Rect::new(pill.x, pill.y + 12.0, 3.0, pill.h - 24.0), 1.0, pal.accent);
    }
    for (y, slot) in &layout.slots {
        let top = list.y + y - v.scroll;
        let h = if matches!(slot, Slot::Header(_)) { HEADER_H } else { ROW_H };
        if top + h < list.y || top > list.bottom() {
            continue;
        }
        match *slot {
            Slot::Header(g) => {
                let r = Rect::new(list.x + 12.0, top + 8.0, list.w - 24.0, HEADER_H - 8.0);
                c.text(r, g.label(), Font::Small, pal.muted, Align::Left);
            }
            Slot::Row(idx) => {
                let Some(item) = v.items.get(idx) else { continue };
                let r = Rect::new(list.x, top, list.w, ROW_H);
                draw_row(c, v, r, item, idx == v.selected);
                c.hit(r, LaunchHit::Row(idx));
            }
        }
    }
    c.end_clip();
}

/// Icon, title and a muted subtitle. The weight never changes with selection.
fn draw_row(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>, r: Rect, item: &LauncherItem, selected: bool) {
    let pal = c.pal;
    if !selected && c.hovered(&r) {
        let fill = hover_fill(&pal);
        c.fill(r, row_radius(v.tokens).min(0.4 * r.h), fill);
    }
    let icon_r = Rect::new(r.x + 12.0, r.y + (r.h - ROW_ICON) * 0.5, ROW_ICON, ROW_ICON);
    icon_slot(c, icon_r, v.icons, icon_path(&item.action), action_glyph(&item.action));

    let x = r.x + ROW_TEXT_X;
    let mut space = r.right() - 12.0 - x;
    if selected && v.fresh {
        let verb = super::primary_verb(&item.action);
        let width = (v.measure)(verb, Font::Small).ceil() + 2.0;
        let key = Rect::new(r.right() - 38.0, r.y + (r.h - 20.0) * 0.5, 28.0, 20.0);
        c.fill(key, 5.0, pal.panel_bg);
        c.text(key, "\u{E751}", Font::Icon, pal.text, Align::Center);
        c.text(Rect::new(key.x - 8.0 - width, r.y, width, r.h), verb, Font::Small, pal.muted, Align::Right);
        space -= width + 50.0;
    }
    let sub = display_subtitle(item);
    let title_max = if sub.is_empty() { space } else { space * 0.6 };
    let title_w = ((v.measure)(&item.title, Font::Ui).ceil() + 2.0).min(title_max);
    c.text(Rect::new(x, r.y, title_w, r.h), &*item.title, Font::Ui, pal.text, Align::Left);
    let sub_r = Rect::new(x + title_w + 10.0, r.y, space - title_w - 10.0, r.h);
    if !sub.is_empty() && sub_r.w > 40.0 {
        c.text(sub_r, sub, Font::Small, pal.muted, Align::Left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::LauncherAction;

    fn item(title: &str, category: LauncherCategory) -> LauncherItem {
        LauncherItem { title: title.into(), subtitle: String::new(), category, score: 0, action: LauncherAction::CopyText(title.into()) }
    }

    #[test]
    fn groups_follow_first_appearance_and_keep_rank() {
        use LauncherCategory as C;
        let items = vec![
            item("calc", C::Calculator),
            item("Code", C::App),
            item("> lock", C::Command),
            item("notes.txt", C::File),
            item("Cursor", C::App),
            item("Display", C::Settings),
            item("> theme", C::Command),
        ];
        let titles = |v: &[LauncherItem]| v.iter().map(|i| i.title.clone()).collect::<Vec<_>>();
        let g = grouped(items.clone(), true);
        assert_eq!(titles(&g), ["calc", "Code", "Cursor", "> lock", "> theme", "notes.txt", "Display"]);
        // Without an answer the first row is grouped like any other.
        assert_eq!(titles(&grouped(items, false))[..3], ["calc", "> lock", "> theme"]);
    }

    #[test]
    fn layout_puts_one_sentence_case_header_above_each_group() {
        use LauncherCategory as C;
        let items = grouped(vec![item("a", C::App), item("b", C::App), item("c", C::Clipboard)], false);
        let l = layout(&items, 0);
        let headers: Vec<&str> = l
            .slots
            .iter()
            .filter_map(|(_, s)| match s {
                Slot::Header(g) => Some(g.label()),
                Slot::Row(_) => None,
            })
            .collect();
        assert_eq!(headers, ["Applications", "Clipboard"]);
        assert_eq!(l.row_top(0), Some(HEADER_H));
        assert_eq!(l.row_top(2), Some(2.0 * HEADER_H + 2.0 * ROW_H));
        assert_eq!(l.height, 2.0 * HEADER_H + 3.0 * ROW_H);
        for g in [Group::Applications, Group::Commands, Group::Files, Group::Clipboard, Group::Settings] {
            let label = g.label();
            assert!(label.chars().skip(1).all(|c| !c.is_uppercase()), "{label}");
        }
    }

    #[test]
    fn mode_chips_are_sentence_case() {
        let cfg = Config::default();
        assert_eq!(mode_chip("f report", false, &cfg).as_deref(), Some("Files"));
        assert_eq!(mode_chip("", true, &cfg).as_deref(), Some("Clipboard"));
        assert_eq!(mode_chip("> metrics", false, &cfg).as_deref(), Some("Commands"));
        assert_eq!(mode_chip("hello", false, &cfg), None);
        for q in ["f x", ":fire", ";d", "> x", "2+2", "#display", "100 usd to eur"] {
            if let Some(chip) = mode_chip(q, false, &cfg) {
                assert!(chip.chars().skip(1).all(|c| !c.is_uppercase()), "{q}: {chip}");
            }
        }
    }
}
