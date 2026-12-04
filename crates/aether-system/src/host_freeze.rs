//! Suspend/resume of Windows shell hosts (Start, Search, Widgets) for Full Shell's hard takeover.
//!
//! - Only [`ALLOWLIST`] hosts are ever touched, and only when their image lives under
//!   `%SystemRoot%\SystemApps\` or `WindowsApps\MicrosoftWindows.Client.WebExperience_*`
//!   ([`image_path_allowed`]). [`NEVER`] names are rejected even if a caller asks.
//! - `NtSuspendProcess`/`NtResumeProcess` are not in `windows` 0.61; they are resolved from the
//!   already-imported `ntdll.dll` with `GetModuleHandleW` + `GetProcAddress` (no new import).
//! - Every suspend/resume first re-checks the live process: image basename, allowed image path and
//!   creation time (`GetProcessTimes`) must all match, so a reused pid is never touched.
//! - Probe F: a medium-IL `OpenProcess(PROCESS_SUSPEND_RESUME)` on the AppContainer hosts must
//!   succeed. If it fails on a build, freezing ships disabled and the UI hides the toggles; every
//!   function here then returns `Err` / empty instead of escalating.

use std::path::{Component, Path, PathBuf};

use aether_types::FrozenHost;
use windows::core::{s, w, PCSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TokenSessionId, TOKEN_QUERY};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_QUOTA, PROCESS_SUSPEND_RESUME,
};

/// Which shell host a process belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostKind {
    Start,
    Search,
    Widgets,
}

/// Exe names (case-insensitive) that may be frozen, and the host they belong to.
pub const ALLOWLIST: &[(&str, HostKind)] = &[
    ("StartMenuExperienceHost.exe", HostKind::Start),
    ("SearchHost.exe", HostKind::Search),
    ("Widgets.exe", HostKind::Widgets),
    ("WidgetService.exe", HostKind::Widgets),
];

/// Exe names (case-insensitive) that are never suspended, whatever the caller asks.
pub const NEVER: &[&str] = &[
    "ShellExperienceHost.exe",
    "explorer.exe",
    "dwm.exe",
    "csrss.exe",
    "TextInputHost.exe",
    "ctfmon.exe",
    "winlogon.exe",
    "sihost.exe",
];

/// Package directory prefix of the Widgets host under `WindowsApps`.
const WEB_EXPERIENCE_PREFIX: &str = "microsoftwindows.client.webexperience_";

/// A running host process that matched [`ALLOWLIST`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProc {
    pub name: String,
    pub pid: u32,
    /// Process creation time (FILETIME ticks); guards against pid reuse.
    pub create_time: u64,
    pub image: PathBuf,
}

// ---- Name / path policy (pure) -------------------------------------------------------------

/// Whether `name` (an exe basename) is on the [`NEVER`] list.
pub fn is_never(name: &str) -> bool {
    NEVER.iter().any(|n| n.eq_ignore_ascii_case(name.trim()))
}

/// Host kind of an allowlisted exe basename; `None` for anything else (and always for [`NEVER`]).
pub fn allowlisted(name: &str) -> Option<HostKind> {
    if is_never(name) {
        return None;
    }
    ALLOWLIST.iter().find(|(n, _)| n.eq_ignore_ascii_case(name.trim())).map(|&(_, k)| k)
}

fn lower_parts(p: &Path) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for c in p.components() {
        match c {
            Component::Prefix(px) => out.push(px.as_os_str().to_string_lossy().to_ascii_lowercase()),
            Component::RootDir => out.push(String::from("\\")),
            Component::Normal(n) => out.push(n.to_string_lossy().to_ascii_lowercase()),
            // `.` / `..` never appear in a real image path; refuse anything that is not canonical.
            Component::CurDir | Component::ParentDir => return None,
        }
    }
    Some(out)
}

fn basename(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Whether `p` is an allowlisted host image under `sysroot\SystemApps\<package>\…` or
/// `[<drive>:\Program Files]\WindowsApps\MicrosoftWindows.Client.WebExperience_*\…`.
/// [`NEVER`] names and non-allowlisted basenames are always rejected.
pub fn image_path_allowed(p: &Path, sysroot: &Path) -> bool {
    let name = basename(p);
    if allowlisted(&name).is_none() || !p.is_absolute() {
        return false;
    }
    let (Some(parts), Some(root)) = (lower_parts(p), lower_parts(sysroot)) else {
        return false;
    };
    // Must be a drive-letter path (`C:` prefix + root), never UNC or verbatim.
    let drive_ok = |s: &str| s.len() == 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':';
    if parts.len() < 3 || !drive_ok(&parts[0]) || parts[1] != "\\" {
        return false;
    }
    // %SystemRoot%\SystemApps\<package>\[…\]<exe>
    let rest_after = |prefix: &[String]| parts.strip_prefix(prefix).map(<[String]>::len);
    if root.len() >= 3 && drive_ok(&root[0]) {
        let mut sys_apps = root.clone();
        sys_apps.push("systemapps".into());
        if let Some(n) = rest_after(&sys_apps) {
            return n >= 2;
        }
    }
    // <drive>:\Program Files\WindowsApps\<WebExperience package>\…\<exe> or <drive>:\WindowsApps\…
    let tail = &parts[2..];
    let tail = match tail {
        [pf, rest @ ..] if pf == "program files" => rest,
        _ => tail,
    };
    matches!(tail, [wa, pkg, _, ..] if wa == "windowsapps" && pkg.starts_with(WEB_EXPERIENCE_PREFIX) && pkg.len() > WEB_EXPERIENCE_PREFIX.len())
}

/// Checks a live process against the identity recorded when it was found or frozen.
fn identity_matches(expect_name: &str, expect_create: u64, live_image: &Path, live_create: u64) -> Result<(), String> {
    if live_create != expect_create {
        return Err(format!("{expect_name}: creation time changed (pid reused)"));
    }
    if !basename(live_image).eq_ignore_ascii_case(expect_name) {
        return Err(format!("{expect_name}: image is now {}", basename(live_image)));
    }
    Ok(())
}

// ---- Win32 plumbing ------------------------------------------------------------------------

/// Owned process / snapshot handle.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: handle from a successful open, closed exactly once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Result<Handle, String> {
    // SAFETY: plain OpenProcess; the handle is owned by `Handle`.
    unsafe { OpenProcess(access, false, pid) }.map(Handle).map_err(|e| format!("open pid {pid}: {}", e.message()))
}

fn image_of(h: &Handle) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf`/`len` describe a writable buffer.
    unsafe { QueryFullProcessImageNameW(h.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])))
}

fn create_time_of(h: &Handle) -> Option<u64> {
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: four valid FILETIME out-pointers.
    unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) }.ok()?;
    Some((u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime))
}

fn session_of(process: HANDLE) -> Option<u32> {
    let mut token = HANDLE::default();
    // SAFETY: token handle is owned by `Handle` below.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.ok()?;
    let token = Handle(token);
    let mut sid = 0u32;
    let mut len = 0u32;
    // SAFETY: DWORD-sized output for TokenSessionId.
    unsafe {
        GetTokenInformation(token.0, TokenSessionId, Some((&mut sid as *mut u32).cast()), 4, &mut len)
    }
    .ok()?;
    Some(sid)
}

/// `false` only when the process provably runs in another session (another signed-in user).
fn same_session(h: &Handle) -> bool {
    // SAFETY: pseudo-handle of this process; never closed.
    let mine = session_of(unsafe { GetCurrentProcess() });
    match (mine, session_of(h.0)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

fn windows_dir() -> PathBuf {
    let mut buf = [0u16; 260];
    // SAFETY: writable buffer; the return is the length without NUL (or required size if larger).
    let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return PathBuf::from(r"C:\Windows");
    }
    PathBuf::from(String::from_utf16_lossy(&buf[..n]))
}

/// `NTSTATUS NTAPI Nt{Suspend,Resume}Process(HANDLE)`.
type NtProcessFn = unsafe extern "system" fn(HANDLE) -> i32;

fn ntdll_fn(name: PCSTR) -> Option<NtProcessFn> {
    // SAFETY: ntdll is always loaded; the export has the documented `NTSTATUS(HANDLE)` shape.
    unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let f = GetProcAddress(ntdll, name)?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, NtProcessFn>(f))
    }
}

fn nt_suspend(h: &Handle) -> Result<(), String> {
    let f = ntdll_fn(s!("NtSuspendProcess")).ok_or("NtSuspendProcess unavailable")?;
    // SAFETY: `h` holds PROCESS_SUSPEND_RESUME.
    let st = unsafe { f(h.0) };
    if st >= 0 { Ok(()) } else { Err(format!("NtSuspendProcess: 0x{:08X}", st as u32)) }
}

fn nt_resume(h: &Handle) -> Result<(), String> {
    let f = ntdll_fn(s!("NtResumeProcess")).ok_or("NtResumeProcess unavailable")?;
    // SAFETY: `h` holds PROCESS_SUSPEND_RESUME.
    let st = unsafe { f(h.0) };
    if st >= 0 { Ok(()) } else { Err(format!("NtResumeProcess: 0x{:08X}", st as u32)) }
}

/// `(pid, exe basename)` of every running process.
fn processes() -> Vec<(u32, String)> {
    // SAFETY: snapshot handle owned by `Handle`; `pe.dwSize` set before the first call.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return Vec::new();
        };
        let snap = Handle(snap);
        let mut pe = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut out = Vec::new();
        let mut ok = Process32FirstW(snap.0, &mut pe).is_ok();
        while ok {
            let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
            out.push((pe.th32ProcessID, String::from_utf16_lossy(&pe.szExeFile[..len])));
            ok = Process32NextW(snap.0, &mut pe).is_ok();
        }
        out
    }
}

/// Opens `pid` and verifies it is still the allowlisted host `name` created at `create_time`.
fn open_verified(pid: u32, name: &str, create_time: u64, access: PROCESS_ACCESS_RIGHTS) -> Result<Handle, String> {
    if is_never(name) {
        return Err(format!("{name} is never frozen"));
    }
    if allowlisted(name).is_none() {
        return Err(format!("{name} is not a freezable shell host"));
    }
    let h = open(pid, access)?;
    let image = image_of(&h).ok_or_else(|| format!("{name}: image path unavailable"))?;
    let live_create = create_time_of(&h).ok_or_else(|| format!("{name}: process times unavailable"))?;
    identity_matches(name, create_time, &image, live_create)?;
    if !image_path_allowed(&image, &windows_dir()) {
        return Err(format!("{name}: image outside SystemApps/WebExperience"));
    }
    if !same_session(&h) {
        return Err(format!("{name}: belongs to another session"));
    }
    Ok(h)
}

// ---- Public API ----------------------------------------------------------------------------

/// Running processes of the given host kinds whose image path is allowed (this session only).
pub fn scan(kinds: &[HostKind]) -> Vec<HostProc> {
    if kinds.is_empty() {
        return Vec::new();
    }
    let sysroot = windows_dir();
    let mut out = Vec::new();
    for (pid, name) in processes() {
        if pid == 0 || is_never(&name) {
            continue;
        }
        let Some(kind) = allowlisted(&name) else { continue };
        if !kinds.contains(&kind) {
            continue;
        }
        let Ok(h) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { continue };
        let (Some(image), Some(create_time)) = (image_of(&h), create_time_of(&h)) else { continue };
        if !basename(&image).eq_ignore_ascii_case(&name) || !image_path_allowed(&image, &sysroot) || !same_session(&h) {
            continue;
        }
        out.push(HostProc { name, pid, create_time, image });
    }
    out
}

/// Suspends `p` (optionally trimming its working set) and returns its journal entry.
///
/// The caller journals `FrozenHost { name, pid, create_time }` *before* calling this, so a crash
/// mid-way still leaves a resumable record.
pub fn freeze(p: &HostProc, trim: bool) -> Result<FrozenHost, String> {
    if !image_path_allowed(&p.image, &windows_dir()) || !basename(&p.image).eq_ignore_ascii_case(&p.name) {
        return Err(format!("{}: image outside SystemApps/WebExperience", p.name));
    }
    let base = PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION;
    let (h, can_trim) = if trim {
        match open_verified(p.pid, &p.name, p.create_time, base | PROCESS_SET_QUOTA | PROCESS_QUERY_INFORMATION) {
            Ok(h) => (h, true),
            // The trim rights may be denied on AppContainer hosts; freeze without trimming.
            Err(_) => (open_verified(p.pid, &p.name, p.create_time, base)?, false),
        }
    } else {
        (open_verified(p.pid, &p.name, p.create_time, base)?, false)
    };
    nt_suspend(&h)?;
    if can_trim {
        // SAFETY: handle holds PROCESS_SET_QUOTA | PROCESS_QUERY_INFORMATION. Failure is harmless.
        let _ = unsafe { K32EmptyWorkingSet(h.0) };
    }
    Ok(FrozenHost { name: p.name.clone(), pid: p.pid, create_time: p.create_time })
}

/// Resumes a journalled host; pid, name and create time must all match the live process.
/// A process that exited or whose pid was reused returns `Err` and is left alone.
pub fn resume(f: &FrozenHost) -> Result<(), String> {
    let h = open_verified(f.pid, &f.name, f.create_time, PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION)?;
    nt_resume(&h)
}

/// Last resort: resumes every running [`ALLOWLIST`] process by name (allowed image path, this
/// session). A resume on a host that is not suspended is a no-op. Returns how many resumed.
pub fn resume_all_by_name() -> usize {
    let all = [HostKind::Start, HostKind::Search, HostKind::Widgets];
    scan(&all)
        .iter()
        .filter(|p| {
            open_verified(p.pid, &p.name, p.create_time, PROCESS_SUSPEND_RESUME | PROCESS_QUERY_LIMITED_INFORMATION)
                .and_then(|h| nt_resume(&h))
                .is_ok()
        })
        .count()
}

/// Whether `NtSuspendProcess`/`NtResumeProcess` resolve on this build (diagnostics only).
pub fn ntdll_available() -> bool {
    ntdll_fn(s!("NtSuspendProcess")).is_some() && ntdll_fn(s!("NtResumeProcess")).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SYS: &str = r"C:\Windows";

    fn ok(p: &str) -> bool {
        image_path_allowed(Path::new(p), Path::new(SYS))
    }

    #[test]
    fn allowlist_and_never_are_disjoint() {
        for (name, _) in ALLOWLIST {
            assert!(!NEVER.iter().any(|n| n.eq_ignore_ascii_case(name)), "{name}");
            assert!(allowlisted(name).is_some());
        }
        assert_eq!(ALLOWLIST.len(), 4);
        assert_eq!(NEVER.len(), 8);
        for n in NEVER {
            assert!(is_never(n) && is_never(&n.to_uppercase()) && allowlisted(n).is_none(), "{n}");
        }
        assert_eq!(allowlisted("searchhost.EXE"), Some(HostKind::Search));
        assert_eq!(allowlisted("notepad.exe"), None);
    }

    #[test]
    fn image_paths_accepted() {
        assert!(ok(r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe"));
        assert!(ok(r"C:\WINDOWS\SystemApps\MicrosoftWindows.Client.CBS_cw5n1h2txyewy\SearchHost.exe"));
        assert!(ok(r"C:\Program Files\WindowsApps\MicrosoftWindows.Client.WebExperience_524.34401.20.0_x64__cw5n1h2txyewy\Dashboard\Widgets.exe"));
        assert!(ok(r"D:\WindowsApps\MicrosoftWindows.Client.WebExperience_1.0_x64__cw5n1h2txyewy\WidgetService.exe"));
        assert!(image_path_allowed(
            Path::new(r"D:\Win\SystemApps\Pkg_x\SearchHost.exe"),
            Path::new(r"D:\Win")
        ));
    }

    #[test]
    fn image_paths_rejected() {
        for p in [
            // Arbitrary user-writable locations.
            r"C:\Users\someone\AppData\Local\Temp\SearchHost.exe",
            r"C:\Users\someone\SystemApps\Pkg\SearchHost.exe",
            r"C:\Users\someone\AppData\Local\Microsoft\WindowsApps\MicrosoftWindows.Client.WebExperience_1\Widgets.exe",
            r"C:\Temp\SystemApps\Pkg\StartMenuExperienceHost.exe",
            r"C:\Windows\Temp\SearchHost.exe",
            // Directly in SystemApps (no package dir), System32, traversal, relative, UNC.
            r"C:\Windows\SystemApps\SearchHost.exe",
            r"C:\Windows\System32\SearchHost.exe",
            r"C:\Windows\SystemApps\Pkg\..\..\..\Users\x\SearchHost.exe",
            r"Windows\SystemApps\Pkg\SearchHost.exe",
            r"\\server\share\Windows\SystemApps\Pkg\SearchHost.exe",
            // Wrong WindowsApps package or bare prefix.
            r"C:\Program Files\WindowsApps\Microsoft.WidgetsPlatformRuntime_1.0\WidgetService.exe",
            r"C:\Program Files\WindowsApps\MicrosoftWindows.Client.WebExperience_\Widgets.exe",
            r"C:\Program Files\WindowsApps\Widgets.exe",
            // Allowed location but not an allowlisted name.
            r"C:\Windows\SystemApps\Pkg\cmd.exe",
        ] {
            assert!(!ok(p), "{p}");
        }
        // Different system root.
        assert!(!image_path_allowed(
            Path::new(r"C:\Windows\SystemApps\Pkg\SearchHost.exe"),
            Path::new(r"D:\Windows")
        ));
    }

    #[test]
    fn never_names_rejected_even_in_allowed_locations() {
        for n in NEVER {
            let p = format!(r"C:\Windows\SystemApps\ShellExperienceHost_cw5n1h2txyewy\{n}");
            assert!(!ok(&p), "{p}");
            let host = HostProc { name: (*n).into(), pid: std::process::id(), create_time: 1, image: p.into() };
            assert!(freeze(&host, true).is_err());
            assert!(resume(&FrozenHost { name: (*n).into(), pid: std::process::id(), create_time: 1 }).is_err());
        }
        let all = scan(&[HostKind::Start, HostKind::Search, HostKind::Widgets]);
        assert!(all.iter().all(|p| allowlisted(&p.name).is_some() && !is_never(&p.name)), "{all:?}");
        assert!(scan(&[]).is_empty());
    }

    #[test]
    fn creation_time_and_name_must_match() {
        let img = Path::new(r"C:\Windows\SystemApps\Pkg\SearchHost.exe");
        assert!(identity_matches("SearchHost.exe", 42, img, 42).is_ok());
        assert!(identity_matches("searchhost.exe", 42, img, 42).is_ok());
        assert!(identity_matches("SearchHost.exe", 42, img, 43).unwrap_err().contains("pid reused"));
        assert!(identity_matches("SearchHost.exe", 42, Path::new(r"C:\x\other.exe"), 42).is_err());
    }

    /// A real, harmless child stands in for a reused pid: every path must refuse it *before* any
    /// suspend, whether the journal's creation time or name is wrong.
    #[test]
    fn live_pid_reuse_is_refused() {
        let mut child = std::process::Command::new("ping.exe")
            .args(["-n", "20", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let h = open(pid, PROCESS_QUERY_LIMITED_INFORMATION).unwrap();
        let created = create_time_of(&h).unwrap();
        let image = image_of(&h).unwrap();
        assert!(identity_matches("PING.EXE", created, &image, created).is_ok());
        assert!(identity_matches("ping.exe", created + 1, &image, created).is_err());
        let fake = |create_time| FrozenHost { name: "SearchHost.exe".into(), pid, create_time };
        assert!(resume(&fake(created)).is_err(), "name mismatch");
        assert!(resume(&fake(created + 1)).is_err(), "creation time mismatch");
        let hp = HostProc {
            name: "SearchHost.exe".into(),
            pid,
            create_time: created,
            image: r"C:\Windows\SystemApps\Pkg\SearchHost.exe".into(),
        };
        assert!(freeze(&hp, false).is_err());
        assert!(freeze(&hp, true).is_err());
        let _ = child.kill();
        let _ = child.wait();
        assert!(resume(&fake(created)).is_err(), "exited process");
    }

    #[test]
    fn ntdll_exports_resolve() {
        assert!(ntdll_available());
        assert!(windows_dir().join("System32").is_dir());
    }

    #[test]
    #[ignore = "lists this machine's shell hosts; run with --ignored --nocapture"]
    fn live_scan() {
        for p in scan(&[HostKind::Start, HostKind::Search, HostKind::Widgets]) {
            println!("{} pid={} created={} {}", p.name, p.pid, p.create_time, p.image.display());
        }
    }
}
