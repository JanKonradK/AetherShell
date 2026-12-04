//! v5.0 shared contracts: foreground identity, Control Center, launcher apps, power and presets.
//!
//! Plain data only; backends live in `aether-system`, `aether-connectivity`, `aether-audio` and
//! `aether-launcher`, surfaces in `aether-shell`. Nothing here depends on another workspace crate.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{default_true, Config, Guid128, MonitorTarget, PowerMode, SecretString, TaskbarMode, VpnEntry, VpnSnapshot};

// `CONFIG_VERSION` moved to `v7.rs` in v6.0 (schema 7); see `crate::v7::CONFIG_VERSION`.

/// Whether a game owns the foreground, and how.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameFocus {
    #[default]
    None,
    Windowed,
    Fullscreen,
}

impl GameFocus {
    /// Packs into the `u8` the worker publishes atomically (`0`, `1`, `2`).
    pub const fn as_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Windowed => 1,
            Self::Fullscreen => 2,
        }
    }

    /// Inverse of [`GameFocus::as_u8`]; unknown values read as `None`.
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Windowed,
            2 => Self::Fullscreen,
            _ => Self::None,
        }
    }

    pub const fn is_game(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Identity of the foreground application (`pid` + `create_time` survive pid reuse).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ForegroundApp {
    pub pid: u32,
    /// Process creation time (FILETIME ticks).
    pub create_time: u64,
    /// Lower-case executable file name, e.g. `explorer.exe`.
    pub exe: Box<str>,
    /// Human name for the bar (`File Explorer`), never a raw path.
    pub display_name: Arc<str>,
    /// Packaged app user model id, if any.
    pub aumid: Option<Arc<str>>,
    pub is_game: bool,
}

/// A wireless radio the Control Center can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadioKind {
    WiFi,
    Bluetooth,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadioState {
    On,
    Off,
    #[default]
    Unavailable,
}

/// One radio tile: state, whether we may toggle it, and a short detail (SSID, device).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RadioTile {
    pub kind: RadioKind,
    pub state: RadioState,
    pub can_toggle: bool,
    pub detail: Option<Box<str>>,
    /// Signal quality `0..=100` (Wi-Fi only).
    pub signal: Option<u8>,
}

impl RadioTile {
    /// A tile for a radio that is absent or not reachable.
    pub fn unavailable(kind: RadioKind) -> Self {
        Self { kind, state: RadioState::Unavailable, can_toggle: false, detail: None, signal: None }
    }
}

/// Windows "Do not disturb" / focus assist state (`SHQueryUserNotificationState`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowsQuiet {
    #[default]
    Off,
    QuietTime,
    Busy,
    Presentation,
    D3dFullscreen,
}

impl WindowsQuiet {
    pub const fn is_quiet(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// How a display's brightness is driven.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrightnessBackend {
    /// Internal panels (`WmiMonitorBrightnessMethods`).
    Wmi,
    /// External monitors over DDC/CI.
    DdcCi,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayBrightness {
    /// Stable per-monitor key (device path), passed back in [`ControlCommand::SetBrightness`].
    pub monitor_key: Box<str>,
    pub name: Box<str>,
    pub pct: u8,
    pub backend: BrightnessBackend,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackStatus {
    Playing,
    Paused,
    #[default]
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaCmd {
    PlayPause,
    Next,
    Prev,
}

/// Bits of [`NowPlaying::caps`].
pub mod media_caps {
    pub const PLAY_PAUSE: u8 = 1;
    pub const NEXT: u8 = 1 << 1;
    pub const PREV: u8 = 1 << 2;
}

/// Current SMTC media session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NowPlaying {
    pub app: Arc<str>,
    pub title: Box<str>,
    pub artist: Box<str>,
    pub status: PlaybackStatus,
    /// [`media_caps`] bit set.
    pub caps: u8,
    /// Album art as 64×64 premultiplied BGRA pixels (`aether_audio::smtc::ART_PX` square,
    /// `ART_PX * ART_PX * 4` bytes), decoded and scaled from the session thumbnail when it provides one.
    pub art: Option<Arc<[u8]>>,
    /// Bumped whenever any field changes, so surfaces can skip identical frames.
    pub gen: u64,
}

impl NowPlaying {
    pub const fn can(&self, cap: u8) -> bool {
        self.caps & cap == cap
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BatteryState {
    pub pct: u8,
    pub charging: bool,
    pub plugged: bool,
}

/// Light VPN row for the Control Center, derived from [`VpnEntry`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VpnSummary {
    pub id: String,
    pub name: String,
    pub connected: bool,
}

impl From<&VpnEntry> for VpnSummary {
    fn from(e: &VpnEntry) -> Self {
        Self { id: e.id.clone(), name: e.name.clone(), connected: e.connected }
    }
}

impl VpnSummary {
    pub fn from_snapshot(snap: &VpnSnapshot) -> Vec<Self> {
        snap.entries.iter().map(Self::from).collect()
    }
}

/// Everything the Control Center renders, published by the worker as one value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ControlCenterSnapshot {
    pub wifi: Option<RadioTile>,
    pub ethernet_connected: bool,
    pub bluetooth: Option<RadioTile>,
    pub vpns: Vec<VpnSummary>,
    pub localsend_installed: bool,
    pub localsend_receiving: bool,
    /// AetherShell's own quiet mode (captures/toasts held back).
    pub aether_quiet: bool,
    pub windows_quiet: WindowsQuiet,
    pub displays: Vec<DisplayBrightness>,
    pub now_playing: Option<NowPlaying>,
    pub battery: Option<BatteryState>,
}

impl ControlCenterSnapshot {
    /// Copies the VPN and LocalSend parts of the existing network snapshots.
    pub fn with_network(mut self, vpn: &VpnSnapshot, localsend: &crate::LocalSendSnapshot) -> Self {
        self.vpns = VpnSummary::from_snapshot(vpn);
        self.localsend_installed = localsend.installed;
        self.localsend_receiving = localsend.running && localsend.listening;
        self
    }
}

/// A user action from the Control Center, executed off the UI thread.
///
/// `Debug` never prints a Wi-Fi key (see [`SecretString`]).
#[derive(Clone, PartialEq, Eq)]
pub enum ControlCommand {
    SetRadio(RadioKind, bool),
    /// [`VpnSummary::id`].
    ToggleVpn(String),
    SetBrightness { monitor_key: Box<str>, pct: u8 },
    Media(MediaCmd),
    SetAetherQuiet(bool),
    /// A fixed `ms-settings:` deep link.
    OpenUri(&'static str),
    /// v5.1: rescan Wi-Fi networks.
    WifiScan,
    /// v5.1: connect to `ssid`; `key` is `None` for open or known networks.
    WifiConnect { ssid: Box<str>, key: Option<SecretString> },
    WifiDisconnect,
    /// Forget the saved profile of this SSID.
    WifiForget(Box<str>),
    /// [`crate::BtDevice::id`].
    BtConnect(Box<str>),
    BtDisconnect(Box<str>),
    /// Default capture device id.
    SetDefaultInput(Box<str>),
    /// Default capture device volume `0..=100`.
    InputVolume(u8),
    InputMute(bool),
    SetPowerPlan(Guid128),
    SetPowerMode(PowerMode),
}

impl std::fmt::Debug for ControlCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SetRadio(kind, on) => f.debug_tuple("SetRadio").field(kind).field(on).finish(),
            Self::ToggleVpn(id) => f.debug_tuple("ToggleVpn").field(id).finish(),
            Self::SetBrightness { monitor_key, pct } => {
                f.debug_struct("SetBrightness").field("monitor_key", monitor_key).field("pct", pct).finish()
            }
            Self::Media(cmd) => f.debug_tuple("Media").field(cmd).finish(),
            Self::SetAetherQuiet(on) => f.debug_tuple("SetAetherQuiet").field(on).finish(),
            Self::OpenUri(uri) => f.debug_tuple("OpenUri").field(uri).finish(),
            Self::WifiScan => f.write_str("WifiScan"),
            Self::WifiConnect { ssid, key } => f
                .debug_struct("WifiConnect")
                .field("ssid", ssid)
                .field("key", &key.as_ref().map(|_| "<redacted>"))
                .finish(),
            Self::WifiDisconnect => f.write_str("WifiDisconnect"),
            Self::WifiForget(ssid) => f.debug_tuple("WifiForget").field(ssid).finish(),
            Self::BtConnect(id) => f.debug_tuple("BtConnect").field(id).finish(),
            Self::BtDisconnect(id) => f.debug_tuple("BtDisconnect").field(id).finish(),
            Self::SetDefaultInput(id) => f.debug_tuple("SetDefaultInput").field(id).finish(),
            Self::InputVolume(v) => f.debug_tuple("InputVolume").field(v).finish(),
            Self::InputMute(on) => f.debug_tuple("InputMute").field(on).finish(),
            Self::SetPowerPlan(g) => f.debug_tuple("SetPowerPlan").field(g).finish(),
            Self::SetPowerMode(m) => f.debug_tuple("SetPowerMode").field(m).finish(),
        }
    }
}

/// Which page the launcher opens on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LauncherMode {
    /// Start-menu-like app grid (pinned, recent, all apps).
    Apps,
    /// Search-first Spotlight mode.
    #[default]
    Spotlight,
    /// Win+W open-windows picker (session only: never written to disk).
    #[serde(skip)]
    Windows,
}

/// How an app is launched; stored in `[app_menu] pinned`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppRef {
    Lnk(PathBuf),
    Exe(PathBuf),
    Aumid(Box<str>),
}

impl AppRef {
    /// Maps a v4 `pinned_apps` string: `*.lnk` -> shortcut, `Family!App` -> AUMID, anything else
    /// (exe names, paths, `ms-settings:` URIs) -> launched through the shell as given.
    pub fn from_legacy(s: &str) -> Self {
        let t = s.trim();
        if t.to_ascii_lowercase().ends_with(".lnk") {
            Self::Lnk(PathBuf::from(t))
        } else if t.contains('!') && !t.contains(['\\', '/']) {
            Self::Aumid(t.into())
        } else {
            Self::Exe(PathBuf::from(t))
        }
    }
}

/// One launchable app in the Apps page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppEntry {
    pub id: AppRef,
    pub name: Arc<str>,
    /// Unix seconds of the last launch through AetherShell.
    pub last_launch: Option<u64>,
    pub launches: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    Lock,
    Sleep,
    Hibernate,
    SignOut,
    Restart,
    Shutdown,
}

impl PowerAction {
    /// Destructive actions go through menu + confirm, never one click.
    pub const fn needs_confirm(self) -> bool {
        matches!(self, Self::SignOut | Self::Restart | Self::Shutdown)
    }
}

/// Which optional power actions this machine supports (lock/sign-out/restart/shutdown always do).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PowerCaps {
    pub sleep: bool,
    pub hibernate: bool,
}

/// Opinionated one-click desktop setups. Applying one is always explicit and reversible.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresetId {
    /// AetherShell next to an untouched Windows shell: every OS replacement off.
    #[default]
    Companion,
    /// Deprecated in v5.1 (not shown in Quick setup): kept so old pending files and configs parse,
    /// and `preset_plan(CleanDesktop)` stays identical to v5.0.
    CleanDesktop,
    /// Nothing that can intercept input during games: no hooks, no corners, no dock.
    Gamer,
    /// v5.1 "Hide Windows": taskbar, Start, Search, desktop icons and Windows pop-ups replaced, one
    /// bar per monitor. Undo with Companion.
    #[serde(rename = "full_shell")]
    FullShell,
}

/// Snapshot of every OS-replacement switch; `Default` is the all-off state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OsSurfaceState {
    pub replace_win_key: bool,
    pub replace_win_s: bool,
    pub taskbar_mode: TaskbarMode,
    pub dock_enabled: bool,
    pub hot_corners_enabled: bool,
    pub win_n_button: bool,
    pub clipboard_disk_cache: bool,
    /// v5.1: `desktop.shell_chords`.
    pub shell_chords: bool,
    /// v5.1: `desktop.replace_osd`.
    pub replace_osd: bool,
    /// v5.1: `desktop.hide_desktop_icons`.
    pub hide_desktop_icons: bool,
    /// v5.1: `Config::monitor`. Only [`MonitorTarget::All`] counts as an OS replacement.
    pub bar_monitor: MonitorTarget,
    /// v6.0: `shell.hard_lock`.
    pub hard_lock: bool,
    /// v6.0: `shell.freeze_start`.
    pub freeze_start: bool,
    /// v6.0: `shell.freeze_search`.
    pub freeze_search: bool,
    /// v6.0: `shell.freeze_widgets`.
    pub freeze_widgets: bool,
    /// v6.0: `apps.settings_win_i`.
    pub settings_win_i: bool,
    /// v6.0: `apps.files_win_e`.
    pub files_win_e: bool,
    /// v6.0: `apps.files_internal`.
    pub files_internal: bool,
    /// v6.0: `wm.enabled`.
    pub wm_enabled: bool,
    /// v6.0: `wm.tiling_chords`.
    pub wm_tiling_chords: bool,
}

impl OsSurfaceState {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            replace_win_key: cfg.replace_win_key,
            replace_win_s: cfg.desktop.replace_win_s,
            taskbar_mode: cfg.desktop.taskbar_mode,
            dock_enabled: cfg.dock.enabled,
            hot_corners_enabled: cfg.hot_corners.enabled,
            win_n_button: cfg.desktop.win_n_button,
            clipboard_disk_cache: cfg.media.clipboard_disk_cache,
            shell_chords: cfg.desktop.shell_chords,
            replace_osd: cfg.desktop.replace_osd,
            hide_desktop_icons: cfg.desktop.hide_desktop_icons,
            bar_monitor: cfg.monitor.clone(),
            hard_lock: cfg.shell.hard_lock,
            freeze_start: cfg.shell.freeze_start,
            freeze_search: cfg.shell.freeze_search,
            freeze_widgets: cfg.shell.freeze_widgets,
            settings_win_i: cfg.apps.settings_win_i,
            files_win_e: cfg.apps.files_win_e,
            files_internal: cfg.apps.files_internal,
            wm_enabled: cfg.wm.enabled,
            wm_tiling_chords: cfg.wm.tiling_chords,
        }
    }

    /// Writes every switch to `cfg`. Entering [`MonitorTarget::All`] remembers the previous monitor
    /// in `desktop.restore_monitor`; leaving it clears that memory (T4).
    pub fn apply_to(&self, cfg: &mut Config) {
        cfg.replace_win_key = self.replace_win_key;
        cfg.desktop.replace_win_s = self.replace_win_s;
        cfg.desktop.taskbar_mode = self.taskbar_mode;
        cfg.dock.enabled = self.dock_enabled;
        cfg.hot_corners.enabled = self.hot_corners_enabled;
        cfg.desktop.win_n_button = self.win_n_button;
        cfg.media.clipboard_disk_cache = self.clipboard_disk_cache;
        cfg.desktop.shell_chords = self.shell_chords;
        cfg.desktop.replace_osd = self.replace_osd;
        cfg.desktop.hide_desktop_icons = self.hide_desktop_icons;
        cfg.shell.hard_lock = self.hard_lock;
        cfg.shell.freeze_start = self.freeze_start;
        cfg.shell.freeze_search = self.freeze_search;
        cfg.shell.freeze_widgets = self.freeze_widgets;
        cfg.apps.settings_win_i = self.settings_win_i;
        cfg.apps.files_win_e = self.files_win_e;
        cfg.apps.files_internal = self.files_internal;
        cfg.wm.enabled = self.wm_enabled;
        cfg.wm.tiling_chords = self.wm_tiling_chords;
        let (was_all, now_all) = (cfg.monitor == MonitorTarget::All, self.bar_monitor == MonitorTarget::All);
        if now_all && !was_all {
            cfg.desktop.restore_monitor = Some(cfg.monitor.clone());
        } else if !now_all && was_all {
            cfg.desktop.restore_monitor = None;
        }
        cfg.monitor = self.bar_monitor.clone();
    }

    /// Whether every OS replacement is off. Explicit (T2): a single-monitor bar on any target
    /// (`secondary`, an index, a device) is not a replacement; only [`MonitorTarget::All`] is.
    pub fn all_off(&self) -> bool {
        let Self {
            replace_win_key,
            replace_win_s,
            taskbar_mode,
            dock_enabled,
            hot_corners_enabled,
            win_n_button,
            clipboard_disk_cache,
            shell_chords,
            replace_osd,
            hide_desktop_icons,
            bar_monitor,
            hard_lock,
            freeze_start,
            freeze_search,
            freeze_widgets,
            settings_win_i,
            files_win_e,
            files_internal,
            wm_enabled,
            wm_tiling_chords,
        } = self;
        ![
            *replace_win_key,
            *replace_win_s,
            *dock_enabled,
            *hot_corners_enabled,
            *win_n_button,
            *clipboard_disk_cache,
            *shell_chords,
            *replace_osd,
            *hide_desktop_icons,
            *hard_lock,
            *freeze_start,
            *freeze_search,
            *freeze_widgets,
            *settings_win_i,
            *files_win_e,
            *files_internal,
            *wm_enabled,
            *wm_tiling_chords,
        ]
        .contains(&true)
            && *taskbar_mode == TaskbarMode::Untouched
            && *bar_monitor != MonitorTarget::All
    }

    /// Changes needed to go from `self` to `to`, in a safe apply order (hooks before taskbar).
    ///
    /// v6.0: direction-aware. Resuming frozen hosts and releasing the hard lock come first (rank 0),
    /// freezing and locking come after the taskbar change (rank 6); see `desktop_preset::apply_rank`.
    pub fn diff(&self, to: &Self) -> Vec<OsChange> {
        let mut out = Vec::new();
        let mut push = |differs: bool, change: OsChange| {
            if differs {
                out.push(change);
            }
        };
        let guard = |from: bool, to: bool, f: fn(bool) -> OsChange| (from != to, f(to));
        let guards = [
            guard(self.hard_lock, to.hard_lock, OsChange::HardLock),
            guard(self.freeze_start, to.freeze_start, OsChange::FreezeStart),
            guard(self.freeze_search, to.freeze_search, OsChange::FreezeSearch),
            guard(self.freeze_widgets, to.freeze_widgets, OsChange::FreezeWidgets),
        ];
        for (differs, change) in guards {
            push(differs && change.enables() == Some(false), change);
        }
        push(self.replace_win_key != to.replace_win_key, OsChange::ReplaceWinKey(to.replace_win_key));
        push(self.replace_win_s != to.replace_win_s, OsChange::ReplaceWinS(to.replace_win_s));
        push(self.shell_chords != to.shell_chords, OsChange::ShellChords(to.shell_chords));
        push(self.replace_osd != to.replace_osd, OsChange::ReplaceOsd(to.replace_osd));
        push(self.settings_win_i != to.settings_win_i, OsChange::SettingsWinI(to.settings_win_i));
        push(self.files_win_e != to.files_win_e, OsChange::FilesWinE(to.files_win_e));
        push(self.wm_tiling_chords != to.wm_tiling_chords, OsChange::WmTilingChords(to.wm_tiling_chords));
        push(self.win_n_button != to.win_n_button, OsChange::WinNButton(to.win_n_button));
        push(self.hot_corners_enabled != to.hot_corners_enabled, OsChange::HotCorners(to.hot_corners_enabled));
        push(self.dock_enabled != to.dock_enabled, OsChange::Dock(to.dock_enabled));
        push(self.hide_desktop_icons != to.hide_desktop_icons, OsChange::HideDesktopIcons(to.hide_desktop_icons));
        let (from_all, to_all) = (self.bar_monitor == MonitorTarget::All, to.bar_monitor == MonitorTarget::All);
        push(from_all != to_all, OsChange::BarAllMonitors(to_all));
        push(self.taskbar_mode != to.taskbar_mode, OsChange::TaskbarMode(to.taskbar_mode));
        for (differs, change) in guards {
            push(differs && change.enables() == Some(true), change);
        }
        push(self.files_internal != to.files_internal, OsChange::FilesInternal(to.files_internal));
        push(self.wm_enabled != to.wm_enabled, OsChange::WmEnabled(to.wm_enabled));
        push(self.clipboard_disk_cache != to.clipboard_disk_cache, OsChange::ClipboardDiskCache(to.clipboard_disk_cache));
        out
    }
}

/// One OS-surface switch flipped by a preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsChange {
    ReplaceWinKey(bool),
    ReplaceWinS(bool),
    TaskbarMode(TaskbarMode),
    Dock(bool),
    HotCorners(bool),
    WinNButton(bool),
    ClipboardDiskCache(bool),
    /// v5.1: `desktop.shell_chords`.
    ShellChords(bool),
    /// v5.1: `desktop.replace_osd`.
    ReplaceOsd(bool),
    /// v5.1: `desktop.hide_desktop_icons`.
    HideDesktopIcons(bool),
    /// v5.1: `true` = one bar per monitor; `false` = back to `desktop.restore_monitor` (T3: no
    /// `MonitorTarget` payload so the enum stays `Copy`).
    BarAllMonitors(bool),
    /// v6.0: `shell.hard_lock`.
    HardLock(bool),
    /// v6.0: `shell.freeze_start`.
    FreezeStart(bool),
    /// v6.0: `shell.freeze_search`.
    FreezeSearch(bool),
    /// v6.0: `shell.freeze_widgets`.
    FreezeWidgets(bool),
    /// v6.0: `apps.settings_win_i`.
    SettingsWinI(bool),
    /// v6.0: `apps.files_win_e`.
    FilesWinE(bool),
    /// v6.0: `apps.files_internal`.
    FilesInternal(bool),
    /// v6.0: `wm.enabled`.
    WmEnabled(bool),
    /// v6.0: `wm.tiling_chords`.
    WmTilingChords(bool),
}

impl OsChange {
    /// The `bool` payload of a switch change; `None` for [`OsChange::TaskbarMode`].
    pub const fn enables(self) -> Option<bool> {
        match self {
            Self::TaskbarMode(_) => None,
            Self::ReplaceWinKey(on)
            | Self::ReplaceWinS(on)
            | Self::Dock(on)
            | Self::HotCorners(on)
            | Self::WinNButton(on)
            | Self::ClipboardDiskCache(on)
            | Self::ShellChords(on)
            | Self::ReplaceOsd(on)
            | Self::HideDesktopIcons(on)
            | Self::BarAllMonitors(on)
            | Self::HardLock(on)
            | Self::FreezeStart(on)
            | Self::FreezeSearch(on)
            | Self::FreezeWidgets(on)
            | Self::SettingsWinI(on)
            | Self::FilesWinE(on)
            | Self::FilesInternal(on)
            | Self::WmEnabled(on)
            | Self::WmTilingChords(on) => Some(on),
        }
    }
}

/// What applying a preset changes; persisted as `preset_pending.toml` while it is applied so an
/// interrupted apply can be rolled back to `before` on the next start.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PresetPlan {
    pub preset: PresetId,
    pub before: OsSurfaceState,
    pub after: OsSurfaceState,
    pub changes: Vec<OsChange>,
}

impl PresetPlan {
    pub fn is_noop(&self) -> bool {
        self.changes.is_empty()
    }
}

fn default_recent_limit() -> u8 {
    8
}

/// `[app_menu]`: the launcher's Apps page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppMenuConfig {
    pub pinned: Vec<AppRef>,
    #[serde(default = "default_true")]
    pub show_recent: bool,
    #[serde(default = "default_recent_limit")]
    pub recent_limit: u8,
}

impl Default for AppMenuConfig {
    fn default() -> Self {
        Self { pinned: Vec::new(), show_recent: true, recent_limit: default_recent_limit() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_focus_packs_like_the_worker_constants() {
        for g in [GameFocus::None, GameFocus::Windowed, GameFocus::Fullscreen] {
            assert_eq!(GameFocus::from_u8(g.as_u8()), g);
        }
        assert_eq!(GameFocus::from_u8(9), GameFocus::None);
        assert!(GameFocus::Fullscreen.is_game() && !GameFocus::None.is_game());
    }

    #[test]
    fn app_ref_from_legacy_strings() {
        assert_eq!(AppRef::from_legacy("wt.exe"), AppRef::Exe("wt.exe".into()));
        assert_eq!(AppRef::from_legacy("ms-settings:"), AppRef::Exe("ms-settings:".into()));
        assert_eq!(AppRef::from_legacy(r"C:\x\Y.LNK"), AppRef::Lnk(r"C:\x\Y.LNK".into()));
        assert_eq!(AppRef::from_legacy("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"), AppRef::Aumid("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App".into()));
    }

    #[test]
    fn os_state_roundtrips_and_diffs() {
        let mut cfg = Config::default();
        let off = OsSurfaceState::from_config(&cfg);
        assert!(off.all_off());
        let on = OsSurfaceState { dock_enabled: true, taskbar_mode: TaskbarMode::AutoHide, ..off.clone() };
        on.apply_to(&mut cfg);
        assert_eq!(OsSurfaceState::from_config(&cfg), on);
        assert_eq!(off.diff(&on), vec![OsChange::Dock(true), OsChange::TaskbarMode(TaskbarMode::AutoHide)]);
        assert!(on.diff(&on).is_empty());
    }

    #[test]
    fn all_off_is_explicit_and_ignores_single_monitor_targets() {
        let off = OsSurfaceState::default();
        for m in [MonitorTarget::Secondary, MonitorTarget::Index(2), MonitorTarget::Device("DISPLAY2".into())] {
            assert!(OsSurfaceState { bar_monitor: m, ..off.clone() }.all_off());
        }
        assert!(!OsSurfaceState { bar_monitor: MonitorTarget::All, ..off.clone() }.all_off());
        assert!(!OsSurfaceState { shell_chords: true, ..off.clone() }.all_off());
        assert!(!OsSurfaceState { replace_osd: true, ..off.clone() }.all_off());
        assert!(!OsSurfaceState { hide_desktop_icons: true, ..off.clone() }.all_off());
        assert!(!OsSurfaceState { taskbar_mode: TaskbarMode::AutoHide, ..off.clone() }.all_off());
        let mut cfg = Config::default();
        cfg.monitor = MonitorTarget::Secondary;
        assert!(OsSurfaceState::from_config(&cfg).all_off());
    }

    #[test]
    fn v51_diff_order_and_monitor_memory() {
        let mut cfg = Config::default();
        cfg.monitor = MonitorTarget::Secondary;
        let before = OsSurfaceState::from_config(&cfg);
        let full = OsSurfaceState {
            replace_win_key: true,
            replace_win_s: true,
            shell_chords: true,
            replace_osd: true,
            win_n_button: true,
            hot_corners_enabled: true,
            dock_enabled: true,
            hide_desktop_icons: true,
            bar_monitor: MonitorTarget::All,
            taskbar_mode: TaskbarMode::Replace,
            clipboard_disk_cache: true,
            hard_lock: false,
            freeze_start: false,
            freeze_search: false,
            freeze_widgets: false,
            settings_win_i: false,
            files_win_e: false,
            files_internal: false,
            wm_enabled: false,
            wm_tiling_chords: false,
        };
        assert_eq!(
            before.diff(&full),
            vec![
                OsChange::ReplaceWinKey(true),
                OsChange::ReplaceWinS(true),
                OsChange::ShellChords(true),
                OsChange::ReplaceOsd(true),
                OsChange::WinNButton(true),
                OsChange::HotCorners(true),
                OsChange::Dock(true),
                OsChange::HideDesktopIcons(true),
                OsChange::BarAllMonitors(true),
                OsChange::TaskbarMode(TaskbarMode::Replace),
                OsChange::ClipboardDiskCache(true),
            ]
        );
        // A single-monitor change is not an OS change.
        let moved = OsSurfaceState { bar_monitor: MonitorTarget::Primary, ..before.clone() };
        assert!(before.diff(&moved).is_empty());
        full.apply_to(&mut cfg);
        assert_eq!((&cfg.monitor, &cfg.desktop.restore_monitor), (&MonitorTarget::All, &Some(MonitorTarget::Secondary)));
        assert_eq!(OsSurfaceState::from_config(&cfg), full);
        // Re-applying All keeps the remembered monitor.
        full.apply_to(&mut cfg);
        assert_eq!(cfg.desktop.restore_monitor, Some(MonitorTarget::Secondary));
        before.apply_to(&mut cfg);
        assert_eq!((&cfg.monitor, &cfg.desktop.restore_monitor), (&MonitorTarget::Secondary, &None));
        let copy: OsChange = OsChange::BarAllMonitors(true);
        let _still_copy = (copy, copy);
    }

    #[test]
    fn v60_fields_roundtrip_and_count_as_replacements() {
        let mut cfg = Config::default();
        let off = OsSurfaceState::from_config(&cfg);
        assert!(off.all_off());
        let flips: [fn(&mut OsSurfaceState); 9] = [
            |s| s.hard_lock = true,
            |s| s.freeze_start = true,
            |s| s.freeze_search = true,
            |s| s.freeze_widgets = true,
            |s| s.settings_win_i = true,
            |s| s.files_win_e = true,
            |s| s.files_internal = true,
            |s| s.wm_enabled = true,
            |s| s.wm_tiling_chords = true,
        ];
        let mut all = off.clone();
        for flip in flips {
            let mut one = off.clone();
            flip(&mut one);
            assert!(!one.all_off());
            assert_eq!(off.diff(&one).len(), 1);
            flip(&mut all);
        }
        all.apply_to(&mut cfg);
        assert!(cfg.shell.hard_lock && cfg.shell.freeze_widgets && cfg.apps.files_internal && cfg.wm.enabled && cfg.wm.tiling_chords);
        assert_eq!(OsSurfaceState::from_config(&cfg), all);
        // Old pending files without the v6.0 fields still parse, all off.
        let old: OsSurfaceState = toml::from_str("replace_win_key = true").unwrap();
        assert!(old.replace_win_key && !old.hard_lock && !old.wm_tiling_chords);
    }

    #[test]
    fn v60_diff_unfreezes_first_and_freezes_after_taskbar() {
        let off = OsSurfaceState::default();
        let on = OsSurfaceState {
            replace_win_key: true,
            taskbar_mode: TaskbarMode::Replace,
            hard_lock: true,
            freeze_search: true,
            settings_win_i: true,
            wm_enabled: true,
            clipboard_disk_cache: true,
            ..off.clone()
        };
        assert_eq!(
            off.diff(&on),
            vec![
                OsChange::ReplaceWinKey(true),
                OsChange::SettingsWinI(true),
                OsChange::TaskbarMode(TaskbarMode::Replace),
                OsChange::HardLock(true),
                OsChange::FreezeSearch(true),
                OsChange::WmEnabled(true),
                OsChange::ClipboardDiskCache(true),
            ]
        );
        assert_eq!(
            on.diff(&off),
            vec![
                OsChange::HardLock(false),
                OsChange::FreezeSearch(false),
                OsChange::ReplaceWinKey(false),
                OsChange::SettingsWinI(false),
                OsChange::TaskbarMode(TaskbarMode::Untouched),
                OsChange::WmEnabled(false),
                OsChange::ClipboardDiskCache(false),
            ]
        );
        assert_eq!(OsChange::TaskbarMode(TaskbarMode::Replace).enables(), None);
        let copy = OsChange::FreezeWidgets(true);
        let _still_copy = (copy, copy);
    }

    #[test]
    fn control_command_debug_redacts_wifi_keys() {
        let c = ControlCommand::WifiConnect { ssid: "Cafe".into(), key: Some(SecretString::from_str("hunter2-secret")) };
        let dbg = format!("{c:?}");
        assert!(dbg.contains("Cafe") && dbg.contains("<redacted>") && !dbg.contains("hunter2"), "{dbg}");
        assert_eq!(c.clone(), c);
        let open = ControlCommand::WifiConnect { ssid: "Open".into(), key: None };
        assert!(format!("{open:?}").contains("key: None"));
        assert_eq!(format!("{:?}", ControlCommand::SetAetherQuiet(true)), "SetAetherQuiet(true)");
        assert_eq!(format!("{:?}", ControlCommand::WifiScan), "WifiScan");
    }

    #[test]
    fn preset_ids_keep_v50_serde_names() {
        #[derive(Serialize, Deserialize)]
        struct W {
            p: PresetId,
        }
        for (id, key) in [
            (PresetId::Companion, "companion"),
            (PresetId::CleanDesktop, "clean_desktop"),
            (PresetId::Gamer, "gamer"),
            (PresetId::FullShell, "full_shell"),
        ] {
            assert_eq!(toml::to_string(&W { p: id }).unwrap().trim(), format!("p = \"{key}\""));
            assert_eq!(toml::from_str::<W>(&format!("p = \"{key}\"")).unwrap().p, id);
        }
    }

    #[test]
    fn app_menu_defaults_and_toml_roundtrip() {
        let mut m = AppMenuConfig::default();
        assert!(m.show_recent && m.recent_limit == 8 && m.pinned.is_empty());
        m.pinned = vec![AppRef::Exe("wt.exe".into()), AppRef::Aumid("A!B".into())];
        let text = toml::to_string(&m).unwrap();
        assert_eq!(toml::from_str::<AppMenuConfig>(&text).unwrap(), m);
        let partial: AppMenuConfig = toml::from_str("recent_limit = 3").unwrap();
        assert!(partial.show_recent && partial.recent_limit == 3);
    }

    #[test]
    fn control_center_maps_network_snapshots() {
        let vpn = VpnSnapshot {
            any_connected: true,
            active_name: Some("Work".into()),
            entries: vec![VpnEntry { id: "w".into(), name: "Work".into(), connected: true, ..Default::default() }],
        };
        let ls = crate::LocalSendSnapshot { installed: true, running: true, listening: true, ..Default::default() };
        let cc = ControlCenterSnapshot::default().with_network(&vpn, &ls);
        assert_eq!(cc.vpns, vec![VpnSummary { id: "w".into(), name: "Work".into(), connected: true }]);
        assert!(cc.localsend_installed && cc.localsend_receiving);
        assert_eq!(cc.windows_quiet, WindowsQuiet::Off);
    }
}
