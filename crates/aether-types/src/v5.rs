//! v5.0 shared contracts: foreground identity, Control Center, launcher apps, power and presets.
//!
//! Plain data only; backends live in `aether-system`, `aether-connectivity`, `aether-audio` and
//! `aether-launcher`, surfaces in `aether-shell`. Nothing here depends on another workspace crate.

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::{default_true, Config, TaskbarMode, VpnEntry, VpnSnapshot};

/// Current `Config::config_version` written after the v4 -> v5 migration.
pub const CONFIG_VERSION: u32 = 5;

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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlCommand {
    SetRadio(RadioKind, bool),
    /// [`VpnSummary::id`].
    ToggleVpn(String),
    SetBrightness { monitor_key: Box<str>, pct: u8 },
    Media(MediaCmd),
    SetAetherQuiet(bool),
    /// A fixed `ms-settings:` deep link.
    OpenUri(&'static str),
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
    /// Dock + auto-hidden taskbar + hot corners; Win key and Win+S stay with Windows.
    CleanDesktop,
    /// Nothing that can intercept input during games: no hooks, no corners, no dock.
    Gamer,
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
        }
    }

    pub fn apply_to(&self, cfg: &mut Config) {
        cfg.replace_win_key = self.replace_win_key;
        cfg.desktop.replace_win_s = self.replace_win_s;
        cfg.desktop.taskbar_mode = self.taskbar_mode;
        cfg.dock.enabled = self.dock_enabled;
        cfg.hot_corners.enabled = self.hot_corners_enabled;
        cfg.desktop.win_n_button = self.win_n_button;
        cfg.media.clipboard_disk_cache = self.clipboard_disk_cache;
    }

    /// Whether every OS replacement is off.
    pub fn all_off(&self) -> bool {
        *self == Self::default()
    }

    /// Changes needed to go from `self` to `to`, in a safe apply order (hooks before taskbar).
    pub fn diff(&self, to: &Self) -> Vec<OsChange> {
        let mut out = Vec::new();
        let mut push = |differs: bool, change: OsChange| {
            if differs {
                out.push(change);
            }
        };
        push(self.replace_win_key != to.replace_win_key, OsChange::ReplaceWinKey(to.replace_win_key));
        push(self.replace_win_s != to.replace_win_s, OsChange::ReplaceWinS(to.replace_win_s));
        push(self.win_n_button != to.win_n_button, OsChange::WinNButton(to.win_n_button));
        push(self.hot_corners_enabled != to.hot_corners_enabled, OsChange::HotCorners(to.hot_corners_enabled));
        push(self.dock_enabled != to.dock_enabled, OsChange::Dock(to.dock_enabled));
        push(self.taskbar_mode != to.taskbar_mode, OsChange::TaskbarMode(to.taskbar_mode));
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
