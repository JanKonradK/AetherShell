//! Per-application audio sessions on a render endpoint.

use crate::labels::{
    basename, exe_from_session_id, finalize_sessions, match_sessions, pct_to_scalar, sanitize_peak,
    scalar_to_pct, session_label, SYSTEM_SOUNDS,
};
use crate::win::take_pwstr;
use aether_types::AudioSessionItem;
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::{CloseHandle, S_OK};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, AudioSessionStateExpired, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
    ISimpleAudioVolume,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

struct Session {
    id: String,
    pid: u32,
    ctl: IAudioSessionControl2,
}

/// Enumerates non-expired sessions.
fn enumerate(dev: &IMMDevice) -> Result<Vec<Session>, String> {
    // SAFETY: live interfaces on a COM-initialised thread; strings are freed by take_pwstr.
    unsafe {
        let manager: IAudioSessionManager2 = dev
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("IAudioSessionManager2: {e}"))?;
        let list = manager
            .GetSessionEnumerator()
            .map_err(|e| format!("GetSessionEnumerator: {e}"))?;
        let count = list.GetCount().map_err(|e| format!("session GetCount: {e}"))?;
        Ok((0..count)
            .filter_map(|idx| {
                let ctl: IAudioSessionControl2 = list.GetSession(idx).ok()?.cast().ok()?;
                if ctl.GetState().ok()? == AudioSessionStateExpired {
                    return None;
                }
                // S_OK: system sounds, S_FALSE: ordinary session.
                let pid = if ctl.IsSystemSoundsSession() == S_OK {
                    0
                } else {
                    ctl.GetProcessId().unwrap_or(0)
                };
                let id = ctl
                    .GetSessionInstanceIdentifier()
                    .ok()
                    .and_then(|p| take_pwstr(p))
                    .unwrap_or_else(|| format!("{pid}:{idx}"));
                Some(Session { id, pid, ctl })
            })
            .collect())
    }
}

pub(crate) fn list(dev: &IMMDevice) -> Result<Vec<AudioSessionItem>, String> {
    Ok(finalize_sessions(enumerate(dev)?.into_iter().map(read).collect()))
}

/// Active or muted app sessions; system sounds are left out.
pub(crate) fn playing(dev: &IMMDevice) -> Result<Vec<crate::AppSound>, String> {
    Ok(enumerate(dev)?
        .into_iter()
        .filter(|s| s.pid != 0)
        .filter_map(|s| {
            // SAFETY: live interfaces on a COM-initialised thread.
            let (active, muted, pct) = unsafe {
                let vol = s.ctl.cast::<ISimpleAudioVolume>().ok()?;
                let active = s.ctl.GetState().is_ok_and(|st| st == AudioSessionStateActive);
                (active, vol.GetMute().is_ok_and(|m| m.as_bool()), vol.GetMasterVolume().map_or(0, scalar_to_pct))
            };
            if !active && !muted {
                return None;
            }
            let exe = process_exe(s.pid).or_else(|| exe_from_session_id(&s.id))?;
            Some(crate::AppSound { id: s.id, pid: s.pid, exe, muted, volume_pct: pct })
        })
        .collect())
}

fn read(s: Session) -> AudioSessionItem {
    let process_name = if s.pid == 0 {
        SYSTEM_SOUNDS.to_string()
    } else {
        process_exe(s.pid)
            .or_else(|| exe_from_session_id(&s.id))
            .unwrap_or_else(|| format!("PID {}", s.pid))
    };
    // SAFETY: live interfaces on a COM-initialised thread; strings are freed by take_pwstr.
    let (raw_name, volume_pct, muted, peak) = unsafe {
        let vol = s.ctl.cast::<ISimpleAudioVolume>().ok();
        let meter = s.ctl.cast::<IAudioMeterInformation>().ok();
        (
            s.ctl.GetDisplayName().ok().and_then(|p| take_pwstr(p)).unwrap_or_default(),
            vol.as_ref().and_then(|v| v.GetMasterVolume().ok()).map_or(0, scalar_to_pct),
            vol.as_ref().and_then(|v| v.GetMute().ok()).is_some_and(|m| m.as_bool()),
            meter.and_then(|m| m.GetPeakValue().ok()).map_or(0.0, sanitize_peak),
        )
    };
    AudioSessionItem {
        display_name: session_label(&raw_name, &process_name),
        id: s.id,
        pid: s.pid,
        process_name,
        volume_pct,
        muted,
        peak,
    }
}

fn process_exe(pid: u32) -> Option<String> {
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer is `len` wide chars; the handle is closed exactly once.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let res = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(handle);
        res.ok()?;
    }
    basename(&String::from_utf16_lossy(buf.get(..len as usize)?))
}

/// Volume controls of every session addressed by `session_id`; never empty.
fn targets(dev: &IMMDevice, session_id: &str) -> Result<Vec<ISimpleAudioVolume>, String> {
    let sessions = enumerate(dev)?;
    let keys: Vec<_> = sessions.iter().map(|s| (s.id.as_str(), s.pid)).collect();
    let hits = match_sessions(&keys, session_id);
    if hits.is_empty() {
        return Err(format!("audio session not found: {session_id}"));
    }
    hits.into_iter()
        .map(|i| sessions[i].ctl.cast().map_err(|e| format!("ISimpleAudioVolume: {e}")))
        .collect()
}

pub(crate) fn set_volume(dev: &IMMDevice, session_id: &str, pct: u8) -> Result<(), String> {
    for vol in targets(dev, session_id)? {
        // SAFETY: live interface; a null event context is allowed.
        unsafe { vol.SetMasterVolume(pct_to_scalar(pct), &crate::AETHER_AUDIO_CONTEXT) }
            .map_err(|e| format!("SetMasterVolume: {e}"))?;
    }
    Ok(())
}

pub(crate) fn toggle_mute(dev: &IMMDevice, session_id: &str) -> Result<bool, String> {
    let vols = targets(dev, session_id)?;
    // SAFETY: live interfaces; a null event context is allowed.
    unsafe {
        // With several matches, follow the first so they all end up in one state.
        let muted = !vols[0].GetMute().map_err(|e| format!("GetMute: {e}"))?.as_bool();
        for vol in &vols {
            vol.SetMute(muted, &crate::AETHER_AUDIO_CONTEXT).map_err(|e| format!("SetMute: {e}"))?;
        }
        Ok(muted)
    }
}
