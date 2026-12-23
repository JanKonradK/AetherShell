//! User startup preferences. Enumerating shortcuts happens off the UI thread.
use super::*;

pub(super) fn draw(ui: &mut Ui<'_>) {
    let (s, p) = (ui.s(), ui.c.pal);
    let r = ui.take(ui.control_h(), 12. * s);
    let back = Rect::new(r.x, r.y, 36. * s, r.h);
    Button::new("", ButtonStyle::Ghost).icon("\u{E72B}").draw(&mut ui.c, back, Some(Act::Section(ui.st.section)));
    ui.c.text(Rect::new(back.right() + 8. * s, r.y, r.w - 44. * s, r.h), "Startup apps", FontRole::Title, p.text, Align::Left);
    let entries = ui.st.startup.as_deref().unwrap_or_default();
    if entries.is_empty() {
        ui.note(if ui.st.startup_loading { "Checking startup apps…" } else { "No startup apps found" });
        return;
    }
    for writable in [true, false] {
        let rows = entries.iter().enumerate().filter(|(_, e)| e.source.user_writable() == writable);
        let count = rows.clone().count();
        if count == 0 { continue; }
        ui.group(if writable { "Open when I sign in" } else { "Managed by an administrator" });
        let h = ui.row_h(false);
        let group = ui.take(h * count as f32, 0.);
        ui.c.fill(group, ui.c.tokens.corner_radius, p.pill_bg);
        for (n, (i, entry)) in rows.enumerate() {
            let r = Rect::new(group.x, group.y + n as f32 * h, group.w, h).inset(ROW_PAD * s, 0.);
            let (w, th) = Toggle::size(&ui.c.tokens);
            let name = if entry.name == "AetherShell" { "Snow" } else { entry.name.trim_end_matches(".lnk") };
            ui.c.text(Rect { w: r.w - w - 24. * s, ..r }, name, FontRole::Body, p.text, Align::Left);
            if writable {
                ui.toggle(entry.enabled, Rect::new(r.right() - w, r.y + (h - th) * 0.5, w, th), Act::StartupToggle(i));
            } else {
                ui.c.text(Rect::new(r.right() - w, r.y, w, h), if entry.enabled { "On" } else { "Off" }, FontRole::Small, p.muted, Align::Right);
            }
        }
    }
}
