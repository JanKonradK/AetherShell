//! Core Audio master volume, media keys and keyboard layout (no hooks).

use aether_types::AudioSnapshot;
use std::ffi::c_void;
use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Foundation::{LPARAM, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, PostMessageW, WM_INPUTLANGCHANGEREQUEST,
};

/// RAII COM initialisation guard. Only uninitialises if this call initialised.
struct ComGuard {
    owned: bool,
}

impl ComGuard {
    fn new() -> Result<Self, String> {
        // SAFETY: plain COM init on the current thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            // S_OK or S_FALSE: both must be balanced by CoUninitialize.
            Ok(Self { owned: true })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread already MTA: COM is usable, but we must not uninit.
            Ok(Self { owned: false })
        } else {
            Err(format!("CoInitializeEx failed: {hr:?}"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balanced with successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }
}

fn endpoint() -> Result<(ComGuard, IAudioEndpointVolume), String> {
    let guard = ComGuard::new()?;
    // SAFETY: COM initialised by guard; interfaces are ref-counted wrappers.
    let vol = unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
        let dev = en
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("no default render endpoint: {e}"))?;
        activate_endpoint_volume(&dev)?
    };
    // `with_endpoint` drops `vol` explicitly before the guard uninitialises COM.
    Ok((guard, vol))
}

/// Calls `IMMDevice::Activate` (vtable slot 3) directly. The typed wrapper is
/// gated behind the `Win32_System_Variant` feature, which this crate does not enable.
unsafe fn activate_endpoint_volume(dev: &IMMDevice) -> Result<IAudioEndpointVolume, String> {
    type ActivateFn = unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        CLSCTX,
        *const c_void,
        *mut *mut c_void,
    ) -> HRESULT;
    let raw = dev.as_raw();
    let vtbl = *(raw as *const *const usize);
    let f: ActivateFn = std::mem::transmute(*vtbl.add(3));
    let mut out: *mut c_void = std::ptr::null_mut();
    f(raw, &IAudioEndpointVolume::IID, CLSCTX_ALL, std::ptr::null(), &mut out)
        .ok()
        .map_err(|e| format!("IMMDevice::Activate(IAudioEndpointVolume): {e}"))?;
    if out.is_null() {
        return Err("IMMDevice::Activate returned null".into());
    }
    Ok(IAudioEndpointVolume::from_raw(out))
}

fn with_endpoint<T>(f: impl FnOnce(&IAudioEndpointVolume) -> Result<T, String>) -> Result<T, String> {
    let (guard, vol) = endpoint()?;
    let r = f(&vol);
    drop(vol);
    drop(guard);
    r
}

pub fn get_audio() -> AudioSnapshot {
    with_endpoint(|v| unsafe {
        let level = v.GetMasterVolumeLevelScalar().map_err(|e| e.to_string())?;
        let muted = v.GetMute().map_err(|e| e.to_string())?.as_bool();
        Ok(AudioSnapshot {
            volume_pct: (level * 100.0).round().clamp(0.0, 100.0) as u8,
            muted,
            device_name: "Default Output".to_string(),
        })
    })
    .unwrap_or_else(|_| AudioSnapshot {
        volume_pct: 0,
        muted: false,
        device_name: "No audio device".to_string(),
    })
}

pub fn set_volume(pct: u8) -> Result<(), String> {
    let level = pct.min(100) as f32 / 100.0;
    with_endpoint(|v| unsafe {
        v.SetMasterVolumeLevelScalar(level, std::ptr::null())
            .map_err(|e| format!("SetMasterVolumeLevelScalar: {e}"))
    })
}

/// Toggles mute; returns the new muted state.
pub fn toggle_mute() -> Result<bool, String> {
    with_endpoint(|v| unsafe {
        let now = v.GetMute().map_err(|e| format!("GetMute: {e}"))?.as_bool();
        v.SetMute(!now, std::ptr::null())
            .map_err(|e| format!("SetMute: {e}"))?;
        Ok(!now)
    })
}

fn key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn tap(vk: VIRTUAL_KEY) {
    let inputs = [key_input(vk, KEYBD_EVENT_FLAGS(0)), key_input(vk, KEYEVENTF_KEYUP)];
    // SAFETY: valid INPUT array and size.
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

pub fn media_play_pause() {
    tap(VK_MEDIA_PLAY_PAUSE);
}
pub fn media_next() {
    tap(VK_MEDIA_NEXT_TRACK);
}
pub fn media_prev() {
    tap(VK_MEDIA_PREV_TRACK);
}

/// Maps a LANGID to a short layout label.
pub(crate) fn langid_label(langid: u16) -> String {
    let s = match langid {
        0x0409 => "US",
        0x0809 => "UK",
        0x1009 | 0x0C0C => "CA",
        0x0415 => "PL",
        0x0407 | 0x0807 | 0x0C07 => "DE",
        0x040C | 0x080C => "FR",
        0x0410 => "IT",
        0x040A | 0x0C0A => "ES",
        0x0416 => "BR",
        0x0816 => "PT",
        0x0419 => "RU",
        0x0422 => "UA",
        0x0405 => "CZ",
        0x041B => "SK",
        0x040E => "HU",
        0x0413 => "NL",
        0x041D => "SE",
        0x0414 => "NO",
        0x0406 => "DK",
        0x040B => "FI",
        0x0411 => "JP",
        0x0412 => "KR",
        0x0804 => "CN",
        0x0404 => "TW",
        0x041F => "TR",
        0x0408 => "GR",
        _ => {
            return match langid & 0x3FF {
                0x09 => "EN".into(),
                0x07 => "DE".into(),
                0x0C => "FR".into(),
                0x0A => "ES".into(),
                _ => format!("{langid:04X}"),
            }
        }
    };
    s.to_string()
}

pub fn get_keyboard_layout() -> String {
    // SAFETY: read-only queries on the foreground window's thread.
    let langid = unsafe {
        let hwnd = GetForegroundWindow();
        let tid = if hwnd.is_invalid() { 0 } else { GetWindowThreadProcessId(hwnd, None) };
        let hkl = GetKeyboardLayout(tid);
        (hkl.0 as usize & 0xFFFF) as u16
    };
    langid_label(langid)
}

/// Asks the foreground window to switch to the next installed input language.
pub fn cycle_keyboard_layout() {
    const HKL_NEXT: isize = 1;
    // SAFETY: posting a standard message to a valid top-level window.
    unsafe {
        let hwnd = GetForegroundWindow();
        if !hwnd.is_invalid() {
            let _ = PostMessageW(Some(hwnd), WM_INPUTLANGCHANGEREQUEST, WPARAM(0), LPARAM(HKL_NEXT));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_labels() {
        assert_eq!(langid_label(0x0409), "US");
        assert_eq!(langid_label(0x0415), "PL");
        assert_eq!(langid_label(0x0407), "DE");
        assert_eq!(langid_label(0x1C09), "EN");
    }
}
