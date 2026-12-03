//! Floating App Dock (v5).
//!
//! - `window`: lifecycle, AppBar reservation, worker-cached window model, frames, paint, actions.
//! - `input`: pointer / keyboard routing and the keyboard session.
//! - `state`: pure model (groups, tiles keyed by identity, launch debounce, cycle ring).
//! - `layout`: Bottom / Left / Right geometry on a fixed-capacity canvas.
//! - `render`: the scene (body, baked shadow, tiles, label pill).
//! - `menu`, `stacks`, `drag`, `drop`, `icons`: menus, popovers, reorder, OLE drops, icons.
//!
//! `window`'s public surface is re-exported, so `dock::toggle()` etc. work as before.

pub mod icons;
pub mod window;

mod drag;
mod drop;
mod input;
mod layout;
mod menu;
mod render;
mod stacks;
mod state;

pub use window::*;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};

/// `WM_APP_DOCK_DROP`: an OLE drop on the Dock finished (`lParam` owns an `ole_drop::DropPayload`).
pub fn on_drop(_hwnd: HWND, _wp: WPARAM, lp: LPARAM) {
    if let Some(p) = drop::take_payload(lp) {
        window::handle_drop(p);
    }
}

/// v5.1 seam (Win+1..9): activates or launches the dock item at `index` (`0..=8`).
#[allow(dead_code)] // TODO(seam): W2C activates via the dock MRU; W2A dispatches `ShellChord::DockItemN`.
pub fn activate_index(index: u8) {
    let _ = index;
}
