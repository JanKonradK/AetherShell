//! Pure label, percentage and session-list helpers.

use aether_types::{AudioDeviceItem, AudioFlow, AudioSessionItem};
use std::collections::HashSet;

pub(crate) const SYSTEM_SOUNDS: &str = "System Sounds";

pub(crate) fn scalar_to_pct(scalar: f32) -> u8 {
    // NaN casts to 0.
    (scalar * 100.0).round().clamp(0.0, 100.0) as u8
}

pub(crate) fn pct_to_scalar(pct: u8) -> f32 {
    f32::from(pct.min(100)) / 100.0
}

pub(crate) fn step_pct(pct: u8, delta: i8) -> u8 {
    (i16::from(pct) + i16::from(delta)).clamp(0, 100) as u8
}

pub(crate) fn sanitize_peak(peak: f32) -> f32 {
    if peak.is_finite() {
        peak.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Drops control characters and collapses whitespace.
fn clean(s: &str) -> String {
    s.split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn normalize_device_name(raw: &str, flow: AudioFlow) -> String {
    let name = clean(raw);
    if !name.is_empty() {
        return name;
    }
    match flow {
        AudioFlow::Render => "Unknown Output".into(),
        AudioFlow::Capture => "Unknown Input".into(),
    }
}

pub(crate) fn basename(path: &str) -> Option<String> {
    let name = path.rsplit(['\\', '/']).next()?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Extracts `app.exe` from `{endpoint}|\Device\...\app.exe%b{guid}|...`.
pub(crate) fn exe_from_session_id(id: &str) -> Option<String> {
    let path = id.split('|').nth(1)?.split("%b").next()?;
    basename(path).filter(|n| n.to_ascii_lowercase().ends_with(".exe"))
}

/// User-facing session name: the app-provided name unless it is blank or an
/// unresolved `@dll,-id` resource, else the capitalised executable stem.
pub(crate) fn session_label(display: &str, process_name: &str) -> String {
    if process_name == SYSTEM_SOUNDS {
        return SYSTEM_SOUNDS.into();
    }
    let display = clean(display);
    if !display.is_empty() && !display.starts_with('@') {
        return display;
    }
    let name = clean(process_name);
    let stem = match name.len().checked_sub(4).and_then(|i| name.split_at_checked(i)) {
        Some((stem, ext)) if !stem.is_empty() && ext.eq_ignore_ascii_case(".exe") => stem,
        _ => &name,
    };
    let mut chars = stem.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_else(|| "Unknown".into())
}

/// Default first, then by name; ids break ties for a stable order.
pub(crate) fn sort_devices(devices: &mut [AudioDeviceItem]) {
    devices.sort_by_cached_key(|d| (!d.is_default, d.name.to_lowercase(), d.id.clone()));
}

/// Dedupes by id (first wins) and sorts by name with system sounds last.
pub(crate) fn finalize_sessions(mut sessions: Vec<AudioSessionItem>) -> Vec<AudioSessionItem> {
    let mut seen = HashSet::new();
    sessions.retain(|s| seen.insert(s.id.clone()));
    sessions.sort_by_cached_key(|s| {
        (s.pid == 0, s.display_name.to_lowercase(), s.pid, s.id.clone())
    });
    sessions
}

/// Indices addressed by `query`: exact id matches, else every session whose
/// pid equals the query's `pid` or `pid:idx` prefix.
pub(crate) fn match_sessions(sessions: &[(&str, u32)], query: &str) -> Vec<usize> {
    let indices = |pred: &dyn Fn(&(&str, u32)) -> bool| -> Vec<usize> {
        (0..sessions.len()).filter(|&i| pred(&sessions[i])).collect()
    };
    let exact = indices(&|s| s.0 == query);
    if !exact.is_empty() {
        return exact;
    }
    match query.split(':').next().and_then(|p| p.parse::<u32>().ok()) {
        Some(pid) => indices(&|s| s.1 == pid),
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_percent_rounding_and_clamping() {
        assert_eq!(scalar_to_pct(0.494), 49);
        assert_eq!(scalar_to_pct(0.496), 50);
        assert_eq!(scalar_to_pct(-1.0), 0);
        assert_eq!(scalar_to_pct(1.7), 100);
        assert_eq!(scalar_to_pct(f32::NAN), 0);
        assert_eq!(pct_to_scalar(255), 1.0);
        for p in 0..=100 {
            assert_eq!(scalar_to_pct(pct_to_scalar(p)), p);
        }
    }

    #[test]
    fn stepping_clamps() {
        assert_eq!(step_pct(98, 5), 100);
        assert_eq!(step_pct(3, -5), 0);
        assert_eq!(step_pct(50, i8::MIN), 0);
        assert_eq!(step_pct(50, 2), 52);
    }

    #[test]
    fn peaks_are_sane() {
        assert_eq!(sanitize_peak(f32::NAN), 0.0);
        assert_eq!(sanitize_peak(2.0), 1.0);
        assert_eq!(sanitize_peak(0.25), 0.25);
    }

    #[test]
    fn device_names() {
        assert_eq!(
            normalize_device_name("  Speakers \t (USB)\0", AudioFlow::Render),
            "Speakers (USB)"
        );
        assert_eq!(normalize_device_name(" ", AudioFlow::Render), "Unknown Output");
        assert_eq!(normalize_device_name("", AudioFlow::Capture), "Unknown Input");
    }

    #[test]
    fn session_labels() {
        assert_eq!(session_label("", "firefox.exe"), "Firefox");
        assert_eq!(session_label("", "VLC.EXE"), "VLC");
        assert_eq!(session_label(" My  App ", "x.exe"), "My App");
        assert_eq!(session_label("@%SystemRoot%\\a.dll,-202", "app.exe"), "App");
        assert_eq!(session_label("@%SystemRoot%\\a.dll,-202", SYSTEM_SOUNDS), SYSTEM_SOUNDS);
        assert_eq!(session_label("", ".exe"), ".exe");
        assert_eq!(session_label("", "a\u{e9}\u{e9}"), "A\u{e9}\u{e9}");
        assert_eq!(session_label("", ""), "Unknown");
    }

    #[test]
    fn executable_names() {
        assert_eq!(basename(r"C:\a b\Game.exe").as_deref(), Some("Game.exe"));
        assert_eq!(basename(r"C:\a\"), None);
        let id = r"{0.0.0.00000000}.{g}|\Device\HarddiskVolume3\x\app.exe%b{00}|1%b42";
        assert_eq!(exe_from_session_id(id).as_deref(), Some("app.exe"));
        assert_eq!(exe_from_session_id("{x}|#%b{00}|1"), None);
        assert_eq!(exe_from_session_id("42:0"), None);
    }

    fn session(id: &str, pid: u32, name: &str) -> AudioSessionItem {
        AudioSessionItem { id: id.into(), pid, display_name: name.into(), ..Default::default() }
    }

    #[test]
    fn sessions_dedupe_and_sort() {
        let out = finalize_sessions(vec![
            session("s", 0, SYSTEM_SOUNDS),
            session("z", 5, "zoom"),
            session("b", 9, "Beta"),
            session("a", 7, "alpha"),
            session("b", 9, "duplicate"),
            session("b2", 3, "beta"),
        ]);
        let ids: Vec<_> = out.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["a", "b2", "b", "z", "s"]);
        assert_eq!(out[2].display_name, "Beta");
    }

    #[test]
    fn devices_sort_default_first() {
        let dev = |id: &str, name: &str, is_default| AudioDeviceItem {
            id: id.into(),
            name: name.into(),
            is_default,
            ..Default::default()
        };
        let mut v = vec![dev("1", "b", false), dev("2", "A", false), dev("3", "z", true)];
        sort_devices(&mut v);
        let ids: Vec<_> = v.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["3", "2", "1"]);
    }

    #[test]
    fn session_matching() {
        let s = [("{x}|a", 10), ("{x}|b", 10), ("12:2", 12), ("{x}|c", 1)];
        assert_eq!(match_sessions(&s, "{x}|b"), [1]);
        assert_eq!(match_sessions(&s, "10"), [0, 1]);
        assert_eq!(match_sessions(&s, "10:7"), [0, 1]);
        assert_eq!(match_sessions(&s, "12:2"), [2]);
        assert!(match_sessions(&s, "100").is_empty());
        assert!(match_sessions(&s, "").is_empty());
        assert!(match_sessions(&s, "{x}|").is_empty());
    }
}
