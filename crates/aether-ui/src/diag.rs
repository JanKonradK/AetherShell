//! Process-wide render diagnostics: relaxed atomic counters (one uncontended add per event, no
//! locks, no allocation), read as a [`Counters`] snapshot. Pacer counters live in
//! [`crate::pacer`] and are folded into the snapshot.

use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) static LAYERED_FULL: AtomicU64 = AtomicU64::new(0);
pub(crate) static LAYERED_DIRTY: AtomicU64 = AtomicU64::new(0);
pub(crate) static RETAINED_FULL: AtomicU64 = AtomicU64::new(0);
pub(crate) static RETAINED_DIRTY: AtomicU64 = AtomicU64::new(0);
pub(crate) static RETAINED_BLITS: AtomicU64 = AtomicU64::new(0);
pub(crate) static LAYOUT_HITS: AtomicU64 = AtomicU64::new(0);
pub(crate) static LAYOUT_MISSES: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

/// One reading of every counter since process start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    /// Times the pacing thread woke (constant while parked: 0 Hz).
    pub pacer_wakeups: u64,
    /// Frames posted by the pacer.
    pub pacer_posted: u64,
    /// Frames withheld by back-pressure.
    pub pacer_skipped: u64,
    /// `LayeredSurface` commits (full / dirty).
    pub layered_full: u64,
    pub layered_dirty: u64,
    /// `RetainedSurface` renders (full / dirty) and blits.
    pub retained_full: u64,
    pub retained_dirty: u64,
    pub retained_blits: u64,
    /// Text layout / measure cache hits and misses.
    pub layout_hits: u64,
    pub layout_misses: u64,
}

impl Counters {
    /// Counts since `earlier`.
    pub fn since(&self, earlier: &Counters) -> Counters {
        Counters {
            pacer_wakeups: self.pacer_wakeups.wrapping_sub(earlier.pacer_wakeups),
            pacer_posted: self.pacer_posted.wrapping_sub(earlier.pacer_posted),
            pacer_skipped: self.pacer_skipped.wrapping_sub(earlier.pacer_skipped),
            layered_full: self.layered_full.wrapping_sub(earlier.layered_full),
            layered_dirty: self.layered_dirty.wrapping_sub(earlier.layered_dirty),
            retained_full: self.retained_full.wrapping_sub(earlier.retained_full),
            retained_dirty: self.retained_dirty.wrapping_sub(earlier.retained_dirty),
            retained_blits: self.retained_blits.wrapping_sub(earlier.retained_blits),
            layout_hits: self.layout_hits.wrapping_sub(earlier.layout_hits),
            layout_misses: self.layout_misses.wrapping_sub(earlier.layout_misses),
        }
    }
}

/// Current counters.
pub fn snapshot() -> Counters {
    let r = |c: &AtomicU64| c.load(Ordering::Relaxed);
    Counters {
        pacer_wakeups: crate::pacer::wakeups(),
        pacer_posted: crate::pacer::posted(),
        pacer_skipped: crate::pacer::skipped(),
        layered_full: r(&LAYERED_FULL),
        layered_dirty: r(&LAYERED_DIRTY),
        retained_full: r(&RETAINED_FULL),
        retained_dirty: r(&RETAINED_DIRTY),
        retained_blits: r(&RETAINED_BLITS),
        layout_hits: r(&LAYOUT_HITS),
        layout_misses: r(&LAYOUT_MISSES),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_only_grow_and_diff() {
        let a = snapshot();
        bump(&RETAINED_BLITS);
        let b = snapshot();
        assert!(b.since(&a).retained_blits >= 1);
        assert_eq!(a.since(&a), Counters::default());
    }
}
