//! Appearance section: first-run banner, live mini top bar, theme swatches, accent chips and the
//! Keep/Revert guard.

use std::time::{Duration, Instant};

use aether_types::{AccentChoice, BarDisplayMode, BarZone, Config, TaskbarMode, ThemeName, ThemePalette};
use aether_ui::scene::{Align, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, GLYPH_REMOVE};

use super::{bar_composer, schema, Act, Disclosure, Item, Ui, GROUP_GAP};
use Item::{More, Spec};

pub const REVERT_AFTER: Duration = Duration::from_secs(15);

/// Settings that can make the shell unusable and are therefore guarded. `desktop.taskbar_mode`
/// is not one of them: `crate::confirm` owns its 30 s Keep/Revert and `preset_pending.toml`
/// crash recovery exclusively (two guards would revert it behind the user's Keep).
fn guarded(cfg: &Config) -> (i32, f32, f32, f32) {
    (cfg.bar_height, cfg.appearance.corner_radius, cfg.typography.ui_scale, cfg.opacity)
}

pub fn guarded_differs(a: &Config, b: &Config) -> bool {
    guarded(a) != guarded(b)
}

fn restore_guarded(from: &Config, to: &mut Config) {
    to.bar_height = from.bar_height;
    to.appearance.corner_radius = from.appearance.corner_radius;
    to.typography.ui_scale = from.typography.ui_scale;
    to.opacity = from.opacity;
}

struct Armed {
    snapshot: Box<Config>,
    deadline: Instant,
    /// A layout switch (Layout control, migration notice) is pending too: revert restores the
    /// whole `bar_layout`.
    layout: bool,
    /// "Reset appearance" is pending: revert restores the whole look (theme, accent, surfaces).
    look: bool,
}

/// What "Reset appearance" returns to defaults (the bar layout belongs to the Top bar section).
fn look(cfg: &Config) -> (ThemeName, f32, i32, &aether_types::TypographyConfig, &aether_types::AppearanceConfig) {
    (cfg.theme, cfg.opacity, cfg.bar_height, &cfg.typography, &cfg.appearance)
}

fn restore_look(from: &Config, to: &mut Config) {
    to.theme = from.theme;
    to.opacity = from.opacity;
    to.bar_height = from.bar_height;
    to.typography = from.typography.clone();
    to.appearance = from.appearance.clone();
}

/// Whether the look already matches the defaults (then "Reset appearance" has no effect).
pub fn look_is_default(cfg: &Config) -> bool {
    look(cfg) == look(&Config::default())
}

/// Returns theme, accent, sizes and surfaces to their defaults; whether anything changed.
pub fn reset_look(cfg: &mut Config) -> bool {
    if look_is_default(cfg) {
        return false;
    }
    restore_look(&Config::default(), cfg);
    true
}

/// `restore_guarded`, plus the bar layout / whole look when such a switch is pending.
fn restore_armed(a: &Armed, to: &mut Config) {
    restore_guarded(&a.snapshot, to);
    if a.layout {
        to.bar_layout = a.snapshot.bar_layout.clone();
    }
    if a.look {
        restore_look(&a.snapshot, to);
    }
}

/// 15-second confirmation of dramatic display changes. Reverting only restores the guarded fields,
/// so unrelated settings edited during the countdown survive.
#[derive(Default)]
pub struct RevertGuard {
    armed: Option<Armed>,
}

impl RevertGuard {
    pub fn is_active(&self) -> bool {
        self.armed.is_some()
    }

    /// Starts the countdown from `before`, or restarts it keeping the original snapshot.
    pub fn arm_or_refresh(&mut self, before: &Config, now: Instant) {
        let deadline = now + REVERT_AFTER;
        match &mut self.armed {
            Some(a) => a.deadline = deadline,
            None => self.armed = Some(Armed { snapshot: Box::new(before.clone()), deadline, layout: false, look: false }),
        }
    }

    /// Like [`Self::arm_or_refresh`] for a whole-layout switch: Revert also restores `bar_layout`.
    pub fn arm_layout(&mut self, before: &Config, now: Instant) {
        self.arm_or_refresh(before, now);
        if let Some(a) = &mut self.armed {
            if !a.layout {
                a.layout = true;
                a.snapshot.bar_layout = before.bar_layout.clone();
            }
        }
    }

    /// Like [`Self::arm_or_refresh`] for "Reset appearance": Revert restores the whole look.
    pub fn arm_look(&mut self, before: &Config, now: Instant) {
        self.arm_or_refresh(before, now);
        if let Some(a) = &mut self.armed {
            if !a.look {
                a.look = true;
                restore_look(before, &mut a.snapshot);
            }
        }
    }

    /// Whole seconds left, rounded up.
    pub fn seconds_left(&self, now: Instant) -> u32 {
        self.armed.as_ref().map_or(0, |a| a.deadline.saturating_duration_since(now).as_secs_f32().ceil() as u32)
    }

    pub fn expired(&self, now: Instant) -> bool {
        self.armed.as_ref().is_some_and(|a| now >= a.deadline)
    }

    /// Accepts the current values; returns whether a change was pending.
    pub fn keep(&mut self) -> bool {
        self.armed.take().is_some()
    }

    /// Restores the snapshot into `cfg`; returns whether a change was pending.
    pub fn revert_now(&mut self, cfg: &mut Config) -> bool {
        let Some(a) = self.armed.take() else { return false };
        restore_armed(&a, cfg);
        true
    }

    /// Reverts once the countdown has run out.
    pub fn auto_revert_if_expired(&mut self, now: Instant, cfg: &mut Config) -> bool {
        self.expired(now) && self.revert_now(cfg)
    }

    /// What may reach disk: `live` with unconfirmed values replaced by the snapshot, so a crash
    /// during the countdown also reverts.
    pub fn persistable(&self, live: &Config) -> Config {
        let mut out = live.clone();
        if let Some(a) = &self.armed {
            restore_armed(a, &mut out);
        }
        out
    }

    /// Ends the countdown when the user returned to the original values by hand.
    pub fn settle(&mut self, live: &Config) {
        let same = |a: &Armed| {
            !guarded_differs(&a.snapshot, live)
                && (!a.layout || a.snapshot.bar_layout == live.bar_layout)
                && (!a.look || look(&a.snapshot) == look(live))
        };
        if self.armed.as_ref().is_some_and(same) {
            self.armed = None;
        }
    }
}

/// Rounds away float noise such as `1.1500001` for the given slider step.
pub fn tidy(v: f32, step: f32) -> f32 {
    if step >= 1.0 {
        v.round()
    } else {
        (v * 100.0).round() / 100.0
    }
}

/// Assigns an already clamped slider value.
pub fn set_number(cfg: &mut Config, id: &str, v: f32) -> bool {
    schema::set_number(cfg, id, v)
}

/// Whether every integration that changes Windows behavior is still off.
fn desktop_untouched(cfg: &Config) -> bool {
    let d = &cfg.desktop;
    d.taskbar_mode == TaskbarMode::Untouched
        && !(cfg.replace_win_key || d.replace_win_s || d.win_n_button || cfg.hot_corners.enabled || cfg.dock.enabled)
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    if !ui.cfg.desktop.first_run_banner_dismissed && desktop_untouched(ui.cfg) {
        banner(ui);
    }
    ui.y += GROUP_GAP * ui.s();
    mini_bar(ui);
    ui.group("Theme");
    swatches(ui);
    ui.group("Accent color");
    accents(ui);
    let mut custom = Vec::new();
    ui.resolve(&[Spec("appearance.custom_accent")], &mut custom);
    if !custom.is_empty() {
        ui.y += 8.0 * ui.s();
        ui.lines(&custom);
    }
    ui.card(
        "Surface",
        &[
            Spec("appearance.surface_style"),
            Spec("opacity"),
            Spec("appearance.corner_radius"),
            Spec("animations_enabled"),
            Spec("appearance.winter_scene"),
        ],
    );
    ui.card(
        "Size",
        &[
            Spec("typography.ui_scale"),
            Spec("typography.base_font_size"),
            Spec("typography.bar_font_size"),
            Spec("bar_height"),
        ],
    );
    ui.card(
        "",
        &[More(
            Disclosure::FineTune,
            "Fine-tune",
            &[
                Spec("typography.weight"),
                Spec("appearance.pill_radius"),
                Spec("appearance.bar_padding_h"),
                Spec("appearance.bar_gap"),
                Spec("appearance.border_width"),
                Spec("appearance.shadow_strength"),
                Spec("appearance.reset"),
            ],
        )],
    );
}

/// Sample clock text of the preview.
pub const PREVIEW_CLOCK: &str = "9:41";

/// Live miniature of the top bar: every visible module of `bar_layout`, per zone and in order, in
/// the current theme and radii. A click opens the Top bar section.
fn mini_bar(ui: &mut Ui<'_>) {
    let s = ui.s();
    let (pill_r, corner, body) = (ui.c.tokens.pill_radius, ui.c.tokens.corner_radius, ui.c.tokens.body_size);
    let h = (ui.cfg.bar_height as f32 * 0.85 * s).clamp(24.0 * s, 44.0 * s).round();
    let r = ui.take(h, 0.0);
    let pal = ui.c.pal;
    let window_r = (1.5 * corner).min(22.0);
    ui.c.fill(r, window_r, pal.bar_bg);
    if let Some(bar) = schema::section_index("bar") {
        ui.c.hit(r, Act::Section(bar));
    }
    let (pad, gap) = (8.0 * s, 4.0 * s);
    let pill_h = (h - 8.0 * s).max(0.0);
    let y = r.y + (h - pill_h) * 0.5;
    let icon_w = body * 1.4;
    let layout = &ui.cfg.bar_layout;
    // (zone, [(glyph, text)], total width)
    let mut zones = Vec::new();
    for zone in bar_composer::ZONES {
        let pills: Vec<(String, Option<String>, f32)> = bar_composer::zone_modules(layout, zone)
            .into_iter()
            .map(|i| &layout.modules[i])
            .filter(|m| m.visible)
            .map(|m| {
                let (name, fallback) = bar_composer::module_info(&m.id);
                let glyph = m.icon.clone().unwrap_or_else(|| fallback.to_string());
                let label = m.label.clone().unwrap_or_else(|| match m.id {
                    aether_types::BarModuleId::Clock => PREVIEW_CLOCK.to_string(),
                    _ => name.to_string(),
                });
                let text = (m.display_mode != BarDisplayMode::IconOnly).then_some(label);
                let glyph_w = if m.display_mode == BarDisplayMode::TextOnly { 0.0 } else { icon_w };
                let text_w = text.as_deref().map_or(0.0, |x| (ui.measure)(x, FontRole::Small) + 4.0 * s);
                (glyph, text, 10.0 * s + glyph_w + text_w)
            })
            .collect();
        let total = pills.iter().map(|p| p.2).sum::<f32>() + gap * pills.len().saturating_sub(1) as f32;
        zones.push((zone, pills, total));
    }
    // The content column is already clipped (one clip level only): pills that do not fit are left out.
    for (zone, pills, total) in zones {
        let mut x = match zone {
            BarZone::Left => r.x + pad,
            BarZone::Center => r.x + (r.w - total) * 0.5,
            BarZone::Right => r.right() - pad - total,
        };
        for (glyph, text, w) in pills {
            if x < r.x + pad - 0.5 || x + w > r.right() - pad + 0.5 {
                x += w + gap;
                continue;
            }
            let p = Rect::new(x, y, w, pill_h);
            let clock = ui.cfg.theme == ThemeName::Hearth && text.as_deref() == Some(PREVIEW_CLOCK);
            let pal = if clock { aether_types::HEARTH_PAPER } else { pal };
            ui.c.fill(p, pill_r, if clock { pal.panel_bg } else { pal.pill_bg });
            let mut tx = p.x + 5.0 * s;
            if text.is_none() || w > 10.0 * s + (ui.measure)(text.as_deref().unwrap_or(""), FontRole::Small) + 4.0 * s + 0.5 {
                let g = Rect::new(tx, p.y, icon_w, p.h);
                let role = if glyph.chars().all(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)) { FontRole::Icon } else { FontRole::Small };
                ui.c.text(g, glyph, role, pal.accent, Align::Center);
                tx += icon_w;
            }
            if let Some(text) = text {
                ui.c.text(Rect::new(tx, p.y, (p.right() - tx).max(0.0), p.h), text, FontRole::Small, pal.text, Align::Left);
            }
            x += w + gap;
        }
    }
}

/// One calm row: nothing here needs a decision.
fn banner(ui: &mut Ui<'_>) {
    let s = ui.s();
    let (h, btn_h) = (ui.row_h(false), ui.control_h());
    ui.take(0.0, 4.0 * s);
    let r = ui.take(h, 0.0);
    let (pal, radius) = (ui.c.pal, ui.c.tokens.corner_radius);
    ui.c.fill(r, radius, pal.pill_bg);
    let y = r.y + (r.h - btn_h) * 0.5;
    let close = Rect::new(r.right() - 8.0 * s - btn_h, y, btn_h, btn_h);
    Button::new("", ButtonStyle::Ghost).icon(GLYPH_REMOVE).draw(&mut ui.c, close, Some(Act::DismissBanner));
    let review_w = (ui.measure)("Review", FontRole::Body) + 28.0 * s;
    let review = Rect::new(close.x - 4.0 * s - review_w, y, review_w, btn_h);
    let desktop = schema::section_index("desktop").unwrap_or(0);
    Button::new("Review", ButtonStyle::Secondary).draw(&mut ui.c, review, Some(Act::Section(desktop)));
    let x = r.x + 16.0 * s;
    let text = Rect::new(x, r.y, (review.x - 8.0 * s - x).max(0.0), r.h);
    ui.c.text(text, "Your Windows desktop is untouched.", FontRole::Body, pal.text, Align::Left);
}

fn swatches(ui: &mut Ui<'_>) {
    const COLS: usize = 5;
    let s = ui.s();
    let (gap, small) = (8.0 * s, ui.c.tokens.small_size);
    let cell_h = 44.0 * s + small * 1.8;
    // Give the illustrated theme a full-width preview. When it's already on
    // screen, the header is its preview and a compact selected row suffices.
    let hearth = ThemeName::Hearth;
    let active = ui.cfg.theme == hearth;
    let t = hearth.resolve(ui.cfg.appearance.accent_rgb(hearth));
    let p = t.palette;
    let r = ui.take(if active { 36. * s } else { 56. * s }, gap);
    let radius = ui.c.tokens.corner_radius;
    let hot = ui.c.hovered(&r);
    ui.c.fill(r, radius, if hot { p.pill_hover } else { p.pill_bg });
    if !active && ui.cfg.appearance.winter_scene {
        let w = (r.h * 2.7).min(r.w * crate::hearth::MINOR);
        let sample = Rect::new(r.right() - w, r.y, w, r.h);
        crate::hearth::wallpaper(&mut ui.c, sample, radius);
    }
    let dot = 14. * s;
    let mut x = r.x + 12. * s;
    for ink in [p.panel_bg, p.text, p.accent] {
        ui.c.fill(Rect::new(x, r.y + (r.h - dot) * 0.5, dot, dot), 4. * s, ink);
        x += dot + 4. * s;
    }
    ui.c.text(Rect::new(x + gap, r.y, r.w * 0.4, r.h), hearth.label(), FontRole::BodyBold, p.text, Align::Left);
    if active {
        ui.c.text(r.inset(12. * s, 0.), "\u{E73E}", FontRole::Icon, p.accent, Align::Right);
    }
    if active || hot { ui.c.stroke(r, radius, p.accent, if active { 2. } else { 1. }); }
    ui.c.hit(r, Act::Theme(hearth));
    let themes = ThemeName::all().iter().copied().filter(|&t| t != hearth);
    let rows = themes.clone().count().div_ceil(COLS);
    let area = ui.take(rows as f32 * (cell_h + gap) - gap, 0.0);
    let cell_w = (area.w - gap * (COLS - 1) as f32) / COLS as f32;
    for (i, theme) in themes.enumerate() {
        let r = Rect::new(
            area.x + (i % COLS) as f32 * (cell_w + gap),
            area.y + (i / COLS) as f32 * (cell_h + gap),
            cell_w,
            cell_h,
        );
        swatch(ui, theme, r);
    }
}

fn swatch(ui: &mut Ui<'_>, theme: ThemeName, r: Rect) {
    let s = ui.s();
    // Previewed with the chosen accent, exactly as the theme would look once picked.
    let theme_tokens = theme.resolve(ui.cfg.appearance.accent_rgb(theme));
    let p = theme_tokens.palette;
    let opaque = |c| ThemePalette::with_alpha(c, 0xFF);
    let active = ui.cfg.theme == theme;
    let hovered = ui.c.hovered(&r);
    let radius = ui.c.tokens.corner_radius;
    let small = ui.c.tokens.small_size;
    ui.c.fill(r, radius, opaque(p.panel_bg));
    // A miniature window shows surface, active navigation, type and action.
    let top = Rect::new(r.x + 8. * s, r.y + 8. * s, r.w - 16. * s, 27. * s);
    ui.c.fill(top, 4. * s, opaque(theme_tokens.surface_hi));
    let inner = top.inset(4. * s, 4. * s);
    let nav = inner.w * 0.28;
    ui.c.fill(Rect::new(inner.x, inner.y, nav, inner.h), 2. * s, opaque(p.pill_bg));
    ui.c.fill(Rect::new(inner.x, inner.y, nav, 5. * s), 2. * s, p.accent);
    let x = inner.x + nav + 4. * s;
    let w = (inner.right() - x).max(0.);
    ui.c.fill(Rect::new(x, inner.y + s, w * 0.62, 2.5 * s), s, p.text);
    ui.c.fill(Rect::new(x, inner.y + 7. * s, w, 2. * s), 0.8 * s, p.muted);
    ui.c.fill(Rect::new(x, inner.y + 14. * s, w * 0.48, 5. * s), 2. * s, p.accent);
    let label = Rect::new(top.x, r.bottom() - small * 1.9, top.w, small * 1.6);
    let name = if (ui.measure)(theme.label(), FontRole::Small) > label.w {
        match theme {
            ThemeName::Slate => "Slate",
            ThemeName::Catppuccin => "Catppuccin",
            ThemeName::Tourbillon => "Tourbillon",
            ThemeName::CarbonGlass => "Glass",
            _ => theme.label(),
        }
    } else {
        theme.label()
    };
    ui.c.text(label, name, FontRole::Small, p.text, Align::Left);
    let (color, width) = match (active, hovered) {
        (true, _) => (p.accent, 2.0),
        (_, true) => (ThemePalette::with_alpha(p.accent, 0x90), 1.0),
        _ => (p.border, 1.0),
    };
    ui.c.stroke(r, radius, color, width);
    ui.c.hit(r, Act::Theme(theme));
}

/// Name under the accent chips: what is chosen, with the value for a custom color.
pub fn accent_caption(cfg: &Config) -> String {
    match cfg.appearance.accent {
        AccentChoice::Theme => format!("{} accent", cfg.theme.label()),
        AccentChoice::Custom => match aether_types::parse_hex_rgb(&cfg.appearance.custom_accent) {
            Some(rgb) => format!("Custom {}", aether_types::format_hex_rgb(rgb)),
            None => "Custom (invalid color, using the theme accent)".into(),
        },
        a => a.label().to_string(),
    }
}

/// One level-1 row of accent chips (squircles, never circles), each drawn in the exact color it
/// produces on the current theme, then the chosen name.
fn accents(ui: &mut Ui<'_>) {
    let s = ui.s();
    let r = ui.take(ui.row_h(false), 0.0);
    let (pal, radius) = (ui.c.pal, ui.c.tokens.corner_radius);
    ui.c.fill(r, radius, pal.pill_bg);
    let theme = ui.cfg.theme;
    let chosen = ui.cfg.appearance.accent;
    let side = (r.h - 16.0 * s).clamp(18.0 * s, 26.0 * s).round();
    let (gap, pad) = (10.0 * s, super::ROW_PAD * s);
    let mut x = r.x + pad;
    let y = r.y + (r.h - side) * 0.5;
    for a in AccentChoice::ALL {
        let chip = Rect::new(x, y, side, side);
        let rgb = match a {
            AccentChoice::Custom => {
                aether_types::parse_hex_rgb(&ui.cfg.appearance.custom_accent)
                    .or_else(|| aether_types::parse_hex_rgb(aether_types::DEFAULT_CUSTOM_ACCENT))
            }
            _ => a.rgb(theme, ""),
        };
        let resolved = theme.resolve(rgb);
        let fill = resolved.palette.accent;
        let chip_r = (side * 0.3).min(8.0 * s);
        ui.c.fill(chip, chip_r, fill);
        if a == AccentChoice::Custom {
            let ink = resolved.on_accent;
            ui.c.text(chip, "\u{E70F}", FontRole::Small, ink, Align::Center);
        }
        let ring = Rect::new(chip.x - 3.0 * s, chip.y - 3.0 * s, side + 6.0 * s, side + 6.0 * s);
        let hovered = ui.c.hovered(&ring);
        if a == chosen {
            ui.c.stroke(ring, chip_r + 3.0 * s, pal.text, 2.0);
        } else if hovered {
            ui.c.stroke(ring, chip_r + 3.0 * s, ThemePalette::with_alpha(pal.muted, 0xA0), 1.0);
        }
        ui.c.hit(ring, Act::Accent(a));
        x += side + gap;
    }
    let tx = x + 4.0 * s;
    let label = Rect::new(tx, r.y, (r.right() - pad - tx).max(0.0), r.h);
    let muted = pal.readable_muted(pal.pill_bg);
    ui.c.text(label, accent_caption(ui.cfg), FontRole::Small, muted, Align::Right);
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::SettingValue;

    fn dump(c: &Config) -> String {
        format!("{c:?}")
    }

    #[test]
    fn layout_switches_keep_or_revert_the_whole_bar_layout() {
        let t0 = Instant::now();
        let before = Config::default();
        let mut live = before.clone();
        assert!(schema::apply_layout_preset(&mut live.bar_layout, "telemetry"));
        let mut g = RevertGuard::default();
        g.arm_layout(&before, t0);
        assert!(g.is_active());
        assert_eq!(g.persistable(&live).bar_layout, before.bar_layout, "disk keeps the old layout until Keep");
        g.settle(&live);
        assert!(g.is_active());
        assert!(g.revert_now(&mut live));
        assert_eq!(live.bar_layout, before.bar_layout);
        // A plain guard never touches the layout.
        let mut g = RevertGuard::default();
        g.arm_or_refresh(&before, t0);
        let mut tele = before.clone();
        schema::apply_layout_preset(&mut tele.bar_layout, "telemetry");
        assert!(g.revert_now(&mut tele) && schema::layout_preset(&tele.bar_layout) == "telemetry");
    }

    fn dramatic(c: &mut Config) {
        for (id, v) in
            [("bar_height", 50.0), ("appearance.corner_radius", 16.0), ("typography.ui_scale", 1.35), ("opacity", 0.5)]
        {
            let before = c.clone();
            assert!(schema::set(c, id, &SettingValue::Float(v)));
            assert!(guarded_differs(&before, c), "{id} is guarded");
        }
    }

    #[test]
    fn expiry_restores_the_snapshot() {
        let before = Config::default();
        let mut live = before.clone();
        dramatic(&mut live);
        let t0 = Instant::now();
        let mut g = RevertGuard::default();
        g.arm_or_refresh(&before, t0);
        assert_eq!(g.seconds_left(t0), 15);
        assert!(!g.auto_revert_if_expired(t0 + Duration::from_millis(14_999), &mut live));
        assert!(g.is_active() && guarded_differs(&before, &live));
        assert_eq!(dump(&g.persistable(&live)), dump(&before), "unconfirmed values never reach disk");
        assert!(g.auto_revert_if_expired(t0 + REVERT_AFTER, &mut live));
        assert_eq!(dump(&live), dump(&before));
        assert!(!g.is_active() && g.seconds_left(t0) == 0);
        assert!(!g.auto_revert_if_expired(t0 + REVERT_AFTER * 2, &mut live));
    }

    #[test]
    fn keep_commits_and_never_reverts() {
        let before = Config::default();
        let mut live = before.clone();
        dramatic(&mut live);
        let kept = dump(&live);
        let t0 = Instant::now();
        let mut g = RevertGuard::default();
        g.arm_or_refresh(&before, t0);
        assert!(g.keep());
        assert!(!g.keep());
        assert!(!g.auto_revert_if_expired(t0 + REVERT_AFTER * 2, &mut live));
        assert!(!g.revert_now(&mut live));
        assert_eq!(dump(&live), kept);
        assert_eq!(dump(&g.persistable(&live)), kept);
    }

    #[test]
    fn refresh_extends_the_deadline_but_keeps_the_first_snapshot() {
        let before = Config::default();
        let mut live = before.clone();
        dramatic(&mut live);
        let t0 = Instant::now();
        let mut g = RevertGuard::default();
        g.arm_or_refresh(&before, t0);
        g.arm_or_refresh(&live, t0 + Duration::from_secs(10));
        assert!(!g.expired(t0 + REVERT_AFTER));
        assert!(g.revert_now(&mut live));
        assert_eq!(dump(&live), dump(&before));
    }

    #[test]
    fn revert_spares_unrelated_edits_and_settles_when_undone_by_hand() {
        let before = Config::default();
        let mut live = before.clone();
        let mut g = RevertGuard::default();
        live.bar_height = 56;
        g.arm_or_refresh(&before, Instant::now());
        live.theme = ThemeName::Nord;
        g.settle(&live);
        assert!(g.is_active());
        assert_eq!(g.persistable(&live).theme, ThemeName::Nord);
        assert!(g.revert_now(&mut live));
        assert_eq!((live.bar_height, live.theme), (before.bar_height, ThemeName::Nord));

        g.arm_or_refresh(&before, Instant::now());
        g.settle(&live);
        assert!(!g.is_active());
    }

    #[test]
    fn reset_look_reverts_as_one_and_spares_the_bar_layout() {
        let t0 = Instant::now();
        let mut before = Config::default();
        (before.theme, before.opacity) = (ThemeName::Snow, 0.8);
        (before.appearance.accent, before.appearance.custom_accent) = (AccentChoice::Custom, "#E0457B".into());
        before.typography.base_font_size = 15.0;
        schema::apply_layout_preset(&mut before.bar_layout, "telemetry");
        let mut live = before.clone();
        assert!(!look_is_default(&live) && reset_look(&mut live) && look_is_default(&live));
        assert!(!reset_look(&mut live), "second reset is a no-op");
        assert_eq!(live.bar_layout, before.bar_layout, "layout belongs to the Top bar section");
        let mut g = RevertGuard::default();
        g.arm_look(&before, t0);
        // Disk keeps the old look until Keep; a crash during the countdown keeps it too.
        assert_eq!(dump(&g.persistable(&live)), dump(&before));
        g.settle(&live);
        assert!(g.is_active());
        // An unrelated edit during the countdown survives the revert.
        live.show_seconds = !before.show_seconds;
        assert!(g.auto_revert_if_expired(t0 + REVERT_AFTER, &mut live));
        assert_eq!((live.theme, live.appearance.accent, live.opacity), (ThemeName::Snow, AccentChoice::Custom, 0.8));
        assert_eq!(live.typography.base_font_size, 15.0);
        assert_ne!(live.show_seconds, before.show_seconds);
        // Keep commits the defaults; restoring the old look by hand settles the guard.
        let mut live = before.clone();
        reset_look(&mut live);
        g.arm_look(&before, t0);
        assert!(g.keep() && look_is_default(&live));
        g.arm_look(&before, t0);
        g.settle(&before);
        assert!(!g.is_active());
    }

    /// Native software-D2D render of the Appearance section for the new themes and accents at
    /// compact / pointer / large sizes; PNGs land in `AETHER_DISPLAY_PROOFS` when it is set.
    #[test]
    fn native_appearance_themes_accents_and_hit_targets() {
        use super::super::{build, Field, SettingsState};
        use aether_types::DesignTokens;
        use aether_ui::{gfx::Gfx, present::RetainedSurface, scene::hit_test};
        let gfx = Gfx::new().unwrap();
        let mut st = SettingsState::default();
        st.go(schema::section_index("appearance").unwrap());
        st.motion.set_animate(false);
        let custom = schema::index_of("appearance.custom_accent").unwrap();
        for (theme, accent, tag) in [
            (ThemeName::Hearth, AccentChoice::Theme, "hearth"),
            (ThemeName::Snow, AccentChoice::Theme, "snow"),
            (ThemeName::Snow, AccentChoice::Custom, "snow-custom"),
            (ThemeName::Glacier, AccentChoice::Ice, "glacier-ice"),
            (ThemeName::Snow, AccentChoice::Frost, "snow-frost"),
            (ThemeName::Slate, AccentChoice::Rose, "slate-rose"),
        ] {
            let mut cfg = Config { theme, ..Config::default() };
            cfg.desktop.first_run_banner_dismissed = true;
            cfg.appearance.accent = accent;
            for (size, dpi, scale, mode) in [((720., 640.), 96, 0.85, "compact"), ((880., 640.), 144, 1., "pointer"), ((1280., 900.), 192, 1.35, "large")] {
                cfg.typography.ui_scale = scale;
                let tokens = DesignTokens::from_config(&cfg);
                let measure = |t: &str, role| gfx.measure(&tokens, t, role);
                let f = build(&st, &cfg, tokens.clone(), size, None, &measure, Instant::now());
                let hits = &f.canvas.hits;
                for act in AccentChoice::ALL.map(Act::Accent).into_iter().chain(ThemeName::all().iter().map(|t| Act::Theme(*t))) {
                    let Some(r) = hits.iter().find(|h| h.1 == act).map(|h| h.0) else {
                        // Swatches below the fold are fine at the compact size; accents never are.
                        assert!(matches!(act, Act::Theme(_)), "{tag} {mode}: {act:?} missing");
                        continue;
                    };
                    assert!(r.x >= 0.0 && r.right() <= size.0 && r.w >= 24.0 && r.h >= 24.0, "{tag} {mode}: {act:?} {r:?}");
                    if r.bottom() < f.area.viewport.bottom() && r.y > f.area.viewport.y {
                        assert_eq!(hit_test(hits, (r.x + r.w * 0.5, r.y + r.h * 0.5)), Some(act), "{tag} {mode}");
                    }
                }
                assert_eq!(hits.iter().any(|h| h.1 == Act::Focus(Field::Spec(custom))), accent == AccentChoice::Custom, "{tag} {mode}");
                let k = dpi as f32 / 96.0;
                let px = ((size.0 * k) as i32, (size.1 * k) as i32);
                let mut surf = RetainedSurface::default();
                surf.render(&gfx, px, dpi, &tokens, tokens.palette.panel_bg, &f.canvas.cmds, None).unwrap();
                if let Some(dir) = std::env::var_os("AETHER_DISPLAY_PROOFS") {
                    crate::d2d::save_review_image(&surf, px, std::path::Path::new(&dir).join(format!("appearance-{tag}-{mode}.png")));
                }
            }
        }
    }

    #[test]
    fn accent_caption_names_the_choice() {
        let mut c = Config::default();
        assert_eq!(accent_caption(&c), "Hearth accent");
        c.appearance.accent = AccentChoice::Ice;
        assert_eq!(accent_caption(&c), "Ice");
        c.appearance.accent = AccentChoice::Custom;
        assert_eq!(accent_caption(&c), "Custom #6FA8DC");
        c.appearance.custom_accent = "zz".into();
        assert!(accent_caption(&c).contains("theme accent"));
    }

    #[test]
    fn weights_snap_and_radii_clamp() {
        let mut c = Config::default();
        for (raw, want) in [(0, 300), (349, 300), (360, 400), (460, 500), (640, 600), (680, 700), (950, 700)] {
            assert!(schema::set(&mut c, "typography.weight", &SettingValue::Int(raw)));
            assert_eq!(c.typography.weight, want, "{raw}");
        }
        for (id, lo, hi) in
            [("appearance.corner_radius", 0.0, 16.0), ("appearance.pill_radius", 0.0, 14.0), ("bar_height", 24.0, 56.0)]
        {
            for (raw, want) in [(-99.0, lo), (999.0, hi)] {
                assert!(schema::set(&mut c, id, &SettingValue::Float(raw)));
                assert_eq!(schema::number(&schema::get(&c, id).unwrap()), Some(want), "{id}");
            }
        }
        assert!(schema::set(&mut c, "typography.ui_scale", &SettingValue::Float(0.85 + 6.0 * 0.05)));
        assert_eq!(c.typography.ui_scale, 1.15);
    }

    #[test]
    fn taskbar_mode_is_owned_by_confirm_not_the_revert_guard() {
        let before = Config::default();
        for mode in [TaskbarMode::AutoHide, TaskbarMode::Replace] {
            let mut after = before.clone();
            after.desktop.taskbar_mode = mode;
            assert!(!guarded_differs(&before, &after), "{mode:?} must not arm the 15 s guard");
            // A guard armed by another field never reverts the taskbar mode.
            let mut g = RevertGuard::default();
            let t0 = Instant::now();
            g.arm_or_refresh(&before, t0);
            after.opacity = 0.5;
            assert!(g.revert_now(&mut after));
            assert_eq!((after.desktop.taskbar_mode, after.opacity), (mode, before.opacity));
        }
    }

    #[test]
    fn the_banner_claim_holds_for_every_integration() {
        assert!(desktop_untouched(&Config::default()));
        let touch: [fn(&mut Config); 6] = [
            |c| c.desktop.taskbar_mode = TaskbarMode::AutoHide,
            |c| c.desktop.replace_win_s = true,
            |c| c.desktop.win_n_button = true,
            |c| c.replace_win_key = true,
            |c| c.hot_corners.enabled = true,
            |c| c.dock.enabled = true,
        ];
        for f in touch {
            let mut c = Config::default();
            f(&mut c);
            assert!(!desktop_untouched(&c));
        }
    }
}
