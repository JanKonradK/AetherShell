//! RivaTuner Statistics Server frame-cap helpers and Medium-IL profile readout.

use std::path::{Path, PathBuf};

use aether_types::{RtssLive, RtssOverride};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

const MIN_CAP_FPS: u32 = 30;
const FALLBACK_HZ: u32 = 60;

/// Recommended cap: `refresh_hz - margin_hz` (keeps VRR engaged), never below 30.
pub fn recommended_fps_cap(refresh_hz: u32, margin_hz: u32) -> u32 {
    refresh_hz.saturating_sub(margin_hz).max(MIN_CAP_FPS)
}

/// Refresh rate of the primary display; 60 when Windows does not report a real rate.
pub fn primary_refresh_hz() -> u32 {
    let mut dm = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    // SAFETY: a null device selects the primary display and `dm.dmSize` is set.
    let ok = unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool();
    // 0 and 1 mean "hardware default".
    if ok && dm.dmDisplayFrequency > 1 { dm.dmDisplayFrequency } else { FALLBACK_HZ }
}

/// Returns `existing` with `[Framerate] Limit` set to `limit_fps` (0 = uncapped).
///
/// Adds the section or key if missing and leaves all other text, spacing and line endings alone,
/// except that an existing `LimitDenominator` is reset to 1: RTSS divides `Limit` by it.
pub fn upsert_rtss_profile_ini(existing: &str, limit_fps: u32) -> String {
    let eol = if existing.contains('\n') && !existing.contains("\r\n") { "\n" } else { "\r\n" };
    let mut lines: Vec<String> = existing.split_inclusive('\n').map(str::to_string).collect();

    let Some(header) = lines.iter().position(|l| is_section(l, "Framerate")) else {
        let mut out = existing.to_string();
        if !out.is_empty() {
            if !out.ends_with('\n') {
                out.push_str(eol);
            }
            out.push_str(eol);
        }
        out.push_str(&format!("[Framerate]{eol}Limit={limit_fps}{eol}"));
        return out;
    };
    let end = lines[header + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |i| header + 1 + i);

    let mut found = false;
    for line in &mut lines[header + 1..end] {
        if key_is(line, "Limit") {
            *line = with_value(line, limit_fps);
            found = true;
        } else if key_is(line, "LimitDenominator") {
            *line = with_value(line, 1);
        }
    }
    if !found {
        // After the section's last non-blank line, so the blank separator stays below it.
        let last = (header..end).rev().find(|&i| !lines[i].trim().is_empty()).unwrap_or(header);
        if !lines[last].ends_with('\n') {
            lines[last].push_str(eol);
        }
        lines.insert(last + 1, format!("Limit={limit_fps}{eol}"));
    }
    lines.concat()
}

/// Effective `[Framerate]` cap of an RTSS profile: `Limit / LimitDenominator` (e.g. `5994/100` = 59.94).
/// `None` when the profile sets no `Limit`; `Some(0.0)` means uncapped.
pub fn read_profile_cap(ini: &str) -> Option<f32> {
    let limit: u32 = ini_value(ini, "Framerate", "Limit")?.parse().ok()?;
    let denom: u32 = ini_value(ini, "Framerate", "LimitDenominator").and_then(|d| d.parse().ok()).unwrap_or(1);
    Some(limit as f32 / denom.max(1) as f32)
}

/// Value of `[section] key`, trimmed; first match wins.
fn ini_value<'a>(ini: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in ini.lines() {
        let t = line.trim_start_matches('\u{feff}').trim();
        if t.starts_with('[') {
            inside = is_section(t, section);
        } else if inside && key_is(t, key) {
            return t.split_once('=').map(|(_, v)| v.trim());
        }
    }
    None
}

const RTSS_KEYS: [&str; 2] = [r"SOFTWARE\WOW6432Node\Unwinder\RTSS", r"SOFTWARE\Unwinder\RTSS"];
const DEFAULT_RTSS_DIR: &str = r"C:\Program Files (x86)\RivaTuner Statistics Server";

fn reg_install_dir() -> Option<PathBuf> {
    RTSS_KEYS.iter().find_map(|key| {
        let mut buf = [0u16; 520];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: fixed UTF-16 buffer with its byte size; REG_SZ only.
        let rc = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &HSTRING::from(*key),
                &HSTRING::from("InstallDir"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (rc == ERROR_SUCCESS && len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    })
}

/// RTSS install directory (HKLM `InstallDir`, else the default location) when it exists.
pub fn rtss_install_dir() -> Option<PathBuf> {
    reg_install_dir().filter(|d| d.is_dir()).or_else(|| Some(PathBuf::from(DEFAULT_RTSS_DIR)).filter(|d| d.is_dir()))
}

/// Read-only (Medium IL) RTSS profile state: Global cap, template fallback and per-game overrides.
/// `running`, `helper`, `api_ok`, `detection_level` and `hooked` are left for the caller to fill.
pub fn read_rtss_profiles_live(game_exes: &[String]) -> RtssLive {
    match rtss_install_dir() {
        Some(root) => rtss_live_from_dir(&root, game_exes),
        None => RtssLive::default(),
    }
}

/// [`read_rtss_profiles_live`] against an explicit RTSS root.
pub fn rtss_live_from_dir(root: &Path, game_exes: &[String]) -> RtssLive {
    let profiles = root.join("Profiles");
    let global = std::fs::read_to_string(profiles.join("Global")).ok();
    let global_from_template = global.is_none();
    let text = global
        .or_else(|| std::fs::read_to_string(root.join("ProfileTemplates").join("Global")).ok())
        .unwrap_or_default();
    let overrides = game_exes
        .iter()
        .filter(|exe| is_plain_exe_name(exe))
        .filter_map(|exe| {
            let ini = std::fs::read_to_string(profiles.join(format!("{exe}.cfg"))).ok()?;
            let limit = read_profile_cap(&ini);
            let stealth = ini_value(&ini, "Hooking", "EnableFloatingInjectionAddress").map(|v| v != "0");
            (limit.is_some() || stealth.is_some()).then(|| RtssOverride { exe: exe.clone(), limit, stealth })
        })
        .collect();
    RtssLive {
        installed: true,
        global_limit: read_profile_cap(&text),
        global_from_template,
        detection_level: ini_value(&text, "Hooking", "AppDetectionLevel").and_then(|v| v.parse().ok()),
        overrides,
        ..RtssLive::default()
    }
}

/// Config exe names only ever map to `Profiles\<exe>.cfg`, never to another path.
fn is_plain_exe_name(exe: &str) -> bool {
    !exe.is_empty() && !exe.contains(['\\', '/', ':']) && !exe.contains("..")
}

fn is_section(line: &str, name: &str) -> bool {
    line.trim_start_matches('\u{feff}')
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.split_once(']'))
        .is_some_and(|(n, _)| n.trim().eq_ignore_ascii_case(name))
}

fn key_is(line: &str, key: &str) -> bool {
    line.split_once('=').is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key))
}

/// Replaces the value of a `key = value` line, keeping its spacing and line ending.
fn with_value(line: &str, value: u32) -> String {
    let (key, rest) = line.split_once('=').unwrap_or((line, ""));
    let body = rest.trim_end_matches(['\r', '\n']);
    let lead = &body[..body.len() - body.trim_start().len()];
    format!("{key}={lead}{value}{}", &rest[body.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_subtracts_margin_with_floor() {
        assert_eq!(recommended_fps_cap(120, 3), 117);
        assert_eq!(recommended_fps_cap(144, 6), 138);
        assert_eq!(recommended_fps_cap(31, 10), 30);
        assert_eq!(recommended_fps_cap(0, 3), 30);
    }

    #[test]
    fn primary_refresh_is_plausible() {
        assert!((2..=2000).contains(&primary_refresh_hz()));
    }

    #[test]
    fn empty_input_creates_section() {
        assert_eq!(upsert_rtss_profile_ini("", 117), "[Framerate]\r\nLimit=117\r\n");
    }

    #[test]
    fn missing_section_is_appended() {
        assert_eq!(
            upsert_rtss_profile_ini("[OSD]\nEnableOSD=1", 60),
            "[OSD]\nEnableOSD=1\r\n\r\n[Framerate]\r\nLimit=60\r\n".replace("\r\n", "\n")
        );
    }

    #[test]
    fn existing_limit_keeps_spacing_and_neighbours() {
        let ini = "[OSD]\r\nLimit = 5\r\n\r\n[Framerate]\r\nLimit\t\t= 0\r\nLimitTime\t= 0\r\nLimitHotkeys = 1\r\n\r\n[Hooking]\r\nLimit=9\r\n";
        assert_eq!(upsert_rtss_profile_ini(ini, 117), ini.replace("Limit\t\t= 0", "Limit\t\t= 117"));
    }

    #[test]
    fn denominator_is_normalised() {
        let out = upsert_rtss_profile_ini("[Framerate]\nLimit=11700\nLimitDenominator=100\n", 117);
        assert_eq!(out, "[Framerate]\nLimit=117\nLimitDenominator=1\n");
    }

    #[test]
    fn missing_key_goes_inside_section() {
        assert_eq!(
            upsert_rtss_profile_ini("[Framerate]\r\nSyncFlush=1\r\n\r\n[Hooking]\r\nA=1\r\n", 90),
            "[Framerate]\r\nSyncFlush=1\r\nLimit=90\r\n\r\n[Hooking]\r\nA=1\r\n"
        );
        assert_eq!(upsert_rtss_profile_ini("[framerate]", 90), "[framerate]\r\nLimit=90\r\n");
    }

    #[test]
    fn commented_key_bom_and_empty_value() {
        assert_eq!(
            upsert_rtss_profile_ini("\u{feff}[FRAMERATE]\n;Limit=1\nlimit=\n", 75),
            "\u{feff}[FRAMERATE]\n;Limit=1\nlimit=75\n"
        );
    }

    #[test]
    fn profile_cap_divides_by_denominator() {
        assert_eq!(read_profile_cap("[Framerate]\nLimit=141\n"), Some(141.0));
        let c = read_profile_cap("[OSD]\nLimit=9\n[Framerate]\r\nLimit = 5994\r\nLimitDenominator=100\r\n").unwrap();
        assert!((c - 59.94).abs() < 1e-4);
        assert_eq!(read_profile_cap("[Framerate]\nLimit=0\nLimitDenominator=0\n"), Some(0.0));
        assert_eq!(read_profile_cap("[Framerate]\nSyncFlush=1\n"), None);
        assert_eq!(read_profile_cap(""), None);
    }

    #[test]
    fn live_readout_falls_back_to_template_and_reads_overrides() {
        let root = std::env::temp_dir().join(format!("aether-games-rtss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Profiles")).unwrap();
        std::fs::create_dir_all(root.join("ProfileTemplates")).unwrap();
        std::fs::write(root.join("ProfileTemplates").join("Global"), "[Framerate]\nLimit=0\n[Hooking]\nAppDetectionLevel=1\n").unwrap();
        std::fs::write(root.join("Profiles").join("ZenlessZoneZero.exe.cfg"), "[Framerate]\nLimit=0\n[Hooking]\nEnableFloatingInjectionAddress=1\n").unwrap();
        let games = ["ZenlessZoneZero.exe".to_string(), "Client-Win64-Shipping.exe".to_string(), r"..\Global".to_string()];

        let live = rtss_live_from_dir(&root, &games);
        assert!(live.installed && live.global_from_template);
        assert_eq!(live.global_limit, Some(0.0));
        assert_eq!(live.detection_level, Some(1));
        assert_eq!(
            live.overrides,
            vec![RtssOverride { exe: "ZenlessZoneZero.exe".into(), limit: Some(0.0), stealth: Some(true) }]
        );

        std::fs::write(root.join("Profiles").join("Global"), "[Framerate]\nLimit=141\nLimitDenominator=1\n").unwrap();
        let live = rtss_live_from_dir(&root, &games);
        assert!(!live.global_from_template);
        assert_eq!(live.global_limit, Some(141.0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn upsert_is_idempotent() {
        for ini in ["", "[OSD]\nA=1\n", "[Framerate]\n", "[Framerate]\r\nLimit = 3"] {
            let once = upsert_rtss_profile_ini(ini, 117);
            assert_eq!(upsert_rtss_profile_ini(&once, 117), once);
        }
    }
}
