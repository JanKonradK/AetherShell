//! System ▸ Windows settings: a searchable catalog of Windows Settings categories.
//!
//! Every row is one of four kinds, and the kind is always visible:
//! - **Native**: a real Snow control over a per-user Windows preference (`aether_system::preferences`
//!   keys). A key that cannot be read hands off to its Windows page instead.
//! - **Snow**: opens Snow's own surface for it (Control Center pages, display modes, startup list).
//! - **Windows**: opens the matching Windows Settings page (`ms-settings:`).
//! - **Protected**: Windows keeps it behind its own account, security or administrator checks, so
//!   Snow only hands off and never imitates the page.
//!
//! Pure like the rest of `settings_ui`: drawing reads the [`WinPrefs`] snapshot in
//! [`SettingsState`]; [`apply`] changes one preference through a writer the window passes in.

use aether_ui::scene::{Align, FontRole, Rect};
use aether_ui::widgets::{Button, ButtonStyle, Segmented, Toggle, GLYPH_ADD};

use super::{Act, SettingsState, Ui, GROUP_GAP, ROW_PAD};

/// Live values of the native keys; a key missing here hands off to Windows instead.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct WinPrefs(pub Vec<(&'static str, i32)>);

impl WinPrefs {
    pub fn get(&self, key: &str) -> Option<i32> {
        self.0.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
    }

    pub fn set(&mut self, key: &'static str, value: i32) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((key, value)),
        }
    }
}

/// Reads every native key through `read` (values outside their range are dropped).
pub fn read_with(read: impl Fn(&str) -> Option<i32>) -> WinPrefs {
    let mut out = WinPrefs::default();
    for item in ITEMS {
        if let Kind::Native(p) = item.kind {
            if out.get(p.key).is_none() {
                if let Some(v) = read(p.key).filter(|v| (p.min..=p.max).contains(v)) {
                    out.set(p.key, v);
                }
            }
        }
    }
    out
}

/// Live snapshot (`aether_system::preferences::read`).
pub fn read_all() -> WinPrefs {
    read_with(aether_system::preferences::read)
}

/// Writes one key (`aether_system::preferences::write`); `false` when Windows refused.
pub fn write(key: &str, value: i32) -> bool {
    aether_system::preferences::write(key, value)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Toggle,
    /// `-` value `+`; `zero` names the minimum (e.g. "Off"); `skip` is a value stepping jumps over.
    Stepper { unit: &'static str, zero: Option<&'static str>, skip: Option<i32> },
    /// One label per value from `min`.
    Choice(&'static [&'static str]),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pref {
    pub key: &'static str,
    pub min: i32,
    pub max: i32,
    pub control: Control,
    /// Windows page opened when the value cannot be read.
    pub fallback: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Native(Pref),
    /// A `settings_window::press` id that opens Snow's own surface.
    Snow(&'static str),
    /// A Snow Settings section id.
    Section(&'static str),
    Windows(&'static str),
    Protected(&'static str),
}

pub struct Category {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
    pub summary: &'static str,
}

pub struct Item {
    pub id: &'static str,
    pub category: &'static str,
    /// Group header inside the category.
    pub group: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub keywords: &'static [&'static str],
    pub kind: Kind,
}

const fn cat(id: &'static str, label: &'static str, icon: &'static str, summary: &'static str) -> Category {
    Category { id, label, icon, summary }
}

pub static CATEGORIES: &[Category] = &[
    cat("system", "System", "\u{E7F8}", "Display, sound, notifications, power, storage"),
    cat("devices", "Bluetooth & devices", "\u{E702}", "Mouse, keyboard, printers, touchpad"),
    cat("network", "Network & internet", "\u{E701}", "Wi-Fi, Ethernet, VPN, hotspot, proxy"),
    cat("personalization", "Personalization", "\u{E790}", "Background, colors, lock screen, fonts"),
    cat("apps", "Apps", "\u{E71D}", "Installed apps, defaults, startup"),
    cat("accounts", "Accounts", "\u{E77B}", "Your info, sign-in, other users"),
    cat("time", "Time & language", "\u{E775}", "Date, region, typing, speech"),
    cat("gaming", "Gaming", "\u{E7FC}", "Game Mode, Game Bar, captures"),
    cat("accessibility", "Accessibility", "\u{E776}", "Motion, text, pointer, hearing, interaction"),
    cat("privacy", "Privacy & security", "\u{E72E}", "Windows Security, permissions, encryption"),
    cat("update", "Windows Update", "\u{E895}", "Updates, history, Insider"),
];

const fn item(
    id: &'static str,
    category: &'static str,
    group: &'static str,
    title: &'static str,
    description: &'static str,
    keywords: &'static [&'static str],
    kind: Kind,
) -> Item {
    Item { id, category, group, title, description, keywords, kind }
}

const fn native(key: &'static str, min: i32, max: i32, control: Control, fallback: &'static str) -> Kind {
    Kind::Native(Pref { key, min, max, control, fallback })
}

const MOUSE: &str = "ms-settings:mousetouchpad";
const KEYBOARD: &str = "ms-settings:easeofaccess-keyboard";
const DELAYS: &[&str] = &["Short", "Medium", "Long", "Longest"];
/// `aether_system::wallpaper::WallpaperFit::ALL` order.
const FITS: &[&str] = &["Fill", "Fit", "Stretch", "Tile", "Center", "Span"];

/// Every Windows row, in display order within its category and group.
pub static ITEMS: &[Item] = &[
    // ---- System ----
    item("system.display", "system", "", "Display", "Resolution, refresh rate and scale", &["monitor", "resolution", "refresh", "hz", "scale", "dpi", "screen"], Kind::Snow("win.display")),
    item("system.sound", "system", "", "Sound", "Output, input and volume", &["audio", "speakers", "microphone", "volume", "headphones"], Kind::Snow("win.sound")),
    item("system.notifications", "system", "", "Notifications", "Alerts from apps and the system", &["toast", "banners", "alerts", "do not disturb"], Kind::Windows("ms-settings:notifications")),
    item("system.focus", "system", "", "Focus", "Focus timer in Today", &["do not disturb", "concentration", "timer"], Kind::Snow("win.focus")),
    item("system.power", "system", "", "Power & battery", "Sleep, screen timeout, battery and power mode", &["power", "sleep", "battery", "timeout", "energy", "mode"], Kind::Snow("win.power")),
    item("system.storage", "system", "", "Storage", "Free space and Storage Sense", &["disk", "drive", "space", "cleanup", "storage sense"], Kind::Snow("win.storage")),
    item("system.multitasking", "system", "", "Multitasking", "Snap windows, desktops and Alt+Tab", &["snap", "virtual desktops", "alt+tab", "windows"], Kind::Windows("ms-settings:multitasking")),
    item("system.clipboard", "system", "", "Clipboard", "Clipboard history and sync", &["copy", "paste", "history", "win+v"], Kind::Windows("ms-settings:clipboard")),
    item("system.troubleshoot", "system", "", "Troubleshoot", "Recommended troubleshooters", &["fix", "problems", "repair"], Kind::Windows("ms-settings:troubleshoot")),
    item("system.about", "system", "", "About", "Device specifications and Windows edition", &["pc name", "specs", "version", "edition", "rename"], Kind::Snow("win.about")),
    item("system.remote_desktop", "system", "Protected by Windows", "Remote Desktop", "Allow remote connections to this PC", &["rdp", "remote", "connect"], Kind::Protected("ms-settings:remotedesktop")),
    item("system.activation", "system", "Protected by Windows", "Activation", "Product key and license", &["license", "product key", "activate"], Kind::Protected("ms-settings:activation")),
    item("system.recovery", "system", "Protected by Windows", "Recovery", "Reset this PC and advanced startup", &["reset", "restore", "advanced startup", "reinstall"], Kind::Protected("ms-settings:recovery")),
    // ---- Bluetooth & devices ----
    item("devices.bluetooth", "devices", "", "Bluetooth", "Pair and connect devices", &["pair", "headphones", "wireless"], Kind::Snow("win.bluetooth")),
    item("devices.mouse_speed", "devices", "Mouse", "Pointer speed", "", &["mouse", "cursor", "sensitivity", "speed", "pointer"], native("mouse_speed", 1, 20, Control::Stepper { unit: "", zero: None, skip: None }, MOUSE)),
    item("devices.precision", "devices", "Mouse", "Enhance pointer precision", "Adjust speed with mouse movement", &["mouse", "acceleration", "precision"], native("mouse_precision", 0, 1, Control::Toggle, MOUSE)),
    item("devices.mouse_swap", "devices", "Mouse", "Swap primary button", "Use the right button to select", &["mouse", "left-handed", "left handed", "buttons", "primary"], native("mouse_swap", 0, 1, Control::Toggle, MOUSE)),
    item("devices.wheel_lines", "devices", "Mouse", "Lines per scroll", "How far one wheel notch scrolls", &["mouse", "wheel", "scroll", "lines"], native("wheel_lines", 1, 20, Control::Stepper { unit: " lines", zero: None, skip: None }, MOUSE)),
    item("devices.pointer_trails", "devices", "Mouse", "Pointer trails", "", &["mouse", "cursor", "trail", "visibility"], native("pointer_trails", 0, 7, Control::Stepper { unit: "", zero: Some("Off"), skip: Some(1) }, "ms-settings:easeofaccess-mousepointer")),
    item("devices.mouse_more", "devices", "Mouse", "More mouse settings", "Pointer schemes", &["mouse", "acceleration", "precision"], Kind::Windows(MOUSE)),
    item("devices.keyboard_speed", "devices", "Keyboard", "Repeat rate", "How fast a held key repeats", &["keyboard", "repeat", "typematic", "speed"], native("keyboard_speed", 0, 31, Control::Stepper { unit: "", zero: None, skip: None }, KEYBOARD)),
    item("devices.keyboard_delay", "devices", "Keyboard", "Repeat delay", "Wait before a held key repeats", &["keyboard", "repeat", "delay", "typematic"], native("keyboard_delay", 0, 3, Control::Choice(DELAYS), KEYBOARD)),
    item("devices.devices", "devices", "", "Devices", "Connected hardware", &["hardware", "usb", "peripherals"], Kind::Windows("ms-settings:connecteddevices")),
    item("devices.printers", "devices", "", "Printers & scanners", "", &["print", "scan", "printer"], Kind::Windows("ms-settings:printers")),
    item("devices.touchpad", "devices", "", "Touchpad", "Gestures and taps", &["trackpad", "gestures", "tap", "scroll"], Kind::Windows("ms-settings:devices-touchpad")),
    item("devices.pen", "devices", "", "Pen & Windows Ink", "", &["stylus", "ink", "pen"], Kind::Windows("ms-settings:pen")),
    item("devices.autoplay", "devices", "", "AutoPlay", "What happens when you insert media", &["usb", "drive", "media", "autorun"], Kind::Windows("ms-settings:autoplay")),
    item("devices.usb", "devices", "", "USB", "Connection notifications", &["usb", "power"], Kind::Windows("ms-settings:usb")),
    // ---- Network & internet ----
    item("network.wifi", "network", "", "Wi-Fi", "Networks nearby", &["wifi", "wireless", "internet", "ssid"], Kind::Snow("win.network")),
    item("network.ethernet", "network", "", "Ethernet", "", &["wired", "lan", "cable"], Kind::Windows("ms-settings:network-ethernet")),
    item("network.vpn", "network", "", "VPN", "", &["vpn", "tunnel", "private network"], Kind::Windows("ms-settings:network-vpn")),
    item("network.hotspot", "network", "", "Mobile hotspot", "Share this PC's connection", &["hotspot", "tether", "share"], Kind::Windows("ms-settings:network-mobilehotspot")),
    item("network.airplane", "network", "", "Airplane mode", "", &["flight", "airplane", "radio"], Kind::Windows("ms-settings:network-airplanemode")),
    item("network.proxy", "network", "", "Proxy", "", &["proxy", "pac", "http"], Kind::Windows("ms-settings:network-proxy")),
    item("network.advanced", "network", "Protected by Windows", "Advanced network settings", "Adapters and network reset", &["adapter", "reset", "dns", "ip"], Kind::Protected("ms-settings:network-advancedsettings")),
    // ---- Personalization ----
    item("personalization.snow", "personalization", "", "Snow theme & accent", "Colors, surfaces and type for every Snow surface", &["theme", "accent", "colors", "dark", "snow"], Kind::Section("appearance")),
    item("personalization.taskbar", "personalization", "", "Taskbar & Dock", "Snow's dock and what happens to the Windows taskbar", &["taskbar", "dock", "start"], Kind::Section("desktop")),
    item("personalization.wallpaper_fit", "personalization", "", "Wallpaper fit", "Picture placement", &["wallpaper", "background", "fill", "fit", "stretch", "tile", "center", "span"], native("wallpaper_style", 0, 5, Control::Choice(FITS), "ms-settings:personalization-background")),
    item("personalization.background", "personalization", "", "Background", "Wallpaper and slideshow", &["wallpaper", "desktop", "picture", "slideshow"], Kind::Snow("win.picture")),
    item("personalization.dark", "personalization", "", "Windows dark mode", "Use dark colors for apps and system surfaces", &["dark", "light", "theme"], native("dark_mode", 0, 1, Control::Toggle, "ms-settings:colors")),
    item("personalization.colors", "personalization", "", "Windows colors", "Accent color", &["dark mode", "light mode", "accent", "transparency"], Kind::Windows("ms-settings:colors")),
    item("personalization.lockscreen", "personalization", "", "Lock screen", "", &["lock", "spotlight", "picture"], Kind::Windows("ms-settings:lockscreen")),
    item("personalization.fonts", "personalization", "", "Fonts", "Installed fonts", &["typeface", "font", "install"], Kind::Windows("ms-settings:fonts")),
    item("personalization.start", "personalization", "", "Windows Start", "Layout and recommendations", &["start menu", "recommended", "pins"], Kind::Windows("ms-settings:personalization-start")),
    // ---- Apps ----
    item("apps.installed", "apps", "", "Installed apps", "Uninstall and modify apps", &["uninstall", "programs", "remove", "features"], Kind::Windows("ms-settings:appsfeatures")),
    item("apps.defaults", "apps", "", "Default apps", "File associations and handlers", &["default apps", "associations", "open with", "browser"], Kind::Windows("ms-settings:defaultapps")),
    item("apps.startup", "apps", "", "Startup apps", "Apps that launch when you sign in", &["startup", "autostart", "boot", "login"], Kind::Snow("win.startup")),
    item("apps.websites", "apps", "", "Apps for websites", "", &["links", "web", "open in app"], Kind::Windows("ms-settings:appsforwebsites")),
    item("apps.video", "apps", "", "Video playback", "HDR and battery options for video", &["video", "hdr", "playback"], Kind::Windows("ms-settings:videoplayback")),
    item("apps.optional", "apps", "Protected by Windows", "Optional features", "Add or remove Windows features", &["features", "capabilities", "install"], Kind::Protected("ms-settings:optionalfeatures")),
    // ---- Accounts ----
    item("accounts.info", "accounts", "Protected by Windows", "Your info", "Account picture and Microsoft account", &["profile", "picture", "microsoft account"], Kind::Protected("ms-settings:yourinfo")),
    item("accounts.signin", "accounts", "Protected by Windows", "Sign-in options", "Windows Hello, PIN, password", &["password", "pin", "hello", "face", "fingerprint", "security key"], Kind::Protected("ms-settings:signinoptions")),
    item("accounts.email", "accounts", "Protected by Windows", "Email & accounts", "Accounts used by apps", &["email", "mail", "accounts"], Kind::Protected("ms-settings:emailandaccounts")),
    item("accounts.family", "accounts", "Protected by Windows", "Other users", "Family and other people on this PC", &["users", "family", "add user", "guest"], Kind::Protected("ms-settings:otherusers")),
    item("accounts.backup", "accounts", "Protected by Windows", "Windows backup", "OneDrive folders and app backup", &["backup", "onedrive", "sync"], Kind::Protected("ms-settings:backup")),
    item("accounts.work", "accounts", "Protected by Windows", "Access work or school", "", &["work", "school", "domain", "mdm"], Kind::Protected("ms-settings:workplace")),
    // ---- Time & language ----
    item("time.date", "time", "", "Date & time", "Time zone and clock sync", &["time zone", "clock", "date", "sync"], Kind::Windows("ms-settings:dateandtime")),
    item("time.region", "time", "", "Language & region", "Display language and formats", &["language", "region", "locale", "format"], Kind::Windows("ms-settings:regionlanguage")),
    item("time.typing", "time", "", "Typing", "Suggestions and autocorrect", &["keyboard", "autocorrect", "spelling", "suggestions"], Kind::Windows("ms-settings:typing")),
    item("time.speech", "time", "", "Speech", "Speech language and voices", &["voice", "speech", "dictation"], Kind::Windows("ms-settings:speech")),
    // ---- Gaming ----
    item("gaming.gamemode", "gaming", "", "Game Mode", "Prioritize games while you play", &["game mode", "performance", "fps"], Kind::Windows("ms-settings:gaming-gamemode")),
    item("gaming.gamebar", "gaming", "", "Game Bar", "Controller button and shortcuts", &["xbox", "game bar", "overlay"], Kind::Windows("ms-settings:gaming-gamebar")),
    item("gaming.captures", "gaming", "", "Captures", "Game clips and screenshots", &["record", "clips", "dvr"], Kind::Windows("ms-settings:gaming-gamedvr")),
    // ---- Accessibility ----
    item("accessibility.animations", "accessibility", "Vision", "Animation effects", "Window and control animations in Windows", &["motion", "reduce motion", "animations", "effects"], native("animations", 0, 1, Control::Toggle, "ms-settings:easeofaccess-visualeffects")),
    item("accessibility.text_size", "accessibility", "Vision", "Text size", "", &["font size", "bigger text", "scale"], Kind::Windows("ms-settings:easeofaccess-display")),
    item("accessibility.visual_effects", "accessibility", "Vision", "Visual effects", "Transparency and scroll bars", &["transparency", "scrollbars", "effects"], Kind::Windows("ms-settings:easeofaccess-visualeffects")),
    item("accessibility.pointer", "accessibility", "Vision", "Mouse pointer & touch", "Pointer size and color", &["cursor", "pointer", "size", "color"], Kind::Windows("ms-settings:easeofaccess-mousepointer")),
    item("accessibility.cursor", "accessibility", "Vision", "Text cursor", "Cursor thickness and indicator", &["caret", "cursor", "indicator"], Kind::Windows("ms-settings:easeofaccess-cursor")),
    item("accessibility.magnifier", "accessibility", "Vision", "Magnifier", "", &["zoom", "magnify", "win+plus"], Kind::Windows("ms-settings:easeofaccess-magnifier")),
    item("accessibility.color_filters", "accessibility", "Vision", "Color filters", "", &["color blind", "grayscale", "invert"], Kind::Windows("ms-settings:easeofaccess-colorfilter")),
    item("accessibility.contrast", "accessibility", "Vision", "Contrast themes", "", &["high contrast", "contrast"], Kind::Windows("ms-settings:easeofaccess-highcontrast")),
    item("accessibility.narrator", "accessibility", "Vision", "Narrator", "Screen reader", &["screen reader", "narrator", "voice"], Kind::Windows("ms-settings:easeofaccess-narrator")),
    item("accessibility.audio", "accessibility", "Hearing", "Audio", "Mono audio and flashing alerts", &["mono", "hearing", "flash"], Kind::Windows("ms-settings:easeofaccess-audio")),
    item("accessibility.captions", "accessibility", "Hearing", "Captions", "Live captions style", &["subtitles", "live captions"], Kind::Windows("ms-settings:easeofaccess-closedcaptioning")),
    item("accessibility.speech", "accessibility", "Interaction", "Speech", "Voice access and typing", &["voice access", "dictation", "speech recognition"], Kind::Windows("ms-settings:easeofaccess-speechrecognition")),
    item("accessibility.keyboard", "accessibility", "Interaction", "Keyboard", "Sticky, filter and toggle keys", &["sticky keys", "filter keys", "on-screen keyboard"], Kind::Windows(KEYBOARD)),
    item("accessibility.mouse", "accessibility", "Interaction", "Mouse keys", "Move the pointer with the keypad", &["mouse keys", "numpad"], Kind::Windows("ms-settings:easeofaccess-mouse")),
    item("accessibility.eye_control", "accessibility", "Interaction", "Eye control", "", &["eye tracker", "gaze"], Kind::Windows("ms-settings:easeofaccess-eyecontrol")),
    // ---- Privacy & security ----
    item("privacy.security", "privacy", "Protected by Windows", "Windows Security", "Virus, firewall and device protection", &["defender", "antivirus", "firewall", "virus"], Kind::Protected("windowsdefender:")),
    item("privacy.find_device", "privacy", "Protected by Windows", "Find my device", "", &["lost", "locate", "tracking"], Kind::Protected("ms-settings:findmydevice")),
    item("privacy.encryption", "privacy", "Protected by Windows", "Device encryption", "BitLocker and device encryption", &["bitlocker", "encrypt"], Kind::Protected("ms-settings:deviceencryption")),
    item("privacy.developers", "privacy", "Protected by Windows", "For developers", "Developer Mode and dev drive", &["developer mode", "sideload", "dev drive"], Kind::Protected("ms-settings:developers")),
    item("privacy.general", "privacy", "Protected by Windows", "General privacy", "Advertising ID and suggestions", &["advertising", "tracking", "suggestions"], Kind::Protected("ms-settings:privacy")),
    item("privacy.location", "privacy", "Protected by Windows", "Location", "Which apps can use your location", &["gps", "location", "permissions"], Kind::Protected("ms-settings:privacy-location")),
    item("privacy.camera", "privacy", "Protected by Windows", "Camera", "Which apps can use the camera", &["webcam", "camera", "permissions"], Kind::Protected("ms-settings:privacy-webcam")),
    item("privacy.microphone", "privacy", "Protected by Windows", "Microphone", "Which apps can use the microphone", &["mic", "microphone", "permissions"], Kind::Protected("ms-settings:privacy-microphone")),
    item("privacy.diagnostics", "privacy", "Protected by Windows", "Diagnostics & feedback", "", &["telemetry", "diagnostic data", "feedback"], Kind::Protected("ms-settings:privacy-feedback")),
    item("privacy.activity", "privacy", "Protected by Windows", "Activity history", "", &["timeline", "history", "activity"], Kind::Protected("ms-settings:privacy-activityhistory")),
    // ---- Windows Update ----
    item("update.check", "update", "Protected by Windows", "Windows Update", "Check for and install updates", &["update", "patch", "upgrade", "restart"], Kind::Protected("ms-settings:windowsupdate")),
    item("update.history", "update", "Protected by Windows", "Update history", "", &["installed updates", "uninstall updates"], Kind::Protected("ms-settings:windowsupdate-history")),
    item("update.options", "update", "Protected by Windows", "Advanced options", "Active hours and optional updates", &["active hours", "optional updates", "drivers"], Kind::Protected("ms-settings:windowsupdate-options")),
    item("update.delivery", "update", "Protected by Windows", "Delivery optimization", "", &["bandwidth", "peer", "download"], Kind::Protected("ms-settings:delivery-optimization")),
    item("update.insider", "update", "Protected by Windows", "Windows Insider Program", "", &["insider", "preview", "beta", "dev channel"], Kind::Protected("ms-settings:windowsinsider")),
];

pub fn index_of(id: &str) -> Option<usize> {
    ITEMS.iter().position(|i| i.id == id)
}

pub fn category_index(id: &str) -> Option<usize> {
    CATEGORIES.iter().position(|c| c.id == id)
}

fn category_label(id: &str) -> &'static str {
    category_index(id).map_or("", |i| CATEGORIES[i].label)
}

/// Item indices of one category, in display order.
pub fn items_of(category: usize) -> Vec<usize> {
    let id = CATEGORIES.get(category).map_or("", |c| c.id);
    (0..ITEMS.len()).filter(|&i| ITEMS[i].category == id).collect()
}

/// Items matching every whitespace-separated term in title, description, keywords, group or category.
pub fn filter(query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return Vec::new();
    }
    (0..ITEMS.len())
        .filter(|&i| {
            let it = &ITEMS[i];
            let kind = match it.kind {
                Kind::Native(_) => "native snow",
                Kind::Snow(_) | Kind::Section(_) => "snow",
                Kind::Windows(_) => "windows",
                Kind::Protected(_) => "protected windows admin",
            };
            let hay = [it.title, it.description, it.group, category_label(it.category), kind, &it.keywords.join(" ")]
                .join(" ")
                .to_lowercase();
            terms.iter().all(|t| hay.contains(t))
        })
        .collect()
}

/// What `Act::WinOpen(i)` should do, for the window to perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// `settings_window::press(id)`.
    Snow(&'static str),
    /// Snow Settings section id.
    Section(&'static str),
    /// `app::open_target(uri)`.
    Windows(&'static str),
}

pub fn route(i: usize) -> Option<Route> {
    Some(match ITEMS.get(i)?.kind {
        Kind::Snow(id) => Route::Snow(id),
        Kind::Section(id) => Route::Section(id),
        Kind::Windows(u) | Kind::Protected(u) => Route::Windows(u),
        Kind::Native(p) => Route::Windows(p.fallback),
    })
}

/// Opens a category (`Some`) or goes back to the category list (`None`).
pub fn navigate(st: &mut SettingsState, category: Option<usize>) {
    st.win_category = category.filter(|&c| c < CATEGORIES.len());
    st.set_scroll(0.0);
    st.kbd_focus = None;
}

/// New value for a native act, or `None` when `a` is not one or the value is unknown.
pub fn target(prefs: &WinPrefs, a: Act) -> Option<(usize, &'static str, i32)> {
    let (i, f): (usize, Box<dyn Fn(Pref, i32) -> i32>) = match a {
        Act::WinToggle(i) => (i, Box::new(|p, v| if v > p.min { p.min } else { p.max })),
        Act::WinStep(i, d) => (i, Box::new(move |p, v| {
            let next = (v + i32::from(d)).clamp(p.min, p.max);
            match p.control {
                Control::Stepper { skip: Some(k), .. } if next == k => (k + i32::from(d)).clamp(p.min, p.max),
                _ => next,
            }
        })),
        Act::WinPick(i, k) => (i, Box::new(move |p, _| (p.min + k as i32).clamp(p.min, p.max))),
        _ => return None,
    };
    let Kind::Native(p) = ITEMS.get(i)?.kind else { return None };
    let v = prefs.get(p.key)?;
    Some((i, p.key, f(p, v)))
}

/// Applies a native act through `write`: `None` when nothing changes, `Some(Err)` with a status
/// line when Windows refused. The snapshot only moves once Windows accepted the value.
pub fn apply(st: &mut SettingsState, a: Act, write: impl Fn(&str, i32) -> bool) -> Option<Result<(), String>> {
    let (i, key, value) = target(&st.win_prefs, a)?;
    if st.win_prefs.get(key) == Some(value) {
        return None;
    }
    if !write(key, value) {
        return Some(Err(format!("Windows didn't change {}", ITEMS[i].title.to_lowercase())));
    }
    st.win_prefs.set(key, value);
    Some(Ok(()))
}

/// Current on/off of a native toggle (for the thumb animation).
pub fn toggle_on(prefs: &WinPrefs, a: Act) -> Option<bool> {
    let Act::WinToggle(i) = a else { return None };
    let Kind::Native(p) = ITEMS.get(i)?.kind else { return None };
    prefs.get(p.key).map(|v| v > p.min)
}

// ---- Drawing ----

const GLYPH_MINUS: &str = "\u{E738}";
const GLYPH_CHEVRON: &str = "\u{E76C}";
const GLYPH_BACK: &str = "\u{E76B}";
const GLYPH_SHIELD: &str = "\u{E72E}";
const GLYPH_OPEN: &str = "\u{E8A7}";

/// System section: the category list, or one category's rows.
pub(super) fn draw(ui: &mut Ui<'_>) {
    match ui.st.win_category {
        Some(c) if c < CATEGORIES.len() => category(ui, c),
        _ => list(ui),
    }
}

fn list(ui: &mut Ui<'_>) {
    ui.group("All categories");
    let s = ui.s();
    let row = ui.row_h(true);
    let card = ui.take(row * CATEGORIES.len() as f32, 0.0);
    fill_card(ui, card);
    let (pal, pad) = (ui.c.pal, ROW_PAD * s);
    let (body, small) = (ui.c.tokens.body_size, ui.c.tokens.small_size);
    for (n, c) in CATEGORIES.iter().enumerate() {
        let r = Rect::new(card.x, card.y + n as f32 * row, card.w, row);
        hairline(ui, r, n);
        ui.c.hit(r, Act::WinCategory(n));
        let side = body * 1.5;
        ui.c.text(Rect::new(r.x + pad, r.y, side, r.h), c.icon, FontRole::Icon, pal.text, Align::Left);
        let chevron = Rect::new(r.right() - pad - side, r.y, side, r.h);
        let ink = if ui.c.hovered(&r) { pal.text } else { pal.muted };
        ui.c.text(chevron, GLYPH_CHEVRON, FontRole::Icon, ink, Align::Right);
        let x = r.x + pad + side + 10.0 * s;
        let w = (chevron.x - x - 8.0 * s).max(0.0);
        let text_h = body * 1.5 + small * 1.5;
        let title = Rect::new(x, r.y + (r.h - text_h) * 0.5, w, body * 1.5);
        ui.c.text(title, c.label, FontRole::Body, pal.text, Align::Left);
        let line = Rect::new(x, title.bottom(), w, small * 1.5);
        ui.c.text(line, category_note(n), FontRole::Small, pal.muted, Align::Left);
    }
}

/// "Mouse, keyboard … · 6 native controls".
pub fn category_note(c: usize) -> String {
    let items = items_of(c);
    let native = items.iter().filter(|&&i| matches!(ITEMS[i].kind, Kind::Native(_))).count();
    let protected = items.iter().all(|&i| matches!(ITEMS[i].kind, Kind::Protected(_)));
    let tail = match (native, protected) {
        (0, true) => "protected by Windows".to_string(),
        (0, false) => String::new(),
        (1, _) => "1 control here".to_string(),
        (n, _) => format!("{n} controls here"),
    };
    let summary = CATEGORIES[c].summary;
    if tail.is_empty() { summary.to_string() } else { format!("{summary} \u{B7} {tail}") }
}

fn category(ui: &mut Ui<'_>, c: usize) {
    let s = ui.s();
    let h = ui.control_h();
    let r = ui.take(h, 4.0 * s);
    let label = format!("All categories \u{203A} {}", CATEGORIES[c].label);
    let w = ((ui.measure)(&label, FontRole::Body) + 44.0 * s).min(r.w);
    Button::new(&label, ButtonStyle::Ghost).icon(GLYPH_BACK).draw(&mut ui.c, Rect::new(r.x, r.y, w, r.h), Some(Act::WinBack));
    let items = items_of(c);
    let mut groups: Vec<&'static str> = Vec::new();
    for &i in &items {
        if !groups.contains(&ITEMS[i].group) {
            groups.push(ITEMS[i].group);
        }
    }
    // Snow's own controls first, Windows-protected pages last.
    groups.sort_by_key(|g| match *g {
        "" => 1,
        "Protected by Windows" => 2,
        _ => 0,
    });
    for g in groups {
        let rows: Vec<usize> = items.iter().copied().filter(|&i| ITEMS[i].group == g).collect();
        match g {
            "" => ui.y += GROUP_GAP * s,
            g => ui.group(g),
        }
        if g == "Protected by Windows" {
            ui.note("Windows checks your account or an administrator here, so these open Windows Settings.");
        }
        rows_card(ui, &rows);
    }
}

/// Search results: matching rows grouped by category.
pub(super) fn search(ui: &mut Ui<'_>, query: &str) -> bool {
    let found = filter(query);
    for c in 0..CATEGORIES.len() {
        let id = CATEGORIES[c].id;
        let rows: Vec<usize> = found.iter().copied().filter(|&i| ITEMS[i].category == id).collect();
        if !rows.is_empty() {
            ui.group(&format!("Windows \u{203A} {}", CATEGORIES[c].label));
            rows_card(ui, &rows);
        }
    }
    !found.is_empty()
}

fn fill_card(ui: &mut Ui<'_>, card: Rect) {
    let (pal, radius) = (ui.c.pal, ui.c.tokens.corner_radius);
    if ui.c.tokens.theme == aether_types::ThemeName::Hearth {
        ui.c.grad(card, radius, ui.c.tokens.surface_hi, pal.pill_bg, true);
    } else {
        ui.c.fill(card, radius, pal.pill_bg);
    }
}

fn hairline(ui: &mut Ui<'_>, r: Rect, n: usize) {
    if n == 0 {
        return;
    }
    let pal = ui.c.pal;
    let line = aether_types::ThemePalette::with_alpha(pal.border, (pal.border & 0xFF) as u8 / 2);
    let x = r.x + ROW_PAD * ui.s();
    ui.c.fill(Rect::new(x, r.y.round(), r.right() - x, 1.0), 0.0, line);
}

fn rows_card(ui: &mut Ui<'_>, rows: &[usize]) {
    let heights: Vec<f32> = rows.iter().map(|&i| ui.row_h(!detail(ui.st, i).is_empty())).collect();
    let card = ui.take(heights.iter().sum(), 0.0);
    fill_card(ui, card);
    let mut y = card.y;
    for (n, (&i, h)) in rows.iter().zip(heights).enumerate() {
        let r = Rect::new(card.x, y, card.w, h);
        hairline(ui, r, n);
        row(ui, i, r);
        y += h;
    }
}

/// Second line: the description and, for handoffs, where the row goes.
pub fn detail(st: &SettingsState, i: usize) -> String {
    let it = &ITEMS[i];
    let note = match it.kind {
        Kind::Native(p) if st.win_prefs.get(p.key).is_none() => "Opens Windows Settings",
        Kind::Windows(_) => "Opens Windows Settings",
        Kind::Protected(_) => "Protected \u{B7} opens Windows Settings",
        _ => "",
    };
    [it.description, note].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" \u{B7} ")
}

/// Value text of a native stepper or choice.
pub fn value_label(p: Pref, v: i32) -> String {
    match p.control {
        Control::Stepper { zero: Some(z), skip, .. } if v == p.min || Some(v) == skip => z.to_string(),
        Control::Stepper { unit, .. } => format!("{v}{unit}"),
        Control::Choice(labels) => labels.get((v - p.min) as usize).copied().unwrap_or("").to_string(),
        Control::Toggle => if v > p.min { "On" } else { "Off" }.to_string(),
    }
}

fn row(ui: &mut Ui<'_>, i: usize, r: Rect) {
    let it = &ITEMS[i];
    let (s, pal) = (ui.s(), ui.c.pal);
    let (body, small) = (ui.c.tokens.body_size, ui.c.tokens.small_size);
    let inner = r.inset(ROW_PAD * s, 0.0);
    let h = ui.control_h().min(r.h - 4.0);
    let value = match it.kind {
        Kind::Native(p) => ui.st.win_prefs.get(p.key).map(|v| (p, v)),
        _ => None,
    };
    let w = control_w(ui, i, value, inner.w);
    let control = Rect::new(inner.right() - w, r.y + (r.h - h) * 0.5, w, h);
    let mut x = inner.x;
    if matches!(it.kind, Kind::Protected(_)) {
        let side = body * 1.5;
        ui.c.text(Rect::new(x, r.y, side, r.h), GLYPH_SHIELD, FontRole::Icon, pal.muted, Align::Left);
        x += side + 6.0 * s;
    }
    let detail = detail(ui.st, i);
    let text_w = (control.x - x - 12.0 * s).max(0.0);
    let text_h = body * 1.5 + if detail.is_empty() { 0.0 } else { small * 1.5 };
    let title = Rect::new(x, r.y + (r.h - text_h) * 0.5, text_w, body * 1.5);
    ui.c.text(title, it.title, FontRole::Body, pal.text, Align::Left);
    if !detail.is_empty() {
        ui.c.text(Rect::new(x, title.bottom(), text_w, small * 1.5), detail, FontRole::Small, pal.muted, Align::Left);
    }
    match value {
        Some((p, v)) => native_control(ui, i, p, v, control),
        None => {
            let (label, icon) = open_label(i);
            let b = Button::new(label, ButtonStyle::Secondary);
            let b = if icon { b.icon(GLYPH_OPEN) } else { b };
            b.draw(&mut ui.c, control, Some(Act::WinOpen(i)));
        }
    }
}

/// Handoff button text and whether it carries the open-externally glyph.
fn open_label(i: usize) -> (&'static str, bool) {
    match ITEMS[i].kind {
        Kind::Snow(_) | Kind::Section(_) => ("Open", false),
        _ => ("Open", true),
    }
}

fn stepper_w(ui: &Ui<'_>, p: Pref) -> f32 {
    let s = ui.s();
    let widest = (p.min..=p.max).map(|v| (ui.measure)(&value_label(p, v), FontRole::Body)).fold(0.0, f32::max);
    2.0 * ui.control_h() + widest + 16.0 * s
}

fn control_w(ui: &Ui<'_>, i: usize, value: Option<(Pref, i32)>, avail: f32) -> f32 {
    let s = ui.s();
    let w = match value {
        Some((p, _)) => match p.control {
            Control::Toggle => return Toggle::size(&ui.c.tokens).0,
            Control::Stepper { .. } => stepper_w(ui, p),
            Control::Choice(labels) => {
                let seg = Segmented { items: labels, selected: None };
                seg.width(&ui.c.tokens, |t| (ui.measure)(t, FontRole::BodyBold)).max(stepper_w(ui, p))
            }
        },
        None => {
            let (label, icon) = open_label(i);
            (ui.measure)(label, FontRole::Body) + if icon { 48.0 } else { 28.0 } * s
        }
    };
    w.min(avail * 0.6)
}

fn native_control(ui: &mut Ui<'_>, i: usize, p: Pref, v: i32, r: Rect) {
    match p.control {
        Control::Toggle => {
            let (w, h) = Toggle::size(&ui.c.tokens);
            let t = Rect::new(r.right() - w, r.y + (r.h - h) * 0.5, w, h);
            ui.toggle(v > p.min, t, Act::WinToggle(i));
        }
        Control::Choice(labels) => {
            let fits = labels.iter().all(|t| (ui.measure)(t, FontRole::Body) + 10.0 * ui.s() <= (r.w - 4.0) / labels.len() as f32);
            if fits {
                let selected = Some((v - p.min) as usize);
                Segmented { items: labels, selected }.draw(&mut ui.c, r, |k| Act::WinPick(i, k));
            } else {
                stepper(ui, i, p, v, r);
            }
        }
        Control::Stepper { .. } => stepper(ui, i, p, v, r),
    }
}

fn stepper(ui: &mut Ui<'_>, i: usize, p: Pref, v: i32, r: Rect) {
    let side = r.h;
    let minus = Rect::new(r.x, r.y, side, side);
    let plus = Rect::new(r.right() - side, r.y, side, side);
    if v > p.min {
        Button::new("", ButtonStyle::Secondary).icon(GLYPH_MINUS).draw(&mut ui.c, minus, Some(Act::WinStep(i, -1)));
    }
    if v < p.max {
        Button::new("", ButtonStyle::Secondary).icon(GLYPH_ADD).draw(&mut ui.c, plus, Some(Act::WinStep(i, 1)));
    }
    let ink = ui.c.pal.text;
    let mid = Rect::new(minus.right(), r.y, (plus.x - minus.right()).max(0.0), r.h);
    ui.c.text(mid, value_label(p, v), FontRole::Body, ink, Align::Center);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs() -> WinPrefs {
        read_with(|k| match k {
            "mouse_speed" => Some(10),
            "mouse_swap" => Some(0),
            "wheel_lines" => Some(3),
            "keyboard_speed" => Some(31),
            "keyboard_delay" => Some(1),
            "animations" => Some(1),
            "pointer_trails" => Some(0),
            "wallpaper_style" => Some(0),
            _ => None,
        })
    }

    #[test]
    fn catalog_is_complete_unique_and_kinds_are_sound() {
        let mut ids: Vec<&str> = ITEMS.iter().map(|i| i.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), ITEMS.len(), "duplicate ids");
        for c in 0..CATEGORIES.len() {
            assert!(!items_of(c).is_empty(), "empty category {}", CATEGORIES[c].id);
        }
        for it in ITEMS {
            assert!(category_index(it.category).is_some(), "{}", it.id);
            match it.kind {
                Kind::Windows(u) | Kind::Protected(u) => assert!(u.starts_with("ms-settings:") || u == "windowsdefender:", "{u}"),
                Kind::Native(p) => {
                    assert!(p.min < p.max && p.fallback.starts_with("ms-settings:"));
                    if let Control::Choice(l) = p.control {
                        assert_eq!(l.len() as i32, p.max - p.min + 1);
                    }
                }
                Kind::Snow(id) => assert!(super::super::schema::index_of(id).is_some(), "{id}"),
                Kind::Section(id) => assert!(super::super::schema::section_index(id).is_some(), "{id}"),
            }
            if matches!(it.kind, Kind::Protected(_)) {
                assert_eq!(it.group, "Protected by Windows", "{}", it.id);
            }
        }
        // Power stays a Snow route for the native power page.
        assert_eq!(route(index_of("system.power").unwrap()), Some(Route::Snow("win.power")));
        // Every preference key has a control with the backend's range.
        for (key, lo, hi) in aether_system::preferences::KEYS {
            assert!(ITEMS.iter().any(|i| matches!(i.kind, Kind::Native(p) if p.key == key && p.min == lo && p.max == hi)), "{key}");
        }
    }

    #[test]
    fn search_finds_by_title_keyword_category_and_kind() {
        let titles = |q: &str| filter(q).into_iter().map(|i| ITEMS[i].id).collect::<Vec<_>>();
        assert!(titles("left handed").contains(&"devices.mouse_swap"));
        assert!(titles("repeat delay").contains(&"devices.keyboard_delay"));
        assert!(titles("reduce motion").contains(&"accessibility.animations"));
        assert!(titles("bitlocker").contains(&"privacy.encryption"));
        assert!(titles("privacy camera").contains(&"privacy.camera"));
        assert!(titles("protected update").contains(&"update.check"));
        assert!(titles("   ").is_empty() && titles("zzzz").is_empty());
    }

    #[test]
    fn read_drops_out_of_range_and_unknown_keys() {
        let p = read_with(|k| match k {
            "mouse_speed" => Some(99),
            "wheel_lines" => Some(4),
            _ => None,
        });
        assert_eq!(p.get("mouse_speed"), None);
        assert_eq!(p.get("wheel_lines"), Some(4));
        assert_eq!(p.0.len(), 1);
    }

    #[test]
    fn apply_steps_toggles_picks_clamps_and_reports_refusal() {
        let mut st = SettingsState { win_prefs: prefs(), ..Default::default() };
        let speed = index_of("devices.mouse_speed").unwrap();
        let swap = index_of("devices.mouse_swap").unwrap();
        let delay = index_of("devices.keyboard_delay").unwrap();
        let rate = index_of("devices.keyboard_speed").unwrap();
        let writes = std::cell::RefCell::new(Vec::new());
        let ok = |k: &str, v: i32| {
            writes.borrow_mut().push((k.to_string(), v));
            true
        };
        assert_eq!(apply(&mut st, Act::WinStep(speed, 1), ok), Some(Ok(())));
        assert_eq!(st.win_prefs.get("mouse_speed"), Some(11));
        assert_eq!(apply(&mut st, Act::WinToggle(swap), ok), Some(Ok(())));
        assert_eq!(toggle_on(&st.win_prefs, Act::WinToggle(swap)), Some(true));
        assert_eq!(apply(&mut st, Act::WinPick(delay, 3), ok), Some(Ok(())));
        assert_eq!(st.win_prefs.get("keyboard_delay"), Some(3));
        let trails = index_of("devices.pointer_trails").unwrap();
        assert_eq!(apply(&mut st, Act::WinStep(trails, 1), ok), Some(Ok(())));
        assert_eq!(st.win_prefs.get("pointer_trails"), Some(2));
        assert_eq!(apply(&mut st, Act::WinStep(trails, -1), ok), Some(Ok(())));
        assert_eq!(st.win_prefs.get("pointer_trails"), Some(0));
        writes.borrow_mut().clear();
        // Already at the maximum: nothing is written.
        assert_eq!(apply(&mut st, Act::WinStep(rate, 1), ok), None);
        assert!(writes.borrow().is_empty());
        // Refused: the snapshot stays and the status names the setting.
        let r = apply(&mut st, Act::WinStep(speed, -1), |_, _| false);
        assert_eq!(r, Some(Err("Windows didn't change pointer speed".into())));
        assert_eq!(st.win_prefs.get("mouse_speed"), Some(11));
        // Handoff rows never write.
        assert_eq!(apply(&mut st, Act::WinToggle(index_of("update.check").unwrap()), ok), None);
        // Unknown value (no backend): no write.
        let mut empty = SettingsState::default();
        assert_eq!(apply(&mut empty, Act::WinStep(speed, 1), ok), None);
    }

    fn frame(st: &SettingsState, size: (f32, f32), scale: f32) -> super::super::Frame {
        let mut cfg = aether_types::Config::default();
        cfg.typography.ui_scale = scale;
        let measure = |t: &str, _: FontRole| t.chars().count() as f32 * 7.0 * scale;
        let tokens = aether_types::DesignTokens::from_config(&cfg);
        super::super::build(st, &cfg, tokens, size, None, &measure, std::time::Instant::now())
    }

    fn hits(f: &super::super::Frame) -> Vec<Act> {
        f.canvas.hits.iter().map(|h| h.1).collect()
    }

    fn clean(f: &super::super::Frame) {
        for cmd in &f.canvas.cmds {
            if let Some((r, radius)) = cmd.rounded_shape() {
                assert!(radius <= 0.4 * r.w.min(r.h).max(0.0) + 1e-3, "circular: {cmd:?}");
            }
        }
    }

    #[test]
    fn system_lists_categories_opens_one_and_search_reaches_windows_rows() {
        let system = super::super::schema::section_index("system").unwrap();
        for (size, scale) in [((880.0, 640.0), 1.0), ((640.0, 480.0), 1.0), ((1280.0, 900.0), 1.35)] {
            let mut st = SettingsState { win_prefs: prefs(), ..Default::default() };
            st.go(system);
            // The category list sits below Snow's own System card; scroll to reach it.
            st.set_scroll(10_000.0);
            let f = frame(&st, size, scale);
            clean(&f);
            st.set_scroll(f.area.max_scroll());
            let f = frame(&st, size, scale);
            assert!(hits(&f).contains(&Act::WinCategory(category_index("update").unwrap())), "{size:?}");

            let devices = category_index("devices").unwrap();
            navigate(&mut st, Some(devices));
            let f = frame(&st, size, scale);
            clean(&f);
            let h = hits(&f);
            assert!(h.contains(&Act::WinBack));
            assert!(h.contains(&Act::WinToggle(index_of("devices.mouse_swap").unwrap())));
            assert!(h.contains(&Act::WinStep(index_of("devices.mouse_speed").unwrap(), 1)));
            assert!(h.contains(&Act::WinStep(index_of("devices.mouse_speed").unwrap(), -1)));
            // Pointer trails at Off: only "+".
            let trails = index_of("devices.pointer_trails").unwrap();
            assert!(h.contains(&Act::WinStep(trails, 1)) && !h.contains(&Act::WinStep(trails, -1)));

            // Protected rows hand off; Privacy has no native control.
            navigate(&mut st, Some(category_index("privacy").unwrap()));
            let f = frame(&st, size, scale);
            clean(&f);
            let h = hits(&f);
            assert!(h.contains(&Act::WinOpen(index_of("privacy.security").unwrap())));
            assert!(!h.iter().any(|a| matches!(a, Act::WinToggle(_) | Act::WinStep(..) | Act::WinPick(..))));

            // Without a readable value a native row hands off instead.
            st.win_prefs = WinPrefs::default();
            navigate(&mut st, Some(devices));
            let h = hits(&frame(&st, size, scale));
            assert!(h.contains(&Act::WinOpen(index_of("devices.mouse_swap").unwrap())));

            // Leaving the section closes the category; search finds Windows rows too.
            st.go(0);
            assert_eq!(st.win_category, None);
            st.search.set("bitlocker");
            let f = frame(&st, size, scale);
            clean(&f);
            assert!(hits(&f).contains(&Act::WinOpen(index_of("privacy.encryption").unwrap())));
        }
    }

    #[test]
    fn native_snow_categories() {
        let gfx = aether_ui::gfx::Gfx::new().unwrap();
        let mut cfg = aether_types::Config::default();
        cfg.theme = aether_types::ThemeName::Hearth;
        for (page,size,dpi) in [("devices",(880.,640.),96),("personalization",(720.,560.),144),("accessibility",(1080.,800.),96),("system",(880.,720.),96)] {
            let mut st = SettingsState::default();
            st.go(super::super::schema::section_index("system").unwrap());
            st.motion.set_animate(false);
            st.win_prefs = read_with(|k| aether_system::preferences::range(k).map(|(a,b)| (a+b)/2));
            navigate(&mut st,category_index(page));
            if page=="devices" { st.kbd_focus=Some(Act::WinToggle(index_of("devices.mouse_swap").unwrap())); }
            let tokens = aether_types::DesignTokens::from_config(&cfg);
            let measure = |text: &str, role| gfx.measure(&tokens, text, role);
            let f = super::super::build(&st,&cfg,tokens.clone(),size,None,&measure,std::time::Instant::now());
            clean(&f);
            crate::d2d::review_scene(&gfx,&tokens,&f.canvas.cmds,size,dpi,&format!("system-{page}"));
        }
    }

    #[test]
    fn routes_and_labels() {
        assert_eq!(route(index_of("system.sound").unwrap()), Some(Route::Snow("win.sound")));
        assert_eq!(route(index_of("personalization.snow").unwrap()), Some(Route::Section("appearance")));
        assert_eq!(route(index_of("update.check").unwrap()), Some(Route::Windows("ms-settings:windowsupdate")));
        assert_eq!(route(index_of("devices.mouse_speed").unwrap()), Some(Route::Windows(MOUSE)));
        let Kind::Native(trails) = ITEMS[index_of("devices.pointer_trails").unwrap()].kind else { panic!() };
        assert_eq!(value_label(trails, 0), "Off");
        assert_eq!(value_label(trails, 5), "5");
        assert!(category_note(category_index("update").unwrap()).ends_with("protected by Windows"));
        assert!(category_note(category_index("devices").unwrap()).ends_with("7 controls here"));
        let st = SettingsState::default();
        assert_eq!(detail(&st, index_of("devices.mouse_swap").unwrap()), "Use the right button to select \u{B7} Opens Windows Settings");
        assert!(detail(&st, index_of("privacy.camera").unwrap()).contains("Protected"));
    }
}
