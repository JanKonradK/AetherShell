//! System ▸ Power & storage: power plan and mode (`aether_system::power`), separate AC / DC screen
//! and sleep timeouts on the active scheme (`PowerRead/WriteACValueIndex` + `PowerSetActiveScheme`;
//! no `powercfg` spawn), drive usage (`aether_system::storage::drives`) and the `%TEMP%` (> 7 days)
//! plus Recycle Bin cleanup behind a menu and a confirmation with the exact byte count.

use aether_system::storage::{CleanupChoice, CleanupPlan, DriveInfo};
use aether_types::{PowerMode, PowerPlan};
use windows::core::GUID;
use windows::Win32::Foundation::{HLOCAL, LocalFree, ERROR_SUCCESS};
use windows::Win32::System::Power::{
    PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex, PowerSetActiveScheme, PowerWriteACValueIndex,
    PowerWriteDCValueIndex,
};

use super::jobs::Job;
use super::{bytes, card, confirm_card, grouped, note, Confirm, MenuItem, MenuKind, Pick, Row, SysState, Timeout, Trail};
use crate::settings_ui::Ui;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Data {
    pub plans: Vec<PowerPlan>,
    pub mode: Option<PowerMode>,
    /// Seconds per [`Timeout::ALL`] slot; `Some(0)` = never, `None` = unreadable.
    pub timeouts: [Option<u32>; 4],
    /// A system battery exists, so on-battery (DC) values are shown.
    pub battery: bool,
    pub drives: Vec<DriveInfo>,
    pub cleanup: Option<CleanupPlan>,
}

pub fn probe() -> Data {
    Data {
        plans: aether_system::power::plans(),
        mode: aether_system::power::power_mode(),
        timeouts: Timeout::ALL.map(read_timeout),
        battery: aether_system::power::battery().is_some(),
        drives: aether_system::storage::drives(),
        cleanup: aether_system::storage::plan_cleanup().ok(),
    }
}

const SUB_VIDEO: GUID = GUID::from_u128(0x7516b95f_f776_4464_8c53_06167f40cc99);
const VIDEO_IDLE: GUID = GUID::from_u128(0x3c0bc021_c8a8_4e07_a973_6b14cbcb2b7e);
const SUB_SLEEP: GUID = GUID::from_u128(0x238c9fa8_0aad_41ed_83f4_97be242c8f20);
const STANDBY_IDLE: GUID = GUID::from_u128(0x29f6c1db_86da_48c5_9fdb_f2b67b1f44da);

fn setting(t: Timeout) -> (GUID, GUID) {
    match t {
        Timeout::ScreenAc | Timeout::ScreenDc => (SUB_VIDEO, VIDEO_IDLE),
        Timeout::SleepAc | Timeout::SleepDc => (SUB_SLEEP, STANDBY_IDLE),
    }
}

fn ptr(g: &GUID) -> Option<*const GUID> {
    Some(std::ptr::from_ref(g))
}

/// The active scheme, freed after `f`.
fn with_active<T>(f: impl FnOnce(&GUID) -> T) -> Option<T> {
    // SAFETY: the API LocalAllocs the GUID; it is freed right after use.
    unsafe {
        let mut p: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut p) != ERROR_SUCCESS || p.is_null() {
            return None;
        }
        let out = f(&*p);
        let _ = LocalFree(Some(HLOCAL(p.cast())));
        Some(out)
    }
}

fn read_timeout(t: Timeout) -> Option<u32> {
    let (sub, set) = setting(t);
    with_active(|scheme| {
        let mut v = 0u32;
        // SAFETY: valid GUID pointers and an out u32.
        let ok = unsafe {
            if t.on_battery() {
                PowerReadDCValueIndex(None, ptr(scheme), ptr(&sub), ptr(&set), &mut v) == ERROR_SUCCESS.0
            } else {
                PowerReadACValueIndex(None, ptr(scheme), ptr(&sub), ptr(&set), &mut v) == ERROR_SUCCESS
            }
        };
        ok.then_some(v)
    })
    .flatten()
}

/// Writes one timeout on the active scheme and re-applies the scheme so it takes effect.
pub(super) fn write_timeout(t: Timeout, secs: u32) -> Result<(), String> {
    let (sub, set) = setting(t);
    with_active(|scheme| {
        // SAFETY: valid GUID pointers.
        let rc = unsafe {
            if t.on_battery() {
                PowerWriteDCValueIndex(None, scheme, ptr(&sub), ptr(&set), secs)
            } else {
                PowerWriteACValueIndex(None, scheme, ptr(&sub), ptr(&set), secs).0
            }
        };
        if rc != ERROR_SUCCESS.0 {
            return Err(format!("Windows refused to change the timeout (error {rc})"));
        }
        // SAFETY: re-activating the same scheme applies the new value.
        let rc = unsafe { PowerSetActiveScheme(None, ptr(scheme)) };
        if rc == ERROR_SUCCESS { Ok(()) } else { Err(format!("Windows refused to apply the timeout (error {})", rc.0)) }
    })
    .unwrap_or_else(|| Err("No active power plan".into()))
}

/// Timeout choices in seconds (`0` = never).
pub const TIMEOUTS: [u32; 14] = [60, 120, 180, 300, 600, 900, 1200, 1800, 2700, 3600, 7200, 10800, 18000, 0];

pub fn timeout_label(secs: u32) -> String {
    match secs {
        0 => "Never".into(),
        s if s % 3600 == 0 => match s / 3600 {
            1 => "1 hour".into(),
            h => format!("{h} hours"),
        },
        s => match s.div_ceil(60) {
            1 => "1 minute".into(),
            m => format!("{m} minutes"),
        },
    }
}

const MODES: [(PowerMode, &str); 3] = [
    (PowerMode::BestEfficiency, "Best power efficiency"),
    (PowerMode::Balanced, "Balanced"),
    (PowerMode::BestPerformance, "Best performance"),
];

fn mode_label(m: PowerMode) -> &'static str {
    MODES.iter().find(|x| x.0 == m).map_or("Balanced", |x| x.1)
}

pub(super) fn plan_job(sys: &SysState, i: usize) -> Option<Job> {
    let p = sys.power.as_ref()?.plans.get(i)?;
    (!p.active).then_some(Job::Plan(p.guid))
}

pub(super) fn mode_job(i: usize) -> Option<Job> {
    MODES.get(i).map(|m| Job::Mode(m.0))
}

pub(super) fn timeout_job(t: Timeout, i: usize) -> Option<Job> {
    TIMEOUTS.get(i).map(|s| Job::Timeout(t, *s))
}

/// Runs the confirmed cleanup; reports exactly what was freed.
pub(super) fn clean() -> Result<String, String> {
    let out = aether_system::storage::clean_with_outcome(CleanupChoice { temp: true, recycle_bin: true })?;
    let mut text = format!("Freed {} bytes ({})", grouped(out.bytes), bytes(out.bytes));
    if out.skipped > 0 {
        text.push_str(&format!("; {} files were in use", out.skipped));
    }
    Ok(text)
}

pub(super) fn menu(sys: &SysState, kind: MenuKind) -> Vec<MenuItem> {
    let Some(d) = sys.power.as_ref() else { return Vec::new() };
    match kind {
        MenuKind::Plan => d
            .plans
            .iter()
            .enumerate()
            .map(|(i, p)| MenuItem::choice(p.name.to_string(), Pick::Plan(i as u16), p.active))
            .collect(),
        MenuKind::Mode => MODES
            .iter()
            .enumerate()
            .map(|(i, (m, label))| MenuItem::choice(*label, Pick::Mode(i as u8), d.mode == Some(*m)))
            .collect(),
        MenuKind::Timeout(t) => {
            let now = d.timeouts[t as usize];
            TIMEOUTS
                .iter()
                .enumerate()
                .map(|(i, s)| MenuItem::choice(timeout_label(*s), Pick::Timeout(t, i as u8), now == Some(*s)))
                .collect()
        }
        MenuKind::Storage => match d.cleanup {
            Some(c) if c.temp_bytes + c.recycle_bytes > 0 => {
                vec![MenuItem::danger("Clean Temp & Recycle Bin\u{2026}", Pick::Clean)]
            }
            _ => vec![MenuItem::info("Nothing to clean")],
        },
        _ => Vec::new(),
    }
}

fn cleanup_detail(c: &CleanupPlan) -> String {
    format!(
        "{} in {} temp files older than 7 days \u{B7} {} in the Recycle Bin",
        bytes(c.temp_bytes),
        c.temp_files,
        bytes(c.recycle_bytes)
    )
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    let st = ui.st;
    let Some(d) = st.sys.power.as_deref() else {
        note(ui, "Reading power and storage\u{2026}");
        return;
    };
    let mut rows = Vec::new();
    if let Some(p) = d.plans.iter().find(|p| p.active) {
        rows.push(Row::new("Power plan", Trail::Picker(p.name.to_string(), MenuKind::Plan)).spec("system.power.plan"));
    }
    if let Some(m) = d.mode {
        rows.push(Row::new("Power mode", Trail::Picker(mode_label(m).into(), MenuKind::Mode)));
    }
    card(ui, "Power", &rows);

    let mut rows = Vec::new();
    for t in Timeout::ALL {
        let Some(secs) = d.timeouts[t as usize] else { continue };
        if t.on_battery() && !d.battery {
            continue;
        }
        let (title, spec) = match t {
            Timeout::ScreenAc | Timeout::ScreenDc => ("Turn off the screen after", "system.power.screen"),
            Timeout::SleepAc | Timeout::SleepDc => ("Sleep after", "system.power.sleep"),
        };
        let mut row = Row::new(title, Trail::Picker(timeout_label(secs), MenuKind::Timeout(t)));
        if d.battery {
            row = row.detail(if t.on_battery() { "On battery" } else { "Plugged in" });
        }
        if !t.on_battery() {
            row = row.spec(spec);
        }
        rows.push(row);
    }
    card(ui, "Screen and sleep", &rows);

    let mut rows: Vec<Row<'_>> = d
        .drives
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let used = if x.total_bytes == 0 { 0.0 } else { x.used_bytes() as f32 / x.total_bytes as f32 };
            let name = match x.label.trim() {
                "" => x.root.trim_end_matches('\\').to_string(),
                l => format!("{l} ({})", x.root.trim_end_matches('\\')),
            };
            let row = Row::new(name, Trail::Bar(used, used > 0.9))
                .detail(format!("{} free of {}", bytes(x.free_bytes), bytes(x.total_bytes)))
                .icon("\u{EDA2}");
            if i == 0 { row.spec("system.power.storage") } else { row }
        })
        .collect();
    let cleanup = match &d.cleanup {
        Some(c) => Row::new("Clean temporary files", Trail::More(MenuKind::Storage)).detail(cleanup_detail(c)),
        None => Row::new("Clean temporary files", Trail::None).detail("Couldn't measure the temp folder"),
    };
    rows.push(cleanup.spec("system.power.cleanup"));
    card(ui, "Storage", &rows);
    if let (Some(Confirm::Clean), Some(c)) = (&st.sys.confirm, d.cleanup) {
        let total = c.temp_bytes + c.recycle_bytes;
        confirm_card(
            ui,
            &format!("Delete {} bytes ({})?", grouped(total), bytes(total)),
            &format!("{} temp files and the Recycle Bin. This can't be undone.", c.temp_files),
            "Clean",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_ui::system::tests::sample;

    #[test]
    fn timeout_labels_read_naturally() {
        assert_eq!(timeout_label(0), "Never");
        assert_eq!(timeout_label(60), "1 minute");
        assert_eq!(timeout_label(2700), "45 minutes");
        assert_eq!(timeout_label(3600), "1 hour");
        assert_eq!(timeout_label(18000), "5 hours");
        assert_eq!(TIMEOUTS.iter().filter(|s| **s == 0).count(), 1);
    }

    #[test]
    fn menus_check_the_current_values_and_ac_dc_stay_separate() {
        let sys = sample();
        let screen_ac = menu(&sys, MenuKind::Timeout(Timeout::ScreenAc));
        assert_eq!(screen_ac.iter().find(|m| m.checked).map(|m| m.label.as_str()), Some("10 minutes"));
        let screen_dc = menu(&sys, MenuKind::Timeout(Timeout::ScreenDc));
        assert_eq!(screen_dc.iter().find(|m| m.checked).map(|m| m.label.as_str()), Some("5 minutes"));
        assert!(matches!(timeout_job(Timeout::SleepDc, 13), Some(Job::Timeout(Timeout::SleepDc, 0))));
        assert!(plan_job(&sys, 0).is_none(), "already active");
        assert!(matches!(plan_job(&sys, 1), Some(Job::Plan(g)) if g.0 == 2));
        let clean = menu(&sys, MenuKind::Storage);
        assert!(clean.len() == 1 && clean[0].danger && clean[0].pick == Some(Pick::Clean));
    }
}
