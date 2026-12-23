//! Hardware and per-app Core Audio mixer controller for AetherShell.
//!
//! Every volume / mute write passes [`AETHER_AUDIO_CONTEXT`] as its event context, so
//! [`VolumeWatcher`] (and the OSD) can ignore AetherShell's own changes.

mod labels;
mod media;
mod policy;
mod sessions;
pub mod smtc;
pub mod watch;
mod win;

use aether_types::{AudioDeviceItem, AudioFlow, AudioMixerSnapshot, AudioSnapshot};
use labels::{normalize_device_name, pct_to_scalar, sanitize_peak, scalar_to_pct, step_pct};
use windows::core::{Interface, HSTRING};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::{IAudioEndpointVolume, IAudioMeterInformation};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, EDataFlow, IMMDevice, IMMDeviceEnumerator, IMMEndpoint,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{CLSCTX_ALL, STGM_READ};

pub use media::{media_next, media_play_pause, media_prev};
pub use watch::{VolumeWatcher, AETHER_AUDIO_CONTEXT};

const NO_DEVICE: &str = "No audio device";

/// One app's sound session, as far as a taskbar cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSound {
    pub id: String,
    pub pid: u32,
    /// Program file name, e.g. `player.exe`.
    pub exe: String,
    pub muted: bool,
    pub volume_pct: u8,
}

/// Stateless Core Audio mixer; every call opens fresh COM interfaces, so it can
/// be used from any thread (STA or MTA).
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioMixer;

impl AudioMixer {
    pub fn new() -> Self {
        Self
    }

    /// Reads all active endpoints plus the sessions on the default playback
    /// device. Unreadable parts are left empty.
    pub fn snapshot(&self) -> AudioMixerSnapshot {
        win::with_enumerator(|en| {
            let outputs = list_devices(en, AudioFlow::Render);
            let inputs = list_devices(en, AudioFlow::Capture);
            let sessions = default_device(en, AudioFlow::Render)
                .and_then(|dev| sessions::list(&dev))
                .unwrap_or_default();
            Ok(AudioMixerSnapshot {
                default_output: default_summary(&outputs),
                default_input: default_summary(&inputs),
                outputs,
                inputs,
                sessions,
            })
        })
        .unwrap_or_else(|_| AudioMixerSnapshot {
            default_output: default_summary(&[]),
            default_input: default_summary(&[]),
            ..Default::default()
        })
    }

    /// Sets endpoint volume. An empty `device_id` addresses the default device for `flow`.
    pub fn set_device_volume(&self, device_id: &str, flow: AudioFlow, pct: u8) -> Result<(), String> {
        win::with_enumerator(|en| {
            let vol = endpoint_volume(&resolve_device(en, device_id, flow)?)?;
            write_volume(&vol, pct)
        })
    }

    /// Toggles endpoint mute and returns the new state. An empty `device_id`
    /// addresses the default device for `flow`.
    pub fn toggle_device_mute(&self, device_id: &str, flow: AudioFlow) -> Result<bool, String> {
        win::with_enumerator(|en| {
            let vol = endpoint_volume(&resolve_device(en, device_id, flow)?)?;
            // SAFETY: live interface on a COM-initialised thread.
            unsafe {
                let muted = !vol.GetMute().map_err(|e| format!("GetMute: {e}"))?.as_bool();
                vol.SetMute(muted, &AETHER_AUDIO_CONTEXT).map_err(|e| format!("SetMute: {e}"))?;
                Ok(muted)
            }
        })
    }

    /// Adjusts the default playback volume by `delta` points; returns the new percentage.
    pub fn step_master_volume(&self, delta: i8) -> Result<u8, String> {
        win::with_enumerator(|en| {
            let vol = endpoint_volume(&default_device(en, AudioFlow::Render)?)?;
            // SAFETY: live interface on a COM-initialised thread.
            let cur = unsafe { vol.GetMasterVolumeLevelScalar() }
                .map_err(|e| format!("GetMasterVolumeLevelScalar: {e}"))?;
            let next = step_pct(scalar_to_pct(cur), delta);
            write_volume(&vol, next)?;
            Ok(next)
        })
    }

    /// Toggles mute on the default playback device; returns the new state.
    pub fn toggle_master_mute(&self) -> Result<bool, String> {
        self.toggle_device_mute("", AudioFlow::Render)
    }

    /// Makes an active endpoint of `flow` (output or input) the default for the console,
    /// multimedia and communications roles. Refuses an id of the other flow.
    pub fn set_default_device_for(&self, device_id: &str, flow: AudioFlow) -> Result<(), String> {
        if device_id.is_empty() {
            return Err("audio device id is empty".into());
        }
        win::with_enumerator(|en| {
            let dev = resolve_device(en, device_id, flow)?;
            // SAFETY: live interface on a COM-initialised thread.
            let state = unsafe { dev.GetState() }.map_err(|e| format!("GetState: {e}"))?;
            if state != DEVICE_STATE_ACTIVE {
                return Err(format!("audio device is not active: {device_id}"));
            }
            policy::set_default_roles(device_id, &policy::ROLES)
        })
    }

    /// Makes an active input endpoint the default (Control Center input picker).
    pub fn set_default_input(&self, device_id: &str) -> Result<(), String> {
        self.set_default_device_for(device_id, AudioFlow::Capture)
    }

    /// Makes an active endpoint (output or input) the default for the console, multimedia and
    /// communications roles.
    pub fn set_default_device(&self, device_id: &str) -> Result<(), String> {
        win::with_enumerator(|en| {
            let dev = device_by_id(en, device_id)?;
            // SAFETY: live interface on a COM-initialised thread.
            let state = unsafe { dev.GetState() }.map_err(|e| format!("GetState: {e}"))?;
            if state != DEVICE_STATE_ACTIVE {
                return Err(format!("audio device is not active: {device_id}"));
            }
            policy::set_default_roles(device_id, &policy::ROLES)
        })
    }

    /// Apps with an open sound stream on the default playback device, plus muted ones.
    pub fn playing(&self) -> Result<Vec<AppSound>, String> {
        win::with_enumerator(|en| sessions::playing(&default_device(en, AudioFlow::Render)?))
    }

    /// Sets a session's volume, matched by exact id, else by `pid` / `pid:idx`.
    pub fn set_session_volume(&self, session_id: &str, pct: u8) -> Result<(), String> {
        win::with_enumerator(|en| {
            sessions::set_volume(&default_device(en, AudioFlow::Render)?, session_id, pct)
        })
    }

    /// Toggles a session's mute (same matching as [`Self::set_session_volume`]);
    /// returns the new state.
    pub fn toggle_session_mute(&self, session_id: &str) -> Result<bool, String> {
        win::with_enumerator(|en| {
            sessions::toggle_mute(&default_device(en, AudioFlow::Render)?, session_id)
        })
    }
}

fn data_flow(flow: AudioFlow) -> EDataFlow {
    match flow {
        AudioFlow::Render => eRender,
        AudioFlow::Capture => eCapture,
    }
}

fn default_device(en: &IMMDeviceEnumerator, flow: AudioFlow) -> Result<IMMDevice, String> {
    // SAFETY: live interface on a COM-initialised thread.
    unsafe { en.GetDefaultAudioEndpoint(data_flow(flow), eConsole) }
        .map_err(|e| format!("no default {flow:?} endpoint: {e}"))
}

fn device_by_id(en: &IMMDeviceEnumerator, id: &str) -> Result<IMMDevice, String> {
    // SAFETY: the HSTRING outlives the call and is NUL-terminated.
    unsafe { en.GetDevice(&HSTRING::from(id)) }
        .map_err(|e| format!("audio device not found ({id}): {e}"))
}

fn resolve_device(en: &IMMDeviceEnumerator, id: &str, flow: AudioFlow) -> Result<IMMDevice, String> {
    if id.is_empty() {
        return default_device(en, flow);
    }
    let dev = device_by_id(en, id)?;
    // SAFETY: live interface on a COM-initialised thread.
    let actual = unsafe { dev.cast::<IMMEndpoint>().and_then(|e| e.GetDataFlow()) }
        .map_err(|e| format!("GetDataFlow: {e}"))?;
    if actual != data_flow(flow) {
        return Err(format!("audio device is not a {flow:?} endpoint: {id}"));
    }
    Ok(dev)
}

fn endpoint_volume(dev: &IMMDevice) -> Result<IAudioEndpointVolume, String> {
    // SAFETY: live interface on a COM-initialised thread.
    unsafe { dev.Activate(CLSCTX_ALL, None) }.map_err(|e| format!("IAudioEndpointVolume: {e}"))
}

fn write_volume(vol: &IAudioEndpointVolume, pct: u8) -> Result<(), String> {
    // SAFETY: live interface; the context GUID is a static.
    unsafe { vol.SetMasterVolumeLevelScalar(pct_to_scalar(pct), &AETHER_AUDIO_CONTEXT) }
        .map_err(|e| format!("SetMasterVolumeLevelScalar: {e}"))
}

fn device_id(dev: &IMMDevice) -> Option<String> {
    // SAFETY: GetId returns a CoTaskMem string that take_pwstr frees.
    unsafe { dev.GetId().ok().and_then(|p| win::take_pwstr(p)) }
}

fn friendly_name(dev: &IMMDevice) -> Option<String> {
    // SAFETY: the PROPVARIANT clears itself on drop; the string is freed by take_pwstr.
    unsafe {
        let store = dev.OpenPropertyStore(STGM_READ).ok()?;
        let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        win::take_pwstr(PropVariantToStringAlloc(&value).ok()?)
    }
}

fn list_devices(en: &IMMDeviceEnumerator, flow: AudioFlow) -> Vec<AudioDeviceItem> {
    let default_id = default_device(en, flow).ok().and_then(|d| device_id(&d));
    // SAFETY: live interfaces on a COM-initialised thread.
    unsafe {
        let Ok(devices) = en.EnumAudioEndpoints(data_flow(flow), DEVICE_STATE_ACTIVE) else {
            return Vec::new();
        };
        let mut items: Vec<_> = (0..devices.GetCount().unwrap_or(0))
            .filter_map(|i| read_device(&devices.Item(i).ok()?, flow, default_id.as_deref()))
            .collect();
        labels::sort_devices(&mut items);
        items
    }
}

fn read_device(dev: &IMMDevice, flow: AudioFlow, default_id: Option<&str>) -> Option<AudioDeviceItem> {
    let id = device_id(dev)?;
    // SAFETY: live interfaces on a COM-initialised thread.
    let (volume_pct, muted, peak) = unsafe {
        let vol = endpoint_volume(dev).ok();
        let meter = dev.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).ok();
        (
            vol.as_ref()
                .and_then(|v| v.GetMasterVolumeLevelScalar().ok())
                .map_or(0, scalar_to_pct),
            vol.as_ref().and_then(|v| v.GetMute().ok()).is_some_and(|m| m.as_bool()),
            meter.and_then(|m| m.GetPeakValue().ok()).map_or(0.0, sanitize_peak),
        )
    };
    Some(AudioDeviceItem {
        name: normalize_device_name(&friendly_name(dev).unwrap_or_default(), flow),
        is_default: default_id == Some(id.as_str()),
        id,
        flow,
        volume_pct,
        muted,
        peak,
    })
}

fn default_summary(devices: &[AudioDeviceItem]) -> AudioSnapshot {
    devices.iter().find(|d| d.is_default).map_or_else(
        || AudioSnapshot { device_name: NO_DEVICE.into(), ..Default::default() },
        |d| AudioSnapshot {
            volume_pct: d.volume_pct,
            muted: d.muted,
            device_name: d.name.clone(),
        },
    )
}

#[cfg(test)]
mod tests;
