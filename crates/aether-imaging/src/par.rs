//! Row-strip parallelism over `std::thread::scope` × `available_parallelism()` (no rayon).

use std::sync::OnceLock;

/// Below this many pixels a job runs on the calling thread.
pub const PAR_MIN_PIXELS: usize = 64 * 1024;

/// Worker threads for a job (`available_parallelism`, capped at 16).
pub fn threads() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 16))
}

/// Threads for a job of `pixels` pixels.
pub fn threads_for(pixels: usize) -> usize {
    if pixels < PAR_MIN_PIXELS {
        1
    } else {
        threads()
    }
}

/// Runs `f(y0, rows)` over disjoint strips of `buf` (rows of `stride` bytes), in parallel.
/// `rows` is the strip's mutable bytes starting at row `y0`.
pub fn for_rows_mut<F>(buf: &mut [u8], stride: usize, height: usize, f: F)
where
    F: Fn(usize, &mut [u8]) + Sync,
{
    if stride == 0 || height == 0 {
        return;
    }
    let n = threads_for(stride / 4 * height).min(height);
    if n <= 1 {
        f(0, &mut buf[..stride * height]);
        return;
    }
    let per = height.div_ceil(n);
    std::thread::scope(|s| {
        for (i, chunk) in buf[..stride * height].chunks_mut(per * stride).enumerate() {
            let f = &f;
            s.spawn(move || f(i * per, chunk));
        }
    });
}

/// Runs `f(lo, hi)` for disjoint index ranges covering `0..n` in parallel (read-only jobs and
/// jobs that write through their own disjoint outputs).
pub fn for_ranges<F>(n: usize, work_per_item: usize, f: F)
where
    F: Fn(usize, usize) + Sync,
{
    if n == 0 {
        return;
    }
    let t = threads_for(n * work_per_item.max(1)).min(n);
    if t <= 1 {
        f(0, n);
        return;
    }
    let per = n.div_ceil(t);
    std::thread::scope(|s| {
        for i in 0..t {
            let (lo, hi) = (i * per, ((i + 1) * per).min(n));
            if lo < hi {
                let f = &f;
                s.spawn(move || f(lo, hi));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_cover_every_row_once() {
        let (w, h) = (300usize, 700usize);
        let mut buf = vec![0u8; w * 4 * h];
        for_rows_mut(&mut buf, w * 4, h, |y0, rows| {
            for (i, row) in rows.chunks_exact_mut(w * 4).enumerate() {
                let y = (y0 + i) as u32;
                row[..4].copy_from_slice(&y.to_le_bytes());
                row[4] += 1;
            }
        });
        for y in 0..h {
            let row = &buf[y * w * 4..];
            assert_eq!(u32::from_le_bytes([row[0], row[1], row[2], row[3]]), y as u32);
            assert_eq!(row[4], 1);
        }
    }

    #[test]
    fn ranges_cover_everything() {
        let hits: Vec<std::sync::atomic::AtomicU32> = (0..1000).map(|_| Default::default()).collect();
        for_ranges(1000, 1000, |lo, hi| {
            for h in &hits[lo..hi] {
                h.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
        assert!(hits.iter().all(|h| h.load(std::sync::atomic::Ordering::Relaxed) == 1));
        assert!(threads() >= 1);
    }
}
