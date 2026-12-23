//! v5.1 (config schema 6) shared contracts: Quick Action, Control Center drill-down pages, Wi-Fi,
//! Bluetooth, power plans, tray, Windows key policy, shell chords and the OSD.
//!
//! Plain data only, like `v5.rs`: backends live in `aether-system`, `aether-connectivity` and
//! `aether-audio`, surfaces in `aether-shell`. Nothing here depends on another workspace crate.

use std::fmt;
use std::sync::atomic::{compiler_fence, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::TileCmd;

// ---------------------------------------------------------------------------------------------
// SecretString
// ---------------------------------------------------------------------------------------------

/// A UTF-16 secret (Wi-Fi key) that is never printed and is wiped when dropped.
///
/// - `Debug` prints `<redacted>`; there is no `Display` and no serde.
/// - Every buffer this type owns is overwritten with volatile zero writes on drop. Buffers are
///   allocated at their exact length, so no reallocation leaves an unwiped copy behind.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct SecretString(Box<[u16]>);

impl SecretString {
    /// Encodes `s` as UTF-16. The caller still owns (and should drop quickly) the `&str` source.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        let n = s.encode_utf16().count();
        let mut v = Vec::with_capacity(n);
        v.extend(s.encode_utf16());
        Self::from_exact(v)
    }

    /// Takes ownership of UTF-16 units (for example from an edit field).
    pub fn from_utf16(units: &[u16]) -> Self {
        Self(units.into())
    }

    fn from_exact(v: Vec<u16>) -> Self {
        debug_assert_eq!(v.len(), v.capacity());
        Self(v.into_boxed_slice())
    }

    pub fn as_utf16(&self) -> &[u16] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Number of UTF-16 units.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Appends `ch`; the previous buffer is wiped.
    pub fn push_char(&mut self, ch: char) {
        let mut buf = [0u16; 2];
        let add = ch.encode_utf16(&mut buf);
        let mut v = Vec::with_capacity(self.0.len() + add.len());
        v.extend_from_slice(&self.0);
        v.extend_from_slice(add);
        buf.iter_mut().for_each(wipe);
        *self = Self::from_exact(v);
    }

    /// Removes the last character (a whole surrogate pair); the previous buffer is wiped.
    pub fn pop_char(&mut self) {
        let mut keep = self.0.len().saturating_sub(1);
        if keep > 0 && (0xDC00..=0xDFFF).contains(&self.0[keep]) && (0xD800..=0xDBFF).contains(&self.0[keep - 1]) {
            keep -= 1;
        }
        *self = Self::from_utf16(&self.0[..keep]);
    }
}

fn wipe(u: &mut u16) {
    // SAFETY: `u` is a valid, aligned, exclusive reference.
    unsafe { std::ptr::write_volatile(u, 0) };
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.iter_mut().for_each(wipe);
        compiler_fence(Ordering::SeqCst);
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

// ---------------------------------------------------------------------------------------------
// Quick Action
// ---------------------------------------------------------------------------------------------

/// What the center Quick Action pill opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickActionKind {
    Captures,
    Lens,
    Clipboard,
    Files,
    Media,
    Notes,
}

impl QuickActionKind {
    pub const ALL: [QuickActionKind; 6] = [Self::Captures, Self::Lens, Self::Clipboard, Self::Files, Self::Media, Self::Notes];

    /// Serialized key (also used in `usage.json`).
    pub const fn key(self) -> &'static str {
        match self {
            Self::Captures => "captures",
            Self::Lens => "lens",
            Self::Clipboard => "clipboard",
            Self::Files => "files",
            Self::Media => "media",
            Self::Notes => "notes",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.key() == key)
    }
}

/// `[bar_layout] quick_action`: `auto` follows the usage engine, a kind pins it, `none` hides the pill.
///
/// Lenient like `BarModuleId`: a value written by a newer build loads as [`QuickActionPref::Unknown`],
/// behaves as `Auto`, and is written back verbatim, so the config never becomes unparseable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub enum QuickActionPref {
    #[default]
    Auto,
    Captures,
    Lens,
    Clipboard,
    Files,
    Media,
    Notes,
    None,
    Unknown(String),
}

impl QuickActionPref {
    pub fn from_key(key: &str) -> Self {
        match key {
            "auto" => Self::Auto,
            "none" => Self::None,
            other => QuickActionKind::from_key(other).map_or_else(|| Self::Unknown(other.to_owned()), Self::pinned),
        }
    }

    pub fn key(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::None => "none",
            Self::Unknown(s) => s,
            other => other.kind().map_or("auto", QuickActionKind::key),
        }
    }

    pub const fn pinned(kind: QuickActionKind) -> Self {
        match kind {
            QuickActionKind::Captures => Self::Captures,
            QuickActionKind::Lens => Self::Lens,
            QuickActionKind::Clipboard => Self::Clipboard,
            QuickActionKind::Files => Self::Files,
            QuickActionKind::Media => Self::Media,
            QuickActionKind::Notes => Self::Notes,
        }
    }

    /// The pinned kind, if any (`Auto`, `None` and `Unknown` have none).
    pub const fn kind(&self) -> Option<QuickActionKind> {
        match self {
            Self::Captures => Some(QuickActionKind::Captures),
            Self::Lens => Some(QuickActionKind::Lens),
            Self::Clipboard => Some(QuickActionKind::Clipboard),
            Self::Files => Some(QuickActionKind::Files),
            Self::Media => Some(QuickActionKind::Media),
            Self::Notes => Some(QuickActionKind::Notes),
            Self::Auto | Self::None | Self::Unknown(_) => None,
        }
    }

    /// Whether the usage engine picks the kind (`Auto`, or an unknown value from a newer build).
    pub const fn is_auto(&self) -> bool {
        matches!(self, Self::Auto | Self::Unknown(_))
    }

    /// Whether the pill is hidden.
    pub const fn is_hidden(&self) -> bool {
        matches!(self, Self::None)
    }
}

impl Serialize for QuickActionPref {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.serialize_str(self.key())
    }
}

impl<'de> Deserialize<'de> for QuickActionPref {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct V;
        impl serde::de::Visitor<'_> for V {
            type Value = QuickActionPref;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a quick action name")
            }

            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<QuickActionPref, E> {
                Ok(QuickActionPref::from_key(v))
            }
        }
        de.deserialize_str(V)
    }
}

// ---------------------------------------------------------------------------------------------
// Control Center pages, Wi-Fi, Bluetooth, power
// ---------------------------------------------------------------------------------------------

/// Control Center drill-down page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CcPage {
    #[default]
    Main,
    WiFi,
    Bluetooth,
    Sound,
    Display,
    Power,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiSecurity {
    Open,
    Wpa2Psk,
    Wpa3Sae,
    /// 802.1X: connecting is a tertiary `ms-settings:` exit.
    Enterprise,
    Other,
}

impl WifiSecurity {
    /// Whether connecting needs a key typed in the Control Center.
    pub const fn needs_key(self) -> bool {
        matches!(self, Self::Wpa2Psk | Self::Wpa3Sae)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: Box<str>,
    /// Signal quality `0..=100`.
    pub signal: u8,
    pub security: WifiSecurity,
    /// A saved profile exists.
    pub known: bool,
    pub connected: bool,
}

/// Why a Wi-Fi list may be empty.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum WifiListState {
    #[default]
    Ok,
    RadioOff,
    /// Windows 11 24H2+ location gate: listing needs location access.
    LocationDenied,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BtKind {
    Audio,
    Input,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtDevice {
    /// Stable device id passed back in `ControlCommand::BtConnect`.
    pub id: Box<str>,
    pub name: Box<str>,
    pub kind: BtKind,
    pub connected: bool,
    /// Battery `0..=100` when the device reports it.
    pub battery: Option<u8>,
    /// Connect/disconnect is supported from the Control Center (audio endpoints).
    pub can_connect: bool,
}

/// A GUID as one 128-bit value, laid out like `windows::core::GUID::from_u128`
/// (`data1` in the top 32 bits, `data4` in the low 64).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Guid128(pub u128);

impl Guid128 {
    pub const fn from_fields(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        Self(((data1 as u128) << 96) | ((data2 as u128) << 80) | ((data3 as u128) << 64) | u64::from_be_bytes(data4) as u128)
    }

    pub const fn data1(self) -> u32 {
        (self.0 >> 96) as u32
    }

    pub const fn data2(self) -> u16 {
        (self.0 >> 80) as u16
    }

    pub const fn data3(self) -> u16 {
        (self.0 >> 64) as u16
    }

    pub const fn data4(self) -> [u8; 8] {
        (self.0 as u64).to_be_bytes()
    }
}

impl fmt::Display for Guid128 {
    /// `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` (lower case).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let v = self.0;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            (v >> 96) as u32,
            (v >> 80) as u16,
            (v >> 64) as u16,
            (v >> 48) as u16,
            v & 0xFFFF_FFFF_FFFF
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerPlan {
    pub guid: Guid128,
    pub name: Box<str>,
    pub active: bool,
}

/// Windows 11 power mode overlay (Settings ▸ Power ▸ Power mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerMode {
    BestEfficiency,
    Balanced,
    BestPerformance,
}

// ---------------------------------------------------------------------------------------------
// Tray, Windows key policy
// ---------------------------------------------------------------------------------------------

/// One notification-area icon read through UI Automation. Names are never logged or persisted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayItem {
    /// Stable key for this session (hash of exe + UID), passed back to `invoke`.
    pub key: u64,
    pub name: Box<str>,
    /// Executable file name, when the registry join matched.
    pub exe: Option<Box<str>>,
    /// `IconSnapshot` PNG bytes (<= 64 KB) from the registry, when present.
    pub icon_png: Option<Arc<[u8]>>,
    /// Shown on the Windows taskbar (not in the overflow).
    pub promoted: bool,
    /// UIA `InvokePattern` is available.
    pub invokable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayState {
    Live(Vec<TrayItem>),
    /// No Explorer tray, UIA busy or timed out: surfaces fall back to TrayPeek.
    Unavailable,
}

/// Read-only Explorer policy that affects Win-key chords (`NoWinKeys`, `DisabledHotkeys`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WinKeysPolicy {
    pub hkcu_no_win_keys: bool,
    pub hklm_no_win_keys: bool,
    /// Raw `DisabledHotkeys` characters (each disables `Win+<char>`).
    pub disabled_hotkeys: Box<str>,
}

impl WinKeysPolicy {
    /// Explorer ignores Win chords (synthetic Win+N included).
    pub const fn no_win_keys(&self) -> bool {
        self.hkcu_no_win_keys || self.hklm_no_win_keys
    }
}

// ---------------------------------------------------------------------------------------------
// Shell chords and the OSD (WM_APP_CHORD / WM_APP_OSD payloads)
// ---------------------------------------------------------------------------------------------

/// A keyboard chord the low-level hook routes to AetherShell (posted as `WM_APP_CHORD` wparam).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ShellChord {
    AppMenu = 1,
    Spotlight,
    ControlCenter,
    Today,
    Clipboard,
    LensCapture,
    ShowDesktop,
    WindowPicker,
    PowerUserMenu,
    DockItem1,
    DockItem2,
    DockItem3,
    DockItem4,
    DockItem5,
    DockItem6,
    DockItem7,
    DockItem8,
    DockItem9,
    VolumeUp,
    VolumeDown,
    VolumeMute,
    MediaPlayPause,
    MediaNext,
    MediaPrev,
    /// v6.0: Win+I (`apps.settings_win_i`).
    Settings,
    /// v6.0: Win+Alt+Left (`wm.tiling_chords`).
    TileLeft,
    /// v6.0: Win+Alt+Right.
    TileRight,
    /// v6.0: Win+Alt+Up (top half).
    TileUp,
    /// v6.0: Win+Alt+Down (bottom half).
    TileDown,
    /// v6.0: Win+Alt+C.
    TileCenter,
    /// v6.0: Win+Alt+F.
    TileMax,
    /// Win+T (`desktop.shell_chords`): keyboard focus on the Dock, then the next app.
    DockFocus,
}

impl ShellChord {
    pub const ALL: [ShellChord; 32] = [
        Self::AppMenu,
        Self::Spotlight,
        Self::ControlCenter,
        Self::Today,
        Self::Clipboard,
        Self::LensCapture,
        Self::ShowDesktop,
        Self::WindowPicker,
        Self::PowerUserMenu,
        Self::DockItem1,
        Self::DockItem2,
        Self::DockItem3,
        Self::DockItem4,
        Self::DockItem5,
        Self::DockItem6,
        Self::DockItem7,
        Self::DockItem8,
        Self::DockItem9,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::VolumeMute,
        Self::MediaPlayPause,
        Self::MediaNext,
        Self::MediaPrev,
        Self::Settings,
        Self::TileLeft,
        Self::TileRight,
        Self::TileUp,
        Self::TileDown,
        Self::TileCenter,
        Self::TileMax,
        Self::DockFocus,
    ];

    pub const fn to_wparam(self) -> usize {
        self as u8 as usize
    }

    pub fn from_wparam(w: usize) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.to_wparam() == w)
    }

    /// `DockItem1..=DockItem9` -> `0..=8`.
    pub const fn dock_index(self) -> Option<u8> {
        let v = self as u8;
        let first = Self::DockItem1 as u8;
        if v >= first && v <= Self::DockItem9 as u8 {
            Some(v - first)
        } else {
            None
        }
    }

    /// `TileLeft..=TileMax` -> the tiling target.
    pub const fn tile_cmd(self) -> Option<TileCmd> {
        match self {
            Self::TileLeft => Some(TileCmd::Left),
            Self::TileRight => Some(TileCmd::Right),
            Self::TileUp => Some(TileCmd::Top),
            Self::TileDown => Some(TileCmd::Bottom),
            Self::TileCenter => Some(TileCmd::Center),
            Self::TileMax => Some(TileCmd::Max),
            _ => None,
        }
    }

    /// `0..=8` -> `DockItem1..=DockItem9`.
    pub fn dock_item(index: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.dock_index() == Some(index))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum OsdKind {
    Volume = 0,
    Mute,
    Brightness,
    Quiet,
    Media,
}

impl OsdKind {
    pub const ALL: [OsdKind; 5] = [Self::Volume, Self::Mute, Self::Brightness, Self::Quiet, Self::Media];
}

/// One OSD update, packed into the `WM_APP_OSD` wparam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OsdMsg {
    pub kind: OsdKind,
    /// `0..=100`.
    pub pct: u8,
    pub muted: bool,
    /// Changed outside AetherShell (hardware keys, another app).
    pub external: bool,
}

impl OsdMsg {
    const MUTED: usize = 1 << 16;
    const EXTERNAL: usize = 1 << 17;

    /// Bits `0..8` kind, `8..16` pct (clamped to 100), bit 16 muted, bit 17 external.
    pub fn pack(self) -> usize {
        (self.kind as u8 as usize)
            | (usize::from(self.pct.min(100)) << 8)
            | if self.muted { Self::MUTED } else { 0 }
            | if self.external { Self::EXTERNAL } else { 0 }
    }

    /// Inverse of [`OsdMsg::pack`]; unknown kinds, `pct > 100` or stray bits read as `None`.
    pub fn unpack(w: usize) -> Option<Self> {
        if w >> 18 != 0 {
            return None;
        }
        let kind = OsdKind::ALL.into_iter().find(|k| *k as u8 as usize == w & 0xFF)?;
        let pct = ((w >> 8) & 0xFF) as u8;
        (pct <= 100).then_some(Self { kind, pct, muted: w & Self::MUTED != 0, external: w & Self::EXTERNAL != 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_string_redacts_edits_and_compares() {
        let mut s = SecretString::from_str("p\u{e4}ss\u{1F511}");
        assert_eq!(format!("{s:?}"), "<redacted>");
        assert_eq!(format!("{:?}", Some(s.clone())), "Some(<redacted>)");
        assert_eq!(s.len(), 6);
        assert_eq!(String::from_utf16(s.as_utf16()).unwrap(), "p\u{e4}ss\u{1F511}");
        s.pop_char();
        assert_eq!(s, SecretString::from_str("p\u{e4}ss"));
        s.push_char('\u{1F511}');
        s.push_char('x');
        assert_eq!(String::from_utf16(s.as_utf16()).unwrap(), "p\u{e4}ss\u{1F511}x");
        let mut e = SecretString::default();
        assert!(e.is_empty());
        e.pop_char();
        assert!(e.is_empty());
        assert_eq!(SecretString::from_utf16(&[0x61]), SecretString::from_str("a"));
    }

    #[test]
    fn quick_action_pref_is_lenient_and_roundtrips() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct W {
            q: QuickActionPref,
        }
        for key in ["auto", "captures", "lens", "clipboard", "files", "media", "notes", "none", "sparkles"] {
            let w: W = toml::from_str(&format!("q = \"{key}\"")).unwrap();
            assert_eq!(w.q.key(), key);
            assert_eq!(toml::to_string(&w).unwrap().trim(), format!("q = \"{key}\""));
        }
        let unknown = QuickActionPref::from_key("sparkles");
        assert_eq!(unknown, QuickActionPref::Unknown("sparkles".into()));
        assert!(unknown.is_auto() && unknown.kind().is_none() && !unknown.is_hidden());
        assert!(QuickActionPref::None.is_hidden());
        for k in QuickActionKind::ALL {
            assert_eq!(QuickActionPref::pinned(k).kind(), Some(k));
            assert_eq!(QuickActionKind::from_key(k.key()), Some(k));
            assert_eq!(serde_json::to_string(&k).unwrap(), format!("\"{}\"", k.key()));
        }
        assert!(toml::from_str::<W>("q = 3").is_err());
    }

    #[test]
    fn shell_chord_wparam_roundtrips() {
        for (i, c) in ShellChord::ALL.into_iter().enumerate() {
            assert_eq!(c.to_wparam(), i + 1);
            assert_eq!(ShellChord::from_wparam(c.to_wparam()), Some(c));
        }
        assert_eq!(ShellChord::from_wparam(0), None);
        assert_eq!(ShellChord::from_wparam(33), None);
        assert_eq!(ShellChord::ALL.len(), 32);
        for w in 1..=32 {
            assert_eq!(ShellChord::from_wparam(w).map(ShellChord::to_wparam), Some(w));
        }
        assert_eq!(ShellChord::Settings.to_wparam(), 25);
        assert_eq!((ShellChord::TileLeft.to_wparam(), ShellChord::TileMax.to_wparam()), (26, 31));
        let tiles: Vec<_> = ShellChord::ALL.into_iter().filter_map(ShellChord::tile_cmd).collect();
        assert_eq!(tiles, [TileCmd::Left, TileCmd::Right, TileCmd::Top, TileCmd::Bottom, TileCmd::Center, TileCmd::Max]);
        assert_eq!(ShellChord::Settings.tile_cmd(), None);
        assert_eq!(ShellChord::Settings.dock_index(), None);
        assert_eq!(ShellChord::DockItem1.dock_index(), Some(0));
        assert_eq!(ShellChord::DockItem9.dock_index(), Some(8));
        assert_eq!(ShellChord::VolumeUp.dock_index(), None);
        assert_eq!(ShellChord::dock_item(4), Some(ShellChord::DockItem5));
        assert_eq!(ShellChord::dock_item(9), None);
    }

    #[test]
    fn osd_msg_packs_and_rejects_garbage() {
        for kind in OsdKind::ALL {
            for (pct, muted, external) in [(0, false, false), (100, true, true), (42, false, true)] {
                let m = OsdMsg { kind, pct, muted, external };
                assert_eq!(OsdMsg::unpack(m.pack()), Some(m));
            }
        }
        let clamped = OsdMsg { kind: OsdKind::Volume, pct: 250, muted: false, external: false };
        assert_eq!(OsdMsg::unpack(clamped.pack()).unwrap().pct, 100);
        assert_eq!(OsdMsg::unpack(9), None);
        assert_eq!(OsdMsg::unpack(101 << 8), None);
        assert_eq!(OsdMsg::unpack(1 << 20), None);
    }

    #[test]
    fn guid128_fields_and_display() {
        // Balanced power scheme.
        let g = Guid128::from_fields(0x381b4222, 0xf694, 0x41f0, [0x96, 0x85, 0xff, 0x5b, 0xb2, 0x60, 0xdf, 0x2e]);
        assert_eq!(g.to_string(), "381b4222-f694-41f0-9685-ff5bb260df2e");
        assert_eq!((g.data1(), g.data2(), g.data3(), g.data4()), (0x381b4222, 0xf694, 0x41f0, [0x96, 0x85, 0xff, 0x5b, 0xb2, 0x60, 0xdf, 0x2e]));
        assert_eq!(g, Guid128(0x381b4222_f694_41f0_9685_ff5bb260df2e));
    }

    #[test]
    fn small_helpers() {
        assert!(WifiSecurity::Wpa2Psk.needs_key() && !WifiSecurity::Open.needs_key() && !WifiSecurity::Enterprise.needs_key());
        let p = WinKeysPolicy { hklm_no_win_keys: true, ..Default::default() };
        assert!(p.no_win_keys() && !WinKeysPolicy::default().no_win_keys());
        assert_eq!(CcPage::default(), CcPage::Main);
        assert_eq!(WifiListState::default(), WifiListState::Ok);
    }
}
