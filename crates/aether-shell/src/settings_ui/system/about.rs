//! System ▸ About & defaults: Windows version and hardware, the Full Shell health checklist, the
//! read-only Windows-key policy viewer (`aether_system::policy`, never edited) and default apps.
//!
//! "Register Aether Photos" (v6.0-M2) and "Register Aether Video" (v6.0-M3) write only
//! AetherShell's own HKCU ProgID / Capabilities entries (`aether_system::assoc`) so Windows can
//! *offer* the app; Windows owns the `UserChoice` hash, so picking the default stays on Windows'
//! Default apps page.

use aether_system::assoc::{self, AssocStatus};
use aether_system::display::{HardwareSummary, OsVersion};
use aether_types::{AppRole, WinKeysPolicy};
use aether_ui::widgets::ButtonStyle;

use super::jobs::Job;
use super::{bytes, card, note, Link, Row, SysAct, SysState, Trail};
use crate::settings_ui::sections::{full_shell_health, health_lines, policy_applies};
use crate::settings_ui::{Act, Ui};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Data {
    pub os: OsVersion,
    pub hw: HardwareSummary,
    pub policy: WinKeysPolicy,
    /// Aether Photos' HKCU default-app registration.
    pub photos: AssocStatus,
    /// Aether Video's HKCU default-app registration.
    pub video: AssocStatus,
}

pub fn probe() -> Data {
    Data {
        os: aether_system::display::os_version(),
        hw: aether_system::display::hardware_summary(),
        policy: aether_system::policy::win_keys_policy(),
        photos: assoc::status(AppRole::Photos),
        video: assoc::status(AppRole::Video),
    }
}

/// The "Register Aether Photos" toggle flips the probed registration (nothing before the probe).
pub fn photos_job(sys: &SysState) -> Option<Job> {
    sys.about.as_ref().map(|d| Job::PhotosAssoc(!d.photos.registered))
}

/// Registers (or removes) Aether Photos for [`crate::app::PHOTOS_EXTENSIONS`]. Never touches
/// `UserChoice`.
pub fn set_photos_registered(on: bool) -> Result<String, String> {
    if on {
        assoc::register(AppRole::Photos, &crate::app::PHOTOS_EXTENSIONS)
            .map(|_| "Aether Photos can now be picked in Default apps".into())
    } else {
        assoc::unregister(AppRole::Photos).map(|_| "Aether Photos is no longer offered for images".into())
    }
}

/// Detail line of the Photos row.
pub fn photos_detail(s: &AssocStatus) -> String {
    match (s.registered, s.extensions.len()) {
        (true, 1) => "Offered for 1 image type; choose it in Default apps".into(),
        (true, n) => format!("Offered for {n} image types; choose it in Default apps"),
        (false, _) => "Lets Windows offer Aether Photos for images".into(),
    }
}

/// The "Register Aether Video" toggle flips the probed registration (nothing before the probe).
pub fn video_job(sys: &SysState) -> Option<Job> {
    sys.about.as_ref().map(|d| Job::VideoAssoc(!d.video.registered))
}

/// Registers (or removes) Aether Video for [`crate::app::VIDEO_EXTENSIONS`]. Never touches
/// `UserChoice`.
pub fn set_video_registered(on: bool) -> Result<String, String> {
    if on {
        assoc::register(AppRole::Video, &crate::app::VIDEO_EXTENSIONS)
            .map(|_| "Aether Video can now be picked in Default apps".into())
    } else {
        assoc::unregister(AppRole::Video).map(|_| "Aether Video is no longer offered for videos".into())
    }
}

/// Detail line of the Video row.
pub fn video_detail(s: &AssocStatus) -> String {
    match (s.registered, s.extensions.len()) {
        (true, 1) => "Offered for 1 video type; choose it in Default apps".into(),
        (true, n) => format!("Offered for {n} video types; choose it in Default apps"),
        (false, _) => "Lets Windows offer Aether Video for videos".into(),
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
    let mut rows = Vec::with_capacity(3);
    if let Some(d) = st.sys.about.as_deref() {
        rows.push(
            Row::new("Register Aether Photos", Trail::Toggle(d.photos.registered, Act::Sys(SysAct::PhotosDefault)))
                .detail(photos_detail(&d.photos))
                .spec("system.about.photos"),
        );
        rows.push(
            Row::new("Register Aether Video", Trail::Toggle(d.video.registered, Act::Sys(SysAct::VideoDefault)))
                .detail(video_detail(&d.video)),
        );
    }
    rows.push(
        Row::new("Default apps", Trail::Button("Open Windows default apps \u{203A}", ButtonStyle::Secondary, link))
            .detail("Windows decides which app opens each file type")
            .spec("system.about.defaults"),
    );
    card(ui, "Defaults", &rows);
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

    #[test]
    fn photos_toggle_flips_the_probed_registration() {
        let mut sys = SysState::default();
        assert!(photos_job(&sys).is_none(), "nothing before the probe");
        sys.about = Some(Box::default());
        assert!(matches!(photos_job(&sys), Some(Job::PhotosAssoc(true))));
        sys.about.as_mut().unwrap().photos = AssocStatus { registered: true, extensions: vec![".png".into(), ".jpg".into()] };
        assert!(matches!(photos_job(&sys), Some(Job::PhotosAssoc(false))));
        assert_eq!(photos_detail(&sys.about.as_ref().unwrap().photos), "Offered for 2 image types; choose it in Default apps");
        assert_eq!(photos_detail(&AssocStatus::default()), "Lets Windows offer Aether Photos for images");
        // The registered set is the supported image list; never a video type (M3).
        assert_eq!(crate::app::PHOTOS_EXTENSIONS.len(), 12);
        assert!(!crate::app::PHOTOS_EXTENSIONS.iter().any(|e| [".mp4", ".mkv", ".mov"].contains(e)));
    }

    #[test]
    fn video_toggle_flips_the_probed_registration() {
        let mut sys = SysState::default();
        assert!(video_job(&sys).is_none(), "nothing before the probe");
        sys.about = Some(Box::default());
        assert!(matches!(video_job(&sys), Some(Job::VideoAssoc(true))));
        sys.about.as_mut().unwrap().video = AssocStatus { registered: true, extensions: vec![".mp4".into(), ".mkv".into()] };
        assert!(matches!(video_job(&sys), Some(Job::VideoAssoc(false))));
        assert!(matches!(photos_job(&sys), Some(Job::PhotosAssoc(true))), "independent of Photos");
        assert_eq!(video_detail(&sys.about.as_ref().unwrap().video), "Offered for 2 video types; choose it in Default apps");
        assert_eq!(video_detail(&AssocStatus::default()), "Lets Windows offer Aether Video for videos");
        // The registered set is exactly the M3 video list; never an image type.
        assert_eq!(
            crate::app::VIDEO_EXTENSIONS,
            [".mp4", ".m4v", ".mov", ".mkv", ".webm", ".avi", ".wmv", ".asf", ".ts", ".m2ts"]
        );
        assert!(!crate::app::VIDEO_EXTENSIONS.iter().any(|e| crate::app::PHOTOS_EXTENSIONS.contains(e)));
    }
}
