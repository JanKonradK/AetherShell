//! Full-monitor hot corner editor: the chosen display itself becomes the diagram.
//!
//! Pure model and display list. Each real screen corner carries a bracket and an anchored card;
//! choosing a card opens its action list toward the centre of the screen. A centre panel names the
//! display and holds Done, Use shared and Turn off. Pointer, arrow keys, Enter, Delete and Escape.
//! `settings_window` hosts the window (`corner_overlay.rs`).
use aether_types::{CornerAction, DesignTokens, ThemePalette};
use aether_ui::scene::{Align, Canvas, FontRole, Rect};
use aether_ui::widgets::{focus_ring, Button, ButtonStyle, GLYPH_DOWN, GLYPH_UP};

use super::schema;

pub const SLOTS: [&str; 4] = ["Top left", "Top right", "Bottom left", "Bottom right"];
const CHECK: &str = "\u{E73E}";
const VK_BACK: u16 = 0x08;
const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_SPACE: u16 = 0x20;
const VK_END: u16 = 0x23;
const VK_HOME: u16 = 0x24;
const VK_LEFT: u16 = 0x25;
const VK_UP: u16 = 0x26;
const VK_RIGHT: u16 = 0x27;
const VK_DOWN: u16 = 0x28;
const VK_DELETE: u16 = 0x2E;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hit {
    Corner(usize),
    Choice(usize),
    Done,
    Shared,
    EnableDock,
    Off,
    Backdrop,
}

/// What a key or click asks the host to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Nothing,
    Redraw,
    Assign(usize, CornerAction),
    Shared,
    EnableDock,
    Off,
    Close,
}

/// What the display currently does, read from the live config.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub name: String,
    pub actions: [CornerAction; 4],
    /// "Use shared" would change something.
    pub shared: bool,
    /// The App Dock is off on this display.
    pub dock_off: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Editor {
    /// Surface size in DIPs (the whole monitor).
    pub size: (f32, f32),
    pub focus: usize,
    /// Highlighted choice while the focused corner's list is open.
    pub open: Option<usize>,
}

impl Editor {
    pub fn new(size: (f32, f32)) -> Self {
        Self { size, focus: 0, open: None }
    }

    fn open_at(&mut self, actions: &[CornerAction; 4]) {
        let k = schema::corner_choices().0.iter().position(|&a| a == actions[self.focus]).unwrap_or(0);
        self.open = Some(k);
    }

    pub fn key(&mut self, vk: u16, v: &View, tokens: &DesignTokens) -> Outcome {
        let n = schema::corner_choices().0.len();
        if let Some(k) = self.open {
            let rows = list_layout(tokens, self.size, self.focus, n).2;
            let next = match vk {
                VK_ESCAPE => {
                    self.open = None;
                    return Outcome::Redraw;
                }
                VK_RETURN | VK_SPACE => {
                    self.open = None;
                    return Outcome::Assign(self.focus, schema::corner_choices().0[k]);
                }
                VK_UP => (k + n - 1) % n,
                VK_DOWN => (k + 1) % n,
                VK_HOME => 0,
                VK_END => n - 1,
                VK_LEFT => k.saturating_sub(rows),
                VK_RIGHT => (k + rows).min(n - 1),
                _ => return Outcome::Nothing,
            };
            self.open = Some(next);
            return if next == k { Outcome::Nothing } else { Outcome::Redraw };
        }
        let slot = match vk {
            VK_ESCAPE => return Outcome::Close,
            0x44 if v.dock_off && v.actions.contains(&CornerAction::Dock) => return Outcome::EnableDock,
            VK_RETURN | VK_SPACE => {
                self.open_at(&v.actions);
                return Outcome::Redraw;
            }
            VK_DELETE | VK_BACK if v.actions[self.focus] != CornerAction::None => {
                return Outcome::Assign(self.focus, CornerAction::None);
            }
            VK_UP => self.focus & 1,
            VK_DOWN => self.focus | 2,
            VK_LEFT => self.focus & 2,
            VK_RIGHT => self.focus | 1,
            _ => return Outcome::Nothing,
        };
        if slot == self.focus {
            return Outcome::Nothing;
        }
        self.focus = slot;
        Outcome::Redraw
    }

    pub fn click(&mut self, hit: Option<Hit>, v: &View) -> Outcome {
        match hit {
            Some(Hit::Corner(i)) => {
                if self.open.is_some() && self.focus == i {
                    self.open = None;
                } else {
                    self.focus = i;
                    self.open_at(&v.actions);
                }
                Outcome::Redraw
            }
            Some(Hit::Choice(k)) => {
                let Some(&a) = schema::corner_choices().0.get(k) else { return Outcome::Nothing };
                self.open = None;
                Outcome::Assign(self.focus, a)
            }
            Some(Hit::Done) => Outcome::Close,
            Some(Hit::EnableDock) if v.dock_off && v.actions.contains(&CornerAction::Dock) => Outcome::EnableDock,
            Some(Hit::Shared) => Outcome::Shared,
            Some(Hit::Off) => Outcome::Off,
            Some(Hit::Backdrop) | None if self.open.take().is_some() => Outcome::Redraw,
            _ => Outcome::Nothing,
        }
    }
}

fn s(t: &DesignTokens) -> f32 {
    t.ui_scale
}

fn inset(t: &DesignTokens) -> f32 {
    28.0 * s(t)
}

/// Card anchored in corner `slot` (0 TL, 1 TR, 2 BL, 3 BR).
pub fn card_rect(t: &DesignTokens, (w, h): (f32, f32), slot: usize) -> Rect {
    let cw = (264.0 * s(t)).min(w * 0.42);
    let ch = (64.0 * s(t)).max(t.body_size * 1.5 + t.small_size * 1.5 + 24.0 * s(t));
    let m = inset(t);
    let x = if slot & 1 == 0 { m } else { w - m - cw };
    let y = if slot < 2 { m } else { h - m - ch };
    Rect::new(x, y, cw, ch)
}

fn row_h(t: &DesignTokens) -> f32 {
    (34.0 * s(t)).max(t.body_size * 1.9).round()
}

/// The open list for corner `slot`: `(rect, columns, rows per column)`. It grows from the card
/// toward the screen centre and wraps into columns when the screen is short.
pub fn list_layout(t: &DesignTokens, size: (f32, f32), slot: usize, n: usize) -> (Rect, usize, usize) {
    let card = card_rect(t, size, slot);
    let (pad, gap, rh) = (6.0 * s(t), 8.0 * s(t), row_h(t));
    let avail = (size.1 - 2.0 * inset(t) - card.h - gap - 2.0 * pad).max(rh);
    let per = ((avail / rh).floor() as usize).max(1);
    let cols = n.div_ceil(per).clamp(1, 4);
    let rows = n.div_ceil(cols);
    let col_w = card.w.max(200.0 * s(t)).min((size.0 - 2.0 * inset(t) - 2.0 * pad) / cols as f32);
    let (lw, lh) = (cols as f32 * col_w + 2.0 * pad, rows as f32 * rh + 2.0 * pad);
    let x = if slot & 1 == 0 { card.x } else { card.right() - lw };
    let x = x.min(size.0 - inset(t) - lw).max(inset(t).min(size.0 - lw).max(0.0));
    let y = if slot < 2 { card.bottom() + gap } else { card.y - gap - lh };
    (Rect::new(x, y, lw, lh), cols, rows)
}

pub fn choice_rect(t: &DesignTokens, size: (f32, f32), slot: usize, n: usize, k: usize) -> Rect {
    let (list, cols, rows) = list_layout(t, size, slot, n);
    let pad = 6.0 * s(t);
    let col_w = (list.w - 2.0 * pad) / cols as f32;
    let rh = row_h(t);
    Rect::new(list.x + pad + (k / rows) as f32 * col_w, list.y + pad + (k % rows) as f32 * rh, col_w, rh)
}

fn label(v: &View, a: CornerAction) -> &'static str {
    let (values, choices) = schema::corner_choices();
    let k = values.iter().position(|&x| x == a).unwrap_or(0);
    match choices[k].0 {
        "none" => "Off",
        "dock" if v.dock_off => "App Dock (off here)",
        _ => choices[k].1,
    }
}

/// Accessible metadata for each interactive target in the hot corner editor.
pub fn describe(ed: &Editor, v: &View, hit: &Hit) -> Option<aether_ui::uia::Info> {
    use aether_ui::uia::{Info, Role};
    match *hit {
        Hit::Backdrop => None,
        Hit::Corner(slot) => Some(Info {
            name: Some(format!("{}, {}", SLOTS[slot], label(v, v.actions[slot]))),
            role: Role::Button,
            focused: ed.open.is_none() && ed.focus == slot,
            ..Default::default()
        }),
        Hit::Choice(k) => {
            let (values, _) = schema::corner_choices();
            let &a = values.get(k)?;
            let name = if a == CornerAction::None { "Off" } else { label(v, a) };
            Some(Info {
                name: Some(name.to_string()),
                role: Role::MenuItem,
                selected: a == v.actions[ed.focus],
                focused: ed.open == Some(k),
                ..Default::default()
            })
        }
        Hit::Done | Hit::Shared | Hit::EnableDock | Hit::Off => Some(Info { role: Role::Button, ..Default::default() }),
    }
}

pub fn build(t: &DesignTokens, ed: &Editor, v: &View, mouse: Option<(f32, f32)>, measure: &dyn Fn(&str, FontRole) -> f32) -> Canvas<Hit> {
    let mut c: Canvas<Hit> = Canvas::new(t.clone(), mouse);
    let p = c.pal;
    let sc = s(t);
    let (w, h) = ed.size;
    let full = Rect::new(0.0, 0.0, w, h);
    let border = ThemePalette::with_alpha(p.border, 0xC0);
    c.fill(full, 0.0, p.panel_bg);
    if t.winter_scene { crate::hearth::backdrop(&mut c, full); }
    c.hit(full, Hit::Backdrop);

    // Corners: a bracket hugging the real corner plus an anchored card.
    let (len, th, edge) = (56.0 * sc, 4.0 * sc, 8.0 * sc);
    for slot in 0..4 {
        let on = v.actions[slot] != CornerAction::None;
        let focused = ed.focus == slot;
        let ink = if focused { p.accent } else if on { p.text } else { ThemePalette::with_alpha(p.muted, 0x90) };
        let (left, top) = (slot & 1 == 0, slot < 2);
        let bx = if left { edge } else { w - edge - len };
        let by = if top { edge } else { h - edge - th };
        c.fill(Rect::new(bx, by, len, th), th * 0.4, ink);
        let vx = if left { edge } else { w - edge - th };
        let vy = if top { edge } else { h - edge - len };
        c.fill(Rect::new(vx, vy, th, len), th * 0.4, ink);

        let r = card_rect(t, ed.size, slot);
        let open = focused && ed.open.is_some();
        // The entire path from a card through its bracket to the physical
        // corner is clickable, even at the last pixel of a display.
        let reach = Rect::new(if left { 0. } else { r.x }, if top { 0. } else { r.y }, r.w + inset(t), r.h + inset(t));
        let paper = t.theme == aether_types::ThemeName::Hearth && !open;
        let p = if paper { aether_types::HEARTH_PAPER } else { p };
        let fill = if open { t.selected_bg } else if c.hovered(&reach) { p.pill_hover }
            else if paper { p.panel_bg } else { p.pill_bg };
        c.fill(r, 12.0 * sc, fill);
        if focused {
            focus_ring(&mut c, r, 12.0 * sc, p.accent);
        }
        let pad = 16.0 * sc;
        let text_w = (r.w - 2.0 * pad - 24.0 * sc).max(0.0);
        let block = t.small_size * 1.5 + t.body_size * 1.5;
        let ty = r.y + (r.h - block) * 0.5;
        c.text(Rect::new(r.x + pad, ty, text_w, t.small_size * 1.5), SLOTS[slot], FontRole::Small, p.muted, Align::Left);
        let action = Rect::new(r.x + pad, ty + t.small_size * 1.5, text_w, t.body_size * 1.5);
        c.text(action, label(v, v.actions[slot]), FontRole::Body, if on { p.text } else { p.muted }, Align::Left);
        let arrow = Rect::new(r.right() - pad - 20.0 * sc, r.y, 20.0 * sc, r.h);
        let glyph = if open == top { GLYPH_UP } else { GLYPH_DOWN };
        c.text(arrow, glyph, FontRole::Icon, if focused { p.accent } else { p.muted }, Align::Center);
        c.hit(reach, Hit::Corner(slot));
    }

    // Centre panel: what this is and how to finish.
    let pw = (460.0 * sc).min(w - 2.0 * inset(t));
    let (title_h, small_h, ctl) = (t.body_size * 1.38 * 1.5, t.small_size * 1.5, (32.0 * sc).max(t.body_size * 1.9));
    let pad = 20.0 * sc;
    let ph = pad + title_h + 4.0 * sc + small_h * 2.0 + 16.0 * sc + ctl + 12.0 * sc + small_h + pad;
    let (ax, ay) = if t.winter_scene { (crate::hearth::MINOR, crate::hearth::MINOR) } else { (0.5, 0.5) };
    let safe_y = card_rect(t, ed.size, 0).bottom() + 8. * sc;
    let py = ((h - ph) * ay).max(safe_y.min((h - ph) * 0.5));
    let panel = Rect::new((w - pw) * ax, py, pw, ph);
    // On compact screens the menu needs the centre. Remove the controls
    // underneath so that neither clipped hints nor unintended targets leak out.
    let overlaps = ed.open.is_some() && list_layout(t, ed.size, ed.focus, schema::corner_choices().0.len()).0.intersect(&panel).is_some();
    if !overlaps {
        let radius = (1.5 * t.corner_radius).min(22.0);
        if t.theme == aether_types::ThemeName::Hearth {
            c.grad(panel, radius, t.surface_hi, p.pill_bg, true);
        } else {
            c.fill(panel, radius, p.pill_bg);
        }
        let inner = Rect::new(panel.x + pad, panel.y + pad, pw - 2.0 * pad, title_h);
        c.text(inner, "Hot corners", FontRole::Title, p.text, Align::Left);
        let mut y = inner.bottom() + 4.0 * sc;
        c.text(Rect::new(inner.x, y, inner.w, small_h), v.name.as_str(), FontRole::Small, p.muted, Align::Left);
        y += small_h;
        let active = v.actions.iter().filter(|&&a| a != CornerAction::None).count();
        let needs_dock = v.dock_off && v.actions.contains(&CornerAction::Dock);
        let status = match active {
            _ if needs_dock => "App Dock is off here. Press D to enable it.".to_string(),
            0 => "Choose a corner, then what it does".to_string(),
            1 => "1 corner active on this display".to_string(),
            n => format!("{n} corners active on this display"),
        };
        c.text(Rect::new(inner.x, y, inner.w, small_h), status, FontRole::Small, p.muted, Align::Left);
        y += small_h + 16.0 * sc;
        let bw = |l: &str| measure(l, FontRole::Body) + 32.0 * sc;
        let mut x = inner.right();
        let mut button = |c: &mut Canvas<Hit>, l: &str, style, hit| {
            let r = Rect::new(x - bw(l), y, bw(l), ctl);
            Button::new(l, style).draw(c, r, Some(hit));
            x = r.x - 8.0 * sc;
        };
        button(&mut c, "Done", ButtonStyle::Primary, Hit::Done);
        if needs_dock {
            button(&mut c, "Enable Dock", ButtonStyle::Secondary, Hit::EnableDock);
        } else if v.shared {
            button(&mut c, "Use shared", ButtonStyle::Secondary, Hit::Shared);
        }
        if active > 0 {
            button(&mut c, "Turn off", ButtonStyle::Ghost, Hit::Off);
        }
        y += ctl + 12.0 * sc;
        let hint = if pw < measure("Arrow keys move  ·  Enter chooses  ·  Esc closes", FontRole::Small) + 2.0 * pad {
            "Esc closes"
        } else {
            "Arrow keys move  ·  Enter chooses  ·  Esc closes"
        };
        c.text(Rect::new(inner.x, y, inner.w, small_h), hint, FontRole::Small, p.muted, Align::Left);
    }

    // The open list, drawn last so it sits above the panel.
    if let Some(sel) = ed.open {
        let (values, _) = schema::corner_choices();
        let (list, ..) = list_layout(t, ed.size, ed.focus, values.len());
        c.fill(list, 12.0 * sc, t.surface_hi);
        c.stroke(list.inset(0.5, 0.5), 12.0 * sc, border, 1.0);
        c.hit(list, Hit::Backdrop);
        for (k, &a) in values.iter().enumerate() {
            let r = choice_rect(t, ed.size, ed.focus, values.len(), k);
            if k == sel || c.hovered(&r) {
                c.fill(r, 8.0 * sc, p.pill_hover);
            }
            let current = a == v.actions[ed.focus];
            let text = Rect::new(r.x + 12.0 * sc, r.y, r.w - 44.0 * sc, r.h);
            let role = if current { FontRole::BodyBold } else { FontRole::Body };
            let name = if a == CornerAction::None { "Off" } else { label(v, a) };
            c.text(text, name, role, p.text, Align::Left);
            if current {
                c.text(Rect::new(r.right() - 32.0 * sc, r.y, 24.0 * sc, r.h), CHECK, FontRole::Icon, p.accent, Align::Center);
            }
            c.hit(r, Hit::Choice(k));
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::Config;
    use aether_ui::scene::hit_test;

    fn view() -> View {
        View { name: "Studio".into(), actions: [CornerAction::None; 4], shared: false, dock_off: false }
    }

    fn tokens(scale: f32) -> DesignTokens {
        let mut cfg = Config::default();
        cfg.typography.ui_scale = scale;
        DesignTokens::from_config(&cfg)
    }

    #[test]
    fn keyboard_moves_between_real_corners_opens_toward_centre_and_escapes_in_two_steps() {
        let t = tokens(1.0);
        let mut v = view();
        let mut ed = Editor::new((1920.0, 1080.0));
        assert_eq!(ed.key(VK_RIGHT, &v, &t), Outcome::Redraw);
        assert_eq!(ed.focus, 1);
        assert_eq!(ed.key(VK_DOWN, &v, &t), Outcome::Redraw);
        assert_eq!(ed.focus, 3);
        assert_eq!(ed.key(VK_LEFT, &v, &t), Outcome::Redraw);
        assert_eq!(ed.focus, 2);
        assert_eq!(ed.key(VK_DELETE, &v, &t), Outcome::Nothing, "nothing to clear");
        assert_eq!(ed.key(VK_RETURN, &v, &t), Outcome::Redraw);
        assert_eq!(ed.open, Some(0));
        ed.key(VK_DOWN, &v, &t);
        let pick = ed.key(VK_RETURN, &v, &t);
        assert_eq!(pick, Outcome::Assign(2, schema::corner_choices().0[1]));
        assert_eq!(ed.open, None);
        v.actions[2] = schema::corner_choices().0[1];
        assert_eq!(ed.key(VK_DELETE, &v, &t), Outcome::Assign(2, CornerAction::None));
        ed.key(VK_SPACE, &v, &t);
        assert_eq!(ed.open, Some(1), "opens on the current action");
        ed.key(VK_UP, &v, &t);
        ed.key(VK_UP, &v, &t);
        assert_eq!(ed.open, Some(schema::corner_choices().0.len() - 1), "wraps");
        assert_eq!(ed.key(VK_ESCAPE, &v, &t), Outcome::Redraw);
        assert_eq!(ed.key(VK_ESCAPE, &v, &t), Outcome::Close);
    }

    #[test]
    fn pointer_targets_sit_on_their_corners_and_lists_stay_on_screen() {
        let n = schema::corner_choices().0.len();
        let measure = |s: &str, _: FontRole| s.len() as f32 * 7.0;
        for (size, scale) in [((1920.0, 1080.0), 1.0), ((1280.0, 720.0), 1.35), ((1080.0, 1920.0), 1.0), ((1024.0, 600.0), 1.35)] {
            let t = tokens(scale);
            let v = view();
            for slot in 0..4 {
                let r = card_rect(&t, size, slot);
                assert_eq!(r.x < size.0 * 0.5, slot & 1 == 0);
                assert_eq!(r.y < size.1 * 0.5, slot < 2);
                let mut ed = Editor::new(size);
                let f = build(&t, &ed, &v, None, &measure);
                assert_eq!(hit_test(&f.hits, (r.x + 8.0, r.y + 8.0)), Some(Hit::Corner(slot)));
                let corner = (if slot & 1 == 0 { 0. } else { size.0 - 0.1 }, if slot < 2 { 0. } else { size.1 - 0.1 });
                assert_eq!(hit_test(&f.hits, corner), Some(Hit::Corner(slot)));
                assert_eq!(ed.click(Some(Hit::Corner(slot)), &v), Outcome::Redraw);
                let (list, ..) = list_layout(&t, size, slot, n);
                assert!(list.x >= 0.0 && list.right() <= size.0 && list.y >= 0.0 && list.bottom() <= size.1, "{size:?} {slot} {list:?}");
                let f = build(&t, &ed, &v, None, &measure);
                for k in 0..n {
                    let c = choice_rect(&t, size, slot, n, k);
                    assert_eq!(hit_test(&f.hits, (c.x + c.w * 0.5, c.y + c.h * 0.5)), Some(Hit::Choice(k)), "{size:?} {slot} {k}");
                }
                assert_eq!(ed.click(Some(Hit::Choice(n - 1)), &v), Outcome::Assign(slot, schema::corner_choices().0[n - 1]));
                ed.click(Some(Hit::Corner(slot)), &v);
                assert_eq!(ed.click(Some(Hit::Backdrop), &v), Outcome::Redraw);
                assert_eq!(ed.open, None);
            }
        }
    }

    #[test]
    fn panel_offers_shared_and_off_only_when_they_change_something() {
        let t = tokens(1.0);
        let measure = |s: &str, _: FontRole| s.len() as f32 * 7.0;
        let ed = Editor::new((1920.0, 1080.0));
        let has = |v: &View, h| build(&t, &ed, v, None, &measure).hits.iter().any(|x| x.1 == h);
        let mut v = view();
        assert!(has(&v, Hit::Done) && !has(&v, Hit::Shared) && !has(&v, Hit::Off));
        v.actions[0] = CornerAction::Launcher;
        v.shared = true;
        assert!(has(&v, Hit::Shared) && has(&v, Hit::Off));
        assert!(!has(&v, Hit::EnableDock));
        v.dock_off = true;
        v.actions[1] = CornerAction::Dock;
        assert!(has(&v, Hit::EnableDock));
        assert_eq!(ed.clone().key(0x44, &v, &t), Outcome::EnableDock);
    }

    #[test]
    fn every_corner_editor_target_has_a_name_for_a_screen_reader() {
        let t = tokens(1.0);
        let measure = |s: &str, _: FontRole| s.len() as f32 * 7.0;
        let mut v = view();
        v.actions[0] = CornerAction::Launcher;
        v.shared = true;
        let mut ed = Editor::new((1920.0, 1080.0));
        let c = build(&t, &ed, &v, None, &measure);
        let tree = aether_ui::uia::canvas_tree("Hot corners", &c, ((0, 0), 1.0), |h| describe(&ed, &v, h));
        assert!(tree.nodes.iter().all(|n| !n.guessed && !n.name().is_empty()), "{:?}", tree.nodes);
        assert!(tree.nodes.iter().any(|n| n.name().starts_with("Top left") && n.info.focused));
        assert!(tree.nodes.iter().any(|n| n.name() == "Done"));
        ed.open = Some(0);
        let c_open = build(&t, &ed, &v, None, &measure);
        let tree_open = aether_ui::uia::canvas_tree("Hot corners", &c_open, ((0, 0), 1.0), |h| describe(&ed, &v, h));
        assert!(tree_open.nodes.iter().all(|n| !n.guessed && !n.name().is_empty()), "{:?}", tree_open.nodes);
        assert!(tree_open.nodes.iter().any(|n| n.info.role == aether_ui::uia::Role::MenuItem && n.info.focused));
    }
}
