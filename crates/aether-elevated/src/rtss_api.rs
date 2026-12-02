//! Live RTSS profile control through MSI's Authenticode-verified `RTSSHooks64.dll`.
//!
//! `RTSSProfileInterface.h` declares plain `typedef X (*PFN...)` pointers, so every export is
//! `__cdecl` (`extern "C"`). The DLL keeps one "current profile" per process, so every call
//! sequence runs under [`lock`]. The library is never freed once loaded.

use std::ffi::{c_char, c_void, CString};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::core::{s, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND};
use windows::Win32::Security::Cryptography::CertGetNameStringW;
use windows::Win32::Security::WinTrust::{
    WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
    WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE,
    WTD_STATEACTION_VERIFY, WTD_UI_NONE,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};

/// Exact Authenticode signer subject CN required on `RTSSHooks64.dll`.
pub const MSI_SIGNER_CN: &str = "MICRO-STAR INTERNATIONAL CO., LTD.";
const RTSS_KEYS: [&str; 2] = [r"SOFTWARE\WOW6432Node\Unwinder\RTSS", r"SOFTWARE\Unwinder\RTSS"];
const DEFAULT_INSTALL_DIR: &str = r"C:\Program Files (x86)\RivaTuner Statistics Server";
/// `CERT_NAME_ATTR_TYPE` with `szOID_COMMON_NAME`.
const CERT_NAME_ATTR_TYPE: u32 = 3;

type PfnEnumProfiles = unsafe extern "C" fn(list: *mut u8, size: u32) -> u32;
type PfnProfile = unsafe extern "C" fn(profile: *const c_char);
type PfnGetProperty = unsafe extern "C" fn(name: *const c_char, data: *mut u8, size: u32) -> i32;
type PfnSetProperty = unsafe extern "C" fn(name: *const c_char, data: *const u8, size: u32) -> i32;
type PfnUpdateProfiles = unsafe extern "C" fn();

/// Hard-coded RTSS profile properties; callers can never name an arbitrary property.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prop {
    FramerateLimit,
    FramerateLimitDenominator,
    AppDetectionLevel,
    EnableFloatingInjectionAddress,
}

impl Prop {
    fn name(self) -> PCSTR {
        match self {
            Self::FramerateLimit => s!("FramerateLimit"),
            Self::FramerateLimitDenominator => s!("FramerateLimitDenominator"),
            Self::AppDetectionLevel => s!("AppDetectionLevel"),
            Self::EnableFloatingInjectionAddress => s!("EnableFloatingInjectionAddress"),
        }
    }
}

struct RtssApi {
    load: PfnProfile,
    save: PfnProfile,
    get: PfnGetProperty,
    set: PfnSetProperty,
    update: PfnUpdateProfiles,
}

static API: OnceLock<RtssApi> = OnceLock::new();
static LOCK: Mutex<()> = Mutex::new(());

/// Global lock serialising every RTSS API sequence and every profile file write.
pub fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// Locked handle to the loaded RTSS profile API.
pub struct RtssSession {
    api: &'static RtssApi,
    _guard: MutexGuard<'static, ()>,
}

/// Locks, loading and verifying `RTSSHooks64.dll` on first use.
pub fn session() -> Result<RtssSession, String> {
    let guard = lock();
    let api = match API.get() {
        Some(api) => api,
        None => {
            let loaded = load_api()?;
            API.get_or_init(|| loaded)
        }
    };
    Ok(RtssSession { api, _guard: guard })
}

fn profile_cstr(profile: &str) -> Result<CString, String> {
    CString::new(profile).map_err(|_| "Invalid RTSS profile name".to_string())
}

impl RtssSession {
    /// Makes `profile` current (`""` = Global).
    pub fn load(&self, profile: &str) -> Result<(), String> {
        let c = profile_cstr(profile)?;
        // SAFETY: verified MSI export, NUL-terminated ANSI profile name, serialised by the session lock.
        unsafe { (self.api.load)(c.as_ptr()) };
        Ok(())
    }

    /// Persists the current profile as `profile`.
    pub fn save(&self, profile: &str) -> Result<(), String> {
        let c = profile_cstr(profile)?;
        // SAFETY: as in `load`.
        unsafe { (self.api.save)(c.as_ptr()) };
        Ok(())
    }

    pub fn get(&self, prop: Prop) -> Option<u32> {
        let mut buf = [0u8; 4];
        // SAFETY: 4-byte LE DWORD buffer with its exact size; constant property name.
        let ok = unsafe { (self.api.get)(prop.name().0.cast(), buf.as_mut_ptr(), 4) } != 0;
        ok.then(|| u32::from_le_bytes(buf))
    }

    pub fn set(&self, prop: Prop, value: u32) -> Result<(), String> {
        let buf = value.to_le_bytes();
        // SAFETY: 4-byte LE DWORD buffer with its exact size; constant property name.
        let ok = unsafe { (self.api.set)(prop.name().0.cast(), buf.as_ptr(), 4) } != 0;
        if ok {
            Ok(())
        } else {
            Err(format!("RTSS rejected property {prop:?}"))
        }
    }

    /// Notifies RTSS and every injected hook instance to re-read profiles.
    pub fn update(&self) {
        // SAFETY: verified MSI export without arguments.
        unsafe { (self.api.update)() };
    }
}

fn load_api() -> Result<RtssApi, String> {
    let dir = install_dir().ok_or("RTSS install directory not found")?;
    let dll = dir.join("RTSSHooks64.dll");
    let dll = trusted_path(&dll, &program_files_roots()).ok_or("RTSSHooks64.dll missing or outside Program Files")?;
    verify_msi_signer(&dll)?;
    let wide = HSTRING::from(dll.as_os_str());
    // SAFETY: absolute, canonical, signature-verified path; dependency search restricted to its own dir + System32.
    let module = unsafe {
        LoadLibraryExW(&wide, None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)
    }
    .map_err(|e| format!("Load RTSSHooks64.dll: {e}"))?;
    let resolve = |name: PCSTR| {
        // SAFETY: `module` stays loaded for the process lifetime (never freed).
        unsafe { GetProcAddress(module, name) }.ok_or_else(|| "RTSSHooks64.dll export missing".to_string())
    };
    let _enum: PfnEnumProfiles = unsafe { std::mem::transmute(resolve(s!("EnumProfiles"))?) };
    // SAFETY: each export matches the `RTSSProfileInterface.h` cdecl signature.
    unsafe {
        Ok(RtssApi {
            load: std::mem::transmute::<_, PfnProfile>(resolve(s!("LoadProfile"))?),
            save: std::mem::transmute::<_, PfnProfile>(resolve(s!("SaveProfile"))?),
            get: std::mem::transmute::<_, PfnGetProperty>(resolve(s!("GetProfileProperty"))?),
            set: std::mem::transmute::<_, PfnSetProperty>(resolve(s!("SetProfileProperty"))?),
            update: std::mem::transmute::<_, PfnUpdateProfiles>(resolve(s!("UpdateProfiles"))?),
        })
    }
}

fn reg_sz(subkey: &str, value: &str) -> Option<String> {
    let sub = HSTRING::from(subkey);
    let val = HSTRING::from(value);
    let mut buf = [0u16; 520];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: fixed-size UTF-16 buffer with its byte size; REG_SZ only.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &sub,
            &val,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            Some(&mut size),
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len])).filter(|s| !s.trim().is_empty())
}

/// Canonical `%ProgramFiles(x86)%` / `%ProgramFiles%` roots.
pub fn program_files_roots() -> Vec<PathBuf> {
    ["ProgramFiles(x86)", "ProgramFiles", "ProgramW6432"]
        .iter()
        .filter_map(std::env::var_os)
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .collect()
}

fn strip_verbatim(p: &Path) -> String {
    let s = p.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

/// Canonicalises `path` and accepts it only when it lies strictly inside one of `roots`.
pub fn trusted_path(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let canon = std::fs::canonicalize(path).ok()?;
    is_under_roots(&canon, roots).then_some(canon)
}

/// Case-insensitive, separator-bounded prefix check on already canonical paths.
pub fn is_under_roots(canon: &Path, roots: &[PathBuf]) -> bool {
    let p = strip_verbatim(canon).to_ascii_lowercase();
    roots.iter().any(|root| {
        let r = strip_verbatim(root).trim_end_matches('\\').to_ascii_lowercase();
        !r.is_empty() && p.len() > r.len() + 1 && p.starts_with(&r) && p.as_bytes()[r.len()] == b'\\'
    })
}

/// Validated RTSS install directory from HKLM (`InstallDir`), else the default location.
pub fn install_dir() -> Option<PathBuf> {
    let roots = program_files_roots();
    let from_reg = RTSS_KEYS.iter().find_map(|k| reg_sz(k, "InstallDir")).map(PathBuf::from);
    from_reg
        .into_iter()
        .chain(std::iter::once(PathBuf::from(DEFAULT_INSTALL_DIR)))
        .find_map(|d| trusted_path(&d, &roots).filter(|p| p.is_dir()))
}

/// Validated `RTSS.exe` path from HKLM (`InstallPath`), else `<InstallDir>\RTSS.exe`.
pub fn rtss_exe() -> Option<PathBuf> {
    let roots = program_files_roots();
    let from_reg = RTSS_KEYS.iter().find_map(|k| reg_sz(k, "InstallPath")).map(PathBuf::from);
    from_reg
        .into_iter()
        .chain(install_dir().map(|d| d.join("RTSS.exe")))
        .find_map(|p| trusted_path(&p, &roots))
        .filter(|p| {
            p.is_file() && p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("RTSS.exe"))
        })
}

/// `WinVerifyTrust` (generic verify v2, no UI, cached revocation only) plus exact signer CN match.
fn verify_msi_signer(path: &Path) -> Result<(), String> {
    let wpath = HSTRING::from(path.as_os_str());
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wpath.as_ptr()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: fully initialised WINTRUST_DATA referencing live locals; state closed below.
    let rc = unsafe { WinVerifyTrust(HWND::default(), &mut action, (&raw mut data).cast()) };
    let signer = if rc == 0 {
        // SAFETY: state data is valid between VERIFY and CLOSE; every pointer is null-checked.
        unsafe {
            let prov = WTHelperProvDataFromStateData(data.hWVTStateData);
            let sgnr = if prov.is_null() { std::ptr::null_mut() } else { WTHelperGetProvSignerFromChain(prov, 0, false, 0) };
            if sgnr.is_null() || (*sgnr).csCertChain == 0 || (*sgnr).pasCertChain.is_null() {
                None
            } else {
                let cert = (*(*sgnr).pasCertChain).pCert;
                let mut buf = [0u16; 256];
                let oid = b"2.5.4.3\0";
                let n = if cert.is_null() {
                    0
                } else {
                    CertGetNameStringW(cert, CERT_NAME_ATTR_TYPE, 0, Some(oid.as_ptr().cast()), Some(&mut buf))
                };
                (n > 1).then(|| String::from_utf16_lossy(&buf[..(n - 1) as usize]))
            }
        }
    } else {
        None
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: releases the state opened above.
    unsafe {
        let _ = WinVerifyTrust(HWND::default(), &mut action, (&raw mut data).cast());
    }
    if rc != 0 {
        return Err(format!("RTSSHooks64.dll signature invalid (0x{:08X})", rc as u32));
    }
    match signer {
        Some(cn) if cn == MSI_SIGNER_CN => Ok(()),
        Some(cn) => Err(format!("RTSSHooks64.dll signed by unexpected publisher: {cn}")),
        None => Err("RTSSHooks64.dll signer unreadable".into()),
    }
}

/// Whether a process with image name `exe` (case-insensitive) exists.
pub fn is_process_running(exe: &str) -> bool {
    // SAFETY: snapshot handle closed below; entry has dwSize set.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return false };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            if String::from_utf16_lossy(&entry.szExeFile[..len]).eq_ignore_ascii_case(exe) {
                found = true;
                break;
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// AetherShell's own processes, which RTSS must never hook (it otherwise injects into the shell
/// and reports the bar's own "frame rate").
pub const SELF_EXCLUDED: [&str; 2] = ["aether-shell.exe", "aether-lens.exe"];

/// `existing` profile text with `[Hooking] EnableHooking=0` set; every other line is kept.
/// Same format as RTSS's own `ProfileTemplates\obs64.exe.cfg`.
pub fn hooking_disabled_ini(existing: &str) -> String {
    crate::rtss::upsert_ini_u32(existing, "Hooking", "EnableHooking", 0)
}

fn write_profile_atomic(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    let tmp = path.with_extension("aether.tmp");
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("Write temp profile: {e}"))?;
        f.write_all(text.as_bytes()).map_err(|e| format!("Write profile bytes: {e}"))?;
        let _ = f.sync_all();
    }
    std::fs::rename(&tmp, path)
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
        .map_err(|e| format!("Commit profile: {e}"))
}

/// Writes `Profilesether-shell.exe.cfg` and `Profilesether-lens.exe.cfg` with hooking
/// disabled (atomic, under the global profile lock). Files already excluding us are left alone.
/// Returns the profiles written.
pub fn write_self_exclusion(profiles_dir: &Path) -> Result<Vec<String>, String> {
    if !profiles_dir.is_dir() {
        return Err("RTSS Profiles folder not found".into());
    }
    let _guard = lock();
    let mut written = Vec::new();
    for exe in SELF_EXCLUDED {
        let path = profiles_dir.join(format!("{exe}.cfg"));
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        if crate::rtss::ini_value(&existing, "Hooking", "EnableHooking").is_some_and(|v| v.trim() == "0") {
            continue;
        }
        write_profile_atomic(&path, &hooking_disabled_ini(&existing))?;
        written.push(exe.to_string());
    }
    Ok(written)
}

/// Starts the validated `RTSS.exe` with its install directory as working directory.
pub fn launch(exe: &Path) -> Result<(), String> {
    let app = HSTRING::from(exe.as_os_str());
    let cwd = exe.parent().map(|d| HSTRING::from(d.as_os_str())).unwrap_or_default();
    let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: absolute validated image path, no command line, handles closed immediately.
    unsafe {
        CreateProcessW(&app, None, None, None, false, PROCESS_CREATION_FLAGS(0), None, &cwd, &si, &mut pi)
            .map_err(|e| format!("Start RTSS: {e}"))?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_prefix_is_separator_bounded() {
        let roots = [PathBuf::from(r"\\?\C:\Program Files (x86)"), PathBuf::from(r"C:\Program Files\")];
        assert!(is_under_roots(Path::new(r"\\?\C:\Program Files (x86)\RivaTuner Statistics Server"), &roots));
        assert!(is_under_roots(Path::new(r"c:\program files\RTSS\RTSSHooks64.dll"), &roots));
        assert!(!is_under_roots(Path::new(r"C:\Program Files Evil\RTSS"), &roots));
        assert!(!is_under_roots(Path::new(r"C:\Program Files"), &roots));
        assert!(!is_under_roots(Path::new(r"C:\Users\x\AppData\Local\RTSS"), &roots));
        assert!(!is_under_roots(Path::new(r"C:\x"), &[]));
    }

    #[test]
    fn untrusted_or_missing_paths_are_rejected() {
        let roots = program_files_roots();
        assert!(trusted_path(&std::env::temp_dir(), &roots).is_none());
        assert!(trusted_path(Path::new(r"C:\definitely\missing\RTSS.exe"), &roots).is_none());
    }

    #[test]
    fn self_exclusion_writes_hooking_off_profiles() {
        let dir = std::env::temp_dir().join(format!("aether-rtss-selfex-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("aether-lens.exe.cfg"), "[Framerate]
Limit=0
").unwrap();
        let written = write_self_exclusion(&dir).unwrap();
        assert_eq!(written, ["aether-shell.exe", "aether-lens.exe"]);
        let shell = std::fs::read_to_string(dir.join("aether-shell.exe.cfg")).unwrap();
        assert!(shell.contains("[Hooking]") && shell.contains("EnableHooking=0"), "{shell}");
        let lens = std::fs::read_to_string(dir.join("aether-lens.exe.cfg")).unwrap();
        assert!(lens.contains("Limit=0") && lens.contains("EnableHooking=0"), "{lens}");
        assert!(write_self_exclusion(&dir).unwrap().is_empty(), "idempotent");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(write_self_exclusion(&dir).is_err());
    }

    #[test]
    fn property_names_are_fixed() {
        // SAFETY: constant NUL-terminated literals.
        let names: Vec<String> = [Prop::FramerateLimit, Prop::FramerateLimitDenominator, Prop::AppDetectionLevel, Prop::EnableFloatingInjectionAddress]
            .iter()
            .map(|p| unsafe { p.name().to_string() }.unwrap())
            .collect();
        assert_eq!(names, ["FramerateLimit", "FramerateLimitDenominator", "AppDetectionLevel", "EnableFloatingInjectionAddress"]);
    }
}
