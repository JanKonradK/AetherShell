//! Settings ▸ System ▸ About & defaults backend: opt-in HKCU registration of Aether Photos/Video as
//! default-app candidates (`Software\Classes\AetherShell.*` ProgIDs, `Software\AetherShell\
//! Capabilities\FileAssociations`, `Software\RegisteredApplications`).
//!
//! v6.0-M1-W0 stub: W1B implements the bodies, parameterised by root key for tests. `UserChoice` is
//! never written (its hash cannot be set legitimately); the page deep-links
//! `ms-settings:defaultapps?registeredAppUser=AetherShell`. Not called by any UI in M1;
//! `Uninstall-AetherShell.ps1` removes exactly these keys.

use aether_types::AppRole;

/// Name under `Software\RegisteredApplications`.
pub const REGISTERED_APP_NAME: &str = "AetherShell";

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

/// Current registration state of `role`.
pub fn status(_role: AppRole) -> AssocStatus {
    AssocStatus::default()
}

/// Writes the HKCU ProgID, Capabilities and RegisteredApplications entries for `role`.
pub fn register(_role: AppRole, _extensions: &[&str]) -> Result<(), String> {
    Err("not yet".into())
}

/// Removes exactly the keys [`register`] writes for `role`.
pub fn unregister(_role: AppRole) -> Result<(), String> {
    Err("not yet".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prog_ids_are_stable() {
        assert_eq!(prog_id(AppRole::Photos), Some("AetherShell.Photo"));
        assert_eq!(prog_id(AppRole::Video), Some("AetherShell.Video"));
        assert_eq!(prog_id(AppRole::Files), None);
        assert!(!status(AppRole::Photos).registered);
    }
}
