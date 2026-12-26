//! Floating App Dock (v5).
//!
//! - `window`: lifecycle, AppBar reservation, worker-cached window model, frames, paint, actions.
//! - `input`: pointer / keyboard routing and the keyboard session.
//! - `state`: pure model (groups, tiles keyed by identity, launch debounce, cycle ring).
//! - `placement`: which display the Dock belongs on (follow, explicit displays, position lock).
//! - `layout`: Bottom / Left / Right geometry on a fixed-capacity canvas.
//! - `render`: the scene (body, baked shadow, tiles, label pill).
//! - `ring`: rings that trace the icons of open apps; the active one turns.
//! - `activity`: unread counts and the sound mark.
//! - `web`: web apps and hosted apps: identity, site icons, pinned shortcuts.
//! - `thumbs`: live window previews (DWM) in the popover.
//! - `menu`, `stacks`, `drag`, `drop`, `icons`: menus, window cards, reorder, OLE drops, icons.
//!
//! `window`'s public surface is re-exported, so `dock::toggle()` etc. work as before.

pub mod icons;
pub mod window;

pub(crate) mod activation;
mod activity;
mod drag;
mod drop;
mod input;
mod layout;
mod menu;
pub(crate) mod placement;
mod render;
pub(crate) mod ring;
mod stacks;
mod state;
pub(crate) mod thumbs;
mod web;

pub(crate) use state::fnv64;
pub use window::*;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

/// `WM_APP_DOCK_DROP`: an OLE drop on the Dock finished (`lParam` owns an `ole_drop::DropPayload`).
pub fn on_drop(_hwnd: HWND, _wp: WPARAM, lp: LPARAM) {
    if let Some(p) = drop::take_payload(lp) {
        window::handle_drop(p);
    }
}
