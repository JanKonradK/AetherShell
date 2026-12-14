//! Core Audio master volume, media keys and keyboard layout (no hooks).

use aether_types::AudioSnapshot;
use std::ffi::c_void;
use windows::core::{Interface, GUID, HRESULT};
use windows::Win32::Foundation::{HWND, LPARAM, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WPARAM};
use windows::Win32::Globalization::{GetLocaleInfoW, LOCALE_SLOCALIZEDDISPLAYNAME};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    COINIT_MULTITHREADED,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ActivateKeyboardLayout, GetKeyboardLayout, GetKeyboardLayoutList, SendInput, HKL,
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KLF_SETFORPROCESS, VIRTUAL_KEY,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, IsWindow, PostMessageW, WM_INPUTLANGCHANGEREQUEST,
};

/// Event context tagged on every volume/mute write, so the volume watcher (and the OSD) can tell
/// AetherShell's own changes from external ones. Must equal `aether_audio::AETHER_AUDIO_CONTEXT`
/// (this crate does not depend on `aether-audio`).
pub const AETHER_AUDIO_CONTEXT: GUID = GUID::from_u128(AETHER_AUDIO_CONTEXT_U128);
/// Raw value of [`AETHER_AUDIO_CONTEXT`].
pub const AETHER_AUDIO_CONTEXT_U128: u128 = 0x5a3e7c41_9b2d_4f86_a1c7_3e9d52b80f14;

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

thread_local! {
    /// Per-thread enumerator, created once on threads that already run COM (the shell's worker
    /// threads), so polling `get_audio` never allocates a new `MMDeviceEnumerator`. Never dropped:
    /// a thread-exit destructor would run COM under the loader lock, so the reference is left to
    /// the OS at thread exit.
    static ENUMERATOR: std::mem::ManuallyDrop<std::cell::RefCell<Option<IMMDeviceEnumerator>>> =
        const { std::mem::ManuallyDrop::new(std::cell::RefCell::new(None)) };
}

/// Takes one apartment reference (kept for the thread's lifetime) when this thread already has
/// COM; a fresh thread is left untouched (`false`), so its apartment model stays the caller's choice.
fn pin_existing_apartment() -> bool {
    // SAFETY: plain COM init calls; the probe init on a fresh thread is balanced immediately.
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if hr == S_FALSE {
            return true;
        }
        if hr == S_OK {
            CoUninitialize();
            return false;
        }
        hr == RPC_E_CHANGED_MODE && CoInitializeEx(None, COINIT_MULTITHREADED).is_ok()
    }
}

/// The cached enumerator for this thread, if the thread runs COM.
fn cached_enumerator() -> Option<IMMDeviceEnumerator> {
    ENUMERATOR.with(|cell| {
        if let Some(en) = cell.borrow().as_ref() {
            return Some(en.clone());
        }
        if !pin_existing_apartment() {
            return None;
        }
        // SAFETY: COM is initialised on this thread (pinned above).
        let en: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
        *cell.borrow_mut() = Some(en.clone());
        Some(en)
    })
}

fn default_volume(en: &IMMDeviceEnumerator) -> Result<IAudioEndpointVolume, String> {
    // SAFETY: COM is initialised on this thread; interfaces are ref-counted wrappers.
    unsafe {
        let dev = en
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("no default render endpoint: {e}"))?;
        activate_endpoint_volume(&dev)
    }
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
    if let Some(en) = cached_enumerator() {
        return f(&default_volume(&en)?);
    }
    // Fresh thread without COM: initialise for this call only (balanced by the guard).
    let guard = ComGuard::new()?;
    // SAFETY: COM initialised by `guard`.
    let en: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|e| format!("MMDeviceEnumerator: {e}"))?;
    let vol = default_volume(&en)?;
    let r = f(&vol);
    // Interfaces are released before the guard uninitialises COM.
    drop(vol);
    drop(en);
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
        v.SetMasterVolumeLevelScalar(level, &AETHER_AUDIO_CONTEXT)
            .map_err(|e| format!("SetMasterVolumeLevelScalar: {e}"))
    })
}

/// Toggles mute; returns the new muted state.
pub fn toggle_mute() -> Result<bool, String> {
    with_endpoint(|v| unsafe {
        let now = v.GetMute().map_err(|e| format!("GetMute: {e}"))?.as_bool();
        v.SetMute(!now, &AETHER_AUDIO_CONTEXT)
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

/// One installed Windows keyboard input layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardLayoutInfo {
    /// Raw Win32 `HKL` handle value.
    pub hkl: isize,
    /// Compact 2-4 letter bar badge (e.g. `"US"`, `"PL"`, `"JP"`).
    pub short_label: String,
    /// Human-readable localized name (e.g. `"Polish (Poland)"`).
    pub display_name: String,
    /// Whether this layout is active on the target window/thread.
    pub active: bool,
}

/// Maps a LANGID to a readable English fallback name when `GetLocaleInfoW` is unavailable.
fn langid_fallback_name(langid: u16) -> String {
    match langid {
        0x0409 => "English (United States)".into(),
        0x0809 => "English (United Kingdom)".into(),
        0x1009 => "English (Canada)".into(),
        0x0C0C => "French (Canada)".into(),
        0x0415 => "Polish (Poland)".into(),
        0x0407 => "German (Germany)".into(),
        0x0807 => "German (Switzerland)".into(),
        0x0C07 => "German (Austria)".into(),
        0x040C => "French (France)".into(),
        0x080C => "French (Belgium)".into(),
        0x0410 => "Italian (Italy)".into(),
        0x040A | 0x0C0A => "Spanish (Spain)".into(),
        0x0416 => "Portuguese (Brazil)".into(),
        0x0816 => "Portuguese (Portugal)".into(),
        0x0419 => "Russian (Russia)".into(),
        0x0422 => "Ukrainian (Ukraine)".into(),
        0x0405 => "Czech (Czechia)".into(),
        0x041B => "Slovak (Slovakia)".into(),
        0x040E => "Hungarian (Hungary)".into(),
        0x0413 => "Dutch (Netherlands)".into(),
        0x041D => "Swedish (Sweden)".into(),
        0x0414 => "Norwegian (Norway)".into(),
        0x0406 => "Danish (Denmark)".into(),
        0x040B => "Finnish (Finland)".into(),
        0x0411 => "Japanese (Japan)".into(),
        0x0412 => "Korean (Korea)".into(),
        0x0804 => "Chinese (Simplified)".into(),
        0x0404 => "Chinese (Traditional)".into(),
        0x041F => "Turkish (Turkey)".into(),
        0x0408 => "Greek (Greece)".into(),
        _ => langid_label(langid),
    }
}

/// Localized display name for a Win32 `LANGID`.
pub(crate) fn langid_display_name(langid: u16) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: stack buffer of 128 UTF-16 code units; `GetLocaleInfoW` returns count including NUL.
    let n = unsafe { GetLocaleInfoW(u32::from(langid), LOCALE_SLOCALIZEDDISPLAYNAME, Some(&mut buf)) };
    if n > 1 {
        let len = (n as usize).saturating_sub(1).min(buf.len());
        let name = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        if !name.is_empty() {
            return name;
        }
    }
    langid_fallback_name(langid)
}

fn hkl_langid(hkl: isize) -> u16 {
    (hkl as usize & 0xFFFF) as u16
}

fn target_thread_id(target_hwnd: Option<isize>) -> u32 {
    // SAFETY: read-only window/thread lookup.
    unsafe {
        let hwnd = match target_hwnd {
            Some(raw) if raw != 0 => {
                let h = HWND(raw as *mut _);
                if IsWindow(Some(h)).as_bool() { h } else { GetForegroundWindow() }
            }
            _ => GetForegroundWindow(),
        };
        if hwnd.is_invalid() { 0 } else { GetWindowThreadProcessId(hwnd, None) }
    }
}

/// Active keyboard layout short badge for `target_hwnd` (or the foreground window when `None`).
pub fn get_keyboard_layout_for(target_hwnd: Option<isize>) -> String {
    // SAFETY: read-only query on the target window's thread.
    let hkl = unsafe { GetKeyboardLayout(target_thread_id(target_hwnd)) };
    langid_label(hkl_langid(hkl.0 as isize))
}

pub fn get_keyboard_layout() -> String {
    get_keyboard_layout_for(None)
}

/// Enumerates every installed Windows keyboard layout and marks the one active on `target_hwnd`.
pub fn list_keyboard_layouts(target_hwnd: Option<isize>) -> Vec<KeyboardLayoutInfo> {
    // SAFETY: read-only Win32 queries into stack/vec buffers.
    let (hkls, active_hkl) = unsafe {
        let count = GetKeyboardLayoutList(None);
        if count <= 0 {
            let active = GetKeyboardLayout(target_thread_id(target_hwnd)).0 as isize;
            return if active == 0 {
                Vec::new()
            } else {
                let langid = hkl_langid(active);
                vec![KeyboardLayoutInfo {
                    hkl: active,
                    short_label: langid_label(langid),
                    display_name: langid_display_name(langid),
                    active: true,
                }]
            };
        }
        let mut buf = vec![HKL::default(); count as usize];
        let written = GetKeyboardLayoutList(Some(&mut buf)).max(0) as usize;
        buf.truncate(written.min(buf.len()));
        let active = GetKeyboardLayout(target_thread_id(target_hwnd)).0 as isize;
        let list: Vec<isize> = buf.into_iter().map(|h| h.0 as isize).collect();
        (list, active)
    };
    let mut lang_counts = std::collections::HashMap::<u16, usize>::new();
    for &h in &hkls {
        *lang_counts.entry(hkl_langid(h)).or_insert(0) += 1;
    }
    let mut seen_lang = std::collections::HashMap::<u16, usize>::new();
    let mut out = Vec::with_capacity(hkls.len());
    for hkl in hkls {
        let langid = hkl_langid(hkl);
        let short_label = langid_label(langid);
        let mut display_name = langid_display_name(langid);
        if lang_counts.get(&langid).copied().unwrap_or(0) > 1 {
            let idx = seen_lang.entry(langid).or_insert(0);
            *idx += 1;
            let dev = ((hkl as usize >> 16) & 0xFFFF) as u16;
            if dev != 0 && dev != langid {
                display_name = format!("{display_name} ({dev:04X})");
            } else if *idx > 1 {
                display_name = format!("{display_name} #{idx}");
            }
        }
        out.push(KeyboardLayoutInfo { hkl, short_label, display_name, active: hkl == active_hkl });
    }
    // If active HKL matched only by low-word langid (e.g. IME variant), mark that entry active.
    if !out.iter().any(|x| x.active) {
        let active_lang = hkl_langid(active_hkl);
        if let Some(first) = out.iter_mut().find(|x| hkl_langid(x.hkl) == active_lang) {
            first.active = true;
        }
    }
    out
}

/// Switches `target_hwnd` (or the foreground window when `None`) to keyboard layout `hkl`.
pub fn set_keyboard_layout(hkl: isize, target_hwnd: Option<isize>) -> bool {
    if hkl == 0 {
        return false;
    }
    // SAFETY: standard Win32 input language change request to a valid top-level window plus
    // process-local layout activation for consistent UI thread reads.
    unsafe {
        let hwnd = match target_hwnd {
            Some(raw) if raw != 0 => {
                let h = HWND(raw as *mut _);
                if IsWindow(Some(h)).as_bool() { h } else { GetForegroundWindow() }
            }
            _ => GetForegroundWindow(),
        };
        let _ = ActivateKeyboardLayout(HKL(hkl as *mut _), KLF_SETFORPROCESS);
        if !hwnd.is_invalid() {
            return PostMessageW(Some(hwnd), WM_INPUTLANGCHANGEREQUEST, WPARAM(0), LPARAM(hkl)).is_ok();
        }
        true
    }
}

/// Cycles `target_hwnd` (or the foreground window) to the next installed keyboard layout and
/// returns the newly selected layout when more than one is installed.
pub fn cycle_keyboard_layout_for(target_hwnd: Option<isize>) -> Option<KeyboardLayoutInfo> {
    let layouts = list_keyboard_layouts(target_hwnd);
    if layouts.len() < 2 {
        return layouts.into_iter().next();
    }
    let cur = layouts.iter().position(|l| l.active).unwrap_or(0);
    let next = layouts[(cur + 1) % layouts.len()].clone();
    if set_keyboard_layout(next.hkl, target_hwnd) {
        Some(KeyboardLayoutInfo { active: true, ..next })
    } else {
        None
    }
}

/// Asks the foreground window to switch to the next installed input language.
pub fn cycle_keyboard_layout() {
    let _ = cycle_keyboard_layout_for(None);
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

    #[test]
    fn enumerator_is_cached_only_on_com_threads() {
        // Fresh thread: no cache, COM left uninitialised after the call.
        std::thread::spawn(|| {
            let _ = get_audio();
            assert!(ENUMERATOR.with(|c| c.borrow().is_none()));
        })
        .join()
        .unwrap();
        // MTA worker thread (like the shell's pollers): one enumerator, reused by every poll.
        std::thread::spawn(|| unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let _ = get_audio();
            let first = ENUMERATOR.with(|c| c.borrow().as_ref().map(|e| e.as_raw() as usize));
            assert!(first.is_some());
            let _ = get_audio();
            let again = ENUMERATOR.with(|c| c.borrow().as_ref().map(|e| e.as_raw() as usize));
            assert_eq!(first, again);
        })
        .join()
        .unwrap();
    }
}
