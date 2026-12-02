//! Non-game-monitor OBS Replay Ready & Recording Saved custom ULW toast manager.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use aether_types::{ActionId, DesignTokens, ObsOutputEvent};
use aether_ui::gfx::Gfx;
use aether_ui::overlay::toast::{
    enum_monitors, monitor_index_at, MonitorRect, ToastHit, ToastHost, ToastItem,
};
use aether_ui::scene::BitmapData;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowRect};

pub const ACTION_COPY_FILE: ActionId = ActionId(1);
pub const ACTION_REVEAL: ActionId = ActionId(2);
pub const ACTION_LOCALSEND: ActionId = ActionId(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayToastAction {
    CopyFile(String),
    Reveal(String),
    LocalSend(String),
}

/// Builds a rich notification card for an OBS replay or recording event.
pub fn toast_item_for_output_event(
    id: u64,
    ev: &ObsOutputEvent,
    ttl_secs: u32,
    thumbnail: Option<BitmapData>,
    now: Instant,
) -> Option<ToastItem> {
    let (title, path) = match ev {
        ObsOutputEvent::ReplaySaved { path } => ("OBS Replay Ready", path),
        ObsOutputEvent::RecordingStopped { path } => ("OBS Recording Saved", path),
        ObsOutputEvent::RecordingStarted | ObsOutputEvent::ReplayBufferState(_) => return None,
    };
    let subtitle = Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.clone());
    Some(ToastItem {
        id,
        title: title.into(),
        subtitle,
        thumbnail,
        actions: vec![
            (ACTION_COPY_FILE, "Copy file".into()),
            (ACTION_REVEAL, "Reveal".into()),
            (ACTION_LOCALSEND, "LocalSend".into()),
        ],
        ok: true,
        created_at: now,
        ttl_ms: u64::from(ttl_secs.clamp(2, 30)) * 1000,
    })
}

/// Maps a clicked [`ToastHit`] back into a domain [`ReplayToastAction`].
pub fn map_toast_hit_to_action(
    hit: ToastHit,
    paths: &HashMap<u64, String>,
) -> Option<ReplayToastAction> {
    let ToastHit::Action(toast_id, action_id) = hit else {
        return None;
    };
    let path = paths.get(&toast_id)?.clone();
    match action_id {
        ACTION_COPY_FILE => Some(ReplayToastAction::CopyFile(path)),
        ACTION_REVEAL => Some(ReplayToastAction::Reveal(path)),
        ACTION_LOCALSEND => Some(ReplayToastAction::LocalSend(path)),
        _ => None,
    }
}

fn active_game_monitor_index(monitors: &[MonitorRect], game_active: bool) -> Option<usize> {
    if !game_active || monitors.len() <= 1 {
        return None;
    }
    // SAFETY: read-only foreground window bounds lookup.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return None;
        }
        let cx = r.left + (r.right - r.left) / 2;
        let cy = r.top + (r.bottom - r.top) / 2;
        monitor_index_at(monitors, (cx, cy))
    }
}

#[derive(Default)]
pub struct ReplayToastManager {
    host: ToastHost,
    next_id: u64,
    paths: HashMap<u64, String>,
}

impl ReplayToastManager {
    pub fn set_notify(&self, owner: HWND, msg: u32) {
        self.host.set_notify(owner, msg);
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.host.stack.is_empty()
    }

    #[cfg(test)]
    pub fn next_expiry(&self, now: Instant) -> Option<Duration> {
        self.host.stack.next_expiry(now)
    }

    /// Pushes a toast onto the non-game monitor and returns the next expiry delay (`None` if ignored).
    pub fn push_output_event(
        &mut self,
        gfx: &Gfx,
        tokens: &DesignTokens,
        ev: &ObsOutputEvent,
        ttl_secs: u32,
        game_active: bool,
        thumb: Option<BitmapData>,
    ) -> Option<Duration> {
        let path = match ev {
            ObsOutputEvent::ReplaySaved { path } | ObsOutputEvent::RecordingStopped { path } => {
                path.clone()
            }
            _ => return self.host.stack.next_expiry(Instant::now()),
        };
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        let now = Instant::now();
        let item = toast_item_for_output_event(id, ev, ttl_secs, thumb, now)?;
        self.paths.insert(id, path);

        let monitors = enum_monitors();
        let game_mon = active_game_monitor_index(&monitors, game_active);
        let _ = self.host.push(gfx, tokens, item, &monitors, game_mon);
        self.prune_paths();
        self.host.stack.next_expiry(Instant::now())
    }

    /// Re-evaluates toast monitor placement when game state or displays change while toasts are open.
    pub fn retarget_if_open(&mut self, gfx: &Gfx, tokens: &DesignTokens, game_active: bool) {
        if self.host.stack.is_empty() {
            return;
        }
        let monitors = enum_monitors();
        let game_mon = active_game_monitor_index(&monitors, game_active);
        let _ = self.host.retarget(gfx, tokens, &monitors, game_mon);
    }

    /// Expires stale toasts and returns the duration until the next expiry (or `None` when empty).
    pub fn tick(&mut self, gfx: &Gfx, tokens: &DesignTokens) -> Option<Duration> {
        if self.host.stack.is_empty() {
            self.paths.clear();
            return None;
        }
        let next = self.host.tick(gfx, tokens, Instant::now()).ok().flatten();
        self.prune_paths();
        next
    }

    /// Pumps user pointer interaction on visible toasts, returning activated actions and next expiry.
    pub fn pump(&mut self, gfx: &Gfx, tokens: &DesignTokens) -> (Vec<ReplayToastAction>, Option<Duration>) {
        let hits = self.host.pump(gfx, tokens).unwrap_or_default();
        let actions: Vec<ReplayToastAction> = hits
            .into_iter()
            .filter_map(|h| map_toast_hit_to_action(h, &self.paths))
            .collect();
        self.prune_paths();
        (actions, self.host.stack.next_expiry(Instant::now()))
    }

    pub fn clear(&mut self) {
        self.host.clear();
        self.paths.clear();
    }

    fn prune_paths(&mut self) {
        let stack = &self.host.stack;
        self.paths
            .retain(|id, _| stack.items().iter().any(|item| item.id == *id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_replay_and_recording_toast_items_with_actions() {
        let t0 = Instant::now();
        let ev = ObsOutputEvent::ReplaySaved {
            path: r"C:\Videos\Replay 2026-11-30.mp4".into(),
        };
        let item = toast_item_for_output_event(7, &ev, 6, None, t0).unwrap();
        assert_eq!(item.title, "OBS Replay Ready");
        assert_eq!(item.subtitle, "Replay 2026-11-30.mp4");
        assert_eq!(item.ttl_ms, 6000);
        assert_eq!(item.actions.len(), 3);
        assert!(toast_item_for_output_event(8, &ObsOutputEvent::RecordingStarted, 6, None, t0).is_none());
    }

    #[test]
    fn maps_toast_hits_to_actions_and_starts_empty_with_no_timer() {
        let mgr = ReplayToastManager::default();
        assert!(mgr.is_empty());
        assert_eq!(mgr.next_expiry(Instant::now()), None);

        let mut paths = HashMap::new();
        paths.insert(3, r"C:\Videos\clip.mp4".to_string());
        assert_eq!(
            map_toast_hit_to_action(ToastHit::Action(3, ACTION_COPY_FILE), &paths),
            Some(ReplayToastAction::CopyFile(r"C:\Videos\clip.mp4".into()))
        );
        assert_eq!(
            map_toast_hit_to_action(ToastHit::Action(3, ACTION_REVEAL), &paths),
            Some(ReplayToastAction::Reveal(r"C:\Videos\clip.mp4".into()))
        );
        assert_eq!(
            map_toast_hit_to_action(ToastHit::Action(3, ACTION_LOCALSEND), &paths),
            Some(ReplayToastAction::LocalSend(r"C:\Videos\clip.mp4".into()))
        );
        assert_eq!(map_toast_hit_to_action(ToastHit::Close(3), &paths), None);
        assert_eq!(
            map_toast_hit_to_action(ToastHit::Action(99, ACTION_COPY_FILE), &paths),
            None
        );
    }
}
