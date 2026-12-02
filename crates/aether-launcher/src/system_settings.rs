//! Windows settings catalog and typed OS controls, searchable from plain queries (no `>` prefix).

use std::path::PathBuf;

use aether_types::{LauncherAction, LauncherCategory, LauncherItem};

use crate::commands::name_score;

/// Cap on catalog hits per query so broad words ("privacy") leave room for apps and files.
const MAX_CATALOG_HITS: usize = 8;
/// Apps win ties against equally well matching settings.
const SETTING_PENALTY: i32 = 40;
/// Extra penalty for a hit through an alias instead of the title.
const ALIAS_PENALTY: i32 = 20;
/// Score when the words match, but only out of order or spread over title and aliases.
const LOOSE_SCORE: i32 = 120;
/// A control with a complete, valid argument (`scroll 6`).
const EXACT_CONTROL: i32 = 3000;
/// Presets of a fully typed control (`scroll`).
const PRESET_CONTROL: i32 = 1600;
/// Presets of a partially typed control (`scr`).
const PARTIAL_CONTROL: i32 = 160;

const SCROLL_PRESETS: [u32; 5] = [1, 3, 6, 10, u32::MAX];
const SPEED_PRESETS: [u32; 4] = [6, 10, 14, 18];
/// Rates offered when the adapter reports no modes.
const REFRESH_PRESETS: [u32; 5] = [240, 165, 144, 120, 60];

const SCROLL_PHRASES: &[&str] =
    &["scroll", "scroll speed", "mouse scroll", "mouse scroll speed", "scroll lines", "wheel speed"];
const SPEED_PHRASES: &[&str] = &["mouse speed", "pointer speed", "cursor speed", "mouse pointer speed"];
const REFRESH_PHRASES: &[&str] = &["refresh", "refresh rate", "display refresh", "display refresh rate"];
const PRECISION_PHRASES: &[&str] = &[
    "pointer precision",
    "enhance pointer precision",
    "mouse accel",
    "mouse acceleration",
    "toggle mouse acceleration",
];
const THEME_PHRASES: &[&str] =
    &["dark mode", "light mode", "toggle theme", "windows theme", "dark theme", "light theme", "toggle windows theme"];

/// One settings page, control panel applet or management console.
pub struct SettingEntry {
    pub title: &'static str,
    /// `ms-settings:` URI, or a bare `.cpl` / `.msc` file name in System32.
    pub uri: &'static str,
    /// Lowercase alternative names.
    pub aliases: &'static [&'static str],
}

macro_rules! entry {
    ($title:literal, $uri:literal $(, $alias:literal)*) => {
        SettingEntry { title: $title, uri: $uri, aliases: &[$($alias),*] }
    };
}

/// Settings targets. Every URI below is registered in the Settings binaries of Build 26300, and
/// every `.cpl` / `.msc` exists in its System32 (Pro edition).
pub const CATALOG: &[SettingEntry] = &[
    // System
    entry!("Display", "ms-settings:display", "screen resolution", "monitor", "brightness", "scale", "hdr"),
    entry!("Advanced Display", "ms-settings:display-advanced", "refresh rate", "monitor hz"),
    entry!("Graphics Settings", "ms-settings:display-advancedgraphics", "gpu preference", "hags", "vrr"),
    entry!("Night Light", "ms-settings:nightlight", "blue light", "nightlight"),
    entry!("Sound", "ms-settings:sound", "audio", "volume", "speakers", "headphones"),
    entry!("Volume Mixer", "ms-settings:apps-volume", "app volume", "per app audio"),
    entry!("Sound Devices", "ms-settings:sound-devices", "audio devices", "microphone devices"),
    entry!("Notifications", "ms-settings:notifications", "toasts", "banners"),
    entry!("Do Not Disturb", "ms-settings:quiethours", "focus assist", "quiet hours", "dnd"),
    entry!("Power & Battery", "ms-settings:powersleep", "sleep", "screen timeout", "power mode"),
    entry!("Battery Saver", "ms-settings:batterysaver", "energy saver"),
    entry!("Energy Recommendations", "ms-settings:energyrecommendations", "carbon"),
    entry!("Storage", "ms-settings:storagesense", "storage sense", "disk space", "free space"),
    entry!("Disks & Volumes", "ms-settings:disksandvolumes", "partitions"),
    entry!("Cleanup Recommendations", "ms-settings:storagerecommendations", "temporary files", "disk cleanup"),
    entry!("Default Save Locations", "ms-settings:savelocations", "where new content is saved"),
    entry!("Multitasking", "ms-settings:multitasking", "snap windows", "virtual desktops", "alt tab"),
    entry!("Projecting to this PC", "ms-settings:project", "wireless display", "miracast"),
    entry!("Remote Desktop", "ms-settings:remotedesktop", "rdp"),
    entry!("Clipboard", "ms-settings:clipboard", "clipboard history", "clipboard sync"),
    entry!("Nearby Sharing", "ms-settings:crossdevice", "cross device", "share across devices"),
    entry!("About This PC", "ms-settings:about", "system info", "pc name", "rename pc", "specs"),
    entry!("For Developers", "ms-settings:developers", "developer mode", "sudo"),
    entry!("Recovery", "ms-settings:recovery", "reset pc", "advanced startup"),
    entry!("Troubleshoot", "ms-settings:troubleshoot", "troubleshooter", "fix problems"),
    entry!("Activation", "ms-settings:activation", "product key", "license"),
    entry!("Optional Features", "ms-settings:optionalfeatures", "windows features"),
    // Bluetooth & devices
    entry!("Bluetooth", "ms-settings:bluetooth", "pair device", "bt"),
    entry!("Connected Devices", "ms-settings:connecteddevices", "devices"),
    entry!("Printers & Scanners", "ms-settings:printers", "printer"),
    entry!("Mouse", "ms-settings:mousetouchpad", "mouse buttons", "scroll wheel", "touchpad"),
    entry!("Touchpad", "ms-settings:devices-touchpad", "gestures"),
    entry!("Pen & Windows Ink", "ms-settings:pen", "stylus"),
    entry!("Typing", "ms-settings:typing", "autocorrect", "text suggestions"),
    entry!("AutoPlay", "ms-settings:autoplay", "removable drive"),
    entry!("USB", "ms-settings:usb", "usb notifications"),
    entry!("Cameras", "ms-settings:camera", "webcam"),
    entry!("Mobile Devices", "ms-settings:mobile-devices", "phone link"),
    // Network
    entry!("Network & Internet", "ms-settings:network-status", "internet", "network status"),
    entry!("Wi-Fi", "ms-settings:network-wifi", "wifi", "wireless"),
    entry!("Ethernet", "ms-settings:network-ethernet", "wired", "dns", "ip address"),
    entry!("VPN", "ms-settings:network-vpn", "virtual private network"),
    entry!("Mobile Hotspot", "ms-settings:network-mobilehotspot", "tethering"),
    entry!("Airplane Mode", "ms-settings:network-airplanemode", "flight mode"),
    entry!("Proxy", "ms-settings:network-proxy", "proxy server"),
    entry!("Advanced Network", "ms-settings:network-advancedsettings", "network reset", "adapters", "data usage"),
    // Personalization
    entry!("Personalization", "ms-settings:personalization", "customize windows"),
    entry!("Background", "ms-settings:personalization-background", "wallpaper"),
    entry!("Colors", "ms-settings:colors", "accent color", "transparency"),
    entry!("Themes", "ms-settings:themes", "desktop icons"),
    entry!("Lock Screen", "ms-settings:lockscreen", "lockscreen", "screen saver"),
    entry!("Taskbar", "ms-settings:taskbar", "system tray", "taskbar alignment"),
    entry!("Start Menu", "ms-settings:personalization-start", "start layout"),
    entry!("Fonts", "ms-settings:fonts", "install font"),
    // Apps
    entry!("Installed Apps", "ms-settings:appsfeatures", "uninstall", "apps and features", "add or remove programs"),
    entry!("Startup Apps", "ms-settings:startupapps", "autostart", "run at login"),
    entry!("Default Apps", "ms-settings:defaultapps", "file associations", "default browser"),
    entry!("Video Playback", "ms-settings:videoplayback", "hdr video"),
    // Accounts. `accounts-yourinfo` is not a registered page; the real one is `yourinfo`.
    entry!("Your Info", "ms-settings:yourinfo", "accounts", "account picture", "accounts-yourinfo"),
    entry!("Sign-in Options", "ms-settings:signinoptions", "windows hello", "pin", "password", "fingerprint"),
    entry!("Email & Accounts", "ms-settings:emailandaccounts", "mail account"),
    entry!("Other Users", "ms-settings:otherusers", "add user", "family"),
    entry!("Windows Backup", "ms-settings:backup", "sync settings", "onedrive backup"),
    // Time, language & gaming
    entry!("Date & Time", "ms-settings:dateandtime", "clock", "time zone", "sync time"),
    entry!("Language & Region", "ms-settings:regionlanguage", "keyboard layout", "display language", "locale"),
    entry!("Speech", "ms-settings:speech", "voice", "text to speech"),
    entry!("Game Mode", "ms-settings:gaming-gamemode", "gaming"),
    entry!("Game Bar", "ms-settings:gaming-gamebar", "xbox game bar", "gamebar"),
    entry!("Game Captures", "ms-settings:gaming-gamedvr", "game dvr", "background recording"),
    // Accessibility
    entry!("Text Size & Visual Effects", "ms-settings:easeofaccess-visualeffects", "animation effects", "scrollbars"),
    entry!("Mouse Pointer Style", "ms-settings:easeofaccess-mousepointer", "cursor size", "pointer color"),
    entry!("Accessibility Keyboard", "ms-settings:easeofaccess-keyboard", "sticky keys", "filter keys"),
    entry!("Magnifier", "ms-settings:easeofaccess-magnifier", "zoom"),
    entry!("Narrator", "ms-settings:easeofaccess-narrator", "screen reader"),
    entry!("Color Filters", "ms-settings:easeofaccess-colorfilter", "color blind", "grayscale"),
    entry!("Contrast Themes", "ms-settings:easeofaccess-highcontrast", "high contrast"),
    // Privacy, security & update
    entry!("Privacy & Security", "ms-settings:privacy", "privacy"),
    entry!("Windows Security", "ms-settings:windowsdefender", "defender", "antivirus", "virus protection"),
    entry!("Microphone Privacy", "ms-settings:privacy-microphone", "mic permission"),
    entry!("Camera Privacy", "ms-settings:privacy-webcam", "webcam permission"),
    entry!("Location Privacy", "ms-settings:privacy-location", "gps", "location permission"),
    entry!("Diagnostics & Feedback", "ms-settings:privacy-feedback", "telemetry"),
    entry!("Search Permissions", "ms-settings:search-permissions", "safe search", "search history"),
    entry!("Find My Device", "ms-settings:findmydevice", "lost device"),
    entry!("Device Encryption", "ms-settings:deviceencryption", "bitlocker"),
    entry!("Windows Update", "ms-settings:windowsupdate", "check for updates"),
    entry!("Update History", "ms-settings:windowsupdate-history", "installed updates"),
    entry!("Windows Insider Program", "ms-settings:windowsinsider", "preview builds", "canary"),
    // Control panel applets
    entry!("Network Connections", "ncpa.cpl", "network adapters", "ncpa", "adapter settings"),
    entry!("Sound Control Panel", "mmsys.cpl", "mmsys", "playback devices", "recording devices"),
    entry!("Programs and Features", "appwiz.cpl", "appwiz", "uninstall a program"),
    entry!("Mouse Properties", "main.cpl", "pointer options", "main.cpl"),
    entry!("Power Options", "powercfg.cpl", "power plan", "powercfg", "high performance"),
    entry!("Internet Options", "inetcpl.cpl", "internet properties", "inetcpl"),
    entry!("System Properties", "sysdm.cpl", "environment variables", "sysdm", "page file", "performance options"),
    entry!("Date and Time (Classic)", "timedate.cpl", "timedate", "additional clocks"),
    entry!("Windows Firewall", "firewall.cpl", "firewall"),
    entry!("Game Controllers", "joy.cpl", "gamepad", "joystick", "calibrate controller"),
    // Management consoles
    entry!("Device Manager", "devmgmt.msc", "drivers", "devmgmt", "hardware"),
    entry!("Services", "services.msc", "windows services"),
    entry!("Disk Management", "diskmgmt.msc", "diskmgmt", "format drive", "partition"),
    entry!("Event Viewer", "eventvwr.msc", "eventvwr", "system logs", "crash logs"),
    entry!("Task Scheduler", "taskschd.msc", "taskschd", "scheduled tasks"),
    entry!("Group Policy Editor", "gpedit.msc", "gpedit", "local group policy"),
    entry!("Local Security Policy", "secpol.msc", "secpol"),
    entry!("Computer Management", "compmgmt.msc", "compmgmt"),
    entry!("Performance Monitor", "perfmon.msc", "perfmon", "performance counters"),
    entry!("Firewall with Advanced Security", "wf.msc", "firewall rules", "inbound rules"),
];

/// Refresh capabilities of one active display at its current resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayRates {
    /// GDI device name, e.g. `\\.\DISPLAY1`.
    pub device: String,
    pub width: u32,
    pub height: u32,
    pub current_hz: u32,
    /// Supported rates, highest first.
    pub rates: Vec<u32>,
}

/// Catalog entries and typed controls matching a plain query.
pub fn search(query: &str) -> Vec<LauncherItem> {
    search_with_displays(query, &display_rates)
}

/// Everyday Windows settings pages in menu order: `(title, uri, glyph)`. The App Menu's
/// "Windows" menu and the empty `#` query share this list.
pub const QUICK_PAGES: &[(&str, &str, char)] = &[
    ("Display", "ms-settings:display", '\u{E7F4}'),
    ("Sound", "ms-settings:sound", '\u{E767}'),
    ("Network", "ms-settings:network", '\u{E968}'),
    ("Bluetooth", "ms-settings:bluetooth", '\u{E702}'),
    ("Mouse", "ms-settings:mousetouchpad", '\u{E962}'),
    ("Apps", "ms-settings:appsfeatures", '\u{E71D}'),
    ("Windows Update", "ms-settings:windowsupdate", '\u{E895}'),
];

/// All of Windows Settings.
pub const ALL_SETTINGS: &str = "ms-settings:";

/// [`search`], or the [`QUICK_PAGES`] while fewer than two characters are typed (`#`).
pub fn search_or_quick(query: &str) -> Vec<LauncherItem> {
    if query.trim().chars().count() >= 2 {
        return search(query);
    }
    QUICK_PAGES
        .iter()
        .enumerate()
        .map(|(i, (title, uri, _))| {
            item(title.to_string(), "Windows Settings", 1000 - i as i32, LauncherAction::OpenSystemSetting(uri.to_string()))
        })
        .collect()
}

/// [`search`] with an injectable display source, consulted only by refresh-rate queries.
pub fn search_with_displays(query: &str, displays: &dyn Fn() -> Vec<DisplayRates>) -> Vec<LauncherItem> {
    let query = query.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    if query.chars().count() < 2 {
        return Vec::new();
    }
    let mut items = control_items(&query, displays);
    items.extend(catalog_items(&query));
    items
}

fn item(title: String, subtitle: impl Into<String>, score: i32, action: LauncherAction) -> LauncherItem {
    LauncherItem { title, subtitle: subtitle.into(), category: LauncherCategory::Settings, score, action }
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty())
}

/// `true` when `query` has words and every one of them starts a word of `phrase`.
fn covers(query: &str, phrase: &str) -> bool {
    words(query).next().is_some() && words(query).all(|q| words(phrase).any(|w| w.starts_with(q)))
}

/// Scores lowercase `phrase`; unlike raw fuzzy matching, scattered letters never match.
fn phrase_score(query: &str, phrase: &str) -> Option<i32> {
    covers(query, phrase).then(|| name_score(query, phrase).unwrap_or(0).max(LOOSE_SCORE))
}

fn best_phrase(query: &str, phrases: &[&str]) -> Option<i32> {
    phrases.iter().filter_map(|p| phrase_score(query, p)).max()
}

/// Drops filler from `wifi settings` / `open bluetooth`, unless nothing else remains.
fn without_filler(query: &str) -> String {
    let kept: Vec<_> = query.split(' ').filter(|w| !matches!(*w, "settings" | "setting" | "open")).collect();
    if kept.is_empty() {
        query.to_string()
    } else {
        kept.join(" ")
    }
}

fn entry_score(query: &str, entry: &SettingEntry) -> Option<i32> {
    let title = entry.title.to_lowercase();
    let by_title = phrase_score(query, &title);
    let by_alias = best_phrase(query, entry.aliases).map(|s| s - ALIAS_PENALTY);
    by_title.max(by_alias).or_else(|| {
        // Words may be spread over title, aliases and the target itself.
        let target = entry.uri.trim_start_matches("ms-settings:");
        covers(query, &format!("{title} {} {target}", entry.aliases.join(" "))).then_some(LOOSE_SCORE)
    })
}

fn catalog_items(query: &str) -> Vec<LauncherItem> {
    let stripped = without_filler(query);
    let mut items: Vec<_> = CATALOG
        .iter()
        .filter_map(|e| {
            let score = entry_score(query, e).max(entry_score(&stripped, e))? - SETTING_PENALTY;
            let kind = match e.uri.rsplit_once('.') {
                Some((_, "cpl")) => "Control Panel",
                Some((_, "msc")) => "Management console",
                _ => "Windows Settings",
            };
            Some(item(
                e.title.to_string(),
                format!("{kind}  ·  {}", e.uri),
                score,
                LauncherAction::OpenSystemSetting(e.uri.to_string()),
            ))
        })
        .collect();
    items.sort_by_key(|i| std::cmp::Reverse(i.score));
    items.truncate(MAX_CATALOG_HITS);
    items
}

/// How far a query has progressed into a control such as `scroll 6`.
#[derive(Debug, PartialEq, Eq)]
enum Input<'a> {
    /// Beginning of a control phrase.
    Partial,
    /// Complete phrase without an argument.
    Complete,
    Argument(&'a str),
}

fn parse_input<'a>(query: &'a str, phrases: &[&str]) -> Option<Input<'a>> {
    if phrases.contains(&query) {
        return Some(Input::Complete);
    }
    // `mouse` alone must not list every mouse preset, so multi-word phrases need their second word.
    let partial = |p: &&str| query.len() >= 3 && p.starts_with(query) && (query.contains(' ') || !p.contains(' '));
    if phrases.iter().any(partial) {
        return Some(Input::Partial);
    }
    // Longest phrase first, so `scroll speed 6` is not read as `scroll` + `speed 6`.
    phrases
        .iter()
        .filter_map(|p| Some((p.len(), query.strip_prefix(p)?.strip_prefix(' ')?)))
        .max_by_key(|(len, _)| *len)
        .map(|(_, arg)| Input::Argument(arg))
}

fn parse_in(arg: &str, range: std::ops::RangeInclusive<u32>) -> Option<u32> {
    arg.parse().ok().filter(|n| range.contains(n))
}

/// Items for a numeric control: the typed value, or presets when no argument was given.
fn value_items(
    input: Option<Input>,
    presets: &[u32],
    parse: impl Fn(&str) -> Option<u32>,
    build: impl Fn(u32, i32) -> LauncherItem,
) -> Vec<LauncherItem> {
    let base = match input {
        None => return Vec::new(),
        Some(Input::Argument(arg)) => return parse(arg).map(|n| build(n, EXACT_CONTROL)).into_iter().collect(),
        Some(Input::Complete) => PRESET_CONTROL,
        Some(Input::Partial) => PARTIAL_CONTROL,
    };
    presets.iter().enumerate().map(|(i, &n)| build(n, base - i as i32)).collect()
}

fn scroll_item(lines: u32, score: i32) -> LauncherItem {
    let title = match lines {
        u32::MAX => "Set mouse scroll to one screen (Page)".to_string(),
        1 => "Set mouse scroll to 1 line".to_string(),
        n => format!("Set mouse scroll to {n} lines"),
    };
    item(title, "Mouse wheel  ·  scroll <1-100 | page>", score, LauncherAction::AdjustMouseScroll(lines))
}

fn parse_scroll(arg: &str) -> Option<u32> {
    // Any beginning of `page` already means Page.
    if !arg.is_empty() && "page".starts_with(arg) {
        return Some(u32::MAX);
    }
    parse_in(arg, 1..=100)
}

fn speed_item(speed: u32, score: i32) -> LauncherItem {
    item(
        format!("Set pointer speed to {speed}"),
        "Mouse pointer  ·  mouse speed <1-20>, Windows default 10",
        score,
        LauncherAction::AdjustMouseSpeed(speed),
    )
}

fn control_items(query: &str, displays: &dyn Fn() -> Vec<DisplayRates>) -> Vec<LauncherItem> {
    let mut items = value_items(parse_input(query, SCROLL_PHRASES), &SCROLL_PRESETS, parse_scroll, scroll_item);
    items.extend(value_items(
        parse_input(query, SPEED_PHRASES),
        &SPEED_PRESETS,
        |arg| parse_in(arg, 1..=20),
        speed_item,
    ));
    if let Some(score) = best_phrase(query, PRECISION_PHRASES) {
        items.push(item(
            "Toggle Enhance Pointer Precision".into(),
            "Mouse acceleration on/off",
            score,
            LauncherAction::ToggleEnhancePointerPrecision,
        ));
    }
    if let Some(score) = best_phrase(query, THEME_PHRASES) {
        let subtitle = match windows_uses_light_theme() {
            Some(true) => "Windows theme  ·  currently Light, switches to Dark",
            Some(false) => "Windows theme  ·  currently Dark, switches to Light",
            None => "Windows theme",
        };
        items.push(item("Toggle Windows Dark/Light Theme".into(), subtitle, score, LauncherAction::ToggleWindowsTheme));
    }
    items.extend(refresh_items(query, displays));
    items
}

fn refresh_item(display: Option<&DisplayRates>, hz: u32, score: i32) -> LauncherItem {
    // An empty device means the primary display (no enumeration available).
    let (device, title, subtitle) = match display {
        None => (String::new(), format!("Set primary display to {hz} Hz"), "Display refresh rate".to_string()),
        Some(d) => {
            let name = d.device.trim_start_matches(r"\\.\");
            let note = if d.current_hz == hz {
                "current rate"
            } else if d.rates.contains(&hz) {
                "supported"
            } else {
                "not reported by this display, may be rejected"
            };
            let subtitle = format!("{}×{} @ {} Hz  ·  {note}", d.width, d.height, d.current_hz);
            (d.device.clone(), format!("Set {name} to {hz} Hz"), subtitle)
        }
    };
    item(title, subtitle, score, LauncherAction::SetDisplayRefresh { device, hz })
}

fn refresh_items(query: &str, displays: &dyn Fn() -> Vec<DisplayRates>) -> Vec<LauncherItem> {
    let Some(input) = parse_input(query, REFRESH_PHRASES) else { return Vec::new() };
    let base = match input {
        Input::Argument(arg) => {
            let Some(hz) = parse_in(arg.strip_suffix("hz").unwrap_or(arg).trim(), 24..=1000) else {
                return Vec::new();
            };
            let displays = displays();
            let supported: Vec<_> = displays.iter().filter(|d| d.rates.contains(&hz)).collect();
            if supported.is_empty() {
                // Displays come primary first.
                return vec![refresh_item(displays.first(), hz, EXACT_CONTROL)];
            }
            return supported
                .into_iter()
                .enumerate()
                .map(|(i, d)| refresh_item(Some(d), hz, EXACT_CONTROL - i as i32))
                .collect();
        }
        Input::Complete => PRESET_CONTROL,
        Input::Partial => PARTIAL_CONTROL,
    };
    let displays = displays();
    if displays.is_empty() {
        return REFRESH_PRESETS.iter().enumerate().map(|(i, &hz)| refresh_item(None, hz, base - i as i32)).collect();
    }
    // Round-robin by rate rank so every display keeps its fastest rates within the result cap.
    let count = displays.len();
    displays
        .iter()
        .enumerate()
        .flat_map(|(n, d)| {
            let rates: &[u32] = if d.rates.is_empty() { &REFRESH_PRESETS } else { &d.rates };
            rates.iter().enumerate().map(move |(i, &hz)| refresh_item(Some(d), hz, base - (i * count + n) as i32))
        })
        .collect()
}

/// Reads (never writes) the refresh rates of active displays at their current resolution, primary first.
pub fn display_rates() -> Vec<DisplayRates> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW, DISPLAY_DEVICE_ATTACHED_TO_DESKTOP,
        DISPLAY_DEVICE_PRIMARY_DEVICE, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_MODE,
    };

    let query_mode = |device: &HSTRING, mode: ENUM_DISPLAY_SETTINGS_MODE| {
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        // SAFETY: `dm` is a correctly sized output structure; the call only reads display state.
        unsafe { EnumDisplaySettingsW(device, mode, &mut dm) }.as_bool().then_some(dm)
    };

    let mut found = Vec::new();
    for index in 0.. {
        let mut dd = DISPLAY_DEVICEW { cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
        // SAFETY: `dd.cb` describes the output structure.
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut dd, 0) }.as_bool() {
            break;
        }
        if !dd.StateFlags.contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP) {
            continue;
        }
        let len = dd.DeviceName.iter().position(|&c| c == 0).unwrap_or(dd.DeviceName.len());
        let name = HSTRING::from_wide(&dd.DeviceName[..len]);
        let Some(current) = query_mode(&name, ENUM_CURRENT_SETTINGS) else { continue };
        let mut rates: Vec<u32> = (0..)
            .map_while(|i| query_mode(&name, ENUM_DISPLAY_SETTINGS_MODE(i)))
            .filter(|m| m.dmPelsWidth == current.dmPelsWidth && m.dmPelsHeight == current.dmPelsHeight)
            .map(|m| m.dmDisplayFrequency)
            // 0 and 1 stand for the hardware default rate.
            .filter(|&hz| hz > 1)
            .collect();
        rates.sort_unstable_by_key(|&hz| std::cmp::Reverse(hz));
        rates.dedup();
        found.push((
            !dd.StateFlags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE),
            DisplayRates {
                device: name.to_string_lossy(),
                width: current.dmPelsWidth,
                height: current.dmPelsHeight,
                current_hz: current.dmDisplayFrequency,
                rates,
            },
        ));
    }
    found.sort_by_key(|(secondary, _)| *secondary);
    found.into_iter().map(|(_, d)| d).collect()
}

/// Current Windows app theme; `None` when the registry value is absent.
fn windows_uses_light_theme() -> Option<bool> {
    use windows::core::w;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: DWORD-sized output buffer described by `size`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    (rc == ERROR_SUCCESS).then_some(value != 0)
}

/// Resolves an `OpenSystemSetting` payload to `(program, arguments)` for `ShellExecuteW`.
///
/// Only `ms-settings:` URIs and bare `.cpl` / `.msc` names are accepted; the latter open from System32
/// so a same-named file elsewhere is never picked up.
pub fn resolve_target(uri: &str) -> Option<(String, Option<String>)> {
    if let Some(page) = uri.strip_prefix("ms-settings:") {
        let valid = page.chars().all(|c| c.is_ascii_alphanumeric() || "-_?=&.".contains(c));
        return valid.then(|| (uri.to_string(), None));
    }
    let (stem, ext) = uri.rsplit_once('.')?;
    if stem.is_empty() || !stem.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) {
        return None;
    }
    let host = match ext {
        "cpl" => "control.exe",
        "msc" => "mmc.exe",
        _ => return None,
    };
    let system = system_dir();
    Some((system.join(host).display().to_string(), Some(format!("\"{}\"", system.join(uri).display()))))
}

fn system_dir() -> PathBuf {
    std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("System32")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use LauncherAction as A;

    fn displays() -> Vec<DisplayRates> {
        let mk = |n: u32, rates: &[u32]| DisplayRates {
            device: format!(r"\\.\DISPLAY{n}"),
            width: 2560,
            height: 1440,
            current_hz: 120,
            rates: rates.to_vec(),
        };
        vec![mk(1, &[280, 144, 120, 60]), mk(2, &[165, 144, 60])]
    }

    fn actions(query: &str) -> Vec<A> {
        let mut items = search_with_displays(query, &displays);
        items.sort_by_key(|i| std::cmp::Reverse(i.score));
        items.into_iter().map(|i| i.action).collect()
    }

    fn refresh(n: u32, hz: u32) -> A {
        A::SetDisplayRefresh { device: format!(r"\\.\DISPLAY{n}"), hz }
    }

    #[test]
    fn catalog_is_large_and_unique() {
        assert!(CATALOG.len() >= 50);
        let uris: HashSet<_> = CATALOG.iter().map(|e| e.uri).collect();
        assert_eq!(uris.len(), CATALOG.len());
        let titles: HashSet<_> = CATALOG.iter().map(|e| e.title.to_lowercase()).collect();
        assert_eq!(titles.len(), CATALOG.len());
        for e in CATALOG {
            assert!(resolve_target(e.uri).is_some(), "{}", e.uri);
            assert!(e.aliases.iter().all(|a| *a == a.to_lowercase()), "{}", e.title);
        }
    }

    #[test]
    fn every_entry_is_found_by_title_and_alias() {
        for e in CATALOG {
            let opens = A::OpenSystemSetting(e.uri.into());
            let found = actions(e.title);
            assert_eq!(found.iter().find(|a| matches!(a, A::OpenSystemSetting(_))), Some(&opens), "{}", e.title);
            for alias in e.aliases {
                assert!(actions(alias).contains(&opens), "{} via {alias}", e.title);
            }
        }
    }

    #[test]
    fn filler_words_and_loose_word_order_match() {
        for q in ["wifi settings", "open wifi", "Wi-Fi"] {
            assert_eq!(actions(q)[0], A::OpenSystemSetting("ms-settings:network-wifi".into()), "{q}");
        }
        for q in ["manager device", "devmgmt.msc"] {
            assert!(actions(q).contains(&A::OpenSystemSetting("devmgmt.msc".into())), "{q}");
        }
    }

    #[test]
    fn scattered_letters_and_short_queries_do_not_match() {
        for q in ["", "d", "metrics", "xyzzy", "&", "--"] {
            assert!(actions(q).is_empty(), "{q}");
        }
    }

    #[test]
    fn scroll_arguments_and_presets() {
        assert_eq!(actions("scroll page")[0], A::AdjustMouseScroll(u32::MAX));
        assert_eq!(search("scroll page")[0].title, "Set mouse scroll to one screen (Page)");
        for q in ["scroll 6", "Scroll  6", "mouse scroll 6", "scroll speed 6"] {
            assert_eq!(actions(q)[0], A::AdjustMouseScroll(6), "{q}");
        }
        assert_eq!(actions("scroll 100")[0], A::AdjustMouseScroll(100));
        for q in ["scroll 0", "scroll 101", "scroll -1", "scroll x", "scroll 4294967295"] {
            assert!(!actions(q).iter().any(|a| matches!(a, A::AdjustMouseScroll(_))), "{q}");
        }
        assert_eq!(actions("scroll")[..5], SCROLL_PRESETS.map(A::AdjustMouseScroll));
        assert_eq!(actions("scroll pa")[0], A::AdjustMouseScroll(u32::MAX));
        assert!(!actions("mouse").iter().any(|a| matches!(a, A::AdjustMouseScroll(_) | A::AdjustMouseSpeed(_))));
    }

    #[test]
    fn mouse_speed_arguments_and_presets() {
        for q in ["mouse speed 12", "pointer speed 12"] {
            assert_eq!(actions(q)[0], A::AdjustMouseSpeed(12), "{q}");
        }
        for q in ["mouse speed 0", "mouse speed 21"] {
            assert!(!actions(q).iter().any(|a| matches!(a, A::AdjustMouseSpeed(_))), "{q}");
        }
        assert_eq!(actions("mouse speed")[..4], SPEED_PRESETS.map(A::AdjustMouseSpeed));
    }

    #[test]
    fn toggles() {
        for q in ["pointer precision", "mouse accel", "enhance pointer precision"] {
            assert_eq!(actions(q)[0], A::ToggleEnhancePointerPrecision, "{q}");
        }
        for q in ["dark mode", "light mode", "toggle theme"] {
            assert_eq!(actions(q)[0], A::ToggleWindowsTheme, "{q}");
        }
    }

    #[test]
    fn refresh_targets_displays_supporting_the_rate() {
        assert_eq!(actions("refresh 144")[..2], [refresh(1, 144), refresh(2, 144)]);
        assert_eq!(actions("refresh rate 165hz")[0], refresh(2, 165));
        // Unsupported rates fall back to the primary display, flagged as unreported.
        let items = search_with_displays("refresh 75", &displays);
        assert_eq!(items[0].action, refresh(1, 75));
        assert!(items[0].subtitle.contains("not reported"));
        for q in ["refresh 5", "refresh 5000", "refresh ai"] {
            assert!(!actions(q).iter().any(|a| matches!(a, A::SetDisplayRefresh { .. })), "{q}");
        }
    }

    #[test]
    fn refresh_lists_rates_per_display_and_presets_without_enumeration() {
        assert_eq!(actions("refresh")[..4], [refresh(1, 280), refresh(2, 165), refresh(1, 144), refresh(2, 144)]);
        let hz: Vec<_> = search_with_displays("refresh", &Vec::new)
            .into_iter()
            .filter_map(|i| match i.action {
                A::SetDisplayRefresh { device, hz } if device.is_empty() => Some(hz),
                _ => None,
            })
            .collect();
        assert_eq!(hz, REFRESH_PRESETS);
    }

    #[test]
    fn display_enumeration_is_read_only_and_sane() {
        for d in display_rates() {
            assert!(d.device.starts_with(r"\\.\") && d.width > 0 && d.height > 0);
            assert!(d.rates.windows(2).all(|w| w[0] > w[1]));
        }
    }

    #[test]
    fn targets_resolve_into_system32_only() {
        assert_eq!(resolve_target("ms-settings:display"), Some(("ms-settings:display".into(), None)));
        let (host, args) = resolve_target("devmgmt.msc").unwrap();
        assert!(host.to_lowercase().ends_with(r"system32\mmc.exe"));
        assert!(args.unwrap().to_lowercase().ends_with("system32\\devmgmt.msc\""));
        assert!(resolve_target("main.cpl").unwrap().0.to_lowercase().ends_with(r"system32\control.exe"));
        for bad in ["calc.exe", r"C:\x\evil.cpl", r"..\evil.msc", "https://a.b", ".cpl", "", "ms-settings:a b"] {
            assert_eq!(resolve_target(bad), None, "{bad}");
        }
    }

    #[test]
    #[ignore = "depends on this machine's Windows edition"]
    fn live_applets_exist() {
        for e in CATALOG.iter().filter(|e| !e.uri.starts_with("ms-settings:")) {
            assert!(system_dir().join(e.uri).is_file(), "{}", e.uri);
        }
    }
}
