//! System ▸ Display: resolution, refresh rate, orientation and main display through
//! `aether_system::display` (CDS_TEST first), each wrapped in a 15 s Keep/Revert that restores the
//! per-device `DEVMODEW` snapshot on timeout, Revert, Esc or close; brightness through
//! `aether_system::brightness`. DPI scale has no documented API, so it is a deep link only.

use std::time::Instant;

use aether_system::display::{DisplayInfo, DisplayMode, DisplaySnapshot, Orientation};
use aether_types::DisplayBrightness;
use aether_ui::widgets::ButtonStyle;

use super::jobs::Job;
use super::{card, note, Link, MenuItem, MenuKind, Pick, Row, SysAct, SysSlider, SysState, Trail};
use crate::settings_ui::appearance::REVERT_AFTER;
use crate::settings_ui::{Act, Ui};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Data {
    pub displays: Vec<DisplayInfo>,
    pub brightness: Vec<DisplayBrightness>,
}

pub fn probe() -> Data {
    Data { displays: aether_system::display::list(), brightness: aether_system::brightness::list() }
}

/// Keep/Revert of a display change. The first snapshot wins, so several changes inside one window
/// all roll back to where the user started.
#[derive(Debug, Default)]
pub struct DisplayGuard {
    armed: Option<(Box<DisplaySnapshot>, Instant)>,
}

impl DisplayGuard {
    pub fn arm(&mut self, snapshot: Box<DisplaySnapshot>, now: Instant) {
        let deadline = now + REVERT_AFTER;
        match &mut self.armed {
            Some((_, d)) => *d = deadline,
            None => self.armed = Some((snapshot, deadline)),
        }
    }

    pub fn is_active(&self) -> bool {
        self.armed.is_some()
    }

    pub fn seconds_left(&self, now: Instant) -> u32 {
        self.armed.as_ref().map_or(0, |a| a.1.saturating_duration_since(now).as_secs_f32().ceil() as u32)
    }

    pub fn expired(&self, now: Instant) -> bool {
        self.armed.as_ref().is_some_and(|a| now >= a.1)
    }

    /// Keep: the new mode stays.
    pub fn keep(&mut self) -> bool {
        self.armed.take().is_some()
    }

    /// Revert (or timeout / Esc / close): the snapshot to restore.
    pub fn take(&mut self) -> Option<Box<DisplaySnapshot>> {
        self.armed.take().map(|a| a.0)
    }
}

/// A finished apply: the snapshot arms the guard; an error is shown.
pub(super) fn applied(r: Result<DisplaySnapshot, String>, out: &mut Option<Box<DisplaySnapshot>>) -> Option<(String, bool)> {
    match r {
        Ok(snap) => {
            *out = Some(Box::new(snap));
            None
        }
        Err(e) => Some((e, false)),
    }
}

fn selected(sys: &SysState) -> Option<&DisplayInfo> {
    let d = sys.display.as_ref()?;
    d.displays.get(sys.monitor.min(d.displays.len().saturating_sub(1)))
}

/// Distinct resolutions, largest first.
pub fn resolutions(info: &DisplayInfo) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for m in &info.modes {
        if !out.contains(&(m.width, m.height)) {
            out.push((m.width, m.height));
        }
    }
    out.sort_by(|a, b| (b.0 * b.1).cmp(&(a.0 * a.1)).then(b.0.cmp(&a.0)));
    out
}

/// Refresh rates of the current resolution, highest first.
pub fn refreshes(info: &DisplayInfo) -> Vec<u32> {
    let mut out: Vec<u32> = info
        .modes
        .iter()
        .filter(|m| (m.width, m.height) == (info.current.width, info.current.height))
        .map(|m| m.refresh_hz)
        .collect();
    out.sort_unstable_by(|a, b| b.cmp(a));
    out.dedup();
    out
}

/// The mode for a resolution: the current refresh rate when supported, else the highest.
pub fn mode_for(info: &DisplayInfo, (w, h): (u32, u32)) -> Option<DisplayMode> {
    let same = |m: &&DisplayMode| (m.width, m.height) == (w, h);
    info.modes
        .iter()
        .filter(same)
        .find(|m| m.refresh_hz == info.current.refresh_hz)
        .or_else(|| info.modes.iter().filter(same).max_by_key(|m| m.refresh_hz))
        .copied()
}

const ORIENTATIONS: [(Orientation, &str); 4] = [
    (Orientation::Landscape, "Landscape"),
    (Orientation::Portrait, "Portrait"),
    (Orientation::LandscapeFlipped, "Landscape (flipped)"),
    (Orientation::PortraitFlipped, "Portrait (flipped)"),
];

fn orientation_label(o: Orientation) -> &'static str {
    ORIENTATIONS.iter().find(|x| x.0 == o).map_or("Landscape", |x| x.1)
}

fn res_label((w, h): (u32, u32)) -> String {
    format!("{w} \u{D7} {h}")
}

pub(super) fn resolution_job(sys: &SysState, i: usize) -> Option<Job> {
    let info = selected(sys)?;
    let mode = mode_for(info, *resolutions(info).get(i)?)?;
    (mode != info.current).then(|| Job::DisplayMode(info.device.clone(), mode))
}

pub(super) fn refresh_job(sys: &SysState, i: usize) -> Option<Job> {
    let info = selected(sys)?;
    let hz = *refreshes(info).get(i)?;
    let mode = DisplayMode { refresh_hz: hz, ..info.current };
    (mode != info.current).then(|| Job::DisplayMode(info.device.clone(), mode))
}

pub(super) fn orientation_job(sys: &SysState, i: usize) -> Option<Job> {
    let info = selected(sys)?;
    let o = ORIENTATIONS.get(i)?.0;
    (o != info.orientation).then(|| Job::DisplayOrientation(info.device.clone(), o))
}

pub(super) fn make_primary(sys: &SysState) -> Option<Job> {
    let info = selected(sys)?;
    (!info.primary).then(|| Job::DisplayPrimary(info.device.clone()))
}

pub(super) fn menu(sys: &SysState, kind: MenuKind) -> Vec<MenuItem> {
    let Some(d) = sys.display.as_ref() else { return Vec::new() };
    let Some(info) = selected(sys) else { return Vec::new() };
    match kind {
        MenuKind::Monitor => d
            .displays
            .iter()
            .enumerate()
            .map(|(i, x)| MenuItem::choice(x.name.clone(), Pick::Monitor(i as u8), i == sys.monitor))
            .collect(),
        MenuKind::Resolution => resolutions(info)
            .into_iter()
            .enumerate()
            .map(|(i, r)| {
                let now = r == (info.current.width, info.current.height);
                MenuItem::choice(res_label(r), Pick::Resolution(i as u16), now)
            })
            .collect(),
        MenuKind::Refresh => refreshes(info)
            .into_iter()
            .enumerate()
            .map(|(i, hz)| MenuItem::choice(format!("{hz} Hz"), Pick::Refresh(i as u16), hz == info.current.refresh_hz))
            .collect(),
        MenuKind::Orientation => ORIENTATIONS
            .iter()
            .enumerate()
            .map(|(i, (o, label))| MenuItem::choice(*label, Pick::Orientation(i as u8), *o == info.orientation))
            .collect(),
        _ => Vec::new(),
    }
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    let Some(d) = ui.st.sys.display.clone() else {
        note(ui, "Reading your displays\u{2026}");
        return scale_link(ui);
    };
    let Some(info) = selected(&ui.st.sys).cloned() else {
        note(ui, "No display could be read.");
        return scale_link(ui);
    };
    let mut rows = Vec::new();
    if d.displays.len() > 1 {
        rows.push(Row::new("Display", Trail::Picker(info.name.clone(), MenuKind::Monitor)));
    }
    let res = (info.current.width, info.current.height);
    rows.push(
        Row::new("Resolution", Trail::Picker(res_label(res), MenuKind::Resolution)).spec("system.display.resolution"),
    );
    rows.push(
        Row::new("Refresh rate", Trail::Picker(format!("{} Hz", info.current.refresh_hz), MenuKind::Refresh))
            .spec("system.display.refresh"),
    );
    rows.push(
        Row::new("Orientation", Trail::Picker(orientation_label(info.orientation).into(), MenuKind::Orientation))
            .spec("system.display.orientation"),
    );
    if d.displays.len() > 1 {
        let row = match info.primary {
            true => Row::new("Main display", Trail::None).detail("This is your main display"),
            false => Row::new(
                "Make this my main display",
                Trail::Button("Make main", ButtonStyle::Secondary, Act::Sys(SysAct::MakePrimary)),
            ),
        };
        rows.push(row.spec("system.display.primary"));
    }
    card(ui, &info.name, &rows);

    let rows: Vec<Row<'_>> = d
        .brightness
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let row = Row::new(b.name.to_string(), Trail::Slider(SysSlider::Brightness(i as u8)));
            if i == 0 { row.spec("system.display.brightness") } else { row }
        })
        .collect();
    card(ui, "Brightness", &rows);
    scale_link(ui);
}

/// Tertiary exit: DPI scale lives in Windows Settings (no documented API to set it).
fn scale_link(ui: &mut Ui<'_>) {
    let label = "Scale & layout in Windows \u{203A}";
    let row = Row::new("Text and app size", Trail::Button(label, ButtonStyle::Ghost, Act::Sys(SysAct::Link(Link::Scale))))
        .spec("system.display.scale");
    card(ui, "", &[row]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_ui::system::tests::sample;
    use std::time::Duration;

    #[test]
    fn pickers_list_distinct_modes_and_skip_no_ops() {
        let mut sys = sample();
        let info = selected(&sys).unwrap().clone();
        assert_eq!(resolutions(&info), [(2560, 1440), (1920, 1080)]);
        assert_eq!(refreshes(&info), [144, 60]);
        assert!(resolution_job(&sys, 0).is_none(), "already 2560x1440");
        match resolution_job(&sys, 1) {
            Some(Job::DisplayMode(dev, m)) => {
                assert_eq!(dev, info.device);
                assert_eq!((m.width, m.height, m.refresh_hz), (1920, 1080, 144), "keeps 144 Hz");
            }
            _ => panic!("mode job"),
        }
        assert!(matches!(refresh_job(&sys, 1), Some(Job::DisplayMode(_, m)) if m.refresh_hz == 60));
        assert!(orientation_job(&sys, 0).is_none());
        assert!(matches!(orientation_job(&sys, 1), Some(Job::DisplayOrientation(_, Orientation::Portrait))));
        assert!(make_primary(&sys).is_some());
        sys.monitor = 1;
        assert!(make_primary(&sys).is_none(), "already the main display");
        let checked: Vec<bool> = menu(&sys, MenuKind::Monitor).iter().map(|m| m.checked).collect();
        assert_eq!(checked, [false, true]);
    }

    #[test]
    fn guard_keeps_the_first_snapshot_and_expires_after_15_s() {
        let t0 = Instant::now();
        let mut g = DisplayGuard::default();
        let first = DisplaySnapshot { devices: vec![DisplayInfo { device: "A".into(), ..Default::default() }] };
        g.arm(Box::new(first.clone()), t0);
        g.arm(Box::default(), t0 + Duration::from_secs(5));
        assert_eq!(g.seconds_left(t0 + Duration::from_secs(5)), 15);
        assert!(!g.expired(t0 + Duration::from_secs(19)) && g.expired(t0 + Duration::from_secs(20)));
        assert_eq!(g.take().as_deref(), Some(&first));
        assert!(!g.is_active() && g.take().is_none() && !g.keep());
    }
}
