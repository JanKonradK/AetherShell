//! Gathers [`WinFacts`] for a top-level window. Read-only: the only process access is
//! `PROCESS_QUERY_LIMITED_INFORMATION` (image name + token elevation), cached per pid.

use std::collections::HashMap;

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessTimes, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
    GA_ROOT, GWL_EXSTYLE, GWL_STYLE,
};

use crate::{WinFacts, WinRect};

/// Pids remembered before the cache is cleared (pid reuse is rare; a clear only re-queries).
const PID_CACHE: usize = 256;

/// `(exe, elevated)` per pid.
#[derive(Debug, Default)]
pub(crate) struct ProcCache(HashMap<u32, (String, bool)>);

impl ProcCache {
    fn get(&mut self, pid: u32) -> (String, bool) {
        if let Some(v) = self.0.get(&pid) {
            return v.clone();
        }
        if self.0.len() >= PID_CACHE {
            self.0.clear();
        }
        let v = query_process(pid);
        self.0.insert(pid, v.clone());
        v
    }

    pub(crate) fn forget(&mut self, pid: u32) {
        self.0.remove(&pid);
    }
}

/// Lower-case exe file name and elevation of `pid`. A process we cannot open, or whose token we
/// cannot read, counts as elevated (it is skipped).
fn query_process(pid: u32) -> (String, bool) {
    // SAFETY: limited-information handle, closed on every path; buffers are sized locals.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (String::new(), true);
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let exe = if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
            exe_name(&String::from_utf16_lossy(&buf[..len as usize]))
        } else {
            String::new()
        };
        let mut token = HANDLE::default();
        let elevated = if OpenProcessToken(h, TOKEN_QUERY, &mut token).is_ok() {
            let mut e = TOKEN_ELEVATION::default();
            let mut got = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some((&raw mut e).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut got,
            )
            .is_ok();
            let _ = CloseHandle(token);
            !ok || e.TokenIsElevated != 0
        } else {
            true
        };
        let _ = CloseHandle(h);
        (exe, elevated)
    }
}

/// Lower-case file name of a full image path.
pub(crate) fn exe_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or("").to_ascii_lowercase()
}

/// When `pid` started: with the pid it names one process for good. `None` when it cannot be asked.
pub(crate) fn created(pid: u32) -> Option<u64> {
    let mut t = [FILETIME::default(); 4];
    let [start, end, kernel, user] = &mut t;
    // SAFETY: limited-information handle, closed right after; out-pointers to locals.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let got = GetProcessTimes(h, start, end, kernel, user);
        let _ = CloseHandle(h);
        got.ok()?;
    }
    Some(u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime))
}

pub(crate) fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: out-pointer to a local.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: fixed buffer.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub(crate) fn win_rect(r: RECT) -> WinRect {
    WinRect::new(r.left, r.top, r.right, r.bottom)
}

/// Work area of the monitor nearest `hwnd`.
pub(crate) fn work_area(hwnd: HWND) -> Option<WinRect> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: cbSize set; read-only queries.
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(mon, &mut mi).as_bool().then(|| win_rect(mi.rcWork))
    }
}

/// Whether `hwnd` is a top-level (root) window.
pub(crate) fn is_root(hwnd: HWND) -> bool {
    // SAFETY: read-only query.
    !hwnd.is_invalid() && unsafe { GetAncestor(hwnd, GA_ROOT) } == hwnd
}

/// Facts for `hwnd`; `game_active` marks the foreground window as the game.
pub(crate) fn gather(hwnd: HWND, procs: &mut ProcCache, game_active: bool) -> WinFacts {
    // SAFETY: read-only queries on a (possibly already destroyed) window; failures read as 0.
    let (style, ex_style, rect, fg) = unsafe {
        let mut rc = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rc);
        (
            GetWindowLongPtrW(hwnd, GWL_STYLE) as u32,
            GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
            win_rect(rc),
            GetForegroundWindow(),
        )
    };
    let pid = window_pid(hwnd);
    // SAFETY: trivial query.
    let own_pid = pid != 0 && pid == unsafe { GetCurrentProcessId() };
    let (exe, elevated) = if pid == 0 || own_pid { (String::new(), false) } else { procs.get(pid) };
    WinFacts {
        style,
        ex_style,
        class: class_name(hwnd),
        exe,
        cloaked: aether_system::windows_ctl::is_cloaked(hwnd),
        elevated,
        rect,
        monitor_rect: work_area(hwnd).unwrap_or_default(),
        own_pid: own_pid || pid == 0,
        is_game: game_active && fg == hwnd,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exe_names_are_lower_case_file_names() {
        assert_eq!(exe_name(r"C:\Program Files\App\Code.EXE"), "code.exe");
        assert_eq!(exe_name("notepad.exe"), "notepad.exe");
        assert_eq!(exe_name(""), "");
        assert_eq!(exe_name("C:/x/y/Z.exe"), "z.exe");
    }

    #[test]
    fn our_process_and_dead_windows_are_never_eligible() {
        let mut procs = ProcCache::default();
        let f = gather(HWND::default(), &mut procs, false);
        assert!(f.own_pid, "pid 0 (no window) is treated as ours");
        assert!(!crate::eligible(&f));
        let (exe, elevated) = procs.get(std::process::id());
        assert!(exe.ends_with(".exe"), "{exe} {elevated}");
        procs.forget(std::process::id());
        assert!(procs.0.is_empty());
        assert!(query_process(0).1, "the idle process cannot be opened: treated as elevated");
    }
}
