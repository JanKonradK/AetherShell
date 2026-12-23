//! Small owned-key registry helpers shared by `startup`, `assoc`, `display` (About) and tests.
//!
//! Every function takes the root `HKEY` explicitly so writers can be pointed at a throw-away
//! `HKCU\Software\AetherShellTest\…` key in unit tests. Not used by `policy.rs` (read-only).

use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegEnumValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, KEY_READ, KEY_WRITE, REG_BINARY, REG_DWORD,
    REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ, REG_VALUE_TYPE,
};

/// Upper bound on enumerated values / subkeys (defensive against corrupted hives).
const MAX_ENUM: u32 = 4096;

/// An open registry key, closed on drop.
pub(crate) struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful open/create and is closed exactly once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn check(rc: WIN32_ERROR, what: &str) -> Result<(), String> {
    if rc == ERROR_SUCCESS { Ok(()) } else { Err(format!("{what}: {}", rc.0)) }
}

impl Key {
    /// Opens `root\sub` for reading with an optional WOW64 view flag.
    pub(crate) fn open(root: HKEY, sub: &str, view: REG_SAM_FLAGS) -> Option<Self> {
        let mut k = HKEY::default();
        // SAFETY: `k` receives a handle owned by the returned `Key`.
        let rc = unsafe { RegOpenKeyExW(root, &HSTRING::from(sub), None, KEY_READ | view, &mut k) };
        (rc == ERROR_SUCCESS).then_some(Self(k))
    }

    /// Opens or creates `root\sub` for read + write.
    pub(crate) fn create(root: HKEY, sub: &str) -> Result<Self, String> {
        let mut k = HKEY::default();
        // SAFETY: `k` receives a handle owned by the returned `Key`.
        let rc = unsafe {
            RegCreateKeyExW(
                root,
                &HSTRING::from(sub),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                None,
                &mut k,
                None,
            )
        };
        check(rc, sub).map(|()| Self(k))
    }

    /// Raw value bytes and type; `None` when the value is missing.
    pub(crate) fn bytes(&self, name: &str) -> Option<(REG_VALUE_TYPE, Vec<u8>)> {
        let name = HSTRING::from(name);
        let mut ty = REG_VALUE_TYPE::default();
        let mut cb = 0u32;
        // SAFETY: size query, then a read into a buffer of exactly that size (retried on growth).
        unsafe {
            if RegQueryValueExW(self.0, &name, None, Some(&mut ty), None, Some(&mut cb)) != ERROR_SUCCESS {
                return None;
            }
            for _ in 0..4 {
                let mut buf = vec![0u8; cb as usize];
                let rc = RegQueryValueExW(self.0, &name, None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut cb));
                if rc == ERROR_SUCCESS {
                    buf.truncate(cb as usize);
                    return Some((ty, buf));
                }
                if rc != ERROR_MORE_DATA {
                    return None;
                }
            }
        }
        None
    }

    /// `REG_SZ` / `REG_EXPAND_SZ` value (unexpanded), trimmed of the trailing NUL.
    pub(crate) fn string(&self, name: &str) -> Option<String> {
        let (ty, b) = self.bytes(name)?;
        (ty == REG_SZ || ty == REG_EXPAND_SZ).then(|| utf16_bytes_to_string(&b))
    }

    pub(crate) fn dword(&self, name: &str) -> Option<u32> {
        let (ty, b) = self.bytes(name)?;
        (ty == REG_DWORD && b.len() >= 4).then(|| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// `(name, type, data)` of every value.
    pub(crate) fn values(&self) -> Vec<(String, REG_VALUE_TYPE, Vec<u8>)> {
        let mut out = Vec::new();
        for i in 0..MAX_ENUM {
            let mut name = [0u16; 16_384];
            let mut len = name.len() as u32;
            // SAFETY: name buffer + length describe `name`; data is read separately by name.
            let rc = unsafe {
                RegEnumValueW(self.0, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None)
            };
            if rc == ERROR_NO_MORE_ITEMS {
                break;
            }
            if rc != ERROR_SUCCESS {
                continue;
            }
            let n = String::from_utf16_lossy(&name[..(len as usize).min(name.len())]);
            if let Some((ty, data)) = self.bytes(&n) {
                out.push((n, ty, data));
            }
        }
        out
    }

    /// Names of every direct subkey.
    #[cfg(test)]
    pub(crate) fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0..MAX_ENUM {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: buffer and length describe `name`.
            let rc = unsafe { windows::Win32::System::Registry::RegEnumKeyExW(self.0, i, Some(PWSTR(name.as_mut_ptr())), &mut len, None, None, None, None) };
            if rc == ERROR_NO_MORE_ITEMS {
                break;
            }
            if rc == ERROR_SUCCESS {
                out.push(String::from_utf16_lossy(&name[..(len as usize).min(name.len())]));
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn set_string(&self, name: &str, value: &str) -> Result<(), String> {
        let wide: Vec<u8> = value.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
        self.set_raw(name, REG_SZ, &wide)
    }

    pub(crate) fn set_binary(&self, name: &str, data: &[u8]) -> Result<(), String> {
        self.set_raw(name, REG_BINARY, data)
    }

    fn set_raw(&self, name: &str, ty: REG_VALUE_TYPE, data: &[u8]) -> Result<(), String> {
        // SAFETY: `data` outlives the synchronous call.
        check(unsafe { RegSetValueExW(self.0, &HSTRING::from(name), None, ty, Some(data)) }, name)
    }

    /// Deletes one value; a missing value is success.
    pub(crate) fn delete_value(&self, name: &str) -> Result<(), String> {
        // SAFETY: plain value delete on an open key.
        let rc = unsafe { RegDeleteValueW(self.0, &HSTRING::from(name)) };
        if rc == ERROR_FILE_NOT_FOUND { Ok(()) } else { check(rc, name) }
    }
}

/// Deletes `root\sub` and everything below it; a missing key is success.
pub(crate) fn delete_tree(root: HKEY, sub: &str) -> Result<(), String> {
    if sub.trim_matches('\\').is_empty() {
        return Err("refusing to delete a root key".into());
    }
    // SAFETY: deletes only below the named subkey; the root handle stays valid.
    let rc = unsafe { RegDeleteTreeW(root, &HSTRING::from(sub)) };
    if rc == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    check(rc, sub)?;
    // RegDeleteTreeW leaves the (now empty) key itself.
    // SAFETY: deletes a key with no subkeys.
    let rc = unsafe { RegDeleteKeyW(root, &HSTRING::from(sub)) };
    if rc == ERROR_FILE_NOT_FOUND { Ok(()) } else { check(rc, sub) }
}

/// Deletes `root\sub` only if it has no subkeys (used to tidy shared parents in tests).
#[cfg(test)]
pub(crate) fn delete_if_leaf(root: HKEY, sub: &str) {
    // SAFETY: RegDeleteKeyW fails (harmlessly) when subkeys exist.
    unsafe {
        let _ = RegDeleteKeyW(root, &HSTRING::from(sub));
    }
}

/// Decodes a little-endian UTF-16 registry string, stopping at the first NUL.
pub(crate) fn utf16_bytes_to_string(b: &[u8]) -> String {
    let wide: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    String::from_utf16_lossy(&wide).trim().to_string()
}

/// Expands `%VAR%` references from the process environment; unknown names stay verbatim.
pub(crate) fn expand_env(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match std::env::var(name) {
                    Ok(v) => out.push_str(&v),
                    Err(_) => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// A unique `HKCU\Software\AetherShellTest\<tag>-<pid>-<n>` key removed on drop.
#[cfg(test)]
pub(crate) struct TestKey {
    pub(crate) path: String,
}

#[cfg(test)]
impl TestKey {
    pub(crate) const PARENT: &'static str = r"Software\AetherShellTest";

    pub(crate) fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let path = format!(r"{}\{tag}-{}-{}", Self::PARENT, std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        let _ = delete_tree(windows::Win32::System::Registry::HKEY_CURRENT_USER, &path);
        Self { path }
    }
}

#[cfg(test)]
impl Drop for TestKey {
    fn drop(&mut self) {
        use windows::Win32::System::Registry::HKEY_CURRENT_USER;
        let _ = delete_tree(HKEY_CURRENT_USER, &self.path);
        delete_if_leaf(HKEY_CURRENT_USER, Self::PARENT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SAM_FLAGS};

    #[test]
    fn env_expansion() {
        std::env::set_var("AETHER_REG_TEST", r"C:\x");
        assert_eq!(expand_env(r"%AETHER_REG_TEST%\a.exe"), r"C:\x\a.exe");
        assert_eq!(expand_env("%AETHER_NOPE_VAR%\\b"), "%AETHER_NOPE_VAR%\\b");
        assert_eq!(expand_env("50% off %"), "50% off %");
        assert_eq!(expand_env("%%"), "%%");
        assert_eq!(utf16_bytes_to_string(&[b'h', 0, b'i', 0, 0, 0, b'x', 0]), "hi");
    }

    #[test]
    fn roundtrip_in_test_key() {
        let t = TestKey::new("reg");
        let k = Key::create(HKEY_CURRENT_USER, &format!(r"{}\a\b", t.path)).unwrap();
        k.set_string("s", "hello").unwrap();
        k.set_binary("b", &[1, 2, 3]).unwrap();
        assert_eq!(k.string("s").as_deref(), Some("hello"));
        assert_eq!(k.bytes("b").map(|(_, d)| d), Some(vec![1, 2, 3]));
        assert_eq!(k.values().len(), 2);
        k.delete_value("s").unwrap();
        k.delete_value("s").unwrap();
        assert!(k.string("s").is_none());
        drop(k);
        let parent = Key::open(HKEY_CURRENT_USER, &t.path, REG_SAM_FLAGS(0)).unwrap();
        assert_eq!(parent.subkeys(), ["a"]);
        drop(parent);
        delete_tree(HKEY_CURRENT_USER, &t.path).unwrap();
        assert!(Key::open(HKEY_CURRENT_USER, &t.path, REG_SAM_FLAGS(0)).is_none());
        assert!(delete_tree(HKEY_CURRENT_USER, "").is_err());
    }
}
