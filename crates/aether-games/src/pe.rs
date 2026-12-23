//! Minimal, bounded PE reader: the manifest's requested execution level and SteamStub DRM.
//!
//! Reads the headers and the resource table only (capped), never the whole executable.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Most bytes of `.rsrc` scanned for the manifest; game icons rarely push it past a few MB.
const RSRC_CAP: u64 = 16 << 20;

/// What a game executable's PE image says about how it must be started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PeInfo {
    /// `requireAdministrator` or `highestAvailable` in the embedded manifest.
    pub requires_admin: bool,
    /// A `.bind` section: SteamStub DRM, which only runs when started through Steam.
    pub steam_stub: bool,
}

/// Inspects `exe`; `None` when it can't be read or isn't a PE image.
pub fn inspect(exe: &Path) -> Option<PeInfo> {
    let mut f = File::open(exe).ok()?;
    let mut head = [0u8; 4096];
    let n = read_up_to(&mut f, &mut head)?;
    let head = &head[..n];
    let pe = u32::from_le_bytes(head.get(0x3C..0x40)?.try_into().ok()?) as usize;
    if head.get(..2)? != b"MZ" || head.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    let coff = pe + 4;
    let u16_at = |o: usize| -> Option<u16> { Some(u16::from_le_bytes(head.get(o..o + 2)?.try_into().ok()?)) };
    let u32_at = |o: usize| -> Option<u32> { Some(u32::from_le_bytes(head.get(o..o + 4)?.try_into().ok()?)) };
    let sections = u16_at(coff + 2)? as usize;
    let opt = coff + 20;
    let opt_size = u16_at(coff + 16)? as usize;
    // Resource table from the data directory (index 2), so renamed / packed sections still work.
    let dirs = match u16_at(opt)? {
        0x10b => opt + 96,
        0x20b => opt + 112,
        _ => return None,
    };
    let (rsrc_rva, rsrc_size) = (u32_at(dirs + 16).unwrap_or(0), u32_at(dirs + 20).unwrap_or(0));
    let table = opt + opt_size;
    let mut info = PeInfo::default();
    let mut rsrc = None;
    for i in 0..sections.min(96) {
        let s = head.get(table + i * 40..table + i * 40 + 40)?;
        let virt_size = u32::from_le_bytes(s[8..12].try_into().ok()?);
        let va = u32::from_le_bytes(s[12..16].try_into().ok()?);
        let raw_size = u32::from_le_bytes(s[16..20].try_into().ok()?);
        let raw_ptr = u32::from_le_bytes(s[20..24].try_into().ok()?);
        if s[..8].starts_with(b".bind\0") {
            info.steam_stub = true;
        }
        let span = virt_size.max(raw_size);
        if rsrc_size > 0 && rsrc_rva >= va && rsrc_rva < va.saturating_add(span) {
            let offset = u64::from(raw_ptr) + u64::from(rsrc_rva - va);
            rsrc = Some((offset, u64::from(rsrc_size).min(RSRC_CAP)));
        }
    }
    if let Some((ptr, size)) = rsrc {
        f.seek(SeekFrom::Start(ptr)).ok()?;
        let mut buf = Vec::with_capacity(size as usize);
        f.take(size).read_to_end(&mut buf).ok()?;
        info.requires_admin = manifest_requires_admin(&buf);
    }
    Some(info)
}

fn read_up_to(f: &mut File, buf: &mut [u8]) -> Option<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]).ok()? {
            0 => break,
            k => n += k,
        }
    }
    Some(n)
}

/// Finds `requestedExecutionLevel ... level="requireAdministrator|highestAvailable"` in raw bytes.
pub fn manifest_requires_admin(bytes: &[u8]) -> bool {
    const KEY: &[u8] = b"requestedExecutionLevel";
    let mut from = 0;
    while let Some(pos) = find(&bytes[from..], KEY) {
        let start = from + pos + KEY.len();
        let tail = &bytes[start..bytes.len().min(start + 160)];
        if let Some(l) = find(tail, b"level=") {
            let value = &tail[(l + 7).min(tail.len())..];
            if value.starts_with(b"requireAdministrator") || value.starts_with(b"highestAvailable") {
                return true;
            }
            if value.starts_with(b"asInvoker") {
                return false;
            }
        }
        from = start;
    }
    false
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn manifest_levels() {
        let m = |l: &str| format!(r#"<requestedPrivileges><requestedExecutionLevel level="{l}" uiAccess="false"/>"#);
        assert!(manifest_requires_admin(m("requireAdministrator").as_bytes()));
        assert!(manifest_requires_admin(m("highestAvailable").as_bytes()));
        assert!(!manifest_requires_admin(m("asInvoker").as_bytes()));
        assert!(!manifest_requires_admin(b"no manifest here"));
        let single = br#"<requestedExecutionLevel uiAccess='false' level='requireAdministrator' />"#;
        assert!(manifest_requires_admin(single));
    }

    /// A tiny synthetic PE: headers, a `.bind` and a `.rsrc` section holding a manifest.
    pub(crate) fn fake_pe(level: &str, bind: bool) -> Vec<u8> {
        let mut v = vec![0u8; 0x400];
        v[..2].copy_from_slice(b"MZ");
        v[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        v[0x80..0x84].copy_from_slice(b"PE\0\0");
        let coff = 0x84;
        let names: Vec<&[u8]> = if bind { vec![b".text\0\0\0", b".bind\0\0\0", b".rsrc\0\0\0"] } else { vec![b".text\0\0\0", b".rsrc\0\0\0"] };
        v[coff + 2..coff + 4].copy_from_slice(&(names.len() as u16).to_le_bytes());
        v[coff + 16..coff + 18].copy_from_slice(&0xF0u16.to_le_bytes());
        let opt = coff + 20;
        v[opt..opt + 2].copy_from_slice(&0x20bu16.to_le_bytes());
        let manifest = format!(r#"<requestedExecutionLevel level="{level}"/>"#).into_bytes();
        // Resource directory entry: RVA 0x2000, size = manifest.
        v[opt + 112 + 16..opt + 112 + 20].copy_from_slice(&0x2000u32.to_le_bytes());
        v[opt + 112 + 20..opt + 112 + 24].copy_from_slice(&(manifest.len() as u32).to_le_bytes());
        let table = coff + 20 + 0xF0;
        for (i, n) in names.iter().enumerate() {
            let s = table + i * 40;
            v[s..s + 8].copy_from_slice(n);
            if n.starts_with(b".rsrc") {
                v[s + 8..s + 12].copy_from_slice(&0x1000u32.to_le_bytes());
                v[s + 12..s + 16].copy_from_slice(&0x2000u32.to_le_bytes());
                v[s + 16..s + 20].copy_from_slice(&(manifest.len() as u32).to_le_bytes());
                v[s + 20..s + 24].copy_from_slice(&0x400u32.to_le_bytes());
            }
        }
        v.extend_from_slice(&manifest);
        v
    }

    #[test]
    fn inspects_synthetic_images() {
        let dir = std::env::temp_dir().join(format!("aether-games-pe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let admin = dir.join("admin.exe");
        std::fs::write(&admin, fake_pe("requireAdministrator", true)).unwrap();
        assert_eq!(inspect(&admin), Some(PeInfo { requires_admin: true, steam_stub: true }));
        let plain = dir.join("plain.exe");
        std::fs::write(&plain, fake_pe("asInvoker", false)).unwrap();
        assert_eq!(inspect(&plain), Some(PeInfo::default()));
        let junk = dir.join("junk.exe");
        std::fs::write(&junk, b"not a pe").unwrap();
        assert_eq!(inspect(&junk), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
