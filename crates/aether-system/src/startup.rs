//! Settings ▸ System ▸ Apps & startup backend: startup entries from HKCU/HKLM `Run` and the Startup
//! folders, toggled through `Explorer\StartupApproved` exactly like Task Manager.
//!
//! Rules: `Run` values and Startup-folder files are never deleted or edited; only HKCU
//! `StartupApproved\{Run,StartupFolder}` 12-byte values are written (`02` enabled / `03` disabled
//! + FILETIME); HKLM rows are read-only ("Managed by an administrator"). Every registry access is
//! parameterised by root key + base path so tests run against `HKCU\Software\AetherShellTest`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{Interface, HSTRING};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_WOW64_64KEY, REG_BINARY, REG_EXPAND_SZ, REG_SAM_FLAGS, REG_SZ,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_Startup, IShellLinkW, SHGetKnownFolderPath, ShellLink, KNOWN_FOLDER_FLAG,
};

use crate::reg::{expand_env, utf16_bytes_to_string, Key};

/// Where a startup entry is registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartupSource {
    HkcuRun,
    HklmRun,
    HklmRunWow64,
    UserStartupFolder,
    CommonStartupFolder,
}

impl StartupSource {
    /// Whether AetherShell may toggle entries from this source (HKCU only).
    pub const fn user_writable(self) -> bool {
        matches!(self, Self::HkcuRun | Self::UserStartupFolder)
    }

    /// Value-holding subkey under `Explorer\StartupApproved`.
    const fn approved_subkey(self) -> &'static str {
        match self {
            Self::HkcuRun | Self::HklmRun => "Run",
            Self::HklmRunWow64 => "Run32",
            Self::UserStartupFolder | Self::CommonStartupFolder => "StartupFolder",
        }
    }
}

/// One startup entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupEntry {
    /// `Run` value name or shortcut file name; the key passed back to [`set_enabled`].
    pub name: String,
    pub source: StartupSource,
    /// Resolved executable, if any (shown only in a collapsed detail, never by default).
    pub target: Option<PathBuf>,
    pub enabled: bool,
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_WOW64: &str = r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";

/// Seconds between 1601-01-01 and 1970-01-01.
const FILETIME_UNIX_OFFSET_SECS: u64 = 11_644_473_600;

// ---- Pure helpers ---------------------------------------------------------------------------

/// `StartupApproved` value → enabled? Even first byte (`02`, `06`) = enabled, odd (`03`, `07`) =
/// disabled; anything shorter than 4 bytes is ignored (treated as "no override").
fn parse_approved(data: &[u8]) -> Option<bool> {
    (data.len() >= 4).then(|| data[0] & 1 == 0)
}

/// 12-byte `StartupApproved` value as Task Manager writes it.
fn approved_bytes(enabled: bool, filetime: u64) -> [u8; 12] {
    let mut b = [0u8; 12];
    b[0] = if enabled { 0x02 } else { 0x03 };
    if !enabled {
        b[4..].copy_from_slice(&filetime.to_le_bytes());
    }
    b
}

/// FILETIME ticks (100 ns since 1601) for `t`.
fn filetime(t: SystemTime) -> u64 {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    (d.as_secs() + FILETIME_UNIX_OFFSET_SECS) * 10_000_000 + u64::from(d.subsec_nanos() / 100)
}

/// Executable of a `Run` command line (`"C:\a b\x.exe" -arg`, `%WINDIR%\x.exe /s`, `x.exe`).
fn command_target(cmd: &str) -> Option<PathBuf> {
    let cmd = expand_env(cmd.trim());
    let exe = if let Some(rest) = cmd.strip_prefix('"') {
        rest.split('"').next().unwrap_or_default().to_string()
    } else if let Some(i) = cmd.to_ascii_lowercase().find(".exe") {
        cmd[..i + 4].to_string()
    } else {
        cmd.split_whitespace().next().unwrap_or_default().to_string()
    };
    let exe = exe.trim();
    (!exe.is_empty()).then(|| PathBuf::from(exe))
}

/// Shortcut / program files that count as Startup-folder entries.
fn is_startup_file(p: &Path) -> bool {
    let name = p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    !name.is_empty() && name != "desktop.ini" && !name.starts_with('.') && !name.starts_with("~$")
}

// ---- Readers (parameterised) ---------------------------------------------------------------

/// `(name, command)` of every named string value of a `Run` key.
fn read_run(root: HKEY, path: &str, view: REG_SAM_FLAGS) -> Vec<(String, String)> {
    let Some(k) = Key::open(root, path, view) else { return Vec::new() };
    k.values()
        .into_iter()
        .filter(|(n, ty, _)| !n.is_empty() && (*ty == REG_SZ || *ty == REG_EXPAND_SZ))
        .map(|(n, _, data)| (n, utf16_bytes_to_string(&data)))
        .collect()
}

/// Lower-cased value name → enabled, for one `StartupApproved\<sub>` key.
fn read_approved(root: HKEY, path: &str, view: REG_SAM_FLAGS) -> HashMap<String, bool> {
    let Some(k) = Key::open(root, path, view) else { return HashMap::new() };
    k.values()
        .into_iter()
        .filter(|(_, ty, _)| *ty == REG_BINARY)
        .filter_map(|(n, _, data)| parse_approved(&data).map(|e| (n.to_lowercase(), e)))
        .collect()
}

/// One place startup entries are read from.
struct Spec {
    source: StartupSource,
    /// `Run` key, or `None` for a Startup folder.
    run: Option<(HKEY, String, REG_SAM_FLAGS)>,
    folder: Option<PathBuf>,
    /// `StartupApproved` base (root, path without the `Run`/`StartupFolder` leaf, view).
    approved: (HKEY, String, REG_SAM_FLAGS),
}

fn list_specs(specs: &[Spec], resolve_lnk: impl Fn(&Path) -> Option<PathBuf>) -> Vec<StartupEntry> {
    let mut out = Vec::new();
    for s in specs {
        let (aroot, abase, aview) = &s.approved;
        let approved = read_approved(*aroot, &format!(r"{abase}\{}", s.source.approved_subkey()), *aview);
        let enabled = |name: &str| approved.get(&name.to_lowercase()).copied().unwrap_or(true);
        if let Some((root, path, view)) = &s.run {
            for (name, cmd) in read_run(*root, path, *view) {
                out.push(StartupEntry { enabled: enabled(&name), target: command_target(&cmd), source: s.source, name });
            }
        }
        if let Some(dir) = &s.folder {
            let Ok(rd) = std::fs::read_dir(dir) else { continue };
            let mut files: Vec<PathBuf> =
                rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && is_startup_file(p)).collect();
            files.sort();
            for p in files {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let is_lnk = p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"));
                let target = if is_lnk { resolve_lnk(&p) } else { Some(p.clone()) };
                out.push(StartupEntry { enabled: enabled(&name), target, source: s.source, name });
            }
        }
    }
    out
}

/// Writes the `StartupApproved` value for `entry` under `root\approved_base`. Never touches `Run`.
fn set_approved_in(root: HKEY, approved_base: &str, entry: &StartupEntry, enabled: bool, now: SystemTime) -> Result<(), String> {
    if !entry.source.user_writable() {
        return Err("Managed by an administrator".into());
    }
    if entry.name.is_empty() || entry.name.contains('\\') {
        return Err("Unknown startup entry".into());
    }
    let key = Key::create(root, &format!(r"{approved_base}\{}", entry.source.approved_subkey()))?;
    key.set_binary(&entry.name, &approved_bytes(enabled, filetime(now)))
}

// ---- Shell plumbing ------------------------------------------------------------------------

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    // SAFETY: the returned CoTaskMem string is copied and freed exactly once.
    unsafe {
        let p = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.is_empty()).map(PathBuf::from)
    }
}

/// Resolves a `.lnk` target on the current thread (COM initialised by the caller's guard).
fn resolve_shortcut(lnk: &Path) -> Option<PathBuf> {
    // SAFETY: interfaces are released on drop; the path buffer is sized and NUL-terminated.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        persist.Load(&HSTRING::from(lnk.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        // SAFETY: balanced in Drop only when this call succeeded (S_OK / S_FALSE).
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches a successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

// ---- Public API ----------------------------------------------------------------------------

/// Every startup entry from all sources (HKCU first; HKLM rows are read-only).
pub fn list() -> Vec<StartupEntry> {
    let hkcu_approved = (HKEY_CURRENT_USER, APPROVED.to_string(), REG_SAM_FLAGS(0));
    let hklm_approved = (HKEY_LOCAL_MACHINE, APPROVED.to_string(), KEY_WOW64_64KEY);
    let specs = [
        Spec {
            source: StartupSource::HkcuRun,
            run: Some((HKEY_CURRENT_USER, RUN.into(), REG_SAM_FLAGS(0))),
            folder: None,
            approved: hkcu_approved.clone(),
        },
        Spec { source: StartupSource::UserStartupFolder, run: None, folder: known_folder(&FOLDERID_Startup), approved: hkcu_approved },
        Spec {
            source: StartupSource::HklmRun,
            run: Some((HKEY_LOCAL_MACHINE, RUN.into(), KEY_WOW64_64KEY)),
            folder: None,
            approved: hklm_approved.clone(),
        },
        Spec {
            source: StartupSource::HklmRunWow64,
            run: Some((HKEY_LOCAL_MACHINE, RUN_WOW64.into(), KEY_WOW64_64KEY)),
            folder: None,
            approved: hklm_approved.clone(),
        },
        Spec {
            source: StartupSource::CommonStartupFolder,
            run: None,
            folder: known_folder(&FOLDERID_CommonStartup),
            approved: hklm_approved,
        },
    ];
    let _com = ComGuard::init();
    list_specs(&specs, resolve_shortcut)
}

/// Enables or disables `entry` through HKCU `StartupApproved`; HKLM rows return `Err`.
pub fn set_enabled(entry: &StartupEntry, enabled: bool) -> Result<(), String> {
    set_approved_in(HKEY_CURRENT_USER, APPROVED, entry, enabled, SystemTime::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reg::TestKey;
    use std::time::Duration;

    #[test]
    fn only_user_sources_are_writable() {
        assert!(StartupSource::HkcuRun.user_writable() && StartupSource::UserStartupFolder.user_writable());
        assert!(!StartupSource::HklmRun.user_writable() && !StartupSource::CommonStartupFolder.user_writable());
        assert!(!StartupSource::HklmRunWow64.user_writable());
    }

    #[test]
    fn approved_value_format() {
        assert_eq!(parse_approved(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), Some(true));
        assert_eq!(parse_approved(&[3, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]), Some(false));
        assert_eq!(parse_approved(&[6, 0, 0, 0]), Some(true));
        assert_eq!(parse_approved(&[7, 0, 0, 0]), Some(false));
        assert_eq!(parse_approved(&[3]), None);
        let ft = filetime(UNIX_EPOCH + Duration::from_secs(1));
        assert_eq!(ft, (FILETIME_UNIX_OFFSET_SECS + 1) * 10_000_000);
        assert_eq!(approved_bytes(true, ft), [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let off = approved_bytes(false, ft);
        assert_eq!(&off[..4], &[3, 0, 0, 0]);
        assert_eq!(u64::from_le_bytes(off[4..].try_into().unwrap()), ft);
    }

    #[test]
    fn command_targets() {
        assert_eq!(command_target(r#""C:\Program Files\A b\app.exe" --min"#), Some(PathBuf::from(r"C:\Program Files\A b\app.exe")));
        assert_eq!(command_target(r"C:\Tools\x.EXE /background"), Some(PathBuf::from(r"C:\Tools\x.EXE")));
        assert_eq!(command_target("rundll32 shell32.dll,Foo"), Some(PathBuf::from("rundll32")));
        assert_eq!(command_target("   "), None);
        let windir = std::env::var("WINDIR").unwrap();
        assert_eq!(command_target(r"%WINDIR%\notepad.exe /s"), Some(PathBuf::from(format!(r"{windir}\notepad.exe"))));
        assert!(!is_startup_file(Path::new(r"C:\s\desktop.ini")));
        assert!(is_startup_file(Path::new(r"C:\s\Tool.lnk")));
    }

    #[test]
    fn list_and_toggle_in_test_key_never_touch_run() {
        let t = TestKey::new("startup");
        let run_path = format!(r"{}\Run", t.path);
        let approved_base = format!(r"{}\StartupApproved", t.path);
        let run = Key::create(HKEY_CURRENT_USER, &run_path).unwrap();
        run.set_string("App1", r#""C:\Apps\one.exe" --min"#).unwrap();
        run.set_string("App2", r"C:\Apps\two.exe").unwrap();
        Key::create(HKEY_CURRENT_USER, &format!(r"{approved_base}\Run"))
            .unwrap()
            .set_binary("App2", &approved_bytes(false, 1))
            .unwrap();
        let dir = std::env::temp_dir().join(format!("aether-startup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Tool.lnk"), b"not a real link").unwrap();
        std::fs::write(dir.join("desktop.ini"), b"").unwrap();
        let ap = (HKEY_CURRENT_USER, approved_base.clone(), REG_SAM_FLAGS(0));
        let specs = [
            Spec { source: StartupSource::HkcuRun, run: Some((HKEY_CURRENT_USER, run_path.clone(), REG_SAM_FLAGS(0))), folder: None, approved: ap.clone() },
            Spec { source: StartupSource::UserStartupFolder, run: None, folder: Some(dir.clone()), approved: ap.clone() },
            Spec { source: StartupSource::HklmRun, run: Some((HKEY_CURRENT_USER, run_path.clone(), REG_SAM_FLAGS(0))), folder: None, approved: ap },
        ];
        let listed = list_specs(&specs, |_| None);
        let find = |v: &[StartupEntry], n: &str, s: StartupSource| v.iter().find(|e| e.name == n && e.source == s).cloned().unwrap();
        assert_eq!(listed.len(), 5, "{listed:?}");
        let app1 = find(&listed, "App1", StartupSource::HkcuRun);
        assert!(app1.enabled);
        assert_eq!(app1.target.as_deref(), Some(Path::new(r"C:\Apps\one.exe")));
        assert!(!find(&listed, "App2", StartupSource::HkcuRun).enabled);
        let tool = find(&listed, "Tool.lnk", StartupSource::UserStartupFolder);
        assert!(tool.enabled && tool.target.is_none());

        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        set_approved_in(HKEY_CURRENT_USER, &approved_base, &app1, false, now).unwrap();
        set_approved_in(HKEY_CURRENT_USER, &approved_base, &tool, false, now).unwrap();
        let hklm_row = find(&listed, "App1", StartupSource::HklmRun);
        assert_eq!(set_approved_in(HKEY_CURRENT_USER, &approved_base, &hklm_row, false, now).unwrap_err(), "Managed by an administrator");
        let again = list_specs(&specs, |_| None);
        assert!(!find(&again, "App1", StartupSource::HkcuRun).enabled);
        assert!(!find(&again, "Tool.lnk", StartupSource::UserStartupFolder).enabled);
        let raw = Key::open(HKEY_CURRENT_USER, &format!(r"{approved_base}\Run"), REG_SAM_FLAGS(0)).unwrap().bytes("App1").unwrap().1;
        assert_eq!(raw.len(), 12);
        assert_eq!(&raw[..4], &[3, 0, 0, 0]);
        assert_eq!(u64::from_le_bytes(raw[4..].try_into().unwrap()), filetime(now));

        set_approved_in(HKEY_CURRENT_USER, &approved_base, &app1, true, now).unwrap();
        assert!(find(&list_specs(&specs, |_| None), "App1", StartupSource::HkcuRun).enabled);
        // `Run` values and Startup-folder files are untouched.
        assert_eq!(read_run(HKEY_CURRENT_USER, &run_path, REG_SAM_FLAGS(0)).len(), 2);
        assert!(dir.join("Tool.lnk").is_file());
        drop(run);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_list_is_read_only() {
        for e in list() {
            assert!(!e.name.is_empty());
        }
    }
}
