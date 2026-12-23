//! Snow's System > Power & sleep menu. Bind edits to the displayed plan.
use super::{app, show_menu, with_win, ActionId, MenuEntry, MenuOutcome, HWND};
use aether_system::power::{self, IdleTimer};
use aether_types::PowerMode;

const MENU: usize = usize::MAX - 60;
const MINUTES: [u32; 13] = [1, 2, 3, 5, 10, 15, 20, 30, 45, 60, 120, 180, 0];
const MODES: [(PowerMode, &str); 3] = [
    (PowerMode::BestEfficiency, "Best efficiency"),
    (PowerMode::Balanced, "Balanced"),
    (PowerMode::BestPerformance, "Best performance"),
];

fn duration(seconds: u32) -> String {
    match seconds {
        0 => "Never".into(),
        n if n % 3600 == 0 => format!("{} h", n / 3600),
        n if n % 60 == 0 => format!("{} min", n / 60),
        n => format!("{n} s"),
    }
}

fn row(id: u32, label: String) -> MenuEntry {
    MenuEntry::action(ActionId(id), label)
}

pub(super) fn open(h: HWND) {
    let mut list = Vec::new();
    if let Some(plan) = power::active_scheme() {
        let battery = power::battery().is_some();
        let sleep = power::caps().sleep;
        for i in 0..4 {
            let timer = IdleTimer {
                sleep: i % 2 == 1,
                battery: i >= 2,
            };
            if (timer.battery && !battery) || (timer.sleep && !sleep) {
                continue;
            }
            if let Some(value) = timer.seconds(plan) {
                let name = if timer.sleep { "Sleep" } else { "Screen off" };
                let source = if !battery {
                    ""
                } else if timer.battery {
                    " on battery"
                } else {
                    " plugged in"
                };
                list.push(row(i + 1, format!("{name}{source} · {}", duration(value))));
            }
        }
        with_win(|w| w.power_plan = Some(plan));
    }
    if let Some(current) = power::power_mode() {
        if !list.is_empty() {
            list.push(MenuEntry::Separator);
        }
        for (i, (mode, name)) in MODES.iter().enumerate() {
            let suffix = if *mode == current { " · Current" } else { "" };
            list.push(row(10 + i as u32, format!("{name}{suffix}")));
        }
    }
    if !list.is_empty() {
        list.push(MenuEntry::Separator);
    }
    list.push(row(20, "Advanced power settings in Windows".into()));
    show_menu(h, list, MENU, (224., 76.));
}

pub(super) fn handle(h: HWND, spec: usize, outcome: Option<&MenuOutcome>) -> bool {
    if spec != MENU {
        return false;
    }
    let Some(MenuOutcome::Activated(ActionId(id))) = outcome else {
        return true;
    };
    match *id {
        0 => open(h),
        1..=4 => {
            let i = *id - 1;
            let timer = IdleTimer {
                sleep: i % 2 == 1,
                battery: i >= 2,
            };
            let Some(plan) = with_win(|w| w.power_plan).flatten() else {
                return true;
            };
            let current = timer.seconds(plan);
            with_win(|w| w.power_timer = Some((plan, timer)));
            let mut list = vec![row(0, "Back to Power & sleep".into()), MenuEntry::Separator];
            for (j, m) in MINUTES.iter().enumerate() {
                let suffix = if current == Some(m * 60) {
                    " · Current"
                } else {
                    ""
                };
                list.push(row(100 + j as u32, format!("{}{suffix}", duration(m * 60))));
            }
            show_menu(h, list, MENU, (224., 76.));
        }
        10..=12 => {
            let mode = MODES[(*id - 10) as usize].0;
            app::shared().run_shell(move || {
                power::set_power_mode(mode).map(|_| "Power mode updated".into())
            });
        }
        20 => app::open_target("ms-settings:powersleep".into()),
        n if n >= 100 => {
            if let (Some(&m), Some((plan, timer))) = (
                MINUTES.get((n - 100) as usize),
                with_win(|w| w.power_timer.take()).flatten(),
            ) {
                app::shared().run_shell(move || timer.set(plan, m).map(|_| "Timer updated".into()));
            }
        }
        _ => {}
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_timer_labels() {
        assert_eq!(duration(0), "Never");
        assert_eq!(duration(90), "90 s");
        assert_eq!(duration(900), "15 min");
        assert_eq!(duration(7200), "2 h");
        assert!(MINUTES.iter().all(|m| *m <= 1440));
    }
}
