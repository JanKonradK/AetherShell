//! "This PC": logical drives with label, file system and capacity.

use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Other,
}

impl DriveKind {
    pub fn from_raw(t: u32) -> Self {
        match t {
            DRIVE_FIXED => Self::Fixed,
            DRIVE_REMOVABLE => Self::Removable,
            DRIVE_REMOTE => Self::Network,
            DRIVE_CDROM => Self::Optical,
            _ => Self::Other,
        }
    }

    /// Segoe Fluent glyph.
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Fixed | Self::Other => "\u{EDA2}",
            Self::Removable => "\u{E88E}",
            Self::Network => "\u{E8CE}",
            Self::Optical => "\u{E958}",
        }
    }

    fn fallback_label(self) -> &'static str {
        match self {
            Self::Fixed | Self::Other => "Local Disk",
            Self::Removable => "USB Drive",
            Self::Network => "Network Drive",
            Self::Optical => "DVD Drive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DriveInfo {
    /// `C:\`
    pub root: String,
    pub label: String,
    pub fs: String,
    pub kind: DriveKind,
    pub total: u64,
    pub free: u64,
    /// The volume answered (media present).
    pub ready: bool,
}

impl DriveInfo {
    /// `Local Disk (C:)`.
    pub fn title(&self) -> String {
        let name = if self.label.is_empty() { self.kind.fallback_label() } else { self.label.as_str() };
        format!("{name} ({})", self.root.trim_end_matches('\\'))
    }

    /// Used share in percent (0–100).
    pub fn used_pct(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.total.saturating_sub(self.free) as f64 * 100.0 / self.total as f64) as f32
        }
    }

    /// `120 GB free of 476 GB`, or `""` when the drive isn't ready.
    pub fn capacity_text(&self) -> String {
        if !self.ready || self.total == 0 {
            return String::new();
        }
        format!("{} free of {}", crate::folder::format_size(self.free), crate::folder::format_size(self.total))
    }

    /// The drive is nearly full (warn colour on the bar).
    pub fn low_space(&self) -> bool {
        self.ready && self.total > 0 && self.used_pct() >= 90.0
    }
}

/// Drive letters set in a `GetLogicalDrives` mask.
pub fn letters(mask: u32) -> Vec<char> {
    (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| (b'A' + i) as char).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// Every logical drive (slow media are queried too; call off the UI thread when possible).
pub fn list() -> Vec<DriveInfo> {
    // SAFETY: plain query.
    let mask = unsafe { GetLogicalDrives() };
    letters(mask).into_iter().map(query).collect()
}

/// One drive's details.
pub fn query(letter: char) -> DriveInfo {
    let root = format!("{letter}:\\");
    let h = HSTRING::from(root.as_str());
    let mut label = [0u16; 261];
    let mut fs = [0u16; 261];
    // SAFETY: NUL-terminated root and valid out buffers / pointers for the duration of each call.
    let (kind, ready, total, free) = unsafe {
        let kind = DriveKind::from_raw(GetDriveTypeW(&h));
        let ready = GetVolumeInformationW(&h, Some(&mut label), None, None, None, Some(&mut fs)).is_ok();
        let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
        let sized = ready && GetDiskFreeSpaceExW(&h, Some(&mut avail), Some(&mut total), Some(&mut free)).is_ok();
        (kind, ready, if sized { total } else { 0 }, if sized { avail } else { 0 })
    };
    DriveInfo { root, label: from_wide(&label), fs: from_wide(&fs), kind, total, free, ready }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_letters_titles_and_capacity() {
        assert_eq!(letters(0b1101), vec!['A', 'C', 'D']);
        assert_eq!(letters(0), Vec::<char>::new());
        assert_eq!(letters(1 << 25), vec!['Z']);
        let d = DriveInfo { root: r"C:\".into(), label: String::new(), fs: "NTFS".into(), kind: DriveKind::Fixed, total: 1000 << 30, free: 50 << 30, ready: true };
        assert_eq!(d.title(), "Local Disk (C:)");
        assert!((d.used_pct() - 95.0).abs() < 0.01);
        assert!(d.low_space());
        assert_eq!(d.capacity_text(), "50.0 GB free of 1000 GB");
        let usb = DriveInfo { label: "STICK".into(), kind: DriveKind::Removable, ready: false, total: 0, ..d.clone() };
        assert_eq!(usb.title(), "STICK (C:)");
        assert_eq!(usb.capacity_text(), "");
        assert_eq!(usb.used_pct(), 0.0);
        assert!(!usb.low_space());
    }

    #[test]
    fn system_drive_is_listed_and_ready() {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let letter = sys.chars().next().unwrap();
        let all = list();
        let d = all.iter().find(|d| d.root.starts_with(letter)).expect("system drive listed");
        assert!(d.ready && d.total > 0 && d.free <= d.total, "{d:?}");
        assert_eq!(d.kind, DriveKind::Fixed);
        assert!(!d.fs.is_empty());
    }
}
