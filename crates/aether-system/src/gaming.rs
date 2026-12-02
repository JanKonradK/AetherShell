//! Game detection and gaming helpers. Process-name checks on the shared [`Census`] only: no GPU
//! queries, no process handles, and no helper processes (`powercfg.exe` is never spawned).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aether_types::GameStatus;
use parking_lot::Mutex;
use windows::core::{w, GUID, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HLOCAL};
use windows::Win32::System::Power::{PowerGetActiveScheme, PowerReadFriendlyName, PowerSetActiveScheme};
use windows::Win32::System::ProcessStatus::{EmptyWorkingSet, K32EnumProcesses};
use windows::Win32::System::Registry::{
    RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_DWORD,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SW_SHOWNORMAL,
};

use crate::census::Census;

const RTSS_PATH: &str = r"C:\Program Files (x86)\RivaTuner Statistics Server\RTSS.exe";
const BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
const HIGH_PERF: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);
const POWER_CACHE_TTL: Duration = Duration::from_secs(30);

static POWER_CACHE: Mutex<Option<(Instant, String)>> = Mutex::new(None);

/// Legacy entry point: takes its own census (one syscall, no process handles).
pub fn detect_game_status(game_exes: &[String]) -> GameStatus {
    detect_game_status_with_census(&Census::capture(), game_exes)
}

/// Game / RTSS / OBS detection from an existing census (names only).
pub fn detect_game_status_with_census(census: &Census, game_exes: &[String]) -> GameStatus {
    GameStatus {
        game_mode_enabled: read_game_mode(),
        power_plan_name: power_plan_name(),
        ..scan_names(census.procs().iter().map(|p| &*p.name), game_exes)
    }
}

/// Fills in the process-derived fields of [`GameStatus`].
fn scan_names<'a>(names: impl IntoIterator<Item = &'a str>, game_exes: &[String]) -> GameStatus {
    let mut status = GameStatus::default();
    for name in names {
        if name.eq_ignore_ascii_case("RTSS.exe") {
            status.rtss_running = true;
        } else if name.eq_ignore_ascii_case("obs64.exe") {
            status.obs_running = true;
        } else if status.active_game.is_none()
            && game_exes.iter().any(|g| g.eq_ignore_ascii_case(name))
        {
            status.active_game = Some(name.to_string());
        }
    }
    status
}

fn read_game_mode() -> bool {
    let mut val: u32 = 1;
    let mut size = 4u32;
    // SAFETY: buffer is a u32 with correct size.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\GameBar"),
            w!("AutoGameModeEnabled"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    // Missing value means Windows default (Game Mode on).
    if r == ERROR_SUCCESS { val != 0 } else { true }
}

/// Flips `AutoGameModeEnabled`; returns the new state.
pub fn toggle_game_mode() -> Result<bool, String> {
    let new = !read_game_mode();
    let v: u32 = new as u32;
    // SAFETY: writes a 4-byte DWORD from a valid local.
    let r = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\GameBar"),
            w!("AutoGameModeEnabled"),
            REG_DWORD.0,
            Some(&v as *const u32 as *const _),
            4,
        )
    };
    if r == ERROR_SUCCESS {
        Ok(new)
    } else {
        Err(format!("RegSetKeyValueW failed: {r:?}"))
    }
}

/// `RTSS.exe` from HKLM `InstallPath` (Program Files only), else the default install location.
pub fn rtss_exe_path() -> Option<PathBuf> {
    let keys = [r"SOFTWARE\WOW6432Node\Unwinder\RTSS", r"SOFTWARE\Unwinder\RTSS"];
    let from_reg = keys.iter().find_map(|key| {
        let mut buf = [0u16; 520];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: fixed UTF-16 buffer with its byte size; REG_SZ only.
        let rc = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                &HSTRING::from(*key),
                w!("InstallPath"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (rc == ERROR_SUCCESS && len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    });
    from_reg
        .filter(|p| is_rtss_exe(p))
        .or_else(|| Some(PathBuf::from(RTSS_PATH)))
        .filter(|p| p.is_file())
}

/// `C:\Program Files[ (x86)]\...\RTSS.exe` only.
fn is_rtss_exe(p: &Path) -> bool {
    let lower = p.to_string_lossy().to_ascii_lowercase();
    p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("RTSS.exe"))
        && (lower.starts_with(r"c:\program files\") || lower.starts_with(r"c:\program files (x86)\"))
        && !lower.contains("..")
}

/// A user-configured `RTSS.exe`: absolute, named `RTSS.exe`, existing, no `..`.
fn configured_rtss(p: &Path) -> Option<PathBuf> {
    let named = p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("RTSS.exe"));
    (named && p.is_absolute() && !p.to_string_lossy().contains("..") && p.is_file()).then(|| p.to_path_buf())
}

/// Starts RTSS through `ShellExecuteW("open")` so its `requireAdministrator` manifest raises UAC
/// (`Command::spawn` fails with `ERROR_ELEVATION_REQUIRED` from Medium IL).
pub fn launch_rtss() -> Result<(), String> {
    launch_rtss_at(None)
}

/// Like [`launch_rtss`], honoring a configured `RTSS.exe` path first.
pub fn launch_rtss_at(configured: Option<&Path>) -> Result<(), String> {
    let exe = configured
        .and_then(configured_rtss)
        .or_else(rtss_exe_path)
        .ok_or_else(|| format!("RTSS not found at {RTSS_PATH}"))?;
    let file = HSTRING::from(exe.as_os_str());
    let dir = exe.parent().map(|d| HSTRING::from(d.as_os_str())).unwrap_or_default();
    // SAFETY: NUL-terminated wide strings outlive the synchronous call.
    let rc = unsafe { ShellExecuteW(None, w!("open"), &file, PCWSTR::null(), &dir, SW_SHOWNORMAL) };
    if rc.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!("launch RTSS failed (code {})", rc.0 as isize))
    }
}

/// Active power scheme's friendly name via `PowerGetActiveScheme` + `PowerReadFriendlyName`.
fn active_scheme_name() -> Option<String> {
    // SAFETY: the scheme GUID is LocalAlloc'd by the API and freed below; buffers are sized by
    // a first size-only call.
    unsafe {
        let mut guid: *mut GUID = std::ptr::null_mut();
        if PowerGetActiveScheme(None, &mut guid) != ERROR_SUCCESS || guid.is_null() {
            return None;
        }
        let mut size = 0u32;
        let rc = PowerReadFriendlyName(None, Some(guid), None, None, None, &mut size);
        let name = if rc == ERROR_SUCCESS && size >= 2 {
            let mut buf = vec![0u16; (size as usize).div_ceil(2)];
            let rc = PowerReadFriendlyName(None, Some(guid), None, None, Some(buf.as_mut_ptr().cast()), &mut size);
            (rc == ERROR_SUCCESS).then(|| {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                String::from_utf16_lossy(&buf[..len]).trim().to_string()
            })
        } else {
            None
        };
        let _ = LocalFree(Some(HLOCAL(guid.cast())));
        name.filter(|n| !n.is_empty())
    }
}

/// Cached active power plan name (zero process spawns).
pub fn power_plan_name() -> String {
    let mut c = POWER_CACHE.lock();
    if let Some((t, name)) = c.as_ref() {
        if t.elapsed() < POWER_CACHE_TTL {
            return name.clone();
        }
    }
    let name = active_scheme_name().unwrap_or_else(|| "Unknown".into());
    *c = Some((Instant::now(), name.clone()));
    name
}

/// Drops the cached plan name (call on `PBT_POWERSETTINGCHANGE` / `GUID_ACTIVE_POWERSCHEME`).
pub fn invalidate_power_plan_cache() {
    *POWER_CACHE.lock() = None;
}

fn set_scheme(guid: &GUID) -> Result<(), String> {
    // SAFETY: plain call with a valid GUID pointer.
    let rc = unsafe { PowerSetActiveScheme(None, Some(guid)) };
    invalidate_power_plan_cache();
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("PowerSetActiveScheme failed: {rc:?}"))
    }
}

pub fn set_power_plan_balanced() -> Result<(), String> {
    set_scheme(&BALANCED)
}

pub fn set_power_plan_high_perf() -> Result<(), String> {
    set_scheme(&HIGH_PERF)
}

/// Empties working sets of processes we can open (own user's), skipping the
/// foreground app and PIDs 0/4. Returns how many were trimmed.
pub fn trim_idle_working_sets() -> usize {
    let mut pids = vec![0u32; 4096];
    let mut needed = 0u32;
    // SAFETY: buffer sized in bytes correctly.
    let ok = unsafe {
        K32EnumProcesses(pids.as_mut_ptr(), (pids.len() * 4) as u32, &mut needed).as_bool()
    };
    if !ok {
        return 0;
    }
    pids.truncate((needed / 4) as usize);
    let fg_pid = unsafe {
        let mut pid = 0u32;
        let h = GetForegroundWindow();
        if !h.is_invalid() {
            GetWindowThreadProcessId(h, Some(&mut pid));
        }
        pid
    };
    let mut count = 0;
    for pid in pids {
        if pid == 0 || pid == 4 || pid == fg_pid {
            continue;
        }
        // SAFETY: handle validated by Result and closed afterwards.
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                if EmptyWorkingSet(h).is_ok() {
                    count += 1;
                }
                let _ = CloseHandle(h);
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_matches_names_case_insensitively() {
        let names = ["explorer.exe", "rtss.EXE", "OBS64.exe", "GenshinImpact.exe", "Other.exe"];
        let exes = ["genshinimpact.exe".to_string(), "other.exe".to_string()];
        let census = Census::from_procs(
            names.iter().enumerate().map(|(i, n)| crate::census::ProcLite { pid: i as u32 + 1, name: (*n).into(), ..Default::default() }).collect(),
        );
        let s = scan_names(census.procs().iter().map(|p| &*p.name), &exes);
        assert!(s.rtss_running && s.obs_running);
        assert_eq!(s.active_game.as_deref(), Some("GenshinImpact.exe"));
        let full = detect_game_status_with_census(&census, &exes);
        assert_eq!(full.active_game.as_deref(), Some("GenshinImpact.exe"));

        let none = scan_names(std::iter::empty(), &exes);
        assert!(!none.rtss_running && !none.obs_running && none.active_game.is_none());
    }

    #[test]
    fn power_plan_name_needs_no_process() {
        invalidate_power_plan_cache();
        let name = active_scheme_name().expect("Win32 power API answers");
        assert!(!name.is_empty() && name != "Unknown");
        assert_eq!(power_plan_name(), name);
    }

    #[test]
    fn configured_rtss_requires_named_absolute_existing_file() {
        assert!(configured_rtss(Path::new("RTSS.exe")).is_none());
        assert!(configured_rtss(Path::new(r"C:\definitely\missing\RTSS.exe")).is_none());
        let exe = std::env::current_exe().unwrap();
        assert!(configured_rtss(&exe).is_none(), "wrong file name");
    }

    #[test]
    fn rtss_exe_must_live_in_program_files() {
        assert!(is_rtss_exe(Path::new(r"C:\Program Files (x86)\RivaTuner Statistics Server\RTSS.exe")));
        assert!(is_rtss_exe(Path::new(r"C:\Program Files\RTSS\rtss.EXE")));
        assert!(!is_rtss_exe(Path::new(r"C:\Users\x\RTSS.exe")));
        assert!(!is_rtss_exe(Path::new(r"C:\Program Files\..\Temp\RTSS.exe")));
        assert!(!is_rtss_exe(Path::new(r"C:\Program Files\RTSS\evil.exe")));
    }
}
