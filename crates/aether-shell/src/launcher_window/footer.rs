//! 44 DIP footer shared by both launcher modes.
//!
//! Left: a squircle avatar with the user's initials (never a circle) and the Windows user name;
//! a live toast or the idle glance takes the name's place. Right: `Windows ▾` (settings pages),
//! `Aether ⚙` (AetherShell Settings) and `Power ⏻` (power menu through `power_ui`).

use aether_launcher::system_settings::{ALL_SETTINGS, QUICK_PAGES};
use aether_types::{LauncherAction, PowerCaps};

use super::{LaunchHit, LauncherView, MenuCmd, MenuModel, Rect, FOOTER_H, FOOTER_Y, M, WIDTH};
use crate::power_ui;
use crate::scene::{Align, Canvas, Font};

/// Avatar side; its radius stays under `0.4 * side`.
pub const AVATAR: f32 = 28.0;
const AVATAR_RADIUS: f32 = 8.0;
const BUTTON_H: f32 = 28.0;
const BUTTON_PAD: f32 = 10.0;
const GLYPH_W: f32 = 16.0;
/// Muted footer row shown while every OS replacement is off (opens Settings ▸ Quick setup).
pub const COMPANION_LABEL: &str = "Desktop: Companion \u{203A}";

/// Footer buttons, right to left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FooterButton {
    Windows,
    Aether,
    Power,
}

impl FooterButton {
    pub const ALL: [FooterButton; 3] = [FooterButton::Windows, FooterButton::Aether, FooterButton::Power];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Windows => "Windows",
            Self::Aether => "Aether",
            Self::Power => "Power",
        }
    }

    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Windows => "\u{E70D}",
            Self::Aether => "\u{E713}",
            Self::Power => "\u{E7E8}",
        }
    }

    pub const fn hit(self) -> LaunchHit {
        match self {
            Self::Windows => LaunchHit::FooterWindows,
            Self::Aether => LaunchHit::FooterAether,
            Self::Power => LaunchHit::FooterPower,
        }
    }
}

/// Windows user name (`%USERNAME%`), never a path. Read once per process: paints reuse it.
pub fn user_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| name_from(std::env::var("USERNAME").ok()))
}

fn name_from(raw: Option<String>) -> String {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "You".into())
}

/// Up to two initials: first letters of the first two words, else the first two letters.
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| c.is_whitespace() || c == '.' || c == '_' || c == '-').filter(|w| !w.is_empty()).collect();
    let picked: String = match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().filter(|c| c.is_alphanumeric()).take(2).collect(),
        [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
    };
    if picked.is_empty() {
        "?".into()
    } else {
        picked.to_uppercase()
    }
}

pub fn avatar_rect() -> Rect {
    Rect::new(M, FOOTER_Y + (FOOTER_H - AVATAR) * 0.5, AVATAR, AVATAR)
}

/// Button rects (intrinsic widths, right-aligned), in [`FooterButton::ALL`] order.
pub fn button_rects(measure: &dyn Fn(&str, Font) -> f32) -> [Rect; 3] {
    let y = FOOTER_Y + (FOOTER_H - BUTTON_H) * 0.5;
    let mut right = WIDTH - M + BUTTON_PAD * 0.5;
    let mut out = [Rect::new(0.0, 0.0, 0.0, 0.0); 3];
    for (i, b) in FooterButton::ALL.iter().enumerate().rev() {
        let w = (measure(b.label(), Font::Small).ceil() + GLYPH_W + 6.0 + 2.0 * BUTTON_PAD).round();
        out[i] = Rect::new(right - w, y, w, BUTTON_H);
        right -= w + 4.0;
    }
    out
}

/// Draws the footer: hairline, avatar + name (or toast / glance), then the three buttons.
pub(super) fn draw(c: &mut Canvas<LaunchHit>, v: &LauncherView<'_>) {
    let (pal, t) = (c.pal, v.tokens);
    c.fill(Rect::new(0.0, FOOTER_Y, WIDTH, v.hair), 0.0, super::hairline(&pal));

    let buttons = button_rects(v.measure);
    for (b, r) in FooterButton::ALL.iter().zip(buttons) {
        let hovered = c.hovered(&r);
        if hovered {
            c.fill(r, t.pill_radius.min(0.4 * r.h), pal.pill_hover);
        }
        let ink = if hovered { pal.text } else { pal.muted };
        let label_w = r.w - 2.0 * BUTTON_PAD - GLYPH_W - 6.0;
        c.text(Rect::new(r.x + BUTTON_PAD, r.y, label_w, r.h), b.label(), Font::Small, ink, Align::Left);
        let glyph = Rect::new(r.right() - BUTTON_PAD - GLYPH_W, r.y, GLYPH_W, r.h);
        c.text(glyph, b.glyph(), Font::Icon, ink, Align::Center);
        c.hit(r, b.hit());
    }

    let avatar = avatar_rect();
    c.fill(avatar, AVATAR_RADIUS.min(0.4 * AVATAR), pal.pill_bg);
    c.text(avatar, initials(v.user), Font::Small, pal.text, Align::Center);
    let x = avatar.right() + 10.0;
    let mut right = buttons[0].x - 12.0;
    if v.companion && v.toast.is_none() {
        let w = ((v.measure)(COMPANION_LABEL, Font::Small).ceil() + 4.0).min(200.0);
        let r = Rect::new(right - w, FOOTER_Y + 8.0, w, FOOTER_H - 16.0);
        let ink = if c.hovered(&r) { pal.text } else { pal.muted };
        c.text(r, COMPANION_LABEL, Font::Small, ink, Align::Left);
        c.hit(r, LaunchHit::FooterDesktop);
        right = r.x - 12.0;
    }
    let room = (right - x).max(0.0);
    let line = Rect::new(x, FOOTER_Y, room, FOOTER_H);
    if let Some((msg, ok)) = v.toast {
        c.text(line, msg, Font::Small, if ok { pal.text } else { pal.warn }, Align::Left);
        return;
    }
    let name_w = ((v.measure)(v.user, Font::Ui).ceil() + 2.0).min(room);
    c.text(Rect { w: name_w, ..line }, v.user, Font::Ui, pal.text, Align::Left);
    if let Some(g) = v.glance {
        let gx = x + name_w + 12.0;
        let w = ((v.measure)(&g.text, Font::Small).ceil() + 4.0).min(x + room - gx);
        if w > 40.0 {
            let r = Rect::new(gx, FOOTER_Y + 8.0, w, FOOTER_H - 16.0);
            let ink = match g.alert {
                true => pal.warn,
                false if c.hovered(&r) => pal.text,
                false => pal.muted,
            };
            c.text(r, &*g.text, Font::Small, ink, Align::Left);
            c.hit(r, LaunchHit::Glance(g.tab));
        }
    }
}

/// `Windows ▾`: everyday settings pages, then All settings.
pub(super) fn windows_menu() -> MenuModel {
    let mut m = MenuModel::default();
    for (title, uri, glyph) in QUICK_PAGES {
        let action = LauncherAction::OpenSystemSetting(uri.to_string());
        m.push(*title, None, &glyph.to_string(), false, MenuCmd::Run { title: title.to_string(), action });
    }
    m.separator();
    let all = LauncherAction::OpenSystemSetting(ALL_SETTINGS.into());
    m.push("All settings", Some("Win+I"), "\u{E713}", false, MenuCmd::Run { title: "Settings".into(), action: all });
    m.separator();
    // Escape hatch: Windows Start for one visit, even while Full Shell freezes it.
    m.push(WINDOWS_START_LABEL, None, "\u{E782}", false, MenuCmd::WindowsStart);
    m
}

/// Escape-hatch row at the end of `Windows ▾`.
pub const WINDOWS_START_LABEL: &str = "Windows Start\u{2026}";

/// `Power ⏻`: Lock, Sleep / Hibernate when supported, Sign out…, then Restart… and Shut down….
pub(super) fn power_menu(caps: PowerCaps) -> MenuModel {
    let mut m = MenuModel::default();
    for a in power_ui::entries(caps) {
        if a == aether_types::PowerAction::Restart {
            m.separator();
        }
        m.push(power_ui::label(a), None, power_ui::glyph(a), a.needs_confirm(), MenuCmd::Power(a));
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_types::PowerAction;

    fn measure(s: &str, _: Font) -> f32 {
        s.chars().count() as f32 * 7.0
    }

    #[test]
    fn user_name_is_read_once_and_never_blank() {
        assert!(std::ptr::eq(user_name(), user_name()), "cached, not re-read per paint");
        assert_eq!(name_from(Some("  ".into())), "You");
        assert_eq!(name_from(None), "You");
        assert_eq!(name_from(Some(" Grace ".into())), "Grace");
    }

    #[test]
    fn initials_are_short_and_never_empty() {
        assert_eq!(initials("me"), "ME");
        assert_eq!(initials("Grace Hopper"), "GH");
        assert_eq!(initials("alan.t"), "AT");
        assert_eq!(initials(""), "?");
        assert_eq!(initials("!!"), "?");
    }

    #[test]
    fn buttons_are_right_aligned_and_inside_the_footer() {
        let r = button_rects(&measure);
        assert!(r[0].right() < r[1].x && r[1].right() < r[2].x);
        assert!(r[2].right() <= WIDTH - M + BUTTON_PAD);
        for b in r {
            assert!(b.y >= FOOTER_Y && b.bottom() <= FOOTER_Y + FOOTER_H);
        }
        let a = avatar_rect();
        assert!(a.right() < r[0].x && AVATAR_RADIUS <= 0.4 * a.w);
    }

    #[test]
    fn windows_menu_lists_pages_then_all_settings() {
        let m = windows_menu();
        let labels: Vec<String> = m
            .entries
            .iter()
            .filter_map(|e| match e {
                aether_ui::overlay::menu::MenuEntry::Action { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["Display", "Sound", "Network", "Bluetooth", "Mouse", "Apps", "Windows Update", "All settings", WINDOWS_START_LABEL]);
        let (hatch, pages) = m.cmds.split_last().unwrap();
        assert!(matches!(hatch, MenuCmd::WindowsStart));
        assert!(pages.iter().all(|c| matches!(c, MenuCmd::Run { action: LauncherAction::OpenSystemSetting(u), .. } if u.starts_with("ms-settings:"))));
    }

    #[test]
    fn power_menu_hides_unsupported_and_separates_restart() {
        let m = power_menu(PowerCaps::default());
        let cmds: Vec<PowerAction> = m
            .cmds
            .iter()
            .filter_map(|c| match c {
                MenuCmd::Power(a) => Some(*a),
                _ => None,
            })
            .collect();
        assert_eq!(cmds, [PowerAction::Lock, PowerAction::SignOut, PowerAction::Restart, PowerAction::Shutdown]);
        assert!(matches!(m.entries[2], aether_ui::overlay::menu::MenuEntry::Separator));
        let full = power_menu(PowerCaps { sleep: true, hibernate: true });
        assert_eq!(full.cmds.len(), 6);
    }
}
