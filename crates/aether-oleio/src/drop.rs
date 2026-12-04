//! Incoming data: a generic `IDropTarget` that posts dropped paths to a window.
//!
//! v6.0-M1-W0 skeleton. `DropTarget::new(notify, msg)` is frozen: the target posts `msg` to `notify`
//! with the dropped paths (W1A defines the boxed payload). Pure helpers are complete.

use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE};

/// Upper bound on dropped paths kept in one payload.
pub const MAX_PATHS: usize = 4096;

/// Generic drop target: accepts `CF_HDROP` and posts `msg` to `notify` on drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DropTarget {
    notify: HWND,
    msg: u32,
}

impl DropTarget {
    pub fn new(notify: HWND, msg: u32) -> Self {
        Self { notify, msg }
    }

    /// Window that receives drop notifications.
    pub fn notify(&self) -> HWND {
        self.notify
    }

    /// Message posted on drop.
    pub fn msg(&self) -> u32 {
        self.msg
    }
}

/// Effect for a hover: Ctrl copies, move-preferring targets move, everything else copies; always
/// intersected with what the source allows (`DROPEFFECT_*` bits).
pub fn choose_effect(allowed: u32, ctrl: bool, prefers_move: bool) -> u32 {
    let order: [DROPEFFECT; 3] = if ctrl || !prefers_move {
        [DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE]
    } else {
        [DROPEFFECT_MOVE, DROPEFFECT_COPY, DROPEFFECT_LINK]
    };
    order.iter().map(|e| e.0).find(|e| allowed & e != 0).unwrap_or(DROPEFFECT_NONE.0)
}

/// Parses a `DROPFILES` block (wide or ANSI) into at most [`MAX_PATHS`] paths.
pub fn parse_hdrop_bytes(bytes: &[u8]) -> Vec<PathBuf> {
    let rd = |o: usize| bytes.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let (Some(offset), Some(wide)) = (rd(0), rd(16)) else { return Vec::new() };
    let Some(list) = bytes.get(offset as usize..) else { return Vec::new() };
    let names: Vec<String> = if wide != 0 {
        let units: Vec<u16> = list.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        units.split(|&u| u == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    } else {
        list.split(|&b| b == 0).take_while(|s| !s.is_empty()).map(|s| String::from_utf8_lossy(s).into_owned()).collect()
    };
    names.into_iter().take(MAX_PATHS).map(PathBuf::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_follow_modifiers_and_allowed_bits() {
        let all = DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0;
        assert_eq!(choose_effect(all, false, false), DROPEFFECT_COPY.0);
        assert_eq!(choose_effect(all, false, true), DROPEFFECT_MOVE.0);
        assert_eq!(choose_effect(all, true, true), DROPEFFECT_COPY.0);
        assert_eq!(choose_effect(DROPEFFECT_LINK.0, false, true), DROPEFFECT_LINK.0);
        assert_eq!(choose_effect(0, false, false), DROPEFFECT_NONE.0);
    }

    #[test]
    fn parser_rejects_garbage_and_reads_ansi() {
        assert!(parse_hdrop_bytes(&[]).is_empty());
        assert!(parse_hdrop_bytes(&[200, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0]).is_empty());
        let mut ansi = Vec::new();
        for v in [20i32, 0, 0, 0, 0] {
            ansi.extend_from_slice(&v.to_le_bytes());
        }
        ansi.extend_from_slice(b"C:\\a.txt\0\0");
        assert_eq!(parse_hdrop_bytes(&ansi), [PathBuf::from(r"C:\a.txt")]);
        let t = DropTarget::new(HWND::default(), 0x8001);
        assert_eq!((t.notify(), t.msg()), (HWND::default(), 0x8001));
    }
}
