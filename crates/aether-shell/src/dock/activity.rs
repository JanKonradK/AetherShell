//! What a tile says about its app beyond "running": unread counts read from window titles and a
//! mark while the app plays sound. Pure apart from [`poll`], which asks Core Audio on the audio
//! worker and posts [`crate::msg::WM_DOCK_AUDIO`] when the answer changed.

use std::sync::OnceLock;

use aether_audio::AppSound;
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use super::icons::basename_lower;
use super::state::DockGroup;
use crate::app;

/// How often the Dock asks which apps play sound while it is on screen.
pub const POLL_MS: u32 = 2_500;

/// Sound state of one app tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sound {
    Playing,
    Muted,
}

/// Unread count in a window title: `(3) Chat`, `(99+) Chat`, `Inbox (3) - Mail` or `App (3)`.
/// Numbers elsewhere (`Report (2).docx`, `(2024) Film`) are not counts.
pub fn unread(title: &str, app: &str) -> Option<u32> {
    let t = title.trim_start_matches(['\u{200e}', '\u{200f}', ' ']).trim_end();
    if let Some(rest) = t.strip_prefix('(') {
        let (n, after) = rest.split_once(')')?;
        return count(n).filter(|_| after.starts_with(' '));
    }
    let (head, rest) = t.split_once(" (")?;
    let (n, after) = rest.split_once(')')?;
    let named = head.eq_ignore_ascii_case("inbox") || (after.is_empty() && !app.trim().is_empty() && head.eq_ignore_ascii_case(app.trim()));
    count(n).filter(|_| named)
}

fn count(n: &str) -> Option<u32> {
    let digits = n.strip_suffix('+').unwrap_or(n);
    let ok = (1..=3).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    digits.parse().ok().filter(|v| ok && *v > 0)
}

/// Unread count of an app: the largest of its windows (they usually show the same account).
pub fn group_unread(g: &DockGroup) -> u32 {
    g.windows.iter().filter_map(|w| unread(&w.title, &g.display_name)).max().unwrap_or(0)
}

/// The sessions that belong to `g`, one of `groups`: by window process, else by program (browsers
/// play sound from a helper process of the same program). Windows does not say which of a
/// browser's windows plays, so a web app has no sound of its own while its browser is open too.
pub fn sessions_of<'a>(g: &DockGroup, groups: &[DockGroup], all: &'a [AppSound]) -> Vec<&'a AppSound> {
    let program = |g: &DockGroup| g.windows.first().map(|w| w.exe_path.to_ascii_lowercase()).unwrap_or_default();
    let web = |g: &DockGroup| g.windows.first().is_some_and(|w| super::web::site_of(w).is_some());
    if web(g) && groups.iter().any(|o| o.key() != g.key() && program(o) == program(g)) {
        return Vec::new();
    }
    let by_pid: Vec<&AppSound> = all.iter().filter(|s| g.windows.iter().any(|w| w.pid == s.pid)).collect();
    if !by_pid.is_empty() {
        return by_pid;
    }
    let exes: Vec<String> = g.windows.iter().map(|w| basename_lower(&w.exe_path)).filter(|e| !e.is_empty()).collect();
    all.iter().filter(|s| exes.iter().any(|e| s.exe.eq_ignore_ascii_case(e))).collect()
}

pub fn sound_of(g: &DockGroup, groups: &[DockGroup], all: &[AppSound]) -> Option<Sound> {
    let mine = sessions_of(g, groups, all);
    if mine.is_empty() {
        return None;
    }
    Some(if mine.iter().all(|s| s.muted) { Sound::Muted } else { Sound::Playing })
}

/// Last answer of [`poll`].
fn store() -> &'static Mutex<Vec<AppSound>> {
    static S: OnceLock<Mutex<Vec<AppSound>>> = OnceLock::new();
    S.get_or_init(Mutex::default)
}

pub fn sounds() -> Vec<AppSound> {
    store().lock().clone()
}

/// Records a volume just set, so the next wheel step starts from it.
pub fn set_volume(ids: &[String], pct: u8) {
    for s in store().lock().iter_mut().filter(|s| ids.contains(&s.id)) {
        s.volume_pct = pct;
    }
}

/// Forgets every session (the Dock went away or the marks were turned off).
pub fn clear() {
    store().lock().clear();
}

/// Asks the audio worker which apps play sound; `hwnd` hears about a change.
pub fn poll(hwnd: HWND) {
    let raw = hwnd.0 as isize;
    app::shared().audio_lane.quiet(move |m, _| {
        // No sound device is a normal state, not an error to show.
        let next = m.playing().unwrap_or_default();
        let changed = {
            let mut cur = store().lock();
            let changed = *cur != next;
            *cur = next;
            changed
        };
        if changed {
            // SAFETY: posting to the Dock window (a stale handle just fails).
            unsafe {
                let _ = PostMessageW(Some(HWND(raw as *mut _)), crate::msg::WM_DOCK_AUDIO, WPARAM(0), LPARAM(0));
            }
        }
        Ok(())
    });
}

/// Whole wheel notches (`120` units) out of high-resolution wheel deltas.
pub fn notches(acc: &mut i32, delta: i16) -> i32 {
    // A change of direction starts over, so a leftover never swallows the first notch back.
    if (*acc > 0) != (delta > 0) {
        *acc = 0;
    }
    *acc += i32::from(delta);
    let n = *acc / 120;
    *acc -= n * 120;
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::state::{build_groups, win};

    #[test]
    fn unread_counts_come_only_from_real_counters() {
        for (title, n) in [
            ("(3) general | Chat", 3),
            ("(99+) Video - Browser", 99),
            ("Inbox (12) - Mail", 12),
            ("INBOX (1)", 1),
            ("Telegram (5)", 5),
            ("\u{200e}(2) WhatsApp", 2),
        ] {
            assert_eq!(unread(title, "Telegram"), Some(n), "{title}");
        }
        for title in ["Report (2).docx - Word", "(2024) Film - Player", "Photo (3)", "(0) Chat", "(a) b", "()", "(12", "Chat", "", "(3)x", "f (1) (2)"] {
            assert_eq!(unread(title, "Telegram"), None, "{title}");
        }
        let g = &build_groups(&[], vec![win(1, 9, r"C:\x\chat.exe", "(2) a", None), win(2, 9, r"C:\x\chat.exe", "(7) b", None)])[0];
        assert_eq!(group_unread(g), 7);
    }

    #[test]
    fn sound_finds_its_app_by_process_then_by_program() {
        let s = |pid, exe: &str, muted| AppSound { id: format!("{exe}{pid}"), pid, exe: exe.into(), muted, volume_pct: 50 };
        let groups = build_groups(&[], vec![win(1, 10, r"C:\x\web.exe", "a", None), win(2, 20, r"C:\x\music.exe", "b", None)]);
        let all = [s(11, "Web.exe", false), s(20, "music.exe", true)];
        assert_eq!(sound_of(&groups[0], &groups, &all), Some(Sound::Playing), "helper process of the same program");
        assert_eq!(sound_of(&groups[1], &groups, &all), Some(Sound::Muted));
        assert_eq!(sound_of(&groups[0], &groups, &all[1..]), None);
        // A web app next to its browser: only the browser is marked.
        let web = |id| win(id, 30, r"C:\x\web.exe", "Chat", Some("Web.chat.example.com_/app"));
        let mut chat = web(3);
        crate::dock::web::identify(&mut chat);
        let both = build_groups(&[], vec![win(1, 30, r"C:\x\web.exe", "a", None), chat.clone()]);
        assert_eq!(both.len(), 2, "its own tile");
        let marks = |gs: &[DockGroup]| gs.iter().map(|g| sound_of(g, gs, &all)).collect::<Vec<_>>();
        assert_eq!(marks(&both), [Some(Sound::Playing), None]);
        assert_eq!(marks(&build_groups(&[], vec![chat])), [Some(Sound::Playing)], "alone it can only be this app");
        // One of two sessions still audible: playing.
        assert_eq!(sound_of(&groups[0], &groups, &[s(10, "web.exe", true), s(10, "web.exe", false)]), Some(Sound::Playing));
    }

    #[test]
    fn small_wheel_steps_add_up_to_notches() {
        let mut acc = 0;
        assert_eq!([40, 40, 40, 40].map(|d| notches(&mut acc, d)), [0, 0, 1, 0]);
        assert_eq!(notches(&mut acc, -120), -1, "the other way at once");
        assert_eq!(notches(&mut acc, 240), 2);
    }
}
