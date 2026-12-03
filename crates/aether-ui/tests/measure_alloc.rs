//! `Gfx::measure` cache hits and warm layout lookups allocate nothing (counting allocator).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use aether_ui::gfx::Gfx;
use aether_ui::scene::FontRole;
use aether_ui::DesignTokens;

struct Counting;

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

// SAFETY: forwards to the system allocator; only bumps a thread-local counter on the side.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ARMED.with(Cell::get) {
            COUNT.with(|c| c.set(c.get() + 1));
        }
        // SAFETY: same contract as the caller's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` came from `System.alloc` with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if ARMED.with(Cell::get) {
            COUNT.with(|c| c.set(c.get() + 1));
        }
        // SAFETY: same contract as the caller's.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Heap allocations made by `f` on this thread.
fn allocations(f: impl FnOnce()) -> usize {
    COUNT.with(|c| c.set(0));
    ARMED.with(|a| a.set(true));
    f();
    ARMED.with(|a| a.set(false));
    COUNT.with(Cell::get)
}

#[test]
fn measure_cache_hits_allocate_nothing() {
    let gfx = Gfx::new().unwrap();
    let tokens = DesignTokens::from_config(&aether_types::Config::default());
    let labels = ["Thu 3 Dec · 14:05", "Wi-Fi  72%", "Visual Studio Code", "\u{E995}", "Яндекс Музыка"];
    let roles = [FontRole::Bar, FontRole::Body, FontRole::Small, FontRole::Icon, FontRole::Mono];
    let mut widths = Vec::new();
    for l in labels {
        for r in roles {
            widths.push(gfx.measure(&tokens, l, r));
        }
    }
    assert!(widths.iter().all(|w| *w >= 0.0) && widths.iter().any(|w| *w > 20.0));
    let before = aether_ui::diag::snapshot();
    let mut again = Vec::with_capacity(widths.len());
    let n = allocations(|| {
        for _ in 0..100 {
            again.clear();
            for l in labels {
                for r in roles {
                    again.push(gfx.measure(&tokens, l, r));
                }
            }
        }
    });
    assert_eq!(n, 0, "warm measure allocated {n} times");
    assert_eq!(again, widths, "cached widths are stable");
    let d = aether_ui::diag::snapshot().since(&before);
    assert_eq!((d.layout_hits, d.layout_misses), (100 * 25, 0));
}
