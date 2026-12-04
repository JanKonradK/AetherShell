//! Settings ▸ System ▸ Power & storage backend: per-drive free space and a safe cleanup
//! (`%TEMP%` files older than 7 days that are not locked, plus `SHEmptyRecycleBinW`).
//!
//! Cleanup is always a dry run first; the UI shows the exact byte count in a menu + confirm before
//! [`clean`] runs. A temp file qualifies only when it is a plain, writable file whose newest of
//! created/modified time is older than [`TEMP_MAX_AGE`] and that nobody holds open (an exclusive
//! `DELETE` open succeeds). Junctions and symlinks are never followed.

use std::fs::{self, Metadata};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

use windows::core::HSTRING;
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};

/// One fixed or removable volume.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriveInfo {
    /// Root path, e.g. `C:\`.
    pub root: String,
    pub label: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

impl DriveInfo {
    pub const fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }
}

/// Dry-run result of a cleanup.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanupPlan {
    /// Bytes in `%TEMP%` files older than 7 days that are not locked.
    pub temp_bytes: u64,
    pub temp_files: u32,
    /// Bytes in the Recycle Bin.
    pub recycle_bytes: u64,
}

/// Which parts of a [`CleanupPlan`] to run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanupChoice {
    pub temp: bool,
    pub recycle_bin: bool,
}

/// What a cleanup actually removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanupOutcome {
    pub bytes: u64,
    pub temp_files: u32,
    /// Temp files that qualified but were locked or refused deletion.
    pub skipped: u32,
}

/// Minimum age of a `%TEMP%` file before cleanup touches it.
pub const TEMP_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Deepest directory level scanned below `%TEMP%`.
const MAX_DEPTH: usize = 24;

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const DELETE: u32 = 0x0001_0000;

// ---- Drives -------------------------------------------------------------------------------

/// Free and total space of every fixed or removable drive with media.
pub fn drives() -> Vec<DriveInfo> {
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    (0u8..26)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| {
            let root = format!("{}:\\", char::from(b'A' + i));
            let h = HSTRING::from(root.as_str());
            // SAFETY: NUL-terminated root path.
            let ty = unsafe { GetDriveTypeW(&h) };
            if ty != DRIVE_FIXED && ty != DRIVE_REMOVABLE {
                return None;
            }
            let (mut avail, mut total, mut free) = (0u64, 0u64, 0u64);
            // SAFETY: three valid u64 out-pointers; fails cleanly for empty card readers.
            unsafe { GetDiskFreeSpaceExW(&h, Some(&mut avail), Some(&mut total), Some(&mut free)) }.ok()?;
            let mut label = [0u16; 261];
            // SAFETY: label buffer is writable; other outputs are not requested.
            let label = match unsafe { GetVolumeInformationW(&h, Some(&mut label), None, None, None, None) } {
                Ok(()) => {
                    let n = label.iter().position(|&c| c == 0).unwrap_or(label.len());
                    String::from_utf16_lossy(&label[..n])
                }
                Err(_) => String::new(),
            };
            Some(DriveInfo { root, label, total_bytes: total, free_bytes: avail })
        })
        .collect()
}

// ---- Temp cleanup -------------------------------------------------------------------------

/// Whether `p` looks like a temp folder we may clean (`…\Temp` or `…\Temp\<n>`), never a drive
/// root, profile or Windows folder.
fn temp_root_is_safe(p: &Path) -> bool {
    if !p.is_absolute() {
        return false;
    }
    let names: Vec<String> = p
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    let is_temp = |s: &String| s == "temp" || s == "tmp";
    match names.as_slice() {
        [.., t] if is_temp(t) => true,
        [.., t, n] if is_temp(t) && n.bytes().all(|b| b.is_ascii_digit()) => true,
        _ => false,
    }
}

fn is_reparse(md: &Metadata) -> bool {
    md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Newest of created / modified: an archive extracted today keeps an old mtime but a new ctime.
fn newest_time(md: &Metadata) -> Option<SystemTime> {
    match (md.modified().ok(), md.created().ok()) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

fn old_enough(md: &Metadata, cutoff: SystemTime) -> bool {
    newest_time(md).is_some_and(|t| t < cutoff)
}

/// Plain, writable, non-reparse file older than `cutoff`.
fn eligible(md: &Metadata, cutoff: SystemTime) -> bool {
    md.is_file() && !is_reparse(md) && !md.permissions().readonly() && old_enough(md, cutoff)
}

/// `true` when nobody holds the file open (an exclusive `DELETE` open succeeds).
fn unlocked(p: &Path) -> bool {
    fs::OpenOptions::new().access_mode(DELETE).share_mode(0).open(p).is_ok()
}

/// Every eligible, unlocked file below `dir` with its size, plus subdirectories (deepest first).
fn walk(dir: &Path, cutoff: SystemTime) -> (Vec<(PathBuf, u64)>, Vec<PathBuf>) {
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((d, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(md) = fs::symlink_metadata(&p) else { continue };
            if is_reparse(&md) {
                continue;
            }
            if md.is_dir() {
                if depth < MAX_DEPTH {
                    dirs.push(p.clone());
                    stack.push((p, depth + 1));
                }
            } else if eligible(&md, cutoff) && unlocked(&p) {
                files.push((p, md.len()));
            }
        }
    }
    // Deepest first, so parents empty out after their children.
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    (files, dirs)
}

/// Dry run: `(bytes, files)` a temp cleanup of `dir` would free.
fn plan_temp_in(dir: &Path, cutoff: SystemTime) -> (u64, u32) {
    let (files, _) = walk(dir, cutoff);
    (files.iter().map(|(_, n)| n).sum(), files.len().min(u32::MAX as usize) as u32)
}

/// Deletes eligible, unlocked files below `dir`, then removes subdirectories (never `dir`
/// itself) that are empty and were created before `cutoff`. Locked files are skipped.
fn clean_temp_in(dir: &Path, cutoff: SystemTime) -> CleanupOutcome {
    let (files, dirs) = walk(dir, cutoff);
    let mut out = CleanupOutcome::default();
    for (p, len) in files {
        // Re-check right before deleting: the file may have been opened since the walk.
        let ok = fs::symlink_metadata(&p).is_ok_and(|md| eligible(&md, cutoff)) && unlocked(&p) && fs::remove_file(&p).is_ok();
        if ok {
            out.bytes += len;
            out.temp_files += 1;
        } else {
            out.skipped += 1;
        }
    }
    for d in dirs {
        let created_old = fs::symlink_metadata(&d).ok().and_then(|m| m.created().ok()).is_some_and(|t| t < cutoff);
        if created_old {
            // Fails harmlessly when the folder still has entries.
            let _ = fs::remove_dir(&d);
        }
    }
    out
}

fn temp_dir_checked() -> Result<PathBuf, String> {
    let t = std::env::temp_dir();
    if temp_root_is_safe(&t) && t.is_dir() { Ok(t) } else { Err("The temporary folder isn't in a standard location".into()) }
}

fn cutoff_now() -> SystemTime {
    SystemTime::now().checked_sub(TEMP_MAX_AGE).unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Measures what a cleanup would free, without deleting anything.
pub fn plan_cleanup() -> Result<CleanupPlan, String> {
    let (temp_bytes, temp_files) = temp_dir_checked().map(|t| plan_temp_in(&t, cutoff_now())).unwrap_or_default();
    Ok(CleanupPlan { temp_bytes, temp_files, recycle_bytes: crate::recycle::state().bytes })
}

/// Runs the chosen cleanup and reports bytes/files removed.
pub fn clean_with_outcome(choice: CleanupChoice) -> Result<CleanupOutcome, String> {
    let mut out = CleanupOutcome::default();
    if choice.temp {
        out = clean_temp_in(&temp_dir_checked()?, cutoff_now());
    }
    if choice.recycle_bin {
        let before = crate::recycle::state().bytes;
        crate::recycle::empty_recycle_bin()?;
        out.bytes += before.saturating_sub(crate::recycle::state().bytes);
    }
    Ok(out)
}

/// Runs the chosen cleanup; returns the bytes freed.
pub fn clean(choice: CleanupChoice) -> Result<u64, String> {
    clean_with_outcome(choice).map(|o| o.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, FileTimes};
    use std::os::windows::fs::FileTimesExt;

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    fn age(p: &Path, ago: Duration) {
        let t = SystemTime::now() - ago;
        let f = fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(p).unwrap();
        f.set_times(FileTimes::new().set_modified(t).set_accessed(t).set_created(t)).unwrap();
    }

    fn file(p: &Path, bytes: usize, ago: Duration) {
        fs::write(p, vec![7u8; bytes]).unwrap();
        age(p, ago);
    }

    #[test]
    fn temp_root_guard() {
        for ok in [r"C:\Users\someone\AppData\Local\Temp", r"C:\Users\someone\AppData\Local\Temp\2", r"D:\tmp"] {
            assert!(temp_root_is_safe(Path::new(ok)), "{ok}");
        }
        for bad in [r"C:\", r"C:\Users\someone", r"C:\Windows", r"Temp", r"C:\Temp\stuff", r"C:\Users\x\Temp\a\b"] {
            assert!(!temp_root_is_safe(Path::new(bad)), "{bad}");
        }
    }

    #[test]
    fn prunes_only_unlocked_files_older_than_seven_days() {
        let dir = std::env::temp_dir().join(format!("aether-storage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::create_dir_all(dir.join("fresh_dir")).unwrap();
        file(&dir.join("old.txt"), 100, 8 * DAY);
        file(&dir.join("new.txt"), 50, 2 * DAY);
        file(&dir.join("edge.txt"), 30, 6 * DAY + DAY / 2);
        file(&dir.join("sub").join("old2.bin"), 200, 30 * DAY);
        file(&dir.join("locked_old.txt"), 400, 9 * DAY);
        file(&dir.join("readonly_old.txt"), 800, 9 * DAY);
        let mut perm = fs::metadata(dir.join("readonly_old.txt")).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(dir.join("readonly_old.txt"), perm).unwrap();
        // Old mtime but extracted (created) today: kept.
        fs::write(dir.join("extracted.txt"), b"x").unwrap();
        let t = SystemTime::now() - 20 * DAY;
        File::options().write(true).open(dir.join("extracted.txt")).unwrap().set_modified(t).unwrap();
        age(&dir.join("sub"), 10 * DAY);
        let holder = File::open(dir.join("locked_old.txt")).unwrap();

        let cutoff = SystemTime::now() - TEMP_MAX_AGE;
        assert_eq!(plan_temp_in(&dir, cutoff), (300, 2), "dry run counts old.txt + sub/old2.bin");
        assert!(dir.join("old.txt").exists(), "dry run deletes nothing");

        let out = clean_temp_in(&dir, cutoff);
        assert_eq!((out.bytes, out.temp_files), (300, 2));
        assert!(!dir.join("old.txt").exists() && !dir.join("sub").exists(), "old file and emptied old dir pruned");
        for kept in ["new.txt", "edge.txt", "locked_old.txt", "readonly_old.txt", "extracted.txt", "fresh_dir"] {
            assert!(dir.join(kept).exists(), "{kept} must survive");
        }
        assert!(dir.exists(), "root is never removed");

        drop(holder);
        assert_eq!(plan_temp_in(&dir, cutoff), (400, 1), "unlocked now");
        let mut perm = fs::metadata(dir.join("readonly_old.txt")).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        fs::set_permissions(dir.join("readonly_old.txt"), perm).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(plan_temp_in(&dir, cutoff), (0, 0));
    }

    #[test]
    fn junctions_are_not_followed() {
        let dir = std::env::temp_dir().join(format!("aether-storage-j-{}", std::process::id()));
        let outside = std::env::temp_dir().join(format!("aether-storage-out-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        file(&outside.join("precious.txt"), 10, 30 * DAY);
        let link = dir.join("link");
        let made = std::process::Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .stdout(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if made {
            let out = clean_temp_in(&dir, SystemTime::now() - TEMP_MAX_AGE);
            assert_eq!(out.temp_files, 0);
            assert!(outside.join("precious.txt").exists());
            let _ = fs::remove_dir(&link);
        }
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn live_drives_and_plan() {
        let d = drives();
        assert!(d.iter().any(|x| x.total_bytes > 0), "{d:?}");
        assert!(d.iter().all(|x| x.root.ends_with(":\\") && x.used_bytes() <= x.total_bytes));
        // Dry run only; `clean` is never called on the real temp folder or Recycle Bin here.
        assert!(plan_cleanup().is_ok());
    }
}
