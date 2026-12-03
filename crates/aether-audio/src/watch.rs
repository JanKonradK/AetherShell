//! External volume / mute change notifications for the OSD.
//!
//! [`VolumeWatcher`] runs one MTA worker thread that owns an `IMMDeviceEnumerator`, an
//! `IMMNotificationClient` (re-binds when the default playback device changes) and an
//! `IAudioEndpointVolumeCallback` on the default render endpoint. Every callback only posts a
//! packed [`OsdMsg`] to the target window (`PostMessageW`, never `SendMessage`), so the UI thread is
//! never blocked. Changes tagged with [`AETHER_AUDIO_CONTEXT`] (all of AetherShell's own writes)
//! are ignored, so our sliders never pop an OSD.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use aether_types::{OsdKind, OsdMsg};
use windows::core::{implement, Interface, GUID, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, PROPERTYKEY, WPARAM};
use windows::Win32::Media::Audio::Endpoints::{
    IAudioEndpointVolume, IAudioEndpointVolumeCallback, IAudioEndpointVolumeCallback_Impl,
};
use windows::Win32::Media::Audio::{
    eConsole, eRender, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl,
    MMDeviceEnumerator, AUDIO_VOLUME_NOTIFICATION_DATA, DEVICE_STATE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::labels::scalar_to_pct;

/// Event context passed with every volume / mute write AetherShell makes.
/// `aether_system::audio::AETHER_AUDIO_CONTEXT` must hold the same value.
pub const AETHER_AUDIO_CONTEXT: GUID = GUID::from_u128(0x5a3e7c41_9b2d_4f86_a1c7_3e9d52b80f14);

/// How long [`VolumeWatcher::start`] waits for the worker to subscribe.
const START_TIMEOUT: Duration = Duration::from_secs(3);

/// `last` encoding: bit 9 = valid, bit 8 = muted, bits 0..8 = pct.
const VALID: u32 = 1 << 9;
const MUTED: u32 = 1 << 8;

fn pack_last(pct: u8, muted: bool) -> u32 {
    VALID | if muted { MUTED } else { 0 } | u32::from(pct.min(100))
}

/// Whether a notification came from someone other than AetherShell.
pub fn is_external(ctx: &GUID) -> bool {
    *ctx != AETHER_AUDIO_CONTEXT
}

/// What changed since `last` (from [`pack_last`], 0 = unknown): `Mute` when the mute flag flipped,
/// `Volume` when the level moved, `None` for channel-only changes.
fn classify(last: u32, pct: u8, muted: bool) -> Option<OsdKind> {
    if last & VALID == 0 {
        return Some(if muted { OsdKind::Mute } else { OsdKind::Volume });
    }
    if (last & MUTED != 0) != muted {
        Some(OsdKind::Mute)
    } else if (last & 0xFF) as u8 != pct.min(100) {
        Some(OsdKind::Volume)
    } else {
        None
    }
}

/// The `wparam` posted for an external change.
pub fn notification_wparam(kind: OsdKind, pct: u8, muted: bool) -> usize {
    OsdMsg { kind, pct: pct.min(100), muted, external: true }.pack()
}

enum Ev {
    Rebind,
    Stop,
}

struct Shared {
    hwnd: isize,
    msg: u32,
    last: AtomicU32,
    tx: Sender<Ev>,
}

impl Shared {
    fn post(&self, wparam: usize) {
        // SAFETY: posting to a window handle; a destroyed window only makes the post fail.
        unsafe {
            let _ = PostMessageW(Some(HWND(self.hwnd as *mut _)), self.msg, WPARAM(wparam), LPARAM(0));
        }
    }
}

#[implement(IAudioEndpointVolumeCallback, IMMNotificationClient)]
struct Sink {
    shared: Arc<Shared>,
}

impl IAudioEndpointVolumeCallback_Impl for Sink_Impl {
    fn OnNotify(&self, pnotify: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> windows::core::Result<()> {
        if pnotify.is_null() {
            return Ok(());
        }
        // SAFETY: valid for the duration of the callback.
        let d = unsafe { &*pnotify };
        let pct = scalar_to_pct(d.fMasterVolume);
        let muted = d.bMuted.as_bool();
        let prev = self.shared.last.swap(pack_last(pct, muted), Ordering::AcqRel);
        if !is_external(&d.guidEventContext) {
            return Ok(());
        }
        if let Some(kind) = classify(prev, pct, muted) {
            self.shared.post(notification_wparam(kind, pct, muted));
        }
        Ok(())
    }
}

impl IMMNotificationClient_Impl for Sink_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> windows::core::Result<()> {
        // Re-binding must not happen inside the callback: hand it to the worker.
        if flow == eRender && role == eConsole {
            let _ = self.shared.tx.send(Ev::Rebind);
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Live subscription to external volume / mute changes of the default playback device.
/// Dropping it stops the worker (asynchronously; never blocks the caller).
pub struct VolumeWatcher {
    tx: Sender<Ev>,
}

impl VolumeWatcher {
    /// Starts watching and posts `msg(wparam = packed OsdMsg, lparam = 0)` to `hwnd` for every
    /// external change. `None` when COM or the device enumerator is unavailable.
    pub fn start(hwnd: HWND, msg: u32) -> Option<VolumeWatcher> {
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let shared = Arc::new(Shared { hwnd: hwnd.0 as isize, msg, last: AtomicU32::new(0), tx: tx.clone() });
        std::thread::Builder::new()
            .name("aether-volume-watch".into())
            .spawn(move || run(shared, rx, ready_tx))
            .ok()?;
        match ready_rx.recv_timeout(START_TIMEOUT) {
            Ok(true) => Some(VolumeWatcher { tx }),
            _ => {
                let _ = tx.send(Ev::Stop);
                None
            }
        }
    }
}

impl Drop for VolumeWatcher {
    fn drop(&mut self) {
        let _ = self.tx.send(Ev::Stop);
    }
}

/// The default render endpoint with our callback registered.
fn bind(en: &IMMDeviceEnumerator, cb: &IAudioEndpointVolumeCallback, shared: &Shared) -> Option<IAudioEndpointVolume> {
    // SAFETY: COM on the owning MTA thread.
    unsafe {
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let vol: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None).ok()?;
        // Seed the last state so the first change is classified correctly.
        let pct = vol.GetMasterVolumeLevelScalar().map_or(0, scalar_to_pct);
        let muted = vol.GetMute().is_ok_and(|m| m.as_bool());
        shared.last.store(pack_last(pct, muted), Ordering::Release);
        vol.RegisterControlChangeNotify(cb).ok()?;
        Some(vol)
    }
}

fn unbind(vol: Option<IAudioEndpointVolume>, cb: &IAudioEndpointVolumeCallback) {
    if let Some(v) = vol {
        // SAFETY: COM on the owning MTA thread.
        unsafe {
            let _ = v.UnregisterControlChangeNotify(cb);
        }
    }
}

fn run(shared: Arc<Shared>, rx: Receiver<Ev>, ready: Sender<bool>) {
    // SAFETY: dedicated thread; balanced at the end.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    serve(&shared, &rx, &ready);
    if com {
        // SAFETY: every interface was released inside `serve`.
        unsafe { CoUninitialize() };
    }
}

fn serve(shared: &Arc<Shared>, rx: &Receiver<Ev>, ready: &Sender<bool>) {
    // SAFETY: COM is initialised (MTA) on this thread.
    let en: IMMDeviceEnumerator = match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
        Ok(en) => en,
        Err(_) => {
            let _ = ready.send(false);
            return;
        }
    };
    let cb: IAudioEndpointVolumeCallback = Sink { shared: shared.clone() }.into();
    let Ok(client) = cb.cast::<IMMNotificationClient>() else {
        let _ = ready.send(false);
        return;
    };
    // SAFETY: COM on the owning thread; unregistered below.
    let registered = unsafe { en.RegisterEndpointNotificationCallback(&client) }.is_ok();
    let mut vol = bind(&en, &cb, shared);
    let _ = ready.send(true);
    loop {
        match rx.recv() {
            Ok(Ev::Rebind) => {
                // Coalesce bursts (one change fires several roles / devices).
                while let Ok(ev) = rx.recv_timeout(Duration::from_millis(50)) {
                    if matches!(ev, Ev::Stop) {
                        unbind(vol.take(), &cb);
                        finish(&en, &client, registered);
                        return;
                    }
                }
                unbind(vol.take(), &cb);
                vol = bind(&en, &cb, shared);
            }
            Ok(Ev::Stop) | Err(_) => break,
        }
    }
    unbind(vol, &cb);
    finish(&en, &client, registered);
}

fn finish(en: &IMMDeviceEnumerator, client: &IMMNotificationClient, registered: bool) {
    if registered {
        // SAFETY: COM on the owning thread.
        unsafe {
            let _ = en.UnregisterEndpointNotificationCallback(client);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_writes_are_not_external() {
        assert!(!is_external(&AETHER_AUDIO_CONTEXT));
        assert!(is_external(&GUID::zeroed()));
        assert!(is_external(&GUID::from_u128(1)));
    }

    #[test]
    fn classify_changes() {
        assert_eq!(classify(0, 40, false), Some(OsdKind::Volume));
        assert_eq!(classify(0, 40, true), Some(OsdKind::Mute));
        let last = pack_last(40, false);
        assert_eq!(classify(last, 40, false), None);
        assert_eq!(classify(last, 42, false), Some(OsdKind::Volume));
        assert_eq!(classify(last, 40, true), Some(OsdKind::Mute));
        assert_eq!(classify(pack_last(40, true), 45, true), Some(OsdKind::Volume));
        assert_eq!(classify(pack_last(100, false), 200, false), None);
    }

    #[test]
    fn wparam_is_a_packed_external_osd_msg() {
        let m = OsdMsg::unpack(notification_wparam(OsdKind::Mute, 33, true)).unwrap();
        assert_eq!((m.kind, m.pct, m.muted, m.external), (OsdKind::Mute, 33, true, true));
        assert_eq!(OsdMsg::unpack(notification_wparam(OsdKind::Volume, 250, false)).unwrap().pct, 100);
    }

    #[test]
    fn matches_system_crate_context() {
        // Mirrors `aether_system::audio::AETHER_AUDIO_CONTEXT_U128` (no crate dependency).
        assert_eq!(AETHER_AUDIO_CONTEXT.to_u128(), 0x5a3e7c41_9b2d_4f86_a1c7_3e9d52b80f14);
    }

    #[test]
    fn starts_and_stops_without_a_window() {
        // A null HWND only makes posts fail; tagged writes from our own mixer never post.
        let w = VolumeWatcher::start(HWND::default(), 0x8000 + 70);
        assert!(w.is_some(), "COM and the device enumerator are available on Windows");
        drop(w);
        // Starting again after a stop works.
        drop(VolumeWatcher::start(HWND::default(), 0x8000 + 70));
    }
}
