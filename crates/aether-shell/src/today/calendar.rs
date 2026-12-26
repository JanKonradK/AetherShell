//! The local calendar in Today. Dates are civil days, independent of DST.
use super::*;
use chrono::{Datelike, Days, Months, NaiveDate};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_DOWN, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_UP,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Calendar {
    pub collapsed: bool,
    pub(super) selected: Option<NaiveDate>,
}

impl Calendar {
    fn date(self, today: NaiveDate) -> NaiveDate {
        self.selected.unwrap_or(today)
    }

    fn select(&mut self, date: NaiveDate, today: NaiveDate) {
        self.selected = (date != today).then_some(date);
        self.collapsed = false;
    }

    pub fn apply(&mut self, action: TodayAction, today: NaiveDate) {
        let d = self.date(today);
        match action {
            TodayAction::Fold => self.collapsed = !self.collapsed,
            TodayAction::Date(day) => self.select(day, today),
            TodayAction::Month(forward) => {
                let next = if forward { d.checked_add_months(Months::new(1)) } else { d.checked_sub_months(Months::new(1)) };
                if let Some(day) = next {
                    self.select(day, today);
                }
            }
            _ => {}
        }
    }

    pub fn key(self, key: u16, today: NaiveDate) -> Option<TodayAction> {
        let d = self.date(today);
        let change = match VIRTUAL_KEY(key) {
            VK_PRIOR => return Some(TodayAction::Month(false)),
            VK_NEXT => return Some(TodayAction::Month(true)),
            VK_HOME => return Some(TodayAction::Date(today)),
            VK_RETURN if self.collapsed => return Some(TodayAction::Fold),
            VK_RETURN => return Some(TodayAction::CopyDate(d)),
            VK_LEFT => d.pred_opt(),
            VK_RIGHT => d.succ_opt(),
            VK_UP => d.checked_sub_days(Days::new(7)),
            VK_DOWN => d.checked_add_days(Days::new(7)),
            _ => None,
        };
        change.map(TodayAction::Date)
    }

    pub fn draw(
        self,
        c: &mut Canvas<TodayAction>,
        y: f32,
        today: NaiveDate,
        press: &PressFeedback<u64>,
    ) -> f32 {
        let pal = c.pal;
        let d = self.date(today);
        let h = (c.tokens.body_size * 1.9).ceil().max(32.);
        let end = PAD + IW;
        let fold = Rect::new(end - 32., y, 32., h);
        let icon = if self.collapsed { "\u{E70D}" } else { "\u{E70E}" };
        icon_button(c, press, fold, icon, Some(TodayAction::Fold));
        if self.collapsed {
            let r = Rect::new(PAD, y, IW - 36., h);
            c.text(r, today.format("%a, %-d %B").to_string(), FontRole::Title, pal.text, Align::Left);
            c.hit(r, TodayAction::Fold);
            return y + h;
        }
        let next = Rect::new(fold.x - 36., y, 32., h);
        let prev = Rect::new(next.x - 36., y, 32., h);
        let title = Rect::new(PAD, y, prev.x - PAD - 4., h);
        let month = if c.tokens.body_size > 16. { "%b %Y" } else { "%B %Y" };
        c.text(title, d.format(month).to_string(), FontRole::Title, pal.text, Align::Left);
        icon_button(c, press, prev, "\u{E76B}", Some(TodayAction::Month(false)));
        icon_button(c, press, next, "\u{E76C}", Some(TodayAction::Month(true)));

        let row_h = (c.tokens.body_size * 1.75).ceil().max(28.);
        let grid = Rect::new(PAD, y + h + 8., IW, row_h * 7. + 12.);
        let paper = c.tokens.theme == aether_types::ThemeName::Hearth && !aether_ui::frost::wanted(&c.tokens);
        if paper {
            let p = aether_types::HEARTH_PAPER;
            c.grad(grid, 12., p.panel_bg, p.bar_bg, true);
        } else { group(c, grid); }
        let ink = if paper { aether_types::HEARTH_PAPER } else { pal };
        let cell = |i: u32, row: u32| {
            let w = (IW - 12.) / 7.;
            Rect::new(PAD + 6. + i as f32 * w, grid.y + 6. + row as f32 * row_h, w, row_h)
        };
        for (i, label) in ["M", "T", "W", "T", "F", "S", "S"].iter().enumerate() {
            c.text(cell(i as u32, 0), *label, FontRole::Small, ink.readable_muted(ink.pill_bg), Align::Center);
        }
        let first = d.with_day(1).unwrap();
        let start = first.weekday().num_days_from_monday();
        // Fill all six weeks so month boundaries are visible and adjacent dates
        // are one click away. The month's navigation controls never shift.
        for n in 0..42u32 {
            let date = if n < start {
                first.checked_sub_days(Days::new((start - n) as u64))
            } else {
                first.checked_add_days(Days::new((n - start) as u64))
            };
            let Some(date) = date else { continue };
            let r = cell(n % 7, n / 7 + 1);
            let selected = date == d;
            let mark = r.inset(3., 1.);
            if selected {
                c.fill(mark, 8., pal.accent);
                // Keep the selected date distinct even for a cream custom accent.
                if paper && aether_types::ThemePalette::contrast_ratio(pal.accent, ink.panel_bg) < 1.35 {
                    c.fill(Rect::new(mark.x + 5., mark.bottom() - 3., mark.w - 10., 2.), 0., ink.accent);
                }
            } else if c.hovered(&r) {
                c.fill(mark, 8., ink.pill_hover);
            }
            if date == today && !selected {
                c.fill(Rect::new(r.x + (r.w - 12.) / 2., r.bottom() - 3., 12., 2.), 0., ink.accent);
            }
            let ink = if selected { c.tokens.on_accent } else if date.month() == d.month() { ink.text } else { ink.readable_muted(ink.pill_bg) };
            c.text(r, date.day().to_string(), if selected { FontRole::BodyBold } else { FontRole::Body }, ink, Align::Center);
            c.hit(r, TodayAction::Date(date));
        }
        let line = Rect::new(PAD, grid.bottom() + 4., IW, h);
        let copy = Rect::new(end - 40., line.y, 40., h);
        let home = Rect::new(copy.x - 80., line.y, 76., h);
        if d != today {
            Button::new("Today", ButtonStyle::Ghost).draw(c, home, Some(TodayAction::Date(today)));
        }
        let label = if d == today { "Today · %a %-d %b" } else { "%a %-d %b" };
        let right = if d == today { copy.x } else { home.x };
        c.text(Rect { w: right - PAD, ..line }, d.format(label).to_string(), FontRole::Body, pal.text, Align::Left);
        icon_button(c, press, copy, "\u{E8C8}", Some(TodayAction::CopyDate(d)));
        line.bottom()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leap_days_month_end_keyboard_and_return_to_today() {
        let today = NaiveDate::from_ymd_opt(2024, 1, 31).unwrap();
        let mut cal = Calendar::default();
        for (key, want) in [(VK_NEXT, "2024-02-29"), (VK_RIGHT, "2024-03-01"), (VK_UP, "2024-02-23"), (VK_HOME, "2024-01-31")] {
            cal.apply(cal.key(key.0, today).unwrap(), today);
            assert_eq!(cal.date(today).to_string(), want);
        }
        assert_eq!(cal.key(VK_RETURN.0, today), Some(TodayAction::CopyDate(today)));
        cal.apply(TodayAction::Fold, today);
        assert!(cal.collapsed);
        cal.apply(cal.key(VK_RETURN.0, today).unwrap(), today);
        assert_eq!(cal, Calendar::default());
    }
}
