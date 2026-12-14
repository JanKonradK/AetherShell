//! Shell glue for the unified OSD (`aether_ui::overlay::osd::OsdHost`).
//!
//! The OSD hangs from the bar slot on the cursor's monitor (else that monitor's work area). Our
//! own changes (bar wheel, chords) always show; external ones (hardware keys, other apps) only
//! with `desktop.replace_osd`.

use std::cell::RefCell;

use aether_types::{BarEdge, OsdKind, OsdMsg};
use aether_ui::overlay::osd::{OsdHost, OsdMsg as UiOsdMsg};
use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// The OSD host asks for a [`pump`] (posted to the controller bar window with `wParam = 0`).
pub const WM_APP_OSD_PUMP: u32 = WM_APP + 0x3C0;

/// Do not disturb glyph.
const GLYPH_QUIET: &str = "\u{E708}";
/// Play / pause glyph.
const GLYPH_MEDIA: &str = "\u{E768}";

thread_local! {
    static HOST: RefCell<Option<OsdHost>> = const { RefCell::new(None) };
}

/// The UI message for `msg`.
pub fn to_ui(msg: OsdMsg) -> UiOsdMsg {
    let level = f32::from(msg.pct.min(100)) / 100.0;
    match msg.kind {
        OsdKind::Volume | OsdKind::Mute => UiOsdMsg::Volume { level, muted: msg.muted || msg.kind == OsdKind::Mute },
        OsdKind::Brightness => UiOsdMsg::Brightness { level },
        OsdKind::Quiet => UiOsdMsg::Status {
            glyph: GLYPH_QUIET,
            label: if msg.muted { "Do not disturb on" } else { "Do not disturb off" },
        },
        OsdKind::Media => UiOsdMsg::Status { glyph: GLYPH_MEDIA, label: "Play / pause" },
    }
}

/// Whether `msg` may show under `replace_osd`.
pub const fn allowed(msg: &OsdMsg, replace_osd: bool) -> bool {
    !msg.external || replace_osd
}

/// Shows (or updates) the OSD for `msg`. UI thread only.
pub fn show(msg: OsdMsg) {
    let cfg = crate::app::config();
    if !allowed(&msg, cfg.desktop.replace_osd) {
        return;
    }
    let (bar, work, dpi) = crate::app::osd_anchor();
    let tokens = crate::app::tokens();
    let owner = crate::app::windows().bar;
    HOST.with(|h| {
        let Ok(mut h) = h.try_borrow_mut() else { return };
        let host = h.get_or_insert_with(|| {
            let mut host = OsdHost::default();
            host.set_notify(owner, WM_APP_OSD_PUMP);
            host
        });
        host.set_tokens(&tokens);
        let _ = host.show(bar, work, dpi, cfg.edge == BarEdge::Top, to_ui(msg));
    });
}

/// `WM_APP_OSD`: `wParam` = `OsdMsg::pack()`.
pub fn on_message(wparam: usize) {
    if let Some(msg) = OsdMsg::unpack(wparam) {
        show(msg);
    }
}

/// `WM_APP_OSD_PUMP`: steps the OSD animation / timeout.
pub fn pump() {
    HOST.with(|h| {
        if let Ok(mut h) = h.try_borrow_mut() {
            if let Some(host) = h.as_mut() {
                host.pump();
            }
        }
    });
}

/// Hides the OSD at once (display change, exit).
pub fn hide() {
    HOST.with(|h| {
        if let Ok(mut h) = h.try_borrow_mut() {
            if let Some(host) = h.as_mut() {
                host.hide_now();
            }
        }
    });
}

/// Drops the OSD host and its Direct2D surface before OLE / COM teardown.
pub fn teardown() {
    HOST.with(|h| {
        if let Ok(mut h) = h.try_borrow_mut() {
            h.take();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(kind: OsdKind, pct: u8, muted: bool, external: bool) -> OsdMsg {
        OsdMsg { kind, pct, muted, external }
    }

    #[test]
    fn messages_map_to_the_ui_kinds() {
        assert_eq!(to_ui(msg(OsdKind::Volume, 50, false, false)), UiOsdMsg::Volume { level: 0.5, muted: false });
        assert_eq!(to_ui(msg(OsdKind::Mute, 30, false, false)), UiOsdMsg::Volume { level: 0.3, muted: true });
        assert_eq!(to_ui(msg(OsdKind::Brightness, 200, false, false)), UiOsdMsg::Brightness { level: 1.0 });
        assert!(matches!(to_ui(msg(OsdKind::Quiet, 0, true, false)), UiOsdMsg::Status { label: "Do not disturb on", .. }));
        assert!(matches!(to_ui(msg(OsdKind::Media, 0, false, false)), UiOsdMsg::Status { .. }));
    }

    #[test]
    fn external_changes_show_only_when_replacing_the_windows_osd() {
        assert!(allowed(&msg(OsdKind::Volume, 10, false, false), false));
        assert!(!allowed(&msg(OsdKind::Volume, 10, false, true), false));
        assert!(allowed(&msg(OsdKind::Volume, 10, false, true), true));
    }

    #[test]
    fn the_pump_message_is_private_to_the_shell() {
        use crate::msg::*;
        let taken = [
            WM_APP_CHORD, WM_APP_OSD, WM_APP_TRAY_STATE, WM_APP_WIFI, WM_APP_BT, WM_APP_VOLUME_EXT, WM_AETHER_FRAME,
            WM_DOCK_APPBAR, WM_DOCK_WINDOWS, WM_DOCK_RECYCLE, WM_APP_CARD, WM_APP_WIN_S, WM_APP_TRAY_MENU,
        ];
        assert!(!taken.contains(&WM_APP_OSD_PUMP));
        assert!((WM_APP..0xC000).contains(&WM_APP_OSD_PUMP));
    }
}
