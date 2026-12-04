//! Worker side of the System pages: probes read live Windows state, jobs change it. Both run on
//! short-lived threads (never the UI thread), push a [`Done`] and post `WM_APP_SETTINGS` to the
//! Settings window, whose `job_done` drains [`take`]. One probe per page is in flight at a time.

use std::sync::atomic::{AtomicU16, Ordering};

use aether_audio::AudioMixer;
use aether_system::display::{DisplayMode, DisplaySnapshot, Orientation};
use aether_system::startup::StartupEntry;
use aether_system::wallpaper::WallpaperFit;
use aether_types::{AudioFlow, AudioMixerSnapshot, Guid128, PowerMode, SecretString, VpnConfig, VpnEntry};
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::{about, apps, display, network, page_bit, personalization, power, Page, Timeout};
use crate::worker::WM_APP_SETTINGS;

/// A probe result for one page.
pub enum Data {
    Display(Box<display::Data>),
    Sound(Box<AudioMixerSnapshot>),
    Network(Box<network::Data>),
    Personalization(Box<personalization::Data>),
    Apps(Box<apps::Data>),
    Power(Box<power::Data>),
    About(Box<about::Data>),
}

/// Volume slider targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumeTarget {
    Master,
    Mic,
    Session(String),
}

/// One change to Windows state (owned, so it can move to a worker).
pub enum Job {
    DisplayMode(String, DisplayMode),
    DisplayOrientation(String, Orientation),
    DisplayPrimary(String),
    /// Keep/Revert timeout, Revert, Esc or window close: back to the snapshot.
    DisplayRestore(Box<DisplaySnapshot>),
    Brightness(Box<str>, u8),
    DefaultAudio(String, AudioFlow),
    Volume(VolumeTarget, u8),
    WifiScan,
    WifiConnect(Box<str>, Option<SecretString>),
    WifiDisconnect,
    WifiForget(Box<str>),
    Vpn(Box<VpnEntry>),
    Bt(Box<str>, bool),
    Fit(WallpaperFit),
    /// File picker owned by the Settings window, then set on every monitor.
    Browse(isize),
    Startup(Box<StartupEntry>, bool),
    /// `UninstallString` command line, launched through `ShellExecuteExW` (the OS shows UAC).
    Uninstall(String),
    Plan(Guid128),
    Mode(PowerMode),
    Timeout(Timeout, u32),
    /// `%TEMP%` files older than 7 days and the Recycle Bin.
    Clean,
    /// Register (`true`) or remove Aether Photos as a default-app candidate.
    PhotosAssoc(bool),
    /// Register (`true`) or remove Aether Video as a default-app candidate.
    VideoAssoc(bool),
}

impl Job {
    pub fn page(&self) -> Page {
        match self {
            Job::DisplayMode(..)
            | Job::DisplayOrientation(..)
            | Job::DisplayPrimary(_)
            | Job::DisplayRestore(_)
            | Job::Brightness(..) => Page::Display,
            Job::DefaultAudio(..) | Job::Volume(..) => Page::Sound,
            Job::WifiScan
            | Job::WifiConnect(..)
            | Job::WifiDisconnect
            | Job::WifiForget(_)
            | Job::Vpn(_)
            | Job::Bt(..) => Page::Network,
            Job::Fit(_) | Job::Browse(_) => Page::Personalization,
            Job::Startup(..) | Job::Uninstall(_) => Page::Apps,
            Job::Plan(_) | Job::Mode(_) | Job::Timeout(..) | Job::Clean => Page::Power,
            Job::PhotosAssoc(_) | Job::VideoAssoc(_) => Page::About,
        }
    }
}

/// What a finished job reports back.
pub struct JobOut {
    pub page: Page,
    pub status: Option<(String, bool)>,
    /// A display change succeeded: the state to restore unless the user keeps it.
    pub snapshot: Option<Box<DisplaySnapshot>>,
    pub scan_done: bool,
}

pub enum Done {
    Data(Data),
    Job(JobOut),
}

static RESULTS: Mutex<Vec<Done>> = Mutex::new(Vec::new());
static PROBING: AtomicU16 = AtomicU16::new(0);

/// Finished probes and jobs, oldest first.
pub fn take() -> Vec<Done> {
    std::mem::take(&mut *RESULTS.lock())
}

fn post(target: isize) {
    // SAFETY: posting to the Settings window; a stale handle only fails.
    unsafe {
        let _ = PostMessageW(Some(HWND(target as *mut _)), WM_APP_SETTINGS, WPARAM(0), LPARAM(0));
    }
}

/// MTA COM for the thread's lifetime (WinRT Bluetooth, WMI brightness); balanced on drop.
struct Mta(bool);

impl Mta {
    fn new() -> Self {
        // SAFETY: balanced in Drop only when it succeeded.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Mta {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: matches the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
    }
}

/// Reads what `page` shows on a thread, unless a probe of it is already running.
pub fn spawn_probe(page: Page, target: isize, vpn: VpnConfig) {
    if PROBING.fetch_or(page_bit(page), Ordering::AcqRel) & page_bit(page) != 0 {
        return;
    }
    let spawned = std::thread::Builder::new().name("aether-settings-system".into()).spawn(move || {
        let data = probe(page, &vpn);
        RESULTS.lock().push(Done::Data(data));
        PROBING.fetch_and(!page_bit(page), Ordering::AcqRel);
        post(target);
    });
    if spawned.is_err() {
        PROBING.fetch_and(!page_bit(page), Ordering::AcqRel);
    }
}

/// Runs `job` on a thread, then re-reads its page.
pub fn spawn_job(job: Job, target: isize, vpn: VpnConfig) {
    let _ = std::thread::Builder::new().name("aether-settings-system-job".into()).spawn(move || {
        let page = job.page();
        let scan = matches!(job, Job::WifiScan);
        let out = run(job, &vpn);
        RESULTS.lock().push(Done::Job(out));
        post(target);
        if scan {
            // The scan completes asynchronously; read the list once it has had time to land.
            std::thread::sleep(std::time::Duration::from_secs(4));
        }
        let data = probe(page, &vpn);
        let mut done = RESULTS.lock();
        done.push(Done::Data(data));
        if scan {
            done.push(Done::Job(JobOut { page, status: None, snapshot: None, scan_done: true }));
        }
        drop(done);
        post(target);
    });
}

/// Blocking read of one page's live state.
pub fn probe(page: Page, vpn: &VpnConfig) -> Data {
    match page {
        Page::Display => {
            let _com = Mta::new();
            Data::Display(Box::new(display::probe()))
        }
        Page::Sound => Data::Sound(Box::new(AudioMixer::new().snapshot())),
        Page::Network => {
            let _com = Mta::new();
            Data::Network(Box::new(network::probe(vpn)))
        }
        Page::Personalization => Data::Personalization(Box::new(personalization::probe())),
        Page::Apps => Data::Apps(Box::new(apps::probe())),
        Page::Power => Data::Power(Box::new(power::probe())),
        Page::About => Data::About(Box::new(about::probe())),
    }
}

fn done(r: Result<String, String>) -> Option<(String, bool)> {
    Some(match r {
        Ok(t) => (t, true),
        Err(e) => (e, false),
    })
}

/// Blocking run of one job.
pub fn run(job: Job, vpn: &VpnConfig) -> JobOut {
    let page = job.page();
    let mut snapshot = None;
    let status = match job {
        Job::DisplayMode(dev, mode) => display::applied(aether_system::display::apply_mode(&dev, mode), &mut snapshot),
        Job::DisplayOrientation(dev, o) => {
            display::applied(aether_system::display::apply_orientation(&dev, o), &mut snapshot)
        }
        Job::DisplayPrimary(dev) => display::applied(aether_system::display::set_primary(&dev), &mut snapshot),
        Job::DisplayRestore(snap) => done(aether_system::display::restore(&snap).map(|_| "Display settings restored".into())),
        Job::Brightness(key, pct) => aether_system::brightness::set(&key, pct).err().map(|e| (e, false)),
        Job::DefaultAudio(id, flow) => {
            done(AudioMixer::new().set_default_device_for(&id, flow).map(|_| "Default device changed".into()))
        }
        Job::Volume(t, pct) => {
            let m = AudioMixer::new();
            let r = match t {
                VolumeTarget::Master => m.set_device_volume("", AudioFlow::Render, pct),
                VolumeTarget::Mic => m.set_device_volume("", AudioFlow::Capture, pct),
                VolumeTarget::Session(id) => m.set_session_volume(&id, pct),
            };
            r.err().map(|e| (e, false))
        }
        Job::WifiScan => aether_connectivity::wifi::scan().err().map(|e| (e, false)),
        Job::WifiConnect(ssid, key) => {
            // The key lives only in this `SecretString` (wiped on drop); errors never echo it.
            let r = aether_connectivity::wifi::connect(&ssid, key.as_ref());
            drop(key);
            done(r.map(|_| format!("Connecting to {ssid}")))
        }
        Job::WifiDisconnect => done(aether_connectivity::wifi::disconnect().map(|_| "Disconnected".into())),
        Job::WifiForget(ssid) => done(aether_connectivity::wifi::forget(&ssid).map(|_| format!("Forgot {ssid}"))),
        Job::Vpn(entry) => done(aether_connectivity::toggle_vpn(&entry, vpn)),
        Job::Bt(id, connect) => {
            let _com = Mta::new();
            let r = match connect {
                true => aether_connectivity::bluetooth::connect_audio(&id),
                false => aether_connectivity::bluetooth::disconnect_audio(&id),
            };
            r.err().map(|e| (e, false))
        }
        Job::Fit(fit) => aether_system::wallpaper::set_fit(fit).err().map(|e| (e, false)),
        Job::Browse(owner) => personalization::browse(owner),
        Job::Startup(entry, on) => aether_system::startup::set_enabled(&entry, on).err().map(|e| (e, false)),
        Job::Uninstall(cmd) => done(apps::launch_uninstaller(&cmd).map(|_| "The app's uninstaller is open".into())),
        Job::Plan(g) => aether_system::power::set_plan(g).err().map(|e| (e, false)),
        Job::Mode(m) => aether_system::power::set_power_mode(m).err().map(|e| (e, false)),
        Job::Timeout(t, secs) => power::write_timeout(t, secs).err().map(|e| (e, false)),
        Job::Clean => done(power::clean()),
        Job::PhotosAssoc(on) => done(about::set_photos_registered(on)),
        Job::VideoAssoc(on) => done(about::set_video_registered(on)),
    };
    JobOut { page, status, snapshot, scan_done: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_job_reports_to_its_page() {
        assert_eq!(Job::WifiScan.page(), Page::Network);
        assert_eq!(Job::Clean.page(), Page::Power);
        assert_eq!(Job::PhotosAssoc(true).page(), Page::About);
        assert_eq!(Job::VideoAssoc(false).page(), Page::About);
        assert_eq!(Job::Uninstall(String::new()).page(), Page::Apps);
        assert_eq!(Job::DisplayRestore(Box::default()).page(), Page::Display);
        assert_eq!(Job::Fit(WallpaperFit::Fill).page(), Page::Personalization);
        assert_eq!(Job::Volume(VolumeTarget::Master, 1).page(), Page::Sound);
    }
}
