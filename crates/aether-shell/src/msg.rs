//! Every private window message of the shell process, in one place so ids never collide.
//!
//! Workers never touch windows: they publish data and post these wakeups to the bar window.
//! `WM_APP + 19` is also `win_key`'s default notify id (`WM_APP_WIN_START`).

use windows::Win32::UI::WindowsAndMessaging::WM_APP;

pub use aether_ui::pacer::WM_AETHER_FRAME;

pub const WM_APP_TRAY: u32 = WM_APP + 1;
pub const WM_APP_APPBAR: u32 = WM_APP + 2;
pub const WM_APP_METRICS: u32 = WM_APP + 3;
pub const WM_APP_SHOTS: u32 = WM_APP + 4;
pub const WM_APP_GAME: u32 = WM_APP + 5;
pub const WM_APP_ENGINE: u32 = WM_APP + 6;
pub const WM_APP_POMODORO: u32 = WM_APP + 7;
pub const WM_APP_TASK_DONE: u32 = WM_APP + 8;
/// Deferred repaint when a paint arrived while state was borrowed.
pub const WM_APP_REDRAW: u32 = WM_APP + 9;
/// Deferred dismissal after deactivation.
pub const WM_APP_DISMISS: u32 = WM_APP + 10;
pub const WM_APP_AI: u32 = WM_APP + 11;
pub const WM_APP_NET: u32 = WM_APP + 14;
pub const WM_APP_FILES: u32 = WM_APP + 15;
pub const WM_APP_AUDIO: u32 = WM_APP + 16;
pub const WM_APP_SEARCH: u32 = WM_APP + 17;
pub const WM_APP_LAUNCHED: u32 = WM_APP + 18;
/// Posted by `WinKeyGuard` when a bare Windows key tap should open the Bento Start Deck.
pub const WM_APP_WIN_START: u32 = WM_APP + 19;
pub const WM_APP_DOCK: u32 = WM_APP + 20;
pub const WM_APP_CLIPBOARD: u32 = WM_APP + 22;
pub const WM_APP_GAMES: u32 = WM_APP + 23;
pub const WM_APP_SETTINGS: u32 = WM_APP + 25;
pub const WM_APP_TRAY_MENU: u32 = WM_APP + 26;
pub const WM_APP_HUB_MENU: u32 = WM_APP + 28;
pub const WM_APP_DOCK_MENU: u32 = WM_APP + 29;
pub const WM_APP_DOCK_ICONS: u32 = WM_APP + 30;
pub const WM_APP_DOCK_REVEAL: u32 = WM_APP + 31;
pub const WM_APP_LAUNCHER_MENU: u32 = WM_APP + 32;
pub const WM_APP_SETTINGS_MENU: u32 = WM_APP + 33;
pub const WM_APP_LAUNCHER_ICONS: u32 = WM_APP + 34;
/// `lParam` = `Box<CaptureNotification>` (the receiver takes ownership with `Box::from_raw`).
pub const WM_APP_CAPTURE: u32 = WM_APP + 35;
/// v5: OLE drop on the dock finished; `lParam` = `Box<ole_drop::DropPayload>` (receiver owns it).
pub const WM_APP_DOCK_DROP: u32 = WM_APP + 36;
/// v5: a window asked for attention (`HSHELL_FLASH`); `lParam` = its `HWND`.
pub const WM_APP_SHELL_FLASH: u32 = WM_APP + 37;
/// v5: toggle the Control Center (`wParam` = 1 shows, 0 toggles).
pub const WM_APP_CONTROL_CENTER: u32 = WM_APP + 38;
/// v5: toggle the Today panel.
pub const WM_APP_TODAY: u32 = WM_APP + 39;
/// v5: open the launcher on its Apps page.
pub const WM_APP_APP_MENU: u32 = WM_APP + 40;
/// v5: Recycle Bin contents changed (`aether_system::recycle::RecycleWatch::start(hwnd, WM_APP_RECYCLE_CHANGED)`).
pub const WM_APP_RECYCLE_CHANGED: u32 = WM_APP + 41;
pub const WM_APP_DOCK_EVENT: u32 = WM_APP + 51;
/// Input waiting on the capture card.
pub const WM_APP_CARD: u32 = WM_APP + 60;
pub const WM_APP_WIN_S: u32 = WM_APP + 91;

// v5.1 seams (W0). Unused until their Wave 1/2 owners post or dispatch them.
/// A shell chord from the low-level hook; `wParam` = `ShellChord::to_wparam()`.
pub const WM_APP_CHORD: u32 = WM_APP + 70;
/// Show the OSD; `wParam` = `OsdMsg::pack()`.
pub const WM_APP_OSD: u32 = WM_APP + 71;
/// A tray UIA snapshot is ready (`TrayState`). `WM_APP_TRAY` is already the notify-icon callback,
/// so this id carries the spec's "WM_APP_TRAY" role under a non-colliding name.
pub const WM_APP_TRAY_STATE: u32 = WM_APP + 72;
/// Wi-Fi scan / connect result is ready.
pub const WM_APP_WIFI: u32 = WM_APP + 73;
/// Bluetooth device list or connect result is ready.
pub const WM_APP_BT: u32 = WM_APP + 74;
/// External volume change (`IAudioEndpointVolumeCallback` without our context GUID).
pub const WM_APP_VOLUME_EXT: u32 = WM_APP + 75;
// v6.0 shell messages.
/// Keep/Revert session tick or state change (`confirm`).
pub const WM_APP_CONFIRM: u32 = WM_APP + 80;
/// Shell guard event (taskbar re-hidden, host frozen/resumed, watchdog) from its thread.
pub const WM_APP_GUARD_EVENT: u32 = WM_APP + 81;
/// Window styler/tiler event from the `aether-wm` thread.
#[allow(dead_code)]
pub const WM_APP_WM_EVENT: u32 = WM_APP + 82;
/// A wallpaper was read for the glass surfaces (`glass`); `wParam` = the request it answers.
pub const WM_APP_GLASS: u32 = WM_APP + 83;
/// `COPYDATASTRUCT::dwData` tag of a `--preset` / `--restore-windows` IPC request sent with
/// `WM_COPYDATA` to the running bar ("AEP1"). A tag, not a message id.
pub const WM_APP_PRESET_IPC: usize = 0x4145_5031;
/// Private Dock window messages.
/// Dock AppBar callback (`ABN_POSCHANGED`, `ABN_FULLSCREENAPP`).
pub const WM_DOCK_APPBAR: u32 = WM_APP + 0x3B0;
/// Win is held (`wParam` 1) or let go (0): the Dock shows which app each of Win+1..9 opens.
pub const WM_APP_DOCK_HINTS: u32 = WM_APP + 0x3B4;
/// Worker window enumeration ready.
pub const WM_DOCK_WINDOWS: u32 = WM_APP + 0x3B1;
/// Recycle Bin item count ready (`wParam` = items).
pub const WM_DOCK_RECYCLE: u32 = WM_APP + 0x3B2;
/// The apps playing sound changed (`dock::activity`).
pub const WM_DOCK_AUDIO: u32 = WM_APP + 0x3B3;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_ids_are_unique_and_private() {
        let ids = [
            WM_APP_TRAY, WM_APP_APPBAR, WM_APP_METRICS, WM_APP_SHOTS, WM_APP_GAME, WM_APP_ENGINE, WM_APP_POMODORO,
            WM_APP_TASK_DONE, WM_APP_REDRAW, WM_APP_DISMISS, WM_APP_AI, WM_APP_NET,
            WM_APP_FILES, WM_APP_AUDIO, WM_APP_SEARCH, WM_APP_LAUNCHED, WM_APP_WIN_START, WM_APP_DOCK,
            WM_APP_CLIPBOARD, WM_APP_GAMES, WM_APP_SETTINGS, WM_APP_TRAY_MENU,
            WM_APP_HUB_MENU, WM_APP_DOCK_MENU, WM_APP_DOCK_ICONS, WM_APP_DOCK_REVEAL, WM_APP_LAUNCHER_MENU,
            WM_APP_SETTINGS_MENU, WM_APP_LAUNCHER_ICONS, WM_APP_CAPTURE, WM_APP_DOCK_DROP, WM_APP_SHELL_FLASH,
            WM_APP_CONTROL_CENTER, WM_APP_TODAY, WM_APP_APP_MENU, WM_APP_DOCK_EVENT, WM_APP_CARD, WM_APP_WIN_S,
            WM_APP_RECYCLE_CHANGED, WM_AETHER_FRAME, WM_DOCK_APPBAR, WM_DOCK_WINDOWS, WM_DOCK_RECYCLE, WM_DOCK_AUDIO, WM_APP_DOCK_HINTS,
            WM_APP_CHORD, WM_APP_OSD, WM_APP_TRAY_STATE, WM_APP_WIFI, WM_APP_BT, WM_APP_VOLUME_EXT,
            WM_APP_CONFIRM, WM_APP_GUARD_EVENT, WM_APP_WM_EVENT, WM_APP_GLASS,
        ];
        let mut sorted = ids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len());
        assert!(ids.iter().all(|&m| (WM_APP..0xC000).contains(&m)));
    }
}
