//! Cleanup of the retired Aether Photos / Aether Video default-app registration.
//!
//! Older builds could register `aether-shell.exe --photos|--video` as HKCU default-app candidates
//! (`Software\Classes\AetherShell.Photo|Video`, `Software\AetherShell\Capabilities`,
//! `Software\RegisteredApplications\AetherShell`). Those roles are gone, so a stale registration
//! would hand images and videos to a flag that no longer exists. [`remove_legacy_registration`]
//! deletes exactly those keys (never `UserChoice`); Windows then falls back to the user's other
//! handlers. Parameterised by root + base path so tests write below `HKCU\Software\AetherShellTest`.

use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, REG_SAM_FLAGS, REG_SZ};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

use crate::reg::{delete_tree, utf16_bytes_to_string, Key};

/// Name under `Software\RegisteredApplications`.
const REGISTERED_APP_NAME: &str = "AetherShell";
/// ProgIDs older builds wrote.
const LEGACY_PROG_IDS: [&str; 2] = ["AetherShell.Photo", "AetherShell.Video"];

const CLASSES: &str = r"Software\Classes";
const CAPABILITIES: &str = r"Software\AetherShell\Capabilities";
const FILE_ASSOCIATIONS: &str = r"Software\AetherShell\Capabilities\FileAssociations";
const REGISTERED_APPS: &str = r"Software\RegisteredApplications";

fn join(base: &str, rel: &str) -> String {
    if base.is_empty() { rel.to_string() } else { format!(r"{base}\{rel}") }
}

/// Refuses any write path that reaches a `UserChoice` key.
fn guard(path: &str) -> Result<&str, String> {
    if path.to_ascii_lowercase().contains("userchoice") { Err("UserChoice is never written".into()) } else { Ok(path) }
}

fn exists(root: HKEY, path: &str) -> bool {
    Key::open(root, path, REG_SAM_FLAGS(0)).is_some()
}

/// Whether any legacy key is present (read-only).
fn present_in(root: HKEY, base: &str) -> bool {
    LEGACY_PROG_IDS.iter().any(|p| exists(root, &join(base, &format!(r"{CLASSES}\{p}")))) || exists(root, &join(base, CAPABILITIES))
}

fn remove_in(root: HKEY, base: &str) -> Result<bool, String> {
    if !present_in(root, base) {
        return Ok(false);
    }
    for pid in LEGACY_PROG_IDS {
        delete_tree(root, guard(&join(base, &format!(r"{CLASSES}\{pid}")))?)?;
    }
    if exists(root, &join(base, FILE_ASSOCIATIONS)) {
        let fa = Key::create(root, guard(&join(base, FILE_ASSOCIATIONS))?)?;
        for (name, ty, data) in fa.values() {
            let target = utf16_bytes_to_string(&data);
            if ty == REG_SZ && LEGACY_PROG_IDS.iter().any(|p| target.eq_ignore_ascii_case(p)) {
                fa.delete_value(&name)?;
            }
        }
    }
    delete_tree(root, guard(&join(base, CAPABILITIES))?)?;
    if exists(root, &join(base, REGISTERED_APPS)) {
        Key::create(root, guard(&join(base, REGISTERED_APPS))?)?.delete_value(REGISTERED_APP_NAME)?;
    }
    Ok(true)
}

/// Removes the retired HKCU Photos/Video registration if present. Returns whether anything was
/// removed (Explorer is notified only then).
pub fn remove_legacy_registration() -> Result<bool, String> {
    let removed = remove_in(HKEY_CURRENT_USER, "")?;
    if removed {
        // SAFETY: no item pointers for SHCNE_ASSOCCHANGED.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reg::TestKey;

    #[test]
    fn legacy_registration_is_removed_once_and_user_choice_is_never_touched() {
        let t = TestKey::new("assoc");
        let (root, base) = (HKEY_CURRENT_USER, t.path.as_str());
        assert!(!remove_in(root, base).unwrap(), "nothing to remove");
        assert!(guard(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.jpg\UserChoice").is_err());

        // What older builds wrote.
        let photo = join(base, r"Software\Classes\AetherShell.Photo\shell\open\command");
        Key::create(root, &photo).unwrap().set_string("", "\"aether-shell.exe\" --photos \"%1\"").unwrap();
        let fa = Key::create(root, &join(base, FILE_ASSOCIATIONS)).unwrap();
        fa.set_string(".jpg", "AetherShell.Photo").unwrap();
        fa.set_string(".mp4", "AetherShell.Video").unwrap();
        drop(fa);
        let apps = Key::create(root, &join(base, REGISTERED_APPS)).unwrap();
        apps.set_string(REGISTERED_APP_NAME, &join(base, CAPABILITIES)).unwrap();
        apps.set_string("OtherApp", r"Software\Other\Capabilities").unwrap();
        drop(apps);

        assert!(remove_in(root, base).unwrap());
        assert!(!exists(root, &join(base, r"Software\Classes\AetherShell.Photo")));
        assert!(!exists(root, &join(base, CAPABILITIES)));
        let apps = Key::open(root, &join(base, REGISTERED_APPS), REG_SAM_FLAGS(0)).unwrap();
        assert!(apps.string(REGISTERED_APP_NAME).is_none());
        assert_eq!(apps.string("OtherApp").as_deref(), Some(r"Software\Other\Capabilities"), "others untouched");
        drop(apps);
        assert!(!remove_in(root, base).unwrap(), "idempotent");
    }
}
