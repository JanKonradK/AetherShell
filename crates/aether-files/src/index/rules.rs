//! Coverage rules: what the indexer skips. Deliberately tiny — everything a user can open is indexed
//! (hidden files, AppData, dot-folders, any depth, any extension). The built-in list is only system
//! noise and can be switched off with `file_index.skip_system_noise = false`; `file_index.exclude`
//! adds folders (absolute paths, or a bare folder name matched at any depth).

use super::fs::{fold, fold_path, path_under};

/// Folders directly below a drive root that hold no user-openable files.
const ROOT_DIRS: &[&str] = &["system volume information", "$recycle.bin", "$extend"];
/// Paging / hibernation files directly below a drive root.
const ROOT_FILES: &[&str] = &["pagefile.sys", "hiberfil.sys", "swapfile.sys"];
/// Component-store and MSI cache below `X:\Windows` (hundreds of thousands of hashed names).
const WINDOWS_DIRS: &[&str] = &["winsxs", "installer"];
/// AetherShell's own index files (they churn on every compaction).
const OWN_PREFIX: &str = "file-index.v";

#[derive(Debug, Clone, Default)]
pub(crate) struct Rules {
    builtin: bool,
    names: Vec<String>,
    paths: Vec<String>,
}

impl Rules {
    pub fn new(skip_system_noise: bool, exclude: &[String]) -> Self {
        let mut r = Self { builtin: skip_system_noise, ..Self::default() };
        for e in exclude {
            let t = e.trim();
            if t.is_empty() {
                continue;
            }
            if t.contains(['\\', '/', ':']) {
                r.paths.push(fold_path(t));
            } else {
                r.names.push(fold(t).into_owned());
            }
        }
        r
    }

    fn is_drive_root(parent: &str) -> bool {
        let b = parent.as_bytes();
        b.len() == 2 && b[1] == b':'
    }

    fn is_windows_dir(parent: &str) -> bool {
        let b = parent.as_bytes();
        b.len() == 10 && b[1] == b':' && &parent[2..] == "\\windows"
    }

    /// `name` (folded) inside folded `parent` should be skipped (with its subtree when a folder).
    pub fn skip(&self, parent: &str, name: &str, is_dir: bool) -> bool {
        if self.builtin {
            if Self::is_drive_root(parent) && (if is_dir { ROOT_DIRS } else { ROOT_FILES }).contains(&name) {
                return true;
            }
            if is_dir && Self::is_windows_dir(parent) && WINDOWS_DIRS.contains(&name) {
                return true;
            }
        }
        if !is_dir && name.starts_with(OWN_PREFIX) && parent.ends_with("\\aethershell") {
            return true;
        }
        if is_dir && self.names.iter().any(|n| n == name) {
            return true;
        }
        is_dir && !self.paths.is_empty() && {
            let child = format!("{parent}\\{name}");
            self.paths.iter().any(|p| path_under(&child, p))
        }
    }

    /// Any component of the folded absolute `path` is skipped (watcher events, catch-up).
    pub fn excluded(&self, path: &str, is_dir: bool) -> bool {
        let mut parts = path.split('\\');
        let Some(mut parent) = parts.next().map(str::to_owned) else { return false };
        let comps: Vec<&str> = parts.collect();
        for (i, c) in comps.iter().enumerate() {
            let last = i + 1 == comps.len();
            if self.skip(&parent, c, !last || is_dir) {
                return true;
            }
            parent.push('\\');
            parent.push_str(c);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_list_is_tiny_and_overridable() {
        let r = Rules::new(true, &[]);
        assert!(r.skip("c:", "system volume information", true));
        assert!(r.skip("d:", "$recycle.bin", true));
        assert!(r.skip("c:", "pagefile.sys", false));
        assert!(r.skip("c:\\windows", "winsxs", true));
        assert!(!r.skip("c:\\users\\x", "winsxs", true));
        assert!(!r.skip("c:\\users\\x", "pagefile.sys", false));
        for keep in ["appdata", ".git", "node_modules", ".cache", "temp", "$weird"] {
            assert!(!r.skip("c:\\users\\x", keep, true), "{keep}");
        }
        assert!(r.excluded("c:\\$recycle.bin\\s-1-5\\$r1.txt", false));
        assert!(!r.excluded("c:\\users\\x\\appdata\\local\\temp\\a.txt", false));
        let off = Rules::new(false, &[]);
        assert!(!off.skip("c:", "$recycle.bin", true));
        let custom = Rules::new(true, &["node_modules".into(), r"D:\Scratch\".into()]);
        assert!(custom.skip("c:\\src", "node_modules", true));
        assert!(custom.excluded("d:\\scratch\\deep\\x.bin", false));
        assert!(!custom.excluded("d:\\scratchpad\\x.bin", false));
    }
}
