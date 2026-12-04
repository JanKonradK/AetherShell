//! Settings ▸ System ▸ About & defaults backend: opt-in HKCU registration of Aether Photos/Video as
//! default-app candidates (`Software\Classes\AetherShell.*` ProgIDs, `Software\AetherShell\
//! Capabilities\FileAssociations`, `Software\RegisteredApplications`).
//!
//! Parameterised by root key + base path so tests write below `HKCU\Software\AetherShellTest`.
//! `UserChoice` is never written (its hash cannot be set legitimately; every write path is
//! checked); the page deep-links `ms-settings:defaultapps?registeredAppUser=AetherShell`. Photos is
//! registered from System ▸ About & defaults (v6.0-M2); Video waits for M3.
//! `Uninstall-AetherShell.ps1` removes exactly these keys.

use std::path::Path;

use aether_types::AppRole;
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, REG_SAM_FLAGS, REG_SZ};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

use crate::reg::{delete_tree, utf16_bytes_to_string, Key};

/// Name under `Software\RegisteredApplications`.
pub const REGISTERED_APP_NAME: &str = "AetherShell";

const CLASSES: &str = r"Software\Classes";
const CAPABILITIES: &str = r"Software\AetherShell\Capabilities";
const FILE_ASSOCIATIONS: &str = r"Software\AetherShell\Capabilities\FileAssociations";
const REGISTERED_APPS: &str = r"Software\RegisteredApplications";

/// Registration state of one app role.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AssocStatus {
    pub registered: bool,
    /// Lower-case extensions (with dot) listed under `Capabilities\FileAssociations`.
    pub extensions: Vec<String>,
}

/// HKCU ProgID of a role (`AetherShell.Photo` / `AetherShell.Video`); `None` for Files.
pub const fn prog_id(role: AppRole) -> Option<&'static str> {
    match role {
        AppRole::Photos => Some("AetherShell.Photo"),
        AppRole::Video => Some("AetherShell.Video"),
        AppRole::Files => None,
    }
}

const fn friendly(role: AppRole) -> &'static str {
    match role {
        AppRole::Photos => "Aether Photos",
        AppRole::Video => "Aether Video",
        AppRole::Files => "Aether Files",
    }
}

fn join(base: &str, rel: &str) -> String {
    if base.is_empty() { rel.to_string() } else { format!(r"{base}\{rel}") }
}

/// Refuses any write path that reaches a `UserChoice` key.
fn guard(path: &str) -> Result<&str, String> {
    if path.to_ascii_lowercase().contains("userchoice") { Err("UserChoice is never written".into()) } else { Ok(path) }
}

/// `.jpg`-style lower-case extensions; rejects anything that is not `.` + 1–15 alphanumerics.
fn normalize_exts(exts: &[&str]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for e in exts {
        let e = e.trim().to_ascii_lowercase();
        let body = e.strip_prefix('.').unwrap_or_default();
        if body.is_empty() || body.len() > 15 || !body.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(format!("Invalid file extension \u{201C}{e}\u{201D}"));
        }
        if !out.contains(&e) {
            out.push(e);
        }
    }
    if out.is_empty() {
        return Err("No file types to register".into());
    }
    Ok(out)
}

fn open_cmd(exe: &Path, role: AppRole) -> String {
    format!("\"{}\" {} \"%1\"", exe.display(), role.flag())
}

fn status_in(root: HKEY, base: &str, role: AppRole) -> AssocStatus {
    let Some(pid) = prog_id(role) else { return AssocStatus::default() };
    let mut extensions: Vec<String> = Key::open(root, &join(base, FILE_ASSOCIATIONS), REG_SAM_FLAGS(0))
        .map(|k| {
            k.values()
                .into_iter()
                .filter(|(_, ty, data)| *ty == REG_SZ && utf16_bytes_to_string(data).eq_ignore_ascii_case(pid))
                .map(|(n, _, _)| n.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default();
    extensions.sort();
    let prog = Key::open(root, &join(base, &format!(r"{CLASSES}\{pid}")), REG_SAM_FLAGS(0)).is_some();
    let listed = Key::open(root, &join(base, REGISTERED_APPS), REG_SAM_FLAGS(0))
        .and_then(|k| k.string(REGISTERED_APP_NAME))
        .is_some();
    AssocStatus { registered: prog && listed && !extensions.is_empty(), extensions }
}

fn register_in(root: HKEY, base: &str, role: AppRole, exts: &[&str], exe: &Path) -> Result<(), String> {
    let pid = prog_id(role).ok_or("Aether Files has no file associations")?;
    let exts = normalize_exts(exts)?;
    if !exe.is_absolute() {
        return Err("AetherShell's location is unknown".into());
    }
    let exe_q = format!("\"{}\"", exe.display());
    let prog_path = join(base, &format!(r"{CLASSES}\{pid}"));
    let prog = Key::create(root, guard(&prog_path)?)?;
    prog.set_string("", friendly(role))?;
    prog.set_string("FriendlyTypeName", friendly(role))?;
    Key::create(root, guard(&format!(r"{prog_path}\DefaultIcon"))?)?.set_string("", &format!("{exe_q},0"))?;
    Key::create(root, guard(&format!(r"{prog_path}\shell\open\command"))?)?.set_string("", &open_cmd(exe, role))?;

    let caps = Key::create(root, guard(&join(base, CAPABILITIES))?)?;
    caps.set_string("ApplicationName", REGISTERED_APP_NAME)?;
    caps.set_string("ApplicationDescription", "AetherShell Photos and Video")?;
    let fa = Key::create(root, guard(&join(base, FILE_ASSOCIATIONS))?)?;
    for e in &exts {
        fa.set_string(e, pid)?;
    }
    Key::create(root, guard(&join(base, REGISTERED_APPS))?)?.set_string(REGISTERED_APP_NAME, &join(base, CAPABILITIES))
}

fn unregister_in(root: HKEY, base: &str, role: AppRole) -> Result<(), String> {
    let Some(pid) = prog_id(role) else { return Ok(()) };
    delete_tree(root, guard(&join(base, &format!(r"{CLASSES}\{pid}")))?)?;
    let remaining = match Key::open(root, &join(base, FILE_ASSOCIATIONS), REG_SAM_FLAGS(0)) {
        Some(_) => {
            let fa = Key::create(root, guard(&join(base, FILE_ASSOCIATIONS))?)?;
            for (name, ty, data) in fa.values() {
                if ty == REG_SZ && utf16_bytes_to_string(&data).eq_ignore_ascii_case(pid) {
                    fa.delete_value(&name)?;
                }
            }
            fa.values().len()
        }
        None => 0,
    };
    if remaining == 0 {
        delete_tree(root, guard(&join(base, CAPABILITIES))?)?;
        if Key::open(root, &join(base, REGISTERED_APPS), REG_SAM_FLAGS(0)).is_some() {
            Key::create(root, guard(&join(base, REGISTERED_APPS))?)?.delete_value(REGISTERED_APP_NAME)?;
        }
    }
    Ok(())
}

fn notify_assoc_changed() {
    // SAFETY: no item pointers for SHCNE_ASSOCCHANGED.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// Current registration state of `role`.
pub fn status(role: AppRole) -> AssocStatus {
    status_in(HKEY_CURRENT_USER, "", role)
}

/// Writes the HKCU ProgID, Capabilities and RegisteredApplications entries for `role`.
pub fn register(role: AppRole, extensions: &[&str]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    register_in(HKEY_CURRENT_USER, "", role, extensions, &exe)?;
    notify_assoc_changed();
    Ok(())
}

/// Removes exactly the keys [`register`] writes for `role`.
pub fn unregister(role: AppRole) -> Result<(), String> {
    unregister_in(HKEY_CURRENT_USER, "", role)?;
    notify_assoc_changed();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reg::TestKey;

    const EXE: &str = r"C:\Apps\AetherShell\aether-shell.exe";

    #[test]
    fn prog_ids_are_stable() {
        assert_eq!(prog_id(AppRole::Photos), Some("AetherShell.Photo"));
        assert_eq!(prog_id(AppRole::Video), Some("AetherShell.Video"));
        assert_eq!(prog_id(AppRole::Files), None);
        assert!(status_in(HKEY_CURRENT_USER, r"Software\AetherShellTest\never-created", AppRole::Photos) == AssocStatus::default());
    }

    #[test]
    fn extension_and_path_validation() {
        assert_eq!(normalize_exts(&[".JPG", ".png", ".jpg"]).unwrap(), [".jpg", ".png"]);
        for bad in ["jpg", ".", ".a b", r".x\y", ".toolongextension1"] {
            assert!(normalize_exts(&[bad]).is_err(), "{bad}");
        }
        assert!(normalize_exts(&[]).is_err());
        assert!(guard(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.jpg\UserChoice").is_err());
        assert!(guard(r"Software\Classes\AetherShell.Photo").is_ok());
        assert_eq!(open_cmd(Path::new(EXE), AppRole::Video), format!("\"{EXE}\" --video \"%1\""));
        assert_eq!(join("", "a"), "a");
        assert_eq!(join("b", "a"), r"b\a");
    }

    #[test]
    fn register_and_unregister_in_test_key() {
        let t = TestKey::new("assoc");
        let (root, base) = (HKEY_CURRENT_USER, t.path.as_str());
        assert!(register_in(root, base, AppRole::Files, &[".txt"], Path::new(EXE)).is_err());
        assert!(register_in(root, base, AppRole::Photos, &[".jpg"], Path::new("rel.exe")).is_err());

        register_in(root, base, AppRole::Photos, &[".JPG", ".png"], Path::new(EXE)).unwrap();
        register_in(root, base, AppRole::Video, &[".mp4"], Path::new(EXE)).unwrap();
        let photos = status_in(root, base, AppRole::Photos);
        assert!(photos.registered);
        assert_eq!(photos.extensions, [".jpg", ".png"]);
        assert_eq!(status_in(root, base, AppRole::Video).extensions, [".mp4"]);
        let cmd = Key::open(root, &join(base, r"Software\Classes\AetherShell.Photo\shell\open\command"), REG_SAM_FLAGS(0))
            .unwrap()
            .string("")
            .unwrap();
        assert_eq!(cmd, format!("\"{EXE}\" --photos \"%1\""));
        let reg_apps = Key::open(root, &join(base, REGISTERED_APPS), REG_SAM_FLAGS(0)).unwrap();
        assert_eq!(reg_apps.string(REGISTERED_APP_NAME), Some(join(base, CAPABILITIES)));
        drop(reg_apps);

        // Removing one role keeps the shared Capabilities for the other.
        unregister_in(root, base, AppRole::Photos).unwrap();
        assert_eq!(status_in(root, base, AppRole::Photos), AssocStatus::default());
        assert!(status_in(root, base, AppRole::Video).registered);
        assert!(Key::open(root, &join(base, r"Software\Classes\AetherShell.Photo"), REG_SAM_FLAGS(0)).is_none());

        unregister_in(root, base, AppRole::Video).unwrap();
        assert!(Key::open(root, &join(base, CAPABILITIES), REG_SAM_FLAGS(0)).is_none());
        assert!(Key::open(root, &join(base, REGISTERED_APPS), REG_SAM_FLAGS(0)).and_then(|k| k.string(REGISTERED_APP_NAME)).is_none());
        // Idempotent.
        unregister_in(root, base, AppRole::Video).unwrap();
        unregister_in(root, base, AppRole::Files).unwrap();
        // Nothing named UserChoice was ever created below the test root.
        fn walk(root: HKEY, path: &str) {
            let Some(k) = Key::open(root, path, REG_SAM_FLAGS(0)) else { return };
            for s in k.subkeys() {
                assert!(!s.eq_ignore_ascii_case("UserChoice"), "{path}\\{s}");
                walk(root, &format!(r"{path}\{s}"));
            }
        }
        walk(root, base);
    }
}
