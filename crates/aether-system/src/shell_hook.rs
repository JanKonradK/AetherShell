//! `RegisterShellHookWindow` events (window flash, create, destroy, activate) for the dock.
//!
//! The owning window receives the registered `SHELLHOOK` message; pass its `wParam` / `lParam`
//! to [`decode`].

use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    DeregisterShellHookWindow, IsWindow, RegisterShellHookWindow, RegisterWindowMessageW,
};

/// `HSHELL_*` codes we act on.
const HSHELL_WINDOWCREATED: usize = 1;
const HSHELL_WINDOWDESTROYED: usize = 2;
const HSHELL_WINDOWACTIVATED: usize = 4;
const HSHELL_REDRAW: usize = 6;
const HSHELL_HIGHBIT: usize = 0x8000;
const HSHELL_FLASH: usize = HSHELL_REDRAW | HSHELL_HIGHBIT;
const HSHELL_RUDEAPPACTIVATED: usize = HSHELL_WINDOWACTIVATED | HSHELL_HIGHBIT;

/// A decoded shell hook message; payloads are raw `HWND` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellEvent {
    Created(isize),
    Destroyed(isize),
    Activated(isize),
    /// A window asks for attention (taskbar flash).
    Flash(isize),
    /// A window changed its title or icon.
    Redraw(isize),
}

/// `RegisterWindowMessageW("SHELLHOOK")`; `None` if the system refuses.
pub fn shellhook_message() -> Option<u32> {
    // SAFETY: static wide string.
    let id = unsafe { RegisterWindowMessageW(w!("SHELLHOOK")) };
    (id != 0).then_some(id)
}

/// Registers `hwnd` for shell hook messages; returns the registered `SHELLHOOK` message id.
pub fn register(hwnd: isize) -> Option<u32> {
    let h = HWND(hwnd as *mut _);
    // SAFETY: validity checked first; registration is undone by `deregister`.
    unsafe {
        if hwnd == 0 || !IsWindow(Some(h)).as_bool() {
            return None;
        }
        let msg = shellhook_message()?;
        RegisterShellHookWindow(h).as_bool().then_some(msg)
    }
}

/// Undoes [`register`].
pub fn deregister(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    // SAFETY: harmless for a window that was never registered.
    unsafe {
        let _ = DeregisterShellHookWindow(HWND(hwnd as *mut _));
    }
}

/// Decodes the `SHELLHOOK` message's `wParam` / `lParam`.
pub const fn decode(wparam: usize, lparam: isize) -> Option<ShellEvent> {
    match wparam {
        HSHELL_WINDOWCREATED => Some(ShellEvent::Created(lparam)),
        HSHELL_WINDOWDESTROYED => Some(ShellEvent::Destroyed(lparam)),
        HSHELL_WINDOWACTIVATED | HSHELL_RUDEAPPACTIVATED => Some(ShellEvent::Activated(lparam)),
        HSHELL_FLASH => Some(ShellEvent::Flash(lparam)),
        HSHELL_REDRAW => Some(ShellEvent::Redraw(lparam)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_shell_codes() {
        assert_eq!(decode(0x8006, 42), Some(ShellEvent::Flash(42)));
        assert_eq!(decode(0x8004, 7), Some(ShellEvent::Activated(7)));
        assert_eq!(decode(4, 7), Some(ShellEvent::Activated(7)));
        assert_eq!(decode(1, 3), Some(ShellEvent::Created(3)));
        assert_eq!(decode(2, 3), Some(ShellEvent::Destroyed(3)));
        assert_eq!(decode(6, 3), Some(ShellEvent::Redraw(3)));
        assert_eq!(decode(5, 3), None);
        assert!(register(0).is_none());
        assert!(register(1).is_none());
        assert!(shellhook_message().is_some());
    }
}
