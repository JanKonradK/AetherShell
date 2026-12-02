//! RTSS profile control, input validation & named-pipe JSON protocol for `aether-elevated`.
//!
//! Live path: `RTSSHooks64.dll` (`LoadProfile` → `Set*` → `SaveProfile` → `UpdateProfiles`).
//! Fallback when the DLL cannot be loaded: atomic INI writes, applied on the next RTSS/game start.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::rtss_api::{self, Prop};

pub const PIPE_NAME: &str = r"\\.\pipe\AetherShellElevatedV1";
pub const DEFAULT_RTSS_TEMPLATE_PROFILE: &str =
    r"C:\Program Files (x86)\RivaTuner Statistics Server\ProfileTemplates\Global";
pub const MAX_REQUEST_BYTES: usize = 4096;
/// Longest accepted per-game profile name, including `.exe`.
pub const MAX_PROFILE_NAME: usize = 64;
const MAX_GAMES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HelperRequest {
    Ping,
    /// Legacy V1 request: Global cap only.
    SetRtssFpsCap { fps_limit: u32 },
    /// `profile: None` = Global. `games` are exe names whose per-game `Limit` must not override Global.
    SetRtssProfile {
        #[serde(default)]
        profile: Option<String>,
        fps_limit: u32,
        #[serde(default)]
        stealth: Option<bool>,
        #[serde(default)]
        fix_detection: bool,
        #[serde(default)]
        games: Vec<String>,
    },
    GetRtssState,
    EnsureRtssRunning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperResponse {
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl HelperResponse {
    pub fn ok(msg: impl Into<String>) -> Self {
        Self { ok: true, message: msg.into(), data: None }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self { ok: false, message: msg.into(), data: None }
    }
}

/// Request outcome class; doubles as the `--apply` process exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Invalid,
    RtssMissing,
    ApiFailure,
}

impl Outcome {
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Ok => 0,
            Self::Invalid => 2,
            Self::RtssMissing => 3,
            Self::ApiFailure => 4,
        }
    }
}

type Fail = (Outcome, String);

fn invalid(msg: impl Into<String>) -> Fail {
    (Outcome::Invalid, msg.into())
}

fn api_fail(msg: impl Into<String>) -> Fail {
    (Outcome::ApiFailure, msg.into())
}

/// Where RTSS lives and whether the live DLL API may be used.
#[derive(Debug, Clone)]
pub struct RtssEnv {
    pub profiles_dir: Option<PathBuf>,
    pub use_api: bool,
    pub exe: Option<PathBuf>,
}

impl RtssEnv {
    /// Validated HKLM install (canonical Program Files path) with the live API enabled.
    pub fn system() -> Self {
        Self {
            profiles_dir: rtss_api::install_dir().map(|d| d.join("Profiles")),
            use_api: true,
            exe: rtss_api::rtss_exe(),
        }
    }

    fn profiles(&self) -> Result<&Path, Fail> {
        self.profiles_dir
            .as_deref()
            .filter(|d| d.is_dir())
            .ok_or_else(|| (Outcome::RtssMissing, "RTSS is not installed (Profiles folder not found)".into()))
    }
}

/// Validates an RTSS FPS cap: `0` (uncapped) or `30..=500`.
pub fn validate_fps_limit(fps: u32) -> Result<u32, String> {
    if fps == 0 || (30..=500).contains(&fps) {
        Ok(fps)
    } else {
        Err(format!("Invalid FPS cap {fps}: expected 0 (uncapped) or 30..=500"))
    }
}

/// Accepts `^[A-Za-z0-9 _.\-()]+\.exe$` up to [`MAX_PROFILE_NAME`] chars, without `..`, separators or drive colons.
pub fn validate_profile_name(name: &str) -> Result<&str, String> {
    let bad = || Err(format!("Invalid RTSS profile name {name:?}"));
    let lower = name.to_ascii_lowercase();
    if name.len() > MAX_PROFILE_NAME
        || lower.len() <= 4
        || !lower.ends_with(".exe")
        || name.contains("..")
        || name.starts_with([' ', '.'])
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'_' | b'.' | b'-' | b'(' | b')'))
    {
        return bad();
    }
    Ok(name)
}

/// Allows only an exact full-path match against the expected `aether-shell.exe`.
pub fn is_allowed_caller_exe(caller_path: &str, expected_exe: &Path) -> bool {
    let trimmed = caller_path.trim().trim_start_matches(r"\\?\");
    if trimmed.is_empty() {
        return false;
    }
    let exp = expected_exe.to_string_lossy();
    let exp_norm = exp.trim_start_matches(r"\\?\");
    !exp_norm.is_empty() && trimmed.eq_ignore_ascii_case(exp_norm)
}

/// Updates `[Framerate] Limit=` and resets `LimitDenominator=1`, preserving unrelated sections/lines.
pub fn upsert_rtss_global_ini(existing: &str, fps_limit: u32) -> String {
    let out = upsert_ini_u32(existing, "Framerate", "Limit", fps_limit);
    let mut lines: Vec<String> = out.split_inclusive('\n').map(str::to_string).collect();
    if let Some((start, end)) = section_bounds(&lines, "Framerate") {
        for line in &mut lines[start..end] {
            if key_is(line, "LimitDenominator") {
                *line = with_value(line, 1);
            }
        }
    }
    lines.concat()
}

/// Sets `[section] key=value`, adding the section or key if missing and keeping all other text.
pub fn upsert_ini_u32(existing: &str, section: &str, key: &str, value: u32) -> String {
    let eol = if existing.contains('\n') && !existing.contains("\r\n") { "\n" } else { "\r\n" };
    let mut lines: Vec<String> = existing.split_inclusive('\n').map(str::to_string).collect();

    let Some((start, end)) = section_bounds(&lines, section) else {
        let mut out = existing.to_string();
        if !out.is_empty() {
            if !out.ends_with('\n') {
                out.push_str(eol);
            }
            out.push_str(eol);
        }
        out.push_str(&format!("[{section}]{eol}{key}={value}{eol}"));
        return out;
    };
    let mut found = false;
    for line in &mut lines[start..end] {
        if key_is(line, key) {
            *line = with_value(line, value);
            found = true;
        }
    }
    if !found {
        let header = start - 1;
        let last = (header..end).rev().find(|&i| !lines[i].trim().is_empty()).unwrap_or(header);
        if !lines[last].ends_with('\n') {
            lines[last].push_str(eol);
        }
        lines.insert(last + 1, format!("{key}={value}{eol}"));
    }
    lines.concat()
}

/// Body line range `[start, end)` of `section` (after its header).
fn section_bounds(lines: &[String], section: &str) -> Option<(usize, usize)> {
    let header = lines.iter().position(|l| is_section(l, section))?;
    let end = lines[header + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |i| header + 1 + i);
    Some((header + 1, end))
}

/// Value of `[section] key` (first match), trimmed.
pub fn ini_value<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut in_section = false;
    for line in text.lines() {
        let t = line.trim_start_matches('\u{feff}').trim();
        if t.starts_with('[') {
            in_section = is_section(t, section);
        } else if in_section && key_is(t, key) {
            return t.split_once('=').map(|(_, v)| v.trim());
        }
    }
    None
}

/// `[Framerate] Limit / LimitDenominator` as FPS; `None` when `Limit` is absent or unparsable.
pub fn ini_framerate_limit(text: &str) -> Option<f32> {
    let limit: u32 = ini_value(text, "Framerate", "Limit")?.parse().ok()?;
    let denom: u32 = ini_value(text, "Framerate", "LimitDenominator").and_then(|d| d.parse().ok()).unwrap_or(1);
    Some(limit as f32 / denom.max(1) as f32)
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

fn with_value(line: &str, value: u32) -> String {
    let (key, rest) = line.split_once('=').unwrap_or((line, ""));
    let body = rest.trim_end_matches(['\r', '\n']);
    let lead = &body[..body.len() - body.trim_start().len()];
    format!("{key}={lead}{value}{}", &rest[body.len()..])
}

/// Writes `text` via a sibling temp file and an atomic `MOVEFILE_REPLACE_EXISTING` rename.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("aether.tmp");
    {
        let mut f = File::create(&tmp).map_err(|e| format!("Write temp profile: {e}"))?;
        f.write_all(text.as_bytes()).map_err(|e| format!("Write profile bytes: {e}"))?;
        let _ = f.sync_all();
    }
    fs::rename(&tmp, path)
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
        .map_err(|e| format!("Commit profile: {e}"))
}

/// Atomically updates `profile_path` with `[Framerate] Limit={fps_limit}`.
/// Refuses to invent an uninstalled RTSS directory; seeds from sibling `ProfileTemplates\Global` if absent.
pub fn apply_rtss_cap_to_path(profile_path: &Path, fps_limit: u32) -> Result<String, String> {
    let valid = validate_fps_limit(fps_limit)?;
    let Some(parent) = profile_path.parent() else {
        return Err("Invalid RTSS profile path".into());
    };
    if !parent.is_dir() {
        return Err(format!("RTSS Profiles directory not found: {}", parent.display()));
    }
    let existing = if profile_path.exists() {
        fs::read_to_string(profile_path).map_err(|e| format!("Read RTSS profile: {e}"))?
    } else {
        let sibling_tpl = parent.parent().map(|root| root.join("ProfileTemplates").join("Global"));
        let tpl = sibling_tpl
            .as_deref()
            .filter(|p| p.is_file())
            .unwrap_or_else(|| Path::new(DEFAULT_RTSS_TEMPLATE_PROFILE));
        if tpl.is_file() { fs::read_to_string(tpl).unwrap_or_default() } else { String::new() }
    };
    write_atomic(profile_path, &upsert_rtss_global_ini(&existing, valid))?;
    if valid == 0 {
        Ok("RTSS Global profile cap removed (Unlimited)".into())
    } else {
        Ok(format!("RTSS Global profile cap set to {valid} FPS"))
    }
}

fn cap_label(fps: u32) -> String {
    if fps == 0 { "Unlimited".into() } else { format!("{fps} FPS") }
}

fn differs(limit: f32, fps: u32) -> bool {
    (limit - fps as f32).abs() > 0.01
}

/// Per-game profiles among `games` whose `[Framerate] Limit` would override the requested Global cap.
fn conflicting_overrides(dir: &Path, games: &[String], fps: u32) -> Vec<String> {
    games
        .iter()
        .filter(|exe| {
            fs::read_to_string(dir.join(format!("{exe}.cfg")))
                .ok()
                .and_then(|t| ini_framerate_limit(&t))
                .is_some_and(|l| differs(l, fps))
        })
        .cloned()
        .collect()
}

struct ProfileReq<'a> {
    profile: Option<&'a str>,
    fps: u32,
    stealth: Option<bool>,
    fix_detection: bool,
    games: &'a [String],
}

fn validate_profile_req(req: &ProfileReq) -> Result<(), Fail> {
    validate_fps_limit(req.fps).map_err(invalid)?;
    if let Some(p) = req.profile {
        validate_profile_name(p).map_err(invalid)?;
    } else if req.stealth.is_some() {
        return Err(invalid("Stealth is per-game only; never applied to Global"));
    }
    if req.games.len() > MAX_GAMES {
        return Err(invalid("Too many game profiles"));
    }
    for g in req.games {
        validate_profile_name(g).map_err(invalid)?;
    }
    Ok(())
}

fn set_profile(env: &RtssEnv, req: &ProfileReq) -> Result<(String, Value), Fail> {
    validate_profile_req(req)?;
    let dir = env.profiles()?;
    if env.use_api {
        match rtss_api::session() {
            Ok(s) => return set_profile_live(&s, dir, req),
            Err(e) => return set_profile_ini(dir, req, Some(&e)),
        }
    }
    set_profile_ini(dir, req, None)
}

fn apply_live(s: &rtss_api::RtssSession, profile: &str, fps: u32, stealth: Option<bool>) -> Result<(), Fail> {
    s.load(profile).map_err(api_fail)?;
    s.set(Prop::FramerateLimitDenominator, 1).map_err(api_fail)?;
    s.set(Prop::FramerateLimit, fps).map_err(api_fail)?;
    if let Some(on) = stealth {
        s.set(Prop::EnableFloatingInjectionAddress, on as u32).map_err(api_fail)?;
    }
    s.save(profile).map_err(api_fail)
}

fn set_profile_live(s: &rtss_api::RtssSession, dir: &Path, req: &ProfileReq) -> Result<(String, Value), Fail> {
    let target = req.profile.unwrap_or("");
    let mut detection = None;
    let mut fixed = Vec::new();
    if req.profile.is_none() {
        s.load("").map_err(api_fail)?;
        detection = s.get(Prop::AppDetectionLevel);
        if detection == Some(0) && req.fix_detection {
            s.set(Prop::AppDetectionLevel, 1).map_err(api_fail)?;
            detection = Some(1);
        }
        apply_live(s, "", req.fps, None)?;
        for exe in conflicting_overrides(dir, req.games, req.fps) {
            apply_live(s, &exe, req.fps, None)?;
            fixed.push(exe);
        }
    } else {
        apply_live(s, target, req.fps, req.stealth)?;
    }
    s.update();
    s.load(target).map_err(api_fail)?;
    let limit = s.get(Prop::FramerateLimit).ok_or_else(|| api_fail("RTSS read-back failed"))?;
    let denom = s.get(Prop::FramerateLimitDenominator).unwrap_or(1).max(1);
    let live = limit as f32 / denom as f32;
    if differs(live, req.fps) {
        return Err(api_fail(format!("RTSS read-back {live} differs from requested {}", req.fps)));
    }
    let who = req.profile.unwrap_or("Global");
    let mut msg = format!("RTSS {who} cap set to {} (live)", cap_label(req.fps));
    if detection == Some(0) {
        msg.push_str("; application detection is off");
    }
    let data = json!({ "api": true, "profile": req.profile, "limit": live, "detection_level": detection, "overrides_fixed": fixed });
    Ok((msg, data))
}

fn set_profile_ini(dir: &Path, req: &ProfileReq, api_err: Option<&str>) -> Result<(String, Value), Fail> {
    let mut fixed = Vec::new();
    let msg = match req.profile {
        None => {
            let msg = apply_rtss_cap_to_path(&dir.join("Global"), req.fps).map_err(api_fail)?;
            for exe in conflicting_overrides(dir, req.games, req.fps) {
                write_game_ini(dir, &exe, req.fps, None)?;
                fixed.push(exe);
            }
            msg
        }
        Some(exe) => {
            write_game_ini(dir, exe, req.fps, req.stealth)?;
            format!("RTSS {exe} cap set to {}", cap_label(req.fps))
        }
    };
    let data = json!({ "api": false, "api_error": api_err, "profile": req.profile, "limit": req.fps, "overrides_fixed": fixed });
    Ok((format!("{msg} (written; restart RTSS/game to apply)"), data))
}

fn write_game_ini(dir: &Path, exe: &str, fps: u32, stealth: Option<bool>) -> Result<(), Fail> {
    let path = dir.join(format!("{exe}.cfg"));
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let mut text = upsert_rtss_global_ini(&existing, fps);
    if let Some(on) = stealth {
        text = upsert_ini_u32(&text, "Hooking", "EnableFloatingInjectionAddress", on as u32);
    }
    write_atomic(&path, &text).map_err(api_fail)
}

fn rtss_state(env: &RtssEnv) -> Result<(String, Value), Fail> {
    let dir = env.profiles()?;
    let running = rtss_api::is_process_running("RTSS.exe");
    if env.use_api {
        if let Ok(s) = rtss_api::session() {
            s.load("").map_err(api_fail)?;
            let limit = s.get(Prop::FramerateLimit);
            let denom = s.get(Prop::FramerateLimitDenominator).unwrap_or(1).max(1);
            let data = json!({
                "api": true,
                "running": running,
                "global_limit": limit.map(|l| l as f32 / denom as f32),
                "detection_level": s.get(Prop::AppDetectionLevel),
                "stealth": s.get(Prop::EnableFloatingInjectionAddress).map(|v| v != 0),
            });
            return Ok(("RTSS state (live)".into(), data));
        }
    }
    let global = fs::read_to_string(dir.join("Global")).ok();
    let from_template = global.is_none();
    let text = global
        .or_else(|| dir.parent().and_then(|r| fs::read_to_string(r.join("ProfileTemplates").join("Global")).ok()))
        .unwrap_or_default();
    let data = json!({
        "api": false,
        "running": running,
        "global_limit": ini_framerate_limit(&text),
        "global_from_template": from_template,
        "detection_level": ini_value(&text, "Hooking", "AppDetectionLevel").and_then(|v| v.parse::<u32>().ok()),
        "stealth": ini_value(&text, "Hooking", "EnableFloatingInjectionAddress").map(|v| v != "0"),
    });
    Ok(("RTSS state (profile files)".into(), data))
}

fn ensure_running(env: &RtssEnv) -> Result<(String, Value), Fail> {
    if rtss_api::is_process_running("RTSS.exe") {
        return Ok(("RTSS already running".into(), json!({ "started": false })));
    }
    let exe = env
        .exe
        .as_deref()
        .ok_or_else(|| (Outcome::RtssMissing, "RTSS.exe not found in Program Files".to_string()))?;
    rtss_api::launch(exe).map_err(api_fail)?;
    Ok(("RTSS started".into(), json!({ "started": true })))
}

/// Parses and dispatches one newline-trimmed JSON request.
pub fn handle_request(raw_json: &str, env: &RtssEnv) -> (HelperResponse, Outcome) {
    let trimmed = raw_json.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_REQUEST_BYTES {
        return (HelperResponse::err("Request empty or exceeds 4096-byte limit"), Outcome::Invalid);
    }
    let req: HelperRequest = match serde_json::from_str(trimmed) {
        Ok(r) => r,
        Err(e) => return (HelperResponse::err(format!("Malformed request: {e}")), Outcome::Invalid),
    };
    let result = match &req {
        HelperRequest::Ping => Ok(("pong".to_string(), Value::Null)),
        HelperRequest::SetRtssFpsCap { fps_limit } => set_profile(
            env,
            &ProfileReq { profile: None, fps: *fps_limit, stealth: None, fix_detection: false, games: &[] },
        ),
        HelperRequest::SetRtssProfile { profile, fps_limit, stealth, fix_detection, games } => set_profile(
            env,
            &ProfileReq {
                profile: profile.as_deref(),
                fps: *fps_limit,
                stealth: *stealth,
                fix_detection: *fix_detection,
                games,
            },
        ),
        HelperRequest::GetRtssState => rtss_state(env),
        HelperRequest::EnsureRtssRunning => ensure_running(env),
    };
    match result {
        Ok((msg, data)) => {
            let mut resp = HelperResponse::ok(msg);
            resp.data = (!data.is_null()).then_some(data);
            (resp, Outcome::Ok)
        }
        Err((outcome, msg)) => (HelperResponse::err(msg), outcome),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_profile(tag: &str) -> (PathBuf, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aether-elevated-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("Global");
        (dir, file)
    }

    fn offline_env(dir: &Path) -> RtssEnv {
        RtssEnv { profiles_dir: Some(dir.to_path_buf()), use_api: false, exe: None }
    }

    fn handle(raw: &str, env: &RtssEnv) -> HelperResponse {
        handle_request(raw, env).0
    }

    #[test]
    fn validates_fps_range_and_rejects_bad_values() {
        assert_eq!(validate_fps_limit(0), Ok(0));
        assert_eq!(validate_fps_limit(30), Ok(30));
        assert_eq!(validate_fps_limit(117), Ok(117));
        assert_eq!(validate_fps_limit(500), Ok(500));
        for bad in [1, 15, 29, 501, 9999, u32::MAX] {
            assert!(validate_fps_limit(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn profile_names_are_allowlisted() {
        for ok in ["ZenlessZoneZero.exe", "Client-Win64-Shipping.exe", "Game (x64) v1.2.EXE", "a.exe"] {
            assert!(validate_profile_name(ok).is_ok(), "{ok}");
        }
        let long = format!("{}.exe", "a".repeat(61));
        assert_eq!(long.len(), 65);
        for bad in [
            r"..\a.exe",
            r"C:\a.exe",
            "a/b.exe",
            "a.cfg",
            ".exe",
            "Global",
            "a..exe",
            " a.exe",
            "a\0.exe",
            "a;b.exe",
            long.as_str(),
        ] {
            assert!(validate_profile_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn caller_allowlist_requires_exact_full_path_and_rejects_temp_clone() {
        let expected = Path::new(r"C:\Users\me\AppData\Local\Programs\AetherShell\aether-shell.exe");
        assert!(is_allowed_caller_exe(r"C:\Users\me\AppData\Local\Programs\AetherShell\AETHER-SHELL.EXE", expected));
        assert!(is_allowed_caller_exe(r"\\?\C:\Users\me\AppData\Local\Programs\AetherShell\aether-shell.exe", expected));
        assert!(!is_allowed_caller_exe(r"C:\Temp\aether-shell.exe", expected));
        assert!(!is_allowed_caller_exe("", expected));
        assert!(!is_allowed_caller_exe(r"C:\Windows\System32\cmd.exe", expected));
    }

    #[test]
    fn handles_ping_and_atomic_profile_update_in_temp_dir() {
        let (dir, profile) = temp_profile("pipe");
        let env = offline_env(&dir);
        fs::write(&profile, "[OSD]\r\nEnableOSD=1\r\n[Framerate]\r\nLimit=0\r\nLimitDenominator=10\r\n").unwrap();

        let ping = handle(r#"{"op":"ping"}"#, &env);
        assert!(ping.ok && ping.message == "pong" && ping.data.is_none());

        let (bad, outcome) = handle_request(r#"{"op":"set_rtss_fps_cap","fps_limit":12}"#, &env);
        assert!(!bad.ok);
        assert_eq!(outcome.exit_code(), 2);

        let ok = handle(r#"{"op":"set_rtss_fps_cap","fps_limit":117}"#, &env);
        assert!(ok.ok, "{}", ok.message);
        assert!(ok.message.contains("restart RTSS/game"));
        let written = fs::read_to_string(&profile).unwrap();
        assert_eq!(written, "[OSD]\r\nEnableOSD=1\r\n[Framerate]\r\nLimit=117\r\nLimitDenominator=1\r\n");
        assert!(!profile.with_extension("aether.tmp").exists());

        // Missing directory must error cleanly rather than fabricating fake RTSS folders.
        let missing = apply_rtss_cap_to_path(&dir.join("missing_rtss").join("Global"), 117);
        assert!(missing.is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn global_cap_fixes_conflicting_per_game_overrides_offline() {
        let (dir, profile) = temp_profile("override");
        let env = offline_env(&dir);
        fs::write(dir.join("ZenlessZoneZero.exe.cfg"), "[Framerate]\nLimit=0\n").unwrap();
        fs::write(dir.join("Same.exe.cfg"), "[Framerate]\nLimit=141\n").unwrap();
        let req = r#"{"op":"set_rtss_profile","fps_limit":141,"games":["ZenlessZoneZero.exe","Same.exe","Absent.exe"]}"#;
        let resp = handle(req, &env);
        assert!(resp.ok, "{}", resp.message);
        assert_eq!(resp.data.unwrap()["overrides_fixed"], json!(["ZenlessZoneZero.exe"]));
        assert_eq!(ini_framerate_limit(&fs::read_to_string(&profile).unwrap()), Some(141.0));
        assert_eq!(ini_framerate_limit(&fs::read_to_string(dir.join("ZenlessZoneZero.exe.cfg")).unwrap()), Some(141.0));
        assert_eq!(fs::read_to_string(dir.join("Same.exe.cfg")).unwrap(), "[Framerate]\nLimit=141\n");
        assert!(!dir.join("Absent.exe.cfg").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stealth_is_per_game_only() {
        let (dir, _) = temp_profile("stealth");
        let env = offline_env(&dir);
        let (resp, outcome) =
            handle_request(r#"{"op":"set_rtss_profile","fps_limit":60,"stealth":true}"#, &env);
        assert!(!resp.ok && outcome == Outcome::Invalid);
        assert!(!dir.join("Global").exists());

        let resp = handle(r#"{"op":"set_rtss_profile","profile":"Game.exe","fps_limit":60,"stealth":true}"#, &env);
        assert!(resp.ok, "{}", resp.message);
        let text = fs::read_to_string(dir.join("Game.exe.cfg")).unwrap();
        assert_eq!(ini_value(&text, "Hooking", "EnableFloatingInjectionAddress"), Some("1"));
        assert_eq!(ini_framerate_limit(&text), Some(60.0));
        assert!(!dir.join("Global").exists());

        let (bad, outcome) =
            handle_request(r#"{"op":"set_rtss_profile","profile":"..\\Global.exe","fps_limit":60}"#, &env);
        assert!(!bad.ok && outcome == Outcome::Invalid);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_reads_profile_files_and_template_fallback() {
        let (dir, profile) = temp_profile("state");
        let root = dir.join("rtss");
        let profiles = root.join("Profiles");
        fs::create_dir_all(&profiles).unwrap();
        fs::create_dir_all(root.join("ProfileTemplates")).unwrap();
        fs::write(root.join("ProfileTemplates").join("Global"), "[Framerate]\nLimit=0\n[Hooking]\nAppDetectionLevel=1\n").unwrap();
        let env = offline_env(&profiles);
        let data = handle(r#"{"op":"get_rtss_state"}"#, &env).data.unwrap();
        assert_eq!(data["global_limit"], json!(0.0));
        assert_eq!(data["global_from_template"], json!(true));
        assert_eq!(data["detection_level"], json!(1));

        fs::write(profiles.join("Global"), "[Framerate]\nLimit=5994\nLimitDenominator=100\n").unwrap();
        let data = handle(r#"{"op":"get_rtss_state"}"#, &env).data.unwrap();
        assert!((data["global_limit"].as_f64().unwrap() - 59.94).abs() < 1e-3);
        assert_eq!(data["global_from_template"], json!(false));
        let _ = (profile, fs::remove_dir_all(&dir));
    }

    #[test]
    fn missing_install_maps_to_exit_three() {
        let env = RtssEnv { profiles_dir: None, use_api: false, exe: None };
        for raw in [r#"{"op":"set_rtss_fps_cap","fps_limit":60}"#, r#"{"op":"get_rtss_state"}"#] {
            let (resp, outcome) = handle_request(raw, &env);
            assert!(!resp.ok);
            assert_eq!(outcome.exit_code(), 3);
        }
        assert_eq!(handle_request("{", &env).1.exit_code(), 2);
        assert_eq!(handle_request(&"x".repeat(5000), &env).1.exit_code(), 2);
        assert_eq!(handle_request(r#"{"op":"set_property","name":"X"}"#, &env).1.exit_code(), 2);
        assert_eq!(Outcome::ApiFailure.exit_code(), 4);
        assert_eq!(Outcome::Ok.exit_code(), 0);
    }

    #[test]
    fn generic_ini_upsert_adds_and_replaces_keys() {
        assert_eq!(upsert_ini_u32("", "Hooking", "A", 1), "[Hooking]\r\nA=1\r\n");
        assert_eq!(
            upsert_ini_u32("[Framerate]\nLimit=1\n\n[Hooking]\nA = 0\n", "Hooking", "A", 1),
            "[Framerate]\nLimit=1\n\n[Hooking]\nA = 1\n"
        );
        assert_eq!(upsert_ini_u32("[Hooking]\nB=2\n\n[X]\n", "hooking", "A", 3), "[Hooking]\nB=2\nA=3\n\n[X]\n");
        assert_eq!(
            upsert_rtss_global_ini("[Framerate]\nLimitDenominator=100\nLimit=5994\n", 60),
            "[Framerate]\nLimitDenominator=1\nLimit=60\n"
        );
    }
}
