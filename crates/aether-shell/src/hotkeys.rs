//! Global shortcuts through `RegisterHotKey` only. No keyboard hooks of any kind.

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::SetTimer;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hotkey {
    Launcher,
    Clipboard,
    SnapLeft,
    SnapRight,
    SnapMax,
    SnapCenter,
    OtherMonitor,
    Topmost,
    AiUsage,
    Audio,
    Gaming,
    Obs,
    Overlay,
    Files,
    Schedule,
    Network,
    Captures,
    SaveReplay,
    Lens,
    ColorPick,
    Dock,
}

pub struct Binding {
    pub id: i32,
    pub key: Hotkey,
    pub label: String,
    mods: HOT_KEY_MODIFIERS,
    vk: u16,
}

impl Binding {
    /// Ctrl+Alt+<key> is what AltGr produces on layouts such as Polish.
    fn is_altgr_combo(&self) -> bool {
        self.mods == MOD_CONTROL | MOD_ALT
    }
}

/// Timer id used to re-arm bindings suspended by [`pass_through_altgr`]; the hotkey id is added.
pub const REARM_TIMER_BASE: usize = 0x100;

#[cfg(test)]
pub fn bindings(launcher: &str) -> Vec<Binding> {
    bindings_with_hotkeys(launcher, "Win+Alt+Q", "Win+Alt+D")
}

pub fn bindings_with_hotkeys(launcher: &str, lens: &str, dock: &str) -> Vec<Binding> {
    let (lm, lv, llabel) = match parse(launcher) {
        Some((m, v)) => (m, v, launcher.to_string()),
        None => (MOD_ALT, VK_SPACE.0, "Alt+Space".to_string()),
    };
    let (lens_m, lens_v, lens_label) = match parse(lens) {
        Some((m, v)) => (m, v, lens.to_string()),
        None => (MOD_WIN | MOD_ALT, b'Q' as u16, "Win+Alt+Q".to_string()),
    };
    let (dock_m, dock_v, dock_label) = match parse(dock) {
        Some((m, v)) => (m, v, dock.to_string()),
        None => (MOD_WIN | MOD_ALT, b'D' as u16, "Win+Alt+D".to_string()),
    };
    let win_alt = MOD_WIN | MOD_ALT;
    let ctrl_alt = MOD_CONTROL | MOD_ALT;
    [
        (Hotkey::Launcher, llabel.as_str(), lm, lv),
        (Hotkey::Clipboard, "Alt+Shift+V", MOD_ALT | MOD_SHIFT, b'V' as u16),
        (Hotkey::SnapLeft, "Win+Alt+Left", win_alt, VK_LEFT.0),
        (Hotkey::SnapRight, "Win+Alt+Right", win_alt, VK_RIGHT.0),
        (Hotkey::SnapMax, "Win+Alt+Up", win_alt, VK_UP.0),
        (Hotkey::SnapCenter, "Win+Alt+Down", win_alt, VK_DOWN.0),
        (Hotkey::OtherMonitor, "Ctrl+Alt+M", ctrl_alt, b'M' as u16),
        (Hotkey::Topmost, "Ctrl+Alt+T", ctrl_alt, b'T' as u16),
        (Hotkey::AiUsage, "Ctrl+Alt+A", ctrl_alt, b'A' as u16),
        (Hotkey::Audio, "Ctrl+Alt+V", ctrl_alt, b'V' as u16),
        (Hotkey::Gaming, "Ctrl+Alt+G", ctrl_alt, b'G' as u16),
        (Hotkey::Obs, "Ctrl+Alt+O", ctrl_alt, b'O' as u16),
        (Hotkey::Overlay, "Ctrl+Alt+K", ctrl_alt, b'K' as u16),
        (Hotkey::Files, "Ctrl+Alt+F", ctrl_alt, b'F' as u16),
        (Hotkey::Schedule, "Ctrl+Alt+C", ctrl_alt, b'C' as u16),
        (Hotkey::Network, "Ctrl+Alt+N", ctrl_alt, b'N' as u16),
        (Hotkey::Captures, "Ctrl+Alt+S", ctrl_alt, b'S' as u16),
        (Hotkey::SaveReplay, "Ctrl+Alt+R", ctrl_alt, b'R' as u16),
        (Hotkey::Lens, lens_label.as_str(), lens_m, lens_v),
        (Hotkey::ColorPick, "Win+Alt+C", win_alt, b'C' as u16),
        (Hotkey::Dock, dock_label.as_str(), dock_m, dock_v),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (key, label, mods, vk))| Binding { id: i as i32 + 1, key, label: label.to_string(), mods, vk })
    .collect()
}

/// Parses `"Alt+Space"`, `"Ctrl+Shift+K"`, `"Win+F2"`… Requires at least one modifier
/// and never yields a bare key or Alt+Tab / Alt+F4.
pub fn parse(s: &str) -> Option<(HOT_KEY_MODIFIERS, u16)> {
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut vk = None;
    for part in s.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "alt" => mods |= MOD_ALT,
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" => mods |= MOD_WIN,
            key => {
                if vk.replace(key_code(key)?).is_some() {
                    return None;
                }
            }
        }
    }
    let vk = vk?;
    let reserved = mods.0 & MOD_ALT.0 != 0 && (vk == VK_TAB.0 || vk == VK_F4.0);
    (mods.0 != 0 && !reserved).then_some((mods, vk))
}

fn key_code(key: &str) -> Option<u16> {
    if let [b] = key.as_bytes() {
        return b.is_ascii_alphanumeric().then(|| b.to_ascii_uppercase() as u16);
    }
    if let Some(n) = key.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
        return (1..=24).contains(&n).then(|| VK_F1.0 + n - 1);
    }
    Some(match key {
        "space" => VK_SPACE.0,
        "enter" => VK_RETURN.0,
        "left" => VK_LEFT.0,
        "right" => VK_RIGHT.0,
        "up" => VK_UP.0,
        "down" => VK_DOWN.0,
        _ => return None,
    })
}

/// Registers everything and returns labels of the combinations owned by another program.
pub fn register_all(hwnd: HWND, bindings: &[Binding]) -> Vec<String> {
    bindings.iter().filter(|b| !register(hwnd, b)).map(|b| b.label.clone()).collect()
}

fn register(hwnd: HWND, b: &Binding) -> bool {
    // SAFETY: registers against our own window.
    unsafe { RegisterHotKey(Some(hwnd), b.id, b.mods | MOD_NOREPEAT, b.vk as u32).is_ok() }
}

pub fn unregister_all(hwnd: HWND, bindings: &[Binding]) {
    for b in bindings {
        // SAFETY: unknown ids simply fail.
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), b.id);
        }
    }
}

/// When a Ctrl+Alt hotkey was really typed as AltGr (e.g. AltGr+S = "ś"), hands the keystroke back
/// to the focused app and returns `true`. The binding is re-armed by a short timer.
pub fn pass_through_altgr(hwnd: HWND, b: &Binding) -> bool {
    // SAFETY: key-state queries and a synthetic key press of the same key; INPUT array is valid.
    unsafe {
        if !b.is_altgr_combo() || GetAsyncKeyState(VK_RMENU.0 as i32) >= 0 {
            return false;
        }
        let _ = UnregisterHotKey(Some(hwnd), b.id);
        let scan = MapVirtualKeyW(b.vk as u32, MAPVK_VK_TO_VSC) as u16;
        let key = |flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(b.vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        };
        SendInput(&[key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32);
        SetTimer(Some(hwnd), REARM_TIMER_BASE + b.id as usize, 80, None);
    }
    true
}

pub fn rearm(hwnd: HWND, b: &Binding) {
    register(hwnd, b);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_combinations() {
        assert_eq!(parse("Alt+Space"), Some((MOD_ALT, VK_SPACE.0)));
        assert_eq!(parse("ctrl + shift + k"), Some((MOD_CONTROL | MOD_SHIFT, b'K' as u16)));
        assert_eq!(parse("Win+F2"), Some((MOD_WIN, VK_F2.0)));
    }

    #[test]
    fn rejects_unsafe_or_invalid() {
        for bad in ["", "Space", "Alt", "Alt+Tab", "Ctrl+Tab", "Win+Tab", "Alt+F4", "Alt+A+B", "Alt+Nope", "Alt+F99", "Alt+ż"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn ids_and_combos_are_unique_and_alt_tab_is_never_bound() {
        let b = bindings("garbage");
        assert_eq!(b.len(), 21);
        assert_eq!(b[0].label, "Alt+Space");
        for (i, x) in b.iter().enumerate() {
            assert!(x.vk != VK_TAB.0);
            for y in &b[i + 1..] {
                assert!(x.id != y.id && (x.mods != y.mods || x.vk != y.vk));
            }
        }
    }

    #[test]
    fn only_ctrl_alt_combos_can_be_altgr() {
        let altgr: Vec<_> = bindings("Alt+Space").into_iter().filter(|b| b.is_altgr_combo()).map(|b| b.key).collect();
        assert_eq!(
            altgr,
            [
                Hotkey::OtherMonitor,
                Hotkey::Topmost,
                Hotkey::AiUsage,
                Hotkey::Audio,
                Hotkey::Gaming,
                Hotkey::Obs,
                Hotkey::Overlay,
                Hotkey::Files,
                Hotkey::Schedule,
                Hotkey::Network,
                Hotkey::Captures,
                Hotkey::SaveReplay,
            ]
        );
    }

    #[test]
    fn documented_shortcuts() {
        let b = bindings("Alt+Space");
        let label = |k| b.iter().find(|b| b.key == k).map(|b| b.label.as_str());
        assert_eq!(label(Hotkey::AiUsage), Some("Ctrl+Alt+A"));
        assert_eq!(label(Hotkey::Overlay), Some("Ctrl+Alt+K"));
        assert_eq!(label(Hotkey::Schedule), Some("Ctrl+Alt+C"));
        assert_eq!(label(Hotkey::SaveReplay), Some("Ctrl+Alt+R"));
        for x in b.iter().filter(|b| b.label != "Alt+Space") {
            let (mods, vk) = parse(&x.label).unwrap();
            assert_eq!((mods, vk), (x.mods, x.vk), "{}", x.label);
        }
    }
}
