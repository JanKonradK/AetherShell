//! Taskbar hard lock: async hide, `HWND_BOTTOM`, and `EnableWindow(FALSE)` only if Probe T1 passed.
//! The only place in the shell allowed to call `EnableWindow` (CI gate).
//!
//! v6.0-M1-W0 stub: W2A implements it and journals [`TrayLockJournal`] in `taskbar-journal.json`.

use aether_types::TrayLockJournal;

/// Applies the lock to Explorer's taskbar windows; returns what was changed (for the journal).
pub fn lock() -> TrayLockJournal {
    TrayLockJournal::default()
}

/// Undoes everything [`lock`] did.
pub fn release() {}
