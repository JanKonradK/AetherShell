//! Unified Show + Tell Media Library (Screenshots, OBS Recordings/Replays, Downloads & conversion).
//!
//! * [`MediaLibrary`] scans up to three sources and keeps decoded thumbnails in an LRU cache
//!   bounded by a strict RAM budget.
//! * [`convert_image_file`] re-encodes images for quick sharing into a staging folder that lives
//!   outside `Pictures\Screenshots`.
//! * [`run_thumb_worker`] / [`spawn_sandboxed_convert`] run decoding in a child process held in a
//!   memory-capped Job Object, so a hostile or huge image cannot balloon the shell itself.

mod convert;
mod library;
mod metadata;
mod worker;

pub use convert::{
    check_pixel_cap, convert_image_file, decode_bgra_fit, default_staging_dir, load_preview_bgra,
    ConvertFormat, MAX_PIXELS,
};
pub use library::{
    classify_obs_file, MediaLibrary, MediaSources, SharedMediaLibrary, DEFAULT_REPLAY_PREFIX,
    THUMB_H, THUMB_W,
};
pub use metadata::{probe_media, MediaMeta};
pub use worker::{
    create_memory_capped_job, read_thumb_bin, run_thumb_worker, spawn_sandboxed_convert, JobHandle,
    THUMB_WORKER_FLAG,
};

/// Upload limits offered in the UI (MiB): free, Nitro Basic, server boost tiers, Nitro.
pub const DISCORD_LIMITS_MB: [u32; 4] = [10, 50, 100, 500];

/// Whether a file of `size_bytes` is too large for a Discord upload limit of `limit_mb` MiB.
pub fn exceeds_discord_limit(size_bytes: u64, limit_mb: u32) -> bool {
    size_bytes > u64::from(limit_mb) * 1024 * 1024
}

#[cfg(test)]
pub(crate) mod test_util {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Fresh, empty per-test directory under the system temp dir.
    pub fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aether-media-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_limits() {
        assert_eq!(DISCORD_LIMITS_MB, [10, 50, 100, 500]);
        let mib = 1024 * 1024;
        assert!(!exceeds_discord_limit(10 * mib, 10));
        assert!(exceeds_discord_limit(10 * mib + 1, 10));
        assert!(!exceeds_discord_limit(0, 10));
        assert!(exceeds_discord_limit(501 * mib, 500));
        assert!(!exceeds_discord_limit(499 * mib, 500));
        assert!(exceeds_discord_limit(1, 0));
    }
}
