//! System ▸ About & defaults: Windows version and hardware, the Full Shell health checklist, the
//! read-only Windows-key policy viewer (`aether_system::policy`, never edited) and default apps.
//!
//! M1 registers nothing: Windows owns the `UserChoice` hash, so the page only opens Windows' own
//! Default apps page (`assoc` registration arrives with Aether Photos / Video).

use aether_system::display::{HardwareSummary, OsVersion};
use aether_types::WinKeysPolicy;
use aether_ui::widgets::ButtonStyle;

use super::{bytes, card, note, Link, Row, SysAct, Trail};
use crate::settings_ui::sections::{full_shell_health, health_lines, policy_applies};
use crate::settings_ui::{Act, Ui};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Data {
    pub os: OsVersion,
    pub hw: HardwareSummary,
    pub policy: WinKeysPolicy,
}

pub fn probe() -> Data {
    Data {
        os: aether_system::display::os_version(),
        hw: aether_system::display::hardware_summary(),
        policy: aether_system::policy::win_keys_policy(),
    }
}

fn set(on: bool) -> String {
    if on { "Set".into() } else { "Not set".into() }
}

/// Read-only policy rows; values are shown, never changed.
pub fn policy_rows(p: &WinKeysPolicy) -> Vec<(&'static str, String)> {
    let hotkeys = match p.disabled_hotkeys.trim() {
        "" => "None".to_string(),
        keys => keys.chars().map(|c| format!("Win+{c}")).collect::<Vec<_>>().join(", "),
    };
    vec![
        ("NoWinKeys for you", set(p.hkcu_no_win_keys)),
        ("NoWinKeys for everyone", set(p.hklm_no_win_keys)),
        ("Turned-off Win shortcuts", hotkeys),
    ]
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    let st = ui.st;
    match st.sys.about.as_deref() {
        None => note(ui, "Reading this PC\u{2026}"),
        Some(d) => {
            let mut cpu = d.hw.cpu.clone();
            if d.hw.logical_cores > 0 {
                cpu = format!("{cpu} \u{B7} {} threads", d.hw.logical_cores);
            }
            let rows = [
                Row::new("Device name", Trail::Value(d.hw.device_name.clone())).spec("system.about.device"),
                Row::new("Windows", Trail::None).detail(d.os.summary()),
                Row::new("Processor", Trail::None).detail(cpu),
                Row::new("Memory", Trail::Value(bytes(d.hw.ram_bytes))),
            ];
            card(ui, "This PC", &rows);
        }
    }

    // Full Shell: one summary row, then the live checklist (with its fixes) when it asks for anything.
    let lines = st.health.as_ref().map(|h| health_lines(ui.cfg, h)).unwrap_or_default();
    let failing = lines.iter().filter(|l| !l.ok).count();
    let summary = match (lines.is_empty(), failing) {
        (true, _) => "Not in use".to_string(),
        (false, 0) => "Everything Full Shell asks for is working".to_string(),
        (false, 1) => "1 part needs attention".to_string(),
        (false, n) => format!("{n} parts need attention"),
    };
    card(ui, "", &[Row::new("Full Shell", Trail::None).detail(summary).spec("system.about.health")]);
    full_shell_health(ui);

    let policy = st.sys.about.as_ref().map(|d| d.policy.clone()).unwrap_or_default();
    let copy = policy_applies(&policy);
    let mut rows: Vec<Row<'_>> = policy_rows(&policy)
        .into_iter()
        .enumerate()
        .map(|(i, (title, value))| {
            let row = Row::new(title, Trail::Value(value));
            if i == 0 { row.spec("system.about.policy") } else { row }
        })
        .collect();
    if copy {
        rows.push(
            Row::new("Where it is set", Trail::Button("Copy path", ButtonStyle::Secondary, Act::CopyPolicyPath))
                .detail("Review it yourself; AetherShell never changes it"),
        );
    }
    card(ui, "Windows key policy", &rows);

    let link = Act::Sys(SysAct::Link(Link::DefaultApps));
    card(
        ui,
        "Defaults",
        &[Row::new("Default apps", Trail::Button("Open Windows default apps \u{203A}", ButtonStyle::Secondary, link))
            .detail("Windows decides which app opens each file type")
            .spec("system.about.defaults")],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_viewer_shows_values_in_plain_words() {
        let p = WinKeysPolicy { hklm_no_win_keys: true, disabled_hotkeys: "RE".into(), ..Default::default() };
        let rows = policy_rows(&p);
        assert_eq!(rows[0].1, "Not set");
        assert_eq!(rows[1].1, "Set");
        assert_eq!(rows[2].1, "Win+R, Win+E");
        assert_eq!(policy_rows(&WinKeysPolicy::default())[2].1, "None");
    }
}
