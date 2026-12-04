//! Hang watchdog for frozen hosts: every [`PERIOD_SECS`] while anything is frozen it pings
//! Explorer's taskbar (`SendMessageTimeoutW(Shell_TrayWnd, WM_NULL, SMTO_ABORTIFHUNG, 250 ms)` and
//! `IsHungAppWindow`). [`TRIP_AFTER`] consecutive failures resume every host, turn freezing off for
//! the session and show "Windows Start needed attention, unfrozen".
//!
//! Runs on its own thread, so a guard thread stuck in a call into a hung Explorer cannot keep the
//! hosts frozen. Idle (no thread) while nothing is frozen.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use windows::core::w;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsHungAppWindow, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_NULL};

/// Heartbeat period.
pub const PERIOD_SECS: u64 = 2;
/// Kept for the W0 seam name: the hang threshold in seconds.
#[cfg(test)]
pub const HANG_SECS: u64 = PERIOD_SECS;
/// Ping timeout.
pub const PING_MS: u32 = 250;
/// Consecutive failed pings that trip the watchdog.
pub const TRIP_AFTER: u32 = 2;

static RUNNING: AtomicBool = AtomicBool::new(false);
static STOP: Mutex<bool> = Mutex::new(false);
static WAKE: Condvar = Condvar::new();

/// Pure trip counter (unit-tested): `true` when the watchdog must trip.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Trip {
    failures: u32,
}

impl Trip {
    pub fn on_ping(&mut self, ok: bool) -> bool {
        self.failures = if ok { 0 } else { self.failures + 1 };
        self.failures >= TRIP_AFTER
    }
}

/// One heartbeat: `true` while Explorer's taskbar answers.
fn ping() -> bool {
    // SAFETY: plain window lookup and a bounded, abort-if-hung message to Explorer.
    unsafe {
        let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) else { return true };
        if tray.is_invalid() {
            // No taskbar right now (Explorer restarting): nothing is blocked on a frozen host.
            return true;
        }
        if IsHungAppWindow(tray).as_bool() {
            return false;
        }
        let mut out = 0usize;
        SendMessageTimeoutW(tray, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, PING_MS, Some(&mut out)).0 != 0
    }
}

/// Runs the watchdog while `frozen` (start / stop). Idempotent.
pub fn sync(frozen: bool) {
    if frozen {
        start();
    } else {
        stop();
    }
}

/// Starts the watchdog thread (idempotent).
pub fn start() {
    // Cancels a stop the running thread has not seen yet.
    *STOP.lock().unwrap_or_else(|e| e.into_inner()) = false;
    if RUNNING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("aether-guard-watchdog".into()).stack_size(64 * 1024).spawn(run);
    if spawned.is_err() {
        RUNNING.store(false, Ordering::Release);
    }
}

/// Stops the watchdog thread (returns at once; the thread exits on its next wake).
pub fn stop() {
    if !RUNNING.load(Ordering::Acquire) {
        return;
    }
    *STOP.lock().unwrap_or_else(|e| e.into_inner()) = true;
    WAKE.notify_all();
}

fn run() {
    let mut trip = Trip::default();
    loop {
        let stop = {
            let guard = STOP.lock().unwrap_or_else(|e| e.into_inner());
            let (guard, _) = WAKE.wait_timeout_while(guard, Duration::from_secs(PERIOD_SECS), |s| !*s).unwrap_or_else(|e| e.into_inner());
            *guard
        };
        if stop || super::host_freeze::frozen_count() == 0 {
            break;
        }
        if trip.on_ping(ping()) {
            super::host_freeze::resume_all();
            super::trip_freeze();
            super::notify(super::EVENT_WATCHDOG);
            break;
        }
    }
    RUNNING.store(false, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_consecutive_failures_trip() {
        let mut t = Trip::default();
        assert!(!t.on_ping(false));
        assert!(!t.on_ping(true), "a good ping resets");
        assert!(!t.on_ping(false));
        assert!(t.on_ping(false));
        assert_eq!((PERIOD_SECS, PING_MS, TRIP_AFTER, HANG_SECS), (2, 250, 2, 2));
    }

    #[test]
    fn stop_without_start_is_a_noop() {
        stop();
        assert!(!RUNNING.load(Ordering::Acquire));
    }
}
