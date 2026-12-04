//! System Media Transport Controls for the video window (W1B).
//!
//! `ISystemMediaTransportControlsInterop::GetForWindow` binds SMTC to our HWND, so media keys, the
//! Windows media flyout and AetherShell's bar media module see Aether Video like any player. The
//! button handler runs on a WinRT thread and only `PostMessageW`s the window (`wParam` =
//! [`MediaButton::wparam`]); the window drives the player. Everything degrades to a no-op when
//! SMTC is unavailable (headless sessions, tests, a null window).

use windows::core::HSTRING;
use windows::Foundation::TypedEventHandler;
use windows::Media::{
    MediaPlaybackStatus, MediaPlaybackType, SystemMediaTransportControls, SystemMediaTransportControlsButton,
    SystemMediaTransportControlsButtonPressedEventArgs,
};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::WinRT::ISystemMediaTransportControlsInterop;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::player::PlayerState;

/// A transport button the window reacts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaButton {
    Play,
    Pause,
    Stop,
    Next,
    Previous,
}

impl MediaButton {
    pub const ALL: [MediaButton; 5] = [Self::Play, Self::Pause, Self::Stop, Self::Next, Self::Previous];

    /// `wParam` of the posted message.
    pub const fn wparam(self) -> usize {
        match self {
            Self::Play => 1,
            Self::Pause => 2,
            Self::Stop => 3,
            Self::Next => 4,
            Self::Previous => 5,
        }
    }

    pub fn from_wparam(wp: usize) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.wparam() == wp)
    }

    /// The SMTC buttons we enable; the rest (record, rewind, channel) are ignored.
    pub fn from_smtc(b: SystemMediaTransportControlsButton) -> Option<Self> {
        Some(match b {
            SystemMediaTransportControlsButton::Play => Self::Play,
            SystemMediaTransportControlsButton::Pause => Self::Pause,
            SystemMediaTransportControlsButton::Stop => Self::Stop,
            SystemMediaTransportControlsButton::Next => Self::Next,
            SystemMediaTransportControlsButton::Previous => Self::Previous,
            _ => return None,
        })
    }
}

/// SMTC playback status for a player state.
pub fn status_of(state: PlayerState) -> MediaPlaybackStatus {
    match state {
        PlayerState::Playing => MediaPlaybackStatus::Playing,
        PlayerState::Paused => MediaPlaybackStatus::Paused,
        PlayerState::Ended => MediaPlaybackStatus::Stopped,
    }
}

/// SMTC bound to one window; unregisters its handler and disables itself on drop.
pub struct Smtc {
    controls: SystemMediaTransportControls,
    token: i64,
    last: Option<(PlayerState, bool, bool)>,
}

impl Smtc {
    /// Binds SMTC to `hwnd`; button presses post `msg` with [`MediaButton::wparam`]. `None` when
    /// SMTC is unavailable.
    pub fn attach(hwnd: HWND, msg: u32) -> Option<Self> {
        if hwnd.is_invalid() {
            return None;
        }
        let interop = windows_core::factory::<SystemMediaTransportControls, ISystemMediaTransportControlsInterop>().ok()?;
        // SAFETY: `hwnd` is a live top-level window of this process.
        let controls: SystemMediaTransportControls = unsafe { interop.GetForWindow(hwnd) }.ok()?;
        let raw = hwnd.0 as isize;
        let handler = TypedEventHandler::<SystemMediaTransportControls, SystemMediaTransportControlsButtonPressedEventArgs>::new(move |_, args| {
            if let Some(b) = args.as_ref().and_then(|a| a.Button().ok()).and_then(MediaButton::from_smtc) {
                // SAFETY: posting to our window; a destroyed window only fails the post.
                unsafe {
                    let _ = PostMessageW(Some(HWND(raw as *mut _)), msg, WPARAM(b.wparam()), LPARAM(0));
                }
            }
            Ok(())
        });
        let token = controls.ButtonPressed(&handler).ok()?;
        let _ = controls.SetIsEnabled(true);
        let _ = controls.SetIsPlayEnabled(true);
        let _ = controls.SetIsPauseEnabled(true);
        let _ = controls.SetIsStopEnabled(true);
        let _ = controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        Some(Self { controls, token, last: None })
    }

    /// Title (file name) and subtitle (folder or codec) in the media flyout.
    pub fn set_metadata(&self, title: &str, subtitle: &str) {
        let Ok(u) = self.controls.DisplayUpdater() else { return };
        let _ = u.SetType(MediaPlaybackType::Video);
        if let Ok(p) = u.VideoProperties() {
            let _ = p.SetTitle(&HSTRING::from(title));
            let _ = p.SetSubtitle(&HSTRING::from(subtitle));
        }
        let _ = u.Update();
    }

    /// Playback status and the previous / next buttons (only on change).
    pub fn set_state(&mut self, state: PlayerState, has_prev: bool, has_next: bool) {
        let key = (state, has_prev, has_next);
        if self.last == Some(key) {
            return;
        }
        self.last = Some(key);
        let _ = self.controls.SetPlaybackStatus(status_of(state));
        let _ = self.controls.SetIsPreviousEnabled(has_prev);
        let _ = self.controls.SetIsNextEnabled(has_next);
    }

}

impl Drop for Smtc {
    fn drop(&mut self) {
        let _ = self.controls.RemoveButtonPressed(self.token);
        let _ = self.controls.SetPlaybackStatus(MediaPlaybackStatus::Closed);
        let _ = self.controls.SetIsEnabled(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_round_trip_through_wparam() {
        for b in MediaButton::ALL {
            assert_eq!(MediaButton::from_wparam(b.wparam()), Some(b));
        }
        assert_eq!(MediaButton::from_wparam(0), None);
        assert_eq!(MediaButton::from_wparam(99), None);
        assert_eq!(MediaButton::from_smtc(SystemMediaTransportControlsButton::Next), Some(MediaButton::Next));
        assert_eq!(MediaButton::from_smtc(SystemMediaTransportControlsButton::Record), None);
        assert_eq!(status_of(PlayerState::Playing), MediaPlaybackStatus::Playing);
        assert_eq!(status_of(PlayerState::Paused), MediaPlaybackStatus::Paused);
        assert_eq!(status_of(PlayerState::Ended), MediaPlaybackStatus::Stopped);
    }

    #[test]
    fn unavailable_smtc_is_a_no_op() {
        assert!(Smtc::attach(HWND::default(), 0x8001).is_none(), "a null window never binds");
    }
}
