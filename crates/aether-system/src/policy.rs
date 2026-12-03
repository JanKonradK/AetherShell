//! Read-only Explorer key policy (`NoWinKeys`, `DisabledHotkeys`).
//!
//! Strictly read-only: the only registry call in this file is `RegGetValueW`. A CI grep fails on
//! any registry write, delete or key creation here. Values read:
//! - `HKCU` / `HKLM\Software\Microsoft\Windows\CurrentVersion\Policies\Explorer\NoWinKeys` (DWORD)
//! - `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced\DisabledHotkeys` (string)
//!
//! Missing or unreadable values read as "not set".

use aether_types::WinKeysPolicy;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ,
};

/// `...\Policies\Explorer` (both hives).
pub const POLICY_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
/// `...\Explorer\Advanced` (HKCU only).
pub const ADVANCED_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
/// Longest `DisabledHotkeys` value kept (Explorer only honours single characters).
const MAX_HOTKEYS: usize = 64;

/// The current policy; unreadable values read as "not set".
pub fn win_keys_policy() -> WinKeysPolicy {
    let policy = w!(r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer");
    let advanced = w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced");
    WinKeysPolicy {
        hkcu_no_win_keys: interpret_flag(read_dword(HKEY_CURRENT_USER, policy, w!("NoWinKeys"))),
        hklm_no_win_keys: interpret_flag(read_dword(HKEY_LOCAL_MACHINE, policy, w!("NoWinKeys"))),
        disabled_hotkeys: read_string(HKEY_CURRENT_USER, advanced, w!("DisabledHotkeys"))
            .map(|raw| clean_hotkeys(&raw))
            .unwrap_or_default(),
    }
}

/// A policy DWORD is "on" when present and non-zero.
pub fn interpret_flag(value: Option<u32>) -> bool {
    value.is_some_and(|v| v != 0)
}

/// Normalises a raw `DisabledHotkeys` string: stops at the first NUL, drops control characters
/// and whitespace, upper-cases ASCII letters, removes duplicates and caps the length.
pub fn clean_hotkeys(raw: &[u16]) -> Box<str> {
    let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    let mut out = String::new();
    for ch in char::decode_utf16(raw[..end].iter().copied()).filter_map(Result::ok) {
        if ch.is_control() || ch.is_whitespace() {
            continue;
        }
        let ch = ch.to_ascii_uppercase();
        if !out.contains(ch) {
            out.push(ch);
        }
        if out.chars().count() >= MAX_HOTKEYS {
            break;
        }
    }
    out.into_boxed_str()
}

/// Whether `DisabledHotkeys` turns off `Win+<ch>` (ASCII letters and digits are case-insensitive).
pub fn hotkey_disabled(policy: &WinKeysPolicy, ch: char) -> bool {
    let ch = ch.to_ascii_uppercase();
    policy.disabled_hotkeys.chars().any(|c| c == ch)
}

/// Copyable registry path for the Settings diagnostic row.
pub fn diagnostic_path(policy: &WinKeysPolicy) -> Option<String> {
    if policy.hkcu_no_win_keys {
        Some(format!(r"HKEY_CURRENT_USER\{POLICY_KEY}\NoWinKeys"))
    } else if policy.hklm_no_win_keys {
        Some(format!(r"HKEY_LOCAL_MACHINE\{POLICY_KEY}\NoWinKeys"))
    } else if !policy.disabled_hotkeys.is_empty() {
        Some(format!(r"HKEY_CURRENT_USER\{ADVANCED_KEY}\DisabledHotkeys"))
    } else {
        None
    }
}

fn read_dword(hive: HKEY, subkey: PCWSTR, value: PCWSTR) -> Option<u32> {
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: read-only query into a properly sized out-buffer.
    let rc = unsafe {
        RegGetValueW(hive, subkey, value, RRF_RT_REG_DWORD, None, Some(std::ptr::from_mut(&mut data).cast()), Some(&mut size))
    };
    (rc == ERROR_SUCCESS).then_some(data)
}

fn read_string(hive: HKEY, subkey: PCWSTR, value: PCWSTR) -> Option<Vec<u16>> {
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let mut size = 0u32;
    // SAFETY: size query (null data pointer), read-only.
    let rc = unsafe { RegGetValueW(hive, subkey, value, flags, None, None, Some(&mut size)) };
    if rc != ERROR_SUCCESS || size == 0 || size > 4096 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` provides `bytes` writable bytes; read-only query.
    let rc = unsafe { RegGetValueW(hive, subkey, value, flags, None, Some(buf.as_mut_ptr().cast()), Some(&mut bytes)) };
    (rc == ERROR_SUCCESS).then(|| {
        buf.truncate((bytes as usize) / 2);
        buf
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn flags_are_on_only_when_nonzero() {
        assert!(!interpret_flag(None));
        assert!(!interpret_flag(Some(0)));
        assert!(interpret_flag(Some(1)));
        assert!(interpret_flag(Some(0xFFFF_FFFF)));
    }

    #[test]
    fn hotkeys_are_normalised() {
        assert_eq!(&*clean_hotkeys(&wide("ab\0zz")), "AB");
        assert_eq!(&*clean_hotkeys(&wide(" a\tA b ")), "AB");
        assert_eq!(&*clean_hotkeys(&wide("")), "");
        assert_eq!(&*clean_hotkeys(&[0x41, 0xD800, 0x42]), "AB"); // lone surrogate dropped
        let long: String = (0..200u32).filter_map(|i| char::from_u32(0x4E00 + i)).collect();
        assert_eq!(clean_hotkeys(&wide(&long)).chars().count(), MAX_HOTKEYS);
    }

    #[test]
    fn hotkey_lookup_and_diagnostics() {
        let p = WinKeysPolicy { disabled_hotkeys: "NV".into(), ..Default::default() };
        assert!(hotkey_disabled(&p, 'n') && hotkey_disabled(&p, 'V') && !hotkey_disabled(&p, 'a'));
        assert!(diagnostic_path(&p).unwrap().ends_with(r"Advanced\DisabledHotkeys"));
        assert_eq!(diagnostic_path(&WinKeysPolicy::default()), None);
        let lm = WinKeysPolicy { hklm_no_win_keys: true, ..Default::default() };
        assert!(diagnostic_path(&lm).unwrap().starts_with("HKEY_LOCAL_MACHINE"));
        let cu = WinKeysPolicy { hkcu_no_win_keys: true, hklm_no_win_keys: true, ..Default::default() };
        assert!(diagnostic_path(&cu).unwrap().starts_with("HKEY_CURRENT_USER"));
    }

    #[test]
    fn live_read_is_side_effect_free() {
        let a = win_keys_policy();
        let b = win_keys_policy();
        assert_eq!(a, b);
        assert!(a.disabled_hotkeys.chars().count() <= MAX_HOTKEYS);
    }
}
