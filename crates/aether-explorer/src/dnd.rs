//! What an incoming drop does: Explorer semantics (same volume moves, another volume copies,
//! Ctrl always copies, the Recycle Bin recycles), never a move into itself.
//!
//! The OLE target (`aether_oleio::drop`) reports the effect it negotiated with
//! `choose_effect`; zones publish `prefers_move = false`, so the source is told COPY and never
//! deletes anything itself — the move, when chosen here, runs through our own `IFileOperation`.

use std::path::{Component, Path, PathBuf};

use crate::ops::Op;
use crate::session::same_path;

/// Where a drop zone puts files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropDest {
    Folder(PathBuf),
    Recycle,
}

/// Volume prefix of a path (`C:` or `\\server\share`), upper-cased.
pub fn volume_of(p: &Path) -> Option<String> {
    match p.components().next()? {
        Component::Prefix(pre) => Some(pre.as_os_str().to_string_lossy().to_uppercase()),
        _ => None,
    }
}

pub fn same_volume(a: &Path, b: &Path) -> bool {
    matches!((volume_of(a), volume_of(b)), (Some(x), Some(y)) if x == y)
}

/// `true` when `p` is `dest` or one of its ancestors (moving it into `dest` is impossible).
fn contains(p: &Path, dest: &Path) -> bool {
    dest.ancestors().any(|a| same_path(a, p))
}

/// The op for dropping `sources` on `dest` with `effect` (`DROPEFFECT_*`) and Ctrl state.
pub fn drop_op(sources: &[PathBuf], dest: &DropDest, ctrl: bool, effect: u32) -> Option<Op> {
    if effect == 0 || sources.is_empty() {
        return None;
    }
    match dest {
        DropDest::Recycle => Some(Op::Recycle { items: sources.to_vec() }),
        DropDest::Folder(d) => {
            let items: Vec<PathBuf> = sources
                .iter()
                .filter(|s| !contains(s, d))
                .filter(|s| ctrl || s.parent().is_none_or(|parent| !same_path(parent, d)))
                .cloned()
                .collect();
            if items.is_empty() {
                return None;
            }
            let moving = !ctrl && items.iter().all(|s| same_volume(s, d));
            Some(if moving { Op::Move { items, dest: d.clone() } } else { Op::Copy { items, dest: d.clone() } })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aether_oleio::drop::choose_effect;

    const COPY: u32 = 1;
    const MOVE: u32 = 2;
    const LINK: u32 = 4;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn choose_effect_follows_ctrl_zone_and_source() {
        assert_eq!(choose_effect(COPY | MOVE | LINK, false, false), COPY, "zones copy by default");
        assert_eq!(choose_effect(COPY | MOVE, false, true), MOVE, "move-preferring zone");
        assert_eq!(choose_effect(COPY | MOVE, true, true), COPY, "Ctrl forces copy");
        assert_eq!(choose_effect(MOVE, true, false), MOVE, "only what the source allows");
        assert_eq!(choose_effect(LINK, false, false), LINK);
        assert_eq!(choose_effect(0, false, true), 0);
    }

    #[test]
    fn same_volume_moves_other_volume_copies_ctrl_copies() {
        let dest = DropDest::Folder(p(r"C:\Dest"));
        assert_eq!(drop_op(&[p(r"C:\Src\a.txt")], &dest, false, COPY), Some(Op::Move { items: vec![p(r"C:\Src\a.txt")], dest: p(r"C:\Dest") }));
        assert_eq!(drop_op(&[p(r"D:\a.txt")], &dest, false, COPY), Some(Op::Copy { items: vec![p(r"D:\a.txt")], dest: p(r"C:\Dest") }));
        assert_eq!(drop_op(&[p(r"c:\Src\a.txt")], &dest, true, COPY), Some(Op::Copy { items: vec![p(r"c:\Src\a.txt")], dest: p(r"C:\Dest") }));
        assert_eq!(
            drop_op(&[p(r"C:\a"), p(r"D:\b")], &dest, false, COPY),
            Some(Op::Copy { items: vec![p(r"C:\a"), p(r"D:\b")], dest: p(r"C:\Dest") }),
            "mixed volumes copy"
        );
        assert_eq!(drop_op(&[p(r"C:\a")], &dest, false, 0), None, "refused drop");
    }

    #[test]
    fn no_move_into_itself_or_same_folder() {
        let dest = DropDest::Folder(p(r"C:\A\B"));
        assert_eq!(drop_op(&[p(r"C:\A")], &dest, false, COPY), None, "an ancestor can't move into its child");
        assert_eq!(drop_op(&[p(r"C:\A\B")], &dest, false, COPY), None);
        assert_eq!(drop_op(&[p(r"C:\A\B\x.txt")], &dest, false, COPY), None, "already there");
        assert!(matches!(drop_op(&[p(r"C:\A\B\x.txt")], &dest, true, COPY), Some(Op::Copy { .. })), "Ctrl duplicates in place");
        assert_eq!(drop_op(&[p(r"C:\x")], &DropDest::Recycle, false, MOVE), Some(Op::Recycle { items: vec![p(r"C:\x")] }));
        assert!(same_volume(Path::new(r"\\srv\share\a"), Path::new(r"\\SRV\Share\b")));
        assert!(!same_volume(Path::new(r"\\srv\one\a"), Path::new(r"\\srv\two\b")));
        assert!(!same_volume(Path::new("relative"), Path::new(r"C:\x")));
    }
}
