//! Hang watchdog: if the UI thread stops answering for [`HANG_SECS`], frozen hosts are resumed and
//! the lock released so Windows' own shell is reachable again.
//!
//! v6.0-M1-W0 stub: W2A implements it.

/// UI-thread hang threshold.
pub const HANG_SECS: u64 = 2;

/// Starts the watchdog thread (idempotent).
pub fn start() {}

/// Stops the watchdog thread.
pub fn stop() {}
