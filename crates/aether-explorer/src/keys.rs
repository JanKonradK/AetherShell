//! Window-local keyboard shortcuts, decoded from `WM_KEYDOWN` / `WM_SYSKEYDOWN` of a focused Aether
//! Files window. Nothing here registers a hot key or installs a hook: Ctrl+Tab only works while
//! the window has the keyboard focus, so the zero-global-`VK_TAB` invariant holds.

/// Modifier state at the time of the key press.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Mods {
    pub const NONE: Mods = Mods { ctrl: false, shift: false, alt: false };
    pub const CTRL: Mods = Mods { ctrl: true, shift: false, alt: false };
    pub const SHIFT: Mods = Mods { ctrl: false, shift: true, alt: false };
    pub const ALT: Mods = Mods { ctrl: false, shift: false, alt: true };
    pub const CTRL_SHIFT: Mods = Mods { ctrl: true, shift: true, alt: false };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    Back,
    Forward,
    Up,
    Rename,
    Delete,
    DeletePermanent,
    Copy,
    Cut,
    Paste,
    Undo,
    SelectAll,
    Find,
    EditPath,
    NewFolder,
    Refresh,
    TogglePreview,
    Open,
    Properties,
    /// Moves the keyboard focus by rows (Shift extends the selection).
    MoveFocus { delta: i32, extend: bool },
    Home { extend: bool },
    End { extend: bool },
    PageUp { extend: bool },
    PageDown { extend: bool },
    Escape,
    ContextMenu,
}

// Virtual-key codes (WinUser.h).
pub const VK_BACK: u16 = 0x08;
pub const VK_TAB: u16 = 0x09;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_ESCAPE: u16 = 0x1B;
pub const VK_PRIOR: u16 = 0x21;
pub const VK_NEXT: u16 = 0x22;
pub const VK_END: u16 = 0x23;
pub const VK_HOME: u16 = 0x24;
pub const VK_LEFT: u16 = 0x25;
pub const VK_UP: u16 = 0x26;
pub const VK_RIGHT: u16 = 0x27;
pub const VK_DOWN: u16 = 0x28;
pub const VK_DELETE: u16 = 0x2E;
pub const VK_APPS: u16 = 0x5D;
pub const VK_F2: u16 = 0x71;
pub const VK_F5: u16 = 0x74;
pub const VK_F10: u16 = 0x79;

/// The command for a key press, if any.
pub fn map_key(vk: u16, m: Mods) -> Option<Command> {
    use Command::*;
    let key = |c: char| c as u16;
    Some(match (vk, m.ctrl, m.shift, m.alt) {
        (VK_TAB, true, false, false) => NextTab,
        (VK_TAB, true, true, false) => PrevTab,
        (VK_LEFT, false, false, true) => Back,
        (VK_RIGHT, false, false, true) => Forward,
        (VK_UP, false, false, true) => Up,
        (VK_BACK, false, false, false) => Back,
        (VK_F2, false, false, false) => Rename,
        (VK_DELETE, false, false, false) => Delete,
        (VK_DELETE, false, true, false) => DeletePermanent,
        (VK_F5, false, false, false) => Refresh,
        (VK_RETURN, false, false, false) => Open,
        (VK_RETURN, false, false, true) => Properties,
        (VK_ESCAPE, false, false, false) => Escape,
        (VK_APPS, false, false, false) | (VK_F10, false, true, false) => ContextMenu,
        (VK_UP, false, s, false) => MoveFocus { delta: -1, extend: s },
        (VK_DOWN, false, s, false) => MoveFocus { delta: 1, extend: s },
        (VK_LEFT, false, s, false) => MoveFocus { delta: -1, extend: s },
        (VK_RIGHT, false, s, false) => MoveFocus { delta: 1, extend: s },
        (VK_HOME, false, s, false) => Home { extend: s },
        (VK_END, false, s, false) => End { extend: s },
        (VK_PRIOR, false, s, false) => PageUp { extend: s },
        (VK_NEXT, false, s, false) => PageDown { extend: s },
        (k, false, false, true) if k == key('P') => TogglePreview,
        (k, true, true, false) if k == key('N') => NewFolder,
        (k, true, false, false) => match char::from_u32(u32::from(k)) {
            Some('T') => NewTab,
            Some('W') => CloseTab,
            Some('C') => Copy,
            Some('X') => Cut,
            Some('V') => Paste,
            Some('Z') => Undo,
            Some('A') => SelectAll,
            Some('F') => Find,
            Some('L') => EditPath,
            Some('R') => Refresh,
            _ => return None,
        },
        _ => return None,
    })
}

/// In Grid view the left / right arrows move by one cell and up / down by a row of `cols`.
pub fn grid_delta(vk: u16, cols: usize) -> Option<i32> {
    match vk {
        VK_LEFT => Some(-1),
        VK_RIGHT => Some(1),
        VK_UP => Some(-(cols.max(1) as i32)),
        VK_DOWN => Some(cols.max(1) as i32),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Command::*;

    #[test]
    fn required_shortcuts_map() {
        assert_eq!(map_key(VK_TAB, Mods::CTRL), Some(NextTab));
        assert_eq!(map_key(VK_TAB, Mods::CTRL_SHIFT), Some(PrevTab));
        assert_eq!(map_key(VK_TAB, Mods::NONE), None, "plain Tab is not ours");
        assert_eq!(map_key(VK_LEFT, Mods::ALT), Some(Back));
        assert_eq!(map_key(VK_RIGHT, Mods::ALT), Some(Forward));
        assert_eq!(map_key(VK_UP, Mods::ALT), Some(Up));
        assert_eq!(map_key(VK_BACK, Mods::NONE), Some(Back));
        assert_eq!(map_key(b'L' as u16, Mods::CTRL), Some(EditPath));
        assert_eq!(map_key(b'F' as u16, Mods::CTRL), Some(Find));
        assert_eq!(map_key(VK_F2, Mods::NONE), Some(Rename));
        assert_eq!(map_key(VK_DELETE, Mods::NONE), Some(Delete));
        assert_eq!(map_key(VK_DELETE, Mods::SHIFT), Some(DeletePermanent));
        assert_eq!(map_key(b'Z' as u16, Mods::CTRL), Some(Undo));
        assert_eq!(map_key(b'T' as u16, Mods::CTRL), Some(NewTab));
        assert_eq!(map_key(b'W' as u16, Mods::CTRL), Some(CloseTab));
        assert_eq!(map_key(b'C' as u16, Mods::CTRL), Some(Copy));
        assert_eq!(map_key(b'X' as u16, Mods::CTRL), Some(Cut));
        assert_eq!(map_key(b'V' as u16, Mods::CTRL), Some(Paste));
        assert_eq!(map_key(b'A' as u16, Mods::CTRL), Some(SelectAll));
        assert_eq!(map_key(b'N' as u16, Mods::CTRL_SHIFT), Some(NewFolder));
        assert_eq!(map_key(b'N' as u16, Mods::CTRL), None);
        assert_eq!(map_key(VK_F5, Mods::NONE), Some(Refresh));
        assert_eq!(map_key(b'P' as u16, Mods::ALT), Some(TogglePreview));
        assert_eq!(map_key(VK_DOWN, Mods::SHIFT), Some(MoveFocus { delta: 1, extend: true }));
        assert_eq!(map_key(b'Q' as u16, Mods::CTRL), None);
    }

    #[test]
    fn grid_arrows_move_by_cell_and_row() {
        assert_eq!(grid_delta(VK_DOWN, 6), Some(6));
        assert_eq!(grid_delta(VK_UP, 0), Some(-1));
        assert_eq!(grid_delta(VK_LEFT, 6), Some(-1));
        assert_eq!(grid_delta(VK_HOME, 6), None);
    }
}
