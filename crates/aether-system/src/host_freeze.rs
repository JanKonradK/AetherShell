//! Suspend/resume of Windows shell hosts (Start, Search, Widgets) for Full Shell's hard takeover.
//!
//! v6.0-M1-W0 stub: signatures are frozen; W1B implements the bodies.
//!
//! - Only [`ALLOWLIST`] hosts are ever touched, and only when their image lives under
//!   `%SystemRoot%\SystemApps\` or `WindowsApps\MicrosoftWindows.Client.WebExperience_*`
//!   ([`image_path_allowed`]). [`NEVER`] names are rejected even if a caller asks.
//! - `NtSuspendProcess`/`NtResumeProcess` are not in `windows` 0.61; they are resolved from the
//!   already-imported `ntdll.dll` with `GetModuleHandleW` + `GetProcAddress` (no new import).
//! - Probe F: a medium-IL `OpenProcess(PROCESS_SUSPEND_RESUME)` on the AppContainer hosts must
//!   succeed. If it fails on a build, freezing ships disabled and the UI hides the toggles; every
//!   function here then returns `Err` / empty instead of escalating.

use std::path::{Path, PathBuf};

use aether_types::FrozenHost;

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

/// A running host process that matched [`ALLOWLIST`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProc {
    pub name: String,
    pub pid: u32,
    /// Process creation time (FILETIME ticks); guards against pid reuse.
    pub create_time: u64,
    pub image: PathBuf,
}

/// Running processes of the given host kinds whose image path is allowed.
pub fn scan(_kinds: &[HostKind]) -> Vec<HostProc> {
    Vec::new()
}

/// Suspends `p` (optionally trimming its working set) and returns its journal entry.
pub fn freeze(_p: &HostProc, _trim: bool) -> Result<FrozenHost, String> {
    Err("not yet".into())
}

/// Resumes a journalled host; pid, name and create time must all match the live process.
pub fn resume(_f: &FrozenHost) -> Result<(), String> {
    Err("not yet".into())
}

/// Last resort: resumes every running [`ALLOWLIST`] process by name. Returns how many resumed.
pub fn resume_all_by_name() -> usize {
    0
}

/// Whether `p` is a system host image under `sysroot` (`%SystemRoot%`) or the WebExperience package.
pub fn image_path_allowed(_p: &Path, _sysroot: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_and_never_are_disjoint() {
        for (name, _) in ALLOWLIST {
            assert!(!NEVER.iter().any(|n| n.eq_ignore_ascii_case(name)), "{name}");
        }
        assert_eq!(ALLOWLIST.len(), 4);
        assert_eq!(NEVER.len(), 8);
    }

    #[test]
    fn stubs_never_touch_anything() {
        assert!(scan(&[HostKind::Start, HostKind::Search, HostKind::Widgets]).is_empty());
        assert_eq!(resume_all_by_name(), 0);
        assert!(!image_path_allowed(Path::new(r"C:\Windows\explorer.exe"), Path::new(r"C:\Windows")));
    }
}
